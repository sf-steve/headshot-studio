use std::path::PathBuf;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("could not read {path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },

    #[error("could not write {path}: {source}")]
    Write {
        path: PathBuf,
        source: std::io::Error,
    },

    #[error("could not decode {path}: {source}")]
    Decode {
        path: PathBuf,
        source: image::ImageError,
    },

    #[error("could not write {path}: {source}")]
    Encode {
        path: PathBuf,
        source: image::ImageError,
    },

    #[error("presets file {path} is invalid: {source}")]
    Presets {
        path: PathBuf,
        source: serde_json::Error,
    },

    #[error("settings file {path} is invalid: {source}")]
    Settings {
        path: PathBuf,
        source: serde_json::Error,
    },

    #[error("{path} can't be used: {reason}")]
    Shared { path: PathBuf, reason: String },

    #[error("model file not found at {0}; run scripts/fetch-model.sh")]
    ModelMissing(PathBuf),

    #[error("model error: {0}")]
    Model(#[from] ort::Error),

    #[error("model output was not the expected shape: {0}")]
    UnexpectedOutput(String),

    #[error("this isn't a model the app can use (it needs a BiRefNet export): {0}")]
    UnsupportedModel(String),
}

pub type Result<T> = std::result::Result<T, Error>;
