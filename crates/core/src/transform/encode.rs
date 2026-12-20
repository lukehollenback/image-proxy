//! Encoders that write into a capped list of chunks, so the encoded bytes never sit in a doubling
//! buffer and never outgrow what the memory budget leaves (spec §4.4, §5.5, AC-S21).

use std::io::{self, Write};

use image::codecs::jpeg::JpegEncoder;
use image::codecs::webp::WebPEncoder;
use image::{ExtendedColorType, ImageEncoder, RgbImage, RgbaImage};

use super::corners::{Corners, scaled_alpha};
use crate::error::ProxyError;

/// The size of each chunk of encoded bytes. The estimate counts one partly filled chunk.
pub const CHUNK_BYTES: u64 = 256 * 1024;

/// A writer that keeps bytes in fixed-size chunks and refuses to hold more than `cap` bytes.
pub struct CappedChunks {
    chunks: Vec<Vec<u8>>,
    total: u64,
    cap: u64,
    exceeded: bool,
}

impl CappedChunks {
    fn new(cap: u64) -> Self {
        Self {
            chunks: Vec::new(),
            total: 0,
            cap,
            exceeded: false,
        }
    }

    /// Joins the chunks into one buffer of exactly the encoded size. Callers release the image
    /// first, so the join holds only the encoded bytes twice (spec §4.4).
    pub fn into_bytes(self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(self.total as usize);
        for chunk in self.chunks {
            bytes.extend_from_slice(&chunk);
        }
        bytes
    }
}

impl Write for CappedChunks {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.total + buf.len() as u64 > self.cap {
            self.exceeded = true;
            return Err(io::Error::other("the encoded image is over the memory budget"));
        }
        let mut rest = buf;
        while !rest.is_empty() {
            let chunk = match self.chunks.last_mut() {
                Some(chunk) if chunk.len() < chunk.capacity() => chunk,
                _ => {
                    self.chunks.push(Vec::with_capacity(CHUNK_BYTES as usize));
                    self.chunks.last_mut().expect("a chunk was just pushed")
                }
            };
            let take = rest.len().min(chunk.capacity() - chunk.len());
            chunk.extend_from_slice(&rest[..take]);
            rest = &rest[take..];
        }
        self.total += buf.len() as u64;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn finish(writer: CappedChunks, result: Result<(), impl std::fmt::Display>) -> Result<CappedChunks, ProxyError> {
    match result {
        Ok(()) => Ok(writer),
        // AC-S21: the cap is a request limit, not a broken encoder.
        Err(_) if writer.exceeded => Err(ProxyError::Unprocessable(format!(
            "the output image is too large: encoded, it would need more than the {} MiB of memory this request has left; request a smaller size",
            writer.cap / (1024 * 1024)
        ))),
        Err(error) => Err(ProxyError::Unprocessable(format!(
            "the output image could not be encoded: {error}"
        ))),
    }
}

/// What a PNG's rows come from.
pub enum PngSource<'a> {
    Rgb(&'a RgbImage),
    Rgba(&'a RgbaImage),
    /// An opaque image given rounded corners as it is written, so no full RGBA copy exists (AC-S22).
    RoundedRgb(&'a RgbImage, &'a Corners),
}

/// Writes a PNG one row at a time with fast compression and adaptive filtering (D15).
pub fn png(source: PngSource<'_>, cap: u64) -> Result<CappedChunks, ProxyError> {
    let (width, height, color) = match &source {
        PngSource::Rgb(image) => (image.width(), image.height(), png::ColorType::Rgb),
        PngSource::Rgba(image) => (image.width(), image.height(), png::ColorType::Rgba),
        PngSource::RoundedRgb(image, _) => (image.width(), image.height(), png::ColorType::Rgba),
    };
    let mut writer = CappedChunks::new(cap);
    let result = (|| -> Result<(), png::EncodingError> {
        let mut encoder = png::Encoder::new(&mut writer, width, height);
        encoder.set_color(color);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        encoder.set_filter(png::Filter::Adaptive);
        // 64 KiB image data chunks keep per-chunk overhead negligible.
        let mut header = encoder.write_header()?;
        let mut stream = header.stream_writer_with_size(64 * 1024)?;
        match &source {
            PngSource::Rgb(image) => stream.write_all(image.as_raw())?,
            PngSource::Rgba(image) => stream.write_all(image.as_raw())?,
            PngSource::RoundedRgb(image, corners) => {
                let mut row = vec![0u8; width as usize * 4];
                for (y, rgb_row) in image.as_raw().chunks_exact(width as usize * 3).enumerate() {
                    for (rgba, rgb) in row.as_chunks_mut::<4>().0.iter_mut().zip(rgb_row.as_chunks::<3>().0) {
                        rgba[..3].copy_from_slice(rgb);
                        rgba[3] = 255;
                    }
                    corners.for_each_partial(y as u32, |x, c| row[x as usize * 4 + 3] = scaled_alpha(255, c));
                    stream.write_all(&row)?;
                }
            }
        }
        stream.finish()?;
        header.finish()
    })();
    finish(writer, result)
}

pub fn jpeg(image: &RgbImage, quality: u8, cap: u64) -> Result<CappedChunks, ProxyError> {
    let mut writer = CappedChunks::new(cap);
    let result = JpegEncoder::new_with_quality(&mut writer, quality).write_image(
        image.as_raw(),
        image.width(),
        image.height(),
        ExtendedColorType::Rgb8,
    );
    finish(writer, result)
}

pub enum WebpSource<'a> {
    Rgb(&'a RgbImage),
    Rgba(&'a RgbaImage),
}

pub fn webp(source: WebpSource<'_>, cap: u64) -> Result<CappedChunks, ProxyError> {
    let mut writer = CappedChunks::new(cap);
    let encoder = WebPEncoder::new_lossless(&mut writer);
    let result = match source {
        WebpSource::Rgb(i) => encoder.encode(i.as_raw(), i.width(), i.height(), ExtendedColorType::Rgb8),
        WebpSource::Rgba(i) => encoder.encode(i.as_raw(), i.width(), i.height(), ExtendedColorType::Rgba8),
    };
    finish(writer, result)
}

#[cfg(test)]
mod tests {
    use super::*;

    // AC-S21: the writer refuses to grow past its cap.
    #[test]
    fn capped_chunks_refuse_to_grow_past_the_cap_ac_s21() {
        let mut writer = CappedChunks::new(600_000);
        writer.write_all(&vec![7u8; 300_000]).unwrap();
        writer.write_all(&vec![8u8; 300_000]).unwrap();
        assert_eq!(writer.chunks.len(), 3);
        assert!(writer.write_all(&[9]).is_err());
        assert!(writer.exceeded);
        let bytes = writer.into_bytes();
        assert_eq!(bytes.len(), 600_000);
        assert_eq!(bytes.capacity(), 600_000);
        assert!(bytes[..300_000].iter().all(|&b| b == 7) && bytes[300_000..].iter().all(|&b| b == 8));
    }
}
