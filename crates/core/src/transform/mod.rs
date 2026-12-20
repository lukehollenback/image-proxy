//! The transform pipeline: decode → orient → resize → round → flatten → encode (spec §5).

mod corners;
mod decode;
mod geometry;

use fast_image_resize as fr;
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::{CompressionType, FilterType as PngFilter, PngEncoder};
use image::codecs::webp::WebPEncoder;
use image::{DynamicImage, ExtendedColorType, ImageEncoder, RgbImage, RgbaImage};

use crate::error::ProxyError;
use crate::options::{Filter, Format, Options, Rgb};
use crate::sniff::SourceFormat;

pub use decode::{DECODE_LIMITS, DecodeLimits};
pub use geometry::{Geometry, geometry};

/// An encoded output image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Encoded {
    pub bytes: Vec<u8>,
    pub content_type: &'static str,
}

/// Pixels in the narrowest 8-bit layout that holds them. Opaque images stay RGB until something
/// needs alpha, which keeps memory down for large photos (D14).
enum Pixels {
    Rgb(RgbImage),
    Rgba(RgbaImage),
}

impl Pixels {
    fn dimensions(&self) -> (u32, u32) {
        match self {
            Self::Rgb(image) => image.dimensions(),
            Self::Rgba(image) => image.dimensions(),
        }
    }

    fn into_rgba(self) -> RgbaImage {
        match self {
            Self::Rgb(image) => DynamicImage::ImageRgb8(image).into_rgba8(),
            Self::Rgba(image) => image,
        }
    }

    /// Drops the alpha channel when every pixel is opaque.
    fn narrowed(self) -> Self {
        match self {
            Self::Rgba(image) if image.pixels().all(|p| p.0[3] == 255) => {
                Self::Rgb(DynamicImage::ImageRgba8(image).into_rgb8())
            }
            other => other,
        }
    }
}

fn resize_algorithm(filter: Filter) -> fr::ResizeAlg {
    use fr::FilterType as F;
    match filter {
        Filter::Nearest => fr::ResizeAlg::Nearest,
        Filter::Lanczos3 => fr::ResizeAlg::Convolution(F::Lanczos3),
        Filter::Mitchell => fr::ResizeAlg::Convolution(F::Mitchell),
        Filter::CatmullRom => fr::ResizeAlg::Convolution(F::CatmullRom),
        Filter::Bilinear => fr::ResizeAlg::Convolution(F::Bilinear),
        Filter::Hamming => fr::ResizeAlg::Convolution(F::Hamming),
        Filter::Gaussian => fr::ResizeAlg::Convolution(F::Gaussian),
        Filter::Box => fr::ResizeAlg::Convolution(F::Box),
    }
}

fn resize_error(error: impl std::fmt::Display) -> ProxyError {
    ProxyError::Unprocessable(format!("the source image could not be resized: {error}"))
}

/// Resizes with alpha premultiplied, so transparent edges don't darken (spec §5.2, AC-T8).
fn resize(pixels: Pixels, target: &Geometry, filter: Filter) -> Result<Pixels, ProxyError> {
    let (width, height) = pixels.dimensions();
    let (pixel_type, buffer) = match pixels {
        Pixels::Rgb(image) => (fr::PixelType::U8x3, image.into_raw()),
        Pixels::Rgba(image) => (fr::PixelType::U8x4, image.into_raw()),
    };
    let source = fr::images::Image::from_vec_u8(width, height, buffer, pixel_type).map_err(resize_error)?;
    let mut output = fr::images::Image::new(target.width, target.height, pixel_type);
    let mut options = fr::ResizeOptions::new()
        .resize_alg(resize_algorithm(filter))
        .use_alpha(true);
    if let Some((left, top, crop_width, crop_height)) = target.crop {
        options = options.crop(left, top, crop_width, crop_height);
    }
    fr::Resizer::new()
        .resize(&source, &mut output, &options)
        .map_err(resize_error)?;

    let raw = output.into_vec();
    let rebuilt = match pixel_type {
        fr::PixelType::U8x3 => RgbImage::from_raw(target.width, target.height, raw).map(Pixels::Rgb),
        _ => RgbaImage::from_raw(target.width, target.height, raw).map(Pixels::Rgba),
    };
    rebuilt.ok_or_else(|| resize_error("the resized buffer has the wrong size"))
}

/// Composites straight-alpha RGBA over an opaque color (spec §5.4).
fn flatten(image: &RgbaImage, Rgb(background): Rgb) -> RgbImage {
    let (width, height) = image.dimensions();
    let mut raw = Vec::with_capacity(width as usize * height as usize * 3);
    for pixel in image.pixels() {
        let alpha = u32::from(pixel.0[3]);
        for (&channel, &back) in pixel.0[..3].iter().zip(&background) {
            let color = u32::from(channel) * alpha + u32::from(back) * (255 - alpha);
            raw.push(((color + 127) / 255) as u8);
        }
    }
    RgbImage::from_raw(width, height, raw).expect("the buffer is sized for the image")
}

fn encode_error(error: image::ImageError) -> ProxyError {
    ProxyError::Unprocessable(format!("the output image could not be encoded: {error}"))
}

fn encode_png(pixels: &Pixels) -> Result<Vec<u8>, ProxyError> {
    let mut out = Vec::new();
    let encoder = PngEncoder::new_with_quality(&mut out, CompressionType::Fast, PngFilter::Adaptive);
    match pixels {
        Pixels::Rgb(i) => encoder.write_image(i.as_raw(), i.width(), i.height(), ExtendedColorType::Rgb8),
        Pixels::Rgba(i) => encoder.write_image(i.as_raw(), i.width(), i.height(), ExtendedColorType::Rgba8),
    }
    .map_err(encode_error)?;
    Ok(out)
}

fn encode_jpeg(pixels: Pixels, quality: u8) -> Result<Vec<u8>, ProxyError> {
    // JPEG has no alpha channel, so transparency is flattened onto white (spec §5.5, AC-T22).
    let rgb = match pixels {
        Pixels::Rgb(image) => image,
        Pixels::Rgba(image) => flatten(&image, Rgb([255, 255, 255])),
    };
    let mut out = Vec::new();
    JpegEncoder::new_with_quality(&mut out, quality)
        .write_image(rgb.as_raw(), rgb.width(), rgb.height(), ExtendedColorType::Rgb8)
        .map_err(encode_error)?;
    Ok(out)
}

fn encode_webp(pixels: &Pixels) -> Result<Vec<u8>, ProxyError> {
    let mut out = Vec::new();
    let encoder = WebPEncoder::new_lossless(&mut out);
    match pixels {
        Pixels::Rgb(i) => encoder.encode(i.as_raw(), i.width(), i.height(), ExtendedColorType::Rgb8),
        Pixels::Rgba(i) => encoder.encode(i.as_raw(), i.width(), i.height(), ExtendedColorType::Rgba8),
    }
    .map_err(encode_error)?;
    Ok(out)
}

/// Transforms a supported, still source image as the options ask (spec §5.1). Output carries no
/// metadata, because the encoders write none (AC-T2).
pub fn transform(bytes: &[u8], format: SourceFormat, options: &Options) -> Result<Encoded, ProxyError> {
    transform_within(bytes, format, options, &DECODE_LIMITS)
}

fn transform_within(
    bytes: &[u8],
    format: SourceFormat,
    options: &Options,
    limits: &DecodeLimits,
) -> Result<Encoded, ProxyError> {
    let decode::Decoded { image, target } = decode::decode(bytes, format, options, limits)?;
    let mut pixels = if image.color().has_alpha() {
        Pixels::Rgba(image.into_rgba8())
    } else {
        Pixels::Rgb(image.into_rgb8())
    };

    let (source_width, source_height) = pixels.dimensions();
    if !target.is_identity(source_width, source_height) {
        pixels = resize(pixels, &target, options.filter)?;
    }

    let radius = options.radius_pixels(target.width, target.height);
    if radius > 0.0 {
        let mut rgba = pixels.into_rgba();
        corners::round_corners(&mut rgba, radius);
        pixels = Pixels::Rgba(rgba);
    }

    if let Some(background) = options.background
        && let Pixels::Rgba(image) = &pixels
    {
        pixels = Pixels::Rgb(flatten(image, background));
    }
    let pixels = pixels.narrowed();

    // D9: auto keeps JPEG only for opaque JPEG sources; everything else stays crisp as PNG.
    let format = match options.format {
        Format::Auto if format == SourceFormat::Jpeg && matches!(pixels, Pixels::Rgb(_)) => Format::Jpeg,
        Format::Auto => Format::Png,
        explicit => explicit,
    };
    Ok(match format {
        Format::Jpeg => Encoded {
            bytes: encode_jpeg(pixels, options.quality)?,
            content_type: "image/jpeg",
        },
        Format::Webp => Encoded {
            bytes: encode_webp(&pixels)?,
            content_type: "image/webp",
        },
        Format::Png | Format::Auto => Encoded {
            bytes: encode_png(&pixels)?,
            content_type: "image/png",
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures;
    use image::{GenericImageView, Rgba};

    fn run(bytes: &[u8], format: SourceFormat, options: &str) -> Encoded {
        transform(bytes, format, &Options::parse(options).unwrap()).unwrap()
    }

    fn run_png(image: &RgbaImage, options: &str) -> DynamicImage {
        let out = run(&fixtures::png(image), SourceFormat::Png, options);
        fixtures::decode(&out.bytes)
    }

    // AC-T1: EXIF orientation is applied before resizing.
    #[test]
    fn exif_orientation_is_applied_before_resizing_ac_t1() {
        let landscape = fixtures::photo(40, 20);
        let rotated = fixtures::jpeg_with_orientation(&landscape, 6);
        let out = fixtures::decode(&run(&rotated, SourceFormat::Jpeg, "w=10").bytes);
        assert_eq!(out.dimensions(), (10, 20));
    }

    // AC-T2: output carries no EXIF, XMP, or ICC metadata.
    #[test]
    fn output_has_no_metadata_ac_t2() {
        let source = fixtures::jpeg_with_orientation(&fixtures::photo(40, 20), 6);
        let jpeg = run(&source, SourceFormat::Jpeg, "w=10").bytes;
        assert_eq!(jpeg[..2], [0xFF, 0xD8]);
        assert!(
            !jpeg.windows(2).any(|w| w == [0xFF, 0xE1] || w == [0xFF, 0xE2]),
            "APP1 or APP2 present"
        );
        let png = run(&source, SourceFormat::Jpeg, "f=png").bytes;
        for chunk in [b"eXIf", b"iCCP", b"iTXt", b"tEXt", b"zTXt"] {
            assert!(
                !png.windows(4).any(|w| w == chunk),
                "{} chunk present",
                String::from_utf8_lossy(chunk)
            );
        }
    }

    // AC-T3, AC-T5, AC-T6, AC-T7: the pipeline produces the geometry's size.
    #[test]
    fn pipeline_produces_requested_sizes() {
        let source = fixtures::photo(160, 90);
        assert_eq!(run_png(&source, "w=80").dimensions(), (80, 45));
        assert_eq!(run_png(&source, "w=40,h=40").dimensions(), (40, 23));
        assert_eq!(run_png(&source, "w=40,h=40,fit=cover").dimensions(), (40, 40));
        assert_eq!(run_png(&source, "w=40,h=40,fit=fill").dimensions(), (40, 40));
    }

    // AC-T6: cover crops from the horizontal center.
    #[test]
    fn cover_keeps_the_horizontal_center_ac_t6() {
        let mut source = fixtures::solid(160, 90, [255, 0, 0, 255]);
        for x in 35..125 {
            for y in 0..90 {
                source.put_pixel(x, y, Rgba([0, 0, 255, 255]));
            }
        }
        let out = run_png(&source, "w=40,h=40,fit=cover,filter=nearest").to_rgba8();
        assert!(
            out.pixels().all(|p| p.0 == [0, 0, 255, 255]),
            "edges of the source leaked into the crop"
        );
    }

    // AC-T8: premultiplied resizing leaves no dark halo.
    #[test]
    fn transparent_edges_do_not_darken_ac_t8() {
        let mut source = fixtures::solid(64, 64, [0, 0, 0, 0]);
        for x in 0..32 {
            for y in 0..64 {
                source.put_pixel(x, y, Rgba([255, 255, 255, 255]));
            }
        }
        let out = run_png(&source, "w=13").to_rgba8();
        for pixel in out.pixels().filter(|p| p.0[3] > 0 && p.0[3] < 255) {
            assert!(pixel.0[..3].iter().all(|&c| c >= 250), "dark halo pixel {:?}", pixel.0);
        }
        assert!(
            out.pixels().any(|p| p.0[3] > 0 && p.0[3] < 255),
            "expected a partially transparent edge"
        );
    }

    // AC-T31: block averaging premultiplies alpha, so a tenfold PNG shrink leaves no dark halo.
    #[test]
    fn block_averaging_leaves_no_dark_halo_ac_t31() {
        let mut source = fixtures::solid(200, 200, [0, 0, 0, 0]);
        for x in 0..97 {
            for y in 0..200 {
                source.put_pixel(x, y, Rgba([255, 255, 255, 255]));
            }
        }
        let out = run_png(&source, "w=20").to_rgba8();
        let partial: Vec<_> = out.pixels().filter(|p| p.0[3] > 0 && p.0[3] < 255).collect();
        assert!(!partial.is_empty(), "expected a partially transparent edge");
        for pixel in partial {
            assert!(pixel.0[..3].iter().all(|&c| c >= 250), "dark halo pixel {:?}", pixel.0);
        }
    }

    // AC-T9: every filter works, and nearest copies source pixels exactly.
    #[test]
    fn every_filter_produces_output_ac_t9() {
        let source = fixtures::photo(40, 40);
        for filter in [
            "lanczos3",
            "mitchell",
            "catmull-rom",
            "bilinear",
            "hamming",
            "gaussian",
            "box",
            "nearest",
        ] {
            assert_eq!(
                run_png(&source, &format!("w=20,filter={filter}")).dimensions(),
                (20, 20),
                "{filter}"
            );
        }
        let nearest = run_png(&source, "w=20,filter=nearest").to_rgba8();
        for pixel in nearest.pixels() {
            assert!(
                source.pixels().any(|p| p == pixel),
                "nearest invented pixel {:?}",
                pixel.0
            );
        }
    }

    // AC-T12: a pixel radius is multiplied by dpr.
    #[test]
    fn radius_scales_with_dpr_ac_t12() {
        let source = fixtures::solid(200, 100, [0, 0, 0, 255]);
        let single = run_png(&source, "r=16").to_rgba8();
        let double = run_png(&source, "r=16,dpr=2").to_rgba8();
        assert_eq!(single.get_pixel(5, 5).0[3], 255);
        assert_eq!(double.get_pixel(5, 5).0[3], 0);
    }

    // AC-T14: the radius is clamped to half the shorter side.
    #[test]
    fn radius_is_clamped_ac_t14() {
        let out = run_png(&fixtures::solid(100, 40, [0, 0, 0, 255]), "r=500").to_rgba8();
        assert_eq!(out.get_pixel(0, 0).0[3], 0);
        assert_eq!(out.get_pixel(20, 0).0[3], 255);
        assert_eq!(out.get_pixel(50, 20).0[3], 255);
    }

    // AC-T15: corners take the background color.
    #[test]
    fn background_fills_corners_ac_t15() {
        let out = run_png(&fixtures::solid(100, 100, [0, 0, 0, 255]), "r=16,bg=fff").to_rgba8();
        assert_eq!(out.get_pixel(0, 0).0, [255, 255, 255, 255]);
        assert!(out.pixels().all(|p| p.0[3] == 255));
    }

    // AC-T16: a transparent source flattens to the background.
    #[test]
    fn transparent_source_flattens_to_background_ac_t16() {
        let out = run_png(&fixtures::solid(10, 10, [200, 100, 50, 0]), "bg=000").to_rgba8();
        assert!(out.pixels().all(|p| p.0 == [0, 0, 0, 255]));
    }

    // AC-T17
    #[test]
    fn auto_keeps_opaque_jpeg_as_jpeg_ac_t17() {
        let out = run(
            &fixtures::jpeg(&fixtures::photo(40, 40), 90),
            SourceFormat::Jpeg,
            "w=10",
        );
        assert_eq!(out.content_type, "image/jpeg");
        assert_eq!(out.bytes[..3], [0xFF, 0xD8, 0xFF]);
    }

    // AC-T18
    #[test]
    fn auto_turns_rounded_jpeg_into_png_ac_t18() {
        let out = run(
            &fixtures::jpeg(&fixtures::photo(40, 40), 90),
            SourceFormat::Jpeg,
            "r=16",
        );
        assert_eq!(out.content_type, "image/png");
        assert!(out.bytes.starts_with(b"\x89PNG"));
    }

    // AC-T19
    #[test]
    fn auto_keeps_png_as_png_ac_t19() {
        let out = run(&fixtures::png(&fixtures::photo(40, 40)), SourceFormat::Png, "w=10");
        assert_eq!(out.content_type, "image/png");
    }

    // AC-T20
    #[test]
    fn auto_turns_webp_and_gif_into_png_ac_t20() {
        let image = fixtures::photo(20, 20);
        assert_eq!(
            run(&fixtures::webp(&image), SourceFormat::Webp, "w=10").content_type,
            "image/png"
        );
        assert_eq!(
            run(&fixtures::gif(&[image]), SourceFormat::Gif, "w=10").content_type,
            "image/png"
        );
    }

    // AC-T21: lower quality gives a smaller JPEG.
    #[test]
    fn jpeg_quality_controls_size_ac_t21() {
        let source = fixtures::png(&fixtures::photo(128, 128));
        let low = run(&source, SourceFormat::Png, "f=jpeg,q=50");
        let high = run(&source, SourceFormat::Png, "f=jpeg,q=95");
        assert_eq!(low.content_type, "image/jpeg");
        assert!(low.bytes.len() < high.bytes.len());
    }

    // AC-T22: JPEG without a background flattens transparency onto white.
    #[test]
    fn jpeg_flattens_transparency_onto_white_ac_t22() {
        let out = run(
            &fixtures::png(&fixtures::solid(16, 16, [0, 0, 0, 0])),
            SourceFormat::Png,
            "f=jpeg",
        );
        let decoded = fixtures::decode(&out.bytes).to_rgb8();
        assert!(decoded.pixels().all(|p| p.0.iter().all(|&c| c >= 250)), "not white");
    }

    // AC-T23: WebP output is lossless.
    #[test]
    fn webp_is_lossless_ac_t23() {
        let source = fixtures::png(&fixtures::photo(40, 30));
        let webp = run(&source, SourceFormat::Png, "f=webp,r=8");
        let png = run(&source, SourceFormat::Png, "f=png,r=8");
        assert_eq!(webp.content_type, "image/webp");
        assert_eq!(
            fixtures::decode(&webp.bytes).to_rgba8(),
            fixtures::decode(&png.bytes).to_rgba8()
        );
    }

    fn assert_too_large(result: Result<Encoded, ProxyError>, case: &str) {
        let error = result.unwrap_err();
        assert_eq!(error.status(), 422, "{case}");
        assert!(error.message().contains("too large"), "{case}: {}", error.message());
    }

    // AC-S17: an oversized side, too many decoded pixels, or too many declared pixels are rejected
    // from the header, before any pixel buffer exists.
    #[test]
    fn oversized_sources_are_unprocessable_ac_s17() {
        for (width, height, options) in [(16_385, 1, "w=10"), (4001, 4000, "r=16"), (10_001, 10_000, "w=10")] {
            let png = fixtures::png_declaring(width, height);
            assert_too_large(
                transform(&png, SourceFormat::Png, &Options::parse(options).unwrap()),
                &format!("{width}x{height} {options}"),
            );
        }
    }

    // AC-S17: a baseline JPEG or non-interlaced PNG over the decoded limit works when it decodes
    // smaller; a progressive JPEG, a WebP, or a full-size output does not.
    #[test]
    fn reducible_sources_may_exceed_the_decoded_limit_ac_s17() {
        let limits = DecodeLimits {
            side: 16_384,
            decoded_pixels: 10_000,
            reducible_pixels: 1_000_000,
        };
        let image = fixtures::photo(400, 300);
        let small = Options::parse("w=20").unwrap();
        let within = |bytes: &[u8], format, options: &Options| transform_within(bytes, format, options, &limits);

        let png = fixtures::png(&image);
        let out = within(&png, SourceFormat::Png, &small).unwrap();
        assert_eq!(fixtures::decode(&out.bytes).dimensions(), (20, 15));
        let jpeg = fixtures::jpeg(&image, 90);
        let out = within(&jpeg, SourceFormat::Jpeg, &small).unwrap();
        assert_eq!(fixtures::decode(&out.bytes).dimensions(), (20, 15));

        assert_too_large(
            within(&png, SourceFormat::Png, &Options::parse("r=16").unwrap()),
            "full-size png",
        );
        assert_too_large(
            within(&fixtures::jpeg_marked_progressive(&image), SourceFormat::Jpeg, &small),
            "progressive jpeg",
        );
        assert_too_large(within(&fixtures::webp(&image), SourceFormat::Webp, &small), "webp");
    }

    fn mean_difference(a: &RgbaImage, b: &RgbaImage) -> f64 {
        let total: u64 = a
            .as_raw()
            .iter()
            .zip(b.as_raw())
            .map(|(&x, &y)| u64::from(x.abs_diff(y)))
            .sum();
        total as f64 / a.as_raw().len() as f64
    }

    // AC-T29: decoding smaller keeps the output size and stays close to a full-size decode. WebP
    // always decodes at full size (AC-T30), so a lossless WebP of the same pixels is the reference.
    #[test]
    fn reduced_decodes_match_full_decodes_ac_t29() {
        let image = fixtures::photo(600, 400);
        let jpeg = fixtures::jpeg(&image, 90);
        let jpeg_pixels = fixtures::decode(&jpeg).to_rgba8();
        let cases = [
            (fixtures::png(&image), SourceFormat::Png, fixtures::webp(&image)),
            (jpeg, SourceFormat::Jpeg, fixtures::webp(&jpeg_pixels)),
        ];
        for (bytes, format, reference) in cases {
            for options in ["w=60", "w=60,h=60", "w=60,h=60,fit=cover"] {
                let reduced = fixtures::decode(&run(&bytes, format, &format!("{options},f=png")).bytes).to_rgba8();
                let full = fixtures::decode(&run(&reference, SourceFormat::Webp, options).bytes).to_rgba8();
                assert_eq!(reduced.dimensions(), full.dimensions(), "{format:?} {options}");
                let difference = mean_difference(&reduced, &full);
                assert!(
                    difference <= 3.0,
                    "{format:?} {options}: mean difference {difference:.2}"
                );
            }
        }
    }

    // AC-S18: a corrupt source is unprocessable.
    #[test]
    fn corrupt_sources_are_unprocessable_ac_s18() {
        let mut png = fixtures::png(&fixtures::photo(20, 20));
        png.truncate(60);
        let error = transform(&png, SourceFormat::Png, &Options::parse("w=10").unwrap()).unwrap_err();
        assert_eq!(error.status(), 422);
    }
}
