//! Per-photo adjustments made while drawing: how tight and soft the cut-out's edge is.
//! They're applied at output size inside `compose`, measured against the canvas, so the
//! preview and the export look the same.

use image::GrayImage;
use serde::{Deserialize, Serialize};

/// Adjustments for one photo. All zero (the default) leaves it as the model cut it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Adjust {
    /// 0 to 1: clears the half-see-through outer ring of the cut-out, where the old
    /// background shows through as a fringe. Never makes anything more solid.
    pub tighten: f32,
    /// 0 to 1: blurs the cut-out's edge for a gentler join.
    pub soften: f32,
}

/// At full tighten, mask values below this fraction become clear.
const MAX_TIGHTEN: f32 = 0.5;
/// At full soften, the blur's spread as a fraction of the canvas's long edge (4 pixels on
/// a 1000-pixel picture).
const MAX_SOFTEN: f32 = 0.004;

impl Adjust {
    pub fn is_none(&self) -> bool {
        *self == Self::default()
    }

    /// Shapes the edge of `alpha`, the mask at output size, on a canvas whose long edge is
    /// `canvas_edge` pixels.
    pub(crate) fn shape_edge(&self, alpha: &mut GrayImage, canvas_edge: u32) {
        let tighten = self.tighten.clamp(0.0, 1.0) * MAX_TIGHTEN;
        if tighten > 0.0 {
            // Levels: `tighten` becomes clear, solid stays solid, and the ramp between is
            // stretched over what's left. Each value only ever goes down.
            let low = tighten * 255.0;
            for pixel in alpha.pixels_mut() {
                let value = (f32::from(pixel[0]) - low) / (255.0 - low) * 255.0;
                pixel[0] = value.round().clamp(0.0, 255.0) as u8;
            }
        }
        let sigma = self.soften.clamp(0.0, 1.0) * MAX_SOFTEN * canvas_edge as f32;
        if sigma >= 0.3 {
            *alpha = image::imageops::blur(alpha, sigma);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Luma;

    /// A soft edge: solid on the left, a ramp over 20 pixels, clear on the right.
    fn ramp() -> GrayImage {
        GrayImage::from_fn(60, 10, |x, _| {
            Luma([(255.0 * (1.0 - (x as f32 - 20.0) / 20.0)).clamp(0.0, 255.0) as u8])
        })
    }

    fn row(alpha: &GrayImage) -> Vec<u8> {
        (0..alpha.width())
            .map(|x| alpha.get_pixel(x, 5)[0])
            .collect()
    }

    #[test]
    fn nothing_set_changes_nothing() {
        let mut alpha = ramp();
        Adjust::default().shape_edge(&mut alpha, 1000);
        assert_eq!(alpha, ramp());
    }

    #[test]
    fn tightening_clears_the_soft_ring_and_keeps_the_solid_part() {
        let mut alpha = ramp();
        let adjust = Adjust {
            tighten: 1.0,
            ..Adjust::default()
        };
        adjust.shape_edge(&mut alpha, 1000);
        let (before, after) = (row(&ramp()), row(&alpha));
        assert!(after[..=20].iter().all(|&v| v == 255), "solid stays solid");
        assert!(
            before.iter().zip(&after).all(|(b, a)| a <= b),
            "never more solid: {after:?}"
        );
        let soft = |values: &[u8]| values.iter().filter(|&&v| v > 0 && v < 255).count();
        assert!(soft(&after) < soft(&before) * 2 / 3, "{after:?}");
        assert_eq!(after[35], 0, "the faint outer part is cleared");
    }

    #[test]
    fn softening_widens_the_edge_more_on_a_bigger_canvas() {
        // A hard edge.
        let hard = GrayImage::from_fn(60, 10, |x, _| Luma([if x < 30 { 255 } else { 0 }]));
        let soft_pixels = |canvas_edge: u32| {
            let mut alpha = hard.clone();
            let adjust = Adjust {
                soften: 1.0,
                ..Adjust::default()
            };
            adjust.shape_edge(&mut alpha, canvas_edge);
            row(&alpha).iter().filter(|&&v| v > 5 && v < 250).count()
        };
        assert!(soft_pixels(1000) > 2, "the edge is softened");
        assert!(
            soft_pixels(2000) > soft_pixels(1000),
            "scaled with the canvas"
        );
    }
}
