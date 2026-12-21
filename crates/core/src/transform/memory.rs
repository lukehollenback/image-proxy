//! The per-request memory budget: an estimate of the most heap a request holds, checked before
//! decoding and used to cap the encoder (spec §4.4, D18).

use super::decode::Prepared;
use super::encode::CHUNK_BYTES;
use crate::options::{Filter, Format, Options};

const MIB: u64 = 1 << 20;

/// The heap a request may hold at once (D18).
pub const MEMORY_BUDGET: u64 = 88 * MIB;

/// Copies of the encoded body the host makes, for the sent response and the cache's copy (D18).
pub const HOST_BODY_COPIES: u64 = 2;

/// Bytes the estimate allows for an encoder's fixed-size state: compressor tables and row buffers.
const ENCODER_STATE_BYTES: u64 = 2 * MIB;

/// The widest filter's reach, in source pixels per output pixel at 1:1 (Lanczos3).
const FILTER_SUPPORT: u64 = 3;

/// Bytes the resizer keeps per filter weight: an `f64`, then normalized copies.
const FILTER_WEIGHT_BYTES: u64 = 24;

/// WebP's lossless encoder works on 32-bit pixels and keeps several passes of them (calibrated by
/// AC-S20's test).
const WEBP_ENCODER_BYTES_PER_PIXEL: u64 = 16;

/// The most heap a request holds, by stage (spec §4.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoryEstimate {
    /// Before the first encoded byte → fetching, decoding, and resizing.
    pub before_encoding: u64,
    /// While encoding, besides the encoded bytes themselves.
    pub while_encoding: u64,
}

impl MemoryEstimate {
    /// Estimates a request for a prepared source of `source_bytes` bytes.
    pub fn new(prepared: &Prepared, source_bytes: u64, options: &Options) -> Self {
        let target = prepared.target;
        let channels = prepared.channels();
        let output = u64::from(target.width) * u64::from(target.height) * channels;

        // The fetcher joins the body's chunks into one buffer.
        let fetching = 2 * source_bytes;
        let decoding = prepared.decode_peak(source_bytes);
        let resizing = if prepared.resizes() {
            let (decoded_width, decoded_height) = prepared.decoded_upright_size();
            let (width, height) = (u64::from(target.width), u64::from(target.height));
            let filtering = match options.filter {
                Filter::Nearest => 0,
                // fast_image_resize filters 8-bit images vertically first, into a buffer as wide
                // as the source and as tall as the output. It keeps each output pixel's filter
                // weights per axis, in three number formats.
                _ => {
                    let taps = |from: u64, to: u64| 2 * (FILTER_SUPPORT * from).div_ceil(to) + 1;
                    let weights = taps(decoded_width, width) * width + taps(decoded_height, height) * height;
                    channels * decoded_width * height + FILTER_WEIGHT_BYTES * weights
                }
            };
            prepared.decoded_bytes() + filtering + output
        } else {
            0
        };

        let radius = options.radius_pixels(target.width, target.height);
        let webp = match options.format {
            Format::Webp => {
                let pixels = output / channels;
                // An opaque image with transparent corners becomes RGBA before WebP can take it.
                let widened = if channels == 3 && radius > 0.0 && options.background.is_none() {
                    4 * pixels
                } else {
                    0
                };
                widened + WEBP_ENCODER_BYTES_PER_PIXEL * pixels
            }
            _ => 0,
        };
        Self {
            before_encoding: fetching.max(decoding).max(resizing),
            while_encoding: output + webp + ENCODER_STATE_BYTES,
        }
    }

    /// The most heap the transform itself holds for an encoded body of `encoded` bytes. The
    /// encoded chunks are joined into one buffer once the image is released.
    pub fn transform_peak(&self, encoded: u64) -> u64 {
        self.before_encoding
            .max(self.while_encoding + encoded + CHUNK_BYTES)
            .max(2 * encoded + CHUNK_BYTES)
    }

    /// The most heap the whole request holds, the host's copies of the body included.
    pub fn request_peak(&self, encoded: u64) -> u64 {
        self.transform_peak(encoded) + HOST_BODY_COPIES * encoded
    }

    /// The largest encoded body that keeps `request_peak` within `budget`.
    pub fn encoded_allowance(&self, budget: u64) -> u64 {
        let host = HOST_BODY_COPIES;
        let before = budget.saturating_sub(self.before_encoding) / host;
        let during = budget.saturating_sub(self.while_encoding + CHUNK_BYTES) / (1 + host);
        let joining = budget.saturating_sub(CHUNK_BYTES) / (2 + host);
        before.min(during).min(joining)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn estimate(before_encoding: u64, while_encoding: u64) -> MemoryEstimate {
        MemoryEstimate {
            before_encoding,
            while_encoding,
        }
    }

    // AC-S21: the allowance is the largest encoded size that still fits the budget.
    #[test]
    fn allowance_is_the_largest_size_that_fits_ac_s21() {
        for e in [
            estimate(40 * MIB, 30 * MIB),
            estimate(10 * MIB, 60 * MIB),
            estimate(MIB, MIB),
        ] {
            let allowance = e.encoded_allowance(MEMORY_BUDGET);
            assert!(e.request_peak(allowance) <= MEMORY_BUDGET, "{e:?}");
            assert!(e.request_peak(allowance + 3) > MEMORY_BUDGET, "{e:?}");
        }
        assert_eq!(estimate(MEMORY_BUDGET + 1, 0).encoded_allowance(MEMORY_BUDGET), 0);
    }
}
