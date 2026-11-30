//! Key bindings for Hyperlime: Sublime-compatible `.sublime-keymap` files,
//! chord matching, `context` evaluation and Hyperlime's default keymaps.
//!
//! * [`key`]: [`Key`], [`Modifiers`], [`KeyPress`] and Sublime's key syntax
//!   (normalisation rules are documented there).
//! * [`Keymap`]: loading from a [`hl_resources::PackageSet`] (or from text),
//!   reverse lookup for displaying shortcuts, and the built-in default
//!   keymaps ([`Keymap::hyperlime_default`]).
//! * [`Matcher`]: feeds key presses and yields [`Match`] results, handling
//!   chords.
//! * [`ContextQuery`] / [`StandardContext`]: context evaluation.
//!
//! The crate has no windowing dependency; the app converts its key events to
//! [`KeyPress`].

pub mod context;
pub mod key;
pub mod keymap;
pub mod matcher;
pub mod standard;

pub use context::{ContextCondition, ContextQuery, NoContext, Operator};
pub use hl_resources::Platform;
pub use key::{Key, KeyParseError, KeyPress, Modifiers, display_chord};
pub use keymap::{Binding, Keymap, KeymapError};
pub use matcher::{Match, Matcher};
pub use standard::{ScopeAt, ScopeFn, SelectionContext, StandardContext};
