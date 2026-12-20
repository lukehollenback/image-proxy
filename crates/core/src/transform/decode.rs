//! Decoding, at reduced size where the output allows it (spec §4.3 AC-S17, §5.7).

use std::io::Cursor;

use image::metadata::Orientation;
use image::{DynamicImage, ImageDecoder, ImageReader, Limits as ImageLimits, RgbImage, RgbaImage};
use zune_jpeg::JpegScale;
use zune_jpeg::zune_core::bytestream::ZCursor;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;

use super::geometry::{Geometry, geometry};
use crate::error::ProxyError;
use crate::options::{Filter, Options};
use crate::sniff::SourceFormat;

/// How big a source may be (AC-S17, D14, D17).
#[derive(Debug, Clone, Copy)]
pub struct DecodeLimits {
    /// The widest or tallest a source may declare.
    pub side: u32,
    /// The most pixels a decode may produce.
    pub decoded_pixels: u64,
    /// The most pixels a source decoded at reduced size may declare.
    pub reducible_pixels: u64,
}

/// The limits every request runs under.
pub const DECODE_LIMITS: DecodeLimits = DecodeLimits {
    side: 16_384,
    decoded_pixels: 16_000_000,
    reducible_pixels: 100_000_000,
};

/// How much larger than the output the decoded region must stay on each axis (D17).
const REDUCING_GAP: f64 = 2.0;

/// The JPEG scales the decoder's reduced inverse DCT offers, smallest first, as denominators.
const JPEG_SCALES: [(u32, JpegScale); 3] = [(8, JpegScale::Eighth), (4, JpegScale::Quarter), (2, JpegScale::Half)];

/// A decoded image, upright, and the output geometry in its coordinates.
pub struct Decoded {
    pub image: DynamicImage,
    pub target: Geometry,
}

/// What a source's header says, read before any pixel buffer exists.
struct Header {
    width: u32,
    height: u32,
    orientation: Orientation,
    kind: Kind,
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    /// Baseline or progressive DCT JPEG, which can decode at reduced scale.
    Jpeg { progressive: bool },
    /// Non-interlaced PNG, which can stream rows.
    StreamablePng,
    /// Anything decoded at full size only.
    Other,
}

/// How a source will be decoded.
#[derive(Clone, Copy)]
enum Plan {
    Full,
    Jpeg(JpegScale),
    PngBlocks(u32),
}

impl Header {
    fn upright_size(&self) -> (u32, u32) {
        match self.orientation {
            Orientation::Rotate90
            | Orientation::Rotate270
            | Orientation::Rotate90FlipH
            | Orientation::Rotate270FlipH => (self.height, self.width),
            _ => (self.width, self.height),
        }
    }
}

fn undecodable(error: impl std::fmt::Display) -> ProxyError {
    ProxyError::Unprocessable(format!("the source image could not be decoded: {error}"))
}

fn too_large(limits: &DecodeLimits) -> ProxyError {
    ProxyError::Unprocessable(format!(
        "the source image is too large; the limit is {} megapixels decoded and {} pixels per side, and baseline JPEG and non-interlaced PNG sources up to {} megapixels work when the output is small enough to decode them smaller",
        limits.decoded_pixels / 1_000_000,
        limits.side,
        limits.reducible_pixels / 1_000_000
    ))
}

fn image_error(error: image::ImageError) -> ProxyError {
    undecodable(error)
}

fn read_header(bytes: &[u8], format: SourceFormat) -> Result<Header, ProxyError> {
    match format {
        SourceFormat::Jpeg => {
            let mut decoder = zune_decoder(bytes, DecoderOptions::default());
            decoder.decode_headers().map_err(undecodable)?;
            let info = decoder
                .info()
                .ok_or_else(|| undecodable("the JPEG header has no frame"))?;
            let orientation = decoder
                .exif()
                .and_then(|exif| Orientation::from_exif_chunk(exif))
                .unwrap_or(Orientation::NoTransforms);
            // Lossless JPEG has no DCT to reduce.
            let kind = if info.sof.is_lossless() {
                Kind::Other
            } else {
                Kind::Jpeg {
                    progressive: info.sof.is_progressive(),
                }
            };
            Ok(Header {
                width: u32::from(info.width),
                height: u32::from(info.height),
                orientation,
                kind,
            })
        }
        SourceFormat::Png => {
            let reader = png::Decoder::new(Cursor::new(bytes)).read_info().map_err(undecodable)?;
            let info = reader.info();
            let orientation = info
                .exif_metadata
                .as_deref()
                .and_then(Orientation::from_exif_chunk)
                .unwrap_or(Orientation::NoTransforms);
            Ok(Header {
                width: info.width,
                height: info.height,
                orientation,
                kind: if info.interlaced {
                    Kind::Other
                } else {
                    Kind::StreamablePng
                },
            })
        }
        SourceFormat::Gif | SourceFormat::Webp => {
            let mut decoder = ImageReader::with_format(Cursor::new(bytes), format.image_format())
                .into_decoder()
                .map_err(image_error)?;
            let (width, height) = decoder.dimensions();
            let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
            Ok(Header {
                width,
                height,
                orientation,
                kind: Kind::Other,
            })
        }
    }
}

/// The largest whole-number reduction that keeps the decoded region at least `REDUCING_GAP`
/// times the output on each axis (spec §5.7).
fn reduction_factor(width: u32, height: u32, target: &Geometry) -> u32 {
    let (region_width, region_height) = match target.crop {
        Some((_, _, crop_width, crop_height)) => (crop_width, crop_height),
        None => (f64::from(width), f64::from(height)),
    };
    let ratio = (region_width / f64::from(target.width)).min(region_height / f64::from(target.height));
    ((ratio / REDUCING_GAP).floor() as u32).max(1)
}

fn plan(header: &Header, factor: u32, limits: &DecodeLimits) -> Plan {
    match header.kind {
        Kind::Jpeg { progressive } => {
            // §5.7, D17: half scale is slower than full size for baseline JPEG, so only use it to fit.
            let full_fits = u64::from(header.width) * u64::from(header.height) <= limits.decoded_pixels;
            JPEG_SCALES
                .iter()
                .find(|&&(denominator, _)| denominator <= factor && (denominator > 2 || progressive || !full_fits))
                .map_or(Plan::Full, |&(_, scale)| Plan::Jpeg(scale))
        }
        Kind::StreamablePng if factor > 1 => Plan::PngBlocks(factor),
        Kind::StreamablePng | Kind::Other => Plan::Full,
    }
}

/// The pixels a plan holds in memory, for AC-S17.
fn counted_pixels(header: &Header, plan: Plan) -> u64 {
    let (width, height) = (u64::from(header.width), u64::from(header.height));
    match (plan, header.kind) {
        // D14: a progressive decoder keeps every coefficient at full size.
        (Plan::Full, _) | (Plan::Jpeg(_), Kind::Jpeg { progressive: true }) => width * height,
        (Plan::Jpeg(scale), _) => {
            let (numerator, denominator) = (scale.numerator() as u64, scale.denominator() as u64);
            (width * numerator).div_ceil(denominator) * (height * numerator).div_ceil(denominator)
        }
        (Plan::PngBlocks(k), _) => width.div_ceil(u64::from(k)) * height.div_ceil(u64::from(k)),
    }
}

fn zune_decoder(bytes: &[u8], options: DecoderOptions) -> zune_jpeg::JpegDecoder<ZCursor<&[u8]>> {
    // Header limits are enforced by AC-S17, not the decoder; strict mode off matches what browsers accept.
    let options = options
        .set_strict_mode(false)
        .set_max_width(usize::MAX)
        .set_max_height(usize::MAX);
    zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(bytes), options)
}

/// Shrink-on-load → the JPEG decoder's reduced inverse DCT produces the smaller image directly.
fn decode_jpeg_scaled(bytes: &[u8], scale: JpegScale) -> Result<DynamicImage, ProxyError> {
    let options = DecoderOptions::default()
        .jpeg_set_out_colorspace(ColorSpace::RGB)
        .jpeg_set_scale(scale);
    let mut decoder = zune_decoder(bytes, options);
    let raw = decoder.decode().map_err(undecodable)?;
    let (width, height) = decoder
        .output_dimensions()
        .ok_or_else(|| undecodable("the JPEG has no dimensions"))?;
    RgbImage::from_raw(width as u32, height as u32, raw)
        .map(DynamicImage::ImageRgb8)
        .ok_or_else(|| undecodable("the decoded JPEG has the wrong size"))
}

/// Adds one row of `C`-channel pixels to per-column sums of red, green, blue, and alpha, with
/// colors premultiplied when there is an alpha channel (C = 2 or 4). Column-wise adds vectorize;
/// columns are combined into blocks once per band. A column sum stays under k × 255 × 255, which
/// fits `u32` for any k under the 16384-pixel side limit.
fn accumulate_row<const C: usize>(data: &[u8], columns: &mut [[u32; 4]]) {
    for (pixel, column) in data.as_chunks::<C>().0.iter().zip(columns) {
        let (r, g, b, a) = match C {
            1 => (pixel[0], pixel[0], pixel[0], 255),
            2 => (pixel[0], pixel[0], pixel[0], pixel[1]),
            3 => (pixel[0], pixel[1], pixel[2], 255),
            _ => (pixel[0], pixel[1], pixel[2], pixel[3]),
        };
        let weight = if matches!(C, 2 | 4) { u32::from(a) } else { 1 };
        column[0] += u32::from(r) * weight;
        column[1] += u32::from(g) * weight;
        column[2] += u32::from(b) * weight;
        column[3] += u32::from(a);
    }
}

/// Streams PNG rows and averages each k×k block into one pixel, premultiplying alpha so transparent
/// pixels don't darken their neighbors (spec §5.7, AC-T31). Only one row of sums is ever held.
fn decode_png_blocks(bytes: &[u8], k: u32) -> Result<DynamicImage, ProxyError> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().map_err(undecodable)?;
    let (width, height) = (reader.info().width, reader.info().height);
    let (color, _) = reader.output_color_type();
    let channels = color.samples();
    let alpha = matches!(color, png::ColorType::GrayscaleAlpha | png::ColorType::Rgba);

    let k = k as usize;
    let (width, height) = (width as usize, height as usize);
    let (out_width, out_height) = (width.div_ceil(k), height.div_ceil(k));
    let out_channels = if alpha { 4 } else { 3 };
    let mut out = Vec::with_capacity(out_width * out_height * out_channels);
    let mut columns = vec![[0u32; 4]; width];
    let mut band_rows = 0;
    let mut row_index = 0;

    while let Some(row) = reader.next_row().map_err(undecodable)? {
        let data = row.data();
        match channels {
            1 => accumulate_row::<1>(data, &mut columns),
            2 => accumulate_row::<2>(data, &mut columns),
            3 => accumulate_row::<3>(data, &mut columns),
            _ => accumulate_row::<4>(data, &mut columns),
        }
        band_rows += 1;
        row_index += 1;
        if band_rows == k || row_index == height {
            for block in columns.chunks(k) {
                let mut sum = [0u64; 4];
                for column in block {
                    for (total, &value) in sum.iter_mut().zip(column) {
                        *total += u64::from(value);
                    }
                }
                let count = (block.len() * band_rows) as u64;
                if alpha {
                    // A fully transparent block has no color to keep.
                    match std::num::NonZeroU64::new(sum[3]) {
                        None => out.extend_from_slice(&[0, 0, 0, 0]),
                        Some(total) => {
                            for &channel in &sum[..3] {
                                out.push(((channel + total.get() / 2) / total) as u8);
                            }
                            out.push(((total.get() + count / 2) / count) as u8);
                        }
                    }
                } else {
                    for &channel in &sum[..3] {
                        out.push(((channel + count / 2) / count) as u8);
                    }
                }
            }
            columns.fill([0; 4]);
            band_rows = 0;
        }
    }
    if row_index != height {
        return Err(undecodable("the PNG ended early"));
    }

    let (out_width, out_height) = (out_width as u32, out_height as u32);
    let image = if alpha {
        RgbaImage::from_raw(out_width, out_height, out).map(DynamicImage::ImageRgba8)
    } else {
        RgbImage::from_raw(out_width, out_height, out).map(DynamicImage::ImageRgb8)
    };
    image.ok_or_else(|| undecodable("the averaged PNG has the wrong size"))
}

fn decode_full(bytes: &[u8], format: SourceFormat, limits: &DecodeLimits) -> Result<DynamicImage, ProxyError> {
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format.image_format());
    let mut image_limits = ImageLimits::default();
    image_limits.max_image_width = Some(limits.side);
    image_limits.max_image_height = Some(limits.side);
    // One 16-bit RGBA buffer of the largest allowed decode.
    image_limits.max_alloc = Some(limits.decoded_pixels * 8);
    reader.limits(image_limits);
    DynamicImage::from_decoder(reader.into_decoder().map_err(image_error)?).map_err(|error| match error {
        image::ImageError::Limits(_) => too_large(limits),
        other => image_error(other),
    })
}

/// Decodes the source upright, as small as the output allows, and returns the output geometry
/// in the decoded image's coordinates (AC-S17, AC-S18, AC-T1, spec §5.7).
pub fn decode(
    bytes: &[u8],
    format: SourceFormat,
    options: &Options,
    limits: &DecodeLimits,
) -> Result<Decoded, ProxyError> {
    let header = read_header(bytes, format)?;
    if header.width > limits.side || header.height > limits.side {
        return Err(too_large(limits));
    }
    let (width, height) = header.upright_size();
    let target = geometry(width, height, options)?;

    // AC-T9: nearest must copy source pixels, so it never averages them.
    let factor = match options.filter {
        Filter::Nearest => 1,
        _ => reduction_factor(width, height, &target),
    };
    let plan = plan(&header, factor, limits);
    let declared = u64::from(header.width) * u64::from(header.height);
    if counted_pixels(&header, plan) > limits.decoded_pixels || declared > limits.reducible_pixels {
        return Err(too_large(limits));
    }

    let mut image = match plan {
        Plan::Full => decode_full(bytes, format, limits)?,
        Plan::Jpeg(scale) => decode_jpeg_scaled(bytes, scale)?,
        Plan::PngBlocks(k) => decode_png_blocks(bytes, k)?,
    };
    image.apply_orientation(header.orientation);

    // Map the crop into the decoded image's coordinates; the output size stays the same.
    let (scale_x, scale_y) = (
        f64::from(image.width()) / f64::from(width),
        f64::from(image.height()) / f64::from(height),
    );
    let target = Geometry {
        crop: target
            .crop
            .map(|(left, top, w, h)| (left * scale_x, top * scale_y, w * scale_x, h * scale_y)),
        ..target
    };
    Ok(Decoded { image, target })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures;
    use image::GenericImageView;

    fn decoded_size(bytes: &[u8], format: SourceFormat, options: &str) -> (u32, u32) {
        decode(bytes, format, &Options::parse(options).unwrap(), &DECODE_LIMITS)
            .unwrap()
            .image
            .dimensions()
    }

    // AC-T27: JPEG shrink-on-load picks the smallest scale that keeps a 2× margin, and half scale
    // only for progressive sources or to fit the decode limit.
    #[test]
    fn jpeg_decodes_at_reduced_scale_ac_t27() {
        let jpeg = fixtures::jpeg(&fixtures::photo(1600, 1200), 90);
        assert_eq!(decoded_size(&jpeg, SourceFormat::Jpeg, "w=100"), (200, 150));
        assert_eq!(decoded_size(&jpeg, SourceFormat::Jpeg, "w=200"), (400, 300));
        assert_eq!(decoded_size(&jpeg, SourceFormat::Jpeg, "w=400"), (1600, 1200));
        assert_eq!(decoded_size(&jpeg, SourceFormat::Jpeg, "w=500"), (1600, 1200));

        let tight = DecodeLimits {
            decoded_pixels: 1_000_000,
            ..DECODE_LIMITS
        };
        let decoded = decode(&jpeg, SourceFormat::Jpeg, &Options::parse("w=400").unwrap(), &tight).unwrap();
        assert_eq!(decoded.image.dimensions(), (800, 600));

        let progressive = read_header(
            &fixtures::jpeg_marked_progressive(&fixtures::photo(1600, 1200)),
            SourceFormat::Jpeg,
        )
        .unwrap();
        assert!(matches!(
            plan(&progressive, 2, &DECODE_LIMITS),
            Plan::Jpeg(JpegScale::Half)
        ));
    }

    // AC-T28: a streamed PNG is averaged in k×k blocks.
    #[test]
    fn png_decodes_as_block_averages_ac_t28() {
        let source = fixtures::photo(1000, 600);
        let decoded = decode(
            &fixtures::png(&source),
            SourceFormat::Png,
            &Options::parse("w=100").unwrap(),
            &DECODE_LIMITS,
        )
        .unwrap()
        .image
        .to_rgba8();
        assert_eq!(decoded.dimensions(), (200, 120));
        for (bx, by) in [(0, 0), (37, 81), (199, 119)] {
            let mut sums = [0u32; 4];
            for y in by * 5..by * 5 + 5 {
                for x in bx * 5..bx * 5 + 5 {
                    for (sum, &channel) in sums.iter_mut().zip(&source.get_pixel(x, y).0) {
                        *sum += u32::from(channel);
                    }
                }
            }
            let expected = sums.map(|sum| ((sum + 12) / 25) as u8);
            assert_eq!(decoded.get_pixel(bx, by).0, expected, "block ({bx}, {by})");
        }
    }

    // AC-T30: nearest, interlaced PNG, GIF, and WebP decode at full size.
    #[test]
    fn some_sources_always_decode_at_full_size_ac_t30() {
        let jpeg = fixtures::jpeg(&fixtures::photo(1600, 1200), 90);
        assert_eq!(
            decoded_size(&jpeg, SourceFormat::Jpeg, "w=100,filter=nearest"),
            (1600, 1200)
        );

        let image = fixtures::photo(64, 64);
        assert_eq!(decoded_size(&fixtures::png(&image), SourceFormat::Png, "w=8"), (16, 16));
        assert_eq!(
            decoded_size(&fixtures::interlaced_png(&image), SourceFormat::Png, "w=8"),
            (64, 64)
        );
        assert_eq!(
            decoded_size(&fixtures::gif(std::slice::from_ref(&image)), SourceFormat::Gif, "w=8"),
            (64, 64)
        );
        assert_eq!(
            decoded_size(&fixtures::webp(&image), SourceFormat::Webp, "w=8"),
            (64, 64)
        );
    }

    // AC-T30: the hand-built interlaced fixture decodes to the image it was built from.
    #[test]
    fn interlaced_fixture_round_trips() {
        let image = fixtures::photo(21, 13);
        assert_eq!(fixtures::decode(&fixtures::interlaced_png(&image)).to_rgba8(), image);
    }
}
