//! Face restoration: find the face, line it up with the template the restoration models
//! were trained on, restore it at 512 x 512, and paste it back into an enlarged copy of
//! the photo. `FaceSharpener` is what the app's "Sharpen face" uses: GFPGAN, toned down by
//! `keep_shape`. The other models were compared in milestone 19's spike (PLAN.md).
//!
//! - Finding faces: `FaceDetector` (face.rs), which gives five points for each face.
//! - Restoring: GFPGAN, CodeFormer, GPEN or RestoreFormer++, all with the same input: a
//!   512 x 512 face lined up with the FFHQ template, RGB scaled to -1..1.
//! - Enlarging the rest of the photo: plain resampling, or Real-ESRGAN (BSD).

use std::path::{Path, PathBuf};

use image::imageops::{self, FilterType};
use ndarray::{Array4, arr0};
use ort::session::Session;
use ort::value::TensorRef;

use crate::segment::{open_on_cpu, optional_model_path};
use crate::{Error, Face, Mask, Photo, Reduced, Result};

/// The face sharpening model's file name (GFPGAN 1.4, as ONNX), looked for in the same
/// folders as the cut-out model.
pub const SHARPEN_MODEL_FILE: &str = "gfpgan_1.4.onnx";
/// How much of the face is left to GFPGAN: `keep_shape`'s radius. Milestone 19 found 2
/// keeps the person's own face (freckles' shading, make-up, eye colour) and still sharpens.
const KEEP_RADIUS: f32 = 2.0;
/// A sharpened photo is enlarged to at most this long edge, to bound its memory.
const MAX_SHARPENED_EDGE: u32 = 4096;
/// Faces enlarged less than this aren't worth sharpening: the photo already has the detail.
const MIN_SHARPEN_SCALE: f32 = 1.15;

/// The face sharpening model: `HEADSHOT_SHARPEN_MODEL` if set, else the first `models`
/// folder that has it.
pub fn default_sharpen_model_path() -> PathBuf {
    optional_model_path("HEADSHOT_SHARPEN_MODEL", SHARPEN_MODEL_FILE)
}

/// Where the five points sit on a lined-up 512 x 512 face (the FFHQ template): the eye on
/// the left of the picture, the other eye, the nose tip, then the mouth corners, left of
/// the picture first (the order of `Face::points`).
const TEMPLATE: [[f32; 2]; 5] = [
    [192.981_38, 239.947_08],
    [318.902_77, 240.193_6],
    [256.634_16, 314.019_35],
    [201.261_17, 371.410_43],
    [313.089_05, 371.151_18],
];
/// The restoration models' square input and output.
const FACE: u32 = 512;

/// The inputs and outputs of an ONNX model, for finding out how to drive it.
pub fn model_io(model_path: &Path) -> Result<String> {
    let session = open_on_cpu(model_path)?;
    let mut lines = Vec::new();
    for input in session.inputs() {
        lines.push(format!("input  {} {:?}", input.name(), input.dtype()));
    }
    for output in session.outputs() {
        lines.push(format!("output {} {:?}", output.name(), output.dtype()));
    }
    Ok(lines.join("\n"))
}

/// A similarity transform (scale, rotation, shift): `[a, -b; b, a] * p + [tx, ty]`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Similarity {
    a: f32,
    b: f32,
    tx: f32,
    ty: f32,
}

impl Similarity {
    /// The transform taking `from` closest to `to`, by least squares (Umeyama's method,
    /// without reflection).
    pub fn fit(from: &[[f32; 2]], to: &[[f32; 2]]) -> Self {
        let n = from.len().min(to.len()).max(1) as f32;
        let mean = |points: &[[f32; 2]]| {
            let sum = points
                .iter()
                .fold([0.0, 0.0], |s, p| [s[0] + p[0], s[1] + p[1]]);
            [sum[0] / n, sum[1] / n]
        };
        let (mf, mt) = (mean(from), mean(to));
        let (mut dot, mut cross, mut spread) = (0.0, 0.0, 0.0);
        for (p, q) in from.iter().zip(to) {
            let (px, py) = (p[0] - mf[0], p[1] - mf[1]);
            let (qx, qy) = (q[0] - mt[0], q[1] - mt[1]);
            dot += px * qx + py * qy;
            cross += px * qy - py * qx;
            spread += px * px + py * py;
        }
        let spread = spread.max(f32::EPSILON);
        let (a, b) = (dot / spread, cross / spread);
        Self {
            a,
            b,
            tx: mt[0] - (a * mf[0] - b * mf[1]),
            ty: mt[1] - (b * mf[0] + a * mf[1]),
        }
    }

    pub fn apply(self, [x, y]: [f32; 2]) -> [f32; 2] {
        [
            self.a * x - self.b * y + self.tx,
            self.b * x + self.a * y + self.ty,
        ]
    }

    pub fn inverse(self) -> Self {
        let det = (self.a * self.a + self.b * self.b).max(f32::EPSILON);
        let (a, b) = (self.a / det, -self.b / det);
        Self {
            a,
            b,
            tx: -(a * self.tx - b * self.ty),
            ty: -(b * self.tx + a * self.ty),
        }
    }

    /// How much it enlarges.
    pub fn scale(self) -> f32 {
        (self.a * self.a + self.b * self.b).sqrt()
    }
}

/// The colour of `image` at a point between pixels, blending the four around it. Points
/// outside take the nearest edge pixel.
fn sample(image: &Photo, x: f32, y: f32) -> [f32; 3] {
    let (w, h) = (image.width() as f32, image.height() as f32);
    let x = x.clamp(0.0, w - 1.0);
    let y = y.clamp(0.0, h - 1.0);
    let (x0, y0) = (x.floor(), y.floor());
    let (fx, fy) = (x - x0, y - y0);
    let (x0, y0) = (x0 as u32, y0 as u32);
    let (x1, y1) = (
        (x0 + 1).min(image.width() - 1),
        (y0 + 1).min(image.height() - 1),
    );
    let p = |x, y| image.get_pixel(x, y).0.map(f32::from);
    let (a, b, c, d) = (p(x0, y0), p(x1, y0), p(x0, y1), p(x1, y1));
    std::array::from_fn(|i| {
        let top = a[i] + (b[i] - a[i]) * fx;
        let bottom = c[i] + (d[i] - c[i]) * fx;
        top + (bottom - top) * fy
    })
}

/// The face cut out and lined up with the template at 512 x 512, and the transform from
/// the photo's pixels to the lined-up face's.
pub fn align(photo: &Photo, face: &Face) -> (Photo, Similarity) {
    let to_face = Similarity::fit(&face.points, &TEMPLATE);
    let to_photo = to_face.inverse();
    let aligned = Photo::from_fn(FACE, FACE, |x, y| {
        let [px, py] = to_photo.apply([x as f32 + 0.5, y as f32 + 0.5]);
        let rgb = sample(photo, px - 0.5, py - 0.5);
        image::Rgb(rgb.map(|v| v.round().clamp(0.0, 255.0) as u8))
    });
    (aligned, to_face)
}

/// How much of the restored face to use at a point on it: all of it in the middle, fading
/// out towards the square's edges so the join doesn't show.
fn blend_weight(x: f32, y: f32) -> f32 {
    let size = FACE as f32;
    // Fade over the outer eighth, and leave the outermost few pixels out entirely.
    let (fade, margin) = (size / 8.0, size / 64.0);
    let edge = x.min(y).min(size - x).min(size - y);
    ((edge - margin) / fade).clamp(0.0, 1.0)
}

/// Pastes `restored` (a lined-up face) back into `enlarged`, which is the photo enlarged
/// `scale` times. `to_face` is from `align`, in the original photo's pixels.
pub fn paste_back(enlarged: &mut Photo, scale: f32, restored: &Photo, to_face: Similarity) {
    let to_photo = to_face.inverse();
    // The face square's corners in the enlarged photo, to limit the work to that area.
    let size = FACE as f32;
    let corners = [[0.0, 0.0], [size, 0.0], [0.0, size], [size, size]].map(|c| {
        let [x, y] = to_photo.apply(c);
        [x * scale, y * scale]
    });
    let min_x = corners
        .iter()
        .map(|c| c[0])
        .fold(f32::MAX, f32::min)
        .floor()
        .max(0.0) as u32;
    let min_y = corners
        .iter()
        .map(|c| c[1])
        .fold(f32::MAX, f32::min)
        .floor()
        .max(0.0) as u32;
    let max_x =
        (corners.iter().map(|c| c[0]).fold(f32::MIN, f32::max).ceil() as u32).min(enlarged.width());
    let max_y = (corners.iter().map(|c| c[1]).fold(f32::MIN, f32::max).ceil() as u32)
        .min(enlarged.height());
    for y in min_y..max_y {
        for x in min_x..max_x {
            // The centre of this enlarged pixel, in the original photo, then on the face.
            let photo_point = [(x as f32 + 0.5) / scale, (y as f32 + 0.5) / scale];
            let [fx, fy] = to_face.apply(photo_point);
            let weight = blend_weight(fx, fy);
            if weight <= 0.0 {
                continue;
            }
            let new = sample(restored, fx - 0.5, fy - 0.5);
            let pixel = enlarged.get_pixel_mut(x, y);
            for c in 0..3 {
                let old = f32::from(pixel[c]);
                pixel[c] = (old + (new[c] - old) * weight).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
}

/// Restores a lined-up 512 x 512 face with GFPGAN, CodeFormer, GPEN or RestoreFormer++.
pub struct FaceRestorer {
    session: Session,
    /// CodeFormer's extra input: 0 trusts the model, 1 stays closest to the photo.
    takes_fidelity: bool,
}

impl FaceRestorer {
    pub fn new(model_path: &Path) -> Result<Self> {
        let session = open_on_cpu(model_path)?;
        let takes_fidelity = session.inputs().iter().any(|i| i.name() == "weight");
        Ok(Self {
            session,
            takes_fidelity,
        })
    }

    pub fn takes_fidelity(&self) -> bool {
        self.takes_fidelity
    }

    pub fn restore(&mut self, face: &Photo, fidelity: f64) -> Result<Photo> {
        let size = FACE as usize;
        let mut input = Array4::<f32>::zeros((1, 3, size, size));
        for (x, y, pixel) in face.enumerate_pixels() {
            for c in 0..3 {
                input[[0, c, y as usize, x as usize]] = f32::from(pixel[c]) / 127.5 - 1.0;
            }
        }
        let weight = arr0(fidelity);
        let outputs = if self.takes_fidelity {
            self.session.run(ort::inputs![
                "input" => TensorRef::from_array_view(&input)?,
                "weight" => TensorRef::from_array_view(&weight)?,
            ])?
        } else {
            self.session
                .run(ort::inputs!["input" => TensorRef::from_array_view(&input)?])?
        };
        let output = outputs[0].try_extract_array::<f32>()?;
        if output.shape() != [1, 3, size, size] {
            return Err(Error::UnexpectedOutput(format!("{:?}", output.shape())));
        }
        Ok(Photo::from_fn(FACE, FACE, |x, y| {
            image::Rgb(std::array::from_fn(|c| {
                let v = output[[0, c, y as usize, x as usize]].clamp(-1.0, 1.0);
                ((v + 1.0) * 127.5).round() as u8
            }))
        }))
    }
}

/// Enlarges a whole photo 4 times with Real-ESRGAN, in tiles so memory stays bounded.
pub struct Upscaler {
    session: Session,
}

/// Tile size for the upscaler, and how much each tile overlaps its neighbours.
const TILE: u32 = 192;
const OVERLAP: u32 = 16;
/// Real-ESRGAN x4's enlargement.
pub const UPSCALE: u32 = 4;

impl Upscaler {
    pub fn new(model_path: &Path) -> Result<Self> {
        Ok(Self {
            session: open_on_cpu(model_path)?,
        })
    }

    pub fn upscale(&mut self, photo: &Photo) -> Result<Photo> {
        let (w, h) = photo.dimensions();
        let mut out = Photo::new(w * UPSCALE, h * UPSCALE);
        let step = TILE - 2 * OVERLAP;
        let mut ty = 0;
        while ty < h {
            let mut tx = 0;
            while tx < w {
                // The tile with its overlap, clipped to the photo.
                let (x0, y0) = (tx.saturating_sub(OVERLAP), ty.saturating_sub(OVERLAP));
                let (x1, y1) = ((tx + step + OVERLAP).min(w), (ty + step + OVERLAP).min(h));
                let tile = imageops::crop_imm(photo, x0, y0, x1 - x0, y1 - y0).to_image();
                let big = self.run(&tile)?;
                // Keep only the part this tile is responsible for.
                let (keep_w, keep_h) = (step.min(w - tx), step.min(h - ty));
                for y in 0..keep_h * UPSCALE {
                    for x in 0..keep_w * UPSCALE {
                        let src = (x + (tx - x0) * UPSCALE, y + (ty - y0) * UPSCALE);
                        out.put_pixel(
                            tx * UPSCALE + x,
                            ty * UPSCALE + y,
                            *big.get_pixel(src.0, src.1),
                        );
                    }
                }
                tx += step;
            }
            ty += step;
        }
        Ok(out)
    }

    fn run(&mut self, tile: &Photo) -> Result<Photo> {
        let (w, h) = (tile.width() as usize, tile.height() as usize);
        let mut input = Array4::<f32>::zeros((1, 3, h, w));
        for (x, y, pixel) in tile.enumerate_pixels() {
            for c in 0..3 {
                input[[0, c, y as usize, x as usize]] = f32::from(pixel[c]) / 255.0;
            }
        }
        let outputs = self
            .session
            .run(ort::inputs!["input" => TensorRef::from_array_view(&input)?])?;
        let output = outputs[0].try_extract_array::<f32>()?;
        let scale = UPSCALE as usize;
        if output.shape() != [1, 3, h * scale, w * scale] {
            return Err(Error::UnexpectedOutput(format!("{:?}", output.shape())));
        }
        Ok(Photo::from_fn(
            tile.width() * UPSCALE,
            tile.height() * UPSCALE,
            |x, y| {
                image::Rgb(std::array::from_fn(|c| {
                    let v = output[[0, c, y as usize, x as usize]].clamp(0.0, 1.0);
                    (v * 255.0).round() as u8
                }))
            },
        ))
    }
}

/// How much to enlarge a photo so its face reaches the restoration model's size: the eyes
/// as far apart as on the template, at least 1x and at most 4x.
pub fn scale_for(face: &Face) -> f32 {
    let template_eyes = TEMPLATE[1][0] - TEMPLATE[0][0];
    (template_eyes / face.eye_distance().max(1.0)).clamp(1.0, 4.0)
}

/// How much `FaceSharpener` enlarges a photo of `width` x `height` for `face`, or `None`
/// if the face is already about the model's size or bigger, so there's nothing to gain.
pub fn sharpen_scale(width: u32, height: u32, face: &Face) -> Option<f32> {
    let longest = width.max(height).max(1) as f32;
    let scale = scale_for(face).min(MAX_SHARPENED_EDGE as f32 / longest);
    (scale >= MIN_SHARPEN_SCALE).then_some(scale)
}

/// Sharpens the face in small or soft photos, with GFPGAN toned down by `keep_shape`.
pub struct FaceSharpener {
    restorer: FaceRestorer,
}

impl FaceSharpener {
    pub fn new(model_path: &Path) -> Result<Self> {
        Ok(Self {
            restorer: FaceRestorer::new(model_path)?,
        })
    }

    /// The photo enlarged so `face` reaches the model's size (see `sharpen_scale`), with
    /// the face sharpened, and the mask enlarged to match. Its `factor` is the
    /// enlargement, so it draws like any other copy of the photo. `None` if the face is
    /// already big enough.
    pub fn sharpen(&mut self, photo: &Photo, mask: &Mask, face: &Face) -> Result<Option<Reduced>> {
        let (w, h) = photo.dimensions();
        let Some(scale) = sharpen_scale(w, h, face) else {
            return Ok(None);
        };
        let (sw, sh) = (
            ((w as f32 * scale).round() as u32).max(1),
            ((h as f32 * scale).round() as u32).max(1),
        );
        let (lined_up, to_face) = align(photo, face);
        let restored = self.restorer.restore(&lined_up, 0.0)?;
        let kept = keep_shape(&lined_up, &restored, KEEP_RADIUS);
        let mut enlarged = imageops::resize(photo, sw, sh, FilterType::CatmullRom);
        paste_back(&mut enlarged, scale, &kept, to_face);
        Ok(Some(Reduced {
            photo: enlarged,
            mask: imageops::resize(mask, sw, sh, FilterType::Triangle),
            // The exact ratio, so placements line up to the pixel.
            factor: sw as f32 / w as f32,
        }))
    }
}

/// Tones a restored face down: the broad shapes and shading (the face's outline, the
/// nose, shadows under the eyes, smile lines) come from `original`, and only the fine
/// detail (lashes, brows, iris edges, teeth) from `restored`. `radius` is the blur, in
/// pixels of the 512 face, that divides the two: about 2 keeps the person's own face and
/// adds sharpness; larger hands more to the model. Both faces are lined up the same way.
pub fn keep_shape(original: &Photo, restored: &Photo, radius: f32) -> Photo {
    let float = |photo: &Photo| image::DynamicImage::ImageRgb8(photo.clone()).into_rgb32f();
    let (original, restored) = (float(original), float(restored));
    let original_shape = imageops::blur(&original, radius);
    let restored_shape = imageops::blur(&restored, radius);
    let mut out = Photo::new(restored.width(), restored.height());
    for (x, y, pixel) in out.enumerate_pixels_mut() {
        let base = original_shape.get_pixel(x, y);
        let full = restored.get_pixel(x, y);
        let smooth = restored_shape.get_pixel(x, y);
        for c in 0..3 {
            let value = base[c] + (full[c] - smooth[c]);
            pixel[c] = (value.clamp(0.0, 1.0) * 255.0).round() as u8;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::imageops::FilterType;

    fn close(a: [f32; 2], b: [f32; 2]) -> bool {
        (a[0] - b[0]).abs() < 0.01 && (a[1] - b[1]).abs() < 0.01
    }

    #[test]
    fn a_fitted_transform_recovers_a_known_one_and_inverts() {
        let known = Similarity {
            a: 1.8,
            b: 0.4,
            tx: -30.0,
            ty: 12.0,
        };
        let from = [
            [10.0, 20.0],
            [50.0, 22.0],
            [30.0, 40.0],
            [15.0, 60.0],
            [45.0, 61.0],
        ];
        let to = from.map(|p| known.apply(p));
        let fitted = Similarity::fit(&from, &to);
        for p in from {
            assert!(close(fitted.apply(p), known.apply(p)));
            assert!(close(fitted.inverse().apply(fitted.apply(p)), p));
        }
    }

    #[test]
    fn aligning_puts_the_eyes_where_the_template_has_them() {
        // A small photo with a bright dot at each "eye", tilted.
        let eyes = [[60.0, 52.0], [100.0, 58.0]];
        let photo = Photo::from_fn(160, 160, |x, y| {
            let near = eyes
                .iter()
                .any(|e| (x as f32 - e[0]).abs() < 2.0 && (y as f32 - e[1]).abs() < 2.0);
            image::Rgb(if near { [255; 3] } else { [0; 3] })
        });
        let face = Face {
            score: 1.0,
            bounds: [40.0, 30.0, 80.0, 100.0],
            points: [eyes[0], eyes[1], [80.0, 80.0], [64.0, 100.0], [96.0, 104.0]],
        };
        let (aligned, to_face) = align(&photo, &face);
        assert_eq!(aligned.dimensions(), (FACE, FACE));
        // The eyes land near the template's, and are bright there.
        for (eye, target) in eyes.iter().zip(&TEMPLATE) {
            let [x, y] = to_face.apply(*eye);
            assert!((x - target[0]).abs() < 12.0 && (y - target[1]).abs() < 12.0);
            assert!(aligned.get_pixel(x as u32, y as u32)[0] > 100);
        }
        // Enlarged, as the face was small.
        assert!(to_face.scale() > 2.0);
    }

    #[test]
    fn pasting_back_changes_the_face_and_leaves_the_rest() {
        let photo = Photo::from_pixel(200, 200, image::Rgb([50, 50, 50]));
        let face = Face {
            score: 1.0,
            bounds: [70.0, 60.0, 60.0, 80.0],
            points: [
                [85.0, 90.0],
                [115.0, 90.0],
                [100.0, 108.0],
                [88.0, 122.0],
                [112.0, 122.0],
            ],
        };
        let (_, to_face) = align(&photo, &face);
        let restored = Photo::from_pixel(FACE, FACE, image::Rgb([200, 200, 200]));
        let scale = 2.0;
        let mut enlarged = imageops::resize(&photo, 400, 400, FilterType::Triangle);
        paste_back(&mut enlarged, scale, &restored, to_face);
        // The middle of the face (between the eyes and mouth) took the restored colour;
        // the corners of the photo didn't.
        assert!(enlarged.get_pixel(200, 210)[0] > 190);
        assert_eq!(enlarged.get_pixel(5, 5)[0], 50);
        assert_eq!(enlarged.get_pixel(395, 395)[0], 50);
    }

    #[test]
    fn small_faces_are_enlarged_more_up_to_a_limit() {
        let face = |gap: f32| Face {
            score: 1.0,
            bounds: [0.0, 0.0, 1.0, 1.0],
            points: [[0.0, 0.0], [gap, 0.0], [0.0, 0.0], [0.0, 0.0], [0.0, 0.0]],
        };
        assert!(scale_for(&face(40.0)) > scale_for(&face(80.0)));
        assert_eq!(scale_for(&face(5.0)), 4.0);
        assert_eq!(scale_for(&face(500.0)), 1.0);
    }

    #[test]
    fn keeping_shape_takes_shading_from_the_original_and_detail_from_the_restored_face() {
        // The original: a smooth left-to-right ramp, with no fine detail. The restored
        // face: a different, flat shade with a fine checker pattern.
        let original = Photo::from_fn(128, 128, |x, _| {
            let v = (40 + x) as u8;
            image::Rgb([v, v, v])
        });
        let restored = Photo::from_fn(128, 128, |x, y| {
            let v = if (x + y) % 2 == 0 { 150 } else { 190 };
            image::Rgb([v, v, v])
        });
        let kept = keep_shape(&original, &restored, 2.0);
        let at = |photo: &Photo, x: u32, y: u32| f32::from(photo.get_pixel(x, y)[0]);
        // Shading follows the original: averaged over a pair of pixels, the ramp is there.
        let pair = |x: u32| (at(&kept, x, 64) + at(&kept, x + 1, 64)) / 2.0;
        assert!((pair(30) - (at(&original, 30, 64) + 0.5)).abs() < 3.0);
        assert!(pair(90) > pair(30) + 50.0, "the ramp is lost");
        // Detail follows the restored face: neighbouring pixels still differ.
        let step = (at(&kept, 64, 64) - at(&kept, 65, 64)).abs();
        assert!(
            step > 30.0,
            "the checker is lost: neighbours differ by {step}"
        );
    }

    #[test]
    fn only_small_faces_are_sharpened_and_the_photo_stays_within_its_limit() {
        let face = |gap: f32| Face {
            score: 0.9,
            bounds: [0.0, 0.0, 1.0, 1.0],
            points: [
                [100.0, 100.0],
                [100.0 + gap, 100.0],
                [0.0; 2],
                [0.0; 2],
                [0.0; 2],
            ],
        };
        // Eyes 25 pixels apart in a small photo: enlarged the most, 4x.
        assert_eq!(sharpen_scale(400, 400, &face(25.0)), Some(4.0));
        // 63 apart: enlarged so they're as far apart as on the model's template.
        let scale = sharpen_scale(400, 400, &face(63.0)).unwrap();
        assert!(
            (63.0 * scale - (TEMPLATE[1][0] - TEMPLATE[0][0])).abs() < 0.5,
            "{scale}"
        );
        // Already near the model's size: nothing to gain.
        assert_eq!(sharpen_scale(1000, 1000, &face(120.0)), None);
        assert_eq!(sharpen_scale(1000, 1000, &face(300.0)), None);
        // A big photo with a small face: no larger than the limit allows.
        let scale = sharpen_scale(3000, 2000, &face(40.0)).unwrap();
        assert!(3000.0 * scale <= MAX_SHARPENED_EDGE as f32 + 0.5, "{scale}");
        // So big that even a little enlarging is too much: left alone.
        assert_eq!(sharpen_scale(4000, 3000, &face(40.0)), None);
    }
}
