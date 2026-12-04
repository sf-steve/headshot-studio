//! Headshot Studio's image engine. Everything that touches pixels lives here,
//! so the app, the CLI and the tests all share one implementation.

mod backdrop;
mod color;
mod compose;
mod cutout;
mod error;
mod framing;
mod load;
mod preset;
mod reduced;
mod segment;

pub use backdrop::Backdrop;
pub use color::Color;
pub use compose::compose;
pub use cutout::cutout;
pub use error::{Error, Result};
pub use framing::{Framing, Note, Nudge, Placement, ScaleBy, Subject, analyse, frame};
pub use load::load;
pub use preset::{Background, FramingTargets, PatternFit, Preset, PresetLibrary};
pub use reduced::Reduced;
pub use segment::{Segmenter, default_model_path};

/// A decoded photo, upright, in RGB.
pub type Photo = image::RgbImage;

/// A foreground mask the same size as its photo: 255 is person, 0 is background.
pub type Mask = image::GrayImage;
