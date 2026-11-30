//! Binding contexts: the data model and the [`ContextQuery`] trait.

use serde_json::Value;

/// Comparison operator of a context condition.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Operator {
    /// The value equals the operand (the default).
    Equal,
    /// The value differs from the operand.
    NotEqual,
    /// The whole value matches the regular expression operand.
    RegexMatch,
    /// The whole value does not match the regular expression.
    NotRegexMatch,
    /// The regular expression matches somewhere in the value.
    RegexContains,
    /// The regular expression matches nowhere in the value.
    NotRegexContains,
}

impl Operator {
    /// Parses the operator name used in `.sublime-keymap` files.
    pub fn parse(s: &str) -> Option<Operator> {
        Some(match s {
            "equal" => Operator::Equal,
            "not_equal" => Operator::NotEqual,
            "regex_match" => Operator::RegexMatch,
            "not_regex_match" => Operator::NotRegexMatch,
            "regex_contains" => Operator::RegexContains,
            "not_regex_contains" => Operator::NotRegexContains,
            _ => return None,
        })
    }

    /// Whether this is one of the negated operators.
    pub fn is_negated(self) -> bool {
        matches!(
            self,
            Operator::NotEqual | Operator::NotRegexMatch | Operator::NotRegexContains
        )
    }
}

/// One `context` entry of a binding.
#[derive(Clone, Debug, PartialEq)]
pub struct ContextCondition {
    /// Context key, e.g. `"selection_empty"` or `"setting.word_wrap"`.
    pub key: String,
    /// Operator (default [`Operator::Equal`]).
    pub operator: Operator,
    /// Operand (default `true`).
    pub operand: Value,
    /// Whether every selection must satisfy the condition (default: any).
    pub match_all: bool,
}

/// Answers context queries for the focused view/window.
///
/// Implement this in the application (or use
/// [`StandardContext`](crate::StandardContext) for the built-in keys). The
/// implementation evaluates the whole condition including `op` and `operand`.
pub trait ContextQuery {
    /// Evaluates one condition. `None` means the key is unknown, which makes
    /// the binding not match (Sublime falls through to plugins, then false).
    fn query(&self, key: &str, op: Operator, operand: &Value, match_all: bool) -> Option<bool>;
}

impl ContextCondition {
    /// Evaluates this condition against `ctx`; unknown keys are false.
    pub fn eval(&self, ctx: &dyn ContextQuery) -> bool {
        ctx.query(&self.key, self.operator, &self.operand, self.match_all)
            .unwrap_or(false)
    }
}

/// A context in which nothing is known: every query returns `None`. Bindings
/// without a `context` still match.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoContext;

impl ContextQuery for NoContext {
    fn query(&self, _: &str, _: Operator, _: &Value, _: bool) -> Option<bool> {
        None
    }
}
