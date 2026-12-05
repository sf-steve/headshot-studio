use image::imageops::{self, FilterType};
use image::{GenericImageView, Rgba, RgbaImage};

use crate::refine::clean_edges;
use crate::{Adjust, Backdrop, Mask, Photo, Placement};

/// Width of the neighbourhood used to clean edge colours, as a fraction of the canvas's
/// long edge (90px on a 1000px canvas, the value from the paper). Relative, so the
/// preview and the export clean the same way.
const EDGE_WINDOW: f32 = 0.09;

/// How much care to take over a picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Quality {
    /// Everything, edge cleaning included. For exports, and previews at rest.
    Final,
    /// Skips edge cleaning, which is the slow part, so a preview keeps up while the
    /// person is being dragged or resized.
    Draft,
}

/// How a picture is finished: cut to a circle or not, how carefully, and the photo's own
/// adjustments.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Finish {
    pub circle: bool,
    pub quality: Quality,
    pub adjust: Adjust,
}

impl Finish {
    /// No adjustments.
    pub fn plain(circle: bool, quality: Quality) -> Self {
        Self {
            circle,
            quality,
            adjust: Adjust::default(),
        }
    }
}

/// Draws the person over the backdrop. A pure function: the same inputs always give
/// the same image, and nothing here touches the model or the disk.
pub fn compose(
    photo: &Photo,
    mask: &Mask,
    backdrop: &Backdrop,
    placement: Placement,
    (width, height): (u32, u32),
    finish: Finish,
) -> RgbaImage {
    assert_eq!(
        photo.dimensions(),
        mask.dimensions(),
        "mask must match the photo"
    );
    let mut canvas = backdrop.render(width, height);
    if let Some(region) = visible_region(photo.dimensions(), placement, width, height) {
        paste(&mut canvas, photo, mask, placement, region, finish);
    }
    if finish.circle {
        cut_circle(&mut canvas);
    }
    canvas
}

/// The part of the photo that lands on the canvas: (x, y, width, height) in photo pixels.
fn visible_region(
    (photo_w, photo_h): (u32, u32),
    p: Placement,
    width: u32,
    height: u32,
) -> Option<(u32, u32, u32, u32)> {
    let to_photo_x = |cx: f32| (cx - p.offset_x) / p.scale;
    let to_photo_y = |cy: f32| (cy - p.offset_y) / p.scale;
    let x0 = to_photo_x(0.0).floor().max(0.0) as u32;
    let y0 = to_photo_y(0.0).floor().max(0.0) as u32;
    let x1 = (to_photo_x(width as f32).ceil().max(0.0) as u32).min(photo_w);
    let y1 = (to_photo_y(height as f32).ceil().max(0.0) as u32).min(photo_h);
    (x1 > x0 && y1 > y0).then(|| (x0, y0, x1 - x0, y1 - y0))
}

fn paste(
    canvas: &mut RgbaImage,
    photo: &Photo,
    mask: &Mask,
    p: Placement,
    (x, y, w, h): (u32, u32, u32, u32),
    finish: Finish,
) {
    // Resize just the visible part, with a proper filter, then copy it into place.
    let out_w = ((w as f32 * p.scale).round() as u32).max(1);
    let out_h = ((h as f32 * p.scale).round() as u32).max(1);
    let filter = FilterType::Triangle;
    let mut colour = imageops::resize(&*photo.view(x, y, w, h), out_w, out_h, filter);
    let mut alpha = imageops::resize(&*mask.view(x, y, w, h), out_w, out_h, filter);
    let canvas_edge = canvas.width().max(canvas.height());
    finish.adjust.shape_edge(&mut alpha, canvas_edge);
    if finish.quality == Quality::Final {
        // Done at output size: far cheaper than at full size, and the same at preview
        // and export scale.
        let window = canvas_edge as f32 * EDGE_WINDOW;
        clean_edges(&mut colour, &alpha, window.round() as u32);
    }
    finish.adjust.tone(&mut colour);

    let left = (p.offset_x + x as f32 * p.scale).round() as i64;
    let top = (p.offset_y + y as f32 * p.scale).round() as i64;
    for (sx, sy, pixel) in colour.enumerate_pixels() {
        let (cx, cy) = (left + i64::from(sx), top + i64::from(sy));
        if cx < 0 || cy < 0 || cx >= i64::from(canvas.width()) || cy >= i64::from(canvas.height()) {
            continue;
        }
        let a = f32::from(alpha.get_pixel(sx, sy)[0]) / 255.0;
        let under = canvas.get_pixel_mut(cx as u32, cy as u32);
        *under = over(pixel.0, a, *under);
    }
}

/// Porter-Duff "over" with straight (non-premultiplied) alpha.
pub(crate) fn over(top: [u8; 3], top_alpha: f32, under: Rgba<u8>) -> Rgba<u8> {
    let under_alpha = f32::from(under[3]) / 255.0;
    let out_alpha = top_alpha + under_alpha * (1.0 - top_alpha);
    if out_alpha <= 0.0 {
        return Rgba([0, 0, 0, 0]);
    }
    let channel = |c: usize| {
        let value = (f32::from(top[c]) * top_alpha
            + f32::from(under[c]) * under_alpha * (1.0 - top_alpha))
            / out_alpha;
        value.round().clamp(0.0, 255.0) as u8
    };
    Rgba([
        channel(0),
        channel(1),
        channel(2),
        (out_alpha * 255.0).round() as u8,
    ])
}

/// Makes everything outside the largest centred circle transparent, with a soft edge.
pub(crate) fn cut_circle(canvas: &mut RgbaImage) {
    let (w, h) = (canvas.width() as f32, canvas.height() as f32);
    let radius = w.min(h) / 2.0;
    for (x, y, pixel) in canvas.enumerate_pixels_mut() {
        let dx = x as f32 + 0.5 - w / 2.0;
        let dy = y as f32 + 0.5 - h / 2.0;
        let coverage = (radius - (dx * dx + dy * dy).sqrt() + 0.5).clamp(0.0, 1.0);
        pixel[3] = (f32::from(pixel[3]) * coverage).round() as u8;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Adjust;
    use crate::Color;

    const RED: [u8; 3] = [220, 30, 30];
    const NAVY: Color = Color([30, 58, 95]);

    /// A 200x200 grey photo with a red 40x40 square at (80, 60); the mask covers the square.
    fn photo_and_mask() -> (Photo, Mask) {
        let in_square = |x: u32, y: u32| (80..120).contains(&x) && (60..100).contains(&y);
        let photo = Photo::from_fn(200, 200, |x, y| {
            image::Rgb(if in_square(x, y) {
                RED
            } else {
                [128, 128, 128]
            })
        });
        let mask = Mask::from_fn(200, 200, |x, y| {
            image::Luma([if in_square(x, y) { 255 } else { 0 }])
        });
        (photo, mask)
    }

    fn identity() -> Placement {
        Placement {
            scale: 1.0,
            offset_x: 0.0,
            offset_y: 0.0,
        }
    }

    #[test]
    fn person_is_drawn_where_the_placement_says_and_background_elsewhere() {
        let (photo, mask) = photo_and_mask();
        let placement = Placement {
            scale: 0.5,
            offset_x: 10.0,
            offset_y: 20.0,
        };
        let out = compose(
            &photo,
            &mask,
            &Backdrop::Solid(NAVY),
            placement,
            (150, 120),
            Finish::plain(false, Quality::Final),
        );
        assert_eq!(out.dimensions(), (150, 120));

        // The square's centre (100, 80) lands at (10 + 50, 20 + 40).
        assert_eq!(out.get_pixel(60, 60).0, [RED[0], RED[1], RED[2], 255]);
        // The grey around the square is masked out, so the backdrop shows.
        assert_eq!(out.get_pixel(20, 30).0, [30, 58, 95, 255]);
        assert_eq!(out.get_pixel(140, 110).0, [30, 58, 95, 255]);
    }

    #[test]
    fn brightness_and_warmth_change_the_person_and_never_the_background() {
        let (photo, mask) = photo_and_mask();
        let draw = |adjust| {
            let finish = Finish {
                adjust,
                ..Finish::plain(false, Quality::Final)
            };
            compose(
                &photo,
                &mask,
                &Backdrop::Solid(NAVY),
                identity(),
                (200, 200),
                finish,
            )
        };
        let plain = draw(Adjust::default());
        let toned = draw(Adjust {
            brightness: -0.5,
            warmth: -0.5,
            ..Adjust::default()
        });
        assert_eq!(
            toned.get_pixel(5, 5),
            plain.get_pixel(5, 5),
            "background untouched"
        );
        let (before, after) = (plain.get_pixel(100, 80).0, toned.get_pixel(100, 80).0);
        assert!(
            after[0] < before[0],
            "darker and cooler: {before:?} -> {after:?}"
        );
    }

    #[test]
    fn transparent_backdrop_keeps_only_the_person() {
        let (photo, mask) = photo_and_mask();
        let out = compose(
            &photo,
            &mask,
            &Backdrop::Transparent,
            identity(),
            (200, 200),
            Finish::plain(false, Quality::Final),
        );
        assert_eq!(out.get_pixel(5, 5)[3], 0);
        assert_eq!(out.get_pixel(100, 80).0, [RED[0], RED[1], RED[2], 255]);
    }

    #[test]
    fn circle_crop_clears_the_corners_and_keeps_the_middle() {
        let (photo, mask) = photo_and_mask();
        let out = compose(
            &photo,
            &mask,
            &Backdrop::Solid(NAVY),
            identity(),
            (200, 200),
            Finish::plain(true, Quality::Final),
        );
        for (x, y) in [(0, 0), (199, 0), (0, 199), (199, 199)] {
            assert_eq!(out.get_pixel(x, y)[3], 0);
        }
        assert_eq!(out.get_pixel(100, 100)[3], 255);
        assert_eq!(out.get_pixel(100, 2)[3], 255);
    }

    #[test]
    fn photo_entirely_off_canvas_leaves_just_the_backdrop() {
        let (photo, mask) = photo_and_mask();
        let placement = Placement {
            scale: 1.0,
            offset_x: 500.0,
            offset_y: 0.0,
        };
        let out = compose(
            &photo,
            &mask,
            &Backdrop::Solid(NAVY),
            placement,
            (100, 100),
            Finish::plain(false, Quality::Final),
        );
        assert!(out.pixels().all(|p| p.0 == [30, 58, 95, 255]));
    }

    #[test]
    fn half_transparent_edge_blends_toward_the_backdrop() {
        let blended = over([255, 255, 255], 0.5, Rgba([0, 0, 0, 255]));
        assert!((120..=135).contains(&blended[0]));
        assert_eq!(blended[3], 255);
    }
}
