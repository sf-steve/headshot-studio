use image::RgbaImage;

use crate::{Mask, Photo};

/// The photo with the mask as its alpha channel.
pub fn cutout(photo: &Photo, mask: &Mask) -> RgbaImage {
    assert_eq!(
        photo.dimensions(),
        mask.dimensions(),
        "mask must match the photo"
    );
    RgbaImage::from_fn(photo.width(), photo.height(), |x, y| {
        let [r, g, b] = photo.get_pixel(x, y).0;
        image::Rgba([r, g, b, mask.get_pixel(x, y)[0]])
    })
}
