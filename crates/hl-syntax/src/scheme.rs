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

const DEFAULT_DARK: &str = include_str!("../assets/Hyperlime Dark.sublime-color-scheme");

/// One scope rule with already-resolved colours.
#[derive(Clone, Debug)]
struct Rule {
    scope: String,
    foreground: Option<Rgba>,
    background: Option<Rgba>,
    font_style: Option<FontStyle>,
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
        let vars = VarTable::new(raw_vars);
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
                rules.push(rule);
            }
        }

        let name = obj.get("name").and_then(Value::as_str).map(str::to_owned);
        Ok(Self::build(name, view, rules, warnings))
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
                    });
                }
            }
        }
        let name = obj.get("name").and_then(Value::as_str).map(str::to_owned);
        Ok(Self::build(name, view, rules, warnings))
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
    ) -> Self {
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
        ColorScheme {
            name,
            view,
            theme: Arc::new(theme),
            warnings,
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
        convert_style(hl.style_for_stack(stack.as_slice()), self.view.background)
    }

    pub(crate) fn theme(&self) -> &Arc<sh::Theme> {
        &self.theme
    }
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
