//! Cleans up the colour of half-transparent edge pixels.
//!
//! Where the mask is partly transparent (hair, soft edges), the photo's pixel is a mix of
//! the person and the old background. Drawn on a new backdrop as it is, that mix shows as
//! a halo of the old background's colour: a pale outline around dark hair shot against
//! a white wall, for example.
//!
//! This estimates the person's own colour there with "blur fusion" (Forte and Pitié,
//! "Approximate Fast Foreground Colour Estimation", ICIP 2021). It takes local averages
//! of the person's colour and of the background's colour around each pixel, then gives
//! the person whatever part of the pixel the background doesn't explain. Two passes: a
//! wide one, then a fine one seeded with the first one's estimates.

use image::{GrayImage, RgbImage};

/// The fine pass's window, as a fraction of the wide one (the paper uses 90 and 6).
const FINE_PASS: f32 = 6.0 / 90.0;

/// Replaces the colour of partly transparent pixels in `colour` with an estimate of the
/// person's own colour. Fully opaque and fully transparent pixels are left exactly as
/// they were. `window` is the width in pixels of the wide pass's neighbourhood.
pub fn clean_edges(colour: &mut RgbImage, alpha: &GrayImage, window: u32) {
    assert_eq!(
        colour.dimensions(),
        alpha.dimensions(),
        "alpha must match the colour"
    );
    let is_partial = |a: u8| a > 0 && a < 255;
    if !alpha.pixels().any(|p| is_partial(p[0])) {
        return; // nothing to clean
    }

    let (w, h) = colour.dimensions();
    let size = Size {
        w: w as usize,
        h: h as usize,
    };
    let a: Vec<f32> = alpha.pixels().map(|p| f32::from(p[0]) / 255.0).collect();
    let image: [Vec<f32>; 3] =
        std::array::from_fn(|c| colour.pixels().map(|p| f32::from(p[c])).collect());

    let wide = (window as usize).max(3);
    let fine = ((window as f32 * FINE_PASS).round() as usize).max(3);
    let (foreground, background) = blur_fusion(size, &image, &image, &image, &a, wide);
    let (foreground, _) = blur_fusion(size, &image, &foreground, &background, &a, fine);

    for (i, pixel) in colour.pixels_mut().enumerate() {
        if is_partial(alpha.as_raw()[i]) {
            for (c, plane) in foreground.iter().enumerate() {
                pixel[c] = plane[i].round().clamp(0.0, 255.0) as u8;
            }
        }
    }
}

#[derive(Clone, Copy)]
struct Size {
    w: usize,
    h: usize,
}

type Planes = [Vec<f32>; 3];

/// One pass: returns the new foreground estimate and the local background average.
fn blur_fusion(
    size: Size,
    image: &Planes,
    foreground: &Planes,
    background: &Planes,
    a: &[f32],
    window: usize,
) -> (Planes, Planes) {
    const EPSILON: f32 = 1e-5;
    let blurred_a = box_blur(size, a, window);
    let mut new_foreground: Planes = Default::default();
    let mut blurred_background: Planes = Default::default();
    for c in 0..3 {
        let fa: Vec<f32> = foreground[c].iter().zip(a).map(|(f, a)| f * a).collect();
        let b1a: Vec<f32> = background[c]
            .iter()
            .zip(a)
            .map(|(b, a)| b * (1.0 - a))
            .collect();
        let (fa, b1a) = (box_blur(size, &fa, window), box_blur(size, &b1a, window));

        let mut f = Vec::with_capacity(a.len());
        let mut b = Vec::with_capacity(a.len());
        for i in 0..a.len() {
            let local_f = fa[i] / (blurred_a[i] + EPSILON);
            let local_b = b1a[i] / ((1.0 - blurred_a[i]) + EPSILON);
            // The part of the pixel the local mix doesn't explain goes to the person.
            let unexplained = image[c][i] - a[i] * local_f - (1.0 - a[i]) * local_b;
            f.push((local_f + a[i] * unexplained).clamp(0.0, 255.0));
            b.push(local_b);
        }
        new_foreground[c] = f;
        blurred_background[c] = b;
    }
    (new_foreground, blurred_background)
}

/// Mean over a `window` x `window` square around each pixel, counting only the pixels
/// inside the image. Separable, with running sums, so the cost doesn't grow with `window`,
/// and both passes read memory row by row, which keeps them fast.
fn box_blur(size: Size, plane: &[f32], window: usize) -> Vec<f32> {
    let reach = window / 2;
    let Size { w, h } = size;
    // 1 / (pixels in the window) at each position along a line; only the ends differ.
    // Multiplying by these is much faster than dividing at every pixel.
    let inverse_counts = |len: usize| -> Vec<f32> {
        (0..len)
            .map(|k| 1.0 / ((k + reach + 1).min(len) - k.saturating_sub(reach)) as f32)
            .collect()
    };

    // Along each row, from running totals.
    let mut rows = vec![0.0f32; plane.len()];
    let mut totals = vec![0.0f32; w + 1];
    let along = inverse_counts(w);
    for (src, dst) in plane.chunks_exact(w).zip(rows.chunks_exact_mut(w)) {
        for (k, value) in src.iter().enumerate() {
            totals[k + 1] = totals[k] + value;
        }
        for (k, out) in dst.iter_mut().enumerate() {
            let (lo, hi) = (k.saturating_sub(reach), (k + reach + 1).min(w));
            *out = (totals[hi] - totals[lo]) * along[k];
        }
    }

    // Down each column, a whole row at a time: keep the sum of the rows in the window
    // and slide it down by adding the row entering and removing the row leaving.
    let mut out = vec![0.0f32; plane.len()];
    let mut column = vec![0.0f32; w];
    let down = inverse_counts(h);
    let row = |y: usize| &rows[y * w..(y + 1) * w];
    for y in 0..reach.min(h) {
        column.iter_mut().zip(row(y)).for_each(|(s, v)| *s += v);
    }
    for y in 0..h {
        if y + reach < h {
            column
                .iter_mut()
                .zip(row(y + reach))
                .for_each(|(s, v)| *s += v);
        }
        if y > reach {
            column
                .iter_mut()
                .zip(row(y - reach - 1))
                .for_each(|(s, v)| *s -= v);
        }
        for (dst, sum) in out[y * w..(y + 1) * w].iter_mut().zip(&column) {
            *dst = sum * down[y];
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Luma, Rgb};

    const PERSON: [u8; 3] = [90, 40, 20]; // dark brown hair
    const WALL: [u8; 3] = [245, 245, 245]; // white studio wall

    /// Person on the left, wall on the right, with a 40px soft edge between where each
    /// pixel is an honest mix of the two.
    fn soft_edge() -> (RgbImage, GrayImage) {
        let alpha_at = |x: u32| (1.0 - (x as f32 - 80.0) / 40.0).clamp(0.0, 1.0);
        let photo = RgbImage::from_fn(200, 60, |x, _| {
            let a = alpha_at(x);
            Rgb(std::array::from_fn(|c| {
                (f32::from(PERSON[c]) * a + f32::from(WALL[c]) * (1.0 - a)).round() as u8
            }))
        });
        let alpha = GrayImage::from_fn(200, 60, |x, _| Luma([(alpha_at(x) * 255.0) as u8]));
        (photo, alpha)
    }

    fn distance(a: Rgb<u8>, b: [u8; 3]) -> f32 {
        (0..3)
            .map(|c| (f32::from(a[c]) - f32::from(b[c])).powi(2))
            .sum::<f32>()
            .sqrt()
    }

    #[test]
    fn soft_edge_loses_the_old_background_colour() {
        let (photo, alpha) = soft_edge();
        let mut cleaned = photo.clone();
        clean_edges(&mut cleaned, &alpha, 60);

        for x in [90, 100, 110] {
            let before = distance(*photo.get_pixel(x, 30), PERSON);
            let after = distance(*cleaned.get_pixel(x, 30), PERSON);
            assert!(
                after < before * 0.5,
                "at x={x} the edge should be much closer to the person's colour \
                 (before {before:.0}, after {after:.0})"
            );
        }
    }

    #[test]
    fn opaque_and_transparent_pixels_are_untouched() {
        let (photo, alpha) = soft_edge();
        let mut cleaned = photo.clone();
        clean_edges(&mut cleaned, &alpha, 60);
        for x in (0..80).chain(121..200) {
            assert_eq!(cleaned.get_pixel(x, 30), photo.get_pixel(x, 30), "x={x}");
        }
    }

    #[test]
    fn box_blur_averages_within_the_image() {
        let size = Size { w: 5, h: 1 };
        let blurred = box_blur(size, &[0.0, 0.0, 9.0, 0.0, 0.0], 3);
        assert_eq!(blurred, [0.0, 3.0, 3.0, 3.0, 0.0]);
        // At the edge only the pixels inside count: (1 + 2) / 2.
        let edge = box_blur(size, &[1.0, 2.0, 0.0, 0.0, 0.0], 3);
        assert_eq!(edge[0], 1.5);

        // Down a column too: a single bright pixel spreads over its 3x3 neighbourhood.
        let mut plane = vec![0.0; 25];
        plane[12] = 9.0; // centre of a 5x5 image
        let blurred = box_blur(Size { w: 5, h: 5 }, &plane, 3);
        for (i, value) in blurred.iter().enumerate() {
            let (x, y) = (i % 5, i / 5);
            let near = (1..=3).contains(&x) && (1..=3).contains(&y);
            assert_eq!(*value, if near { 1.0 } else { 0.0 }, "at ({x}, {y})");
        }
    }
}
