//! The window model: which documents are open in which editor group, which
//! one is active, which tab is the transient preview, and the open folders.
//!
//! The model is pure: it knows documents only by [`DocId`]. The
//! [`Session`](crate::session::Session) owns the documents themselves.
//!
//! Layouts with several groups arrive in a later wave; the struct is already
//! shaped for them (`groups: Vec<Group>`), but every operation here acts on
//! the *active* group, and there is exactly one for now.

use std::path::PathBuf;

/// Identity of an open document (also its view id in the command registry).
pub type DocId = u64;

/// An editor group: a tab strip of documents.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Group {
    /// The tabs (sheets), left to right.
    pub sheets: Vec<DocId>,
    /// The selected tab.
    pub active: Option<DocId>,
}

/// The window model. See the [module docs](self).
#[derive(Clone, Debug)]
pub struct Window {
    /// The editor groups (one for now).
    pub groups: Vec<Group>,
    /// Index of the group with keyboard focus.
    pub active_group: usize,
    /// Open folders shown in the sidebar.
    pub folders: Vec<PathBuf>,
    /// Whether the sidebar is shown. Off for a window without folders,
    /// on once a folder is added; `toggle_side_bar` flips it.
    pub sidebar_visible: bool,
    /// `toggle_minimap` state; `None` follows the `show_minimap` setting.
    pub minimap: Option<bool>,
    /// The transient (preview) tab: replaced by the next preview, made
    /// permanent by an edit or a double click.
    pub transient: Option<DocId>,
    next_id: DocId,
}

impl Default for Window {
    fn default() -> Self {
        Self::new()
    }
}

impl Window {
    /// A window with one empty group and no folders.
    pub fn new() -> Self {
        Self {
            groups: vec![Group::default()],
            active_group: 0,
            folders: Vec::new(),
            sidebar_visible: false,
            minimap: None,
            transient: None,
            next_id: 1,
        }
    }

    /// A fresh, never used document id.
    pub fn alloc_id(&mut self) -> DocId {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    /// The active group.
    pub fn group(&self) -> &Group {
        &self.groups[self.active_group]
    }

    fn group_mut(&mut self) -> &mut Group {
        &mut self.groups[self.active_group]
    }

    /// The active document.
    pub fn active(&self) -> Option<DocId> {
        self.group().active
    }

    /// The tabs of the active group.
    pub fn sheets(&self) -> &[DocId] {
        &self.group().sheets
    }

    /// True if `id` is open in any group.
    pub fn contains(&self, id: DocId) -> bool {
        self.groups.iter().any(|g| g.sheets.contains(&id))
    }

    /// Every open document, group by group.
    pub fn all_docs(&self) -> Vec<DocId> {
        self.groups
            .iter()
            .flat_map(|g| g.sheets.iter().copied())
            .collect()
    }

    /// Index of `id` in the active group.
    pub fn index_of(&self, id: DocId) -> Option<usize> {
        self.group().sheets.iter().position(|&s| s == id)
    }

    /// Open `id` as a new tab next to the active one and select it. A
    /// `transient` tab becomes the (only) preview.
    pub fn add_sheet(&mut self, id: DocId, transient: bool) {
        let at = self
            .group()
            .active
            .and_then(|a| self.index_of(a))
            .map_or(self.group().sheets.len(), |i| i + 1);
        let g = self.group_mut();
        g.sheets.insert(at, id);
        g.active = Some(id);
        if transient {
            self.transient = Some(id);
        }
    }

    /// Put `id` in the place of `old` (used to swap a preview for another).
    pub fn replace_sheet(&mut self, old: DocId, id: DocId, transient: bool) {
        for g in &mut self.groups {
            if let Some(i) = g.sheets.iter().position(|&s| s == old) {
                g.sheets[i] = id;
                if g.active == Some(old) {
                    g.active = Some(id);
                }
            }
        }
        if self.transient == Some(old) {
            self.transient = None;
        }
        if transient {
            self.transient = Some(id);
        }
    }

    /// Select `id`; false if it is not open.
    pub fn focus(&mut self, id: DocId) -> bool {
        let Some(gi) = self.groups.iter().position(|g| g.sheets.contains(&id)) else {
            return false;
        };
        self.active_group = gi;
        self.groups[gi].active = Some(id);
        true
    }

    /// Make the preview tab permanent (if `id` is it).
    pub fn make_permanent(&mut self, id: DocId) {
        if self.transient == Some(id) {
            self.transient = None;
        }
    }

    /// Remove `id` from its group. If it was selected, the right neighbour
    /// (else the left one) is selected; returns the new selection of that
    /// group.
    pub fn close(&mut self, id: DocId) -> Option<DocId> {
        if self.transient == Some(id) {
            self.transient = None;
        }
        for g in &mut self.groups {
            if let Some(i) = g.sheets.iter().position(|&s| s == id) {
                g.sheets.remove(i);
                if g.active == Some(id) {
                    g.active = g
                        .sheets
                        .get(i)
                        .or_else(|| i.checked_sub(1).and_then(|j| g.sheets.get(j)))
                        .copied();
                }
                return g.active;
            }
        }
        None
    }

    /// Move `id` to `index` within its group (clamped).
    pub fn move_sheet(&mut self, id: DocId, index: usize) -> bool {
        for g in &mut self.groups {
            if let Some(i) = g.sheets.iter().position(|&s| s == id) {
                let s = g.sheets.remove(i);
                g.sheets.insert(index.min(g.sheets.len()), s);
                return true;
            }
        }
        false
    }

    /// The tab after (or before) the selected one, wrapping.
    pub fn neighbour(&self, forward: bool) -> Option<DocId> {
        let sheets = self.sheets();
        let i = self.active().and_then(|a| self.index_of(a))?;
        let n = sheets.len();
        let j = if forward {
            (i + 1) % n
        } else {
            (i + n - 1) % n
        };
        sheets.get(j).copied()
    }

    /// The tab at `index` of the active group.
    pub fn at(&self, index: usize) -> Option<DocId> {
        self.sheets().get(index).copied()
    }

    /// Add an open folder (ignored if already open).
    pub fn add_folder(&mut self, path: PathBuf) {
        if !self.folders.contains(&path) {
            self.folders.push(path);
        }
    }

    /// True if the sidebar should be on screen. Like Sublime it can be shown
    /// without folders (it then lists only the open files).
    pub fn sidebar_shown(&self) -> bool {
        self.sidebar_visible
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_focus_close_neighbours() {
        let mut w = Window::new();
        let (a, b, c) = (w.alloc_id(), w.alloc_id(), w.alloc_id());
        w.add_sheet(a, false);
        w.add_sheet(b, false);
        w.add_sheet(c, false);
        assert_eq!(w.sheets(), [a, b, c]);
        assert_eq!(w.active(), Some(c));
        assert!(w.focus(a));
        // A new tab opens right of the active one.
        let d = w.alloc_id();
        w.add_sheet(d, false);
        assert_eq!(w.sheets(), [a, d, b, c]);
        // Closing the active tab selects the right neighbour, else the left.
        assert_eq!(w.close(d), Some(b));
        assert!(w.focus(c));
        assert_eq!(w.close(c), Some(b));
        assert_eq!(w.close(b), Some(a));
        assert_eq!(w.close(a), None);
        assert_eq!(w.active(), None);
        assert!(!w.focus(a));
    }

    #[test]
    fn next_prev_move() {
        let mut w = Window::new();
        let ids: Vec<_> = (0..3).map(|_| w.alloc_id()).collect();
        for &i in &ids {
            w.add_sheet(i, false);
        }
        w.focus(ids[0]);
        assert_eq!(w.neighbour(false), Some(ids[2]));
        assert_eq!(w.neighbour(true), Some(ids[1]));
        assert!(w.move_sheet(ids[0], 5));
        assert_eq!(w.sheets(), [ids[1], ids[2], ids[0]]);
        assert_eq!(w.at(1), Some(ids[2]));
        assert!(!w.move_sheet(99, 0));
    }

    #[test]
    fn transient_tab_is_single_and_closable() {
        let mut w = Window::new();
        let (a, b) = (w.alloc_id(), w.alloc_id());
        w.add_sheet(a, true);
        assert_eq!(w.transient, Some(a));
        w.replace_sheet(a, b, true);
        assert_eq!(
            (w.sheets(), w.transient, w.active()),
            (&[b][..], Some(b), Some(b))
        );
        w.make_permanent(b);
        assert_eq!(w.transient, None);
        w.replace_sheet(b, a, true);
        w.close(a);
        assert_eq!(w.transient, None);
    }

    #[test]
    fn sidebar_hidden_by_default_and_toggles_without_folders() {
        let mut w = Window::new();
        assert!(!w.sidebar_shown());
        w.sidebar_visible = true;
        assert!(w.sidebar_shown(), "shown without folders (open files only)");
        w.sidebar_visible = false;
        w.add_folder("/x".into());
        w.add_folder("/x".into());
        assert_eq!(w.folders.len(), 1);
    }
}
