use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use image::imageops::{self, FilterType};
use ndarray::{Array2, Array4, ArrayView2};
use ort::environment::Environment;
use ort::ep::ExecutionProviderDispatch;
use ort::session::Session;
use ort::session::builder::{AutoDevicePolicy, GraphOptimizationLevel};
use ort::value::TensorRef;

use crate::{Error, Mask, Photo, Result};

/// ImageNet normalisation, from BiRefNet's preprocessor config.
const MEAN: [f32; 3] = [0.485, 0.456, 0.406];
const STD: [f32; 3] = [0.229, 0.224, 0.225];

/// The square input size of a BiRefNet export (1024 or 512), from its input's name and
/// shape. Anything else is refused: other models need other preparation, and one that
/// was tried (MODNet) quietly gave wrong masks on the GPU.
fn square_size(input_name: &str, shape: Option<&[i64]>) -> Result<u32> {
    match (input_name, shape) {
        ("input_image", Some(&[_, 3, h, w])) if h > 0 && h == w => Ok(h as u32),
        _ => {
            let shape = shape.map_or("unknown".into(), |s| format!("{s:?}"));
            Err(Error::UnsupportedModel(format!(
                "its input is '{input_name}' with shape {shape}"
            )))
        }
    }
}

/// The model to use when none is given. The first of these that exists:
///
/// 1. the file named by the `HEADSHOT_MODEL` environment variable;
/// 2. a `models` folder next to the program, for a copy of the app that has been moved
///    out of this repository, such as a Windows build, or in a Mac app bundle's
///    `Contents/Resources`;
/// 3. the repository's own `models` folder, where `scripts/fetch-model.sh` puts it.
///
/// In each folder the 512 model is preferred: its masks are close to the portrait
/// model's and it needs about a third of the memory (2 GB at its peak rather than 7).
/// Then the portrait model, then the lite one. If nothing exists, the repository's path
/// for the 512 model, so the error says where to fetch it to.
pub fn default_model_path() -> PathBuf {
    let from_env = std::env::var_os("HEADSHOT_MODEL").map(PathBuf::from);
    let folders = model_folders();
    let in_folders = folders
        .iter()
        .flat_map(|dir| MODEL_FILES.map(|file| dir.join(file)));
    let fallback = folders.last().map_or_else(
        || PathBuf::from(MODEL_FILES[0]),
        |dir| dir.join(MODEL_FILES[0]),
    );
    first_existing(from_env.into_iter().chain(in_folders), fallback)
}

/// The folders models are looked for in, in order: a `models` folder next to the program
/// (a Windows build, or a copied one), the same in a Mac app bundle's `Contents/Resources`
/// (the program is in `Contents/MacOS`), then the repository's own `models` folder, where
/// the fetch scripts put them. The repository's is always last.
fn model_folders() -> Vec<PathBuf> {
    let program_dir = std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.to_owned()));
    let beside_program = program_dir
        .iter()
        .flat_map(|dir| [dir.join("models"), dir.join("../Resources/models")]);
    let in_repository = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../models");
    beside_program.chain([in_repository]).collect()
}

const MODEL_FILES: [&str; 3] = [
    "birefnet-512-fp16.onnx",
    "birefnet-portrait.onnx",
    "birefnet-lite.onnx",
];

fn first_existing(candidates: impl IntoIterator<Item = PathBuf>, fallback: PathBuf) -> PathBuf {
    candidates
        .into_iter()
        .find(|path| path.is_file())
        .unwrap_or(fallback)
}

/// Where the model runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Device {
    /// The graphics card, through ONNX Runtime's WebGPU support (Metal on macOS). About
    /// twice as fast as the CPU on an M3 Pro.
    Gpu,
    Cpu,
}

impl Device {
    /// The GPU on macOS, unless `HEADSHOT_DEVICE=cpu` asks for the CPU. Elsewhere the CPU,
    /// as the GPU set-up has only been measured on a Mac.
    fn preferred() -> Self {
        let cpu_asked =
            std::env::var("HEADSHOT_DEVICE").is_ok_and(|v| v.eq_ignore_ascii_case("cpu"));
        if cfg!(target_os = "macos") && !cpu_asked {
            Device::Gpu
        } else {
            Device::Cpu
        }
    }

    pub fn describe(self) -> &'static str {
        match self {
            Device::Gpu => "GPU",
            Device::Cpu => "CPU",
        }
    }
}

/// Runs the background-removal model. Loading it is slow, so make one and reuse it.
///
/// It starts on the GPU where it can. If the GPU can't load or run the model, it moves to
/// the CPU and stays there, so the GPU can only ever make things faster, never break them.
pub struct Segmenter {
    /// ONNX Runtime's environment must outlive the session.
    environment: Environment,
    model_path: PathBuf,
    session: Session,
    device: Device,
    /// The model's square input size.
    size: u32,
}

impl Segmenter {
    pub fn new(model_path: &Path) -> Result<Self> {
        if !model_path.exists() {
            return Err(Error::ModelMissing(model_path.to_owned()));
        }
        let environment = environment()?;
        let (session, device) = match Device::preferred() {
            Device::Gpu => match open(&environment, model_path, Device::Gpu) {
                Ok(session) => (session, Device::Gpu),
                Err(_) => (open(&environment, model_path, Device::Cpu)?, Device::Cpu),
            },
            Device::Cpu => (open(&environment, model_path, Device::Cpu)?, Device::Cpu),
        };
        let input = &session.inputs()[0];
        let shape = input.dtype().tensor_shape().map(|s| s.to_vec());
        let size = square_size(input.name(), shape.as_deref())?;
        Ok(Self {
            environment,
            model_path: model_path.to_owned(),
            session,
            device,
            size,
        })
    }

    /// Where the model is running now.
    pub fn device(&self) -> Device {
        self.device
    }

    /// Returns a mask the same size as `photo`.
    pub fn segment(&mut self, photo: &Photo) -> Result<Mask> {
        let input = to_input_tensor(photo, self.size);
        let logits = match self.run(&input) {
            Ok(logits) => logits,
            Err(_) if self.device == Device::Gpu => {
                // The GPU couldn't run this model: carry on on the CPU from now on.
                self.session = open(&self.environment, &self.model_path, Device::Cpu)?;
                self.device = Device::Cpu;
                self.run(&input)?
            }
            Err(error) => return Err(error),
        };
        Ok(to_mask(logits.view(), photo.width(), photo.height()))
    }

    /// Runs the model once, returning its square of logits.
    fn run(&mut self, input: &Array4<f32>) -> Result<Array2<f32>> {
        let input_name = self.session.inputs()[0].name().to_owned();
        let outputs = self
            .session
            .run(ort::inputs![input_name => TensorRef::from_array_view(input)?])?;
        let logits = outputs[0].try_extract_array::<f32>()?;

        // Expected shape: [1, 1, size, size].
        let shape = logits.shape().to_vec();
        let size = self.size as usize;
        let square = logits
            .into_shape_with_order((size, size))
            .map_err(|_| Error::UnexpectedOutput(format!("{shape:?}")))?;
        Ok(square.to_owned())
    }
}

/// ONNX Runtime's environment, made the first time it's needed and kept until the program
/// ends. `ort` allows only one per process, ever: once one has been made, making another
/// fails even after the first is dropped, which broke loading the model again after the
/// app had unloaded it. The environment itself is small; the model's memory is in the
/// session, which is still dropped on unload.
fn environment() -> Result<Environment> {
    static ENVIRONMENT: Mutex<Option<Environment>> = Mutex::new(None);
    // A panic elsewhere while holding the lock can't leave the slot half-written.
    let mut slot = ENVIRONMENT.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(environment) = slot.as_ref() {
        return Ok(environment.clone());
    }
    let environment = ort::init().with_name("headshot-studio").build()?;
    *slot = Some(environment.clone());
    Ok(environment)
}

/// Where an optional model is: the file named by the environment variable `env` if set,
/// else the first `models` folder that has `file` (beside the program, in a Mac app
/// bundle, then the repository's), else where it would be in the repository's.
pub(crate) fn optional_model_path(env: &str, file: &str) -> PathBuf {
    let from_env = std::env::var_os(env).map(PathBuf::from);
    let folders = model_folders();
    let fallback = folders
        .last()
        .map_or_else(|| PathBuf::from(file), |dir| dir.join(file));
    first_existing(
        from_env
            .into_iter()
            .chain(folders.iter().map(|dir| dir.join(file))),
        fallback,
    )
}

/// Loads another model (finding faces, face restoration, upscaling) on the CPU, with the
/// same memory settings as BiRefNet. Fails with `ModelMissing` if the file isn't there.
pub(crate) fn open_on_cpu(model_path: &Path) -> Result<Session> {
    if !model_path.exists() {
        return Err(Error::ModelMissing(model_path.to_owned()));
    }
    open(&environment()?, model_path, Device::Cpu)
}

/// Loads the model for `device`.
fn open(environment: &Environment, model_path: &Path, device: Device) -> Result<Session> {
    let mut providers = match device {
        Device::Gpu => gpu_providers(),
        Device::Cpu => Vec::new(),
    };
    // ONNX Runtime's memory arena keeps the most a run ever needed and never gives it
    // back: with it, memory grew to 8 GB after one photo and 13 GB after two, and stayed
    // there. Without it, memory falls back to the model's own size between photos, and
    // runs are no slower.
    providers.push(ort::ep::CPU::default().with_arena_allocator(false).build());
    let mut builder = Session::builder(environment)?
        // ort's default policy turns on CoreML on macOS. For BiRefNet that took ~10
        // minutes to load and ~35s per photo (see PLAN.md), so choose devices ourselves.
        .with_auto_device(AutoDevicePolicy::PreferCPU)
        .map_err(ort::Error::from)?
        .with_optimization_level(GraphOptimizationLevel::Level3)
        .map_err(ort::Error::from)?
        // Pre-planned memory blocks for the whole run: no faster here, and a higher peak.
        .with_memory_pattern(false)
        .map_err(ort::Error::from)?
        .with_execution_providers(providers)
        .map_err(ort::Error::from)?;
    Ok(builder.commit_from_file(model_path)?)
}

/// WebGPU, set up for BiRefNet (all three models).
#[cfg(target_os = "macos")]
fn gpu_providers() -> Vec<ExecutionProviderDispatch> {
    use ort::ep::webgpu::{BufferCacheMode, WebGPU};

    // BiRefNet's decoder has 50 Split layers that cut a tensor into 16 or 32 pieces,
    // more than the 10 buffers a WebGPU shader may use. Those run on the CPU, which
    // costs about 0.6s a photo.
    let splits: Vec<String> = std::iter::once("/decoder/Split".to_string())
        .chain((1..50).map(|n| format!("/decoder/Split_{n}")))
        .collect();
    vec![
        WebGPU::default()
            .with_force_cpu_node_names(splits.join("\n"))
            // With buffers cached, each photo took longer than the last (8s, then 13s,
            // 14s, 20s); without, every photo takes about 5.5s.
            .with_storage_buffer_cache_mode(BufferCacheMode::Disabled)
            .build()
            .error_on_failure(),
    ]
}

#[cfg(not(target_os = "macos"))]
fn gpu_providers() -> Vec<ExecutionProviderDispatch> {
    Vec::new()
}

/// Squashes the photo to the model's `size` x `size` input and normalises it, laid out as
/// [batch, channel, row, column].
fn to_input_tensor(photo: &Photo, size: u32) -> Array4<f32> {
    let resized = imageops::resize(photo, size, size, FilterType::Triangle);
    let size = size as usize;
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
    let (rows, columns) = logits.dim();
    let square = Mask::from_fn(columns as u32, rows as u32, |x, y| {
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
        let tensor = to_input_tensor(&photo, 1024);
        assert_eq!(tensor.shape(), &[1, 3, 1024, 1024]);
        assert!(tensor.iter().all(|&v| v > 1.5));

        // Pure black sits below zero.
        let photo = Photo::from_pixel(100, 300, image::Rgb([0, 0, 0]));
        let tensor = to_input_tensor(&photo, 512);
        assert_eq!(tensor.shape(), &[1, 3, 512, 512]);
        assert!(tensor.iter().all(|&v| v < -1.5));
    }

    #[test]
    fn mask_matches_photo_size_and_follows_logit_sign() {
        let size = 512;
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

    #[test]
    fn birefnet_exports_are_accepted_at_their_own_size_and_other_models_refused() {
        let at = |size| Some([1, 3, size, size].to_vec());
        assert_eq!(
            square_size("input_image", at(1024).as_deref()).unwrap(),
            1024
        );
        assert_eq!(square_size("input_image", at(512).as_deref()).unwrap(), 512);

        // Any size (MODNet), a different input, or a non-square shape: refused.
        assert!(square_size("input", Some(&[-1, 3, -1, -1])).is_err());
        assert!(square_size("input_image", Some(&[1, 3, -1, -1])).is_err());
        assert!(square_size("input_image", Some(&[1, 3, 512, 1024])).is_err());
        assert!(square_size("input_image", None).is_err());
    }

    /// The app unloads the model after a quiet minute and loads it again for the next
    /// photo. Needs the model: `cargo test --release -p headshot-core -- --ignored`.
    #[test]
    #[ignore = "needs the model in models/"]
    fn the_model_loads_and_runs_again_after_being_unloaded() {
        let model = default_model_path();
        let photo = Photo::from_fn(320, 400, |x, y| {
            image::Rgb([(x % 256) as u8, (y % 256) as u8, 128])
        });
        for round in 1..=3 {
            let mut segmenter =
                Segmenter::new(&model).unwrap_or_else(|e| panic!("load {round}: {e}"));
            let mask = segmenter
                .segment(&photo)
                .unwrap_or_else(|e| panic!("run {round}: {e}"));
            assert_eq!(mask.dimensions(), photo.dimensions());
            eprintln!(
                "round {round}: ran on the {}",
                segmenter.device().describe()
            );
        }
    }
}
