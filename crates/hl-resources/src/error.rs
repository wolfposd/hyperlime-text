//! Error type shared by the whole crate.

use std::path::PathBuf;

/// Errors produced while parsing or loading resources.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A file or directory could not be read.
    #[error("I/O error on {path}: {source}")]
    Io {
        /// Path that failed.
        path: PathBuf,
        /// Underlying error.
        source: std::io::Error,
    },
    /// A zip archive is unreadable or an entry could not be extracted.
    #[error("zip error in {path}: {message}")]
    Zip {
        /// Archive path.
        path: PathBuf,
        /// Description of the failure.
        message: String,
    },
    /// Text could not be parsed. `line` and `column` are 1-based positions in
    /// the original text (`column` counts characters); `0` means unknown.
    #[error("{format} parse error at {line}:{column}: {message}")]
    Parse {
        /// Format name (`"json"`, `"plist"`, `"yaml"`).
        format: &'static str,
        /// 1-based line, or 0 if unknown.
        line: usize,
        /// 1-based column in characters, or 0 if unknown.
        column: usize,
        /// Human readable message.
        message: String,
    },
    /// Resource bytes are not valid UTF-8.
    #[error("resource {0} is not valid UTF-8")]
    Utf8(String),
    /// No such resource.
    #[error("resource not found: {0}")]
    NotFound(String),
    /// The file extension has no known parser.
    #[error("unknown resource format: {0}")]
    UnknownFormat(String),
}

/// Convenience result alias.
pub type Result<T> = std::result::Result<T, Error>;
