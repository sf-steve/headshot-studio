//! A background thread that owns the model and does the slow work on each photo,
//! so the window never freezes.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Instant, SystemTime};

use headshot_core::{Mask, Photo, Reduced, Segmenter, Subject, analyse, load};

/// Long edge of the copy used for the live preview.
const PREVIEW_SOURCE_EDGE: u32 = 1600;

pub enum Request {
    Open(PathBuf),
}

pub enum Reply {
    ModelReady,
    ModelFailed(String),
    Opened(Box<Opened>),
    Failed { path: PathBuf, error: String },
}

/// A photo ready to frame: full size for export, reduced for the preview.
pub struct Opened {
    pub path: PathBuf,
    pub photo: Arc<Photo>,
    pub mask: Arc<Mask>,
    pub reduced: Reduced,
    /// `None` if no person was found.
    pub subject: Option<Subject>,
    pub seconds: f32,
}

/// Starts the worker. It loads the model straight away, then handles requests in order.
pub fn spawn(
    ctx: eframe::egui::Context,
    model_path: PathBuf,
) -> (Sender<Request>, Receiver<Reply>) {
    let (request_tx, request_rx) = channel::<Request>();
    let (reply_tx, reply_rx) = channel::<Reply>();

    std::thread::spawn(move || {
        let send = |reply| {
            // If the window has closed there's no one to tell; just stop quietly.
            let _ = reply_tx.send(reply);
            ctx.request_repaint();
        };

        let mut segmenter = match Segmenter::new(&model_path) {
            Ok(segmenter) => {
                send(Reply::ModelReady);
                Some(segmenter)
            }
            Err(error) => {
                send(Reply::ModelFailed(error.to_string()));
                None
            }
        };
        // Masks by (path, modified time), so reopening a photo skips the model,
        // but a changed file is segmented again.
        let mut masks: HashMap<(PathBuf, SystemTime), Arc<Mask>> = HashMap::new();

        for request in request_rx {
            match request {
                Request::Open(path) => {
                    let reply = match open(&path, segmenter.as_mut(), &mut masks) {
                        Ok(opened) => Reply::Opened(Box::new(opened)),
                        Err(error) => Reply::Failed { path, error },
                    };
                    send(reply);
                }
            }
        }
    });

    (request_tx, reply_rx)
}

fn open(
    path: &Path,
    segmenter: Option<&mut Segmenter>,
    masks: &mut HashMap<(PathBuf, SystemTime), Arc<Mask>>,
) -> Result<Opened, String> {
    let started = Instant::now();
    let photo = load(path).map_err(|e| e.to_string())?;
    let modified = std::fs::metadata(path)
        .and_then(|m| m.modified())
        .map_err(|e| format!("could not read {}: {e}", path.display()))?;
    let key = (path.to_owned(), modified);

    let mask = match masks.get(&key) {
        Some(mask) => Arc::clone(mask),
        None => {
            let segmenter = segmenter.ok_or("the model isn't available")?;
            let mask = Arc::new(segmenter.segment(&photo).map_err(|e| e.to_string())?);
            masks.insert(key, Arc::clone(&mask));
            mask
        }
    };

    let reduced = Reduced::new(&photo, &mask, PREVIEW_SOURCE_EDGE);
    let subject = analyse(&mask);
    Ok(Opened {
        path: path.to_owned(),
        photo: Arc::new(photo),
        mask,
        reduced,
        subject,
        seconds: started.elapsed().as_secs_f32(),
    })
}
