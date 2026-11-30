//! Syntax highlighting and colour schemes for Hyperlime.
//!
//! * [`Syntaxes`] is the registry of `.sublime-syntax` definitions (the
//!   bundled defaults plus anything added from packages).
//! * [`ColorScheme`] loads `.sublime-color-scheme` / `.tmTheme` files and
//!   resolves scope names to [`hl_style::Style`]s.
//! * [`Highlighter`] incrementally highlights one buffer, producing
//!   [`hl_style::StyledSpan`]s in character offsets.
//!
//! Matching is done by [`syntect`] with the Oniguruma engine (cargo feature
//! `onig`, the default) or the pure-Rust `fancy-regex` engine (feature `fancy`).

#![warn(missing_docs)]

mod color;
mod error;
mod highlighter;
mod scheme;
mod syntaxes;

pub use color::parse_color;
pub use error::{Error, Result};
pub use highlighter::{Highlighter, Revalidation};
pub use scheme::ColorScheme;
pub use syntaxes::{SyntaxId, Syntaxes};
