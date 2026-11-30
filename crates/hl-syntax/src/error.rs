//! Error type for the crate.

/// Errors from loading syntaxes and colour schemes.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A `.sublime-syntax` definition could not be parsed or linked.
    #[error("invalid syntax definition: {0}")]
    Syntax(String),
    /// A colour scheme could not be parsed at all (individual bad colours are
    /// reported as warnings instead, see [`crate::ColorScheme::warnings`]).
    #[error("invalid colour scheme: {0}")]
    Scheme(String),
    /// The underlying data format (JSON / plist) failed to parse.
    #[error(transparent)]
    Format(#[from] hl_resources::Error),
}

/// Result alias for this crate.
pub type Result<T> = std::result::Result<T, Error>;
