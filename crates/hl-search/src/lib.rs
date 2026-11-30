//! Search and replace for Hyperlime: in-buffer find, find in files, and
//! replacement expansion.
//!
//! * [`find`] searches a [`hl_buffer::Buffer`] (positions are character
//!   offsets) and produces replacement edits without mutating anything.
//! * [`files`] searches directory trees in parallel with `.gitignore`
//!   support, Sublime "Where" filters, context lines and cancellation, and
//!   formats the result as Sublime's "Find Results" buffer.
//!
//! # Regex engines
//!
//! Sublime patterns are Perl-like (Boost/PCRE). A pattern is first compiled
//! with the fast, linear-time [`regex`] crate; if that rejects it (lookaround,
//! backreferences, atomic groups) it is compiled with [`fancy_regex`], a
//! backtracking engine. [`Pattern::engine`] reports which was chosen.
//! Literal (non-regex) searches are escaped and always use the fast engine.
//!
//! # Offsets
//!
//! Engines work on UTF-8 bytes; the public API speaks characters. A
//! [`Haystack`] holds the contiguous text plus a sparse char-to-byte
//! checkpoint table (one entry per 128 chars; none at all for pure ASCII),
//! so conversions are O(log n + 128).

#![warn(missing_docs)]

pub mod files;
pub mod filter;
pub mod find;
mod haystack;
mod pattern;
pub mod replace;

pub use haystack::{Haystack, TextCache};
pub use pattern::{DEFAULT_WORD_SEPARATORS, Engine, FindError, FindOptions, Pattern};
