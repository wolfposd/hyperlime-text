//! Wiring between the `hl-theme` engine and the app: which UI theme is
//! active, where its `.sublime-theme` comes from, and the variables and
//! settings fed to it.
//!
//! * The `theme` setting names the theme. Bundled themes (see
//!   [`hl_theme::bundled`]) are looked up by name first — with or without a
//!   path prefix or the `.sublime-theme` extension — then as a package
//!   resource (`Packages/<Pkg>/<file>.sublime-theme`, or a bare file name
//!   found among the packages' `.sublime-theme` files). `extends` inside a
//!   theme resolves through the same loader.
//! * [`UiTheme`] wraps the resulting [`ThemeStyle`] and adds the app-provided
//!   variables: `--background`, `--foreground` and `--accent` come from the
//!   active colour scheme's [`ViewColors`] (caret, falling back to the
//!   selection, as the accent), so *Hyperlime Adaptive* follows the editor.
//! * The resolved Preferences are passed to the theme's `settings`
//!   conditions as booleans via [`ThemeStyle::set_settings`].
//!
//! When the `theme` or `color_scheme` setting changes (hot reload included),
//! the shell rebuilds the [`UiTheme`] and re-lays out the window.

use std::collections::HashMap;

use hl_resources::PackageSet;
use hl_style::{Rgba, ViewColors};
use hl_theme::{Theme, ThemeError, ThemeStyle, bundled};
use hl_ui::{Attrs, ElementRef, ElementStyle, StyleResolver};
use serde_json::{Map, Value, json};

use crate::app_event;

/// The `theme` setting's default: the adaptive theme, which follows the
/// colour scheme.
pub const DEFAULT_THEME: &str = "Hyperlime Adaptive.sublime-theme";

/// One entry of the theme / colour-scheme quick panel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choice {
    /// Label shown in the quick panel.
    pub display: String,
    /// Value written to the `theme` / `color_scheme` setting.
    pub value: String,
}

/// The UI theme in use: a [`ThemeStyle`] plus the context it was built from.
///
/// Implements [`StyleResolver`], so it can be handed to
/// `hl_ui::LayoutEnv::styles` directly.
pub struct UiTheme {
    style: ThemeStyle,
    /// The `theme` setting value this was built from.
    name: String,
    /// Fallback background (the colour scheme's) when no rule tints `window`.
    fallback_bg: Rgba,
}

impl std::fmt::Debug for UiTheme {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UiTheme")
            .field("name", &self.name)
            .field("style", &self.style)
            .finish()
    }
}

/// `#rrggbbaa`, the format theme variables use.
fn hex(c: Rgba) -> String {
    format!("#{:02x}{:02x}{:02x}{:02x}", c.r, c.g, c.b, c.a)
}

/// The app-provided variables for the adaptive theme, from the colour
/// scheme's view colours: `--background`, `--foreground` and `--accent`
/// (the caret colour, falling back to the selection colour).
pub fn adaptive_variables(colors: &ViewColors) -> Map<String, Value> {
    let mut vars = Map::new();
    vars.insert("--background".into(), json!(hex(colors.background)));
    vars.insert("--foreground".into(), json!(hex(colors.foreground)));
    if let Some(accent) = colors.caret.or(colors.selection) {
        vars.insert("--accent".into(), json!(hex(accent)));
    }
    vars
}

/// The boolean-valued entries of the resolved settings, for theme `settings`
/// conditions (see [`ThemeStyle::set_settings`]).
pub fn setting_booleans(settings: &Map<String, Value>) -> HashMap<String, Value> {
    settings
        .iter()
        .filter(|(_, v)| v.is_boolean())
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

/// The `theme` setting value of `settings`, or [`DEFAULT_THEME`].
pub fn theme_setting(settings: &Map<String, Value>) -> String {
    settings
        .get("theme")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| DEFAULT_THEME.to_owned())
}

/// Resource paths that may hold a theme named `name`: the name as given (a
/// full `Packages/...` path), then — for a bare file name — every package
/// resource with that file name, highest-precedence package first.
fn theme_resource_candidates(name: &str, packages: &PackageSet) -> Vec<String> {
    let mut out = Vec::new();
    if name.contains('/') {
        out.push(name.to_owned());
    }
    let file = name.rsplit('/').next().unwrap_or(name);
    let mut found = packages.find_resources(file);
    found.reverse(); // User and later packages override earlier ones
    out.extend(found);
    out
}

/// The source text of theme `name`: bundled first, then package resources.
fn theme_source(name: &str, packages: &PackageSet) -> Option<String> {
    if let Some(src) = bundled::source(name) {
        return Some(src.to_owned());
    }
    theme_resource_candidates(name, packages)
        .into_iter()
        .find_map(|r| packages.load_resource(&r).ok())
}

/// Loads the theme named by the `theme` setting: bundled themes first, then
/// `.sublime-theme` package resources. `extends` inside the theme resolves
/// through the same lookup (bundled, then packages).
pub fn load_theme(name: &str, packages: &PackageSet) -> Result<Theme, ThemeError> {
    let src =
        theme_source(name, packages).ok_or_else(|| ThemeError::MissingParent(name.to_owned()))?;
    Theme::parse_with(&src, &mut |parent| theme_source(parent, packages))
}

/// The themes the picker offers: the bundled ones (value = name with the
/// `.sublime-theme` extension) plus every `.sublime-theme` package resource
/// (value = its `Packages/...` path).
pub fn theme_choices(packages: &PackageSet) -> Vec<Choice> {
    let mut out: Vec<Choice> = bundled::NAMES
        .iter()
        .map(|n| Choice {
            display: (*n).to_owned(),
            value: format!("{n}.sublime-theme"),
        })
        .collect();
    for res in packages.find_resources("*.sublime-theme") {
        out.push(Choice {
            display: res.clone(),
            value: res,
        });
    }
    out
}

/// The colour schemes the picker offers: every `.sublime-color-scheme` and
/// `.tmTheme` package resource (value = its `Packages/...` path).
pub fn scheme_choices(packages: &PackageSet) -> Vec<Choice> {
    packages
        .find_resources("*.sublime-color-scheme")
        .into_iter()
        .chain(packages.find_resources("*.tmTheme"))
        .map(|res| Choice {
            display: res.strip_prefix("Packages/").unwrap_or(&res).to_owned(),
            value: res,
        })
        .collect()
}

impl UiTheme {
    /// Builds the theme named by the `theme` setting from `packages`, feeds it
    /// the adaptive variables from `colors` and the boolean `settings`, and
    /// falls back to *Hyperlime Dark* (logging the problem) when the theme
    /// cannot be loaded.
    pub fn build(
        name: &str,
        packages: &PackageSet,
        colors: &ViewColors,
        settings: &HashMap<String, Value>,
    ) -> UiTheme {
        let theme = match load_theme(name, packages) {
            Ok(t) => t,
            Err(e) => {
                app_event::log(&format!("theme {name}: {e}; using Hyperlime Dark"));
                bundled::load("Hyperlime Dark").unwrap_or_default()
            }
        };
        let mut style = ThemeStyle::new(theme);
        style.set_variables(adaptive_variables(colors));
        style.set_settings(settings.clone());
        UiTheme {
            style,
            name: name.to_owned(),
            fallback_bg: colors.background,
        }
    }

    /// The `theme` setting value this style was built from.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The window background: the `window` element's top layer tint, or the
    /// colour scheme's background when no rule tints it.
    pub fn window_bg(&self) -> Rgba {
        let attrs = Attrs::new();
        let s = self.style.resolve(&[ElementRef {
            class: "window",
            attrs: &attrs,
        }]);
        s.layers
            .iter()
            .find_map(|l| l.tint)
            .unwrap_or(self.fallback_bg)
    }
}

/// The package resource path of a theme `layer*.texture`: themes name
/// textures relative to `Packages/` (`Theme - X/tab.png`); a path that
/// already starts with `Packages/` is kept.
pub fn texture_resource(path: &str) -> String {
    let path = path.trim_start_matches('/');
    if path.starts_with("Packages/") {
        path.to_owned()
    } else {
        format!("Packages/{path}")
    }
}

/// `name@2x.ext` for `name.ext` (`name@2x` without an extension).
fn hidpi_variant(path: &str) -> String {
    let (dir, file) = path.rsplit_once('/').map_or(("", path), |(d, f)| (d, f));
    let file = match file.rsplit_once('.') {
        Some((stem, ext)) => format!("{stem}@2x.{ext}"),
        None => format!("{file}@2x"),
    };
    if dir.is_empty() {
        file
    } else {
        format!("{dir}/{file}")
    }
}

/// Loads a theme texture for the UI renderer from the package resources
/// (through minihtml's resource loader, installed by the session): at a UI
/// scale above 1.5 the `@2x` file is preferred when it exists, with
/// density 2.
pub fn load_texture(path: &str, scale: f32) -> Option<hl_render::LoadedTexture> {
    let res = texture_resource(path);
    let mut candidates = Vec::new();
    if scale > 1.5 && !res.contains("@2x.") {
        candidates.push(hidpi_variant(&res));
    }
    candidates.push(res);
    candidates.into_iter().find_map(|p| {
        let (source, css_per_px) = hl_minihtml::images::load(&format!("res://{p}"))?;
        let image = source.pixels()?.clone();
        Some(hl_render::LoadedTexture {
            image,
            density: 1.0 / css_per_px,
        })
    })
}

/// The [`hl_render::TextureLoader`] backed by [`load_texture`].
pub fn texture_loader() -> hl_render::TextureLoader {
    Box::new(load_texture)
}

impl StyleResolver for UiTheme {
    fn resolve(&self, path: &[ElementRef<'_>]) -> ElementStyle {
        self.style.resolve(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hl_resources::PackageRoots;

    fn packages_with(files: &[(&str, &str)]) -> (tempfile::TempDir, PackageSet) {
        let t = tempfile::tempdir().unwrap();
        for (name, body) in files {
            let p = t.path().join("Packages").join(name);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, body).unwrap();
        }
        let mut set = PackageSet::scan(&PackageRoots {
            builtin: None,
            installed: None,
            packages: Some(t.path().join("Packages")),
        })
        .unwrap();
        crate::default_package::register(&mut set);
        (t, set)
    }

    fn resolve_bg(style: &UiTheme, class: &str) -> Option<Rgba> {
        let attrs = Attrs::new();
        style
            .resolve(&[ElementRef {
                class,
                attrs: &attrs,
            }])
            .layers
            .into_iter()
            .find_map(|l| l.tint)
    }

    #[test]
    fn bundled_themes_load_and_differ() {
        let (_, set) = packages_with(&[]);
        let dark = UiTheme::build(
            "Hyperlime Dark.sublime-theme",
            &set,
            &ViewColors::default(),
            &HashMap::new(),
        );
        let light = UiTheme::build(
            "Hyperlime Light.sublime-theme",
            &set,
            &ViewColors::default(),
            &HashMap::new(),
        );
        assert_eq!(dark.window_bg(), Rgba::rgb(0x1f, 0x23, 0x29));
        assert_eq!(light.window_bg(), Rgba::rgb(0xfb, 0xfb, 0xfc));
        // Bare names and path prefixes resolve to the same bundled theme.
        let bare = load_theme("Hyperlime Dark", &set).unwrap();
        let pathed = load_theme("Packages/Hyperlime/Hyperlime Dark.sublime-theme", &set).unwrap();
        assert_eq!(bare, pathed);
    }

    #[test]
    fn adaptive_theme_follows_the_colour_scheme() {
        // A probe theme that echoes the app-provided variables back.
        let (_t, set) = packages_with(&[(
            "User/Probe.sublime-theme",
            r##"{ "rules": [
                { "class": "window", "layer0.tint": "var(--background, #000000)" },
                { "class": "probe_accent", "layer0.tint": "var(--accent, #111111)" },
                { "class": "probe_fg", "fg": "var(--foreground, #222222)" }
            ] }"##,
        )]);
        let light = ViewColors {
            background: Rgba::rgb(0xfd, 0xf6, 0xe3),
            foreground: Rgba::rgb(0x58, 0x6e, 0x75),
            caret: Some(Rgba::rgb(0xcb, 0x4b, 0x16)),
            ..ViewColors::default()
        };
        let probe = UiTheme::build("Probe.sublime-theme", &set, &light, &HashMap::new());
        assert_eq!(probe.window_bg(), Rgba::rgb(0xfd, 0xf6, 0xe3));
        assert_eq!(
            resolve_bg(&probe, "probe_accent"),
            Some(Rgba::rgb(0xcb, 0x4b, 0x16))
        );
        let attrs = Attrs::new();
        let fg = probe
            .resolve(&[ElementRef {
                class: "probe_fg",
                attrs: &attrs,
            }])
            .fg;
        assert_eq!(fg, Some(Rgba::rgb(0x58, 0x6e, 0x75)));
        // Without a caret, the selection is the accent fallback.
        let no_caret = ViewColors {
            caret: None,
            selection: Some(Rgba::rgb(0x22, 0x66, 0x88)),
            ..light
        };
        let probe2 = UiTheme::build("Probe.sublime-theme", &set, &no_caret, &HashMap::new());
        assert_eq!(
            resolve_bg(&probe2, "probe_accent"),
            Some(Rgba::rgb(0x22, 0x66, 0x88))
        );
        // The adaptive theme itself: window and chrome follow the scheme.
        let adaptive = UiTheme::build(
            "Hyperlime Adaptive.sublime-theme",
            &set,
            &light,
            &HashMap::new(),
        );
        let bg = adaptive.window_bg();
        assert_eq!(bg, Rgba::rgb(0xfd, 0xf6, 0xe3));
        let chrome = resolve_bg(&adaptive, "sidebar_container").unwrap();
        assert!(chrome.r < bg.r && chrome.g < bg.g && chrome.b < bg.b);
        let dark = ViewColors {
            background: Rgba::rgb(0x27, 0x28, 0x22),
            foreground: Rgba::rgb(0xf8, 0xf8, 0xf2),
            ..ViewColors::default()
        };
        let a3 = UiTheme::build(
            "Hyperlime Adaptive.sublime-theme",
            &set,
            &dark,
            &HashMap::new(),
        );
        assert_eq!(a3.window_bg(), Rgba::rgb(0x27, 0x28, 0x22));
    }

    #[test]
    fn package_themes_load_with_extends_through_packages() {
        let (_t, set) = packages_with(&[
            (
                "User/Base.sublime-theme",
                r##"{ "variables": { "bg": "#101010" }, "rules": [ { "class": "window", "layer0.tint": "var(bg)" } ] }"##,
            ),
            (
                "User/Child.sublime-theme",
                r##"{ "extends": "Base.sublime-theme", "variables": { "bg": "#e0e0e0" } }"##,
            ),
        ]);
        // By resource path and by bare file name.
        let child = load_theme("Packages/User/Child.sublime-theme", &set).unwrap();
        let bare = load_theme("Child.sublime-theme", &set).unwrap();
        assert_eq!(child, bare);
        let style = UiTheme::build(
            "Child.sublime-theme",
            &set,
            &ViewColors::default(),
            &HashMap::new(),
        );
        assert_eq!(style.window_bg(), Rgba::rgb(0xe0, 0xe0, 0xe0));
        // extends resolved to the package's Base (child overrides bg).
        let base = UiTheme::build(
            "Packages/User/Base.sublime-theme",
            &set,
            &ViewColors::default(),
            &HashMap::new(),
        );
        assert_eq!(base.window_bg(), Rgba::rgb(0x10, 0x10, 0x10));
        // A missing theme is an error; UiTheme falls back to the dark theme.
        assert!(load_theme("Nope.sublime-theme", &set).is_err());
        let fb = UiTheme::build(
            "Nope.sublime-theme",
            &set,
            &ViewColors::default(),
            &HashMap::new(),
        );
        assert_eq!(fb.window_bg(), Rgba::rgb(0x1f, 0x23, 0x29));
    }

    #[test]
    fn choices_list_bundled_then_package_files() {
        let (_t, set) = packages_with(&[("User/My Theme.sublime-theme", "{}")]);
        let themes = theme_choices(&set);
        assert_eq!(themes[0].value, "Hyperlime Dark.sublime-theme");
        assert_eq!(themes[2].value, "Hyperlime Adaptive.sublime-theme");
        assert!(
            themes
                .iter()
                .any(|c| c.value == "Packages/User/My Theme.sublime-theme")
        );
        let schemes = scheme_choices(&set);
        assert!(
            schemes
                .iter()
                .any(|c| c.value == "Packages/Default/Hyperlime Dark.sublime-color-scheme")
        );
        assert!(schemes.iter().all(|c| !c.value.ends_with(".sublime-theme")));
    }

    #[test]
    fn setting_booleans_and_theme_setting() {
        let m = json!({
            "theme": "Hyperlime Light.sublime-theme",
            "word_wrap": true,
            "tab_size": 4,
            "highlight_line": false,
            "font_face": "Menlo",
        });
        let obj = m.as_object().unwrap();
        let bools = setting_booleans(obj);
        assert_eq!(
            bools,
            HashMap::from([
                ("word_wrap".to_string(), json!(true)),
                ("highlight_line".to_string(), json!(false)),
            ])
        );
        assert_eq!(theme_setting(obj), "Hyperlime Light.sublime-theme");
        assert_eq!(theme_setting(&Map::new()), DEFAULT_THEME);
    }

    // ---- shell wiring -------------------------------------------------------

    use crate::paths::DataDirs;
    use crate::session::Session;
    use crate::shell::Shell;
    use hl_keymap::KeyPress;
    use hl_resources::Platform;

    const LIGHT_SCHEME: &str = r##"{
        "name": "Test Light",
        "globals": {
            "background": "#fdf6e3",
            "foreground": "#586e75",
            "caret": "#cb4b16",
            "selection": "#22668840"
        },
        "rules": []
    }"##;

    /// A session over a temp data dir, with an extra User package file.
    fn shell_fx(user_files: &[(&str, &str)]) -> (tempfile::TempDir, Shell) {
        let t = tempfile::tempdir().unwrap();
        let data = t.path().join("data");
        for (name, body) in user_files {
            let p = data.join("Packages").join(name);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, body).unwrap();
        }
        let session = Session::with_args(DataDirs::at(&data), &[], &[], false).unwrap();
        (t, Shell::new(session))
    }

    impl Shell {
        fn press(&mut self, k: &str) {
            let p = KeyPress::parse(k, Platform::Osx).unwrap();
            self.key(p, None);
        }
        fn theme_setting_value(&self) -> Option<String> {
            self.session
                .doc
                .settings()
                .and_then(|s| s.get("theme"))
                .and_then(|v| v.as_str().map(str::to_owned))
        }
    }

    #[test]
    fn default_theme_is_adaptive_and_follows_the_colour_scheme() {
        let (_t, mut s) = shell_fx(&[]);
        // The default theme is adaptive: the window bg is the scheme's bg.
        let scheme_bg = s.session.doc.colors().background;
        s.paint();
        assert_eq!(s.clear_color(), scheme_bg);
        assert_eq!(s.theme_setting_value().as_deref(), Some(DEFAULT_THEME));
        // Switching the colour scheme re-colours the adaptive chrome.
        let (_t2, mut s2) = shell_fx(&[("User/Light.sublime-color-scheme", LIGHT_SCHEME)]);
        s2.run_command(
            "set_setting",
            &json!({"setting": "color_scheme", "value": "Packages/User/Light.sublime-color-scheme"}),
        );
        s2.paint();
        assert_eq!(
            s2.session.doc.colors().background,
            Rgba::rgb(0xfd, 0xf6, 0xe3)
        );
        assert_eq!(s2.clear_color(), Rgba::rgb(0xfd, 0xf6, 0xe3));
        // And the dark scheme keeps the default dark chrome.
        assert_eq!(s.clear_color(), scheme_bg);
    }

    #[test]
    fn theme_setting_switches_the_style_live() {
        let (_t, mut s) = shell_fx(&[]);
        s.paint();
        let adaptive = s.clear_color();
        assert_eq!(adaptive, s.session.doc.colors().background);
        s.run_command(
            "set_setting",
            &json!({"setting": "theme", "value": "Hyperlime Light.sublime-theme"}),
        );
        s.paint();
        assert_eq!(s.clear_color(), Rgba::rgb(0xfb, 0xfb, 0xfc));
        s.run_command(
            "set_setting",
            &json!({"setting": "theme", "value": "Hyperlime Dark.sublime-theme"}),
        );
        s.paint();
        assert_eq!(s.clear_color(), Rgba::rgb(0x1f, 0x23, 0x29));
        // Unknown theme falls back to the dark theme.
        s.run_command(
            "set_setting",
            &json!({"setting": "theme", "value": "Nope.sublime-theme"}),
        );
        s.paint();
        assert_eq!(s.clear_color(), Rgba::rgb(0x1f, 0x23, 0x29));
    }

    #[test]
    fn select_ui_theme_picker_previews_selects_and_cancels() {
        let (t, mut s) = shell_fx(&[]);
        // The palette entries exist and are runnable.
        let entries = s.session.palette_entries();
        let captions: Vec<&str> = entries.iter().map(|e| e.caption.as_str()).collect();
        assert!(captions.contains(&"Preferences: Select UI Theme"));
        assert!(captions.contains(&"Preferences: Select Color Scheme"));
        s.run_command("select_ui_theme", &Value::Null);
        assert!(s.overlay_visible());
        let rows = s.overlay_rows();
        assert_eq!(
            &rows[..3],
            ["Hyperlime Dark", "Hyperlime Light", "Hyperlime Adaptive"]
        );
        // Highlighting previews: the view-local theme changes and the style
        // follows on the next paint.
        s.press("down");
        assert_eq!(
            s.theme_setting_value().as_deref(),
            Some("Hyperlime Light.sublime-theme")
        );
        s.paint();
        assert_eq!(s.clear_color(), Rgba::rgb(0xfb, 0xfb, 0xfc));
        // Enter writes the choice to the User Preferences.
        s.press("enter");
        assert!(!s.overlay_visible());
        let prefs = std::fs::read_to_string(
            t.path()
                .join("data/Packages/User/Preferences.sublime-settings"),
        )
        .unwrap();
        assert!(
            prefs.contains("\"theme\": \"Hyperlime Light.sublime-theme\""),
            "{prefs}"
        );
        assert_eq!(
            s.theme_setting_value().as_deref(),
            Some("Hyperlime Light.sublime-theme")
        );
        s.paint();
        assert_eq!(s.clear_color(), Rgba::rgb(0xfb, 0xfb, 0xfc));
        // Re-open, preview another theme, cancel: the saved value stays.
        s.run_command("select_ui_theme", &Value::Null);
        s.press("down");
        s.press("down");
        assert_eq!(
            s.theme_setting_value().as_deref(),
            Some("Hyperlime Adaptive.sublime-theme")
        );
        s.press("escape");
        assert!(!s.overlay_visible());
        assert_eq!(
            s.theme_setting_value().as_deref(),
            Some("Hyperlime Light.sublime-theme")
        );
        let prefs2 = std::fs::read_to_string(
            t.path()
                .join("data/Packages/User/Preferences.sublime-settings"),
        )
        .unwrap();
        assert!(prefs2.contains("Hyperlime Light.sublime-theme"), "{prefs2}");
        assert!(!prefs2.contains("Adaptive"), "{prefs2}");
    }

    #[test]
    fn select_color_scheme_picker_lists_schemes_and_saves() {
        let (t, mut s) = shell_fx(&[("User/Light.sublime-color-scheme", LIGHT_SCHEME)]);
        s.run_command("select_color_scheme", &Value::Null);
        assert!(s.overlay_visible());
        let rows = s.overlay_rows();
        assert!(rows.contains(&"Default/Hyperlime Dark.sublime-color-scheme".to_string()));
        assert!(rows.contains(&"User/Light.sublime-color-scheme".to_string()));
        // Highlight the light scheme: the colour scheme changes live and the
        // adaptive theme follows it. (The picker opens on row 0.)
        let idx = rows
            .iter()
            .position(|r| r == "User/Light.sublime-color-scheme")
            .unwrap();
        for _ in 0..idx {
            s.press("down");
        }
        assert_eq!(
            s.session
                .doc
                .settings()
                .and_then(|s| s.get("color_scheme"))
                .and_then(|v| v.as_str().map(str::to_owned))
                .as_deref(),
            Some("Packages/User/Light.sublime-color-scheme")
        );
        s.paint();
        assert_eq!(
            s.session.doc.colors().background,
            Rgba::rgb(0xfd, 0xf6, 0xe3)
        );
        assert_eq!(s.clear_color(), Rgba::rgb(0xfd, 0xf6, 0xe3));
        // Select it: written to the User Preferences.
        s.press("enter");
        let prefs = std::fs::read_to_string(
            t.path()
                .join("data/Packages/User/Preferences.sublime-settings"),
        )
        .unwrap();
        assert!(
            prefs.contains("\"color_scheme\": \"Packages/User/Light.sublime-color-scheme\""),
            "{prefs}"
        );
        assert_eq!(
            s.session.doc.colors().background,
            Rgba::rgb(0xfd, 0xf6, 0xe3)
        );
    }

    #[test]
    fn save_preference_uses_the_named_settings_path() {
        let (t, mut s) = shell_fx(&[]);
        s.session
            .save_preference("theme", &json!("Hyperlime Dark.sublime-theme"))
            .unwrap();
        let prefs = std::fs::read_to_string(
            t.path()
                .join("data/Packages/User/Preferences.sublime-settings"),
        )
        .unwrap();
        assert!(
            prefs.contains("\"theme\": \"Hyperlime Dark.sublime-theme\""),
            "{prefs}"
        );
        assert_eq!(
            s.session
                .doc
                .settings()
                .and_then(|s| s.get("theme"))
                .and_then(|v| v.as_str().map(str::to_owned))
                .as_deref(),
            Some("Hyperlime Dark.sublime-theme")
        );
        // The default font_size etc. from the Default package survive the
        // merge (only the edited key is added).
        assert!(
            s.session
                .doc
                .settings()
                .is_some_and(|s| s.get_u64("tab_size", 0) == 4)
        );
    }

    #[test]
    fn theme_settings_conditions_are_evaluated() {
        let (_t, set) = packages_with(&[(
            "User/Settings.sublime-theme",
            r##"{ "rules": [
                { "class": "window", "layer0.tint": "#000000" },
                { "class": "window", "settings": ["fancy"], "layer0.tint": "#ffffff" },
                { "class": "window", "settings": ["!fancy"], "layer0.tint": "#123456" }
            ] }"##,
        )]);
        let off = UiTheme::build(
            "Settings.sublime-theme",
            &set,
            &ViewColors::default(),
            &HashMap::new(),
        );
        assert_eq!(off.window_bg(), Rgba::rgb(0x12, 0x34, 0x56));
        let on = UiTheme::build(
            "Settings.sublime-theme",
            &set,
            &ViewColors::default(),
            &HashMap::from([("fancy".to_string(), json!(true))]),
        );
        assert_eq!(on.window_bg(), Rgba::WHITE);
    }

    #[test]
    fn theme_textures_load_from_packages_preferring_hidpi() {
        use std::rc::Rc;
        let png = |n: u32| {
            let mut out = Vec::new();
            let mut enc = png::Encoder::new(&mut out, n, n);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            let mut w = enc.write_header().unwrap();
            w.write_image_data(&vec![255; (n * n * 4) as usize])
                .unwrap();
            w.finish().unwrap();
            out
        };
        let (one, two) = (png(2), png(4));
        hl_minihtml::set_resource_loader(Some(Rc::new(move |p: &str| match p {
            "Packages/T/tab.png" => Some(one.clone()),
            "Packages/T/tab@2x.png" => Some(two.clone()),
            "Packages/T/only.png" => Some(one.clone()),
            _ => None,
        })));
        let lo = load_texture("T/tab.png", 1.0).unwrap();
        assert_eq!((lo.image.width, lo.density), (2, 1.0));
        let hi = load_texture("T/tab.png", 2.0).unwrap();
        assert_eq!((hi.image.width, hi.density), (4, 2.0));
        let fallback = load_texture("Packages/T/only.png", 2.0).unwrap();
        assert_eq!((fallback.image.width, fallback.density), (2, 1.0));
        assert!(load_texture("T/missing.png", 1.0).is_none());
        hl_minihtml::set_resource_loader(None);
        assert_eq!(hidpi_variant("Packages/A/b.png"), "Packages/A/b@2x.png");
        assert_eq!(texture_resource("/A/b.png"), "Packages/A/b.png");
    }
}
