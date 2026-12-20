//! Anti-aliased rounded corners (spec §5.3).

use image::RgbaImage;

/// Samples per axis for a pixel the corner arc passes through.
const SUPERSAMPLES: u32 = 16;

/// Whether the point `(x, y)` lies inside a `width`×`height` rectangle whose corners are rounded
/// with `radius`. Each axis is mirrored onto the top-left corner, so one test serves all four.
fn inside(x: f32, y: f32, width: f32, height: f32, radius: f32) -> bool {
    let mx = x.min(width - x);
    let my = y.min(height - y);
    if mx >= radius || my >= radius {
        return true;
    }
    let (dx, dy) = (radius - mx, radius - my);
    dx * dx + dy * dy <= radius * radius
}

/// The fraction of pixel `(x, y)` the rounded rectangle covers, from 0 to 1.
fn coverage(x: u32, y: u32, width: f32, height: f32, radius: f32) -> f32 {
    let (x0, y0) = (x as f32, y as f32);
    let corners = [(x0, y0), (x0 + 1.0, y0), (x0, y0 + 1.0), (x0 + 1.0, y0 + 1.0)];
    let inside_corners = corners
        .iter()
        .filter(|(cx, cy)| inside(*cx, *cy, width, height, radius))
        .count();
    // The rounded rectangle is convex, so a pixel whose four corners are inside is fully inside.
    // A pixel whose four corners are outside can only clip the arc by a sliver under 1/(8r).
    match inside_corners {
        4 => 1.0,
        0 => 0.0,
        _ => {
            let step = 1.0 / SUPERSAMPLES as f32;
            let mut hits = 0;
            for sy in 0..SUPERSAMPLES {
                for sx in 0..SUPERSAMPLES {
                    let px = x0 + (sx as f32 + 0.5) * step;
                    let py = y0 + (sy as f32 + 0.5) * step;
                    if inside(px, py, width, height, radius) {
                        hits += 1;
                    }
                }
            }
            hits as f32 / (SUPERSAMPLES * SUPERSAMPLES) as f32
        }
    }
}

/// The rounded-rectangle mask for one output size (spec §5.3). Only pixels in the four r×r corner
/// squares can be partly covered.
pub struct Corners {
    width: u32,
    height: u32,
    radius: f32,
    span: u32,
}

impl Corners {
    /// The mask for a `width`×`height` image, or `None` when `radius` cuts no pixel. The corner
    /// pixel is cut most, so it alone decides.
    pub fn new(width: u32, height: u32, radius: f32) -> Option<Self> {
        let cuts = radius > 0.0 && coverage(0, 0, width as f32, height as f32, radius) < 1.0;
        cuts.then(|| Self {
            width,
            height,
            radius,
            span: (radius.ceil() as u32).min(width).min(height),
        })
    }

    /// Multiplies each pixel's alpha by its coverage in place, leaving pixels outside the four
    /// corner squares untouched (AC-T10, AC-T11).
    pub fn round(&self, image: &mut RgbaImage) {
        for y in 0..self.height {
            self.for_each_partial(y, |x, c| {
                let pixel = image.get_pixel_mut(x, y);
                pixel.0[3] = scaled_alpha(pixel.0[3], c);
            });
        }
    }

    /// Calls `visit(x, coverage)` for each pixel in row `y` that the mask covers only partly or
    /// not at all, from left to right.
    pub fn for_each_partial(&self, y: u32, mut visit: impl FnMut(u32, f32)) {
        if y >= self.span && y < self.height.saturating_sub(self.span) {
            return;
        }
        let (fw, fh) = (self.width as f32, self.height as f32);
        let right = self.width.saturating_sub(self.span).max(self.span);
        for x in (0..self.span).chain(right..self.width) {
            let c = coverage(x, y, fw, fh, self.radius);
            if c < 1.0 {
                visit(x, c);
            }
        }
    }
}

/// Scales an alpha value by a coverage fraction, as every rounding path does.
pub fn scaled_alpha(alpha: u8, coverage: f32) -> u8 {
    (f32::from(alpha) * coverage).round() as u8
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures;

    fn round_corners(image: &mut RgbaImage, radius: f32) {
        let (width, height) = image.dimensions();
        if let Some(corners) = Corners::new(width, height, radius) {
            corners.round(image);
        }
    }

    // AC-T10: the corner is cut, the center untouched, and the arc anti-aliased.
    #[test]
    fn corners_are_cut_and_anti_aliased_ac_t10() {
        let mut image = fixtures::solid(200, 100, [10, 20, 30, 255]);
        round_corners(&mut image, 16.0);
        assert_eq!(image.get_pixel(0, 0).0[3], 0);
        assert_eq!(image.get_pixel(199, 99).0[3], 0);
        assert_eq!(image.get_pixel(100, 50).0, [10, 20, 30, 255]);
        let partial = (0..16).flat_map(|y| (0..16).map(move |x| (x, y))).any(|(x, y)| {
            let a = image.get_pixel(x, y).0[3];
            a > 0 && a < 255
        });
        assert!(partial, "no partially covered pixel on the arc");
    }

    // AC-T11: every pixel outside the corner squares is byte-for-byte unchanged.
    #[test]
    fn pixels_outside_corner_squares_are_unchanged_ac_t11() {
        let original = fixtures::photo(120, 80);
        let mut rounded = original.clone();
        round_corners(&mut rounded, 16.0);
        for (x, y, pixel) in rounded.enumerate_pixels() {
            let in_corner = !(16..104).contains(&x) && !(16..64).contains(&y);
            if !in_corner {
                assert_eq!(pixel, original.get_pixel(x, y), "pixel ({x}, {y}) changed");
            } else {
                assert_eq!(
                    pixel.0[..3],
                    original.get_pixel(x, y).0[..3],
                    "color at ({x}, {y}) changed"
                );
            }
        }
    }

    // AC-T13: a 50% radius on a square makes a circle.
    #[test]
    fn half_radius_makes_a_circle_ac_t13() {
        let mut image = fixtures::solid(100, 100, [0, 0, 0, 255]);
        round_corners(&mut image, 50.0);
        for (x, y) in [(0, 0), (99, 0), (0, 99), (99, 99)] {
            assert_eq!(image.get_pixel(x, y).0[3], 0, "({x}, {y})");
        }
        assert!(image.get_pixel(50, 0).0[3] >= 250);
        assert!(image.get_pixel(0, 50).0[3] >= 250);
        assert_eq!(image.get_pixel(50, 50).0[3], 255);
    }

    #[test]
    fn existing_transparency_is_kept() {
        let mut image = fixtures::solid(40, 40, [0, 0, 0, 100]);
        round_corners(&mut image, 8.0);
        assert_eq!(image.get_pixel(20, 20).0[3], 100);
        assert_eq!(image.get_pixel(0, 0).0[3], 0);
    }

    #[test]
    fn zero_radius_changes_nothing() {
        let original = fixtures::photo(10, 10);
        let mut image = original.clone();
        round_corners(&mut image, 0.0);
        assert_eq!(image, original);
    }

    #[test]
    fn tiny_images_survive_large_radii() {
        let mut image = fixtures::solid(1, 1, [0, 0, 0, 255]);
        round_corners(&mut image, 0.5);
        assert!(image.get_pixel(0, 0).0[3] < 255);
    }
}
