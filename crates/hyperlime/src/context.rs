//! Keymap context queries for the active document.

use std::cell::OnceCell;

use hl_keymap::{ContextQuery, Operator, SelectionContext, StandardContext};
use hl_syntax::matches_selector;
use hl_text::Region;
use serde_json::Value;

use crate::document::Document;

/// Longest slice of the line kept for `preceding_text` / `following_text`.
const LINE_CAP: usize = 512;
/// Longest selection text kept for the `text` key.
const TEXT_CAP: usize = 65_536;

/// Answers [`ContextQuery`] for a document, building the data lazily: a key
/// press that reaches no context-bound binding costs nothing.
///
/// Supported: `selection_empty`, `preceding_text`, `following_text`, `text`,
/// `num_selections`, `setting.*`, `last_command`, `has_next_field`,
/// `has_prev_field`, `auto_complete_visible` (see
/// [`with_popup`](Self::with_popup)), `selector` / `eol_selector` and the
/// Hyperlime keys `snippet_trigger`, `debugger_active` and
/// `debugger_stopped` (see [`with_debugger`](Self::with_debugger)) and
/// `right_panel_focus` (see [`with_right_panel_focus`](Self::with_right_panel_focus))
/// and `side_panel_input` (see [`with_side_panel_input`](Self::with_side_panel_input));
/// `panel_visible` and `overlay_visible` are always false.
///
/// `selector` asks the highlight worker for the scope at the selection's
/// start (`eol_selector`: at its line's end) with a short timeout (see
/// [`crate::highlight_worker`]). When the worker does not answer in time the
/// key is *unknown* and the binding does not match, whatever the operator.
/// Asks plugins about a context key nothing built in knows
/// (`on_query_context`).
pub type PluginQuery<'a> = &'a dyn Fn(&str, Operator, &Value, bool) -> Option<bool>;

pub struct DocContext<'a> {
    doc: &'a Document,
    plugins: Option<PluginQuery<'a>>,
    last_command: &'a str,
    popup: bool,
    debugger: Option<&'static str>,
    right_panel_focus: bool,
    side_panel_input: bool,
    base: OnceCell<StandardContext<'static>>,
    with_text: OnceCell<StandardContext<'static>>,
}

impl<'a> DocContext<'a> {
    /// A context for `doc`; `last_command` is the name of the last command run in it.
    pub fn new(doc: &'a Document, last_command: &'a str) -> Self {
        Self {
            doc,
            plugins: None,
            last_command,
            popup: false,
            debugger: None,
            right_panel_focus: false,
            side_panel_input: false,
            base: OnceCell::new(),
            with_text: OnceCell::new(),
        }
    }

    /// Unknown keys go to `q` (plugins' `on_query_context`).
    pub fn with_plugins(mut self, q: PluginQuery<'a>) -> Self {
        self.plugins = Some(q);
        self
    }

    /// Declares whether the completion popup is showing
    /// (`auto_complete_visible`).
    pub fn with_popup(mut self, visible: bool) -> Self {
        self.popup = visible;
        self
    }

    /// Declares the debugger's state (`"starting"`, `"running"`,
    /// `"stopped"`; `None` without a session) for the `debugger_active` and
    /// `debugger_stopped` keys.
    pub fn with_debugger(mut self, state: Option<&'static str>) -> Self {
        self.debugger = state;
        self
    }

    /// Declares whether the keyboard focus is inside the right panel (the
    /// `right_panel_focus` key).
    pub fn with_right_panel_focus(mut self, on: bool) -> Self {
        self.right_panel_focus = on;
        self
    }

    /// Declares whether the keyboard focus is in a right panel chat input
    /// (the `side_panel_input` key).
    pub fn with_side_panel_input(mut self, on: bool) -> Self {
        self.side_panel_input = on;
        self
    }

    fn selector_query(
        &self,
        key: &str,
        op: Operator,
        operand: &Value,
        match_all: bool,
    ) -> Option<bool> {
        let Value::String(sel) = operand else {
            return Some(false);
        };
        let view = self.doc.view();
        let buf = view.buffer();
        let mut results = Vec::new();
        for r in view.selection().iter() {
            let p = if key == "selector" {
                r.begin()
            } else {
                buf.line_region(buf.line_of(r.end())).b
            };
            let scope = self.doc.scope_at(p)?;
            results.push(matches_selector(&scope, sel) != op.is_negated());
        }
        Some(if match_all {
            results.iter().all(|b| *b)
        } else {
            results.iter().any(|b| *b)
        })
    }

    fn build(&self, text: bool) -> StandardContext<'static> {
        let view = self.doc.view();
        let buf = view.buffer();
        let selections = view
            .selection()
            .iter()
            .map(|r| {
                let (b, e) = (r.begin(), r.end());
                let ls = buf.line_region(buf.line_of(b)).a;
                let le = buf.line_region(buf.line_of(e)).b;
                let mut sc = SelectionContext {
                    empty: r.is_empty(),
                    ..Default::default()
                };
                if text {
                    sc.text = buf.substr(Region::new(b, e.min(b + TEXT_CAP)));
                } else {
                    sc.preceding_text =
                        buf.substr(Region::new(ls.max(b.saturating_sub(LINE_CAP)), b));
                    sc.following_text = buf.substr(Region::new(e, le.min(e + LINE_CAP)));
                }
                sc
            })
            .collect();
        let mut c = StandardContext::new();
        c.selections = selections;
        c.settings = self.doc.settings().map(|s| s.to_map()).unwrap_or_default();
        c.last_command = self.last_command.to_owned();
        c.auto_complete_visible = self.popup;
        c.has_next_field = view.has_next_field();
        c.has_prev_field = view.has_prev_field();
        c
    }
}

impl ContextQuery for DocContext<'_> {
    fn query(&self, key: &str, op: Operator, operand: &Value, match_all: bool) -> Option<bool> {
        match key {
            "selector" | "eol_selector" => return self.selector_query(key, op, operand, match_all),
            "debugger_active" | "debugger_stopped" => {
                let on = match key {
                    "debugger_active" => self.debugger.is_some(),
                    _ => self.debugger == Some("stopped"),
                };
                return Some(match operand {
                    Value::Bool(b) => (on == *b) != op.is_negated(),
                    _ => false,
                });
            }
            "right_panel_focus" => {
                return Some(match operand {
                    Value::Bool(b) => (self.right_panel_focus == *b) != op.is_negated(),
                    _ => false,
                });
            }
            "side_panel_input" => {
                return Some(match operand {
                    Value::Bool(b) => (self.side_panel_input == *b) != op.is_negated(),
                    _ => false,
                });
            }
            "snippet_trigger" => {
                let has = self.doc.tab_trigger().is_some();
                return Some(match operand {
                    Value::Bool(b) => (has == *b) != op.is_negated(),
                    _ => false,
                });
            }
            _ => {}
        }
        let ctx = if key == "text" {
            self.with_text.get_or_init(|| self.build(true))
        } else {
            self.base.get_or_init(|| self.build(false))
        };
        ctx.query(key, op, operand, match_all)
            .or_else(|| self.plugins.and_then(|q| q(key, op, operand, match_all)))
    }
}
