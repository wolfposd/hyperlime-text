//! Variable references and colour functions inside property values.

use hl_style::Rgba;
use serde_json::{Map, Value};

const MAX_DEPTH: u32 = 24;

/// Where `var(name)` is looked up: the app-provided map first, then the
/// theme's own `variables`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct VarScope<'a> {
    pub provided: &'a Map<String, Value>,
    pub theme: &'a Map<String, Value>,
}

impl VarScope<'_> {
    fn raw(&self, name: &str) -> Option<&Value> {
        self.provided.get(name).or_else(|| self.theme.get(name))
    }
}

/// `#rrggbbaa`.
pub(crate) fn hex(c: Rgba) -> String {
    format!("#{:02x}{:02x}{:02x}{:02x}", c.r, c.g, c.b, c.a)
}

/// Resolve `var()` and colour functions in `v` (recursively through arrays
/// and objects). Colour expressions become `#rrggbbaa` strings; anything that
/// cannot be resolved is returned unchanged.
pub(crate) fn resolve(v: &Value, scope: &VarScope<'_>) -> Value {
    resolve_depth(v, scope, 0)
}

fn resolve_depth(v: &Value, scope: &VarScope<'_>, depth: u32) -> Value {
    if depth > MAX_DEPTH {
        return v.clone();
    }
    match v {
        Value::String(s) => resolve_str(s, scope, depth),
        Value::Array(a) => Value::Array(a.iter().map(|x| resolve_depth(x, scope, depth)).collect()),
        Value::Object(o) => Value::Object(
            o.iter()
                .map(|(k, x)| (k.clone(), resolve_depth(x, scope, depth)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn is_colour_fn(s: &str) -> bool {
    let Some(open) = s.find('(') else {
        return false;
    };
    matches!(
        s[..open].trim().to_ascii_lowercase().as_str(),
        "rgb" | "rgba" | "hsl" | "hsla" | "color"
    )
}

fn resolve_str(s: &str, scope: &VarScope<'_>, depth: u32) -> Value {
    let t = s.trim();
    // A lone reference resolves to the variable's value, whatever its type.
    if let Some((name, fallback, end)) = parse_var(t, 0)
        && end == t.len()
    {
        return match scope.raw(name) {
            Some(v) => resolve_depth(&v.clone(), scope, depth + 1),
            None => match fallback {
                Some(f) => resolve_str(f, scope, depth + 1),
                None => Value::String(s.to_string()),
            },
        };
    }
    let text = if t.contains("var(") {
        match substitute(t, scope, depth) {
            Some(x) => x,
            None => return Value::String(s.to_string()),
        }
    } else {
        t.to_string()
    };
    if is_colour_fn(&text) {
        return match hl_syntax::parse_color(&text) {
            Ok(c) => Value::String(hex(c)),
            Err(_) => Value::String(s.to_string()),
        };
    }
    if text == t {
        Value::String(s.to_string())
    } else {
        Value::String(text)
    }
}

/// Parse `var(name[, fallback])` starting at byte `at`; returns the name, the
/// fallback and the byte index just past the closing parenthesis.
fn parse_var(s: &str, at: usize) -> Option<(&str, Option<&str>, usize)> {
    s.get(at..)?.strip_prefix("var(")?;
    let inner_start = at + "var(".len();
    let mut depth = 1;
    let mut comma = None;
    for (i, c) in s[inner_start..].char_indices() {
        match c {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    let end = inner_start + i;
                    let (name, fb) = match comma {
                        Some(ci) => (&s[inner_start..ci], Some(s[ci + 1..end].trim())),
                        None => (&s[inner_start..end], None),
                    };
                    return Some((name.trim(), fb, end + 1));
                }
            }
            ',' if depth == 1 && comma.is_none() => comma = Some(inner_start + i),
            _ => {}
        }
    }
    None
}

/// Replace every `var(..)` in `s` with the variable's text.
fn substitute(s: &str, scope: &VarScope<'_>, depth: u32) -> Option<String> {
    let mut out = String::new();
    let mut i = 0;
    while i < s.len() {
        let at_var = s[i..].starts_with("var(")
            && !s[..i]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '-');
        if at_var && let Some((name, fallback, end)) = parse_var(s, i) {
            let value = match scope.raw(name) {
                Some(v) => resolve_depth(&v.clone(), scope, depth + 1),
                None => resolve_str(fallback?, scope, depth + 1),
            };
            out.push_str(&to_text(&value)?);
            i = end;
        } else {
            let c = s[i..].chars().next()?;
            out.push(c);
            i += c.len_utf8();
        }
    }
    Some(out)
}

fn to_text(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Array(_) => hl_ui::style::parse_color_value(v).map(hex),
        _ => None,
    }
}
