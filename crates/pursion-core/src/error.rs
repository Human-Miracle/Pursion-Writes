//! Error type shared by `pursion-core`.

use std::path::PathBuf;

/// Convenience alias used throughout `pursion-core`.
pub type Result<T, E = CoreError> = std::result::Result<T, E>;

/// Every fallible operation in `pursion-core` returns this error.
#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    /// An I/O operation on `path` failed.
    #[error("I/O error on {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    /// The file at `path` is not valid UTF-8. Pursion Writes only edits UTF-8 text.
    #[error("{path} is not valid UTF-8")]
    NotUtf8 { path: PathBuf },

    /// A UTF-16 range does not lie on valid boundaries of the text
    /// (out of bounds, or splits a surrogate pair).
    #[error("invalid UTF-16 range {start}..{end} for text of {len} UTF-16 units")]
    InvalidRange {
        start: usize,
        end: usize,
        len: usize,
    },

    /// The operation needs a file path but the document is untitled.
    #[error("document has no file path")]
    Untitled,

    /// A path is outside the vault root, or a note name is unusable.
    #[error("invalid vault path: {0}")]
    InvalidPath(PathBuf),

    /// A note with that name already exists.
    #[error("{0} already exists")]
    AlreadyExists(PathBuf),

    /// The file on disk changed since we last read or wrote it, so saving
    /// would overwrite someone else's edits. `disk_text` is the current disk
    /// content; the app asks the user, then either reloads or calls
    /// `Document::save_overwriting`.
    #[error("file changed on disk since it was last read")]
    Conflict { disk_text: String },

    /// The file watcher failed to start or errored.
    #[error("file watcher error: {0}")]
    Watch(#[from] notify::Error),
}

impl CoreError {
    /// Helper to attach a path to an `io::Error`.
    pub fn io(path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        CoreError::Io {
            path: path.into(),
            source,
        }
    }
}
