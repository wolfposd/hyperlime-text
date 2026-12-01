//! Language features of a [`Document`]: syntax metadata applied to the view
//! (comment tokens, indent rules), scope queries, symbols, snippet
//! triggers, completions and the bracket-pair outlines.
//!
//! The session-level state that belongs to them (the snippet library, the
//! completion popup) lives in [`crate::session`]; this module is the
//! per-document part.
//!
//! # Decisions
//!
//! * Metadata is applied on open and whenever the syntax changes (a rename
//!   on save). Indent patterns come from `.tmPreferences` and are Oniguruma
//!   regexes; the view matches them with the `regex` crate, so patterns
//!   using look-around never match (documented in `hl-view`).
//! * Scope-dependent features ask the highlight worker (see
//!   [`crate::highlight_worker`]) with a short timeout and fall back to the
//!   syntax's base scope, so a busy worker never blocks typing.
//! * Completion words come from a window of [`WORD_WINDOW`] chars either
//!   side of the caret, so big files stay cheap.
//! * The bracket outline scans at most [`BRACKET_WINDOW`] chars either side
//!   of each caret.

use std::sync::{Arc, RwLock};

use hl_render::TextViewFrame;
use hl_snippets::{BufferWords, Completion, LibrarySource, compute};
use hl_syntax::{Metadata, Symbol, matches_selector};
use hl_text::Region;

use crate::document::Document;
use crate::highlight_worker::{SCOPE_TIMEOUT, SYMBOL_TIMEOUT};

/// Shared, reloadable snippet library.
pub type LibraryHandle = Arc<RwLock<hl_snippets::Library>>;

/// Chars of text either side of the caret scanned for completion words.
pub const WORD_WINDOW: usize = 64 * 1024;
/// Chars either side of a caret scanned for its bracket pair.
pub const BRACKET_WINDOW: usize = 10_000;
/// Most completions listed.
pub const MAX_COMPLETIONS: usize = 30;
/// Carets whose bracket pairs are outlined.
const MAX_BRACKET_CARETS: usize = 16;

/// The completion popup's content.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Popup {
    /// The prefix before the caret the items were computed for.
    pub prefix: String,
    /// Ranked candidates.
    pub items: Vec<Completion>,
    /// Index of the highlighted item.
    pub selected: usize,
}

/// A snippet file's `<content>` usually starts and ends with the newline
/// after `<![CDATA[` / before `]]>`; those are layout, not text.
pub fn trim_snippet(body: &str) -> String {
    let b = body.strip_prefix('\n').unwrap_or(body);
    b.strip_suffix('\n').unwrap_or(b).to_string()
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

impl Document {
    /// The base scope of the syntax (`source.rust`).
    pub fn base_scope(&self) -> String {
        self.syntaxes.scope(self.syntax)
    }

    /// The merged metadata of the syntax.
    pub fn metadata(&self) -> Metadata {
        self.syntaxes.metadata_for_scope(&self.base_scope())
    }

    /// Fills the view's comment tokens and indent patterns from the syntax
    /// metadata.
    pub fn apply_language(&mut self) {
        let md = self.metadata();
        let s = self.view_mut().settings_mut();
        s.line_comment = md.line_comment().map(|c| c.start.clone());
        s.block_comment = md
            .block_comment()
            .and_then(|c| c.end.clone().map(|e| (c.start.clone(), e)));
        s.increase_indent_pattern = md.increase_indent_pattern.clone();
        s.decrease_indent_pattern = md.decrease_indent_pattern.clone();
    }

    /// The scope name at char offset `point`, from the highlight worker
    /// (waits at most [`SCOPE_TIMEOUT`]); `None` if unknown.
    pub fn scope_at(&self, point: usize) -> Option<String> {
        self.highlights.scope_at(point, SCOPE_TIMEOUT)
    }

    /// Like [`scope_at`](Self::scope_at), falling back to the base scope.
    pub fn scope_or_base(&self, point: usize) -> String {
        self.scope_at(point)
            .unwrap_or_else(|| format!("{} ", self.base_scope()))
    }

    /// The symbols of the document (a full parse on the worker, cached per
    /// text version); empty if the worker is too slow.
    pub fn symbols(&mut self) -> Vec<Symbol> {
        self.sync_highlighter();
        let md = self.metadata();
        self.highlights
            .symbols(&md, SYMBOL_TIMEOUT)
            .unwrap_or_default()
    }

    /// Gives the document the snippet library: the view resolves
    /// `insert_snippet {"name"}` through it.
    pub fn attach_library(&mut self, lib: LibraryHandle) {
        let l = lib.clone();
        self.view_mut()
            .set_snippet_resolver(Some(Box::new(move |name| {
                l.read().ok()?.snippet_by_path(name).map(trim_snippet)
            })));
        self.library = Some(lib);
    }

    /// The identifier under (or just before) the last caret.
    pub fn word_at_caret(&self) -> String {
        let buf = self.view().buffer();
        let caret = self.view().selection().last().map_or(0, |r| r.begin());
        let line = buf.line_of(caret);
        let lr = buf.line_region(line);
        let chars: Vec<char> = buf.substr(lr).chars().collect();
        let col = caret - lr.a;
        let mut s = col.min(chars.len());
        while s > 0 && is_word_char(chars[s - 1]) {
            s -= 1;
        }
        let mut e = col.min(chars.len());
        while e < chars.len() && is_word_char(chars[e]) {
            e += 1;
        }
        chars[s..e].iter().collect()
    }

    /// `(trigger, snippet body)` if the word before the (empty) carets is a
    /// snippet `tabTrigger` whose scope matches the caret's.
    pub fn tab_trigger(&self) -> Option<(String, String)> {
        let lib = self.library.as_ref()?.read().ok()?;
        let sel = self.view().selection();
        if sel.iter().any(|r| !r.is_empty()) {
            return None;
        }
        let prefix = self.view().completion_prefix();
        if prefix.is_empty() {
            return None;
        }
        let candidates: Vec<_> = lib
            .snippets
            .iter()
            .filter(|s| s.tab_trigger.as_deref() == Some(prefix.as_str()))
            .collect();
        if candidates.is_empty() {
            return None;
        }
        let caret = sel.last()?.b;
        let scope = self.scope_or_base(caret);
        candidates
            .into_iter()
            .find(|s| {
                s.scope
                    .as_deref()
                    .is_none_or(|x| matches_selector(&scope, x))
            })
            .map(|s| (prefix, trim_snippet(&s.content)))
    }

    /// `auto_complete` setting.
    pub fn auto_complete_enabled(&self) -> bool {
        self.settings()
            .is_none_or(|s| s.get_bool("auto_complete", true))
    }

    /// The popup for the word before the last caret: buffer words plus the
    /// snippets and completions whose scope matches. `None` when there is
    /// no prefix or nothing to offer. `min_prefix` is the shortest prefix
    /// that completes.
    pub fn compute_popup(&self, min_prefix: usize) -> Option<Popup> {
        let prefix = self.view().completion_prefix();
        if prefix.chars().count() < min_prefix {
            return None;
        }
        let buf = self.view().buffer();
        let caret = self.view().selection().last()?.begin();
        let start = caret.saturating_sub(WORD_WINDOW);
        let end = (caret + WORD_WINDOW).min(buf.len());
        let text = buf.substr(Region::new(start, end));
        let words = BufferWords::new(&text, caret - start, 3);
        let scope = self.scope_or_base(caret);
        let matches = |sel: &str| matches_selector(&scope, sel);
        let guard = self.library.as_ref().and_then(|l| l.read().ok());
        let items = match &guard {
            Some(lib) => {
                let src = LibrarySource::new(lib, &matches);
                compute(&prefix, &[&words, &src], MAX_COMPLETIONS)
            }
            None => compute(&prefix, &[&words], MAX_COMPLETIONS),
        };
        // A lone candidate equal to what is typed has nothing to add.
        let items: Vec<Completion> = items
            .into_iter()
            .filter(|c| c.item.trigger != prefix)
            .collect();
        (!items.is_empty()).then_some(Popup {
            prefix,
            items,
            selected: 0,
        })
    }

    /// Positions of the brackets to outline: the pair around each empty
    /// caret (bounded scan), sorted and deduplicated.
    pub fn bracket_positions(&self) -> Vec<usize> {
        if !self.match_brackets {
            return Vec::new();
        }
        let buf = self.view().buffer();
        let mut out = Vec::new();
        for r in self
            .view()
            .selection()
            .iter()
            .filter(|r| r.is_empty())
            .take(MAX_BRACKET_CARETS)
        {
            if let Some((a, b)) = hl_view::matching_bracket_bounded(buf, r.b, BRACKET_WINDOW) {
                out.extend([a, b]);
            }
        }
        out.sort_unstable();
        out.dedup();
        out
    }

    /// Adds the bracket pair outlines to the visible rows of `f`.
    pub fn apply_bracket_outlines(&self, f: &mut TextViewFrame) {
        self.outline_rows(&mut f.lines);
    }

    /// Adds the bracket pair outlines to `rows`.
    pub fn outline_rows(&self, rows: &mut [hl_render::FrameLine]) {
        let pos = self.bracket_positions();
        if pos.is_empty() {
            return;
        }
        let buf = self.view().buffer();
        for p in pos {
            let line = buf.line_of(p);
            let col = p - buf.line_region(line).a;
            for fl in rows.iter_mut().filter(|l| l.number == line) {
                let in_row =
                    col >= fl.row_start && (col < fl.row_start + fl.row_len() || fl.last_row);
                if in_row && !fl.outlines.contains(&(col, col + 1)) {
                    fl.outlines.push((col, col + 1));
                }
            }
        }
    }
}
