//! [`StandardContext`]: the built-in context keys over a plain description of
//! the view state, filled in by the caller.

use crate::context::{ContextQuery, Operator};
use fancy_regex::Regex;
use serde_json::{Map, Value};
use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt;

/// Where a scope selector is tested.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScopeAt {
    /// At the selection (its cursor position): the `selector` key.
    Cursor,
    /// At the end of the selection's line: the `eol_selector` key.
    LineEnd,
}

/// Per-selection state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SelectionContext {
    /// Whether the selection is empty (a bare cursor).
    pub empty: bool,
    /// Text of the line before the selection start.
    pub preceding_text: String,
    /// Text of the line after the selection end.
    pub following_text: String,
    /// The selected text.
    pub text: String,
}

/// Callback for scope selectors: `(selection index, where, selector)`.
pub type ScopeFn<'a> = Box<dyn Fn(usize, ScopeAt, &str) -> bool + 'a>;

/// Implements the built-in context keys: `setting.*`, `selection_empty`,
/// `num_selections`, `preceding_text`, `following_text`, `text`, `selector`,
/// `eol_selector`, `auto_complete_visible`, `has_next_field`,
/// `has_prev_field`, `panel_visible`, `overlay_visible` and `last_command`.
///
/// Fill the public fields, then pass it as a
/// [`ContextQuery`]. Regex operators use full-match semantics for
/// `*_match` and search for `*_contains`; patterns use `fancy-regex`
/// (lookaround and back-references work). An invalid pattern never matches.
/// Per-selection keys honour `match_all`; other keys ignore it.
#[derive(Default)]
pub struct StandardContext<'a> {
    /// One entry per selection.
    pub selections: Vec<SelectionContext>,
    /// Effective view settings, queried by `setting.<name>`.
    pub settings: Map<String, Value>,
    /// Whether the completion popup is visible.
    pub auto_complete_visible: bool,
    /// Whether a snippet field follows the current one.
    pub has_next_field: bool,
    /// Whether a snippet field precedes the current one.
    pub has_prev_field: bool,
    /// Whether a panel is visible.
    pub panel_visible: bool,
    /// Whether an overlay is visible.
    pub overlay_visible: bool,
    /// Name of the last command run.
    pub last_command: String,
    /// Scope selector tester; without it `selector` keys are unknown.
    pub scope: Option<ScopeFn<'a>>,
    regexes: RefCell<HashMap<(String, bool), Option<Regex>>>,
}

impl fmt::Debug for StandardContext<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StandardContext")
            .field("selections", &self.selections)
            .field("settings", &self.settings)
            .field("auto_complete_visible", &self.auto_complete_visible)
            .field("has_next_field", &self.has_next_field)
            .field("has_prev_field", &self.has_prev_field)
            .field("panel_visible", &self.panel_visible)
            .field("overlay_visible", &self.overlay_visible)
            .field("last_command", &self.last_command)
            .field("scope", &self.scope.as_ref().map(|_| "<fn>"))
            .finish()
    }
}

impl StandardContext<'_> {
    /// A context with a single empty selection.
    pub fn new() -> Self {
        StandardContext {
            selections: vec![SelectionContext {
                empty: true,
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    /// Convenience: a single empty cursor between `before` and `after`.
    pub fn cursor(before: &str, after: &str) -> Self {
        StandardContext {
            selections: vec![SelectionContext {
                empty: true,
                preceding_text: before.to_owned(),
                following_text: after.to_owned(),
                text: String::new(),
            }],
            ..Default::default()
        }
    }

    fn regex(&self, pattern: &str, full: bool) -> Option<Regex> {
        let mut cache = self.regexes.borrow_mut();
        cache
            .entry((pattern.to_owned(), full))
            .or_insert_with(|| {
                let src = if full {
                    format!(r"\A(?:{pattern})\z")
                } else {
                    pattern.to_owned()
                };
                Regex::new(&src).ok()
            })
            .clone()
    }

    /// Compares one value with the operand using `op`.
    fn compare(&self, actual: &Value, op: Operator, operand: &Value) -> bool {
        match op {
            Operator::Equal => values_equal(actual, operand),
            Operator::NotEqual => !values_equal(actual, operand),
            _ => {
                let Value::String(pat) = operand else {
                    return op.is_negated();
                };
                let text = stringify(actual);
                let full = matches!(op, Operator::RegexMatch | Operator::NotRegexMatch);
                let hit = self
                    .regex(pat, full)
                    .and_then(|re| re.is_match(&text).ok())
                    .unwrap_or(false);
                // An invalid pattern matches nothing, not even negated.
                if self.regex(pat, full).is_none() {
                    return false;
                }
                hit != op.is_negated()
            }
        }
    }

    fn per_selection(&self, match_all: bool, f: impl Fn(usize, &SelectionContext) -> bool) -> bool {
        let mut it = self.selections.iter().enumerate();
        if match_all {
            it.all(|(i, s)| f(i, s))
        } else {
            it.any(|(i, s)| f(i, s))
        }
    }
}

fn stringify(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn values_equal(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        _ => a == b,
    }
}

impl ContextQuery for StandardContext<'_> {
    fn query(&self, key: &str, op: Operator, operand: &Value, match_all: bool) -> Option<bool> {
        let flag = |b: bool| Some(self.compare(&Value::Bool(b), op, operand));
        if let Some(name) = key.strip_prefix("setting.") {
            let v = self.settings.get(name).unwrap_or(&Value::Null);
            return Some(self.compare(v, op, operand));
        }
        match key {
            "selection_empty" => Some(self.per_selection(match_all, |_, s| {
                self.compare(&Value::Bool(s.empty), op, operand)
            })),
            "num_selections" => {
                Some(self.compare(&Value::from(self.selections.len()), op, operand))
            }
            "preceding_text" => Some(self.per_selection(match_all, |_, s| {
                self.compare(&Value::String(s.preceding_text.clone()), op, operand)
            })),
            "following_text" => Some(self.per_selection(match_all, |_, s| {
                self.compare(&Value::String(s.following_text.clone()), op, operand)
            })),
            "text" => Some(self.per_selection(match_all, |_, s| {
                self.compare(&Value::String(s.text.clone()), op, operand)
            })),
            "selector" | "eol_selector" => {
                let scope = self.scope.as_ref()?;
                let at = if key == "selector" {
                    ScopeAt::Cursor
                } else {
                    ScopeAt::LineEnd
                };
                let Value::String(sel) = operand else {
                    return Some(false);
                };
                // The operand is the selector; Equal means "matches".
                let negate = op.is_negated();
                Some(self.per_selection(match_all, |i, _| scope(i, at, sel) != negate))
            }
            "auto_complete_visible" => flag(self.auto_complete_visible),
            "has_next_field" => flag(self.has_next_field),
            "has_prev_field" => flag(self.has_prev_field),
            "panel_visible" => flag(self.panel_visible),
            "overlay_visible" => flag(self.overlay_visible),
            "last_command" => {
                Some(self.compare(&Value::String(self.last_command.clone()), op, operand))
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sel(empty: bool, before: &str, after: &str, text: &str) -> SelectionContext {
        SelectionContext {
            empty,
            preceding_text: before.into(),
            following_text: after.into(),
            text: text.into(),
        }
    }

    fn q(c: &StandardContext, key: &str, op: Operator, operand: Value, all: bool) -> Option<bool> {
        c.query(key, op, &operand, all)
    }

    #[test]
    fn regex_match_is_full_and_contains_is_search() {
        let c = StandardContext::cursor("foo(bar", "");
        use Operator::*;
        assert_eq!(
            q(&c, "preceding_text", RegexMatch, json!("foo.*"), false),
            Some(true)
        );
        assert_eq!(
            q(&c, "preceding_text", RegexMatch, json!("foo"), false),
            Some(false)
        );
        assert_eq!(
            q(&c, "preceding_text", NotRegexMatch, json!("foo"), false),
            Some(true)
        );
        assert_eq!(
            q(&c, "preceding_text", RegexContains, json!("\\(b"), false),
            Some(true)
        );
        assert_eq!(
            q(&c, "preceding_text", NotRegexContains, json!("\\(b"), false),
            Some(false)
        );
        assert_eq!(
            q(&c, "preceding_text", NotRegexContains, json!("zzz"), false),
            Some(true)
        );
        // Alternation inside a full match must not escape the anchors.
        assert_eq!(
            q(&c, "preceding_text", RegexMatch, json!("x|foo"), false),
            Some(false)
        );
        // Lookaround works.
        assert_eq!(
            q(
                &c,
                "preceding_text",
                RegexContains,
                json!("(?<=\\()b"),
                false
            ),
            Some(true)
        );
    }

    #[test]
    fn invalid_regex_never_matches() {
        let c = StandardContext::cursor("a", "");
        use Operator::*;
        assert_eq!(
            q(&c, "preceding_text", RegexContains, json!("("), false),
            Some(false)
        );
        assert_eq!(
            q(&c, "preceding_text", NotRegexContains, json!("("), false),
            Some(false)
        );
    }

    #[test]
    fn equal_and_settings() {
        let mut c = StandardContext::new();
        c.settings.insert("auto_match_enabled".into(), json!(true));
        c.settings.insert("tab_size".into(), json!(4));
        c.settings
            .insert("syntax".into(), json!("Packages/Rust/Rust.sublime-syntax"));
        use Operator::*;
        assert_eq!(
            q(&c, "setting.auto_match_enabled", Equal, json!(true), false),
            Some(true)
        );
        assert_eq!(
            q(
                &c,
                "setting.auto_match_enabled",
                NotEqual,
                json!(true),
                false
            ),
            Some(false)
        );
        assert_eq!(
            q(&c, "setting.tab_size", Equal, json!(4.0), false),
            Some(true)
        );
        assert_eq!(
            q(&c, "setting.missing", Equal, json!(true), false),
            Some(false)
        );
        assert_eq!(
            q(&c, "setting.missing", NotEqual, json!(true), false),
            Some(true)
        );
        assert_eq!(
            q(&c, "setting.syntax", RegexContains, json!("Rust"), false),
            Some(true)
        );
    }

    #[test]
    fn match_all_across_selections() {
        let mut c = StandardContext::new();
        c.selections = vec![sel(true, "a", ")", ""), sel(true, "b", "x", "")];
        use Operator::*;
        let op = json!("^\\)");
        assert_eq!(
            q(&c, "following_text", RegexContains, op.clone(), false),
            Some(true)
        );
        assert_eq!(
            q(&c, "following_text", RegexContains, op.clone(), true),
            Some(false)
        );
        c.selections[1].following_text = ")".into();
        assert_eq!(q(&c, "following_text", RegexContains, op, true), Some(true));
        c.selections[1].empty = false;
        assert_eq!(
            q(&c, "selection_empty", Equal, json!(true), false),
            Some(true)
        );
        assert_eq!(
            q(&c, "selection_empty", Equal, json!(true), true),
            Some(false)
        );
        assert_eq!(
            q(&c, "selection_empty", Equal, json!(false), true),
            Some(false)
        );
        assert_eq!(
            q(&c, "selection_empty", NotEqual, json!(true), false),
            Some(true)
        );
        assert_eq!(q(&c, "num_selections", Equal, json!(2), false), Some(true));
        assert_eq!(
            q(&c, "num_selections", NotEqual, json!(1), false),
            Some(true)
        );
    }

    #[test]
    fn flags_text_and_last_command() {
        let mut c = StandardContext::new();
        c.auto_complete_visible = true;
        c.panel_visible = true;
        c.has_next_field = true;
        c.last_command = "insert_snippet".into();
        c.selections[0].text = "a\nb".into();
        use Operator::*;
        assert_eq!(
            q(&c, "auto_complete_visible", Equal, json!(true), false),
            Some(true)
        );
        assert_eq!(
            q(&c, "overlay_visible", Equal, json!(true), false),
            Some(false)
        );
        assert_eq!(
            q(&c, "has_prev_field", Equal, json!(false), false),
            Some(true)
        );
        assert_eq!(
            q(&c, "panel_visible", NotEqual, json!(true), false),
            Some(false)
        );
        assert_eq!(
            q(&c, "last_command", Equal, json!("insert_snippet"), false),
            Some(true)
        );
        assert_eq!(
            q(&c, "text", RegexContains, json!("\\n"), false),
            Some(true)
        );
        assert_eq!(q(&c, "unknown_key", Equal, json!(true), false), None);
    }

    #[test]
    fn selector_uses_callback() {
        let mut c = StandardContext::new();
        assert_eq!(
            q(&c, "selector", Operator::Equal, json!("string"), false),
            None
        );
        c.scope = Some(Box::new(|_, at, sel| {
            sel == "comment" && at == ScopeAt::Cursor || sel == "source" && at == ScopeAt::LineEnd
        }));
        assert_eq!(
            q(&c, "selector", Operator::Equal, json!("comment"), false),
            Some(true)
        );
        assert_eq!(
            q(&c, "selector", Operator::NotEqual, json!("comment"), false),
            Some(false)
        );
        assert_eq!(
            q(&c, "selector", Operator::Equal, json!("string"), false),
            Some(false)
        );
        assert_eq!(
            q(&c, "eol_selector", Operator::Equal, json!("source"), false),
            Some(true)
        );
        assert!(format!("{c:?}").contains("scope"));
    }
}
