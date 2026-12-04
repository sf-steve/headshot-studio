//! A background thread that owns the model and does the slow work, so the window never
//! freezes. Requests are handled in the order they arrive.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};

use headshot_core::{
    Backdrop, Device, Look, Mask, MaskCache, Nudge, Photo, Preset, Quality, Reduced, Segmenter,
    Source, Subject, analyse, load, render,
};

/// Long edge of the copy kept for the live preview.
const PREVIEW_SOURCE_EDGE: u32 = 1280;
/// Long edge of the copy kept for list thumbnails.
const THUMB_SOURCE_EDGE: u32 = 320;

pub enum Request {
    /// Load a photo, find the person, and make the small copies the window needs.
    Prepare(PathBuf),
    /// Render photos at full size and save them.
    Export(Box<ExportBatch>),
}

pub struct ExportBatch {
    pub preset: Preset,
    pub backdrop: Backdrop,
    pub jobs: Vec<ExportJob>,
}

pub struct ExportJob {
    pub photo: PathBuf,
    pub target: PathBuf,
    pub nudge: Nudge,
}

pub enum Reply {
    /// The model is loaded, or has moved to another device (from the GPU to the CPU).
    ModelReady(Device),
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
}

/// Only small copies are kept, so a big batch doesn't fill memory. Export reloads the
/// full-size photo, and its mask comes from the cache.
pub struct Prepared {
    pub preview: Reduced,
    pub thumb: Reduced,
    /// `None` if no person was found.
    pub subject: Option<Subject>,
}

/// Starts the worker. It loads the model straight away, then handles requests in order.
pub fn spawn(
    ctx: eframe::egui::Context,
    model_path: PathBuf,
    mask_cache: Option<MaskCache>,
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
            segmenter: match Segmenter::new(&model_path) {
                Ok(segmenter) => {
                    send(Reply::ModelReady(segmenter.device()));
                    Some(segmenter)
                }
                Err(error) => {
                    send(Reply::ModelFailed(error.to_string()));
                    None
                }
            },
        };

        let mut device = masks.segmenter.as_ref().map(Segmenter::device);
        for request in request_rx {
            match request {
                Request::Prepare(path) => {
                    let result = prepare(&path, &mut masks).map(Box::new);
                    send(Reply::Prepared { path, result });
                    let now = masks.segmenter.as_ref().map(Segmenter::device);
                    if let Some(moved) = now.filter(|_| now != device) {
                        send(Reply::ModelReady(moved));
                        device = now;
                    }
                }
                Request::Export(batch) => {
                    let total = batch.jobs.len();
                    let (mut written, mut failed) = (Vec::new(), Vec::new());
                    for (done, job) in batch.jobs.iter().enumerate() {
                        match export(job, &batch.preset, &batch.backdrop, &mut masks) {
                            Ok(()) => written.push(job.target.clone()),
                            Err(error) => failed.push((job.photo.clone(), error)),
                        }
                        send(Reply::ExportProgress {
                            done: done + 1,
                            total,
                        });
                    }
                    send(Reply::ExportFinished { written, failed });
                }
            }
        }
    });

    (request_tx, reply_rx)
}

struct Masks {
    cache: Option<MaskCache>,
    segmenter: Option<Segmenter>,
}

impl Masks {
    /// The cached mask if it still fits the photo; otherwise runs the model and caches it.
    fn get(&mut self, path: &Path, photo: &Photo) -> Result<Mask, String> {
        if let Some(mask) = self.cache.as_ref().and_then(|c| c.get(path))
            && mask.dimensions() == photo.dimensions()
        {
            return Ok(mask);
        }
        let segmenter = self.segmenter.as_mut().ok_or("the model isn't available")?;
        let mask = segmenter.segment(photo).map_err(|e| e.to_string())?;
        if let Some(cache) = &self.cache {
            // A cache that can't be written only costs speed later; carry on.
            let _ = cache.put(path, &mask);
        }
        Ok(mask)
    }
}

fn prepare(path: &Path, masks: &mut Masks) -> Result<Prepared, String> {
    let photo = load(path).map_err(|e| e.to_string())?;
    let mask = masks.get(path, &photo)?;
    Ok(Prepared {
        preview: Reduced::new(&photo, &mask, PREVIEW_SOURCE_EDGE),
        thumb: Reduced::new(&photo, &mask, THUMB_SOURCE_EDGE),
        subject: analyse(&mask),
    })
}

fn export(
    job: &ExportJob,
    preset: &Preset,
    backdrop: &Backdrop,
    masks: &mut Masks,
) -> Result<(), String> {
    let photo = load(&job.photo).map_err(|e| e.to_string())?;
    let mask = masks.get(&job.photo, &photo)?;
    let subject = analyse(&mask).ok_or("no person found")?;
    let source = Source {
        photo: &photo,
        mask: &mask,
        factor: 1.0,
        subject: &subject,
    };
    let rendered = render(
        source,
        Look { preset, backdrop },
        job.nudge,
        (preset.width, preset.height),
        Quality::Final,
    );
    rendered
        .image
        .save(&job.target)
        .map_err(|e| format!("could not write {}: {e}", job.target.display()))
}
