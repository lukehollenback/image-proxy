//! The transform pipeline: decode → orient → resize → round → flatten → encode (spec §5), within
//! the memory budget (spec §4.4).

mod corners;
mod decode;
mod encode;
mod geometry;
mod memory;

use fast_image_resize as fr;
use image::{DynamicImage, RgbImage, RgbaImage};

use self::corners::{Corners, scaled_alpha};
use self::encode::{PngSource, WebpSource};
use crate::error::ProxyError;
use crate::options::{Filter, Format, Options, Rgb};
use crate::sniff::SourceFormat;

pub use decode::{DECODE_LIMITS, DecodeLimits};
pub use geometry::{Geometry, geometry};
pub use memory::{HOST_BODY_COPIES, MEMORY_BUDGET, MemoryEstimate};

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

/// Resizes with alpha premultiplied, so transparent edges don't darken (spec §5.2, AC-T8). The
/// source is premultiplied in place and released before the output is divided back (AC-S22).
/// Nearest copies pixels, so it needs no premultiplying.
fn resize(pixels: Pixels, target: &Geometry, filter: Filter) -> Result<Pixels, ProxyError> {
    let (width, height) = pixels.dimensions();
    let (pixel_type, buffer) = match pixels {
        Pixels::Rgb(image) => (fr::PixelType::U8x3, image.into_raw()),
        Pixels::Rgba(image) => (fr::PixelType::U8x4, image.into_raw()),
    };
    let premultiply = pixel_type == fr::PixelType::U8x4 && filter != Filter::Nearest;
    let mul_div = fr::MulDiv::new();
    let mut source = fr::images::Image::from_vec_u8(width, height, buffer, pixel_type).map_err(resize_error)?;
    if premultiply {
        mul_div.multiply_alpha_inplace(&mut source).map_err(resize_error)?;
    }
    let mut output = fr::images::Image::new(target.width, target.height, pixel_type);
    let mut options = fr::ResizeOptions::new()
        .resize_alg(resize_algorithm(filter))
        .use_alpha(false);
    if let Some((left, top, crop_width, crop_height)) = target.crop {
        options = options.crop(left, top, crop_width, crop_height);
    }
    fr::Resizer::new()
        .resize(&source, &mut output, &options)
        .map_err(resize_error)?;
    drop(source);
    if premultiply {
        mul_div.divide_alpha_inplace(&mut output).map_err(resize_error)?;
    }

    let raw = output.into_vec();
    let rebuilt = match pixel_type {
        fr::PixelType::U8x3 => RgbImage::from_raw(target.width, target.height, raw).map(Pixels::Rgb),
        _ => RgbaImage::from_raw(target.width, target.height, raw).map(Pixels::Rgba),
    };
    rebuilt.ok_or_else(|| resize_error("the resized buffer has the wrong size"))
}

/// Composites one straight-alpha color channel over an opaque background channel (spec §5.4).
fn over(channel: u8, alpha: u8, background: u8) -> u8 {
    let alpha = u32::from(alpha);
    ((u32::from(channel) * alpha + u32::from(background) * (255 - alpha) + 127) / 255) as u8
}

/// Composites straight-alpha RGBA over an opaque color, reusing the RGBA buffer for the RGB result
/// (spec §5.4, AC-S22). Pixel `i` is read whole before bytes `3i..3i + 3` are written, and those
/// never reach pixel `i + 1`.
fn flatten(image: RgbaImage, Rgb(background): Rgb) -> RgbImage {
    let (width, height) = image.dimensions();
    let mut raw = image.into_raw();
    let pixels = raw.len() / 4;
    for i in 0..pixels {
        let [r, g, b, a] = [raw[4 * i], raw[4 * i + 1], raw[4 * i + 2], raw[4 * i + 3]];
        raw[3 * i] = over(r, a, background[0]);
        raw[3 * i + 1] = over(g, a, background[1]);
        raw[3 * i + 2] = over(b, a, background[2]);
    }
    raw.truncate(pixels * 3);
    RgbImage::from_raw(width, height, raw).expect("the buffer holds every pixel")
}

/// Rounds an opaque image's corners straight onto a background, in place (spec §5.3, §5.4).
fn round_onto(image: &mut RgbImage, corners: &Corners, Rgb(background): Rgb) {
    for y in 0..image.height() {
        corners.for_each_partial(y, |x, c| {
            let alpha = scaled_alpha(255, c);
            let pixel = image.get_pixel_mut(x, y);
            for (channel, &back) in pixel.0.iter_mut().zip(&background) {
                *channel = over(*channel, alpha, back);
            }
        });
    }
}

/// What the encoder receives once corners and background are applied.
enum Finished {
    Rgb(RgbImage),
    Rgba(RgbaImage),
    /// An opaque image whose corners the PNG encoder cuts row by row (AC-S22).
    RoundedRgb(RgbImage, Corners),
}

/// Rounds corners and flattens, in place, into what `format` takes (spec §5.3–§5.5).
fn finish(pixels: Pixels, corners: Option<Corners>, background: Option<Rgb>, format: Format) -> Finished {
    // JPEG has no alpha channel, so transparency is flattened onto white (spec §5.5, AC-T22).
    let background = match format {
        Format::Jpeg => Some(background.unwrap_or(Rgb([255, 255, 255]))),
        _ => background,
    };
    match (pixels, corners, background) {
        (Pixels::Rgb(mut image), Some(corners), Some(background)) => {
            round_onto(&mut image, &corners, background);
            Finished::Rgb(image)
        }
        (Pixels::Rgb(image), None, _) => Finished::Rgb(image),
        (Pixels::Rgb(image), Some(corners), None) => match format {
            Format::Webp => {
                let mut rgba = DynamicImage::ImageRgb8(image).into_rgba8();
                corners.round(&mut rgba);
                Finished::Rgba(rgba)
            }
            _ => Finished::RoundedRgb(image, corners),
        },
        (Pixels::Rgba(mut image), corners, background) => {
            if let Some(corners) = &corners {
                corners.round(&mut image);
            }
            match background {
                Some(background) => Finished::Rgb(flatten(image, background)),
                // An opaque image needs no alpha channel (D14).
                None if image.pixels().all(|p| p.0[3] == 255) => Finished::Rgb(flatten(image, Rgb([0, 0, 0]))),
                None => Finished::Rgba(image),
            }
        }
    }
}

fn too_much_memory(estimate: u64, budget: u64) -> ProxyError {
    const MIB: u64 = 1 << 20;
    ProxyError::Unprocessable(format!(
        "the request needs too much memory: about {} MiB, over the {} MiB budget; request a smaller size or a smaller source",
        estimate.div_ceil(MIB),
        budget / MIB
    ))
}

/// Estimates a transform's memory from the source's header alone, for AC-S20's test.
pub fn estimate(bytes: &[u8], format: SourceFormat, options: &Options) -> Result<MemoryEstimate, ProxyError> {
    let prepared = decode::prepare(bytes, format, options, &DECODE_LIMITS)?;
    Ok(MemoryEstimate::new(&prepared, bytes.len() as u64, options))
}

/// Transforms a supported, still source image as the options ask (spec §5.1), taking the source
/// bytes so they can be released once decoded (AC-S22). Output carries no metadata, because the
/// encoders write none (AC-T2).
pub fn transform(bytes: Vec<u8>, format: SourceFormat, options: &Options) -> Result<Encoded, ProxyError> {
    transform_within(bytes, format, options, &DECODE_LIMITS, MEMORY_BUDGET)
}

/// `transform` under the given limits and memory budget, for tests and profiling.
pub fn transform_within(
    bytes: Vec<u8>,
    format: SourceFormat,
    options: &Options,
    limits: &DecodeLimits,
    budget: u64,
) -> Result<Encoded, ProxyError> {
    let prepared = decode::prepare(&bytes, format, options, limits)?;
    let estimate = MemoryEstimate::new(&prepared, bytes.len() as u64, options);
    if estimate.request_peak(0) > budget {
        // AC-S19.
        return Err(too_much_memory(estimate.request_peak(0), budget));
    }
    // AC-S21.
    let cap = estimate.encoded_allowance(budget);

    let decode::Decoded { image, target } = decode::decode(bytes, format, prepared, limits)?;
    let mut pixels = match image {
        DynamicImage::ImageRgb8(image) => Pixels::Rgb(image),
        DynamicImage::ImageRgba8(image) => Pixels::Rgba(image),
        _ => unreachable!("decode returns 8-bit RGB or RGBA"),
    };
    let (decoded_width, decoded_height) = pixels.dimensions();
    if !target.is_identity(decoded_width, decoded_height) {
        pixels = resize(pixels, &target, options.filter)?;
    }

    let corners = Corners::new(
        target.width,
        target.height,
        options.radius_pixels(target.width, target.height),
    );
    let opaque = match &pixels {
        Pixels::Rgb(_) => true,
        Pixels::Rgba(image) => image.pixels().all(|p| p.0[3] == 255),
    };
    let transparent = options.background.is_none() && (corners.is_some() || !opaque);
    // D9: auto keeps JPEG only for opaque JPEG sources; everything else stays crisp as PNG.
    let output = match options.format {
        Format::Auto if format == SourceFormat::Jpeg && !transparent => Format::Jpeg,
        Format::Auto => Format::Png,
        explicit => explicit,
    };

    // Each arm releases its image before the chunks are joined (spec §4.4).
    let (chunks, content_type) = match (output, finish(pixels, corners, options.background, output)) {
        (Format::Jpeg, Finished::Rgb(image)) => (encode::jpeg(&image, options.quality, cap)?, "image/jpeg"),
        (Format::Webp, Finished::Rgb(image)) => (encode::webp(WebpSource::Rgb(&image), cap)?, "image/webp"),
        (Format::Webp, Finished::Rgba(image)) => (encode::webp(WebpSource::Rgba(&image), cap)?, "image/webp"),
        (Format::Png, Finished::Rgb(image)) => (encode::png(PngSource::Rgb(&image), cap)?, "image/png"),
        (Format::Png, Finished::Rgba(image)) => (encode::png(PngSource::Rgba(&image), cap)?, "image/png"),
        (Format::Png, Finished::RoundedRgb(image, corners)) => {
            (encode::png(PngSource::RoundedRgb(&image, &corners), cap)?, "image/png")
        }
        _ => unreachable!("finish gives each format a layout it takes"),
    };
    Ok(Encoded {
        bytes: chunks.into_bytes(),
        content_type,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures;
    use image::{GenericImageView, Rgba};

    fn run(bytes: &[u8], format: SourceFormat, options: &str) -> Encoded {
        transform(bytes.to_vec(), format, &Options::parse(options).unwrap()).unwrap()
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
                transform(png.clone(), SourceFormat::Png, &Options::parse(options).unwrap()),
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
        let within = |bytes: &[u8], format, options: &Options| {
            transform_within(bytes.to_vec(), format, options, &limits, MEMORY_BUDGET)
        };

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
        let error = transform(png, SourceFormat::Png, &Options::parse("w=10").unwrap()).unwrap_err();
        assert_eq!(error.status(), 422);
    }

    // AC-S19: a request whose estimate exceeds the budget is refused from the header alone. The
    // source declares its size but holds no pixels, so a decode would fail differently.
    #[test]
    fn requests_over_the_budget_are_refused_before_decoding_ac_s19() {
        let header_only = fixtures::png_declaring(3900, 3900);
        let error = transform(header_only, SourceFormat::Png, &Options::parse("w=3000").unwrap()).unwrap_err();
        assert_eq!(error.status(), 422);
        assert!(error.message().contains("too much memory"), "{}", error.message());

        let source = fixtures::png(&fixtures::photo(40, 30));
        let options = Options::parse("w=20").unwrap();
        let needed = estimate(&source, SourceFormat::Png, &options).unwrap().request_peak(0);
        let refused = transform_within(source.clone(), SourceFormat::Png, &options, &DECODE_LIMITS, needed - 1);
        assert!(refused.unwrap_err().message().contains("too much memory"));
        assert!(transform_within(source, SourceFormat::Png, &options, &DECODE_LIMITS, needed + 100_000).is_ok());
    }

    // AC-S21: output that encodes larger than the budget leaves is refused, not held.
    #[test]
    fn output_past_the_allowance_is_refused_ac_s21() {
        let source = fixtures::png(&fixtures::photo(400, 300));
        let options = Options::parse("r=16").unwrap();
        let estimate = estimate(&source, SourceFormat::Png, &options).unwrap();
        // Room for about 10 KB of output; the noisy photo encodes to far more.
        let budget = estimate.request_peak(10_000);
        assert!(estimate.encoded_allowance(budget) < 20_000);
        let error = transform_within(source, SourceFormat::Png, &options, &DECODE_LIMITS, budget).unwrap_err();
        assert_eq!(error.status(), 422);
        assert!(
            error.message().contains("output image is too large"),
            "{}",
            error.message()
        );
    }
}
