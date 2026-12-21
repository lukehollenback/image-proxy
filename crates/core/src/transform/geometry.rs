//! Output size and crop for `w`, `h`, `fit`, and `dpr` (spec §5.2).

use crate::error::ProxyError;
use crate::options::{Fit, MAX_OUTPUT_SIDE, Options, scale_by_dpr};

/// Where the output comes from and how big it is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Geometry {
    pub width: u32,
    pub height: u32,
    /// The source rectangle to scale, as `(left, top, width, height)`, when `fit=cover` crops.
    pub crop: Option<(f64, f64, f64, f64)>,
}

impl Geometry {
    /// Whether the output is the source unchanged in size and extent.
    pub fn is_identity(&self, source_width: u32, source_height: u32) -> bool {
        self.crop.is_none() && self.width == source_width && self.height == source_height
    }
}

fn round_side(value: f64) -> u32 {
    (value.round() as u32).max(1)
}

fn derived_side(value: f64) -> Result<u32, ProxyError> {
    let side = round_side(value);
    if side > MAX_OUTPUT_SIDE {
        // AC-T26: a tall or narrow source can't derive an enormous side.
        return Err(ProxyError::Unprocessable(format!(
            "the source's aspect ratio makes the output {side} pixels on one side, over the {MAX_OUTPUT_SIDE}-pixel limit; set both w and h"
        )));
    }
    Ok(side)
}

/// Computes the output size and crop for a source of the given size (spec §5.2).
pub fn geometry(source_width: u32, source_height: u32, options: &Options) -> Result<Geometry, ProxyError> {
    let (sw, sh) = (f64::from(source_width), f64::from(source_height));
    let width = options.width.map(|w| scale_by_dpr(w, options.dpr_hundredths));
    let height = options.height.map(|h| scale_by_dpr(h, options.dpr_hundredths));

    let (width, height, crop) = match (width, height) {
        (None, None) => (source_width, source_height, None),
        (Some(w), None) => (w, derived_side(sh * f64::from(w) / sw)?, None),
        (None, Some(h)) => (derived_side(sw * f64::from(h) / sh)?, h, None),
        (Some(w), Some(h)) => {
            let (bw, bh) = (f64::from(w), f64::from(h));
            match options.fit {
                Fit::Contain => {
                    let scale = (bw / sw).min(bh / sh);
                    (round_side(sw * scale).min(w), round_side(sh * scale).min(h), None)
                }
                Fit::Fill => (w, h, None),
                Fit::Cover => {
                    let scale = (bw / sw).max(bh / sh);
                    let (cw, ch) = (bw / scale, bh / scale);
                    (w, h, Some(((sw - cw) / 2.0, (sh - ch) / 2.0, cw, ch)))
                }
            }
        }
    };
    Ok(Geometry { width, height, crop })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn size(options: &str) -> (u32, u32) {
        let g = geometry(1600, 900, &Options::parse(options).unwrap()).unwrap();
        (g.width, g.height)
    }

    // AC-T3
    #[test]
    fn width_alone_keeps_aspect_ratio_ac_t3() {
        assert_eq!(size("w=800"), (800, 450));
        assert_eq!(size("h=450"), (800, 450));
    }

    // AC-T4
    #[test]
    fn dpr_multiplies_width_ac_t4() {
        assert_eq!(size("w=400,dpr=2"), (800, 450));
    }

    // AC-T5
    #[test]
    fn contain_fits_inside_the_box_ac_t5() {
        assert_eq!(size("w=400,h=400,fit=contain"), (400, 225));
        assert_eq!(size("w=400,h=400"), (400, 225));
    }

    // AC-T6
    #[test]
    fn cover_fills_and_crops_the_center_ac_t6() {
        let g = geometry(1600, 900, &Options::parse("w=400,h=400,fit=cover").unwrap()).unwrap();
        assert_eq!((g.width, g.height), (400, 400));
        assert_eq!(g.crop, Some((350.0, 0.0, 900.0, 900.0)));
    }

    // AC-T7
    #[test]
    fn fill_stretches_ac_t7() {
        assert_eq!(size("w=400,h=400,fit=fill"), (400, 400));
    }

    #[test]
    fn no_size_keeps_the_source_size() {
        let g = geometry(1600, 900, &Options::parse("r=16").unwrap()).unwrap();
        assert!(g.is_identity(1600, 900));
    }

    #[test]
    fn upscaling_is_allowed() {
        assert_eq!(size("w=3200"), (3200, 1800));
    }

    // AC-T26
    #[test]
    fn derived_side_over_limit_is_unprocessable_ac_t26() {
        let error = geometry(100, 10_000, &Options::parse("w=100").unwrap()).unwrap_err();
        assert_eq!(error.status(), 422);
        assert!(geometry(100, 10_000, &Options::parse("w=40").unwrap()).is_ok());
    }
}
