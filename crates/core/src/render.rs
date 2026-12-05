use image::{Luma, RgbaImage};

use crate::compose::{cut_circle, over};
use crate::{
    Backdrop, Mask, Note, Nudge, Photo, Placement, Preset, Quality, ScaleBy, Subject, compose,
    frame,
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
        look.preset.circle,
        quality,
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

/// Colour that removed parts of the photo are tinted towards while touching up.
const REMOVED_TINT: [f32; 3] = [200.0, 40.0, 70.0];

/// As `render`, but for touching up: the parts of the photo the mask leaves out are shown
/// too, dimmed and tinted red, so it's clear what the Restore brush would bring back.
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
        false,
        Quality::Draft,
    );
    let cut_out = compose(source.photo, source.mask, &none, at, size, false, quality);

    let mut canvas = look.backdrop.render(width, height);
    for ((under, photo), top) in canvas
        .pixels_mut()
        .zip(whole.pixels())
        .zip(cut_out.pixels())
    {
        let removed = |c: usize| (f32::from(photo[c]) * 0.45 + REMOVED_TINT[c] * 0.35) as u8;
        let tinted = [removed(0), removed(1), removed(2)];
        *under = over(tinted, f32::from(photo[3]) / 255.0, *under);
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
    fn touching_up_shows_the_left_out_photo_tinted_and_the_person_as_usual() {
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
        // Beside it, the normal picture shows the backdrop; touching up shows the photo,
        // darker and redder than it really is.
        let (bx, by) = to_canvas(40.0, 160.0);
        assert_eq!(normal.image.get_pixel(bx, by).0, [10, 20, 120, 255]);
        let tinted = touching.image.get_pixel(bx, by).0;
        assert!(
            tinted[1] < 200 && tinted[1] > 60,
            "dimmed green: {tinted:?}"
        );
        assert!(tinted[0] > 40, "tinted red: {tinted:?}");
    }
}
