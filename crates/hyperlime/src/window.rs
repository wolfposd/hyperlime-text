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
    /// The tab that was selected before `active` (still open or not); the one
    /// a tab that leaves for another group hands the selection back to.
    pub previous: Option<DocId>,
}

impl Group {
    /// Selects `id`, remembering the tab it takes over from.
    fn select(&mut self, id: DocId) {
        if self.active != Some(id) {
            self.previous = self.active;
        }
        self.active = Some(id);
    }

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

    /// The layout with cell `i` split into two columns of equal width. The
    /// new cell is appended (it is group `len()`).
    pub fn split_cell(&self, i: usize) -> Option<Layout> {
        let [x1, y1, x2, y2] = *self.cells.get(i)?;
        let mid = (self.cols[x1] + self.cols[x2]) / 2.0;
        // The first grid line right of the middle, which the new line goes
        // before.
        let at = (x1 + 1..=x2).find(|&k| self.cols[k] > mid)?;
        let mut cols = self.cols.clone();
        cols.insert(at, mid);
        let shift = |k: usize| if k >= at { k + 1 } else { k };
        let mut cells: Vec<[usize; 4]> = self
            .cells
            .iter()
            .map(|c| [shift(c[0]), c[1], shift(c[2]), c[3]])
            .collect();
        cells[i] = [x1, y1, at, y2];
        cells.push([at, y1, x2 + 1, y2]);
        Some(Layout {
            cols,
            rows: self.rows.clone(),
            cells,
        })
    }

    /// The layout without cell `i`, its area given to a cell that shares a
    /// whole edge with it (left, right, above, then below), and that cell's
    /// number in the new layout. `None` for the only cell, or when no cell
    /// has such an edge.
    pub fn without_cell(&self, i: usize) -> Option<(Layout, usize)> {
        let [x1, y1, x2, y2] = *self.cells.get(i)?;
        let near = self.cells.iter().enumerate().find_map(|(j, c)| {
            if j == i {
                return None;
            }
            let same_rows = c[1] == y1 && c[3] == y2;
            let same_cols = c[0] == x1 && c[2] == x2;
            ((same_rows && (c[2] == x1 || c[0] == x2)) || (same_cols && (c[3] == y1 || c[1] == y2)))
                .then_some(j)
        });
        let j = near?;
        let c = self.cells[j];
        let merged = [c[0].min(x1), c[1].min(y1), c[2].max(x2), c[3].max(y2)];
        let mut cells = self.cells.clone();
        cells[j] = merged;
        cells.remove(i);
        let into = if j > i { j - 1 } else { j };
        Some((
            Layout {
                cols: self.cols.clone(),
                rows: self.rows.clone(),
                cells,
            }
            .pruned(),
            into,
        ))
    }

    /// Drops the inner grid lines no cell starts or ends at.
    fn pruned(mut self) -> Layout {
        fn prune(lines: &mut Vec<f32>, cells: &mut [[usize; 4]], lo: usize, hi: usize) {
            let mut k = lines.len() - 2;
            while k >= 1 {
                if !cells.iter().any(|c| c[lo] == k || c[hi] == k) {
                    lines.remove(k);
                    for c in cells.iter_mut() {
                        for e in [lo, hi] {
                            if c[e] > k {
                                c[e] -= 1;
                            }
                        }
                    }
                }
                k -= 1;
            }
        }
        prune(&mut self.cols, &mut self.cells, 0, 2);
        prune(&mut self.rows, &mut self.cells, 1, 3);
        self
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

/// What a right panel tab shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanelKind {
    /// A tree (the Outline, a plugin's item list).
    Tree,
    /// Rendered HTML (a plugin's page or a transcript).
    Html,
    /// A transcript with an input box below it (an LLM agent).
    Chat,
}

impl PanelKind {
    /// The kind named `name` in the plugin protocol (`"tree"`, `"html"`,
    /// `"chat"`).
    pub fn from_name(name: &str) -> Option<PanelKind> {
        Some(match name {
            "tree" => PanelKind::Tree,
            "html" => PanelKind::Html,
            "chat" => PanelKind::Chat,
            _ => return None,
        })
    }

    /// The protocol name of the kind (see [`from_name`](Self::from_name)).
    pub fn name(self) -> &'static str {
        match self {
            PanelKind::Tree => "tree",
            PanelKind::Html => "html",
            PanelKind::Chat => "chat",
        }
    }
}

/// Who owns a right panel tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanelSource {
    /// Built into the editor (the Outline).
    Builtin,
    /// Created by the plugin host with this index. Plugin tabs are not saved
    /// in the workspace, and go away when that host restarts.
    Plugin(usize),
}

/// The callback tokens a plugin panel gave (see the Phase 3 protocol).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PanelTokens {
    /// `select_token`: a tree row was selected or opened.
    pub select: Option<u64>,
    /// `navigate_token`: a link in an html or chat page was clicked.
    pub navigate: Option<u64>,
    /// `submit_token`: the chat input was submitted.
    pub submit: Option<u64>,
    /// `close_token`: the user closed the tab.
    pub close: Option<u64>,
    /// `trigger_token`: one of the `triggers` characters was typed into the
    /// chat input (the plugin opens a completion list, say).
    pub trigger: Option<u64>,
    /// The ASCII characters that fire `trigger`, as a bit per code point.
    pub triggers: u128,
}

impl PanelTokens {
    /// The bits of the ASCII characters of `chars` (others are ignored), for
    /// [`triggers`](Self::triggers).
    pub fn trigger_bits(chars: &str) -> u128 {
        chars
            .chars()
            .filter(char::is_ascii)
            .fold(0, |bits, c| bits | 1u128 << c as u32)
    }

    /// The trigger token, when `text` is one of the trigger characters.
    pub fn trigger_for(&self, text: &str) -> Option<u64> {
        let mut it = text.chars();
        match (it.next(), it.next()) {
            (Some(c), None) if c.is_ascii() && self.triggers & (1u128 << c as u32) != 0 => {
                self.trigger
            }
            _ => None,
        }
    }
}

/// One tab of the right panel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PanelTab {
    /// Stable identity, the name `show_right_panel` uses.
    pub id: String,
    /// The title drawn in the tab strip.
    pub title: String,
    /// What the tab shows.
    pub kind: PanelKind,
    /// Built in or owned by a plugin host.
    pub source: PanelSource,
    /// The plugin's callback tokens (none for built-in tabs).
    pub tokens: PanelTokens,
}

/// The id of the built-in Outline tab.
pub const OUTLINE_PANEL: &str = "outline";

/// The right panel: a tab strip and the content of the selected tab, on the
/// right edge of the window. One per window.
#[derive(Clone, Debug, PartialEq)]
pub struct RightPanel {
    /// The panel is on screen (`toggle_right_panel`, `show_right_panel`).
    pub visible: bool,
    /// The width in logical pixels (the user may drag it).
    pub width: f32,
    /// The tabs, left to right: the built-in ones first, then plugin tabs
    /// in the order they were created.
    pub tabs: Vec<PanelTab>,
    /// The selected tab's id. When it names no tab the first tab is shown.
    pub active: Option<String>,
}

impl Default for RightPanel {
    /// Hidden, [`RIGHT_PANEL_WIDTH`](crate::shell::RIGHT_PANEL_WIDTH) wide,
    /// with the built-in placeholder `outline` tab selected.
    fn default() -> Self {
        Self {
            visible: false,
            width: crate::shell::RIGHT_PANEL_WIDTH,
            tabs: vec![PanelTab {
                id: OUTLINE_PANEL.into(),
                title: "Outline".into(),
                kind: PanelKind::Tree,
                source: PanelSource::Builtin,
                tokens: PanelTokens::default(),
            }],
            active: Some(OUTLINE_PANEL.into()),
        }
    }
}

impl RightPanel {
    /// Shows the panel or hides it.
    pub fn toggle(&mut self) {
        self.visible = !self.visible;
    }

    /// Shows the tab `id` (selecting it) and the panel. False, and nothing
    /// changes, when there is no such tab.
    pub fn show(&mut self, id: &str) -> bool {
        if !self.tabs.iter().any(|t| t.id == id) {
            return false;
        }
        self.active = Some(id.to_owned());
        self.visible = true;
        true
    }

    /// The tab `id`, if there is one.
    pub fn tab(&self, id: &str) -> Option<&PanelTab> {
        self.tabs.iter().find(|t| t.id == id)
    }

    /// Adds a plugin tab (after the others, not selected) or, when a plugin
    /// tab `id` exists already, updates its title, kind and tokens. Errors:
    /// a built-in id, a kind change, or a tab of another plugin host.
    pub fn add_plugin_tab(
        &mut self,
        host: usize,
        id: &str,
        title: &str,
        kind: PanelKind,
        tokens: PanelTokens,
    ) -> Result<(), String> {
        match self.tab(id).map(|t| (t.source, t.kind)) {
            Some((PanelSource::Builtin, _)) => Err(format!("side panel \"{id}\" is built in")),
            Some((PanelSource::Plugin(owner), _)) if owner != host => {
                Err(format!("side panel \"{id}\" belongs to another plugin"))
            }
            Some((_, old)) if old != kind => Err(format!(
                "side panel \"{id}\" is a {}, not a {}",
                old.name(),
                kind.name()
            )),
            Some(_) => {
                let t = self.tabs.iter_mut().find(|t| t.id == id).expect("found");
                t.title = title.to_owned();
                t.tokens = tokens;
                Ok(())
            }
            None => {
                self.tabs.push(PanelTab {
                    id: id.to_owned(),
                    title: title.to_owned(),
                    kind,
                    source: PanelSource::Plugin(host),
                    tokens,
                });
                Ok(())
            }
        }
    }

    /// Removes the plugin tab `id` (built-in tabs stay). Returns the removed
    /// tab. When it was selected, the Outline is selected instead.
    pub fn remove_plugin_tab(&mut self, id: &str) -> Option<PanelTab> {
        let i = self
            .tabs
            .iter()
            .position(|t| t.id == id && t.source != PanelSource::Builtin)?;
        let tab = self.tabs.remove(i);
        if self.active.as_deref() == Some(id) {
            self.active = Some(OUTLINE_PANEL.into());
        }
        Some(tab)
    }

    /// Removes every tab of plugin host `host`; returns their ids.
    pub fn remove_host_tabs(&mut self, host: usize) -> Vec<String> {
        let ids: Vec<String> = self
            .tabs
            .iter()
            .filter(|t| t.source == PanelSource::Plugin(host))
            .map(|t| t.id.clone())
            .collect();
        for id in &ids {
            self.remove_plugin_tab(id);
        }
        ids
    }

    /// The selected tab's id as saved in the workspace: plugin tabs are not
    /// saved, so a plugin tab selected now saves as none (the Outline).
    pub fn saved_active(&self) -> Option<String> {
        let a = self.active.as_deref()?;
        self.tab(a)
            .is_some_and(|t| t.source == PanelSource::Builtin)
            .then(|| a.to_owned())
    }

    /// The index of the selected tab (the first one when none matches).
    pub fn active_index(&self) -> usize {
        self.active
            .as_deref()
            .and_then(|a| self.tabs.iter().position(|t| t.id == a))
            .unwrap_or(0)
    }

    /// Selects the tab after the selected one, wrapping around.
    pub fn next_tab(&mut self) {
        self.step(1);
    }

    /// Selects the tab before the selected one, wrapping around.
    pub fn prev_tab(&mut self) {
        self.step(-1);
    }

    /// Selects the tab `delta` places away from the selected one.
    fn step(&mut self, delta: isize) {
        let n = self.tabs.len() as isize;
        if n == 0 {
            return;
        }
        let i = (self.active_index() as isize + delta).rem_euclid(n) as usize;
        self.active = Some(self.tabs[i].id.clone());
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
    /// The sidebar's width in logical pixels (the user may drag it).
    pub sidebar_width: f32,
    /// `toggle_minimap` state; `None` follows the `show_minimap` setting.
    pub minimap: Option<bool>,
    /// The status bar is shown (`toggle_status_bar`, `show_status_bar`).
    pub status_bar_visible: bool,
    /// The tab bars are shown (`toggle_tabs`, `show_tabs`).
    pub tabs_visible: bool,
    /// The menu is shown (`toggle_menu`). Only recorded: the native menu bar
    /// cannot be hidden.
    pub menu_visible: bool,
    /// The right panel (`toggle_right_panel`, `show_right_panel`).
    pub right_panel: RightPanel,
    /// While distraction free mode is on: the sidebar, minimap and right
    /// panel state to restore when it ends (`toggle_distraction_free`).
    pub distraction_free: Option<(bool, Option<bool>, bool)>,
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
            sidebar_width: crate::shell::SIDEBAR_WIDTH,
            minimap: None,
            status_bar_visible: true,
            tabs_visible: true,
            menu_visible: true,
            right_panel: RightPanel::default(),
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
        g.select(id);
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
                g.select(id);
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
        self.groups[gi].select(id);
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

    /// Adds a group for the new last cell of `layout` (see
    /// [`Layout::split_cell`]) and focuses it. Returns its index.
    pub fn add_group(&mut self, layout: Layout) -> usize {
        self.layout = layout;
        self.groups.push(Group::default());
        self.active_group = self.groups.len() - 1;
        self.active_group
    }

    /// Removes group `g` after its tabs went to another group, applying the
    /// `layout` that no longer has its cell (see [`Layout::without_cell`]).
    /// `into` is the group that took over, numbered in the new layout.
    pub fn remove_group(&mut self, g: usize, layout: Layout, into: usize) {
        if g < self.groups.len() && self.groups.len() > 1 {
            self.groups.remove(g);
        }
        self.layout = layout;
        self.active_group = into.min(self.groups.len() - 1);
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
                // The tab selected before it (a new tab that is moved away
                // at once, as a preview pane is, leaves the view as it was).
                g.active = g
                    .previous
                    .filter(|p| g.sheets.contains(p))
                    .or_else(|| g.sheets.get(i).copied())
                    .or_else(|| i.checked_sub(1).and_then(|j| g.sheets.get(j)).copied());
                g.previous = None;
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
        self.groups[index].select(id);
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
    fn a_tab_moved_away_hands_the_selection_back_to_the_previous_one() {
        let mut w = Window::new();
        let (a, b, c) = (w.alloc_id(), w.alloc_id(), w.alloc_id());
        for id in [a, b, c] {
            w.add_sheet(id, false);
        }
        w.set_layout(two_cols());
        assert!(w.focus(b));
        // A new tab opens right of `b` and is moved to the other group (what
        // opening a preview pane does): `b` stays the selected tab, not `c`.
        let d = w.alloc_id();
        w.add_sheet(d, false);
        assert_eq!(w.sheets(), [a, b, d, c]);
        assert!(w.move_sheet_to_group(d, 1, Some(0)));
        assert_eq!(w.groups[0].active, Some(b));
        assert_eq!(w.groups[1].active, Some(d));
        // Without a previous tab, the neighbour is selected as before.
        let e = w.alloc_id();
        w.groups[1].sheets.push(e);
        w.groups[1].previous = None;
        assert!(w.move_sheet_to_group(d, 0, None));
        assert_eq!(w.groups[1].active, Some(e));
    }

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

    fn tab(id: &str) -> PanelTab {
        PanelTab {
            id: id.into(),
            title: id.into(),
            kind: PanelKind::Html,
            source: PanelSource::Plugin(0),
            tokens: PanelTokens::default(),
        }
    }

    #[test]
    fn right_panel_is_hidden_by_default_with_the_outline_tab() {
        let p = RightPanel::default();
        assert!(!p.visible);
        assert_eq!(p.width, crate::shell::RIGHT_PANEL_WIDTH);
        assert_eq!(p.tabs.len(), 1);
        assert_eq!(p.tabs[0].id, "outline");
        assert_eq!(p.tabs[0].kind, PanelKind::Tree);
        assert_eq!(p.active.as_deref(), Some("outline"));
        assert_eq!(p.active_index(), 0);
        assert!(!Window::new().right_panel.visible);
    }

    #[test]
    fn right_panel_toggles_and_shows_known_tabs_only() {
        let mut p = RightPanel::default();
        p.toggle();
        assert!(p.visible);
        p.toggle();
        assert!(!p.visible);
        assert!(!p.show("nope"), "unknown tab");
        assert!(!p.visible);
        p.tabs.push(tab("agent"));
        assert!(p.show("agent"));
        assert!(p.visible);
        assert_eq!(p.active.as_deref(), Some("agent"));
        assert_eq!(p.active_index(), 1);
    }

    #[test]
    fn plugin_tabs_are_owned_updated_removed_and_not_saved() {
        let mut p = RightPanel::default();
        let tokens = PanelTokens {
            select: Some(3),
            ..PanelTokens::default()
        };
        p.add_plugin_tab(1, "a", "A", PanelKind::Tree, tokens)
            .unwrap();
        assert_eq!(p.tabs[1].source, PanelSource::Plugin(1));
        // Again: the title and tokens update; another host, a kind change and
        // the built-in id are errors.
        p.add_plugin_tab(1, "a", "A2", PanelKind::Tree, PanelTokens::default())
            .unwrap();
        assert_eq!(p.tab("a").unwrap().title, "A2");
        assert!(
            p.add_plugin_tab(2, "a", "A", PanelKind::Tree, tokens)
                .is_err()
        );
        assert!(
            p.add_plugin_tab(1, "a", "A", PanelKind::Html, tokens)
                .is_err()
        );
        assert!(
            p.add_plugin_tab(1, OUTLINE_PANEL, "x", PanelKind::Tree, tokens)
                .is_err()
        );
        // A plugin tab selected saves as the Outline (none), not as itself.
        p.show("a");
        assert_eq!(p.saved_active(), None);
        p.active = Some(OUTLINE_PANEL.into());
        assert_eq!(p.saved_active().as_deref(), Some(OUTLINE_PANEL));
        // Removing a host's tabs; a selected removed tab falls back to the Outline.
        p.show("a");
        assert_eq!(p.remove_host_tabs(1), vec!["a".to_owned()]);
        assert_eq!(p.tabs.len(), 1);
        assert_eq!(p.active.as_deref(), Some(OUTLINE_PANEL));
        assert!(
            p.remove_plugin_tab(OUTLINE_PANEL).is_none(),
            "built-in tabs stay"
        );
    }

    #[test]
    fn right_panel_tabs_wrap_around() {
        let mut p = RightPanel::default();
        p.tabs.push(tab("b"));
        p.tabs.push(tab("c"));
        p.next_tab();
        assert_eq!(p.active.as_deref(), Some("b"));
        p.next_tab();
        p.next_tab();
        assert_eq!(p.active.as_deref(), Some("outline"), "wraps forwards");
        p.prev_tab();
        assert_eq!(p.active.as_deref(), Some("c"), "wraps backwards");
        // An active id that names no tab shows the first one.
        p.active = Some("gone".into());
        assert_eq!(p.active_index(), 0);
        p.next_tab();
        assert_eq!(p.active.as_deref(), Some("b"));
        assert!(!p.visible, "stepping does not show the panel");
    }

    #[test]
    fn splitting_a_cell_adds_a_column_and_a_group_at_the_end() {
        let one = Layout::single();
        let two = one.split_cell(0).unwrap();
        assert_eq!(two.cols, vec![0.0, 0.5, 1.0]);
        assert_eq!(two.cells, vec![[0, 0, 1, 1], [1, 0, 2, 1]]);
        // Splitting the left one again puts the new line inside it, and the
        // right cell keeps its area.
        let three = two.split_cell(0).unwrap();
        assert_eq!(three.cols, vec![0.0, 0.25, 0.5, 1.0]);
        assert_eq!(three.cells, vec![[0, 0, 1, 1], [2, 0, 3, 1], [1, 0, 2, 1]]);
        // A cell spanning the width of two others above it widens.
        let stacked = Layout::from_json(&serde_json::json!({
            "cols": [0.0, 0.5, 1.0], "rows": [0.0, 0.5, 1.0],
            "cells": [[0, 0, 1, 1], [1, 0, 2, 1], [0, 1, 2, 2]]
        }))
        .unwrap();
        let split = stacked.split_cell(0).unwrap();
        assert_eq!(split.cols, vec![0.0, 0.25, 0.5, 1.0]);
        assert_eq!(
            split.cells[2],
            [0, 1, 3, 2],
            "the bottom cell still spans it all"
        );
    }

    #[test]
    fn removing_a_cell_gives_its_area_to_the_neighbour() {
        let two = Layout::single().split_cell(0).unwrap();
        let (one, into) = two.without_cell(1).unwrap();
        assert_eq!((one, into), (Layout::single(), 0));
        let (one, into) = two.without_cell(0).unwrap();
        assert_eq!((one, into), (Layout::single(), 0));
        assert!(Layout::single().without_cell(0).is_none());
        // Three columns: the middle one goes to its left neighbour.
        let three = two.split_cell(0).unwrap(); // cells: left, right, middle-new
        let (l, into) = three.without_cell(2).unwrap();
        assert_eq!(l.cells.len(), 2);
        assert_eq!(into, 0);
        assert_eq!(l.cols, vec![0.0, 0.5, 1.0], "the unused line is dropped");
        // No cell shares a whole edge with a cell next to two smaller ones.
        let l_shape = Layout::from_json(&serde_json::json!({
            "cols": [0.0, 0.5, 1.0], "rows": [0.0, 0.5, 1.0],
            "cells": [[0, 0, 1, 2], [1, 0, 2, 1], [1, 1, 2, 2]]
        }))
        .unwrap();
        let (l, into) = l_shape.without_cell(1).unwrap();
        // The cell below took the area; the row line nobody uses is gone.
        assert_eq!(
            (l.cells.clone(), into),
            (vec![[0, 0, 1, 1], [1, 0, 2, 1]], 1)
        );
        assert_eq!(l.rows, vec![0.0, 1.0]);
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
