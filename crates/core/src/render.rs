use image::{Luma, RgbaImage};

use crate::compose::{Finish, cut_circle, over};
use crate::{
    Adjust, Backdrop, Mask, Note, Nudge, Photo, Placement, Preset, Quality, ScaleBy, Subject,
    compose, frame,
};

/// A photo ready to draw.
#[derive(Clone, Copy)]
pub struct Source<'a> {
    /// The photo and mask: full size, or a reduced copy.
    pub photo: &'a Photo,
    pub mask: &'a Mask,
    /// Their size relative to the photo the subject was measured on (1.0 for full size).
    pub factor: f32,
    pub subject: &'a Subject,
    /// The photo's own edge (and later colour) adjustments.
    pub adjust: Adjust,
}

/// What to draw it with.
#[derive(Clone, Copy)]
pub struct Look<'a> {
    pub preset: &'a Preset,
    pub backdrop: &'a Backdrop,
}

/// A finished picture and the notes the user should see about it.
pub struct Rendered {
    pub image: RgbaImage,
    pub notes: Vec<Note>,
    /// Where the full-size photo landed: `canvas = photo * scale + offset`.
    pub placement: Placement,
}

/// Frames the subject with the preset and draws it at `size`: the preset's own size for
/// export, or a smaller one of the same shape for previews and thumbnails. Everything
/// that draws a headshot goes through here, so they all agree.
pub fn render(
    source: Source,
    look: Look,
    nudge: Nudge,
    (width, height): (u32, u32),
    quality: Quality,
) -> Rendered {
    let (placement, notes) = place(source, look, nudge, (width, height));
    let image = compose(
        source.photo,
        source.mask,
        look.backdrop,
        placement.for_reduced(source.factor),
        (width, height),
        Finish {
            circle: look.preset.circle,
            quality,
            adjust: source.adjust,
        },
    );
    Rendered {
        image,
        notes,
        placement,
    }
}

/// Where the full-size photo goes on a canvas of this size, and the notes about it.
fn place(
    source: Source,
    look: Look,
    nudge: Nudge,
    (width, height): (u32, u32),
) -> (Placement, Vec<Note>) {
    let framing = frame(
        source.subject,
        &look.preset.framing,
        width,
        height,
        ScaleBy::HeadHeight,
    );
    let placement = framing.nudged(nudge, width, height);
    let notes = framing.notes_for(source.subject, placement, width, height);
    (placement, notes)
}

/// How much of the photo shows through where the mask leaves it out, in the touch-up
/// view: enough to see what's there, faint enough to be clearly not in the picture.
const GHOST_OPACITY: f32 = 0.4;

/// As `render`, but for the Restore brush: the parts of the photo the mask leaves out show
/// as a faint grey ghost over the background, so it's clear what Restore would bring back
/// and that it isn't in the picture now.
pub fn render_touch_up(
    source: Source,
    look: Look,
    nudge: Nudge,
    (width, height): (u32, u32),
    quality: Quality,
) -> Rendered {
    let (placement, notes) = place(source, look, nudge, (width, height));
    let at = placement.for_reduced(source.factor);
    let (photo_w, photo_h) = source.photo.dimensions();
    let everything = Mask::from_pixel(photo_w, photo_h, Luma([255]));
    let none = Backdrop::Transparent;
    let size = (width, height);
    let whole = compose(
        source.photo,
        &everything,
        &none,
        at,
        size,
        Finish::plain(false, Quality::Draft),
    );
    let finish = Finish {
        circle: false,
        quality,
        adjust: source.adjust,
    };
    let cut_out = compose(source.photo, source.mask, &none, at, size, finish);

    let mut canvas = look.backdrop.render(width, height);
    for ((under, photo), top) in canvas
        .pixels_mut()
        .zip(whole.pixels())
        .zip(cut_out.pixels())
    {
        let grey = (0.2126 * f32::from(photo[0])
            + 0.7152 * f32::from(photo[1])
            + 0.0722 * f32::from(photo[2]))
        .round() as u8;
        let ghost = GHOST_OPACITY * f32::from(photo[3]) / 255.0;
        *under = over([grey; 3], ghost, *under);
        *under = over([top[0], top[1], top[2]], f32::from(top[3]) / 255.0, *under);
    }
    if look.preset.circle {
        cut_circle(&mut canvas);
    }
    Rendered {
        image: canvas,
        notes,
        placement,
    }
}

/// The preset's shape, scaled so the long edge is `max_edge`.
pub fn scaled_size(preset: &Preset, max_edge: u32) -> (u32, u32) {
    let fit = max_edge as f32 / preset.width.max(preset.height) as f32;
    (
        ((preset.width as f32 * fit).round() as u32).max(1),
        ((preset.height as f32 * fit).round() as u32).max(1),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Color, FramingTargets, analyse};

    #[test]
    fn the_restore_view_shows_the_left_out_photo_as_a_faint_grey_ghost() {
        // A green photo; the mask keeps a head and shoulders in the middle.
        let photo = Photo::from_pixel(400, 500, image::Rgb([40, 200, 60]));
        let mask = Mask::from_fn(400, 500, |x, y| {
            let (x, y) = (x as f32, y as f32);
            let head = ((x - 200.0) / 70.0).powi(2) + ((y - 160.0) / 90.0).powi(2) <= 1.0;
            let body = y > 250.0 && (x - 200.0).abs() < 50.0 + (y - 250.0) * 1.5;
            Luma([if head || body { 255 } else { 0 }])
        });
        let subject = analyse(&mask).unwrap();
        let source = Source {
            photo: &photo,
            mask: &mask,
            factor: 1.0,
            subject: &subject,
            adjust: Adjust::default(),
        };
        let preset = Preset {
            name: "Test".into(),
            width: 300,
            height: 300,
            background: crate::Background::Solid {
                color: Color([10, 20, 120]),
            },
            framing: FramingTargets::default(),
            circle: false,
        };
        let backdrop = Backdrop::Solid(Color([10, 20, 120]));
        let look = Look {
            preset: &preset,
            backdrop: &backdrop,
        };
        let size = (300, 300);
        let normal = render(source, look, Nudge::default(), size, Quality::Final);
        let touching = render_touch_up(source, look, Nudge::default(), size, Quality::Final);
        assert_eq!(normal.placement, touching.placement);

        let to_canvas = |x: f32, y: f32| {
            let p = normal.placement;
            (
                (x * p.scale + p.offset_x) as u32,
                (y * p.scale + p.offset_y) as u32,
            )
        };
        // On the head, both show the photo as it is.
        let (hx, hy) = to_canvas(200.0, 160.0);
        assert_eq!(
            normal.image.get_pixel(hx, hy),
            touching.image.get_pixel(hx, hy)
        );
        // Beside it, the normal picture shows the backdrop. The Restore view shows the
        // photo there too, but grey (the green is gone) and see-through: nearer the
        // backdrop than the photo.
        let (bx, by) = to_canvas(40.0, 160.0);
        let backdrop = [10i32, 20, 120];
        assert_eq!(normal.image.get_pixel(bx, by).0, [10, 20, 120, 255]);
        let ghost = touching.image.get_pixel(bx, by).0.map(i32::from);
        assert!((ghost[1] - ghost[0]).abs() < 15, "grey: {ghost:?}");
        let distance = |a: [i32; 3], b: [i32; 3]| (0..3).map(|c| (a[c] - b[c]).abs()).sum::<i32>();
        let ghost = [ghost[0], ghost[1], ghost[2]];
        assert!(distance(ghost, backdrop) > 40, "visible: {ghost:?}");
        assert!(
            distance(ghost, backdrop) < distance(ghost, [40, 200, 60]),
            "faint: {ghost:?}"
        );
    }

    #[test]
    fn edge_adjustments_look_the_same_at_preview_and_export_size() {
        let photo = Photo::from_fn(400, 500, |x, y| {
            image::Rgb([(x % 200) as u8, 120, (y % 90) as u8])
        });
        // A soft-edged head and shoulders, as the model makes them.
        let mask = Mask::from_fn(400, 500, |x, y| {
            let (x, y) = (x as f32, y as f32);
            let head = ((x - 200.0) / 70.0).powi(2) + ((y - 160.0) / 90.0).powi(2);
            let body = if y > 250.0 {
                ((x - 200.0).abs() - 50.0 - (y - 250.0) * 1.5) / 10.0
            } else {
                9.0
            };
            let inside = (1.0 - (head.sqrt() - 1.0) * 12.0)
                .min(1.0 - body)
                .clamp(0.0, 1.0);
            Luma([(inside * 255.0) as u8])
        });
        let subject = analyse(&mask).unwrap();
        let preset = Preset {
            name: "Test".into(),
            width: 600,
            height: 600,
            background: crate::Background::Solid {
                color: Color([0, 177, 64]),
            },
            framing: FramingTargets::default(),
            circle: false,
        };
        let backdrop = Backdrop::Solid(Color([0, 177, 64]));
        let look = Look {
            preset: &preset,
            backdrop: &backdrop,
        };
        let draw = |adjust: Adjust, size: u32| {
            let source = Source {
                photo: &photo,
                mask: &mask,
                factor: 1.0,
                subject: &subject,
                adjust,
            };
            render(source, look, Nudge::default(), (size, size), Quality::Final).image
        };
        let adjust = Adjust {
            tighten: 0.8,
            soften: 0.8,
            brightness: 0.4,
            warmth: 0.5,
        };
        let export =
            image::imageops::resize(&draw(adjust, 600), 300, 300, image::imageops::Triangle);
        let preview = draw(adjust, 300);
        let untouched = draw(Adjust::default(), 300);
        let mean = |a: &RgbaImage, b: &RgbaImage| {
            let total: u64 = a
                .as_raw()
                .iter()
                .zip(b.as_raw())
                .map(|(x, y)| u64::from(x.abs_diff(*y)))
                .sum();
            total as f64 / a.as_raw().len() as f64
        };
        assert!(mean(&preview, &untouched) > 0.2, "the adjustment shows");
        assert!(
            mean(&preview, &export) < mean(&preview, &untouched) / 2.0,
            "preview and export agree"
        );
    }
}
