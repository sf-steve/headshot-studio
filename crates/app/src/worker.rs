//! A background thread that owns the model and does the slow work, so the window never
//! freezes. Requests are handled in the order they arrive.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::Duration;

use headshot_core::{
    Adjust, Backdrop, Cast, Device, Edit, ExportSettings, Face, FaceDetector, FaceSharpener, Look,
    Mask, MaskCache, Nudge, Photo, Preset, Quality, Reduced, Segmenter, Source, Subject, analyse,
    apply_edits, default_face_model_path, default_sharpen_model_path, load, measure_cast, render,
    save_image,
};

/// Long edge of the copy kept for the live preview.
const PREVIEW_SOURCE_EDGE: u32 = 1280;
/// Long edge of the copy kept for list thumbnails.
const THUMB_SOURCE_EDGE: u32 = 320;

pub enum Request {
    /// Load a photo, find the person, and make the small copies the window needs. The
    /// person is measured with the photo's touch-ups; the copies are made without them,
    /// so the window can undo them. With `true`, the face is sharpened.
    Prepare(PathBuf, Vec<Edit>, bool),
    /// Measure the person again after touching up, for the framing.
    Measure(PathBuf, Vec<Edit>),
    /// Render photos at full size and save them.
    Export(Box<ExportBatch>),
    /// Load the selected photo and its mask at full size, for a sharp preview. Handled
    /// before anything else waiting, and only the latest one counts. With `true`, the
    /// sharpened copy.
    Detail(PathBuf, bool),
}

pub struct ExportBatch {
    /// The presets to draw with, each with its background loaded.
    pub looks: Vec<(Preset, Backdrop)>,
    pub settings: ExportSettings,
    pub jobs: Vec<ExportJob>,
}

/// One photo and every file to make from it.
pub struct ExportJob {
    pub photo: PathBuf,
    pub nudge: Nudge,
    pub adjust: Adjust,
    pub edits: Vec<Edit>,
    /// Draw from the photo with its face sharpened, if it can be.
    pub sharpen: bool,
    pub outputs: Vec<ExportOutput>,
}

pub struct ExportOutput {
    /// Index into the batch's `looks`.
    pub look: usize,
    pub size: (u32, u32),
    pub target: PathBuf,
}

pub enum Reply {
    /// The model is loaded, or has moved to another device (from the GPU to the CPU).
    ModelReady(Device),
    /// The model was unloaded after a quiet spell, to give its memory back. It loads
    /// again by itself when a photo needs it.
    ModelResting,
    ModelFailed(String),
    Prepared {
        path: PathBuf,
        result: Result<Box<Prepared>, String>,
    },
    ExportProgress {
        done: usize,
        total: usize,
    },
    ExportFinished {
        written: Vec<PathBuf>,
        failed: Vec<(PathBuf, String)>,
    },
    Detail {
        path: PathBuf,
        /// Whether it was asked for sharpened.
        sharpen: bool,
        result: Result<Box<Reduced>, String>,
    },
    /// The person, measured again after touching up (`None` if nothing is left).
    Measured {
        path: PathBuf,
        result: Result<Option<Subject>, String>,
    },
}

/// Only small copies are kept, so a big batch doesn't fill memory. Export reloads the
/// full-size photo, and its mask comes from the cache. The copies are as the model made
/// them, without touch-ups.
pub struct Prepared {
    /// From the sharpened photo when the face was sharpened.
    pub preview: Reduced,
    /// The preview copy without sharpening, to compare with; only when sharpened.
    pub unsharpened: Option<Reduced>,
    pub sharpening: Sharpening,
    pub thumb: Reduced,
    /// `None` if no person was found.
    pub subject: Option<Subject>,
    /// How warm the person looks, for evening out warmth; `None` if there's nothing
    /// white or grey to tell by.
    pub cast: Option<Cast>,
}

/// Whether a photo's face was sharpened.
#[derive(Clone, Debug, PartialEq)]
pub enum Sharpening {
    /// Not asked for.
    Off,
    Done,
    /// Asked for, but not done, and why.
    NotDone(String),
}

/// Starts the worker. It loads the model straight away, then handles requests in order.
/// After `unload_after` with nothing to do, it unloads the model until it's needed again.
pub fn spawn(
    ctx: eframe::egui::Context,
    model_path: PathBuf,
    mask_cache: Option<MaskCache>,
    unload_after: Duration,
) -> (Sender<Request>, Receiver<Reply>) {
    let (request_tx, request_rx) = channel::<Request>();
    let (reply_tx, reply_rx) = channel::<Reply>();

    std::thread::spawn(move || {
        let send = |reply| {
            // If the window has closed there's no one to tell; just stop quietly.
            let _ = reply_tx.send(reply);
            ctx.request_repaint();
        };

        let mut masks = Masks {
            cache: mask_cache,
            model_path,
            model: Model::Resting,
            faces: Faces::default(),
            sharpener: Sharpener::default(),
        };
        match masks.segmenter() {
            Ok(segmenter) => send(Reply::ModelReady(segmenter.device())),
            Err(error) => send(Reply::ModelFailed(error)),
        }

        // What the window was last told about the model's device, and whether it was told
        // the model failed to load.
        let mut reported = masks.device();
        let mut reported_failure = masks.failure().is_some();
        // Requests that have arrived but not been handled yet.
        let mut waiting = VecDeque::new();
        loop {
            if waiting.is_empty() {
                match request_rx.recv_timeout(unload_after) {
                    Ok(request) => waiting.push_back(request),
                    Err(RecvTimeoutError::Timeout) => {
                        if masks.rest() {
                            send(Reply::ModelResting);
                            reported = None;
                        }
                        continue;
                    }
                    Err(RecvTimeoutError::Disconnected) => break, // the window has closed
                }
            }
            waiting.extend(request_rx.try_iter());
            let Some(request) = next_request(&mut waiting) else {
                continue;
            };
            match request {
                Request::Prepare(path, edits, sharpen) => {
                    let result = prepare(&path, &edits, sharpen, &mut masks).map(Box::new);
                    send(Reply::Prepared { path, result });
                }
                Request::Measure(path, edits) => {
                    let result = touched_up(&path, &edits, &mut masks)
                        .map(|(photo, mask)| masks.measure(&path, &photo, &mask));
                    send(Reply::Measured { path, result });
                }
                Request::Export(batch) => {
                    let total = batch.jobs.len();
                    let (mut written, mut failed) = (Vec::new(), Vec::new());
                    for (done, job) in batch.jobs.iter().enumerate() {
                        match export(job, &batch, &mut masks) {
                            Ok(files) => written.extend(files),
                            Err(error) => failed.push((job.photo.clone(), error)),
                        }
                        send(Reply::ExportProgress {
                            done: done + 1,
                            total,
                        });
                    }
                    send(Reply::ExportFinished { written, failed });
                }
                Request::Detail(path, sharpen) => {
                    let result = detail(&path, sharpen, &mut masks).map(Box::new);
                    send(Reply::Detail {
                        path,
                        sharpen,
                        result,
                    });
                }
            }
            // The model may have been loaded again, or moved from the GPU to the CPU.
            let now = masks.device();
            if let Some(device) = now.filter(|_| now != reported) {
                send(Reply::ModelReady(device));
                reported = now;
            }
            // Or loading it again may have failed: say so, rather than "reloads when needed".
            if let Some(error) = masks.failure().filter(|_| !reported_failure) {
                send(Reply::ModelFailed(error.to_owned()));
                reported_failure = true;
            }
        }
    });

    (request_tx, reply_rx)
}

enum Model {
    Loaded(Segmenter),
    /// Not loaded right now; loads when needed.
    Resting,
    Failed(String),
}

/// Masks from the cache, or from the model, which it loads only when it's needed.
struct Masks {
    cache: Option<MaskCache>,
    model_path: PathBuf,
    model: Model,
    faces: Faces,
    sharpener: Sharpener,
}

/// How many sharpened photos are kept. Each is up to 4096 pixels on its long edge (about
/// 66 MB with its mask), and sharpening takes a second or two.
const SHARPENED_KEPT: usize = 2;

/// The face sharpening model, loaded when it's first needed, and the latest photos it
/// sharpened, so selecting, previewing and exporting a photo sharpen it only once.
#[derive(Default)]
struct Sharpener {
    model: Option<FaceSharpener>,
    /// Newest last, with each photo's size when it was sharpened.
    kept: Vec<(PathBuf, (u32, u32), Arc<Reduced>)>,
}

/// The faces in each photo, found once: touch-ups change the mask, not the photo.
#[derive(Default)]
struct Faces {
    /// The face model: `None` until it's first needed, then `Some(None)` if it isn't
    /// there, and heads are sized from the mask alone.
    detector: Option<Option<FaceDetector>>,
    /// The faces found in each photo, with the photo's size when they were found.
    found: HashMap<PathBuf, ((u32, u32), Vec<Face>)>,
}

impl Faces {
    fn in_photo(&mut self, path: &Path, photo: &Photo) -> &[Face] {
        let size = photo.dimensions();
        let stale = self
            .found
            .get(path)
            .is_none_or(|(found_at, _)| *found_at != size);
        if stale {
            let detector = self.detector.get_or_insert_with(|| {
                let path = default_face_model_path();
                FaceDetector::open_if_present(&path)
                    .inspect_err(|error| {
                        eprintln!("couldn't load the face model {}: {error}", path.display());
                    })
                    .ok()
                    .flatten()
            });
            // Without a face, the head is sized from the mask, so a failure costs little.
            let faces = detector
                .as_mut()
                .and_then(|detector| detector.find(photo).ok())
                .unwrap_or_default();
            self.found.insert(path.to_owned(), (size, faces));
        }
        self.found.get(path).map_or(&[], |(_, faces)| faces)
    }
}

impl Masks {
    /// The photo enlarged with its face sharpened, and its mask (without touch-ups) to
    /// match; or why it couldn't be, in words for the window.
    fn sharpened(
        &mut self,
        path: &Path,
        photo: &Photo,
        mask: &Mask,
    ) -> Result<Arc<Reduced>, String> {
        let size = photo.dimensions();
        let kept = &mut self.sharpener.kept;
        if let Some(at) = kept.iter().position(|(p, s, _)| p == path && *s == size) {
            let found = kept.remove(at);
            let copy = Arc::clone(&found.2);
            kept.push(found);
            return Ok(copy);
        }
        let subject = analyse(mask).ok_or("No person was found.")?;
        let faces = self.faces.in_photo(path, photo);
        let face = subject
            .pick_face(faces, photo.width())
            .ok_or("No face was found to sharpen.")?
            .clone();
        if self.sharpener.model.is_none() {
            let model_path = default_sharpen_model_path();
            if !model_path.is_file() {
                return Err("The face sharpening model isn't installed.".into());
            }
            let model = FaceSharpener::new(&model_path)
                .map_err(|e| format!("The face sharpening model couldn't be loaded: {e}"))?;
            self.sharpener.model = Some(model);
        }
        let model = self
            .sharpener
            .model
            .as_mut()
            .ok_or("The face sharpening model isn't loaded.")?;
        let copy = model
            .sharpen(photo, mask, &face)
            .map_err(|e| format!("Sharpening failed: {e}"))?
            .ok_or("The face is big enough to be sharp already.")?;
        let copy = Arc::new(copy);
        let kept = &mut self.sharpener.kept;
        kept.push((path.to_owned(), size, Arc::clone(&copy)));
        if kept.len() > SHARPENED_KEPT {
            kept.remove(0);
        }
        Ok(copy)
    }

    /// Measures the person in `mask`, with the face found in the photo to size the head.
    fn measure(&mut self, path: &Path, photo: &Photo, mask: &Mask) -> Option<Subject> {
        let subject = analyse(mask)?;
        Some(subject.with_face(self.faces.in_photo(path, photo), photo.width()))
    }

    /// The model, loading it first if it's resting.
    fn segmenter(&mut self) -> Result<&mut Segmenter, String> {
        if matches!(self.model, Model::Resting) {
            self.model = match Segmenter::new(&self.model_path) {
                Ok(segmenter) => Model::Loaded(segmenter),
                Err(error) => Model::Failed(error.to_string()),
            };
        }
        match &mut self.model {
            Model::Loaded(segmenter) => Ok(segmenter),
            Model::Failed(error) => Err(error.clone()),
            Model::Resting => Err("the model isn't loaded".into()),
        }
    }

    /// Where the model is running, if it's loaded.
    fn device(&self) -> Option<Device> {
        match &self.model {
            Model::Loaded(segmenter) => Some(segmenter.device()),
            _ => None,
        }
    }

    /// Why the model couldn't be loaded, if it couldn't.
    fn failure(&self) -> Option<&str> {
        match &self.model {
            Model::Failed(error) => Some(error),
            _ => None,
        }
    }

    /// Unloads the models, and lets go of sharpened photos, to free their memory. True if
    /// the cut-out model was loaded.
    fn rest(&mut self) -> bool {
        self.sharpener = Sharpener::default();
        let loaded = matches!(self.model, Model::Loaded(_));
        if loaded {
            self.model = Model::Resting;
        }
        loaded
    }

    /// The cached mask if it still fits the photo; otherwise runs the model and caches it.
    fn get(&mut self, path: &Path, photo: &Photo) -> Result<Mask, String> {
        if let Some(mask) = self.cache.as_ref().and_then(|c| c.get(path))
            && mask.dimensions() == photo.dimensions()
        {
            return Ok(mask);
        }
        let segmenter = self
            .segmenter()
            .map_err(|error| format!("the model isn't available: {error}"))?;
        let mask = segmenter.segment(photo).map_err(|e| e.to_string())?;
        if let Some(cache) = &self.cache {
            // A cache that can't be written only costs speed later; carry on.
            let _ = cache.put(path, &mask);
        }
        Ok(mask)
    }
}

/// The next request to handle: the latest `Detail` if there is one (the person is
/// looking at that photo now, and older ones are for photos they've moved past),
/// otherwise the oldest request.
fn next_request(waiting: &mut VecDeque<Request>) -> Option<Request> {
    let latest = waiting
        .iter()
        .rposition(|request| matches!(request, Request::Detail(..)));
    let Some(latest) = latest else {
        return waiting.pop_front();
    };
    let request = waiting.remove(latest);
    waiting.retain(|request| !matches!(request, Request::Detail(..)));
    request
}

/// The photo and its mask at full size, or the sharpened copy if asked and it can be made.
fn detail(path: &Path, sharpen: bool, masks: &mut Masks) -> Result<Reduced, String> {
    let photo = load(path).map_err(|e| e.to_string())?;
    let mask = masks.get(path, &photo)?;
    if sharpen && let Ok(copy) = masks.sharpened(path, &photo, &mask) {
        return Ok((*copy).clone());
    }
    Ok(Reduced {
        photo,
        mask,
        factor: 1.0,
    })
}

fn prepare(
    path: &Path,
    edits: &[Edit],
    sharpen: bool,
    masks: &mut Masks,
) -> Result<Prepared, String> {
    let photo = load(path).map_err(|e| e.to_string())?;
    let mask = masks.get(path, &photo)?;
    let subject = if edits.is_empty() {
        masks.measure(path, &photo, &mask)
    } else {
        let mut touched = mask.clone();
        apply_edits(&mut touched, edits, 1.0);
        masks.measure(path, &photo, &touched)
    };
    let plain = Reduced::new(&photo, &mask, PREVIEW_SOURCE_EDGE);
    // The preview copy has plenty of pixels to measure on, and is quicker.
    let cast = measure_cast(&plain.photo, &plain.mask);
    let (preview, unsharpened, sharpening) = if sharpen {
        match masks.sharpened(path, &photo, &mask) {
            Ok(copy) => (
                copy.shrunk(PREVIEW_SOURCE_EDGE),
                Some(plain),
                Sharpening::Done,
            ),
            Err(reason) => (plain, None, Sharpening::NotDone(reason)),
        }
    } else {
        (plain, None, Sharpening::Off)
    };
    Ok(Prepared {
        preview,
        unsharpened,
        sharpening,
        thumb: Reduced::new(&photo, &mask, THUMB_SOURCE_EDGE),
        subject,
        cast,
    })
}

/// The photo and its mask at full size, with its touch-ups.
fn touched_up(path: &Path, edits: &[Edit], masks: &mut Masks) -> Result<(Photo, Mask), String> {
    let photo = load(path).map_err(|e| e.to_string())?;
    let mut mask = masks.get(path, &photo)?;
    apply_edits(&mut mask, edits, 1.0);
    Ok((photo, mask))
}

/// Draws every file for one photo, loading the photo and its mask only once. Stops at
/// the first file that can't be written.
fn export(job: &ExportJob, batch: &ExportBatch, masks: &mut Masks) -> Result<Vec<PathBuf>, String> {
    let photo = load(&job.photo).map_err(|e| e.to_string())?;
    let untouched = masks.get(&job.photo, &photo)?;
    let mut mask = untouched.clone();
    apply_edits(&mut mask, &job.edits, 1.0);
    let subject = masks
        .measure(&job.photo, &photo, &mask)
        .ok_or("no person found")?;
    // The person is measured on the photo itself either way, so sharpening doesn't move
    // them. If it can't be done, the window has already said why; draw it unsharpened.
    let sharpened = job
        .sharpen
        .then(|| masks.sharpened(&job.photo, &photo, &untouched).ok())
        .flatten();
    let sharpened_mask = sharpened.as_ref().map(|copy| {
        let mut mask = copy.mask.clone();
        apply_edits(&mut mask, &job.edits, copy.factor);
        mask
    });
    let source = match (&sharpened, &sharpened_mask) {
        (Some(copy), Some(mask)) => Source {
            photo: &copy.photo,
            mask,
            factor: copy.factor,
            subject: &subject,
            adjust: job.adjust,
        },
        _ => Source {
            photo: &photo,
            mask: &mask,
            factor: 1.0,
            subject: &subject,
            adjust: job.adjust,
        },
    };
    let mut written = Vec::new();
    for output in &job.outputs {
        let (preset, backdrop) = batch
            .looks
            .get(output.look)
            .ok_or("the export asked for a preset it doesn't have")?;
        let rendered = render(
            source,
            Look { preset, backdrop },
            job.nudge,
            output.size,
            Quality::Final,
        );
        save_image(&rendered.image, &output.target, &batch.settings).map_err(|e| e.to_string())?;
        written.push(output.target.clone());
    }
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path_of(request: &Request) -> &Path {
        match request {
            Request::Prepare(path, ..) | Request::Measure(path, _) | Request::Detail(path, _) => {
                path
            }
            Request::Export(_) => Path::new("export"),
        }
    }

    #[test]
    fn the_latest_detail_goes_first_and_older_ones_are_dropped() {
        let mut waiting = VecDeque::from([
            Request::Prepare("a".into(), Vec::new(), false),
            Request::Detail("old".into(), false),
            Request::Prepare("b".into(), Vec::new(), true),
            Request::Detail("new".into(), true),
        ]);
        let order: Vec<PathBuf> = std::iter::from_fn(|| next_request(&mut waiting))
            .map(|request| path_of(&request).to_owned())
            .collect();
        assert_eq!(order, [Path::new("new"), Path::new("a"), Path::new("b")]);
    }
}
