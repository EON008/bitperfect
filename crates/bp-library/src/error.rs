//! Error definitions and UI-facing serialization for `bp-library`.

use std::path::PathBuf;

use bp_engine::UiError;
use thiserror::Error;

/// Unified error type returned by `bp-library` operations.
#[derive(Debug, Error)]
pub enum LibraryError {
    #[error("I/O error{}: {source}", format_path(.path.as_ref()))]
    Io {
        path: Option<PathBuf>,
        #[source]
        source: std::io::Error,
    },

    #[error("SQLite database error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("Failed to read audio metadata for {path}: {message}")]
    Tag { path: PathBuf, message: String },

    #[error("Failed to process cover art image: {0}")]
    Image(#[from] image::ImageError),

    #[error("Audio engine probe error: {0}")]
    Engine(#[from] bp_engine::EngineError),

    #[error("CUE sheet parse error in {path}: {message}")]
    Cue { path: PathBuf, message: String },

    #[error("Filesystem watcher error: {0}")]
    Notify(#[from] notify::Error),

    #[error("Requested item not found: {0}")]
    NotFound(String),

    #[error("Invalid input: {0}")]
    InvalidInput(String),
}

impl LibraryError {
    /// Convert any internal library error into a structured frontend payload.
    #[must_use]
    pub fn to_ui_error(&self) -> UiError {
        let (code, hint) = match self {
            Self::Io { .. } => ("LIB_IO_ERROR", None),
            Self::Sqlite(_) => (
                "LIB_DB_ERROR",
                Some("Check disk space and permissions for the library database.".to_owned()),
            ),
            Self::Tag { .. } => ("LIB_TAG_ERROR", None),
            Self::Image(_) => ("LIB_ART_ERROR", None),
            Self::Engine(e) => return e.to_ui_error(),
            Self::Cue { .. } => ("LIB_CUE_ERROR", None),
            Self::Notify(_) => (
                "LIB_WATCHER_ERROR",
                Some("Manual rescan remains available.".to_owned()),
            ),
            Self::NotFound(_) => ("LIB_NOT_FOUND", None),
            Self::InvalidInput(_) => ("LIB_INVALID_INPUT", None),
        };
        UiError {
            code: code.to_owned(),
            message: self.to_string(),
            hint,
        }
    }
}

fn format_path(path: Option<&PathBuf>) -> String {
    match path {
        Some(p) => format!(" ({})", p.display()),
        None => String::new(),
    }
}
