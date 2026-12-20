//! Decoding, at reduced size where the output allows it (spec §4.3 AC-S17, §4.4, §5.7).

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

/// Bytes the estimate allows for a decoder's fixed-size state: tables, windows, and row buffers.
const DECODER_STATE_BYTES: u64 = 1 << 20;

/// A decoded image, upright, as 8-bit RGB or RGBA, and the output geometry in its coordinates.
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
    /// DCT or lossless JPEG. Only DCT JPEGs can decode at reduced scale.
    Jpeg {
        progressive: bool,
        lossless: bool,
        components: u8,
    },
    /// PNG. Only non-interlaced PNGs stream rows.
    Png {
        interlaced: bool,
        alpha: bool,
        /// Bytes per pixel once palettes and low bit depths are expanded, at the stored depth.
        expanded_bytes: u8,
    },
    Gif,
    Webp {
        alpha: bool,
    },
}

/// How a source will be decoded.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Plan {
    /// zune-jpeg, at full size or at a reduced scale.
    Jpeg(Option<JpegScale>),
    /// PNG rows streamed and averaged in k×k blocks; k = 1 copies them.
    PngRows(u32),
    /// The image crate, at full size.
    Image,
}

/// A source whose header has been read and whose decode is planned, before any pixels exist.
pub struct Prepared {
    header: Header,
    plan: Plan,
    /// The source's size once upright.
    upright: (u32, u32),
    /// The output geometry, in upright source coordinates.
    pub target: Geometry,
}

impl Header {
    fn upright_size(&self) -> (u32, u32) {
        if self.rotates() {
            (self.height, self.width)
        } else {
            (self.width, self.height)
        }
    }

    /// Whether orienting swaps the axes, which needs a second buffer.
    fn rotates(&self) -> bool {
        matches!(
            self.orientation,
            Orientation::Rotate90 | Orientation::Rotate270 | Orientation::Rotate90FlipH | Orientation::Rotate270FlipH
        )
    }

    fn declared_pixels(&self) -> u64 {
        u64::from(self.width) * u64::from(self.height)
    }
}

impl Prepared {
    /// The decoder's output size, before orientation.
    fn decoded_size(&self) -> (u64, u64) {
        let (width, height) = (u64::from(self.header.width), u64::from(self.header.height));
        match self.plan {
            Plan::Jpeg(Some(scale)) => {
                let (numerator, denominator) = (scale.numerator() as u64, scale.denominator() as u64);
                (
                    (width * numerator).div_ceil(denominator),
                    (height * numerator).div_ceil(denominator),
                )
            }
            Plan::PngRows(k) => (width.div_ceil(u64::from(k)), height.div_ceil(u64::from(k))),
            Plan::Jpeg(None) | Plan::Image => (width, height),
        }
    }

    /// Pixels the decode produces.
    pub fn decoded_pixels(&self) -> u64 {
        let (width, height) = self.decoded_size();
        width * height
    }

    /// The decoded size, once upright.
    pub fn decoded_upright_size(&self) -> (u64, u64) {
        let (width, height) = self.decoded_size();
        if self.header.rotates() {
            (height, width)
        } else {
            (width, height)
        }
    }

    /// Whether the decoded image is resampled: it isn't when it is already the output, uncropped.
    pub fn resizes(&self) -> bool {
        let (width, height) = self.decoded_upright_size();
        !self.target.is_identity(width as u32, height as u32)
    }

    /// 3 for RGB, 4 for RGBA.
    pub fn channels(&self) -> u64 {
        match self.header.kind {
            Kind::Jpeg { .. } => 3,
            Kind::Png { alpha, .. } | Kind::Webp { alpha } => 3 + u64::from(alpha),
            Kind::Gif => 4,
        }
    }

    /// The decoded image's size in bytes.
    pub fn decoded_bytes(&self) -> u64 {
        self.decoded_pixels() * self.channels()
    }

    /// The most heap decoding holds at once, the source bytes included (spec §4.4). Calibrated
    /// against measured peaks by AC-S20's test.
    pub fn decode_peak(&self, source_bytes: u64) -> u64 {
        let pixels = self.decoded_pixels();
        let image = self.decoded_bytes();
        let source_width = u64::from(self.header.width);
        let padded = |value: u32| u64::from(value).div_ceil(16) * 16;
        let (decoding, converting) = match (self.header.kind, self.plan) {
            (
                Kind::Jpeg {
                    progressive,
                    components,
                    ..
                },
                Plan::Jpeg(scale),
            ) => {
                // A progressive decoder keeps a 16-bit coefficient per source sample (D14).
                let coefficients = if progressive {
                    2 * u64::from(components) * padded(self.header.width) * padded(self.header.height)
                } else {
                    0
                };
                // Reduced scale rebuilds each component into its own 16-bit plane first.
                let planes = if scale.is_some() {
                    2 * u64::from(components) * pixels
                } else {
                    0
                };
                let rows = 64 * source_width * u64::from(components);
                (image + coefficients + planes + rows, 0)
            }
            (Kind::Png { .. }, Plan::PngRows(_)) => (image + 48 * source_width, 0),
            (
                Kind::Png {
                    expanded_bytes, alpha, ..
                },
                Plan::Image,
            ) => {
                let native = pixels * u64::from(expanded_bytes);
                let converted = expanded_bytes != 3 + u8::from(alpha);
                (native, if converted { native + image } else { 0 })
            }
            // The GIF decoder fills a frame buffer and an index buffer beside the output.
            (Kind::Gif, Plan::Image) => (image * 2 + pixels, 0),
            // WebP keeps the encoded chunk, color planes, and an alpha plane beside the output.
            (Kind::Webp { .. }, Plan::Image) => (source_bytes + image + 6 * pixels, 0),
            _ => unreachable!("every plan matches its kind"),
        };
        let decode = source_bytes + decoding + DECODER_STATE_BYTES;
        // The source is released before conversion and orientation.
        let rotate = if self.header.rotates() { 2 * image } else { image };
        decode.max(converting).max(rotate)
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
            Ok(Header {
                width: u32::from(info.width),
                height: u32::from(info.height),
                orientation,
                kind: Kind::Jpeg {
                    progressive: info.sof.is_progressive(),
                    lossless: info.sof.is_lossless(),
                    components: info.components,
                },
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
            let transparency = info.trns.is_some();
            let channels: u8 = match info.color_type {
                png::ColorType::Grayscale => 1 + u8::from(transparency),
                png::ColorType::GrayscaleAlpha => 2,
                png::ColorType::Rgb | png::ColorType::Indexed => 3 + u8::from(transparency),
                png::ColorType::Rgba => 4,
            };
            let depth_bytes = if info.bit_depth == png::BitDepth::Sixteen { 2 } else { 1 };
            Ok(Header {
                width: info.width,
                height: info.height,
                orientation,
                kind: Kind::Png {
                    interlaced: info.interlaced,
                    alpha: channels.is_multiple_of(2),
                    expanded_bytes: channels * depth_bytes,
                },
            })
        }
        SourceFormat::Gif | SourceFormat::Webp => {
            let mut decoder = ImageReader::with_format(Cursor::new(bytes), format.image_format())
                .into_decoder()
                .map_err(image_error)?;
            let (width, height) = decoder.dimensions();
            let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
            let kind = match format {
                SourceFormat::Gif => Kind::Gif,
                _ => Kind::Webp {
                    alpha: decoder.color_type().has_alpha(),
                },
            };
            Ok(Header {
                width,
                height,
                orientation,
                kind,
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
        Kind::Jpeg { lossless: true, .. } => Plan::Jpeg(None),
        Kind::Jpeg { progressive, .. } => {
            // §5.7, D17: half scale is slower than full size for baseline JPEG, so only use it to fit.
            let full_fits = header.declared_pixels() <= limits.decoded_pixels;
            let scale = JPEG_SCALES
                .iter()
                .find(|&&(denominator, _)| denominator <= factor && (denominator > 2 || progressive || !full_fits))
                .map(|&(_, scale)| scale);
            Plan::Jpeg(scale)
        }
        Kind::Png { interlaced: false, .. } => Plan::PngRows(factor),
        Kind::Png { interlaced: true, .. } | Kind::Gif | Kind::Webp { .. } => Plan::Image,
    }
}

/// The pixels a plan holds in memory, for AC-S17.
fn counted_pixels(prepared: &Prepared) -> u64 {
    match (prepared.plan, prepared.header.kind) {
        // D14: a progressive decoder keeps every coefficient at full size.
        (Plan::Jpeg(_), Kind::Jpeg { progressive: true, .. }) => prepared.header.declared_pixels(),
        _ => prepared.decoded_pixels(),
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

/// Decodes a JPEG to RGB straight from the source bytes, at full size or, for shrink-on-load, with
/// the decoder's reduced inverse DCT.
fn decode_jpeg(bytes: &[u8], scale: Option<JpegScale>) -> Result<DynamicImage, ProxyError> {
    let mut options = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGB);
    if let Some(scale) = scale {
        options = options.jpeg_set_scale(scale);
    }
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

/// Appends one row of `C`-channel pixels as 8-bit RGB, or RGBA when `C` has alpha.
fn copy_row<const C: usize>(data: &[u8], out: &mut Vec<u8>) {
    for pixel in data.as_chunks::<C>().0 {
        match C {
            1 => out.extend_from_slice(&[pixel[0], pixel[0], pixel[0]]),
            2 => out.extend_from_slice(&[pixel[0], pixel[0], pixel[0], pixel[1]]),
            _ => out.extend_from_slice(pixel),
        }
    }
}

/// Streams PNG rows into 8-bit RGB or RGBA. With k > 1, it averages each k×k block into one pixel,
/// premultiplying alpha so transparent pixels don't darken their neighbors (spec §5.7, AC-T31).
/// Only one row and one row of column sums are ever held besides the output.
fn decode_png_rows(bytes: &[u8], k: u32) -> Result<DynamicImage, ProxyError> {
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
    let mut columns = if k > 1 { vec![[0u32; 4]; width] } else { Vec::new() };
    let mut band_rows = 0;
    let mut row_index = 0;

    while let Some(row) = reader.next_row().map_err(undecodable)? {
        let data = row.data();
        row_index += 1;
        if k == 1 {
            match channels {
                1 => copy_row::<1>(data, &mut out),
                2 => copy_row::<2>(data, &mut out),
                3 => copy_row::<3>(data, &mut out),
                _ => copy_row::<4>(data, &mut out),
            }
            continue;
        }
        match channels {
            1 => accumulate_row::<1>(data, &mut columns),
            2 => accumulate_row::<2>(data, &mut columns),
            3 => accumulate_row::<3>(data, &mut columns),
            _ => accumulate_row::<4>(data, &mut columns),
        }
        band_rows += 1;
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
    image.ok_or_else(|| undecodable("the decoded PNG has the wrong size"))
}

fn decode_with_image(bytes: &[u8], format: SourceFormat, limits: &DecodeLimits) -> Result<DynamicImage, ProxyError> {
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

/// Reads the source's header and plans its decode, checking AC-S17's limits, before any pixel
/// buffer exists.
pub fn prepare(
    bytes: &[u8],
    format: SourceFormat,
    options: &Options,
    limits: &DecodeLimits,
) -> Result<Prepared, ProxyError> {
    let header = read_header(bytes, format)?;
    if header.width > limits.side || header.height > limits.side {
        return Err(too_large(limits));
    }
    let upright = header.upright_size();
    let target = geometry(upright.0, upright.1, options)?;

    // AC-T9: nearest must copy source pixels, so it never averages them.
    let factor = match options.filter {
        Filter::Nearest => 1,
        _ => reduction_factor(upright.0, upright.1, &target),
    };
    let plan = plan(&header, factor, limits);
    let prepared = Prepared {
        header,
        plan,
        upright,
        target,
    };
    if counted_pixels(&prepared) > limits.decoded_pixels || prepared.header.declared_pixels() > limits.reducible_pixels
    {
        return Err(too_large(limits));
    }
    Ok(prepared)
}

/// Decodes a prepared source upright, as 8-bit RGB or RGBA, releasing the source bytes as soon as
/// the pixels exist (AC-S18, AC-S22, AC-T1, spec §5.7). The returned geometry is in the decoded
/// image's coordinates; the output size stays the same.
pub fn decode(
    bytes: Vec<u8>,
    format: SourceFormat,
    prepared: Prepared,
    limits: &DecodeLimits,
) -> Result<Decoded, ProxyError> {
    let image = match prepared.plan {
        Plan::Jpeg(scale) => decode_jpeg(&bytes, scale)?,
        Plan::PngRows(k) => decode_png_rows(&bytes, k)?,
        Plan::Image => decode_with_image(&bytes, format, limits)?,
    };
    drop(bytes);
    let mut image = match image {
        DynamicImage::ImageRgb8(_) | DynamicImage::ImageRgba8(_) => image,
        other if other.color().has_alpha() => DynamicImage::ImageRgba8(other.into_rgba8()),
        other => DynamicImage::ImageRgb8(other.into_rgb8()),
    };
    image.apply_orientation(prepared.header.orientation);

    let (width, height) = prepared.upright;
    let (scale_x, scale_y) = (
        f64::from(image.width()) / f64::from(width),
        f64::from(image.height()) / f64::from(height),
    );
    let target = Geometry {
        crop: prepared
            .target
            .crop
            .map(|(left, top, w, h)| (left * scale_x, top * scale_y, w * scale_x, h * scale_y)),
        ..prepared.target
    };
    Ok(Decoded { image, target })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures;
    use image::GenericImageView;

    fn decode_within(bytes: &[u8], format: SourceFormat, options: &str, limits: &DecodeLimits) -> DynamicImage {
        let prepared = prepare(bytes, format, &Options::parse(options).unwrap(), limits).unwrap();
        decode(bytes.to_vec(), format, prepared, limits).unwrap().image
    }

    fn decoded_size(bytes: &[u8], format: SourceFormat, options: &str) -> (u32, u32) {
        decode_within(bytes, format, options, &DECODE_LIMITS).dimensions()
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
        assert_eq!(
            decode_within(&jpeg, SourceFormat::Jpeg, "w=400", &tight).dimensions(),
            (800, 600)
        );

        let progressive = read_header(
            &fixtures::jpeg_marked_progressive(&fixtures::photo(1600, 1200)),
            SourceFormat::Jpeg,
        )
        .unwrap();
        assert!(matches!(
            plan(&progressive, 2, &DECODE_LIMITS),
            Plan::Jpeg(Some(JpegScale::Half))
        ));
    }

    // AC-T28: a streamed PNG is averaged in k×k blocks.
    #[test]
    fn png_decodes_as_block_averages_ac_t28() {
        let source = fixtures::photo(1000, 600);
        let decoded = decode_within(&fixtures::png(&source), SourceFormat::Png, "w=100", &DECODE_LIMITS).to_rgba8();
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
