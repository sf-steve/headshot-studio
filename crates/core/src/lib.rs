//! Headshot Studio's image engine. Everything that touches pixels lives here,
//! so the app, the CLI and the tests all share one implementation.

mod adjust;
mod backdrop;
mod batch;
mod color;
mod compose;
mod cutout;
mod error;
mod export;
mod face;
mod framing;
mod load;
mod photo;
mod pngfile;
mod preset;
mod reduced;
mod refine;
mod render;
mod restore;
mod segment;
mod share;
mod touchup;

pub use adjust::{Adjust, Cast, EVEN_OUT_LIMIT, even_out_warmth, measure_cast};
pub use backdrop::Backdrop;
pub use batch::{MaskCache, PHOTO_EXTENSIONS, is_photo, photos_in, slug};
pub use color::Color;
pub use compose::{Finish, Quality, compose};
pub use cutout::cutout;
pub use error::{Error, Result};
pub use export::{
    DEFAULT_NAME_PATTERN, ExportNames, ExportSettings, Format, MAX_SIZE, MIN_SIZE, NAME_PARTS,
    Output, flatten, plan_outputs, save_image,
};
pub use face::{FACE_MODEL_FILE, FACE_THRESHOLD, Face, FaceDetector, default_face_model_path};
pub use framing::{FaceSize, Framing, Note, Nudge, Placement, ScaleBy, Subject, analyse, frame};
pub use load::load;
pub use photo::{PhotoSettings, PhotoStore};
pub use pngfile::{Indexed, PngSize, encode_png, fill_hidden, reduce_colours};
pub use preset::{Background, FramingTargets, PatternFit, Preset, PresetLibrary};
pub use reduced::Reduced;
pub use render::{Look, Rendered, Source, render, render_touch_up, scaled_size};
pub use restore::{
    FaceRestorer, FaceSharpener, SHARPEN_MODEL_FILE, Similarity, UPSCALE, Upscaler, align,
    default_sharpen_model_path, keep_shape, model_io, paste_back, scale_for, sharpen_scale,
};
pub use segment::{Device, Segmenter, default_model_path};
pub use share::{ImportSummary, SharedPresets};
pub use touchup::{Edit, Piece, Stroke, apply_edits, remove_piece};

/// A decoded photo, upright, in RGB.
pub type Photo = image::RgbImage;

/// A foreground mask the same size as its photo: 255 is person, 0 is background.
pub type Mask = image::GrayImage;
