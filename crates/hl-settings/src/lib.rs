//! Layered settings for Hyperlime, modelled on Sublime Text's settings system.
//!
//! # Layers (lowest to highest priority)
//!
//! 1. **Packages** ([`Layer::Packages`]): every package's
//!    `Preferences.sublime-settings` (plus the `Preferences (<Platform>)`
//!    variant), merged by [`hl_resources::merged_settings`] in package order.
//!    `Default` comes first and `User` last, so `Packages/User/Preferences`
//!    already overrides every other package; this crate relies on (and tests)
//!    that ordering.
//! 2. **Syntax** ([`Layer::Syntax`]): `<Syntax Name>.sublime-settings`,
//!    merged across packages (User last) the same way.
//! 3. **Project** ([`Layer::Project`]): the `"settings"` object of the open
//!    `.sublime-project`.
//! 4. **View** ([`Layer::View`]): values set at runtime via
//!    [`ViewSettings::set`].
//!
//! Merging is shallow: a higher layer's top-level key replaces the lower one.
//!
//! # Named settings
//!
//! [`SettingsStore::load_settings`] gives non-layered access to any
//! `<Name>.sublime-settings` (merged across packages, User on top), like
//! `sublime.load_settings`. Edits are saved into `Packages/User/<Name>`.
//!
//! # Notifications
//!
//! Callbacks registered with `add_on_change` run when the *resolved* value of
//! some key changed (see [`ViewSettings::add_on_change`]); no-op writes are
//! silent.
//!
//! # Threading
//!
//! Everything is single-threaded (`Rc`/`RefCell`, `!Send`). Handles are cheap
//! clones that share state. Callbacks run after internal borrows are released,
//! so they may freely call back into settings. The [`Watcher`] (feature
//! `watch`) is the only piece that touches other threads, and it merely
//! reports paths; the app calls [`SettingsStore::reload`] itself.

mod store;
#[cfg(test)]
mod tests;
#[cfg(feature = "watch")]
mod watch;

pub use serde_json::{Map, Value};
pub use store::{
    Layer, NamedSettings, SavePayload, SettingsStore, ViewSettings, syntax_name_from_path,
};
#[cfg(feature = "watch")]
pub use watch::{Watcher, settings_name};
