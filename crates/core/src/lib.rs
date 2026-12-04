//! Headshot Studio's image engine. Everything that touches pixels lives here,
//! so the app, the CLI and the tests all share one implementation.

mod cutout;
mod error;
mod load;
mod segment;

pub use cutout::cutout;
pub use error::{Error, Result};
pub use load::load;
pub use segment::{Segmenter, default_model_path};

/// A decoded photo, upright, in RGB.
pub type Photo = image::RgbImage;

/// A foreground mask the same size as its photo: 255 is person, 0 is background.
pub type Mask = image::GrayImage;
