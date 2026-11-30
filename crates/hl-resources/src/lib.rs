//! Resource formats and the package overlay for Hyperlime.
//!
//! * [`mod@format`] parses the data formats used by Sublime-compatible packages
//!   (JSON with comments, property lists, YAML) into [`serde_json::Value`].
//! * [`packages`] discovers packages (bundled zips, installed zips, loose
//!   folders), applies the override rules and exposes virtual
//!   `Packages/<Name>/<path>` resources.
//! * [`settings`] merges layered `.sublime-settings` files across packages.

pub mod error;
pub mod format;
pub mod packages;
pub mod settings;

pub use error::{Error, Result};
pub use packages::{PackageRoots, PackageSet};
pub use settings::{MergedSettings, Platform, SettingsError, merged_settings};
