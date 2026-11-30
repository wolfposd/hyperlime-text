//! Keymap context queries for the active document.

use std::cell::OnceCell;

use hl_keymap::{ContextQuery, Operator, SelectionContext, StandardContext};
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
/// `num_selections`, `setting.*`, `last_command`; `panel_visible`,
/// `overlay_visible`, `auto_complete_visible` and the snippet field keys are
/// always false for now. `selector` / `eol_selector` are unknown (hl-syntax
/// has no "scope at point" API yet), so bindings using them never match.
pub struct DocContext<'a> {
    doc: &'a Document,
    last_command: &'a str,
    base: OnceCell<StandardContext<'static>>,
    with_text: OnceCell<StandardContext<'static>>,
}

impl<'a> DocContext<'a> {
    /// A context for `doc`; `last_command` is the name of the last command run in it.
    pub fn new(doc: &'a Document, last_command: &'a str) -> Self {
        Self {
            doc,
            last_command,
            base: OnceCell::new(),
            with_text: OnceCell::new(),
        }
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
        c
    }
}

impl ContextQuery for DocContext<'_> {
    fn query(&self, key: &str, op: Operator, operand: &Value, match_all: bool) -> Option<bool> {
        let ctx = if key == "text" {
            self.with_text.get_or_init(|| self.build(true))
        } else {
            self.base.get_or_init(|| self.build(false))
        };
        ctx.query(key, op, operand, match_all)
    }
}
