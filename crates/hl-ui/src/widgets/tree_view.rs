//! [`TreeView`]: the sidebar folder tree (Sublime's `sidebar_tree`).
//!
//! The widget owns a tree of [`Entry`]s (project folders at the top level)
//! and paints only the rows that are visible, straight from a flattened list
//! of expanded entries, so a project with 100k files costs one node and a
//! screenful of draw commands.
//!
//! # Setup
//!
//! Give the node a fixed or `Fill` size and set [`LayoutStyle::clip`]:
//!
//! ```ignore
//! let tree = ui.add(sidebar, "sidebar_tree", LayoutStyle { clip: true, ..LayoutStyle::fill(Axis::Vertical) }, TreeView::new())?;
//! ui.widget_mut::<TreeView>(tree).unwrap().set_roots(vec![Entry::folder(1, "src")]);
//! ```
//!
//! # Style
//!
//! Colours come from the node's resolved [`ElementStyle`]: `fg` for labels,
//! and optional `extra` keys `selected_bg` / `hover_bg` (a `"#rrggbb[aa]"`
//! string or an `[r, g, b, a]` array). Without them they are derived from
//! `fg`. Other `extra` keys (logical px): `row_padding` (a number, or
//! `[h, v]`; vertical padding above and below the text, default 4) and
//! `indent` (per nesting level, default 12). Rows are as tall as the UI
//! font's text height plus the vertical padding, so the text height is taken
//! from the measure pass; before the first layout a `1.25 × font size`
//! estimate is used.
//!
//! # Actions
//!
//! - `open_file {"id", "path"?, "transient"?}`: single click on a file
//!   (`"transient": true`, a preview), double click or Enter (permanent).
//! - `load_folder {"id"}`: a folder whose children are not loaded was
//!   expanded; the app should call [`TreeView::set_children`].
//! - `context_menu {"id", "x", "y"}`: right click on an entry (physical px).

use std::cell::Cell;
use std::collections::{HashMap, HashSet};

use hl_style::Rgba;
use serde_json::{Value, json};

use crate::event::{Button as MouseButton, Event, Handled, KeyCode};
use crate::geom::{Point, Rect, Size};
use crate::paint::DrawCmd;
use crate::style::ElementStyle;
use crate::tree::{EventCx, MeasureCx, PaintCx, Widget};
use crate::widget_any;

/// Whether an entry is a folder or a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryKind {
    /// Can have children.
    Folder,
    /// A leaf.
    File,
}

/// An entry handed to the tree by the caller.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    /// Stable, caller-chosen identity.
    pub id: u64,
    /// Text shown in the row.
    pub label: String,
    /// Folder or file.
    pub kind: EntryKind,
    /// Optional filesystem path, forwarded in `open_file`.
    pub path: Option<String>,
    /// Theme attributes such as `dirty`, `transient`, `file_light`,
    /// `ignored`; git state as `vcs_modified`, `vcs_added`,
    /// `vcs_untracked`, `vcs_deleted`, `vcs_renamed`, `vcs_conflict` (a
    /// letter badge), `vcs_folder` (a dot: a change below) and
    /// `vcs_ignored` (dimmed, like `ignored`).
    pub attributes: Vec<String>,
    /// Optional icon class for the theme.
    pub icon_class: Option<String>,
    /// For folders: the children, or `None` if not loaded yet.
    pub children: Option<Vec<Entry>>,
}

/// The git badge of an entry: its `vcs_*` attribute and default colour.
fn vcs_badge(e: &Entry) -> Option<(&str, Rgba)> {
    let a = e.attributes.iter().find(|a| a.starts_with("vcs_"))?;
    let c = match a.as_str() {
        "vcs_modified" | "vcs_renamed" | "vcs_folder" => Rgba::rgb(0xd8, 0x9a, 0x3c),
        "vcs_added" | "vcs_untracked" => Rgba::rgb(0x6a, 0xb0, 0x5c),
        "vcs_deleted" | "vcs_conflict" => Rgba::rgb(0xd0, 0x55, 0x55),
        _ => return None,
    };
    Some((a.as_str(), c))
}

/// The badge letter of a `vcs_*` attribute.
fn vcs_letter(attr: &str) -> &'static str {
    match attr {
        "vcs_modified" => "M",
        "vcs_renamed" => "R",
        "vcs_added" => "A",
        "vcs_untracked" => "U",
        "vcs_deleted" => "D",
        "vcs_conflict" => "C",
        _ => "",
    }
}

impl Entry {
    fn new(id: u64, label: impl Into<String>, kind: EntryKind) -> Self {
        Self {
            id,
            label: label.into(),
            kind,
            path: None,
            attributes: Vec::new(),
            icon_class: None,
            children: None,
        }
    }

    /// A folder whose children are not loaded yet.
    pub fn folder(id: u64, label: impl Into<String>) -> Self {
        Self::new(id, label, EntryKind::Folder)
    }

    /// A file.
    pub fn file(id: u64, label: impl Into<String>) -> Self {
        Self::new(id, label, EntryKind::File)
    }

    /// Set the filesystem path.
    pub fn with_path(mut self, path: impl Into<String>) -> Self {
        self.path = Some(path.into());
        self
    }

    /// Add an attribute.
    pub fn with_attr(mut self, attr: impl Into<String>) -> Self {
        self.attributes.push(attr.into());
        self
    }

    /// Set the icon class.
    pub fn with_icon_class(mut self, class: impl Into<String>) -> Self {
        self.icon_class = Some(class.into());
        self
    }

    /// Mark the folder's children as loaded (possibly empty).
    pub fn with_children(mut self, children: Vec<Entry>) -> Self {
        self.children = Some(children);
        self
    }

    /// True if the entry has attribute `name`.
    pub fn has_attr(&self, name: &str) -> bool {
        self.attributes.iter().any(|a| a == name)
    }
}

/// An entry as stored in the tree (read-only view of the model).
#[derive(Clone, Debug, PartialEq)]
pub struct TreeNode {
    /// The entry data (its `children` field is always `None` here).
    pub entry: Entry,
    /// Parent entry; `None` for roots.
    pub parent: Option<u64>,
    /// Child ids in display order.
    pub children: Vec<u64>,
    /// For folders: whether the children have been supplied.
    pub loaded: bool,
}

/// Row geometry in physical pixels, cached from the measure/paint passes so
/// events can hit-test.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Metrics {
    row_h: f32,
    indent: f32,
    tri_w: f32,
    pad_x: f32,
}

impl Metrics {
    fn new(style: &ElementStyle, scale: f32, text_h: f32) -> Self {
        let pad_v = match style.extra.get("row_padding") {
            Some(Value::Array(a)) => a.get(1).or(a.first()).and_then(Value::as_f64),
            Some(v) => v.as_f64(),
            None => None,
        }
        .unwrap_or(4.0) as f32;
        let indent = style.extra_f32("indent").unwrap_or(12.0);
        Self {
            row_h: text_h + 2.0 * pad_v * scale,
            indent: indent * scale,
            tri_w: text_h,
            pad_x: 4.0 * scale,
        }
    }
}

fn extra_color(style: &ElementStyle, key: &str) -> Option<Rgba> {
    match style.extra.get(key)? {
        Value::String(s) => Rgba::from_hex(s),
        Value::Array(a) => {
            let c = |i: usize, d: u8| {
                a.get(i)
                    .and_then(Value::as_f64)
                    .map_or(d, |v| v.clamp(0.0, 255.0) as u8)
            };
            Some(Rgba::new(c(0, 0), c(1, 0), c(2, 0), c(3, 255)))
        }
        _ => None,
    }
}

/// The sidebar folder tree widget. See the [module docs](self).
#[derive(Debug)]
pub struct TreeView {
    nodes: HashMap<u64, TreeNode>,
    roots: Vec<u64>,
    expanded: HashSet<u64>,
    selected: Option<u64>,
    /// Flattened visible rows: `(id, depth)`.
    visible: Vec<(u64, usize)>,
    scroll: Cell<f32>,
    viewport_h: Cell<f32>,
    text_h: Cell<f32>,
    metrics: Cell<Metrics>,
    pending_reveal: Cell<Option<u64>>,
    hover_row: Option<usize>,
}

impl Default for TreeView {
    fn default() -> Self {
        Self::new()
    }
}

impl TreeView {
    /// An empty tree.
    pub fn new() -> Self {
        Self {
            nodes: HashMap::new(),
            roots: Vec::new(),
            expanded: HashSet::new(),
            selected: None,
            visible: Vec::new(),
            scroll: Cell::new(0.0),
            viewport_h: Cell::new(0.0),
            text_h: Cell::new(0.0),
            metrics: Cell::new(Metrics {
                row_h: 20.0,
                indent: 12.0,
                tri_w: 12.0,
                pad_x: 4.0,
            }),
            pending_reveal: Cell::new(None),
            hover_row: None,
        }
    }

    // ---- model ----

    fn insert(&mut self, e: Entry, parent: Option<u64>) {
        let id = e.id;
        let mut e = e;
        let children = e.children.take();
        let loaded = e.kind == EntryKind::File || children.is_some();
        let mut ids = Vec::new();
        for c in children.into_iter().flatten() {
            ids.push(c.id);
            self.insert(c, Some(id));
        }
        self.nodes.insert(
            id,
            TreeNode {
                entry: e,
                parent,
                children: ids,
                loaded,
            },
        );
    }

    fn remove_subtree(&mut self, id: u64) {
        let mut stack = vec![id];
        while let Some(i) = stack.pop() {
            if let Some(n) = self.nodes.remove(&i) {
                stack.extend(n.children);
            }
        }
    }

    /// Replace all top-level entries (the project folders). Expansion and
    /// selection are kept for ids that still exist.
    pub fn set_roots(&mut self, roots: Vec<Entry>) {
        self.nodes.clear();
        self.roots = roots.iter().map(|e| e.id).collect();
        for r in roots {
            self.insert(r, None);
        }
        self.after_model_change();
    }

    /// Supply (or replace) the children of folder `id`, marking it loaded.
    /// Returns false if `id` is not a folder in the tree.
    pub fn set_children(&mut self, id: u64, children: Vec<Entry>) -> bool {
        match self.nodes.get(&id) {
            Some(n) if n.entry.kind == EntryKind::Folder => {}
            _ => return false,
        }
        let old = std::mem::take(&mut self.nodes.get_mut(&id).expect("checked").children);
        for o in old {
            self.remove_subtree(o);
        }
        let ids: Vec<u64> = children.iter().map(|c| c.id).collect();
        for c in children {
            self.insert(c, Some(id));
        }
        let n = self.nodes.get_mut(&id).expect("checked");
        n.children = ids;
        n.loaded = true;
        self.after_model_change();
        true
    }

    /// Like [`set_children`](Self::set_children), but children whose id is
    /// already a child of `id` keep their node: its loaded children and
    /// expansion stay (their entry's caption, path and attributes are
    /// updated). For refreshing a folder after a change on disk. Returns
    /// false if `id` is not a folder in the tree.
    pub fn merge_children(&mut self, id: u64, children: Vec<Entry>) -> bool {
        match self.nodes.get(&id) {
            Some(n) if n.entry.kind == EntryKind::Folder => {}
            _ => return false,
        }
        let old = std::mem::take(&mut self.nodes.get_mut(&id).expect("checked").children);
        let ids: Vec<u64> = children.iter().map(|c| c.id).collect();
        for o in &old {
            if !ids.contains(o) {
                self.remove_subtree(*o);
                self.expanded.remove(o);
            }
        }
        for mut c in children {
            match self.nodes.get_mut(&c.id) {
                Some(n) if old.contains(&c.id) && n.entry.kind == c.kind => {
                    c.children = None;
                    n.entry = c;
                }
                _ => self.insert(c, Some(id)),
            }
        }
        let n = self.nodes.get_mut(&id).expect("checked");
        n.children = ids;
        n.loaded = true;
        self.after_model_change();
        true
    }

    /// Replaces the attributes of entry `id` that start with `prefix`
    /// (e.g. `vcs_`) by `attrs`, keeping the others. True if anything
    /// changed. For state that changes without reloading the folder (git
    /// status).
    pub fn set_attributes(&mut self, id: u64, prefix: &str, attrs: &[&str]) -> bool {
        let Some(n) = self.nodes.get_mut(&id) else {
            return false;
        };
        let mut next: Vec<String> = n
            .entry
            .attributes
            .iter()
            .filter(|a| !a.starts_with(prefix))
            .cloned()
            .collect();
        next.extend(attrs.iter().map(|a| (*a).to_owned()));
        if next == n.entry.attributes {
            return false;
        }
        n.entry.attributes = next;
        true
    }

    fn after_model_change(&mut self) {
        if self.selected.is_some_and(|s| !self.nodes.contains_key(&s)) {
            self.selected = None;
        }
        self.rebuild();
        if let Some(id) = self.pending_reveal.get()
            && self.nodes.contains_key(&id)
        {
            self.reveal(id);
        }
    }

    fn rebuild(&mut self) {
        self.visible.clear();
        let mut stack: Vec<(u64, usize)> = self.roots.iter().rev().map(|&r| (r, 0)).collect();
        while let Some((id, depth)) = stack.pop() {
            let Some(n) = self.nodes.get(&id) else {
                continue;
            };
            self.visible.push((id, depth));
            if self.expanded.contains(&id) {
                stack.extend(n.children.iter().rev().map(|&c| (c, depth + 1)));
            }
        }
        // Row indices shifted; the next pointer move recomputes hover.
        self.hover_row = None;
    }

    /// The stored entry with `id`.
    pub fn node(&self, id: u64) -> Option<&TreeNode> {
        self.nodes.get(&id)
    }

    /// The visible rows as `(id, depth)`, top to bottom.
    pub fn visible_rows(&self) -> &[(u64, usize)] {
        &self.visible
    }

    /// Row index of `id` in the visible list.
    pub fn row_of(&self, id: u64) -> Option<usize> {
        self.visible.iter().position(|&(i, _)| i == id)
    }

    /// True if folder `id` is expanded.
    pub fn is_expanded(&self, id: u64) -> bool {
        self.expanded.contains(&id)
    }

    /// Expand folder `id`. Returns true if the folder's children are not
    /// loaded, in which case the caller should request loading (the widget
    /// emits `load_folder` itself when the user expands).
    pub fn expand(&mut self, id: u64) -> bool {
        let Some(n) = self.nodes.get(&id) else {
            return false;
        };
        if n.entry.kind != EntryKind::Folder {
            return false;
        }
        let needs_load = !n.loaded;
        if self.expanded.insert(id) {
            self.rebuild();
        }
        needs_load
    }

    /// Collapse folder `id`. A selection hidden by this moves to the folder.
    pub fn collapse(&mut self, id: u64) {
        if self.expanded.remove(&id) {
            if let Some(s) = self.selected
                && s != id
                && self.is_descendant(s, id)
            {
                self.selected = Some(id);
            }
            self.rebuild();
        }
    }

    fn is_descendant(&self, mut id: u64, ancestor: u64) -> bool {
        while let Some(p) = self.nodes.get(&id).and_then(|n| n.parent) {
            if p == ancestor {
                return true;
            }
            id = p;
        }
        false
    }

    /// The selected entry.
    pub fn selected(&self) -> Option<u64> {
        self.selected
    }

    /// Select `id` (or clear the selection). Does not scroll.
    pub fn select(&mut self, id: Option<u64>) {
        self.selected = id.filter(|i| self.nodes.contains_key(i));
    }

    /// Expand all ancestors of `id`, select it and scroll it into view.
    /// Returns the ancestors that were expanded but are not loaded yet; the
    /// app should load those (the entry appears once they are).
    pub fn reveal(&mut self, id: u64) -> Vec<u64> {
        if !self.nodes.contains_key(&id) {
            return Vec::new();
        }
        let mut need = Vec::new();
        let mut cur = self.nodes[&id].parent;
        while let Some(p) = cur {
            if self.expand(p) {
                need.push(p);
            }
            cur = self.nodes[&p].parent;
        }
        self.selected = Some(id);
        self.pending_reveal.set(Some(id));
        self.apply_pending_scroll();
        need
    }

    // ---- scrolling ----

    /// Total content height in physical px.
    pub fn content_height(&self) -> f32 {
        self.visible.len() as f32 * self.metrics.get().row_h
    }

    fn max_scroll(&self) -> f32 {
        (self.content_height() - self.viewport_h.get()).max(0.0)
    }

    /// Current vertical scroll offset in physical px, clamped.
    pub fn scroll_offset(&self) -> f32 {
        self.scroll.get().clamp(0.0, self.max_scroll())
    }

    /// Set the scroll offset (clamped to the content).
    pub fn set_scroll_offset(&mut self, y: f32) {
        self.scroll.set(y.clamp(0.0, self.max_scroll()));
    }

    fn apply_pending_scroll(&self) {
        let Some(id) = self.pending_reveal.get() else {
            return;
        };
        let Some(row) = self.row_of(id) else {
            return;
        };
        let vh = self.viewport_h.get();
        if vh <= 0.0 {
            return; // Not laid out yet; retried on the next paint/event.
        }
        self.pending_reveal.set(None);
        self.scroll_row_into_view(row);
    }

    fn scroll_row_into_view(&self, row: usize) {
        let m = self.metrics.get();
        let (top, bottom) = (row as f32 * m.row_h, (row + 1) as f32 * m.row_h);
        let vh = self.viewport_h.get();
        let s = self.scroll_offset();
        let s = if top < s {
            top
        } else if bottom > s + vh {
            bottom - vh
        } else {
            s
        };
        self.scroll.set(s.clamp(0.0, self.max_scroll()));
    }

    // ---- geometry ----

    /// The visible row index under `pos`, given the widget's content rect.
    pub fn hit_row(&self, pos: Point, content: Rect) -> Option<usize> {
        if !content.contains(pos) {
            return None;
        }
        let y = pos.y - content.y + self.scroll_offset();
        let row = (y / self.metrics.get().row_h).floor();
        (row >= 0.0 && (row as usize) < self.visible.len()).then_some(row as usize)
    }

    /// The row range `[first, last)` intersecting a viewport of height `h`.
    pub fn visible_range(&self, h: f32) -> std::ops::Range<usize> {
        let rh = self.metrics.get().row_h;
        let s = self.scroll_offset();
        let first = (s / rh).floor() as usize;
        let last = (((s + h) / rh).ceil() as usize).min(self.visible.len());
        first.min(last)..last
    }

    // ---- interaction ----

    fn open_args(&self, id: u64, transient: bool) -> Value {
        let mut args = json!({ "id": id });
        if let Some(p) = self.nodes.get(&id).and_then(|n| n.entry.path.as_ref()) {
            args["path"] = json!(p);
        }
        if transient {
            args["transient"] = json!(true);
        }
        args
    }

    fn toggle(&mut self, cx: &mut EventCx<'_>, id: u64) {
        if self.is_expanded(id) {
            self.collapse(id);
        } else {
            self.expand_emit(cx, id);
        }
    }

    fn expand_emit(&mut self, cx: &mut EventCx<'_>, id: u64) {
        if self.expand(id) {
            cx.emit("load_folder", json!({ "id": id }));
        }
    }

    fn select_row(&mut self, row: usize) {
        self.selected = Some(self.visible[row].0);
        self.scroll_row_into_view(row);
    }

    fn key(&mut self, cx: &mut EventCx<'_>, code: KeyCode) -> bool {
        let cur = self.selected.and_then(|s| self.row_of(s));
        let n = self.visible.len();
        match code {
            KeyCode::Down if n > 0 => self.select_row(cur.map_or(0, |c| (c + 1).min(n - 1))),
            KeyCode::Up if n > 0 => self.select_row(cur.map_or(n - 1, |c| c.saturating_sub(1))),
            KeyCode::Home if n > 0 => self.select_row(0),
            KeyCode::End if n > 0 => self.select_row(n - 1),
            KeyCode::Left => {
                let Some(id) = self.selected else {
                    return false;
                };
                if self.is_expanded(id) {
                    self.collapse(id);
                } else if let Some(p) = self.nodes.get(&id).and_then(|n| n.parent) {
                    self.selected = Some(p);
                    if let Some(r) = self.row_of(p) {
                        self.scroll_row_into_view(r);
                    }
                }
            }
            KeyCode::Right => {
                let Some(id) = self.selected else {
                    return false;
                };
                let Some(node) = self.nodes.get(&id) else {
                    return false;
                };
                if node.entry.kind == EntryKind::Folder {
                    if !self.is_expanded(id) {
                        self.expand_emit(cx, id);
                    } else if let Some(&c) = self.nodes[&id].children.first() {
                        self.selected = Some(c);
                        if let Some(r) = self.row_of(c) {
                            self.scroll_row_into_view(r);
                        }
                    }
                }
            }
            KeyCode::Enter => {
                let Some(id) = self.selected else {
                    return false;
                };
                match self.nodes.get(&id).map(|n| n.entry.kind) {
                    Some(EntryKind::File) => cx.emit("open_file", self.open_args(id, false)),
                    Some(EntryKind::Folder) => self.toggle(cx, id),
                    None => return false,
                }
            }
            _ => return false,
        }
        cx.request_paint();
        true
    }
}

impl Widget for TreeView {
    fn measure(&mut self, cx: &mut MeasureCx<'_>, _max: Size) -> Size {
        let st = cx.text_style();
        let h = cx.text.measure("Ag", &st).h;
        self.text_h.set(h);
        self.metrics.set(Metrics::new(cx.style, cx.scale, h));
        // The tree fills its container; it has no intrinsic size.
        Size::default()
    }

    fn paint(&self, cx: &mut PaintCx<'_>) {
        let st = cx.text_style();
        let text_h = match self.text_h.get() {
            h if h > 0.0 => h,
            _ => st.size_px * 1.25,
        };
        let m = Metrics::new(cx.style, cx.scale, text_h);
        self.metrics.set(m);
        self.viewport_h.set(cx.content.h);
        self.apply_pending_scroll();
        let fg = cx.style.fg.unwrap_or(Rgba::WHITE);
        let sel_bg = extra_color(cx.style, "selected_bg")
            .unwrap_or_else(|| fg.with_alpha(if cx.focused { 64 } else { 36 }));
        let hover_bg = extra_color(cx.style, "hover_bg").unwrap_or_else(|| fg.with_alpha(18));
        let content = cx.content;
        cx.list.push(DrawCmd::PushClip(content));
        let scroll = self.scroll_offset();
        for row in self.visible_range(content.h) {
            let (id, depth) = self.visible[row];
            let Some(node) = self.nodes.get(&id) else {
                continue;
            };
            let y = content.y + row as f32 * m.row_h - scroll;
            let row_rect = Rect::new(content.x, y, content.w, m.row_h);
            if self.selected == Some(id) {
                cx.list.rect(row_rect, sel_bg);
            } else if cx.attrs.has("hover") && self.hover_row == Some(row) {
                cx.list.rect(row_rect, hover_bg);
            }
            let mut ts = st.clone();
            if node.entry.has_attr("ignored") || node.entry.has_attr("vcs_ignored") {
                ts.color = ts.color.with_alpha(ts.color.a / 2);
            }
            let x0 = content.x + depth as f32 * m.indent;
            let ty = y + (m.row_h - text_h) / 2.0;
            if node.entry.kind == EntryKind::Folder {
                let glyph = if self.is_expanded(id) { "▾" } else { "▸" };
                cx.list.text(Point::new(x0, ty), glyph, ts.clone());
            }
            cx.list.text(
                Point::new(x0 + m.tri_w + m.pad_x, ty),
                &node.entry.label,
                ts.clone(),
            );
            if let Some((badge, color)) = vcs_badge(&node.entry) {
                let color = extra_color(cx.style, &format!("{badge}_fg")).unwrap_or(color);
                let right = content.x + content.w - m.pad_x * 2.0;
                if badge == "vcs_folder" {
                    // A dot: something below changed.
                    let d = (text_h * 0.3).round().max(3.0);
                    cx.list.push(DrawCmd::Rect {
                        rect: Rect::new(right - d, y + (m.row_h - d) / 2.0, d, d),
                        color,
                        radius: d / 2.0,
                    });
                } else {
                    let letter = vcs_letter(badge);
                    let w = ts.size_px * 0.62;
                    cx.list.text(
                        Point::new(right - w, ty),
                        letter,
                        crate::TextStyle {
                            color,
                            ..ts.clone()
                        },
                    );
                }
            }
        }
        cx.list.push(DrawCmd::PopClip);
    }

    fn event(&mut self, cx: &mut EventCx<'_>, ev: &Event) -> Handled {
        self.viewport_h.set(cx.content.h);
        self.apply_pending_scroll();
        match ev {
            Event::PointerMove(p) => {
                let row = self.hit_row(*p, cx.content);
                if row != self.hover_row {
                    self.hover_row = row;
                    cx.request_paint();
                }
                Handled::No
            }
            Event::Scroll { delta, .. } => {
                let old = self.scroll_offset();
                self.set_scroll_offset(old + delta.y);
                if self.scroll_offset() != old {
                    cx.request_paint();
                }
                Handled::Yes
            }
            Event::PointerDown {
                pos,
                button,
                clicks,
                ..
            } => {
                let Some(row) = self.hit_row(*pos, cx.content) else {
                    return Handled::Yes;
                };
                let (id, _) = self.visible[row];
                let kind = self.nodes[&id].entry.kind;
                self.selected = Some(id);
                match button {
                    MouseButton::Left => match kind {
                        EntryKind::Folder => {
                            // Like Sublime: a single click anywhere on the
                            // row toggles; the second click of a double click
                            // must not undo it.
                            if *clicks == 1 {
                                self.toggle(cx, id);
                            }
                        }
                        EntryKind::File => {
                            cx.emit("open_file", self.open_args(id, *clicks < 2));
                        }
                    },
                    MouseButton::Right => {
                        cx.emit("context_menu", json!({ "id": id, "x": pos.x, "y": pos.y }))
                    }
                    MouseButton::Middle => {}
                }
                cx.request_paint();
                Handled::Yes
            }
            Event::PointerUp { .. } => Handled::Yes,
            Event::Key(k) => {
                if self.key(cx, k.code) {
                    Handled::Yes
                } else {
                    Handled::No
                }
            }
            Event::FocusIn | Event::FocusOut => {
                cx.request_paint();
                Handled::No
            }
            _ => Handled::No,
        }
    }

    fn focusable(&self) -> bool {
        true
    }

    widget_any!();
}
