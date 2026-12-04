use std::path::Path;

use image::{DynamicImage, ImageDecoder, ImageReader};

use crate::{Error, Photo, Result};

/// Decodes a photo and turns it upright.
///
/// Phones often store pixels sideways and record the rotation in an EXIF tag;
/// `image` doesn't apply that tag on its own, so this does.
pub fn load(path: &Path) -> Result<Photo> {
    let decode_err = |source| Error::Decode {
        path: path.to_owned(),
        source,
    };

    let reader = ImageReader::open(path)
        .map_err(|source| Error::Io {
            path: path.to_owned(),
            source,
        })?
        .with_guessed_format()
        .map_err(|source| Error::Io {
            path: path.to_owned(),
            source,
        })?;

    let mut decoder = reader.into_decoder().map_err(decode_err)?;
    let orientation = decoder.orientation().map_err(decode_err)?;
    let mut image = DynamicImage::from_decoder(decoder).map_err(decode_err)?;
    image.apply_orientation(orientation);

    Ok(image.into_rgb8())
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::codecs::jpeg::JpegEncoder;
    use image::{ImageEncoder, RgbImage};

    /// A minimal big-endian TIFF block holding one tag: Orientation = `value`.
    fn exif_orientation(value: u16) -> Vec<u8> {
        let mut exif = b"MM\x00\x2a\x00\x00\x00\x08".to_vec(); // header, IFD at offset 8
        exif.extend_from_slice(&1u16.to_be_bytes()); // one entry
        exif.extend_from_slice(&0x0112u16.to_be_bytes()); // tag: Orientation
        exif.extend_from_slice(&3u16.to_be_bytes()); // type: SHORT
        exif.extend_from_slice(&1u32.to_be_bytes()); // count
        exif.extend_from_slice(&value.to_be_bytes());
        exif.extend_from_slice(&[0, 0]); // value padding
        exif.extend_from_slice(&0u32.to_be_bytes()); // no next IFD
        exif
    }

    #[test]
    fn rotation_tag_turns_a_landscape_file_into_a_portrait_photo() {
        // Stored 40 wide x 20 tall, tagged "rotate 90° clockwise to display".
        let stored = RgbImage::from_pixel(40, 20, image::Rgb([200, 100, 50]));
        let mut bytes = Vec::new();
        let mut encoder = JpegEncoder::new(&mut bytes);
        encoder.set_exif_metadata(exif_orientation(6)).unwrap();
        encoder
            .write_image(stored.as_raw(), 40, 20, image::ExtendedColorType::Rgb8)
            .unwrap();

        let dir = std::env::temp_dir().join("headshot-core-load-test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("rotated.jpg");
        std::fs::write(&path, bytes).unwrap();

        let photo = load(&path).unwrap();
        assert!(
            photo.height() > photo.width(),
            "expected portrait after rotation"
        );
    }
}
