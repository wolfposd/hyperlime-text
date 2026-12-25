//! Build systems for Hyperlime: `.sublime-build` parsing, `$variable`
//! expansion, automatic selection, process running and result-regex parsing.
//!
//! The pipeline is:
//!
//! 1. Parse a `.sublime-build` file with [`BuildSystem::parse`] (JSON with
//!    comments and trailing commas; unknown keys are kept in
//!    [`BuildSystem::extra`], variants merge with [`BuildSystem::variant`]).
//! 2. Pick the system for the active file with [`select_build_system`]
//!    (`selector` via an app-provided scope matcher, `file_patterns` globs,
//!    `keyfiles` in the folder hierarchy).
//! 3. Fill a [`BuildContext`] and run the system with [`BuildRunner::start`];
//!    output lines arrive as [`BuildEvent`]s on the handle's channel.
//! 4. Turn the output into clickable errors with [`parse_errors`] and walk
//!    them with [`ErrorCursor`].
//!
//! Hyperlime's own default build systems (Rust, Python, Make) ship embedded
//! and are available through [`default_build_systems`].
//!
//! Everything here is clean-room, written from Sublime's public documentation.

#![warn(missing_docs)]

mod assets;
mod errors;
mod expand;
mod run;
mod select;
mod system;

pub use assets::{MAKE_BUILD, MAVEN_BUILD, PYTHON_BUILD, RUST_BUILD, default_build_systems};
pub use errors::{BuildError, ErrorCursor, parse_errors, parse_errors_with_lines};
pub use expand::{BuildContext, Platform, expand};
pub use run::{BuildEvent, BuildHandle, BuildRunner};
pub use select::{ScopeMatcher, select_build_system};
pub use system::{BuildSystem, BuildVariant};

use std::fmt;

/// Errors produced by this crate.
#[derive(Debug)]
pub enum Error {
    /// The `.sublime-build` text is not valid JSON-with-comments.
    Parse(hl_resources::Error),
    /// A documented key has an unexpected JSON type.
    Invalid(String),
    /// A result regex or substitution regex failed to compile.
    Regex(regex::Error),
    /// A process could not be spawned, read or waited on.
    Io(std::io::Error),
    /// The build system has neither `cmd` nor `shell_cmd`.
    NoCommand,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Parse(e) => write!(f, "{e}"),
            Error::Invalid(m) => write!(f, "invalid build system: {m}"),
            Error::Regex(e) => write!(f, "invalid regular expression: {e}"),
            Error::Io(e) => write!(f, "I/O error: {e}"),
            Error::NoCommand => write!(f, "build system has neither cmd nor shell_cmd"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Parse(e) => Some(e),
            Error::Regex(e) => Some(e),
            Error::Io(e) => Some(e),
            Error::Invalid(_) | Error::NoCommand => None,
        }
    }
}

impl From<hl_resources::Error> for Error {
    fn from(e: hl_resources::Error) -> Self {
        Error::Parse(e)
    }
}

impl From<regex::Error> for Error {
    fn from(e: regex::Error) -> Self {
        Error::Regex(e)
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

/// Convenience result alias.
pub type Result<T> = std::result::Result<T, Error>;
