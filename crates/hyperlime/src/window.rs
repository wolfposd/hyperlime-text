//! The window model: which documents are open in which editor group, which
//! one is active, which tab is the transient preview, and the open folders.
//!
//! The model is pure: it knows documents only by [`DocId`]. The
//! [`Session`](crate::session::Session) owns the documents themselves.
//!
//! The window has one or more editor groups arranged by a [`Layout`]
//! (Sublime's `set_layout`). Operations that name no group act on the
//! *active* group. A document is open in at most one group at a time
//! (views are not cloned yet).

use std::path::PathBuf;

use serde_json::Value;

/// Identity of an open document (also its view id in the command registry).
pub type DocId = u64;

/// An editor group: a tab strip of documents.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Group {
    /// The tabs (sheets), left to right.
    pub sheets: Vec<DocId>,
    /// The selected tab.
    pub active: Option<DocId>,
    /// Tabs selected together with `active` (Sublime 4 multi-select:
    /// primary+click on a tab). Selecting a tab the plain way clears it.
    pub also: Vec<DocId>,
}

impl Group {
    /// The selected tabs, in tab order: the active one plus [`also`]
    /// (entries no longer in the group are ignored).
    ///
    /// [`also`]: Group::also
    pub fn selected(&self) -> Vec<DocId> {
        self.sheets
            .iter()
            .copied()
            .filter(|&s| self.active == Some(s) || self.also.contains(&s))
            .collect()
    }
}

/// A grid layout of editor groups, in Sublime's `set_layout` shape: `cols`
/// and `rows` are ascending fractions of the editor area (first 0, last 1)
/// and each cell `[x1, y1, x2, y2]` is one group spanning the grid lines
/// `cols[x1]..cols[x2]` by `rows[y1]..rows[y2]`.
#[derive(Clone, Debug, PartialEq)]
pub struct Layout {
    /// Column boundaries.
    pub cols: Vec<f32>,
    /// Row boundaries.
    pub rows: Vec<f32>,
    /// One `[x1, y1, x2, y2]` (indices into `cols` / `rows`) per group.
    pub cells: Vec<[usize; 4]>,
}

/// Smallest a column or row may get when a splitter is dragged (fraction).
pub const MIN_CELL: f32 = 0.05;

impl Layout {
    /// One group filling the area.
    pub fn single() -> Layout {
        Layout {
            cols: vec![0.0, 1.0],
            rows: vec![0.0, 1.0],
            cells: vec![[0, 0, 1, 1]],
        }
    }

    /// Parses the `set_layout` arguments and checks them: at least two
    /// ascending lines each in `0..=1` (rescaled so they start at 0 and end
    /// at 1), at least one cell, every cell inside the grid and non-empty,
    /// and no two cells overlapping.
    pub fn from_json(args: &Value) -> Result<Layout, String> {
        fn floats(v: Option<&Value>, what: &str) -> Result<Vec<f32>, String> {
            let a = v
                .and_then(Value::as_array)
                .ok_or_else(|| format!("set_layout needs \"{what}\""))?;
            let f: Option<Vec<f32>> = a.iter().map(|x| x.as_f64().map(|x| x as f32)).collect();
            let mut f = f.ok_or_else(|| format!("\"{what}\" must be numbers"))?;
            if f.len() < 2 {
                return Err(format!("\"{what}\" needs at least two values"));
            }
            if f.windows(2).any(|w| w[1] <= w[0]) {
                return Err(format!("\"{what}\" must be strictly ascending"));
            }
            let (lo, hi) = (f[0], f[f.len() - 1]);
            if lo < 0.0 || hi > 1.0 + 1e-4 {
                return Err(format!("\"{what}\" must lie in 0..1"));
            }
            for v in &mut f {
                *v = (*v - lo) / (hi - lo);
            }
            Ok(f)
        }
        let cols = floats(args.get("cols"), "cols")?;
        let rows = floats(args.get("rows"), "rows")?;
        let cells_v = args
            .get("cells")
            .and_then(Value::as_array)
            .ok_or("set_layout needs \"cells\"")?;
        let mut cells = Vec::new();
        for c in cells_v {
            let n: Option<Vec<usize>> = c
                .as_array()
                .filter(|a| a.len() == 4)
                .and_then(|a| a.iter().map(|x| x.as_u64().map(|x| x as usize)).collect());
            let n = n.ok_or("each cell is [x1, y1, x2, y2]")?;
            let cell = [n[0], n[1], n[2], n[3]];
            if cell[0] >= cell[2]
                || cell[1] >= cell[3]
                || cell[2] >= cols.len()
                || cell[3] >= rows.len()
            {
                return Err(format!("cell {c} does not fit the grid"));
            }
            cells.push(cell);
        }
        if cells.is_empty() {
            return Err("set_layout needs at least one cell".into());
        }
        for (i, a) in cells.iter().enumerate() {
            for b in &cells[i + 1..] {
                if a[0] < b[2] && b[0] < a[2] && a[1] < b[3] && b[1] < a[3] {
                    return Err("cells overlap".into());
                }
            }
        }
        Ok(Layout { cols, rows, cells })
    }

    /// Number of groups.
    pub fn len(&self) -> usize {
        self.cells.len()
    }

    /// Always false: a layout has at least one group.
    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        self.cells.is_empty()
    }

    /// Group `i` as fractions `(x0, y0, x1, y1)` of the editor area.
    pub fn rect(&self, i: usize) -> Option<(f32, f32, f32, f32)> {
        let [x1, y1, x2, y2] = *self.cells.get(i)?;
        Some((self.cols[x1], self.rows[y1], self.cols[x2], self.rows[y2]))
    }

    /// The splitter near the fractional point `(u, v)` (`tol_u`, `tol_v`
    /// are the pick distance in fractions): `(vertical, line index)`. A
    /// vertical splitter is a column boundary; it is only offered where a
    /// cell ends or starts at it.
    pub fn splitter_at(&self, u: f32, v: f32, tol_u: f32, tol_v: f32) -> Option<(bool, usize)> {
        for j in 1..self.cols.len() - 1 {
            if (u - self.cols[j]).abs() <= tol_u
                && self.cells.iter().any(|c| {
                    (c[2] == j || c[0] == j) && v >= self.rows[c[1]] && v <= self.rows[c[3]]
                })
            {
                return Some((true, j));
            }
        }
        for j in 1..self.rows.len() - 1 {
            if (v - self.rows[j]).abs() <= tol_v
                && self.cells.iter().any(|c| {
                    (c[3] == j || c[1] == j) && u >= self.cols[c[0]] && u <= self.cols[c[2]]
                })
            {
                return Some((false, j));
            }
        }
        None
    }

    /// Moves boundary `index` of the columns (`vertical`) or rows to the
    /// fraction `to`, keeping [`MIN_CELL`] to its neighbours.
    pub fn drag_splitter(&mut self, vertical: bool, index: usize, to: f32) {
        let lines = if vertical {
            &mut self.cols
        } else {
            &mut self.rows
        };
        if index == 0 || index + 1 >= lines.len() {
            return;
        }
        let lo = lines[index - 1] + MIN_CELL;
        let hi = lines[index + 1] - MIN_CELL;
        if lo <= hi {
            lines[index] = to.clamp(lo, hi);
        }
    }
}

impl Default for Layout {
    fn default() -> Self {
        Layout::single()
    }
}

/// The window model. See the [module docs](self).
#[derive(Clone, Debug)]
pub struct Window {
    /// The editor groups, one per cell of [`layout`](Self::layout).
    pub groups: Vec<Group>,
    /// How the groups are arranged.
    pub layout: Layout,
    /// Index of the group with keyboard focus.
    pub active_group: usize,
    /// Open folders shown in the sidebar.
    pub folders: Vec<PathBuf>,
    /// Whether the sidebar is shown. Off for a window without folders,
    /// on once a folder is added; `toggle_side_bar` flips it.
    pub sidebar_visible: bool,
    /// `toggle_minimap` state; `None` follows the `show_minimap` setting.
    pub minimap: Option<bool>,
    /// The status bar is shown (`toggle_status_bar`, `show_status_bar`).
    pub status_bar_visible: bool,
    /// The tab bars are shown (`toggle_tabs`, `show_tabs`).
    pub tabs_visible: bool,
    /// The menu is shown (`toggle_menu`). Only recorded: the native menu bar
    /// cannot be hidden.
    pub menu_visible: bool,
    /// While distraction free mode is on: the sidebar and minimap state to
    /// restore when it ends (`toggle_distraction_free`).
    pub distraction_free: Option<(bool, Option<bool>)>,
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
            layout: Layout::single(),
            active_group: 0,
            folders: Vec::new(),
            sidebar_visible: false,
            minimap: None,
            status_bar_visible: true,
            tabs_visible: true,
            menu_visible: true,
            distraction_free: None,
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

    /// Open `id` as a permanent tab in group `group` (the active one if
    /// `None`) at position `at` (clamped; right of the group's selected tab
    /// if `None`), select it and focus that group.
    pub fn add_sheet_to(&mut self, id: DocId, group: Option<usize>, at: Option<usize>) {
        if let Some(g) = group.filter(|&g| g < self.groups.len()) {
            self.active_group = g;
        }
        match at {
            None => self.add_sheet(id, false),
            Some(at) => {
                let g = self.group_mut();
                let at = at.min(g.sheets.len());
                g.sheets.insert(at, id);
                g.active = Some(id);
            }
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
        self.groups[gi].also.clear();
        true
    }

    /// Primary+click on a tab: adds `id` to its group's selection (and makes
    /// it the active tab), or removes it when it is selected along with
    /// others (the last remaining selected tab becomes active). Returns the
    /// tab to activate, or `None` when `id` is not open or is the only
    /// selected tab.
    pub fn toggle_selected(&mut self, id: DocId) -> Option<DocId> {
        let gi = self.group_of(id)?;
        let mut sel = self.groups[gi].selected();
        let active = if sel.contains(&id) {
            if sel.len() == 1 {
                return None;
            }
            sel.retain(|&s| s != id);
            match self.groups[gi].active {
                Some(a) if a != id => a,
                _ => *sel.last()?,
            }
        } else {
            sel.push(id);
            id
        };
        self.active_group = gi;
        let g = &mut self.groups[gi];
        g.active = Some(active);
        g.also = sel.into_iter().filter(|&s| s != active).collect();
        Some(active)
    }

    /// `Window.select_sheets`: each group with listed tabs selects exactly
    /// those (the last listed one active); other groups keep their active
    /// tab only. Returns the tab to activate (the last open one listed).
    pub fn select_sheets(&mut self, ids: &[DocId]) -> Option<DocId> {
        let ids: Vec<DocId> = ids.iter().copied().filter(|&d| self.contains(d)).collect();
        let last = *ids.last()?;
        for gi in 0..self.groups.len() {
            let mine: Vec<DocId> = ids
                .iter()
                .copied()
                .filter(|d| self.groups[gi].sheets.contains(d))
                .collect();
            let g = &mut self.groups[gi];
            if let Some(&a) = mine.last() {
                g.active = Some(a);
                g.also = mine.into_iter().filter(|&d| d != a).collect();
            } else {
                g.also.clear();
            }
        }
        self.active_group = self.group_of(last)?;
        Some(last)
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
                g.also.retain(|&s| s != id);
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

    /// Arranges the groups as `layout`. Groups that no longer exist give
    /// their tabs to the last remaining group (appended in group order);
    /// new groups start empty. The active group stays if it still exists,
    /// else it becomes the last one.
    pub fn set_layout(&mut self, layout: Layout) {
        let n = layout.len().max(1);
        if self.groups.len() > n {
            let removed: Vec<Group> = self.groups.drain(n..).collect();
            let last = &mut self.groups[n - 1];
            for g in removed {
                for id in g.sheets {
                    last.sheets.push(id);
                }
                if last.active.is_none() {
                    last.active = g.active;
                }
            }
        }
        while self.groups.len() < n {
            self.groups.push(Group::default());
        }
        self.active_group = self.active_group.min(n - 1);
        self.layout = layout;
    }

    /// Gives keyboard focus to group `index` (no-op if it does not exist).
    /// Returns its selected tab.
    pub fn focus_group(&mut self, index: usize) -> Option<Option<DocId>> {
        let g = self.groups.get(index)?;
        let active = g.active;
        self.active_group = index;
        Some(active)
    }

    /// The group that holds `id`.
    pub fn group_of(&self, id: DocId) -> Option<usize> {
        self.groups.iter().position(|g| g.sheets.contains(&id))
    }

    /// Moves tab `id` to group `index` (right of its selected tab), selects
    /// it there and focuses that group. The group it leaves selects a
    /// neighbour. False if `id` is not open or `index` does not exist.
    pub fn move_to_group(&mut self, id: DocId, index: usize) -> bool {
        self.move_sheet_to_group(id, index, None)
    }

    /// Like [`move_to_group`](Self::move_to_group) but inserting at position
    /// `at` of the target group (clamped; within the same group this
    /// reorders). `None` puts it right of the target's selected tab.
    pub fn move_sheet_to_group(&mut self, id: DocId, index: usize, at: Option<usize>) -> bool {
        let Some(from) = self.group_of(id) else {
            return false;
        };
        if index >= self.groups.len() {
            return false;
        }
        if from == index {
            if let Some(at) = at {
                self.move_sheet(id, at);
            }
        } else {
            let g = &mut self.groups[from];
            let i = g.sheets.iter().position(|&s| s == id).unwrap_or(0);
            g.sheets.remove(i);
            if g.active == Some(id) {
                g.active = g
                    .sheets
                    .get(i)
                    .or_else(|| i.checked_sub(1).and_then(|j| g.sheets.get(j)))
                    .copied();
            }
            let to = &mut self.groups[index];
            let at = at.map_or_else(
                || {
                    to.active
                        .and_then(|a| to.sheets.iter().position(|&s| s == a))
                        .map_or(to.sheets.len(), |i| i + 1)
                },
                |a| a.min(to.sheets.len()),
            );
            to.sheets.insert(at, id);
        }
        self.groups[index].active = Some(id);
        self.active_group = index;
        true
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
    fn primary_click_multi_selects_and_focus_clears_it() {
        let mut w = Window::new();
        let ids: Vec<_> = (0..4).map(|_| w.alloc_id()).collect();
        for &i in &ids {
            w.add_sheet(i, false);
        }
        w.focus(ids[0]);
        assert_eq!(w.toggle_selected(ids[2]), Some(ids[2]));
        assert_eq!(w.toggle_selected(ids[1]), Some(ids[1]));
        assert_eq!(w.group().selected(), [ids[0], ids[1], ids[2]], "tab order");
        assert_eq!(w.active(), Some(ids[1]));
        // Removing the active one hands activity to another selected tab.
        assert_eq!(w.toggle_selected(ids[1]), Some(ids[2]));
        assert_eq!(w.group().selected(), [ids[0], ids[2]]);
        // Closing a selected tab drops it from the selection.
        w.close(ids[0]);
        assert_eq!(w.group().selected(), [ids[2]]);
        // The only selected tab stays selected.
        assert_eq!(w.toggle_selected(ids[2]), None);
        w.toggle_selected(ids[3]);
        assert_eq!(w.group().selected().len(), 2);
        w.focus(ids[3]);
        assert_eq!(w.group().selected(), [ids[3]], "plain select clears");
        assert_eq!(w.toggle_selected(99), None);
    }

    #[test]
    fn select_sheets_sets_each_groups_selection() {
        let mut w = Window::new();
        let ids: Vec<_> = (0..3).map(|_| w.alloc_id()).collect();
        for &i in &ids {
            w.add_sheet(i, false);
        }
        assert_eq!(w.select_sheets(&[ids[2], ids[0], 77]), Some(ids[0]));
        assert_eq!(w.group().selected(), [ids[0], ids[2]]);
        assert_eq!(w.active(), Some(ids[0]));
        assert_eq!(w.select_sheets(&[ids[1]]), Some(ids[1]));
        assert_eq!(w.group().selected(), [ids[1]]);
        assert_eq!(w.select_sheets(&[]), None);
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

    fn two_cols() -> Layout {
        Layout::from_json(&serde_json::json!({
            "cols": [0.0, 0.5, 1.0], "rows": [0.0, 1.0],
            "cells": [[0, 0, 1, 1], [1, 0, 2, 1]]
        }))
        .unwrap()
    }

    #[test]
    fn layout_parsing_and_geometry() {
        let l = two_cols();
        assert_eq!(l.len(), 2);
        assert_eq!(l.rect(0), Some((0.0, 0.0, 0.5, 1.0)));
        assert_eq!(l.rect(1), Some((0.5, 0.0, 1.0, 1.0)));
        assert_eq!(l.rect(2), None);
        let grid = Layout::from_json(&serde_json::json!({
            "cols": [0.0, 0.5, 1.0], "rows": [0.0, 0.5, 1.0],
            "cells": [[0,0,1,1],[1,0,2,1],[0,1,1,2],[1,1,2,2]]
        }))
        .unwrap();
        assert_eq!(grid.rect(3), Some((0.5, 0.5, 1.0, 1.0)));
        // A cell may span several grid cells.
        let span = Layout::from_json(&serde_json::json!({
            "cols": [0.0, 0.5, 1.0], "rows": [0.0, 0.5, 1.0],
            "cells": [[0,0,2,1],[0,1,1,2],[1,1,2,2]]
        }))
        .unwrap();
        assert_eq!(span.rect(0), Some((0.0, 0.0, 1.0, 0.5)));
        // Fractions are rescaled to 0..1.
        let odd = Layout::from_json(&serde_json::json!({
            "cols": [0.0, 0.33, 0.66], "rows": [0.0, 1.0], "cells": [[0,0,1,1],[1,0,2,1]]
        }))
        .unwrap();
        assert!((odd.cols[2] - 1.0).abs() < 1e-6);
    }

    #[test]
    fn layout_rejects_bad_input() {
        let bad = |v: Value| Layout::from_json(&v).is_err();
        assert!(bad(serde_json::json!({})));
        assert!(bad(
            serde_json::json!({"cols": [0.0], "rows": [0.0, 1.0], "cells": [[0,0,1,1]]})
        ));
        assert!(bad(
            serde_json::json!({"cols": [0.0, 0.0, 1.0], "rows": [0.0, 1.0], "cells": [[0,0,1,1]]})
        ));
        assert!(bad(
            serde_json::json!({"cols": [0.0, 1.0], "rows": [0.0, 1.0], "cells": [[0,0,2,1]]})
        ));
        assert!(bad(
            serde_json::json!({"cols": [0.0, 1.0], "rows": [0.0, 1.0], "cells": [[0,0,0,1]]})
        ));
        assert!(bad(
            serde_json::json!({"cols": [0.0, 1.0], "rows": [0.0, 1.0], "cells": []})
        ));
        assert!(bad(
            serde_json::json!({"cols": [0.0, 0.5, 1.0], "rows": [0.0, 1.0], "cells": [[0,0,2,1],[1,0,2,1]]})
        ));
    }

    #[test]
    fn splitters_pick_and_drag() {
        let mut l = two_cols();
        assert_eq!(l.splitter_at(0.505, 0.5, 0.01, 0.01), Some((true, 1)));
        assert_eq!(l.splitter_at(0.3, 0.5, 0.01, 0.01), None);
        l.drag_splitter(true, 1, 0.7);
        assert_eq!(l.rect(0), Some((0.0, 0.0, 0.7, 1.0)));
        l.drag_splitter(true, 1, 5.0);
        assert!((l.cols[1] - (1.0 - MIN_CELL)).abs() < 1e-6);
        l.drag_splitter(true, 0, 0.5); // the outer edge stays
        assert_eq!(l.cols[0], 0.0);
    }

    #[test]
    fn set_layout_merges_tabs_into_the_last_group() {
        let mut w = Window::new();
        let ids: Vec<_> = (0..4).map(|_| w.alloc_id()).collect();
        w.add_sheet(ids[0], false);
        w.add_sheet(ids[1], false);
        w.set_layout(two_cols());
        assert_eq!(w.groups.len(), 2);
        assert!(w.groups[1].sheets.is_empty());
        // Move ids[1] to group 1, then add a tab there.
        assert!(w.move_to_group(ids[1], 1));
        w.add_sheet(ids[2], false);
        assert_eq!(w.active_group, 1);
        assert_eq!(w.groups[0].sheets, [ids[0]]);
        assert_eq!(w.groups[1].sheets, [ids[1], ids[2]]);
        // Back to one group: the tabs of group 1 follow group 0's.
        w.set_layout(Layout::single());
        assert_eq!(w.groups.len(), 1);
        assert_eq!(w.groups[0].sheets, [ids[0], ids[1], ids[2]]);
        assert_eq!(w.active_group, 0);
        assert_eq!(w.groups[0].active, Some(ids[0]));
    }

    #[test]
    fn focus_and_move_between_groups() {
        let mut w = Window::new();
        let (a, b) = (w.alloc_id(), w.alloc_id());
        w.add_sheet(a, false);
        w.add_sheet(b, false);
        w.set_layout(two_cols());
        assert_eq!(w.focus_group(1), Some(None));
        assert_eq!(w.active_group, 1);
        assert_eq!(w.focus_group(5), None);
        assert!(w.move_to_group(b, 1));
        assert_eq!((w.group_of(a), w.group_of(b)), (Some(0), Some(1)));
        assert_eq!(
            w.groups[0].active,
            Some(a),
            "the source selects a neighbour"
        );
        assert!(!w.move_to_group(b, 9));
        assert!(!w.move_to_group(99, 0));
        assert!(w.move_to_group(b, 1));
        assert_eq!(w.groups[1].sheets, [b]);
        // focus() on a tab of another group moves the focus there.
        assert!(w.focus(a));
        assert_eq!(w.active_group, 0);
    }
}
