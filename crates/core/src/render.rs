use image::RgbaImage;

use crate::{
    Backdrop, Mask, Note, Nudge, Photo, Preset, Quality, ScaleBy, Subject, compose, frame,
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
    let framing = frame(
        source.subject,
        &look.preset.framing,
        width,
        height,
        ScaleBy::HeadHeight,
    );
    let placement = framing.nudged(nudge, width, height);
    let notes = framing.notes_for(source.subject, placement, width, height);
    let image = compose(
        source.photo,
        source.mask,
        look.backdrop,
        placement.for_reduced(source.factor),
        (width, height),
        look.preset.circle,
        quality,
    );
    Rendered { image, notes }
}

/// The preset's shape, scaled so the long edge is `max_edge`.
pub fn scaled_size(preset: &Preset, max_edge: u32) -> (u32, u32) {
    let fit = max_edge as f32 / preset.width.max(preset.height) as f32;
    (
        ((preset.width as f32 * fit).round() as u32).max(1),
        ((preset.height as f32 * fit).round() as u32).max(1),
    )
}
