//! Writing PNG files.
//!
//! Full colour keeps every visible pixel exactly, and is written as small as the pure-Rust
//! encoder allows: RGB when nothing is transparent, and the hidden colour behind
//! transparent pixels made uniform. On the test exports that's 13 to 15% smaller than the
//! `image` crate's own PNGs, at no cost in time.
//!
//! "Smallest" reduces the picture to at most 256 colours, like TinyPNG, for files about
//! 70% smaller (PLAN.md, milestone 12). Solid pixels go through `quantette`'s k-means with
//! dithering, so gradients stay smooth. The soft edges of a circle or a transparent
//! background get a few palette entries of their own, chosen with their transparency.

use std::collections::HashMap;

use image::{RgbImage, RgbaImage};
use serde::{Deserialize, Serialize};

/// How hard to squeeze PNG files.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PngSize {
    /// Every visible pixel exactly as drawn.
    #[default]
    Full,
    /// At most 256 colours, dithered so gradients stay smooth: about 70% smaller.
    Smallest,
}

impl PngSize {
    pub fn describe(self) -> &'static str {
        match self {
            PngSize::Full => "full colour",
            PngSize::Smallest => "256 colours",
        }
    }
}

/// Palette entries kept for soft edge pixels (partly transparent), when there are any.
const EDGE_COLOURS: usize = 32;
/// Rounds of k-means for the edge colours. They settle within about ten.
const EDGE_ROUNDS: usize = 12;

/// The PNG file for `image`.
pub fn encode_png(image: &RgbaImage, size: PngSize) -> Result<Vec<u8>, png::EncodingError> {
    if size == PngSize::Smallest
        && let Some(indexed) = reduce_colours(image)
    {
        return write_indexed(&indexed);
    }
    write_full(image)
}

fn write_full(image: &RgbaImage) -> Result<Vec<u8>, png::EncodingError> {
    let opaque = image.pixels().all(|p| p[3] == 255);
    let (colour, data) = if opaque {
        let rgb: Vec<u8> = image.pixels().flat_map(|p| [p[0], p[1], p[2]]).collect();
        (png::ColorType::Rgb, rgb)
    } else {
        (png::ColorType::Rgba, fill_hidden(image).into_raw())
    };
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, image.width(), image.height());
        encoder.set_color(colour);
        encoder.set_depth(png::BitDepth::Eight);
        // The fdeflate encoder, which is tuned for PNG: on headshots it beat zlib's levels
        // 3 to 9 for size as well as speed.
        encoder.set_compression(png::Compression::Fast);
        encoder.set_filter(png::Filter::Adaptive);
        let mut writer = encoder.write_header()?;
        writer.write_image_data(&data)?;
        writer.finish()?;
    }
    Ok(out)
}

fn write_indexed(indexed: &Indexed) -> Result<Vec<u8>, png::EncodingError> {
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, indexed.width, indexed.height);
        encoder.set_color(png::ColorType::Indexed);
        encoder.set_depth(png::BitDepth::Eight);
        let rgb: Vec<u8> = indexed
            .palette
            .iter()
            .flat_map(|c| [c[0], c[1], c[2]])
            .collect();
        encoder.set_palette(rgb);
        if indexed.palette.iter().any(|c| c[3] < 255) {
            let alpha: Vec<u8> = indexed.palette.iter().map(|c| c[3]).collect();
            encoder.set_trns(alpha);
        }
        // Palette images compress best unfiltered (249 KB against 290 KB adaptive).
        encoder.set_deflate_compression(png::DeflateCompression::Level(9));
        encoder.set_filter(png::Filter::NoFilter);
        let mut writer = encoder.write_header()?;
        writer.write_image_data(&indexed.indices)?;
        writer.finish()?;
    }
    Ok(out)
}

/// The picture with the colour behind fully transparent pixels replaced by the nearest
/// visible colour in the same row, or in the nearest row with anything visible. Nothing
/// visible changes, it compresses far better than the hidden picture, and programs that
/// resize without regard to transparency still blend edges with the right colour.
pub fn fill_hidden(image: &RgbaImage) -> RgbaImage {
    let mut out = image.clone();
    let (width, height) = out.dimensions();
    let mut has_visible = vec![false; height as usize];
    for y in 0..height {
        let Some(first) = (0..width).find(|&x| out.get_pixel(x, y)[3] > 0) else {
            continue;
        };
        has_visible[y as usize] = true;
        let mut carry = rgb_of(out.get_pixel(first, y));
        for x in 0..width {
            let pixel = out.get_pixel_mut(x, y);
            if pixel[3] == 0 {
                pixel.0[..3].copy_from_slice(&carry);
            } else {
                carry = rgb_of(pixel);
            }
        }
    }
    for y in 0..height {
        if has_visible[y as usize] {
            continue;
        }
        let above = (0..y).rev().find(|&s| has_visible[s as usize]);
        let below = (y + 1..height).find(|&s| has_visible[s as usize]);
        for x in 0..width {
            let colour = above
                .or(below)
                .map_or([0, 0, 0], |s| rgb_of(out.get_pixel(x, s)));
            out.get_pixel_mut(x, y).0[..3].copy_from_slice(&colour);
        }
    }
    out
}

fn rgb_of(pixel: &image::Rgba<u8>) -> [u8; 3] {
    [pixel[0], pixel[1], pixel[2]]
}

/// A picture of at most 256 colours: a palette, with transparency, and one index per pixel.
#[derive(Clone, Debug)]
pub struct Indexed {
    pub width: u32,
    pub height: u32,
    pub palette: Vec<[u8; 4]>,
    pub indices: Vec<u8>,
}

impl Indexed {
    /// The picture as it is, if it already has at most 256 colours.
    fn exact(image: &RgbaImage) -> Option<Self> {
        let mut palette = Vec::new();
        let mut lookup = HashMap::new();
        let mut indices = Vec::with_capacity(image.len() / 4);
        for pixel in image.pixels() {
            indices.push(index_of(pixel.0, &mut palette, &mut lookup)?);
        }
        Some(Self {
            width: image.width(),
            height: image.height(),
            palette,
            indices,
        })
    }

    /// The picture this stands for.
    pub fn to_image(&self) -> RgbaImage {
        let pixels = self
            .indices
            .iter()
            .flat_map(|&i| self.palette[usize::from(i)])
            .collect();
        RgbaImage::from_raw(self.width, self.height, pixels)
            .unwrap_or_else(|| RgbaImage::new(self.width, self.height))
    }
}

/// The palette index for `colour`, adding it if it's new; `None` once 256 are taken.
fn index_of(
    colour: [u8; 4],
    palette: &mut Vec<[u8; 4]>,
    lookup: &mut HashMap<[u8; 4], u8>,
) -> Option<u8> {
    if let Some(&index) = lookup.get(&colour) {
        return Some(index);
    }
    let index = u8::try_from(palette.len()).ok()?;
    palette.push(colour);
    lookup.insert(colour, index);
    Some(index)
}

/// Reduces the picture to at most 256 colours. `None` if it can't (it then stays in full
/// colour), which only a picture too big for `quantette` (over 4 billion pixels) causes.
pub fn reduce_colours(image: &RgbaImage) -> Option<Indexed> {
    if let Some(exact) = Indexed::exact(image) {
        return Some(exact);
    }

    // The most common solid colour stands in for everything else while the solid colours
    // are chosen, so transparent and soft pixels don't use up palette entries.
    let mut counts: HashMap<[u8; 3], u32> = HashMap::new();
    for pixel in image.pixels().filter(|p| p[3] == 255) {
        *counts.entry(rgb_of(pixel)).or_default() += 1;
    }
    let filler = counts
        .iter()
        .max_by_key(|&(colour, count)| (*count, *colour))
        .map_or([0, 0, 0], |(colour, _)| *colour);

    let soft: Vec<[f32; 4]> = image
        .pixels()
        .filter(|p| p[3] > 0 && p[3] < 255)
        .map(premultiply)
        .collect();
    let centres = edge_centres(&soft, EDGE_COLOURS.min(soft.len()));
    let edge_entries: Vec<[u8; 4]> = centres.iter().map(unpremultiply).collect();
    let has_clear = image.pixels().any(|p| p[3] == 0);
    let solid_colours = 256 - centres.len() - usize::from(has_clear);

    let solid: Vec<[u8; 3]> = if counts.is_empty() {
        Vec::new()
    } else {
        let rgb = RgbImage::from_fn(image.width(), image.height(), |x, y| {
            let pixel = image.get_pixel(x, y);
            image::Rgb(if pixel[3] == 255 {
                rgb_of(pixel)
            } else {
                filler
            })
        });
        let input = quantette::ImageBuf::try_from(rgb).ok()?;
        let size = quantette::PaletteSize::try_from(u16::try_from(solid_colours).ok()?).ok()?;
        quantette::Pipeline::new()
            .palette_size(size)
            .quantize_method(quantette::QuantizeMethod::kmeans())
            .parallel(true)
            .input_image(input.as_ref())
            .output_srgb8_image()
            .as_slice()
            .iter()
            .map(|c| [c.red, c.green, c.blue])
            .collect()
    };

    let mut palette = Vec::new();
    let mut lookup = HashMap::new();
    let mut indices = Vec::with_capacity(image.len() / 4);
    for (i, pixel) in image.pixels().enumerate() {
        let colour = match pixel[3] {
            0 => [filler[0], filler[1], filler[2], 0],
            255 => {
                let [r, g, b] = *solid.get(i)?;
                [r, g, b, 255]
            }
            _ => edge_entries[nearest(&centres, &premultiply(pixel))],
        };
        indices.push(index_of(colour, &mut palette, &mut lookup)?);
    }
    Some(Indexed {
        width: image.width(),
        height: image.height(),
        palette,
        indices,
    })
}

/// A pixel with its colour scaled by its opacity, so distances between soft pixels are
/// what's seen over any background.
fn premultiply(pixel: &image::Rgba<u8>) -> [f32; 4] {
    let alpha = f32::from(pixel[3]) / 255.0;
    [
        f32::from(pixel[0]) * alpha,
        f32::from(pixel[1]) * alpha,
        f32::from(pixel[2]) * alpha,
        f32::from(pixel[3]),
    ]
}

/// Back from `premultiply`. Edge entries stay strictly between clear and solid.
fn unpremultiply(centre: &[f32; 4]) -> [u8; 4] {
    let alpha = (centre[3] / 255.0).max(1.0 / 255.0);
    let channel = |c: f32| (c / alpha).round().clamp(0.0, 255.0) as u8;
    [
        channel(centre[0]),
        channel(centre[1]),
        channel(centre[2]),
        centre[3].round().clamp(1.0, 254.0) as u8,
    ]
}

fn distance(a: &[f32; 4], b: &[f32; 4]) -> f32 {
    a.iter().zip(b).map(|(x, y)| (x - y) * (x - y)).sum()
}

fn nearest(centres: &[[f32; 4]], pixel: &[f32; 4]) -> usize {
    let mut best = (0, f32::INFINITY);
    for (i, centre) in centres.iter().enumerate() {
        let d = distance(centre, pixel);
        if d < best.1 {
            best = (i, d);
        }
    }
    best.0
}

/// `count` colours for the soft pixels, by k-means, starting from evenly spread samples
/// sorted by opacity and brightness so the result is the same every time.
fn edge_centres(soft: &[[f32; 4]], count: usize) -> Vec<[f32; 4]> {
    if count == 0 {
        return Vec::new();
    }
    let mut sorted = soft.to_vec();
    sorted.sort_by(|a, b| {
        let key = |p: &[f32; 4]| (p[3], p[0] + p[1] + p[2]);
        key(a)
            .partial_cmp(&key(b))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut centres: Vec<[f32; 4]> = (0..count)
        .map(|i| sorted[i * sorted.len() / count])
        .collect();
    for _ in 0..EDGE_ROUNDS {
        let mut sums = vec![([0.0f32; 4], 0u32); count];
        for pixel in soft {
            let (sum, n) = &mut sums[nearest(&centres, pixel)];
            for (s, p) in sum.iter_mut().zip(pixel) {
                *s += p;
            }
            *n += 1;
        }
        for (centre, (sum, n)) in centres.iter_mut().zip(&sums) {
            if *n > 0 {
                *centre = sum.map(|s| s / *n as f32);
            }
        }
    }
    centres
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A photo-like picture: a smooth gradient with fine texture, a solid disc in the
    /// middle, soft-edged, and the corners transparent when `transparent` is set.
    fn picture(transparent: bool) -> RgbaImage {
        RgbaImage::from_fn(240, 200, |x, y| {
            let (fx, fy) = (x as f32 / 239.0, y as f32 / 199.0);
            let texture = ((x * 7 + y * 13) % 5) as f32;
            let mut pixel = [
                (40.0 + 180.0 * fx + texture) as u8,
                (90.0 + 120.0 * fy) as u8,
                (200.0 - 150.0 * fx * fy + texture) as u8,
                255,
            ];
            let d = ((x as f32 - 120.0).powi(2) + (y as f32 - 100.0).powi(2)).sqrt();
            if d < 50.0 {
                pixel = [230, 160, (120.0 + texture * 4.0) as u8, 255];
            }
            if transparent {
                // Clear outside a radius of 95, soft over the last 6 pixels.
                let coverage = ((95.0 - d) / 6.0).clamp(0.0, 1.0);
                pixel[3] = (255.0 * coverage).round() as u8;
            }
            image::Rgba(pixel)
        })
    }

    fn decode(bytes: &[u8]) -> (RgbaImage, image::ColorType) {
        let decoded = image::load_from_memory(bytes).unwrap();
        let colour = decoded.color();
        (decoded.into_rgba8(), colour)
    }

    /// Average difference as seen, over mid grey, in levels of 255.
    fn seen_difference(a: &RgbaImage, b: &RgbaImage) -> f32 {
        let seen = |p: &image::Rgba<u8>, c: usize| {
            let alpha = f32::from(p[3]) / 255.0;
            f32::from(p[c]) * alpha + 128.0 * (1.0 - alpha)
        };
        let total: f32 = a
            .pixels()
            .zip(b.pixels())
            .map(|(p, q)| (0..3).map(|c| (seen(p, c) - seen(q, c)).abs()).sum::<f32>())
            .sum();
        total / (a.len() as f32 / 4.0 * 3.0)
    }

    #[test]
    fn full_colour_keeps_every_visible_pixel_and_drops_alpha_when_opaque() {
        for transparent in [false, true] {
            let original = picture(transparent);
            let (decoded, colour) = decode(&encode_png(&original, PngSize::Full).unwrap());
            let expected = if transparent {
                image::ColorType::Rgba8
            } else {
                image::ColorType::Rgb8
            };
            assert_eq!(colour, expected);
            for (p, q) in original.pixels().zip(decoded.pixels()) {
                assert_eq!(p[3], q[3]);
                if p[3] > 0 {
                    assert_eq!(p, q);
                }
            }
        }
    }

    #[test]
    fn hidden_pixels_take_the_nearest_visible_colour() {
        let mut image = RgbaImage::from_pixel(6, 3, image::Rgba([9, 9, 9, 0]));
        image.put_pixel(2, 1, image::Rgba([200, 10, 10, 255]));
        image.put_pixel(4, 1, image::Rgba([10, 200, 10, 128]));
        let filled = fill_hidden(&image);
        let rgb = |x, y| rgb_of(filled.get_pixel(x, y));
        // Along the row: the first visible colour to its left edge, then each visible
        // colour carried to the right.
        assert_eq!(rgb(0, 1), [200, 10, 10]);
        assert_eq!(rgb(3, 1), [200, 10, 10]);
        assert_eq!(rgb(5, 1), [10, 200, 10]);
        // Rows with nothing visible copy the nearest row that has something.
        assert_eq!(rgb(0, 0), [200, 10, 10]);
        assert_eq!(rgb(5, 2), [10, 200, 10]);
        // Nothing visible changed.
        assert!(
            filled
                .pixels()
                .zip(image.pixels())
                .all(|(a, b)| a[3] == b[3])
        );
        assert_eq!(filled.get_pixel(4, 1), image.get_pixel(4, 1));
    }

    #[test]
    fn smallest_has_at_most_256_colours_and_looks_the_same() {
        for transparent in [false, true] {
            let original = picture(transparent);
            let full = encode_png(&original, PngSize::Full).unwrap();
            let small = encode_png(&original, PngSize::Smallest).unwrap();
            let (decoded, _) = decode(&small);
            let colours: std::collections::HashSet<_> = decoded.pixels().collect();
            assert!(colours.len() <= 256, "{} colours", colours.len());
            assert!(
                small.len() < full.len(),
                "{} >= {}",
                small.len(),
                full.len()
            );
            let difference = seen_difference(&original, &decoded);
            assert!(difference < 3.0, "looks different: {difference}");
            // Clear stays clear, solid stays solid, soft stays soft.
            for (p, q) in original.pixels().zip(decoded.pixels()) {
                match p[3] {
                    0 => assert_eq!(q[3], 0),
                    255 => assert_eq!(q[3], 255),
                    a => assert!(q[3] > 0 && q[3] < 255 && q[3].abs_diff(a) < 64),
                }
            }
        }
    }

    #[test]
    fn a_picture_with_few_colours_is_kept_exactly() {
        let image = RgbaImage::from_fn(50, 40, |x, y| {
            image::Rgba([
                (x % 10) as u8 * 20,
                (y % 8) as u8 * 30,
                7,
                if x < 5 { 0 } else { 255 },
            ])
        });
        let indexed = reduce_colours(&image).unwrap();
        assert_eq!(indexed.to_image(), image);
        let (decoded, colour) = decode(&encode_png(&image, PngSize::Smallest).unwrap());
        assert_eq!(colour, image::ColorType::Rgba8);
        assert_eq!(decoded, image);
    }
}
