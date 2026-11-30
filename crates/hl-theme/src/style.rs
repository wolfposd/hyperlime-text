//! [`ThemeStyle`]: rule matching and property mapping onto
//! [`hl_ui::ElementStyle`].

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use hl_resources::Platform;
use hl_ui::geom::{Insets, Size};
use hl_ui::style::parse_color_value;
use hl_ui::{Attrs, ElementRef, ElementStyle, Layer, StyleResolver};
use serde_json::{Map, Value};

use crate::theme::{Cond, Rule, Theme};
use crate::vars::{VarScope, resolve};

type CacheKey = Vec<(String, Attrs)>;

/// A [`StyleResolver`] backed by a [`Theme`].
///
/// All rules that match the element are applied in file order (a parent
/// theme's rules first); later properties override earlier ones, per property.
/// Results are cached per `(class, attributes)` path; the cache is dropped
/// whenever [`set_variables`](Self::set_variables),
/// [`set_settings`](Self::set_settings) or [`set_platform`](Self::set_platform)
/// change something.
///
/// # Property mapping
///
/// | Property | [`ElementStyle`] |
/// |---|---|
/// | `layerN.tint` / `.opacity` / `.texture` / `.inner_margin` / `.radius` (N 0..=3) | `layers[N]` |
/// | `content_margin` (number, `[h, v]` or `[l, t, r, b]`) | `content_margin` |
/// | `fg`, `color` | `fg` |
/// | `font.face` / `.size` / `.bold` / `.italic` | `font_*` |
/// | `min_size` (number or `[w, h]`) | `min_size` |
/// | everything else (`row_padding`, `indent`, `tab_width`, `selected_bg`, `layer0.draw_center`, …) | `extra`, same key |
///
/// Animated values (`{"target": x, ...}`, `{"value": x}`) become their end
/// value. In `extra`, colour expressions (`color()`, `rgb()`, `hsl()`, `var()`
/// of those) are resolved to `"#rrggbbaa"` strings; arrays and numbers are kept
/// raw. A layer's `opacity` defaults to 1, and — a Hyperlime extension — a
/// textureless layer with an `inner_margin` is inset by it, so two stacked
/// layers make a border; `layerN.radius` rounds its corners.
pub struct ThemeStyle {
    theme: Rc<Theme>,
    provided: Map<String, Value>,
    settings: HashMap<String, Value>,
    platform: Platform,
    cache: RefCell<HashMap<CacheKey, ElementStyle>>,
}

impl std::fmt::Debug for ThemeStyle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ThemeStyle")
            .field("rules", &self.theme.rules.len())
            .field("platform", &self.platform)
            .finish_non_exhaustive()
    }
}

fn current_platform() -> Platform {
    if cfg!(target_os = "macos") {
        Platform::Osx
    } else if cfg!(target_os = "windows") {
        Platform::Windows
    } else {
        Platform::Linux
    }
}

fn platform_name(p: Platform) -> &'static str {
    match p {
        Platform::Osx => "osx",
        Platform::Windows => "windows",
        Platform::Linux => "linux",
    }
}

impl ThemeStyle {
    /// A resolver for `theme` on the current platform, with no provided
    /// variables or settings.
    pub fn new(theme: Theme) -> Self {
        Self::shared(Rc::new(theme))
    }

    /// Like [`new`](Self::new) with a shared theme.
    pub fn shared(theme: Rc<Theme>) -> Self {
        Self {
            theme,
            provided: Map::new(),
            settings: HashMap::new(),
            platform: current_platform(),
            cache: RefCell::default(),
        }
    }

    /// The theme.
    pub fn theme(&self) -> &Theme {
        &self.theme
    }

    /// Variables supplied by the app (e.g. `--background`, `--foreground`);
    /// they take precedence over the theme's own `variables`. Values are
    /// anything a theme variable can be, typically `"#rrggbb"` strings.
    pub fn set_variables(&mut self, vars: Map<String, Value>) {
        if vars != self.provided {
            self.provided = vars;
            self.cache.borrow_mut().clear();
        }
    }

    /// Set one provided variable.
    pub fn set_variable(&mut self, name: &str, value: Value) {
        if self.provided.get(name) != Some(&value) {
            self.provided.insert(name.to_string(), value);
            self.cache.borrow_mut().clear();
        }
    }

    /// The settings that rule `settings` conditions are checked against
    /// (truthy: `true`, non-zero number, non-empty string).
    pub fn set_settings(&mut self, settings: HashMap<String, Value>) {
        if settings != self.settings {
            self.settings = settings;
            self.cache.borrow_mut().clear();
        }
    }

    /// Set one boolean theme setting.
    pub fn set_setting(&mut self, name: &str, on: bool) {
        let v = Value::Bool(on);
        if self.settings.get(name) != Some(&v) {
            self.settings.insert(name.to_string(), v);
            self.cache.borrow_mut().clear();
        }
    }

    /// The platform that rule `platforms` are matched against.
    pub fn set_platform(&mut self, platform: Platform) {
        if platform != self.platform {
            self.platform = platform;
            self.cache.borrow_mut().clear();
        }
    }

    /// Number of cached resolved paths (for tests and diagnostics).
    pub fn cache_len(&self) -> usize {
        self.cache.borrow().len()
    }

    fn setting_on(&self, name: &str) -> bool {
        match self.settings.get(name) {
            Some(Value::Bool(b)) => *b,
            Some(Value::Number(n)) => n.as_f64().is_some_and(|x| x != 0.0),
            Some(Value::String(s)) => !s.is_empty(),
            Some(Value::Null) | None => false,
            Some(_) => true,
        }
    }

    fn rule_matches(&self, rule: &Rule, path: &[ElementRef<'_>]) -> bool {
        let Some((last, ancestors)) = path.split_last() else {
            return false;
        };
        if let Some(c) = &rule.class
            && c != last.class
        {
            return false;
        }
        if !attrs_match(&rule.attributes, last.attrs) {
            return false;
        }
        if !rule.platforms.is_empty()
            && !rule
                .platforms
                .iter()
                .any(|p| p == platform_name(self.platform))
        {
            return false;
        }
        if !rule
            .settings
            .iter()
            .all(|c| self.setting_on(&c.name) != c.negated)
        {
            return false;
        }
        // Parents: each entry matches some ancestor, the first entry the
        // nearest; later entries match further out than earlier ones.
        let mut up = ancestors.iter().rev();
        for p in &rule.parents {
            let found = up.by_ref().any(|a| {
                p.class.as_deref().is_none_or(|c| c == a.class)
                    && attrs_match(&p.attributes, a.attrs)
            });
            if !found {
                return false;
            }
        }
        true
    }

    fn compute(&self, path: &[ElementRef<'_>]) -> ElementStyle {
        let mut props: HashMap<&str, &Value> = HashMap::new();
        for rule in &self.theme.rules {
            if self.rule_matches(rule, path) {
                for (k, v) in &rule.props {
                    props.insert(k.as_str(), v);
                }
            }
        }
        let scope = VarScope {
            provided: &self.provided,
            theme: &self.theme.variables,
        };
        map_properties(props.into_iter().map(|(k, v)| (k, resolve(v, &scope))))
    }
}

fn attrs_match(conds: &[Cond], attrs: &Attrs) -> bool {
    conds.iter().all(|c| attrs.has(&c.name) != c.negated)
}

impl StyleResolver for ThemeStyle {
    fn resolve(&self, path: &[ElementRef<'_>]) -> ElementStyle {
        let key: CacheKey = path
            .iter()
            .map(|e| (e.class.to_string(), e.attrs.clone()))
            .collect();
        if let Some(s) = self.cache.borrow().get(&key) {
            return s.clone();
        }
        let style = self.compute(path);
        self.cache.borrow_mut().insert(key, style.clone());
        style
    }
}

/// An animated property's end value.
fn end_value(v: Value) -> Value {
    match v {
        Value::Object(mut o) => {
            if let Some(t) = o.remove("target").or_else(|| o.remove("value")) {
                end_value(t)
            } else {
                Value::Object(o)
            }
        }
        other => other,
    }
}

fn insets(v: &Value) -> Option<Insets> {
    let n = |x: &Value| x.as_f64().map(|f| f as f32);
    match v {
        Value::Number(_) => Some(Insets::all(n(v)?)),
        Value::Array(a) => match a.len() {
            1 => Some(Insets::all(n(&a[0])?)),
            2 => Some(Insets::hv(n(&a[0])?, n(&a[1])?)),
            4 => Some(Insets {
                left: n(&a[0])?,
                top: n(&a[1])?,
                right: n(&a[2])?,
                bottom: n(&a[3])?,
            }),
            _ => None,
        },
        _ => None,
    }
}

fn map_properties<'a>(props: impl Iterator<Item = (&'a str, Value)>) -> ElementStyle {
    let mut s = ElementStyle::default();
    let mut layers: [Option<Layer>; 4] = [None, None, None, None];
    // Sorted so the output (notably `extra` order) is deterministic.
    let mut props: Vec<_> = props.map(|(k, v)| (k, end_value(v))).collect();
    props.sort_by(|a, b| a.0.cmp(b.0));
    for (key, v) in props {
        let layer_prop = key
            .strip_prefix("layer")
            .and_then(|r| r.split_once('.'))
            .and_then(|(n, p)| Some((n.parse::<usize>().ok().filter(|n| *n < 4)?, p)));
        let handled = match (layer_prop, key) {
            (Some((i, prop)), _) => {
                let l = layers[i].get_or_insert_with(Layer::default);
                match prop {
                    "tint" => {
                        l.tint = parse_color_value(&v);
                        l.tint.is_some()
                    }
                    "opacity" => v
                        .as_f64()
                        .map(|o| l.opacity = o.clamp(0.0, 1.0) as f32)
                        .is_some(),
                    "texture" => v
                        .as_str()
                        .map(|t| l.texture = Some(t.to_string()))
                        .is_some(),
                    "inner_margin" => insets(&v).map(|m| l.inner_margin = m).is_some(),
                    "radius" => v.as_f64().map(|r| l.radius = r as f32).is_some(),
                    _ => false,
                }
            }
            (None, "content_margin") => insets(&v).map(|m| s.content_margin = m).is_some(),
            (None, "fg") => {
                s.fg = parse_color_value(&v);
                s.fg.is_some()
            }
            (None, "font.face") => v
                .as_str()
                .map(|f| s.font_face = Some(f.to_string()))
                .is_some(),
            (None, "font.size") => v.as_f64().map(|f| s.font_size = Some(f as f32)).is_some(),
            (None, "font.bold") => v.as_bool().map(|b| s.font_bold = b).is_some(),
            (None, "font.italic") => v.as_bool().map(|b| s.font_italic = b).is_some(),
            (None, "min_size") => match &v {
                Value::Number(n) => n
                    .as_f64()
                    .map(|f| s.min_size = Some(Size::new(f as f32, f as f32)))
                    .is_some(),
                Value::Array(a) if a.len() == 2 => match (a[0].as_f64(), a[1].as_f64()) {
                    (Some(w), Some(h)) => {
                        s.min_size = Some(Size::new(w as f32, h as f32));
                        true
                    }
                    _ => false,
                },
                _ => false,
            },
            _ => false,
        };
        // Unknown properties (and `layer0.draw_center` etc.) stay available
        // to widgets.
        if !handled {
            s.extra.insert(key.to_string(), v);
        }
    }
    if let Some(last) = layers.iter().rposition(Option::is_some) {
        s.layers = layers[..=last]
            .iter()
            .map(|l| l.clone().unwrap_or_default())
            .collect();
    }
    s
}
