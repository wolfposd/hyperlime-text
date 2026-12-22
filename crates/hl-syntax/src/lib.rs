//! Syntax highlighting and colour schemes for Hyperlime.
//!
//! * [`Syntaxes`] is the registry of `.sublime-syntax` definitions (the
//!   bundled defaults plus anything added from packages).
//! * [`ColorScheme`] loads `.sublime-color-scheme` / `.tmTheme` files and
//!   resolves scope names to [`hl_style::Style`]s.
//! * [`Highlighter`] incrementally highlights one buffer, producing
//!   [`hl_style::StyledSpan`]s in character offsets.
//!
//! # Scopes, selectors, metadata, symbols (app wiring)
//!
//! * [`Highlighter::scope_at`] / [`Highlighter::scope_ranges_for_line`] /
//!   [`Highlighter::symbols`] take `&self` and a [`hl_buffer::LineSource`];
//!   they parse from the nearest cached checkpoint and store nothing, so
//!   the worker thread that owns the `Highlighter` and its buffer snapshot
//!   should answer them as extra request types (`Scope { point } -> Option<String>`,
//!   `Symbols { metadata } -> Vec<Symbol>`), replying with the buffer version.
//!   `symbols` is a full pass (about 0.6 s for 90k lines in release): run it
//!   only on demand (Goto Symbol) or after an idle timeout, never per frame.
//! * `Syntaxes::metadata_for_scope(base_scope)` gives the [`Metadata`] passed
//!   to `symbols`, and the comment tokens / indent patterns for editing aids.
//! * hl-keymap `selector` / `eol_selector` contexts: the app's tester callback
//!   asks the worker for `scope_at(caret)` (or at the line end) and returns
//!   [`matches_selector`]`(scope, operand)`; the operand and `operator`
//!   (`equal`, `not_equal`, ...) stay the keymap's business. Since the worker
//!   is asynchronous, cache the last answer per (version, point) and fall back
//!   to a synchronous request with a short timeout.
//!
//! Matching is done by [`syntect`] with the Oniguruma engine (cargo feature
//! `onig`, the default) or the pure-Rust `fancy-regex` engine (feature `fancy`).

#![warn(missing_docs)]

mod color;
mod error;
mod highlighter;
pub mod metadata;
mod outline;
mod scheme;
pub mod selector;
mod symbols;
pub mod syntax_test;
mod syntaxes;

pub use color::parse_color;
pub use error::{Error, Result};
pub use highlighter::{Highlighter, Revalidation};
pub use metadata::{CommentToken, Metadata, OutlineNesting, SymbolList, SymbolRule, Transform};
pub use outline::OutlineNode;
pub use scheme::ColorScheme;
pub use selector::{Selector, matches_selector, score_selector};
pub use symbols::{Symbol, SymbolKind};
pub use syntaxes::{SyntaxId, Syntaxes};
