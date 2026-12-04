use std::path::Path;

use image::imageops::{self, FilterType};
use image::{RgbImage, Rgba, RgbaImage};

use crate::{Background, Color, PatternFit, Result};

/// A background ready to draw: a preset's `Background` with any pattern image loaded.
#[derive(Clone, Debug)]
pub enum Backdrop {
    Transparent,
    Solid(Color),
    Gradient { from: Color, to: Color, angle: f32 },
    Pattern { image: RgbImage, fit: PatternFit },
}

impl Backdrop {
    /// Loads what the background needs; pattern paths are relative to `base_dir`.
    pub fn from_background(background: &Background, base_dir: &Path) -> Result<Self> {
        Ok(match background {
            Background::Solid { color } => Self::Solid(*color),
            Background::Gradient { from, to, angle } => Self::Gradient {
                from: *from,
                to: *to,
                angle: *angle,
            },
            Background::Pattern { image, fit } => Self::Pattern {
                image: crate::load(&base_dir.join(image))?,
                fit: *fit,
            },
        })
    }

    pub fn render(&self, width: u32, height: u32) -> RgbaImage {
        match self {
            Self::Transparent => RgbaImage::new(width, height),
            Self::Solid(color) => RgbaImage::from_pixel(width, height, opaque(color.0)),
            Self::Gradient { from, to, angle } => gradient(*from, *to, *angle, width, height),
            Self::Pattern { image, fit } => pattern(image, *fit, width, height),
        }
    }
}

fn opaque([r, g, b]: [u8; 3]) -> Rgba<u8> {
    Rgba([r, g, b, 255])
}

/// A two-stop linear gradient using CSS's geometry: the gradient line passes through
/// the centre at `angle` degrees clockwise from "up", and is just long enough for
/// the corners to land exactly on the two colours.
fn gradient(from: Color, to: Color, angle: f32, width: u32, height: u32) -> RgbaImage {
    let radians = angle.to_radians();
    let (dx, dy) = (radians.sin(), -radians.cos());
    let (w, h) = (width as f32, height as f32);
    let length = (w * dx).abs() + (h * dy).abs();
    RgbaImage::from_fn(width, height, |x, y| {
        let px = x as f32 + 0.5 - w / 2.0;
        let py = y as f32 + 0.5 - h / 2.0;
        let t = ((px * dx + py * dy) / length + 0.5).clamp(0.0, 1.0);
        opaque(std::array::from_fn(|c| {
            let (a, b) = (f32::from(from.0[c]), f32::from(to.0[c]));
            (a + (b - a) * t).round() as u8
        }))
    })
}

fn pattern(tile: &RgbImage, fit: PatternFit, width: u32, height: u32) -> RgbaImage {
    let (tw, th) = tile.dimensions();
    match fit {
        PatternFit::Tile => RgbaImage::from_fn(width, height, |x, y| {
            opaque(tile.get_pixel(x % tw, y % th).0)
        }),
        PatternFit::Cover => {
            let scale = (width as f32 / tw as f32).max(height as f32 / th as f32);
            let sw = ((tw as f32 * scale).ceil() as u32).max(width);
            let sh = ((th as f32 * scale).ceil() as u32).max(height);
            let scaled = imageops::resize(tile, sw, sh, FilterType::CatmullRom);
            let (ox, oy) = ((sw - width) / 2, (sh - height) / 2);
            RgbaImage::from_fn(width, height, |x, y| {
                opaque(scaled.get_pixel(x + ox, y + oy).0)
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BLACK: Color = Color([0, 0, 0]);
    const WHITE: Color = Color([255, 255, 255]);

    fn brightness(image: &RgbaImage, x: u32, y: u32) -> u8 {
        image.get_pixel(x, y)[0]
    }

    #[test]
    fn gradient_runs_in_the_css_direction() {
        // 180deg: top is "from", bottom is "to".
        let down = gradient(BLACK, WHITE, 180.0, 100, 60);
        assert!(brightness(&down, 50, 0) < 10);
        assert!(brightness(&down, 50, 59) > 245);
        assert_eq!(brightness(&down, 0, 30), brightness(&down, 99, 30));

        // 90deg: left to right.
        let across = gradient(BLACK, WHITE, 90.0, 100, 60);
        assert!(brightness(&across, 0, 30) < 10);
        assert!(brightness(&across, 99, 30) > 245);
    }

    #[test]
    fn diagonal_gradient_reaches_both_colours_at_the_corners() {
        let image = gradient(BLACK, WHITE, 135.0, 200, 100);
        assert!(brightness(&image, 0, 0) < 5);
        assert!(brightness(&image, 199, 99) > 250);
    }

    #[test]
    fn tiled_pattern_repeats_and_cover_fills_the_canvas() {
        let tile = RgbImage::from_fn(4, 4, |x, _| image::Rgb([x as u8 * 60, 0, 0]));
        let tiled = pattern(&tile, PatternFit::Tile, 10, 10);
        assert_eq!(tiled.get_pixel(1, 0), tiled.get_pixel(5, 7));

        let covered = pattern(&tile, PatternFit::Cover, 30, 10);
        assert_eq!(covered.dimensions(), (30, 10));
        // Stretched, so the left edge stays darker than the right.
        assert!(brightness(&covered, 0, 5) < brightness(&covered, 29, 5));
    }

    #[test]
    fn transparent_backdrop_has_no_alpha() {
        let image = Backdrop::Transparent.render(8, 8);
        assert!(image.pixels().all(|p| p[3] == 0));
    }
}
