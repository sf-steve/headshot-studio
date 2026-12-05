//! Finding faces with YuNet (OpenCV Zoo, MIT licence, 230 KB): a box and five points for
//! each face (the eyes, the nose tip and the corners of the mouth). Framing uses the
//! points to size the head, which hair and collars can't throw off the way they throw off
//! the mask's outline.

use std::path::{Path, PathBuf};

use image::imageops::{self, FilterType};
use ndarray::{Array4, ArrayViewD};
use ort::session::Session;
use ort::value::TensorRef;

use crate::segment::{first_existing, model_folders, open_on_cpu};
use crate::{Error, Photo, Result};

/// YuNet's square input.
const DETECT: u32 = 640;
/// The face model's file name, looked for in the same folders as the cut-out model.
pub const FACE_MODEL_FILE: &str = "face_detection_yunet_2023mar.onnx";

/// The face model to use: `HEADSHOT_FACE_MODEL` if set, else the first `models` folder
/// that has it (beside the program, in a Mac app bundle, then the repository's).
pub fn default_face_model_path() -> PathBuf {
    let from_env = std::env::var_os("HEADSHOT_FACE_MODEL").map(PathBuf::from);
    let folders = model_folders();
    let fallback = folders.last().map_or_else(
        || PathBuf::from(FACE_MODEL_FILE),
        |dir| dir.join(FACE_MODEL_FILE),
    );
    first_existing(
        from_env
            .into_iter()
            .chain(folders.iter().map(|dir| dir.join(FACE_MODEL_FILE))),
        fallback,
    )
}

/// A face found in a photo, in the photo's pixels.
#[derive(Clone, Debug, PartialEq)]
pub struct Face {
    pub score: f32,
    /// Left, top, width, height.
    pub bounds: [f32; 4],
    /// The eye on the left of the picture, the other eye, the nose tip, then the mouth
    /// corners, left of the picture first.
    pub points: [[f32; 2]; 5],
}

fn distance(a: [f32; 2], b: [f32; 2]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)).sqrt()
}

fn midpoint(a: [f32; 2], b: [f32; 2]) -> [f32; 2] {
    [(a[0] + b[0]) / 2.0, (a[1] + b[1]) / 2.0]
}

impl Face {
    /// Distance between the eyes.
    pub fn eye_distance(&self) -> f32 {
        distance(self.points[0], self.points[1])
    }

    /// Distance from between the eyes to the middle of the mouth.
    pub fn eye_to_mouth(&self) -> f32 {
        distance(
            midpoint(self.points[0], self.points[1]),
            midpoint(self.points[3], self.points[4]),
        )
    }

    /// The middle of the face: between the eyes and the mouth.
    pub fn centre(&self) -> [f32; 2] {
        midpoint(
            midpoint(self.points[0], self.points[1]),
            midpoint(self.points[3], self.points[4]),
        )
    }

    /// Whether the face's middle is inside a box (left, top, right, bottom).
    pub fn centred_in(&self, [left, top, right, bottom]: [f32; 4]) -> bool {
        let [x, y] = self.centre();
        (left..=right).contains(&x) && (top..=bottom).contains(&y)
    }
}

/// Faces scoring below this are ignored. Real faces in the test photos scored 0.93 to 0.95,
/// and one half cut off by the photo's edge 0.77.
pub const FACE_THRESHOLD: f32 = 0.6;

/// Finds faces with YuNet.
pub struct FaceDetector {
    session: Session,
}

impl FaceDetector {
    pub fn new(model_path: &Path) -> Result<Self> {
        Ok(Self {
            session: open_on_cpu(model_path)?,
        })
    }

    /// The face model at `model_path`, or `None` if there's no file there: it's optional,
    /// and without it heads are sized from the mask alone.
    pub fn open_if_present(model_path: &Path) -> Result<Option<Self>> {
        if model_path.is_file() {
            Self::new(model_path).map(Some)
        } else {
            Ok(None)
        }
    }

    /// Faces scoring at least `FACE_THRESHOLD`, best first.
    pub fn find(&mut self, photo: &Photo) -> Result<Vec<Face>> {
        self.detect(photo, FACE_THRESHOLD)
    }

    /// Faces scoring at least `threshold` (0 to 1), best first, with overlapping
    /// detections of the same face removed.
    pub fn detect(&mut self, photo: &Photo, threshold: f32) -> Result<Vec<Face>> {
        // Fitted inside the 640 square without squashing; the rest is black.
        let fit = DETECT as f32 / photo.width().max(photo.height()) as f32;
        let (w, h) = (
            ((photo.width() as f32 * fit).round() as u32).max(1),
            ((photo.height() as f32 * fit).round() as u32).max(1),
        );
        let resized = imageops::resize(photo, w, h, FilterType::Triangle);
        let mut input = Array4::<f32>::zeros((1, 3, DETECT as usize, DETECT as usize));
        for (x, y, pixel) in resized.enumerate_pixels() {
            // YuNet takes BGR, 0 to 255, as OpenCV loads it.
            for (c, channel) in [2, 1, 0].into_iter().enumerate() {
                input[[0, c, y as usize, x as usize]] = f32::from(pixel[channel]);
            }
        }
        let outputs = self
            .session
            .run(ort::inputs!["input" => TensorRef::from_array_view(&input)?])?;
        let flat = |i: usize| -> Result<Vec<f32>> {
            let view: ArrayViewD<f32> = outputs[i].try_extract_array::<f32>()?;
            Ok(view.iter().copied().collect())
        };
        let mut faces = Vec::new();
        // Outputs: scores for strides 8, 16, 32 (0-2), objectness (3-5), boxes (6-8) and
        // the five points (9-11), one row per grid cell.
        for (level, stride) in [8u32, 16, 32].into_iter().enumerate() {
            let (cls, obj) = (flat(level)?, flat(level + 3)?);
            let (boxes, points) = (flat(level + 6)?, flat(level + 9)?);
            let columns = (DETECT / stride) as usize;
            let stride = stride as f32;
            for (cell, (&c, &o)) in cls.iter().zip(&obj).enumerate() {
                let score = (c.clamp(0.0, 1.0) * o.clamp(0.0, 1.0)).sqrt();
                if score < threshold {
                    continue;
                }
                let (col, row) = ((cell % columns) as f32, (cell / columns) as f32);
                let b = boxes
                    .get(cell * 4..cell * 4 + 4)
                    .ok_or_else(|| Error::UnexpectedOutput("YuNet boxes".into()))?;
                let k = points
                    .get(cell * 10..cell * 10 + 10)
                    .ok_or_else(|| Error::UnexpectedOutput("YuNet points".into()))?;
                let (cx, cy) = ((col + b[0]) * stride, (row + b[1]) * stride);
                let (bw, bh) = (b[2].exp() * stride, b[3].exp() * stride);
                // Back from the 640 square to the photo's pixels.
                let back = |v: f32| v / fit;
                faces.push(Face {
                    score,
                    bounds: [back(cx - bw / 2.0), back(cy - bh / 2.0), back(bw), back(bh)],
                    points: std::array::from_fn(|n| {
                        [
                            back((k[2 * n] + col) * stride),
                            back((k[2 * n + 1] + row) * stride),
                        ]
                    }),
                });
            }
        }
        faces.sort_by(|a, b| b.score.total_cmp(&a.score));
        // Keep the best of any boxes that mostly overlap.
        let mut kept: Vec<Face> = Vec::new();
        for face in faces {
            if kept.iter().all(|k| overlap(k.bounds, face.bounds) < 0.3) {
                kept.push(face);
            }
        }
        Ok(kept)
    }
}

/// Intersection over union of two boxes (left, top, width, height).
fn overlap(a: [f32; 4], b: [f32; 4]) -> f32 {
    let w = (a[0] + a[2]).min(b[0] + b[2]) - a[0].max(b[0]);
    let h = (a[1] + a[3]).min(b[1] + b[3]) - a[1].max(b[1]);
    let both = w.max(0.0) * h.max(0.0);
    both / (a[2] * a[3] + b[2] * b[3] - both).max(f32::EPSILON)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measures_a_level_face() {
        let face = Face {
            score: 0.9,
            bounds: [0.0, 0.0, 100.0, 120.0],
            points: [
                [30.0, 40.0],
                [70.0, 40.0],
                [50.0, 60.0],
                [35.0, 80.0],
                [65.0, 80.0],
            ],
        };
        assert_eq!(face.eye_distance(), 40.0);
        assert_eq!(face.eye_to_mouth(), 40.0);
        assert_eq!(face.centre(), [50.0, 60.0]);
        assert!(face.centred_in([40.0, 50.0, 60.0, 70.0]));
        assert!(!face.centred_in([60.0, 50.0, 80.0, 70.0]));
    }

    #[test]
    fn overlap_is_one_for_the_same_box_and_zero_for_separate_ones() {
        let a = [10.0, 10.0, 50.0, 50.0];
        assert!((overlap(a, a) - 1.0).abs() < 1e-6);
        assert_eq!(overlap(a, [100.0, 100.0, 20.0, 20.0]), 0.0);
        let half = overlap(a, [35.0, 10.0, 50.0, 50.0]);
        assert!(
            half > 0.0 && half < 0.5,
            "half-overlapping boxes gave {half}"
        );
    }

    #[test]
    fn a_missing_face_model_is_not_an_error() {
        let missing = Path::new("no-such-folder/no-face-model.onnx");
        assert!(matches!(FaceDetector::open_if_present(missing), Ok(None)));
    }
}
