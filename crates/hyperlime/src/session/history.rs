//! Navigation history of a window: the view stack (most recently used tabs,
//! for `next_view_in_stack` / `prev_view_in_stack`) and the jump history
//! (`jump_back` / `jump_forward`).
//!
//! # Decisions
//!
//! * The view stack is updated whenever a tab becomes active. Consecutive
//!   `next_view_in_stack` presses walk further down a snapshot of the stack
//!   (like holding Ctrl and pressing Tab repeatedly); the walk ends with the
//!   next other command, which makes the tab reached the most recent one.
//! * A jump is recorded when a command moves the caret to another tab or by
//!   at least [`JUMP_LINES`] lines without editing the text (goto line,
//!   goto definition, find, bookmarks, ...). The position before the move
//!   is pushed; a new jump clears the forward list. Positions are clamped
//!   to the document on the way back, as edits may have shortened it.

use hl_selection::Selection;
use hl_text::Region;
use serde_json::Value;

use super::Session;
use crate::window::DocId;

/// A caret move of at least this many lines counts as a jump.
pub const JUMP_LINES: usize = 10;
/// Positions kept in each direction.
const MAX_JUMPS: usize = 64;

/// Where the caret was: the tab and its selection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Location {
    doc: DocId,
    regions: Vec<Region>,
    line: usize,
    changes: u64,
}

/// The window's navigation history (see the [module docs](self)).
#[derive(Debug, Default)]
pub(super) struct History {
    /// Tabs by last activation, most recent last.
    stack: Vec<DocId>,
    /// A `*_view_in_stack` walk in progress: the snapshot (most recent
    /// first) and the index reached.
    walk: Option<(Vec<DocId>, usize)>,
    back: Vec<Location>,
    forward: Vec<Location>,
}

impl History {
    /// `id` became the active tab.
    pub(super) fn activated(&mut self, id: DocId) {
        if self.walk.is_some() {
            return;
        }
        self.stack.retain(|&d| d != id);
        self.stack.push(id);
    }

    /// Tab `id` closed.
    pub(super) fn closed(&mut self, id: DocId) {
        self.stack.retain(|&d| d != id);
        self.back.retain(|l| l.doc != id);
        self.forward.retain(|l| l.doc != id);
    }
}

/// Commands that navigate the history themselves (never recorded).
fn is_history_command(name: &str) -> bool {
    matches!(
        name,
        "jump_back"
            | "jump_forward"
            | "add_jump_record"
            | "next_view_in_stack"
            | "prev_view_in_stack"
    )
}

impl Session {
    /// The active tab's caret position, for the jump history.
    pub(super) fn location(&self) -> Location {
        let view = self.doc.view();
        let regions: Vec<Region> = view.selection().iter().collect();
        let line = regions
            .last()
            .map_or(0, |r| view.buffer().line_of(r.b.min(view.buffer().len())));
        Location {
            doc: self.active_id,
            regions,
            line,
            changes: view.buffer().change_count(),
        }
    }

    /// After command `name` ran: records a jump from `before`, and ends a
    /// view stack walk unless `name` continues it.
    pub(super) fn after_navigation(&mut self, name: &str, before: Location) {
        if !matches!(name, "next_view_in_stack" | "prev_view_in_stack")
            && self.history.walk.take().is_some()
        {
            self.history.activated(self.active_id);
        }
        if is_history_command(name) {
            return;
        }
        let now = self.location();
        let moved_tab = now.doc != before.doc;
        let edited = !moved_tab && now.changes != before.changes;
        let far = now.line.abs_diff(before.line) >= JUMP_LINES;
        if (moved_tab || (far && !edited)) && self.doc_ref(before.doc).is_some() {
            self.push_jump(before);
        }
    }

    fn push_jump(&mut self, loc: Location) {
        let h = &mut self.history;
        if h.back
            .last()
            .is_some_and(|l| l.doc == loc.doc && l.line == loc.line)
        {
            return;
        }
        h.back.push(loc);
        if h.back.len() > MAX_JUMPS {
            h.back.remove(0);
        }
        h.forward.clear();
    }

    /// Carries out a history command; false if `name` is none.
    pub(super) fn history_command(&mut self, name: &str, args: &Value) -> bool {
        match name {
            "add_jump_record" => self.add_jump_record(args),
            "jump_back" => self.jump(true),
            "jump_forward" => self.jump(false),
            "next_view_in_stack" => self.walk_stack(1),
            "prev_view_in_stack" => self.walk_stack(-1),
            _ => return false,
        }
        true
    }

    /// `add_jump_record {"selection": [[a, b], ...]}`: remembers a position
    /// of the active tab (default: its selection) as a place `jump_back`
    /// returns to. Plugins call it before they move the caret themselves
    /// (LSP's go to definition does).
    fn add_jump_record(&mut self, args: &Value) {
        let mut loc = self.location();
        if let Some(list) = args.get("selection").and_then(Value::as_array) {
            let len = self.doc.view().buffer().len();
            let regions: Vec<Region> = list
                .iter()
                .filter_map(|r| {
                    let pair = r.as_array()?;
                    let a = usize::try_from(pair.first()?.as_u64()?).ok()?;
                    let b = usize::try_from(pair.get(1)?.as_u64()?).ok()?;
                    Some(Region::new(a.min(len), b.min(len)))
                })
                .collect();
            if let Some(last) = regions.last() {
                loc.line = self.doc.view().buffer().line_of(last.b);
                loc.regions = regions;
            }
        }
        self.push_jump(loc);
    }

    /// `jump_back` / `jump_forward`: returns to the previous (next)
    /// recorded position, remembering the current one for the way back.
    fn jump(&mut self, back: bool) {
        let here = self.location();
        loop {
            let h = &mut self.history;
            let target = if back { h.back.pop() } else { h.forward.pop() };
            let Some(t) = target else { return };
            // Skip entries on this very line and tabs closed since.
            if (t.doc == here.doc && t.line == here.line) || !self.window.contains(t.doc) {
                continue;
            }
            let h = &mut self.history;
            if back {
                h.forward.push(here);
            } else {
                h.back.push(here);
            }
            self.activate(t.doc);
            let len = self.doc.view().buffer().len();
            let regions: Vec<Region> = t
                .regions
                .iter()
                .map(|r| Region::new(r.a.min(len), r.b.min(len)))
                .collect();
            self.doc
                .view_mut()
                .set_selection(Selection::from_regions(regions));
            return;
        }
    }

    /// `next_view_in_stack` (`dir` 1) / `prev_view_in_stack` (`-1`): moves
    /// along the most-recently-used tabs, wrapping.
    fn walk_stack(&mut self, dir: isize) {
        let (snapshot, at) = match self.history.walk.take() {
            Some(w) => w,
            None => {
                let mut s: Vec<DocId> = self
                    .history
                    .stack
                    .iter()
                    .rev()
                    .copied()
                    .filter(|&d| self.window.contains(d))
                    .collect();
                // Tabs never activated (opened in the background) come last.
                for d in self.window.all_docs() {
                    if !s.contains(&d) {
                        s.push(d);
                    }
                }
                (s, 0)
            }
        };
        if snapshot.len() < 2 {
            return;
        }
        let n = snapshot.len() as isize;
        let next = (at as isize + dir).rem_euclid(n) as usize;
        let id = snapshot[next];
        self.history.walk = Some((snapshot, next));
        self.activate(id);
    }
}
