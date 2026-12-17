//! Cloned views (`clone_file`): several tabs showing one text.
//!
//! Every tab is its own [`Document`](crate::document::Document) with its own
//! buffer, selection, folds, scroll and undo history. What makes tabs
//! *clones* is a group the session keeps in step: after any edit of one
//! member (a command, a plugin, undo, ...) the same edits are replayed on
//! the others, found through the buffers' change logs, so no edit path has
//! to know about clones. Each member's undo history records the replayed
//! edits like any other edit, so every history stays valid for its own
//! buffer. A save marks the whole group saved.
//!
//! The first member of a group is its *primary* view: the one a plugin sees
//! as the buffer's `primary_view()`, and the only one hot exit restores
//! (the others are views, the text is restored once).

use hl_text::Region;

use super::Session;
use crate::window::DocId;

/// Views that share a text.
#[derive(Debug)]
struct Group {
    docs: Vec<DocId>,
    /// Per member: its buffer's change count when it last matched the others.
    marks: Vec<u64>,
}

/// All clone groups of a window.
#[derive(Debug, Default)]
pub struct Clones {
    groups: Vec<Group>,
}

impl Clones {
    fn group_of(&self, id: DocId) -> Option<&Group> {
        self.groups.iter().find(|g| g.docs.contains(&id))
    }

    /// The other views of `id`'s text.
    pub fn others(&self, id: DocId) -> Vec<DocId> {
        self.group_of(id)
            .map(|g| g.docs.iter().copied().filter(|&d| d != id).collect())
            .unwrap_or_default()
    }

    /// Every view of `id`'s text, primary first (`[id]` for a lone view).
    pub fn views(&self, id: DocId) -> Vec<DocId> {
        self.group_of(id)
            .map_or_else(|| vec![id], |g| g.docs.clone())
    }

    /// The primary view of `id`'s text.
    pub fn primary(&self, id: DocId) -> DocId {
        self.group_of(id).map_or(id, |g| g.docs[0])
    }

    /// `id` closed: it leaves its group (a group of one dissolves).
    pub fn forget(&mut self, id: DocId) {
        for g in &mut self.groups {
            if let Some(i) = g.docs.iter().position(|&d| d == id) {
                g.docs.remove(i);
                g.marks.remove(i);
            }
        }
        self.groups.retain(|g| g.docs.len() > 1);
    }

    fn add(&mut self, of: DocId, id: DocId, of_mark: u64, mark: u64) {
        match self.groups.iter_mut().find(|g| g.docs.contains(&of)) {
            Some(g) => {
                g.docs.push(id);
                g.marks.push(mark);
            }
            None => self.groups.push(Group {
                docs: vec![of, id],
                marks: vec![of_mark, mark],
            }),
        }
    }
}

impl Session {
    /// The id plugins see as `view.buffer_id()`: the primary view's.
    pub fn buffer_id(&self, id: DocId) -> DocId {
        self.clones.primary(id)
    }

    /// Every view of `id`'s text, primary first.
    pub fn views_of_buffer(&self, id: DocId) -> Vec<DocId> {
        self.clones.views(id)
    }

    fn change_count_of(&self, id: DocId) -> Option<u64> {
        self.doc_ref(id).map(|d| d.view().buffer().change_count())
    }

    /// `clone_file`: opens another tab on the active tab's text.
    pub(super) fn clone_file(&mut self) {
        self.sync_clones();
        let of = self.active_id;
        let Some(doc) = self.doc.duplicate() else {
            self.messages.push("This tab cannot be cloned".into());
            return;
        };
        let scroll = self.scroll;
        let id = self.install_with(doc, false, false);
        let of_mark = self.change_count_of(of).unwrap_or(0);
        let mark = self.change_count_of(id).unwrap_or(0);
        self.clones.add(of, id, of_mark, mark);
        self.scroll = scroll;
    }

    /// Replays edits made to one view of a text on its other views.
    pub(super) fn sync_clones(&mut self) {
        for g in 0..self.clones.groups.len() {
            self.sync_group(g);
        }
    }

    fn sync_group(&mut self, g: usize) {
        let docs = self.clones.groups[g].docs.clone();
        let mut marks = self.clones.groups[g].marks.clone();
        let counts: Vec<u64> = docs
            .iter()
            .map(|&id| self.change_count_of(id).unwrap_or(0))
            .collect();
        let pending: Vec<usize> = (0..docs.len()).filter(|&i| counts[i] != marks[i]).collect();
        let Some(&src) = pending.first() else {
            return;
        };
        let Some(sdoc) = self.doc_ref(docs[src]) else {
            return;
        };
        let buf = sdoc.view().buffer();
        // Two views edited at once (or a buffer that was replaced as a
        // whole): the first one wins and the others take its text.
        let whole = pending.len() > 1 || counts[src] < marks[src];
        let edits: Vec<(Region, String)> = if whole {
            vec![(Region::new(0, usize::MAX), buf.text())]
        } else {
            buf.changes_since(marks[src])
                .iter()
                .zip(buf.inserted_since(marks[src]))
                .map(|(c, t)| (Region::new(c.pos, c.pos + c.removed), t.to_string()))
                .collect()
        };
        let clean = !sdoc.view().is_dirty();
        for (j, &id) in docs.iter().enumerate() {
            if j == src {
                continue;
            }
            let Some(d) = self.doc_mut(id) else {
                continue;
            };
            let v = d.view_mut();
            v.begin_edit("clone_sync");
            for (r, t) in &edits {
                v.edit_replace(*r, t);
            }
            v.end_edit();
            if clean {
                v.mark_saved();
            }
            d.sync_highlighter();
            marks[j] = d.view().buffer().change_count();
        }
        marks[src] = counts[src];
        self.clones.groups[g].marks = marks;
    }

    /// `id` was saved: its other views are saved too (same text, same file).
    pub(super) fn mark_clones_saved(&mut self, id: DocId) {
        let path = self
            .doc_ref(id)
            .and_then(|d| d.path().map(|p| p.to_path_buf()));
        for other in self.clones.others(id) {
            if let Some(d) = self.doc_mut(other) {
                if let Some(p) = &path
                    && d.path() != Some(p.as_path())
                {
                    d.set_path(p.clone());
                }
                d.view_mut().mark_saved();
            }
        }
    }

    /// True if another view still shows `id`'s text (closing `id` loses
    /// nothing).
    pub(super) fn has_other_view(&self, id: DocId) -> bool {
        !self.clones.others(id).is_empty()
    }
}
