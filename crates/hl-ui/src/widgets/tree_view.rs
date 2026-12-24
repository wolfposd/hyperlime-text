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
//! `fg`. An entry attribute `a` with an `extra` key `a_fg` (say
//! `kind_function_fg`) colours that entry's label (the first such attribute
//! wins). Other `extra` keys (logical px): `row_padding` (a number, or
//! `[h, v]`; vertical padding above and below the text, default 4) and
//! `indent` (per nesting level, default 12). Every row shows an icon before
//! its label: a folder (closed or open) or a document, drawn in `icon_fg`
//! (default: `fg` at reduced opacity); `icons: false` hides them, and an
//! entry with the icon class `"none"` (a section header) has none. Rows are as tall as the UI
//! font's text height plus the vertical padding, so the text height is taken
//! from the measure pass; before the first layout a `1.25 × font size`
//! estimate is used.
//!
//! # Scrolling
//!
//! The tree scrolls both ways (wheel or trackpad, or by dragging a thumb).
//! Overlay scroll bars (see [`crate::scrollbar`]) show at the right and
//! bottom edges while scrolling or while the pointer is over one, then fade
//! out; the app drives the fade with [`TreeView::tick_scrollbars`]. Their
//! colour is `scrollbar_fg` (default `fg`). The content width is the widest
//! visible row, measured in the measure pass.
//!
//! # Actions
//!
//! - `open_file {"id", "path"?, "transient"?}`: single click on a file
//!   (`"transient": true`, a preview), double click or Enter (permanent).
//! - `load_folder {"id"}`: a folder whose children are not loaded was
//!   expanded; the app should call [`TreeView::set_children`].
//! - `context_menu {"id", "x", "y"}`: right click on an entry (physical px).

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

use hl_style::Rgba;
use serde_json::{Value, json};

use crate::event::{Button as MouseButton, Event, Handled, KeyCode};
use crate::geom::{Point, Rect, Size};
use crate::paint::{DrawCmd, Image};
use crate::scrollbar::{self, Bar, Fade};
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

/// The label colour of an entry's first attribute that has a theme colour
/// under the extra key `<attribute>_fg` (e.g. `kind_function_fg`).
fn attr_color(style: &ElementStyle, e: &Entry) -> Option<Rgba> {
    e.attributes
        .iter()
        .find_map(|a| extra_color(style, &format!("{a}_fg")))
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
    /// Icon box width (0 without icons).
    icon_w: f32,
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
        let icons = style.extra.get("icons").and_then(Value::as_bool) != Some(false);
        Self {
            row_h: text_h + 2.0 * pad_v * scale,
            indent: indent * scale,
            tri_w: (text_h * 1.25).round(),
            pad_x: 4.0 * scale,
            icon_w: if icons { (text_h * 0.8).round() } else { 0.0 },
        }
    }

    /// Left edge of the label, relative to the row's indented start
    /// (`icon`: whether this row shows one).
    fn label_x(&self, icon: bool) -> f32 {
        let icon = if icon && self.icon_w > 0.0 {
            self.icon_w + self.pad_x * 1.5
        } else {
            0.0
        };
        self.tri_w + self.pad_x + icon
    }
}

/// The rectangles of an entry's icon in an `s`×`s` box at `at`: each with
/// its opacity (a share of the icon colour's) and corner radius.
///
/// - Folder: a tab and a body; open, the body is lighter with a front
///   flap.
/// - File: a page with three text lines.
fn icon_shapes(kind: EntryKind, open: bool, at: Point, s: f32) -> Vec<(Rect, f32, f32)> {
    let r = |x: f32, y: f32, w: f32, h: f32| {
        Rect::new(
            (at.x + x * s).round(),
            (at.y + y * s).round(),
            (w * s).round().max(1.0),
            (h * s).round().max(1.0),
        )
    };
    let corner = (s * 0.12).max(1.0);
    match kind {
        EntryKind::Folder if open => vec![
            (r(0.0, 0.12, 0.42, 0.2), 0.4, corner),
            (r(0.0, 0.22, 1.0, 0.7), 0.4, corner),
            (r(0.12, 0.5, 0.88, 0.42), 1.0, corner),
        ],
        EntryKind::Folder => vec![
            (r(0.0, 0.12, 0.42, 0.2), 1.0, corner),
            (r(0.0, 0.22, 1.0, 0.7), 1.0, corner),
        ],
        EntryKind::File => vec![
            (r(0.14, 0.0, 0.72, 1.0), 0.5, corner),
            (r(0.26, 0.28, 0.48, 0.08), 1.0, 0.0),
            (r(0.26, 0.48, 0.48, 0.08), 1.0, 0.0),
            (r(0.26, 0.68, 0.34, 0.08), 1.0, 0.0),
        ],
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
    /// An offset past the normal end of the scroll range that is allowed
    /// because a row was kept in place there (see
    /// [`TreeView::set_children_in_place`]); 0 when not needed.
    held: Cell<f32>,
    viewport_h: Cell<f32>,
    /// Horizontal scroll offset in physical px.
    scroll_x: Cell<f32>,
    viewport_w: Cell<f32>,
    /// Width of the widest visible row (from the measure pass).
    content_w: f32,
    /// Measured label widths, for the text size in `widths_px`.
    widths: HashMap<String, f32>,
    widths_px: f32,
    /// Bumped whenever the visible rows change.
    rows_gen: u64,
    text_h: Cell<f32>,
    metrics: Cell<Metrics>,
    pending_reveal: Cell<Option<u64>>,
    hover_row: Option<usize>,
    /// The scroll bars' fade, and their opacity as of the last tick.
    fade: Cell<Fade>,
    bar_alpha: Cell<u8>,
    /// The pointer is over a scroll bar (it stays shown).
    over_bar: Cell<bool>,
    /// A thumb being dragged: vertical or not, and the grab offset into it.
    drag: Option<(bool, f32)>,
    /// Only the disclosure chevron toggles a folder; a click elsewhere on
    /// the row opens it like a file (see [`TreeView::with_chevron_toggle`]).
    chevron_toggle: bool,
    /// Rendered chevrons by (size px, open, colour).
    chevrons: RefCell<HashMap<ChevronKey, Arc<Image>>>,
}

/// A cached chevron: size (px), open, colour (RGBA).
type ChevronKey = (u32, bool, [u8; 4]);

/// A filled, anti-aliased triangle in a `size`×`size` image: pointing right
/// (closed) or down (`open`), its bounding box centred in the image.
fn chevron_image(size: u32, open: bool, color: Rgba) -> Option<Image> {
    let s = size as f32;
    // Base across, depth along the pointing direction.
    let (base, depth) = (s * 0.62, s * 0.44);
    let (c, half) = (s / 2.0, base / 2.0);
    // Closed: points right. Open: the same triangle turned down.
    let inside = |x: f32, y: f32| {
        let (along, across) = if open { (y, x) } else { (x, y) };
        let t = (along - (c - depth / 2.0)) / depth;
        (0.0..=1.0).contains(&t) && (across - c).abs() <= half * (1.0 - t)
    };
    const N: u32 = 4;
    let mut rgba = Vec::with_capacity((size * size * 4) as usize);
    for py in 0..size {
        for px in 0..size {
            let mut hits = 0;
            for sy in 0..N {
                for sx in 0..N {
                    let x = px as f32 + (sx as f32 + 0.5) / N as f32;
                    let y = py as f32 + (sy as f32 + 0.5) / N as f32;
                    hits += u32::from(inside(x, y));
                }
            }
            let a = u32::from(color.a) * hits / (N * N);
            rgba.extend_from_slice(&[color.r, color.g, color.b, a as u8]);
        }
    }
    Image::new(size, size, rgba)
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
            held: Cell::new(0.0),
            viewport_h: Cell::new(0.0),
            scroll_x: Cell::new(0.0),
            viewport_w: Cell::new(0.0),
            content_w: 0.0,
            widths: HashMap::new(),
            widths_px: 0.0,
            rows_gen: 0,
            text_h: Cell::new(0.0),
            metrics: Cell::new(Metrics {
                row_h: 20.0,
                indent: 12.0,
                tri_w: 12.0,
                pad_x: 4.0,
                icon_w: 0.0,
            }),
            pending_reveal: Cell::new(None),
            hover_row: None,
            fade: Cell::new(Fade::default()),
            bar_alpha: Cell::new(0),
            over_bar: Cell::new(false),
            drag: None,
            chevron_toggle: false,
            chevrons: RefCell::default(),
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
        self.held.set(0.0);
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

    /// Like [`set_children`](Self::set_children), but the row `anchor` stays
    /// where it is on screen when rows above it come or go: the tree scrolls
    /// by the difference, even if everything would fit without scrolling.
    pub fn set_children_in_place(
        &mut self,
        id: u64,
        children: Vec<Entry>,
        anchor: Option<u64>,
    ) -> bool {
        let before = anchor.and_then(|a| self.row_of(a));
        let scroll = self.scroll_offset();
        if !self.set_children(id, children) {
            return false;
        }
        let after = anchor.and_then(|a| self.row_of(a));
        if let (Some(before), Some(after)) = (before, after)
            && before != after
        {
            let moved = (after as f32 - before as f32) * self.metrics.get().row_h;
            let y = (scroll + moved).max(0.0);
            self.held.set(y);
            self.scroll.set(y);
        }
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
        self.rows_gen += 1;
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
        let (content, row_h) = (self.content_height(), self.metrics.get().row_h);
        // A kept row may need more than the content does, but the last row
        // always stays in view.
        let held = self.held.get().min(content - row_h);
        (content - self.viewport_h.get()).max(held).max(0.0)
    }

    /// Current vertical scroll offset in physical px, clamped.
    pub fn scroll_offset(&self) -> f32 {
        self.scroll.get().clamp(0.0, self.max_scroll())
    }

    /// Set the scroll offset (clamped to the content).
    pub fn set_scroll_offset(&mut self, y: f32) {
        self.scroll_to(y);
    }

    fn scroll_to(&self, y: f32) {
        let y = y.clamp(0.0, self.max_scroll());
        self.scroll.set(y);
        // Room past the normal end goes away as it is scrolled out of view.
        self.held.set(self.held.get().min(y));
    }

    /// Width of the widest visible row in physical px (as of the last
    /// layout).
    pub fn content_width(&self) -> f32 {
        self.content_w
    }

    fn max_scroll_x(&self) -> f32 {
        (self.content_w - self.viewport_w.get()).max(0.0)
    }

    /// Current horizontal scroll offset in physical px, clamped.
    pub fn scroll_offset_x(&self) -> f32 {
        self.scroll_x.get().clamp(0.0, self.max_scroll_x())
    }

    /// Set the horizontal scroll offset (clamped to the content).
    pub fn set_scroll_offset_x(&mut self, x: f32) {
        self.scroll_x.set(x.clamp(0.0, self.max_scroll_x()));
    }

    // ---- scroll bars ----

    /// The vertical and horizontal scroll bars for the content rect
    /// `content`, where the content does not fit.
    fn bars(&self, content: Rect, scale: f32) -> (Option<Bar>, Option<Bar>) {
        let (ch, cw) = (self.content_height(), self.content_w);
        let has_v = ch - content.h > 0.5;
        let has_h = cw - content.w > 0.5;
        let gap = |other: bool| if other { Bar::thickness(scale) } else { 0.0 };
        (
            Bar::new(true, content, ch, gap(has_h), scale),
            Bar::new(false, content, cw, gap(has_v), scale),
        )
    }

    /// The bar under `p`, if any.
    fn bar_at(&self, p: Point, content: Rect, scale: f32) -> Option<Bar> {
        let (v, h) = self.bars(content, scale);
        [v, h].into_iter().flatten().find(|b| b.hit(p.x, p.y))
    }

    fn offset_of(&self, vertical: bool) -> f32 {
        if vertical {
            self.scroll_offset()
        } else {
            self.scroll_offset_x()
        }
    }

    /// Show the scroll bars from `now`.
    fn touch_bars(&self, now: Instant) {
        let mut f = self.fade.get();
        f.touch(now);
        self.fade.set(f);
        self.bar_alpha.set(f.alpha(now));
    }

    fn hold_bars(&self, on: bool, now: Instant) {
        let mut f = self.fade.get();
        f.hold(on, now);
        self.fade.set(f);
        self.bar_alpha.set(f.alpha(now));
    }

    /// The scroll bars' opacity in the next paint (0: hidden).
    pub fn scrollbar_alpha(&self) -> u8 {
        self.bar_alpha.get()
    }

    /// Advances the scroll bars' fade to `now`: whether the tree needs a
    /// repaint, and when to call again (`None`: nothing pending). Call it
    /// from the app's timer, like the editor's own bars.
    pub fn tick_scrollbars(&self, now: Instant) -> (bool, Option<Instant>) {
        if self.over_bar.get() {
            let shown = self.bar_alpha.get() == scrollbar::ALPHA;
            self.touch_bars(now);
            return (!shown, Some(now + scrollbar::HOLD));
        }
        let mut f = self.fade.get();
        let (redraw, next) = f.tick(now);
        self.fade.set(f);
        self.bar_alpha.set(f.alpha(now));
        (redraw, next)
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
        self.scroll_to(s);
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

    /// Only the chevron toggles a folder row; a click elsewhere on it emits
    /// `open_file` like a file row (transient on a single click). For trees
    /// whose folders are items themselves, such as an outline's classes.
    pub fn with_chevron_toggle(mut self) -> Self {
        self.chevron_toggle = true;
        self
    }

    /// Whether `x` (window px) is on the chevron of a row at `depth`: the
    /// glyph plus padding on both sides, so it is easy to hit.
    fn on_chevron(&self, x: f32, depth: usize, content: Rect) -> bool {
        let m = self.metrics.get();
        let x0 = content.x + depth as f32 * m.indent - self.scroll_x.get();
        x >= x0 - m.pad_x && x < x0 + m.tri_w + m.pad_x
    }

    /// The chevron image (cached): a triangle pointing right, or down when
    /// `open`, centred in a `size`×`size` box.
    fn chevron(&self, size: u32, open: bool, color: Rgba) -> Option<Arc<Image>> {
        let key = (size, open, [color.r, color.g, color.b, color.a]);
        if let Some(image) = self.chevrons.borrow().get(&key) {
            return Some(image.clone());
        }
        let image = Arc::new(chevron_image(size, open, color)?);
        self.chevrons.borrow_mut().insert(key, image.clone());
        Some(image)
    }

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
        let m = Metrics::new(cx.style, cx.scale, h);
        self.metrics.set(m);
        // The widest visible row, with label widths cached per text size.
        if self.widths_px != st.size_px || self.widths.len() > 200_000 {
            self.widths.clear();
            self.widths_px = st.size_px;
        }
        let mut widest = 0.0f32;
        for &(id, depth) in &self.visible {
            let Some(node) = self.nodes.get(&id) else {
                continue;
            };
            let e = &node.entry;
            let w = match self.widths.get(&e.label) {
                Some(&w) => w,
                None => {
                    let w = cx.text.measure(&e.label, &st).w;
                    self.widths.insert(e.label.clone(), w);
                    w
                }
            };
            let icon = e.icon_class.as_deref() != Some("none");
            let badge = if vcs_badge(e).is_some() { h } else { 0.0 };
            widest = widest.max(depth as f32 * m.indent + m.label_x(icon) + w + badge);
        }
        self.content_w = if widest > 0.0 {
            widest + m.pad_x * 2.0
        } else {
            0.0
        };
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
        self.viewport_w.set(cx.content.w);
        self.apply_pending_scroll();
        let fg = cx.style.fg.unwrap_or(Rgba::WHITE);
        let sel_bg = extra_color(cx.style, "selected_bg")
            .unwrap_or_else(|| fg.with_alpha(if cx.focused { 64 } else { 36 }));
        let hover_bg = extra_color(cx.style, "hover_bg").unwrap_or_else(|| fg.with_alpha(18));
        let content = cx.content;
        cx.list.push(DrawCmd::PushClip(content));
        let scroll = self.scroll_offset();
        let sx = self.scroll_offset_x();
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
            if let Some(c) = attr_color(cx.style, &node.entry) {
                ts.color = c;
            }
            if node.entry.has_attr("ignored") || node.entry.has_attr("vcs_ignored") {
                ts.color = ts.color.with_alpha(ts.color.a / 2);
            }
            let x0 = content.x + depth as f32 * m.indent - sx;
            let ty = y + (m.row_h - text_h) / 2.0;
            if node.entry.kind == EntryKind::Folder {
                // A drawn triangle, not a font glyph: glyphs sit on the
                // baseline and cannot be centred in the row exactly.
                let size = text_h.round().max(4.0) as u32;
                let side = size as f32;
                if let Some(image) = self.chevron(size, self.is_expanded(id), ts.color) {
                    cx.list.push(DrawCmd::Image {
                        rect: Rect::new(
                            (x0 + (m.tri_w - side) / 2.0).round(),
                            (y + (m.row_h - side) / 2.0).round(),
                            side,
                            side,
                        ),
                        image,
                        opacity: 1.0,
                    });
                }
            }
            let icon = node.entry.icon_class.as_deref() != Some("none");
            if icon && m.icon_w > 0.0 {
                let icon_fg = extra_color(cx.style, "icon_fg")
                    .unwrap_or_else(|| ts.color.with_alpha((u16::from(ts.color.a) * 3 / 5) as u8));
                let at = Point::new(
                    x0 + m.tri_w + m.pad_x,
                    y + ((m.row_h - m.icon_w) / 2.0).round(),
                );
                let open = node.entry.kind == EntryKind::Folder && self.is_expanded(id);
                for (rect, alpha, radius) in icon_shapes(node.entry.kind, open, at, m.icon_w) {
                    cx.list.push(DrawCmd::Rect {
                        rect,
                        color: icon_fg.with_alpha((f32::from(icon_fg.a) * alpha) as u8),
                        radius,
                    });
                }
            }
            cx.list.text(
                Point::new(x0 + m.label_x(icon), ty),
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
        let alpha = self.bar_alpha.get();
        if alpha > 0 {
            let color = extra_color(cx.style, "scrollbar_fg")
                .unwrap_or(fg)
                .with_alpha(alpha);
            let (v, h) = self.bars(content, cx.scale);
            for bar in [v, h].into_iter().flatten() {
                let rect = bar.thumb(self.offset_of(bar.vertical));
                cx.list.push(DrawCmd::Rect {
                    rect,
                    color,
                    radius: rect.w.min(rect.h) / 2.0,
                });
            }
        }
        cx.list.push(DrawCmd::PopClip);
    }

    fn event(&mut self, cx: &mut EventCx<'_>, ev: &Event) -> Handled {
        let rows_gen = self.rows_gen;
        let handled = self.handle(cx, ev);
        if self.rows_gen != rows_gen {
            // Rows came or went: the content width is measured again.
            cx.request_layout();
        }
        handled
    }

    fn focusable(&self) -> bool {
        true
    }

    widget_any!();
}

impl TreeView {
    fn handle(&mut self, cx: &mut EventCx<'_>, ev: &Event) -> Handled {
        self.viewport_h.set(cx.content.h);
        self.viewport_w.set(cx.content.w);
        self.apply_pending_scroll();
        let now = Instant::now();
        match ev {
            Event::PointerMove(p) => {
                if let Some((vertical, grab)) = self.drag {
                    if let Some(bar) = self.bar_at_axis(vertical, cx) {
                        let pos = if vertical { p.y } else { p.x };
                        self.scroll_axis(vertical, bar.offset_for(pos, grab));
                    }
                    cx.request_paint();
                    return Handled::Yes;
                }
                let over = self.bar_at(*p, cx.content, cx.scale).is_some();
                self.over_bar.set(over);
                if over && self.bar_alpha.get() < scrollbar::ALPHA {
                    self.touch_bars(now);
                    cx.request_paint();
                }
                let row = self.hit_row(*p, cx.content);
                if row != self.hover_row {
                    self.hover_row = row;
                    cx.request_paint();
                }
                Handled::No
            }
            Event::PointerLeave => {
                self.over_bar.set(false);
                Handled::No
            }
            Event::Scroll { delta, .. } => {
                let old = (self.scroll_offset(), self.scroll_offset_x());
                self.set_scroll_offset(old.0 + delta.y);
                self.set_scroll_offset_x(old.1 + delta.x);
                if (self.scroll_offset(), self.scroll_offset_x()) != old {
                    self.touch_bars(now);
                    cx.request_paint();
                }
                Handled::Yes
            }
            Event::PointerDown {
                pos,
                button: MouseButton::Left,
                ..
            } if self.bar_at(*pos, cx.content, cx.scale).is_some() => {
                let bar = self.bar_at(*pos, cx.content, cx.scale).unwrap();
                let at = if bar.vertical { pos.y } else { pos.x };
                let grab = bar.grab(self.offset_of(bar.vertical), at);
                self.drag = Some((bar.vertical, grab));
                self.hold_bars(true, now);
                self.scroll_axis(bar.vertical, bar.offset_for(at, grab));
                cx.request_paint();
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
                let (id, depth) = self.visible[row];
                let kind = self.nodes[&id].entry.kind;
                self.selected = Some(id);
                match button {
                    MouseButton::Left => match kind {
                        EntryKind::Folder if self.chevron_toggle => {
                            // Every click on the chevron toggles (quick
                            // clicks too); the rest of the row opens it.
                            if self.on_chevron(pos.x, depth, cx.content) {
                                self.toggle(cx, id);
                            } else {
                                cx.emit("open_file", self.open_args(id, *clicks < 2));
                            }
                        }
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
            Event::PointerUp { .. } => {
                if self.drag.take().is_some() {
                    // The fade starts when the drag ends.
                    self.hold_bars(false, now);
                    cx.request_paint();
                }
                Handled::Yes
            }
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

    fn bar_at_axis(&self, vertical: bool, cx: &EventCx<'_>) -> Option<Bar> {
        let (v, h) = self.bars(cx.content, cx.scale);
        if vertical { v } else { h }
    }

    fn scroll_axis(&mut self, vertical: bool, offset: f32) {
        if vertical {
            self.set_scroll_offset(offset);
        } else {
            self.set_scroll_offset_x(offset);
        }
    }
}
