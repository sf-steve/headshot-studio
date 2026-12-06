use image::imageops::{self, FilterType};

use crate::{Mask, Photo, Placement};

/// A resized copy of a photo and its mask: smaller for fast previews, or larger when the
/// face is sharpened (`FaceSharpener`). Composing it with `Placement::for_reduced` gives
/// the same picture as the photo itself, just softer or sharper.
#[derive(Clone, Debug)]
pub struct Reduced {
    pub photo: Photo,
    pub mask: Mask,
    /// The copy's size divided by the photo's (1.0 if the photo was already small enough;
    /// above 1 for a sharpened photo).
    pub factor: f32,
}

impl Reduced {
    /// Shrinks so the long edge is at most `max_edge` pixels.
    pub fn new(photo: &Photo, mask: &Mask, max_edge: u32) -> Self {
        let (w, h) = photo.dimensions();
        let factor = (max_edge as f32 / w.max(h) as f32).min(1.0);
        if factor >= 1.0 {
            return Self {
                photo: photo.clone(),
                mask: mask.clone(),
                factor: 1.0,
            };
        }
        let (rw, rh) = (
            ((w as f32 * factor).round() as u32).max(1),
            ((h as f32 * factor).round() as u32).max(1),
        );
        Self {
            photo: imageops::resize(photo, rw, rh, FilterType::Triangle),
            mask: imageops::resize(mask, rw, rh, FilterType::Triangle),
            // Use the exact ratio so placements line up to the pixel.
            factor: rw as f32 / w as f32,
        }
    }
}

impl Reduced {
    /// This copy shrunk so its long edge is at most `max_edge` pixels, still measured
    /// against the photo itself.
    pub fn shrunk(&self, max_edge: u32) -> Self {
        let smaller = Self::new(&self.photo, &self.mask, max_edge);
        Self {
            factor: smaller.factor * self.factor,
            ..smaller
        }
    }
}

impl Placement {
    /// The same placement for a copy of the photo resized by `factor`.
    pub fn for_reduced(self, factor: f32) -> Self {
        Self {
            scale: self.scale / factor,
            ..self
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Backdrop, Color, Finish, FramingTargets, Nudge, Quality, ScaleBy, analyse, compose, frame,
    };

    /// A head-and-shoulders silhouette on a 1200x1500 photo, the person painted orange.
    fn person() -> (Photo, Mask) {
        let inside = |x: f32, y: f32| {
            let head = ((x - 600.0) / 200.0).powi(2) + ((y - 450.0) / 260.0).powi(2) <= 1.0;
            let body = y > 700.0 && (x - 600.0).abs() < 110.0 + (y - 700.0) * 1.5;
            head || body
        };
        let mask = Mask::from_fn(1200, 1500, |x, y| {
            image::Luma([if inside(x as f32, y as f32) { 255 } else { 0 }])
        });
        let photo = Photo::from_fn(1200, 1500, |x, y| {
            image::Rgb([230, 120 + (x % 50) as u8, (y % 40) as u8])
        });
        (photo, mask)
    }

    #[test]
    fn preview_from_the_reduced_copy_matches_the_full_size_render() {
        let (photo, mask) = person();
        let subject = analyse(&mask).unwrap();
        let backdrop = Backdrop::Solid(Color([20, 40, 80]));
        let size = 300;
        let nudge = Nudge {
            x: 0.05,
            y: -0.03,
            zoom: 1.2,
        };
        let placement = frame(
            &subject,
            &FramingTargets::default(),
            size,
            size,
            ScaleBy::HeadHeight,
        )
        .nudged(nudge, size, size);

        let full = compose(
            &photo,
            &mask,
            &backdrop,
            placement,
            (size, size),
            Finish::plain(true, Quality::Final),
        );
        let reduced = Reduced::new(&photo, &mask, 500);
        assert!(reduced.factor < 0.5);
        let preview = compose(
            &reduced.photo,
            &reduced.mask,
            &backdrop,
            placement.for_reduced(reduced.factor),
            (size, size),
            Finish::plain(true, Quality::Final),
        );

        // Same layout: the average difference per channel is tiny.
        let total: u64 = full
            .as_raw()
            .iter()
            .zip(preview.as_raw())
            .map(|(a, b)| u64::from(a.abs_diff(*b)))
            .sum();
        let mean = total as f64 / full.as_raw().len() as f64;
        assert!(mean < 2.0, "mean difference {mean}");
    }

    /// The photo drawn straight, and drawn from `copy`, at 300 x 300 with the same framing:
    /// the mean difference per channel.
    fn drawn_difference(photo: &Photo, mask: &Mask, copy: &Reduced) -> f64 {
        let subject = analyse(mask).unwrap();
        let backdrop = Backdrop::Solid(Color([20, 40, 80]));
        let placement = frame(
            &subject,
            &FramingTargets::default(),
            300,
            300,
            ScaleBy::HeadHeight,
        )
        .placement;
        let finish = Finish::plain(true, Quality::Final);
        let full = compose(photo, mask, &backdrop, placement, (300, 300), finish);
        let from_copy = compose(
            &copy.photo,
            &copy.mask,
            &backdrop,
            placement.for_reduced(copy.factor),
            (300, 300),
            finish,
        );
        let total: u64 = full
            .as_raw()
            .iter()
            .zip(from_copy.as_raw())
            .map(|(a, b)| u64::from(a.abs_diff(*b)))
            .sum();
        total as f64 / full.as_raw().len() as f64
    }

    /// A copy twice the photo's size, as a sharpened photo is.
    fn enlarged(photo: &Photo, mask: &Mask) -> Reduced {
        let (w, h) = (photo.width() * 2, photo.height() * 2);
        Reduced {
            photo: image::imageops::resize(photo, w, h, image::imageops::Triangle),
            mask: image::imageops::resize(mask, w, h, image::imageops::Triangle),
            factor: 2.0,
        }
    }

    #[test]
    fn an_enlarged_copy_draws_like_the_photo() {
        let (photo, mask) = person();
        let mean = drawn_difference(&photo, &mask, &enlarged(&photo, &mask));
        assert!(mean < 2.0, "mean difference {mean}");
    }

    #[test]
    fn shrinking_an_enlarged_copy_still_draws_like_the_photo() {
        let (photo, mask) = person();
        let shrunk = enlarged(&photo, &mask).shrunk(500);
        assert_eq!(shrunk.photo.width().max(shrunk.photo.height()), 500);
        assert!(
            shrunk.factor < 0.5,
            "measured against the photo: {}",
            shrunk.factor
        );
        let mean = drawn_difference(&photo, &mask, &shrunk);
        assert!(mean < 2.0, "mean difference {mean}");
    }

    #[test]
    fn small_photos_are_kept_as_they_are() {
        let (photo, mask) = (Photo::new(300, 200), Mask::new(300, 200));
        let reduced = Reduced::new(&photo, &mask, 500);
        assert_eq!(reduced.factor, 1.0);
        assert_eq!(reduced.photo.dimensions(), (300, 200));
    }
}
