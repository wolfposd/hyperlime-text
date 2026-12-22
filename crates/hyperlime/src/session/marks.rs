//! The mark, the kill ring and bookmarks: our own versions of the commands
//! Sublime's Default package implements in Python (`mark.py`,
//! `kill_ring.py`) plus the native bookmark commands.
//!
//! The mark and the bookmarks are region sets on the document, under the
//! keys plugins read with `view.get_regions`: `"mark"` (hidden) and
//! `"bookmarks"` (drawn as a gutter icon). They map through edits like any
//! plugin region. The kill ring is shared by every window of the process.
//!
//! Commands (queued as `Request::Ext`, see
//! [`EXT_COMMANDS`](crate::commands::EXT_COMMANDS)):
//!
//! * `set_mark`, `swap_with_mark`, `select_to_mark`, `delete_to_mark`;
//! * `add_to_kill_ring {forward}`, `yank`;
//! * `toggle_bookmark`, `next_bookmark`, `prev_bookmark`,
//!   `select_all_bookmarks`, `clear_bookmarks {name?}` (`name: "mark"`
//!   clears the mark).

use hl_selection::Selection;
use hl_text::Region;
use serde_json::{Value, json};

use super::Session;
use crate::frame::region_flags as rf;

/// Region key of the mark.
pub const MARK_KEY: &str = "mark";
/// Region key of the bookmarks.
pub const BOOKMARKS_KEY: &str = "bookmarks";
/// Entries kept in the kill ring.
const KILL_RING_SIZE: usize = 16;

/// The process-wide kill ring.
#[derive(Debug)]
struct KillRing {
    /// Newest last; one text per selection region of the kill.
    entries: Vec<Vec<String>>,
    /// Where the last kill happened (document key, caret points): a kill
    /// at the same carets extends the newest entry (repeated `ctrl+k`).
    last: Option<(u64, Vec<usize>)>,
}

impl KillRing {
    const fn new() -> Self {
        Self {
            entries: Vec::new(),
            last: None,
        }
    }
}

/// Runs `f` on the kill ring.
#[cfg(not(test))]
fn with_kill_ring<R>(f: impl FnOnce(&mut KillRing) -> R) -> R {
    static RING: std::sync::Mutex<KillRing> = std::sync::Mutex::new(KillRing::new());
    f(&mut RING.lock().unwrap_or_else(|e| e.into_inner()))
}

/// In tests every thread has its own kill ring: tests run in parallel, and
/// another one's kill would end up in the middle of this one's.
#[cfg(test)]
fn with_kill_ring<R>(f: impl FnOnce(&mut KillRing) -> R) -> R {
    use std::cell::RefCell;
    thread_local! {
        static RING: RefCell<KillRing> = const { RefCell::new(KillRing::new()) };
    }
    RING.with(|ring| f(&mut ring.borrow_mut()))
}

impl Session {
    /// Carries out a mark, kill ring or bookmark command. False if `name`
    /// is none of them.
    pub(super) fn mark_command(&mut self, name: &str, args: &Value) -> bool {
        match name {
            "set_mark" => self.set_mark(),
            "swap_with_mark" => self.swap_with_mark(),
            "select_to_mark" => self.select_to_mark(),
            "delete_to_mark" => {
                self.select_to_mark();
                self.add_to_kill_ring(false);
                self.run_command("left_delete", &Value::Null);
            }
            "add_to_kill_ring" => {
                let forward = args.get("forward").and_then(Value::as_bool).unwrap_or(true);
                self.add_to_kill_ring(forward);
            }
            "yank" => self.yank(),
            "toggle_bookmark" => self.toggle_bookmark(),
            "next_bookmark" => self.step_bookmark(true),
            "prev_bookmark" => self.step_bookmark(false),
            "select_all_bookmarks" => {
                let marks = self.doc.plugin_regions_mapped(BOOKMARKS_KEY);
                if !marks.is_empty() {
                    self.set_regions_selected(marks);
                }
            }
            "clear_bookmarks" => {
                let key = match args.get("name").and_then(Value::as_str) {
                    Some(MARK_KEY) => MARK_KEY,
                    _ => BOOKMARKS_KEY,
                };
                self.doc.erase_plugin_regions(key);
            }
            _ => return false,
        }
        true
    }

    fn carets(&self) -> Vec<Region> {
        self.doc.view().selection().iter().collect()
    }

    fn set_regions_selected(&mut self, regions: Vec<Region>) {
        self.doc
            .view_mut()
            .set_selection(Selection::from_regions(regions));
    }

    /// Stores `regions` under `key` as an editor-owned region set.
    fn store_regions(&mut self, key: &str, regions: Vec<Region>, icon: &str, flags: u32) {
        self.doc.add_plugin_regions(
            key.to_owned(),
            regions,
            key.to_owned(),
            icon.to_owned(),
            flags,
            Vec::new(),
            String::new(),
            None,
            None,
        );
    }

    /// `set_mark`: the mark is the carets (the `b` end of each selection).
    fn set_mark(&mut self) {
        let mark: Vec<Region> = self.carets().iter().map(|r| Region::point(r.b)).collect();
        self.store_regions(MARK_KEY, mark, "", rf::HIDDEN);
        self.messages.push("Mark set".into());
    }

    /// `swap_with_mark`: the carets move to the mark and the mark takes
    /// their place.
    fn swap_with_mark(&mut self) {
        let mark = self.doc.plugin_regions_mapped(MARK_KEY);
        if mark.is_empty() {
            return;
        }
        self.set_mark();
        self.messages.pop();
        self.set_regions_selected(mark);
    }

    /// `select_to_mark`: each selection grows to reach its mark point (with
    /// one mark for several selections, all reach that mark).
    fn select_to_mark(&mut self) {
        let mark = self.doc.plugin_regions_mapped(MARK_KEY);
        if mark.is_empty() {
            return;
        }
        let sel = self.carets();
        let regions: Vec<Region> = sel
            .iter()
            .enumerate()
            .map(|(i, r)| {
                let m = mark.get(i).unwrap_or(&mark[mark.len() - 1]).b;
                if m < r.begin() {
                    Region::new(m, r.end())
                } else {
                    Region::new(r.begin(), m.max(r.end()))
                }
            })
            .collect();
        self.set_regions_selected(regions);
    }

    /// `add_to_kill_ring {forward}`: records the text a following delete
    /// removes: the selection, or for an empty one the rest of the line
    /// (`forward`, the line break when the caret is at its end) or the line
    /// up to the caret. Kills at the same carets extend the newest entry.
    fn add_to_kill_ring(&mut self, forward: bool) {
        let buf = self.doc.view().buffer();
        let sel = self.carets();
        let texts: Vec<String> = sel
            .iter()
            .map(|r| {
                if !r.is_empty() {
                    return buf.substr(*r);
                }
                let line = buf.line_region(buf.line_of(r.b));
                let span = if forward {
                    if r.b < line.b {
                        Region::new(r.b, line.b)
                    } else {
                        Region::new(r.b, (r.b + 1).min(buf.len()))
                    }
                } else if r.b > line.a {
                    Region::new(line.a, r.b)
                } else {
                    Region::new(r.b.saturating_sub(1), r.b)
                };
                buf.substr(span)
            })
            .collect();
        let doc_key = crate::plugins::view_id(self.key, self.active_id);
        // After the delete, a forward kill leaves the carets where they are;
        // a backward one leaves them at the start of what was killed.
        let after: Vec<usize> = sel
            .iter()
            .zip(&texts)
            .map(|(r, t)| {
                if forward && r.is_empty() {
                    r.b
                } else {
                    r.end() - t.chars().count()
                }
            })
            .collect();
        let before: Vec<usize> = sel.iter().map(|r| r.b).collect();
        with_kill_ring(|ring| {
            let extend = ring
                .last
                .as_ref()
                .is_some_and(|(k, c)| *k == doc_key && *c == before)
                && ring.entries.last().is_some_and(|e| e.len() == texts.len());
            if extend {
                let top = ring.entries.last_mut().expect("checked above");
                for (old, new) in top.iter_mut().zip(texts) {
                    if forward {
                        old.push_str(&new);
                    } else {
                        *old = new + old;
                    }
                }
            } else {
                ring.entries.push(texts);
                if ring.entries.len() > KILL_RING_SIZE {
                    ring.entries.remove(0);
                }
            }
            ring.last = Some((doc_key, after));
        });
    }

    /// `yank`: inserts the newest kill, one text per caret when the counts
    /// match, else all of it at every caret.
    fn yank(&mut self) {
        let entry = with_kill_ring(|ring| {
            ring.last = None;
            ring.entries.last().cloned()
        });
        let Some(entry) = entry else { return };
        let n = self.carets().len();
        if entry.len() == n && n > 1 {
            // One text per caret: a plugin-style multi edit via paste's
            // per-line distribution.
            self.run_command("paste", &json!({ "text": entry.join("\n") }));
        } else {
            self.run_command("insert", &json!({ "characters": entry.join("\n") }));
        }
    }

    /// `toggle_bookmark`: adds the carets' lines as bookmarks, or removes
    /// the bookmarks on those lines when every caret line has one.
    fn toggle_bookmark(&mut self) {
        let mut marks = self.doc.plugin_regions_mapped(BOOKMARKS_KEY);
        let carets = self.carets();
        let buf = self.doc.view().buffer();
        let lines: Vec<usize> = carets.iter().map(|r| buf.line_of(r.b)).collect();
        let marked = |l: usize, m: &[Region]| m.iter().any(|r| buf.line_of(r.a) == l);
        if lines.iter().all(|&l| marked(l, &marks)) {
            marks.retain(|r| !lines.contains(&buf.line_of(r.a)));
        } else {
            for r in &carets {
                if !marked(buf.line_of(r.b), &marks) {
                    marks.push(Region::point(r.b));
                }
            }
            marks.sort_by_key(|r| r.a);
        }
        self.store_regions(
            BOOKMARKS_KEY,
            marks,
            "bookmark",
            rf::DRAW_NO_FILL | rf::DRAW_NO_OUTLINE | rf::PERSISTENT,
        );
    }

    /// `next_bookmark` / `prev_bookmark`: moves the caret to the next
    /// (previous) bookmark after (before) the last caret's line, wrapping.
    fn step_bookmark(&mut self, forward: bool) {
        let marks = self.doc.plugin_regions_mapped(BOOKMARKS_KEY);
        if marks.is_empty() {
            return;
        }
        let buf = self.doc.view().buffer();
        let line = self.carets().last().map_or(0, |r| buf.line_of(r.b));
        let target = if forward {
            marks
                .iter()
                .find(|r| buf.line_of(r.a) > line)
                .or(marks.first())
        } else {
            marks
                .iter()
                .rev()
                .find(|r| buf.line_of(r.a) < line)
                .or(marks.last())
        };
        if let Some(r) = target.copied() {
            self.set_regions_selected(vec![r]);
        }
    }
}

#[cfg(test)]
pub(super) fn reset_kill_ring() {
    with_kill_ring(|ring| *ring = KillRing::new());
}
