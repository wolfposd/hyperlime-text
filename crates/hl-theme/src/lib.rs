//! `.sublime-theme` engine and Hyperlime's own UI themes.
//!
//! * [`Theme::parse`] / [`Theme::parse_with`] read a `.sublime-theme`
//!   (object with `variables` / `rules` / `extends`, or the legacy array of
//!   rules), resolving `extends` through a loader callback.
//! * [`ThemeStyle`] implements [`hl_ui::StyleResolver`]: rule matching on
//!   class, `attributes`, `parents`, `settings` and `platforms`, `var()` and
//!   colour functions, and the mapping onto [`hl_ui::ElementStyle`].
//! * [`bundled`] holds *Hyperlime Dark*, *Hyperlime Light* and *Hyperlime
//!   Adaptive*, which derives its colours from the colour scheme through the
//!   app-provided `--background` / `--foreground` (and optional `--accent`)
//!   variables.
//!
//! # Matching semantics
//!
//! Every rule whose conditions hold is applied, in file order; later
//! properties override earlier ones per property. A rule matches an element
//! when its `class` equals the element's (no `class` = every element), every
//! `attributes` entry is set (`"!x"` = must not be set), every `settings`
//! entry is truthy in the app's settings map (`"!x"` = must be falsy), the
//! current platform is in `platforms` (if given), and each `parents` entry
//! matches an ancestor — the first entry the nearest ancestor, each following
//! entry further out (ancestors need not be direct parents).

#![warn(missing_docs)]

mod style;
mod theme;
mod vars;

pub use style::ThemeStyle;
pub use theme::{Rule, Theme, ThemeError};

/// The bundled theme sources, by name (without extension).
pub mod bundled {
    use super::{Theme, ThemeError, ThemeStyle};

    /// Names of the bundled themes.
    pub const NAMES: [&str; 3] = ["Hyperlime Dark", "Hyperlime Light", "Hyperlime Adaptive"];

    /// The source text of a bundled theme; `name` may include a path prefix
    /// and the `.sublime-theme` extension.
    pub fn source(name: &str) -> Option<&'static str> {
        let file = name.rsplit('/').next().unwrap_or(name);
        let stem = file.strip_suffix(".sublime-theme").unwrap_or(file);
        match stem {
            "Hyperlime Dark" => Some(include_str!("../assets/Hyperlime Dark.sublime-theme")),
            "Hyperlime Light" => Some(include_str!("../assets/Hyperlime Light.sublime-theme")),
            "Hyperlime Adaptive" => {
                Some(include_str!("../assets/Hyperlime Adaptive.sublime-theme"))
            }
            _ => None,
        }
    }

    /// Load a bundled theme (its `extends` resolve among the bundled ones).
    pub fn load(name: &str) -> Result<Theme, ThemeError> {
        let src = source(name).ok_or_else(|| ThemeError::MissingParent(name.to_string()))?;
        Theme::parse_with(src, &mut |n| source(n).map(str::to_string))
    }

    /// A ready [`ThemeStyle`] for a bundled theme.
    pub fn style(name: &str) -> Result<ThemeStyle, ThemeError> {
        load(name).map(ThemeStyle::new)
    }
}
