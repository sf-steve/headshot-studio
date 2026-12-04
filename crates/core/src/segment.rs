use std::path::{Path, PathBuf};

use image::imageops::{self, FilterType};
use ndarray::{Array4, ArrayView2};
use ort::session::Session;
use ort::session::builder::{AutoDevicePolicy, GraphOptimizationLevel};
use ort::value::TensorRef;

use crate::{Error, Mask, Photo, Result};

/// BiRefNet's input is a fixed 1024x1024 square (from the model's preprocessor config).
const MODEL_SIZE: u32 = 1024;
/// ImageNet normalisation, also from the preprocessor config.
const MEAN: [f32; 3] = [0.485, 0.456, 0.406];
const STD: [f32; 3] = [0.229, 0.224, 0.225];

/// The model to use when none is given. The first of these that exists:
///
/// 1. the file named by the `HEADSHOT_MODEL` environment variable;
/// 2. a `models` folder next to the program, for a copy of the app that has been moved
///    out of this repository, such as a Windows build;
/// 3. the repository's own `models` folder, where `scripts/fetch-model.sh` puts it.
///
/// In each folder the portrait model is preferred, as it makes fewer large mistakes,
/// with the smaller lite model as the fallback. If nothing exists, the repository's
/// portrait path, so the error says where to fetch the model to.
pub fn default_model_path() -> PathBuf {
    let from_env = std::env::var_os("HEADSHOT_MODEL").map(PathBuf::from);
    let beside_program = std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.join("models")));
    let in_repository = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../models");
    let folders = beside_program.into_iter().chain([in_repository.clone()]);
    let in_folders = folders.flat_map(|dir| MODEL_FILES.map(|file| dir.join(file)));
    first_existing(
        from_env.into_iter().chain(in_folders),
        in_repository.join(MODEL_FILES[0]),
    )
}

/// Model files in order of preference.
const MODEL_FILES: [&str; 2] = ["birefnet-portrait.onnx", "birefnet-lite.onnx"];

fn first_existing(candidates: impl IntoIterator<Item = PathBuf>, fallback: PathBuf) -> PathBuf {
    candidates
        .into_iter()
        .find(|path| path.is_file())
        .unwrap_or(fallback)
}

/// Runs the background-removal model. Loading it is slow, so make one and reuse it.
pub struct Segmenter {
    /// ONNX Runtime's environment must outlive the session.
    _environment: ort::environment::Environment,
    session: Session,
}

impl Segmenter {
    pub fn new(model_path: &Path) -> Result<Self> {
        if !model_path.exists() {
            return Err(Error::ModelMissing(model_path.to_owned()));
        }
        let environment = ort::init().with_name("headshot-studio").build()?;
        let session = Session::builder(&environment)?
            // ort's default policy turns on CoreML on macOS. For BiRefNet that took ~10
            // minutes to load and ~35s per photo, so stay on CPU until GPU is measured.
            .with_auto_device(AutoDevicePolicy::PreferCPU)
            .map_err(ort::Error::from)?
            .with_optimization_level(GraphOptimizationLevel::Level3)
            .map_err(ort::Error::from)?
            .commit_from_file(model_path)?;
        Ok(Self {
            _environment: environment,
            session,
        })
    }

    /// Returns a mask the same size as `photo`.
    pub fn segment(&mut self, photo: &Photo) -> Result<Mask> {
        let input = to_input_tensor(photo);

        let input_name = self.session.inputs()[0].name().to_owned();
        let outputs = self
            .session
            .run(ort::inputs![input_name => TensorRef::from_array_view(&input)?])?;
        let logits = outputs[0].try_extract_array::<f32>()?;

        // Expected shape: [1, 1, MODEL_SIZE, MODEL_SIZE].
        let shape = logits.shape().to_vec();
        let square = logits
            .into_shape_with_order((MODEL_SIZE as usize, MODEL_SIZE as usize))
            .map_err(|_| Error::UnexpectedOutput(format!("{shape:?}")))?;

        Ok(to_mask(square, photo.width(), photo.height()))
    }
}

/// Squashes the photo to the model's square input and normalises it, laid out as
/// [batch, channel, row, column].
fn to_input_tensor(photo: &Photo) -> Array4<f32> {
    let resized = imageops::resize(photo, MODEL_SIZE, MODEL_SIZE, FilterType::Triangle);
    let size = MODEL_SIZE as usize;
    let mut tensor = Array4::<f32>::zeros((1, 3, size, size));
    for (x, y, pixel) in resized.enumerate_pixels() {
        for c in 0..3 {
            let value = f32::from(pixel[c]) / 255.0;
            tensor[[0, c, y as usize, x as usize]] = (value - MEAN[c]) / STD[c];
        }
    }
    tensor
}

/// Turns the model's square logits into a mask stretched back to the photo's own size.
fn to_mask(logits: ArrayView2<f32>, width: u32, height: u32) -> Mask {
    let size = MODEL_SIZE;
    let square = Mask::from_fn(size, size, |x, y| {
        let logit = logits[[y as usize, x as usize]];
        let probability = 1.0 / (1.0 + (-logit).exp());
        image::Luma([(probability * 255.0).round() as u8])
    });
    imageops::resize(&square, width, height, FilterType::Triangle)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ndarray::Array2;

    #[test]
    fn model_is_the_first_candidate_that_exists() {
        let dir = std::env::temp_dir().join(format!("headshot-model-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (missing, present, fallback) = (
            dir.join("missing.onnx"),
            dir.join("present.onnx"),
            dir.join("fallback.onnx"),
        );
        std::fs::write(&present, b"weights").unwrap();

        assert_eq!(
            first_existing([missing.clone(), present.clone()], fallback.clone()),
            present
        );
        assert_eq!(first_existing([missing], fallback.clone()), fallback);
        // A folder with the model's name isn't a model.
        assert_eq!(first_existing([dir.clone()], fallback.clone()), fallback);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn input_tensor_is_square_and_normalised_per_channel() {
        // A wide photo, pure white: every channel should land well above zero after normalising.
        let photo = Photo::from_pixel(300, 100, image::Rgb([255, 255, 255]));
        let tensor = to_input_tensor(&photo);
        assert_eq!(tensor.shape(), &[1, 3, 1024, 1024]);
        assert!(tensor.iter().all(|&v| v > 1.5));

        // Pure black sits below zero.
        let photo = Photo::from_pixel(100, 300, image::Rgb([0, 0, 0]));
        assert!(to_input_tensor(&photo).iter().all(|&v| v < -1.5));
    }

    #[test]
    fn mask_matches_photo_size_and_follows_logit_sign() {
        let size = MODEL_SIZE as usize;
        // Left half confidently background, right half confidently person.
        let logits = Array2::from_shape_fn(
            (size, size),
            |(_, x)| if x < size / 2 { -10.0 } else { 10.0 },
        );
        let mask = to_mask(logits.view(), 600, 900);

        assert_eq!(mask.dimensions(), (600, 900));
        assert!(mask.get_pixel(50, 450)[0] < 10);
        assert!(mask.get_pixel(550, 450)[0] > 245);
    }
}
