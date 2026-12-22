//! Colour schemes: `.sublime-color-scheme` (JSON) and `.tmTheme` (plist).

use std::cell::RefCell;
use std::collections::HashMap;
use std::str::FromStr;
use std::sync::Arc;

use hl_style::{FontStyle, Rgba, Style, ViewColors};
use serde_json::Value;
use syntect::highlighting as sh;
use syntect::parsing::ScopeStack;

use crate::color::{Vars, parse_with};
use crate::error::{Error, Result};
use crate::selector::Selector;

const DEFAULT_DARK: &str = include_str!("../assets/Hyperlime Dark.sublime-color-scheme");

/// One scope rule with already-resolved colours.
#[derive(Clone, Debug)]
struct Rule {
    scope: String,
    foreground: Option<Rgba>,
    background: Option<Rgba>,
    font_style: Option<FontStyle>,
    /// Hyperlime extension: `font_size` multiplier for matching scopes
    /// (syntect styles cannot carry it, so it is kept aside).
    font_size: Option<f32>,
}

/// A loaded colour scheme.
///
/// Holds the view colours (`globals`), the scope rules, and an internal
/// syntect `Theme` used for scope matching. Cheap to clone.
#[derive(Clone, Debug)]
pub struct ColorScheme {
    name: Option<String>,
    view: ViewColors,
    theme: Arc<sh::Theme>,
    warnings: Vec<String>,
    /// The scheme's raw `variables` map (`.sublime-color-scheme` only).
    vars: HashMap<String, String>,
    /// Foregrounds of the scope rules, for picking the minihtml `*ish`
    /// colours.
    rule_foregrounds: Vec<Rgba>,
    /// `(selector, font_scale)` of the rules that set `font_size`, in file
    /// order (the last best-scoring rule wins, like colour rules).
    size_rules: Vec<(Selector, f32)>,
}

impl ColorScheme {
    /// Parses a `.sublime-color-scheme` (JSON with comments and trailing
    /// commas). Bad colours or scopes are skipped and reported through
    /// [`warnings`](Self::warnings); only malformed JSON is an error.
    pub fn from_sublime_color_scheme(text: &str) -> Result<ColorScheme> {
        let root = hl_resources::format::parse_json(text)?;
        let obj = root
            .as_object()
            .ok_or_else(|| Error::Scheme("top level must be an object".into()))?;
        let mut warnings = Vec::new();

        let mut raw_vars = HashMap::new();
        if let Some(Value::Object(vars)) = obj.get("variables") {
            for (k, v) in vars {
                match v.as_str() {
                    Some(s) => {
                        raw_vars.insert(k.clone(), s.to_owned());
                    }
                    None => warnings.push(format!("variable '{k}' is not a string")),
                }
            }
        }
        let vars = VarTable::new(raw_vars.clone());
        let colour = |what: &str, v: &Value, warnings: &mut Vec<String>| -> Option<Rgba> {
            let Some(s) = v.as_str() else {
                warnings.push(format!("{what}: colour must be a string"));
                return None;
            };
            match parse_with(s, &vars, 0) {
                Ok(c) => Some(c),
                Err(e) => {
                    warnings.push(format!("{what}: invalid colour '{s}': {e}"));
                    None
                }
            }
        };

        let mut view = ViewColors::default();
        if let Some(Value::Object(globals)) = obj.get("globals") {
            for (key, v) in globals {
                let Some(c) = colour(&format!("globals.{key}"), v, &mut warnings) else {
                    continue;
                };
                match key.as_str() {
                    "background" => view.background = c,
                    "foreground" => view.foreground = c,
                    "caret" => view.caret = Some(c),
                    "selection" => view.selection = Some(c),
                    "selection_foreground" => view.selection_foreground = Some(c),
                    "line_highlight" => view.line_highlight = Some(c),
                    "gutter" => view.gutter = Some(c),
                    "gutter_foreground" => view.gutter_foreground = Some(c),
                    "guide" => view.guide = Some(c),
                    "line_diff_added" => view.line_diff_added = Some(c),
                    "line_diff_modified" => view.line_diff_modified = Some(c),
                    "line_diff_deleted" => view.line_diff_deleted = Some(c),
                    _ => {}
                }
            }
        }

        let mut rules = Vec::new();
        if let Some(Value::Array(list)) = obj.get("rules") {
            for (i, r) in list.iter().enumerate() {
                let Some(r) = r.as_object() else {
                    warnings.push(format!("rules[{i}]: not an object"));
                    continue;
                };
                let Some(scope) = r.get("scope").and_then(Value::as_str) else {
                    warnings.push(format!("rules[{i}]: missing scope"));
                    continue;
                };
                let mut rule = Rule {
                    scope: scope.to_owned(),
                    foreground: None,
                    background: None,
                    font_style: None,
                    font_size: None,
                };
                if let Some(v) = r.get("foreground") {
                    rule.foreground = colour(
                        &format!("rules[{i}] ({scope}).foreground"),
                        v,
                        &mut warnings,
                    );
                }
                if let Some(v) = r.get("background") {
                    rule.background = colour(
                        &format!("rules[{i}] ({scope}).background"),
                        v,
                        &mut warnings,
                    );
                }
                if let Some(s) = r.get("font_style").and_then(Value::as_str) {
                    rule.font_style = Some(parse_font_style(s));
                }
                if let Some(v) = r.get("font_size") {
                    match v.as_f64().map(|f| f as f32).filter(|f| *f > 0.0) {
                        Some(f) => rule.font_size = Some(f),
                        None => warnings.push(format!(
                            "rules[{i}] ({scope}): font_size must be a positive number"
                        )),
                    }
                }
                rules.push(rule);
            }
        }

        let name = obj.get("name").and_then(Value::as_str).map(str::to_owned);
        Ok(Self::build(name, view, rules, warnings, raw_vars))
    }

    /// Parses a TextMate `.tmTheme` property list.
    pub fn from_tmtheme(text: &str) -> Result<ColorScheme> {
        let root = hl_resources::format::parse_plist(text)?;
        let obj = root
            .as_object()
            .ok_or_else(|| Error::Scheme("tmTheme root must be a dict".into()))?;
        let items = obj
            .get("settings")
            .and_then(Value::as_array)
            .ok_or_else(|| Error::Scheme("tmTheme has no settings array".into()))?;
        let mut warnings = Vec::new();
        let mut view = ViewColors::default();
        let mut rules = Vec::new();

        let colour = |what: &str, v: &Value, warnings: &mut Vec<String>| -> Option<Rgba> {
            let s = v.as_str()?;
            match crate::color::parse_color(s) {
                Ok(c) => Some(c),
                Err(e) => {
                    warnings.push(format!("{what}: invalid colour '{s}': {e}"));
                    None
                }
            }
        };

        for (i, item) in items.iter().enumerate() {
            let Some(settings) = item.get("settings").and_then(Value::as_object) else {
                continue;
            };
            match item.get("scope").and_then(Value::as_str) {
                None => {
                    for (key, v) in settings {
                        let Some(c) = colour(&format!("settings.{key}"), v, &mut warnings) else {
                            continue;
                        };
                        match key.as_str() {
                            "background" => view.background = c,
                            "foreground" => view.foreground = c,
                            "caret" => view.caret = Some(c),
                            "selection" => view.selection = Some(c),
                            "selectionForeground" => view.selection_foreground = Some(c),
                            "lineHighlight" => view.line_highlight = Some(c),
                            "gutter" => view.gutter = Some(c),
                            "gutterForeground" => view.gutter_foreground = Some(c),
                            "guide" => view.guide = Some(c),
                            _ => {}
                        }
                    }
                }
                Some(scope) => {
                    let what = format!("settings[{i}] ({scope})");
                    rules.push(Rule {
                        scope: scope.to_owned(),
                        foreground: settings
                            .get("foreground")
                            .and_then(|v| colour(&format!("{what}.foreground"), v, &mut warnings)),
                        background: settings
                            .get("background")
                            .and_then(|v| colour(&format!("{what}.background"), v, &mut warnings)),
                        font_style: settings
                            .get("fontStyle")
                            .and_then(Value::as_str)
                            .map(parse_font_style),
                        font_size: None,
                    });
                }
            }
        }
        let name = obj.get("name").and_then(Value::as_str).map(str::to_owned);
        Ok(Self::build(name, view, rules, warnings, HashMap::new()))
    }

    /// Hyperlime's built-in dark scheme.
    pub fn default_dark() -> ColorScheme {
        Self::from_sublime_color_scheme(DEFAULT_DARK)
            .expect("embedded default colour scheme is valid")
    }

    fn build(
        name: Option<String>,
        view: ViewColors,
        rules: Vec<Rule>,
        mut warnings: Vec<String>,
        vars: HashMap<String, String>,
    ) -> Self {
        let rule_foregrounds = rules.iter().filter_map(|r| r.foreground).collect();
        let c = |c: Rgba| sh::Color {
            r: c.r,
            g: c.g,
            b: c.b,
            a: c.a,
        };
        let opt = |c: Option<Rgba>| {
            c.map(|c| sh::Color {
                r: c.r,
                g: c.g,
                b: c.b,
                a: c.a,
            })
        };
        let settings = sh::ThemeSettings {
            foreground: Some(c(view.foreground)),
            background: Some(c(view.background)),
            caret: opt(view.caret),
            line_highlight: opt(view.line_highlight),
            selection: opt(view.selection),
            selection_foreground: opt(view.selection_foreground),
            gutter: opt(view.gutter),
            gutter_foreground: opt(view.gutter_foreground),
            guide: opt(view.guide),
            ..Default::default()
        };
        let mut scopes = Vec::new();
        for rule in &rules {
            let selectors = match sh::ScopeSelectors::from_str(&rule.scope) {
                Ok(s) => s,
                Err(e) => {
                    warnings.push(format!("invalid scope selector '{}': {e}", rule.scope));
                    continue;
                }
            };
            // Text alpha is flattened onto the view background; the renderer
            // only has to deal with translucent backgrounds.
            let fg = rule
                .foreground
                .map(|f| c(f.over(view.background.with_alpha(255)).with_alpha(255)));
            scopes.push(sh::ThemeItem {
                scope: selectors,
                style: sh::StyleModifier {
                    foreground: fg,
                    background: rule.background.map(c),
                    font_style: rule.font_style.map(to_syntect_font),
                },
            });
        }
        // syntect lets the *first* of two equally specific rules win;
        // colour schemes say the *last* one does.
        scopes.reverse();
        let theme = sh::Theme {
            name: name.clone(),
            author: None,
            settings,
            scopes,
        };
        let size_rules = rules
            .iter()
            .filter_map(|r| r.font_size.map(|f| (Selector::parse(&r.scope), f)))
            .collect();
        ColorScheme {
            name,
            view,
            theme: Arc::new(theme),
            warnings,
            vars,
            rule_foregrounds,
            size_rules,
        }
    }

    /// The scheme's name, if it has one.
    pub fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }

    /// The `globals`: colours of the view itself.
    pub fn view_colors(&self) -> ViewColors {
        self.view
    }

    /// Problems found while loading (bad colours, bad selectors) that were
    /// skipped rather than failing the whole scheme.
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    /// The resolved style for a space-separated scope stack, outermost
    /// scope first, e.g. `"source.rust meta.function entity.name.function"`.
    pub fn style_for_scope(&self, scope: &str) -> Style {
        let stack = ScopeStack::from_str(scope).unwrap_or_default();
        let hl = sh::Highlighter::new(&self.theme);
        let mut style = convert_style(hl.style_for_stack(stack.as_slice()), self.view.background);
        style.font_scale = self.font_scale_for_stack(&stack);
        style
    }

    /// The `font_size` multiplier of the best-matching size rule for
    /// `stack` (1.0 when no rule matches). Like colour rules, the last of
    /// two equally specific rules wins.
    pub(crate) fn font_scale_for_stack(&self, stack: &ScopeStack) -> f32 {
        let names: Vec<String> = stack.as_slice().iter().map(|s| s.build_string()).collect();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let mut best = 0u32;
        let mut scale = 1.0;
        for (sel, s) in &self.size_rules {
            let score = sel.score_stack(&refs);
            if score > 0 && score >= best {
                best = score;
                scale = *s;
            }
        }
        scale
    }

    pub(crate) fn theme(&self) -> &Arc<sh::Theme> {
        &self.theme
    }

    pub(crate) fn size_rules(&self) -> &[(Selector, f32)] {
        &self.size_rules
    }

    /// The predefined minihtml CSS variables of this scheme, as raw CSS
    /// values with keys that include the leading `--` (`--foreground`,
    /// `--background`, `--accent`, `--redish`, ...). Scheme `variables` win;
    /// the `*ish` colours are otherwise the rule foregrounds closest in HSL
    /// hue to the basic colour, as the minihtml docs describe.
    pub fn minihtml_vars(&self) -> HashMap<String, String> {
        let hex = |c: Rgba| format!("#{:02x}{:02x}{:02x}", c.r, c.g, c.b);
        let mut out = HashMap::new();
        out.insert("--foreground".to_string(), hex(self.view.foreground));
        out.insert("--background".to_string(), hex(self.view.background));
        for (k, v) in &self.vars {
            let key = if k.starts_with("--") {
                k.clone()
            } else {
                format!("--{k}")
            };
            out.insert(key, v.clone());
        }
        // Only colours with a hue take part: greys (the foreground, comments)
        // have none, and counting them as 0deg made black the "redish" one.
        let fgs: Vec<Rgba> = std::iter::once(self.view.foreground)
            .chain(self.rule_foregrounds.iter().copied())
            .filter(|c| chroma_of(*c) >= MIN_CHROMA)
            .collect();
        const ISH: [(&str, f32, &str); 9] = [
            ("--accent", 210.0, "#0a66d0"),
            ("--redish", 0.0, "#c03030"),
            ("--orangish", 30.0, "#c07020"),
            ("--yellowish", 60.0, "#909000"),
            ("--greenish", 130.0, "#208040"),
            ("--cyanish", 180.0, "#208090"),
            ("--bluish", 220.0, "#3050c0"),
            ("--purplish", 270.0, "#7040b0"),
            ("--pinkish", 330.0, "#c04080"),
        ];
        for (name, target, default) in ISH {
            if out.contains_key(name) {
                continue;
            }
            // The closest hue, if it is close enough to pass for the name.
            let pick = fgs
                .iter()
                .min_by(|a, b| {
                    hue_dist(hue_of(**a), target)
                        .partial_cmp(&hue_dist(hue_of(**b), target))
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
                .copied()
                .filter(|c| hue_dist(hue_of(*c), target) <= MAX_HUE_DIST);
            out.insert(
                name.to_string(),
                pick.map_or_else(|| default.to_string(), hex),
            );
        }
        out
    }
}

/// Colours with less chroma (max - min channel, 0..1) count as grey when
/// picking the `--*ish` minihtml colours.
const MIN_CHROMA: f32 = 0.12;
/// How far (in hue degrees) a scheme colour may be from an `--*ish` name's
/// hue to stand for it; otherwise the name's default is used.
const MAX_HUE_DIST: f32 = 45.0;

/// The chroma of `c`: its largest channel minus its smallest, 0..1.
fn chroma_of(c: Rgba) -> f32 {
    let [r, g, b] = [c.r, c.g, c.b].map(|v| v as f32 / 255.0);
    r.max(g).max(b) - r.min(g).min(b)
}

/// The HSL hue of `c`, in degrees `[0, 360)`.
fn hue_of(c: Rgba) -> f32 {
    let [r, g, b] = [c.r, c.g, c.b].map(|v| v as f32 / 255.0);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let d = max - min;
    if d == 0.0 {
        return 0.0;
    }
    let h = if max == r {
        (g - b) / d
    } else if max == g {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    (h * 60.0).rem_euclid(360.0)
}

/// Circular hue distance.
fn hue_dist(a: f32, b: f32) -> f32 {
    let d = (a - b).abs();
    d.min(360.0 - d)
}

/// Converts a syntect style into the shared style type.
pub(crate) fn convert_style(s: sh::Style, view_bg: Rgba) -> Style {
    let bg = Rgba::new(
        s.background.r,
        s.background.g,
        s.background.b,
        s.background.a,
    );
    Style {
        foreground: Rgba::new(
            s.foreground.r,
            s.foreground.g,
            s.foreground.b,
            s.foreground.a,
        ),
        background: (bg != view_bg).then_some(bg),
        font_style: FontStyle {
            bold: s.font_style.contains(sh::FontStyle::BOLD),
            italic: s.font_style.contains(sh::FontStyle::ITALIC),
            underline: s.font_style.contains(sh::FontStyle::UNDERLINE),
        },
        font_scale: 1.0,
    }
}

fn to_syntect_font(f: FontStyle) -> sh::FontStyle {
    let mut out = sh::FontStyle::empty();
    if f.bold {
        out |= sh::FontStyle::BOLD;
    }
    if f.italic {
        out |= sh::FontStyle::ITALIC;
    }
    if f.underline {
        out |= sh::FontStyle::UNDERLINE;
    }
    out
}

/// Parses `"bold italic underline"`; other words are ignored.
fn parse_font_style(s: &str) -> FontStyle {
    let mut f = FontStyle::default();
    for w in s.split_whitespace() {
        match w {
            "bold" => f.bold = true,
            "italic" => f.italic = true,
            "underline" => f.underline = true,
            _ => {}
        }
    }
    f
}

/// Lazily resolved scheme variables with cycle detection.
struct VarTable {
    raw: HashMap<String, String>,
    cache: RefCell<HashMap<String, std::result::Result<Rgba, String>>>,
    stack: RefCell<Vec<String>>,
}

impl VarTable {
    fn new(raw: HashMap<String, String>) -> Self {
        Self {
            raw,
            cache: RefCell::default(),
            stack: RefCell::default(),
        }
    }
}

impl Vars for VarTable {
    fn lookup(&self, name: &str) -> std::result::Result<Rgba, String> {
        if let Some(hit) = self.cache.borrow().get(name) {
            return hit.clone();
        }
        let Some(def) = self.raw.get(name) else {
            return Err(format!("unknown variable '{name}'"));
        };
        if self.stack.borrow().iter().any(|n| n == name) {
            return Err(format!("variable '{name}' refers to itself"));
        }
        self.stack.borrow_mut().push(name.to_owned());
        let res = parse_with(def, self, 0);
        self.stack.borrow_mut().pop();
        self.cache.borrow_mut().insert(name.to_owned(), res.clone());
        res
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minihtml_vars_foreground_background_and_ish() {
        let cs = ColorScheme::from_sublime_color_scheme(
            r##"{
            "variables": { "accent": "#ff8800" },
            "globals": { "background": "#101014", "foreground": "#e0e0e8" },
            "rules": [
                { "scope": "comment", "foreground": "#777788" },
                { "scope": "keyword", "foreground": "#ff4444" },
                { "scope": "string", "foreground": "#44cc44" }
            ]
        }"##,
        )
        .unwrap();
        let v = cs.minihtml_vars();
        assert_eq!(v["--foreground"], "#e0e0e8");
        assert_eq!(v["--background"], "#101014");
        // A scheme variable wins over the computed accent.
        assert_eq!(v["--accent"], "#ff8800");
        // --redish picks the closest rule foreground by hue (the red keyword).
        assert_eq!(v["--redish"], "#ff4444");
        // --greenish picks the green string.
        assert_eq!(v["--greenish"], "#44cc44");
        // All predefined names are present.
        for name in [
            "--accent",
            "--redish",
            "--orangish",
            "--yellowish",
            "--greenish",
            "--cyanish",
            "--bluish",
            "--purplish",
            "--pinkish",
        ] {
            assert!(v.contains_key(name), "{name}");
        }
    }

    #[test]
    fn minihtml_ish_colours_ignore_greys_and_far_hues() {
        // A black foreground and grey comments have no hue: --redish must not
        // become black. With no colour near red, the default is used.
        let cs = ColorScheme::from_sublime_color_scheme(
            r##"{
            "globals": { "background": "#ffffff", "foreground": "#000000" },
            "rules": [
                { "scope": "comment", "foreground": "#808080" },
                { "scope": "keyword", "foreground": "#0000ff" },
                { "scope": "string", "foreground": "#008000" }
            ]
        }"##,
        )
        .unwrap();
        let v = cs.minihtml_vars();
        assert_eq!(v["--redish"], "#c03030");
        assert_eq!(v["--orangish"], "#c07020");
        assert_eq!(v["--bluish"], "#0000ff");
        assert_eq!(v["--greenish"], "#008000");
    }

    #[test]
    fn minihtml_vars_defaults_without_rules() {
        let cs = ColorScheme::default_dark();
        let v = cs.minihtml_vars();
        for name in [
            "--foreground",
            "--background",
            "--accent",
            "--redish",
            "--orangish",
            "--yellowish",
            "--greenish",
            "--cyanish",
            "--bluish",
            "--purplish",
            "--pinkish",
        ] {
            assert!(v[name].starts_with('#'), "{name}: {}", v[name]);
        }
    }

    #[test]
    fn font_size_rules_scale_matching_scopes() {
        let cs = ColorScheme::from_sublime_color_scheme(
            r##"{
            "globals": { "background": "#101014", "foreground": "#e0e0e8" },
            "rules": [
                { "scope": "markup.heading", "foreground": "#ff8800", "font_size": 1.4 },
                { "scope": "markup.heading.1", "font_size": 1.8 },
                { "scope": "markup.heading.1", "font_size": 2.0 },
                { "scope": "comment", "font_size": "big" },
                { "scope": "string", "foreground": "#44cc44" }
            ]
        }"##,
        )
        .unwrap();
        // More specific scope wins; on equal specificity the last rule wins.
        assert_eq!(
            cs.style_for_scope("markup.heading.1 markdown").font_scale,
            2.0
        );
        assert_eq!(
            cs.style_for_scope("markup.heading.2 markdown").font_scale,
            1.4
        );
        // No size rule: 1.0; invalid font_size is skipped with a warning.
        assert_eq!(cs.style_for_scope("string").font_scale, 1.0);
        assert!(cs.warnings().iter().any(|w| w.contains("font_size")));
    }

    #[test]
    fn bundled_schemes_have_heading_font_sizes() {
        const LIGHT: &str = include_str!("../assets/Hyperlime Light.sublime-color-scheme");
        for (label, text) in [("dark", DEFAULT_DARK), ("light", LIGHT)] {
            let cs = ColorScheme::from_sublime_color_scheme(text)
                .unwrap_or_else(|e| panic!("{label}: {e}"));
            assert!(cs.warnings().is_empty(), "{label}: {:?}", cs.warnings());
            assert_eq!(
                cs.style_for_scope("markup.heading.1 markdown").font_scale,
                1.8,
                "{label}"
            );
            assert_eq!(
                cs.style_for_scope("markup.heading.2 markdown").font_scale,
                1.6,
                "{label}"
            );
            assert_eq!(
                cs.style_for_scope("markup.heading.3 markdown").font_scale,
                1.4,
                "{label}"
            );
            assert_eq!(
                cs.style_for_scope("markup.heading.4 markdown").font_scale,
                1.0,
                "{label}"
            );
            assert_eq!(
                cs.style_for_scope("keyword.control source.rust").font_scale,
                1.0,
                "{label}"
            );
        }
    }

    #[test]
    fn hue_helpers() {
        assert_eq!(hue_of(Rgba::rgb(255, 0, 0)), 0.0);
        assert_eq!(hue_of(Rgba::rgb(0, 255, 0)), 120.0);
        assert_eq!(hue_of(Rgba::rgb(0, 0, 255)), 240.0);
        assert_eq!(hue_dist(350.0, 10.0), 20.0);
        assert_eq!(hue_dist(0.0, 180.0), 180.0);
    }
}
