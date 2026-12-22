//! The right panel's Outline tab: the nested symbols of the active document
//! (see [`Document::outline_nonblocking`](crate::document::Document::outline_nonblocking))
//! in a filterable [`TreeView`].
//!
//! # Refresh
//!
//! The tab computes only while the right panel is visible and the tab is
//! selected. It refreshes at once when the document, its syntax or that
//! visibility changes, and [`REFRESH_DEBOUNCE`] after the last edit
//! otherwise. The highlight worker computes the outline in the background:
//! until it answers the tab keeps the old tree and asks again on each tick.
//! The tree is rebuilt only when the outline's shape (names, kinds, nesting)
//! changes; regions are updated in place, which keeps selection, scrolling
//! and the collapsed state.
//!
//! # Ids and state
//!
//! A row's id hashes the names of its ancestors and itself (plus a count
//! among same-named siblings), so it depends neither on the filter, the sort
//! order nor on symbols added or removed elsewhere: a folder keeps its
//! collapsed state when a symbol is inserted above it.
//! Collapsed folders are remembered per document; while a filter is active
//! every match's ancestors are shown expanded and the remembered state is
//! left alone.
//!
//! # Selection
//!
//! A selection in the tree (click, arrow keys) selects the symbol's region
//! in the editor and reveals it; `open_file` (double click, Enter on a
//! symbol) also moves the focus to the editor. The converse, follow caret,
//! selects the deepest symbol that starts at or before the caret, without
//! moving the focus or the editor.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::time::{Duration, Instant};

use hl_fuzzy::Matcher as FuzzyMatcher;
use hl_syntax::{OutlineNode, SymbolKind};
use hl_ui::widgets::Label;
use hl_ui::widgets::text_line::TextLine;
use hl_ui::widgets::tree_view::{Entry, TreeView};
use hl_ui::{Axis, LayoutStyle, Length, NodeId, Ui};
use serde_json::Value;

use super::Shell;
use super::side_panels::PanelItem;
use crate::window::DocId;

/// Quiet time after the last edit before the outline is recomputed.
pub(super) const REFRESH_DEBOUNCE: Duration = Duration::from_millis(300);
/// How often a pending outline is asked for again.
const POLL: Duration = Duration::from_millis(20);

/// The tab's node ids.
#[derive(Clone, Copy, Debug)]
pub(super) struct Nodes {
    pub filter: NodeId,
    pub tree: NodeId,
    pub empty: NodeId,
}

/// The order of the outline's levels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(super) enum Sort {
    /// As the symbols appear in the document.
    #[default]
    Position,
    /// Alphabetically within each level.
    Name,
}

/// A symbol with the id of its tree row.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Row {
    pub id: u64,
    pub name: String,
    pub kind: Option<SymbolKind>,
    /// The `kind_<attr>` of the row (a plugin's kind string, or the syntax
    /// kind's name); none for a plugin item without a kind.
    pub attr: Option<String>,
    /// Where the symbol is. Rows without one (plugin items) are not
    /// followed by the caret and select nothing.
    pub region: Option<Range<usize>>,
    pub children: Vec<Row>,
}

/// A symbol in document order, for the caret lookup.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Spot {
    pub id: u64,
    pub region: Range<usize>,
    pub depth: usize,
}

/// What a refresh depends on: `(document, change count, base scope)`.
type Key = (DocId, u64, String);

/// The Outline tab's state.
#[derive(Default)]
pub(super) struct OutlineState {
    pub nodes: Option<Nodes>,
    /// The outline of `rows_doc`, as the highlight worker computed it.
    rows: Vec<Row>,
    rows_doc: Option<DocId>,
    spots: Vec<Spot>,
    /// Outline providers (`view.set_outline`): per document, the plugin
    /// host that set it and its items. They replace the syntax outline.
    pub providers: HashMap<DocId, (usize, Vec<PanelItem>)>,
    /// The state the last update saw, and the change that is due.
    seen: Option<Key>,
    due: Option<Instant>,
    /// The worker has not answered yet.
    pending: bool,
    /// The document the tree shows, its folders and whether a filter was on.
    shown_doc: Option<DocId>,
    shown_folders: Vec<u64>,
    shown_filtered: bool,
    /// Collapsed folders per document.
    collapsed: HashMap<DocId, HashSet<u64>>,
    filter: String,
    sort: Sort,
    /// The tree selection as last seen, to tell user selections from ours.
    seen_sel: Option<u64>,
}

impl OutlineState {
    /// The next update recomputes the outline at once.
    pub(super) fn force_refresh(&mut self) {
        self.seen = None;
        self.due = None;
    }
}

/// Row ids and the outline's rows, from the worker's nodes.
pub(super) fn rows(nodes: &[OutlineNode]) -> Vec<Row> {
    fn walk(nodes: &[OutlineNode], path: &str) -> Vec<Row> {
        // Same-named siblings (overloads) are told apart by their count.
        let mut seen: HashMap<&str, usize> = HashMap::new();
        nodes
            .iter()
            .map(|n| {
                let nth = seen.entry(n.name.as_str()).or_default();
                let here = format!("{path}\u{1}{}\0{nth}", n.name);
                *nth += 1;
                Row {
                    id: fnv1a(here.as_bytes()),
                    name: n.name.clone(),
                    kind: n.kind,
                    attr: Some(kind_name(n.kind).to_owned()),
                    region: Some(n.region.clone()),
                    children: walk(&n.children, &here),
                }
            })
            .collect()
    }
    walk(nodes, "")
}

/// The rows of a plugin's outline (`view.set_outline`): ids come from the
/// item ids.
pub(super) fn provider_rows(items: &[PanelItem]) -> Vec<Row> {
    items
        .iter()
        .map(|it| Row {
            id: fnv1a(it.id.as_bytes()),
            name: it.label.clone(),
            kind: None,
            attr: it.kind.clone(),
            region: it.region.clone(),
            children: provider_rows(&it.children),
        })
        .collect()
}

/// FNV-1a: a hash that is the same in every run (ids are stable).
pub(super) fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// True if `a` and `b` differ only in their regions.
pub(super) fn same_shape(a: &[Row], b: &[Row]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(x, y)| {
            x.id == y.id
                && x.name == y.name
                && x.kind == y.kind
                && x.attr == y.attr
                && same_shape(&x.children, &y.children)
        })
}

/// Every row with a region, in document order (parents before their
/// children).
pub(super) fn spots(rows: &[Row]) -> Vec<Spot> {
    fn walk(rows: &[Row], depth: usize, out: &mut Vec<Spot>) {
        for r in rows {
            if let Some(region) = &r.region {
                out.push(Spot {
                    id: r.id,
                    region: region.clone(),
                    depth,
                });
            }
            walk(&r.children, depth + 1, out);
        }
    }
    let mut out = Vec::new();
    walk(rows, 0, &mut out);
    out
}

/// The deepest symbol whose name starts at or before `caret` and comes last
/// in the document.
pub(super) fn spot_at(spots: &[Spot], caret: usize) -> Option<u64> {
    spots
        .iter()
        .filter(|s| s.region.start <= caret)
        .max_by_key(|s| (s.region.start, s.depth))
        .map(|s| s.id)
}

/// The rows matching `query` (fuzzy, on the names) with their ancestors.
pub(super) fn filter(rows: &[Row], query: &str) -> Vec<Row> {
    let q = query.trim();
    if q.is_empty() {
        return rows.to_vec();
    }
    fn names(rows: &[Row], out: &mut Vec<(u64, String)>) {
        for r in rows {
            out.push((r.id, r.name.clone()));
            names(&r.children, out);
        }
    }
    let mut all = Vec::new();
    names(rows, &mut all);
    let mut matcher = FuzzyMatcher::for_text();
    let hits: HashSet<u64> = matcher
        .rank(q, &all, |(_, n)| n.as_str(), usize::MAX)
        .into_iter()
        .map(|r| r.item.0)
        .collect();
    fn keep(rows: &[Row], hits: &HashSet<u64>) -> Vec<Row> {
        rows.iter()
            .filter_map(|r| {
                let children = keep(&r.children, hits);
                (hits.contains(&r.id) || !children.is_empty()).then(|| Row {
                    children,
                    ..r.clone()
                })
            })
            .collect()
    }
    keep(rows, &hits)
}

/// The rows in `by` order, recursively.
pub(super) fn sorted(mut rows: Vec<Row>, by: Sort) -> Vec<Row> {
    if by == Sort::Name {
        rows.sort_by(|a, b| {
            a.name
                .to_lowercase()
                .cmp(&b.name.to_lowercase())
                .then_with(|| a.name.cmp(&b.name))
                .then_with(|| {
                    a.region
                        .as_ref()
                        .map(|r| r.start)
                        .cmp(&b.region.as_ref().map(|r| r.start))
                })
        });
        for r in &mut rows {
            r.children = sorted(std::mem::take(&mut r.children), by);
        }
    }
    rows
}

/// The ids of the rows that have children.
pub(super) fn folder_ids(rows: &[Row]) -> Vec<u64> {
    fn walk(rows: &[Row], out: &mut Vec<u64>) {
        for r in rows {
            if !r.children.is_empty() {
                out.push(r.id);
                walk(&r.children, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(rows, &mut out);
    out
}

/// The name of a symbol kind as used in the attributes and classes.
pub(super) fn kind_name(kind: Option<SymbolKind>) -> &'static str {
    match kind {
        Some(SymbolKind::Function) => "function",
        Some(SymbolKind::Class) => "class",
        Some(SymbolKind::Struct) => "struct",
        Some(SymbolKind::Enum) => "enum",
        Some(SymbolKind::Trait) => "trait",
        Some(SymbolKind::Module) => "module",
        Some(SymbolKind::Type) => "type",
        Some(SymbolKind::Constant) => "constant",
        Some(SymbolKind::Section) => "section",
        None => "field",
    }
}

/// The row label: a heading shows without its leading `#` and blanks.
pub(super) fn label(name: &str, kind: Option<SymbolKind>) -> String {
    if kind == Some(SymbolKind::Section) {
        let t = name.trim_start_matches(|c: char| c == '#' || c.is_whitespace());
        if !t.is_empty() {
            return t.to_string();
        }
    }
    name.to_string()
}

/// The tree entries of `rows`: nodes with children are folders.
pub(super) fn entries(rows: &[Row]) -> Vec<Entry> {
    rows.iter()
        .map(|r| {
            let e = if r.children.is_empty() {
                Entry::file(r.id, label(&r.name, r.kind))
            } else {
                Entry::folder(r.id, label(&r.name, r.kind)).with_children(entries(&r.children))
            };
            match &r.attr {
                Some(kind) => e
                    .with_attr(format!("kind_{kind}"))
                    .with_icon_class(format!("icon_outline_{kind}")),
                None => e,
            }
        })
        .collect()
}

/// Lays out the Outline tab's body: filter, tree and the empty note.
pub(super) fn build_body(ui: &mut Ui, body: NodeId) -> Nodes {
    let filter = ui
        .add(
            body,
            "outline_filter",
            LayoutStyle {
                width: Length::Fill(1.0),
                height: Length::Fixed(24.0),
                ..LayoutStyle::default()
            },
            TextLine::new()
                .with_placeholder("Filter")
                .with_on_change("outline_filter_changed"),
        )
        .expect("outline body");
    let tree = ui
        .add(
            body,
            "outline_tree",
            LayoutStyle {
                clip: true,
                ..LayoutStyle::fill(Axis::Vertical)
            },
            TreeView::new().with_chevron_toggle(),
        )
        .expect("outline body");
    let empty = ui
        .add(
            body,
            "outline_empty",
            LayoutStyle::default(),
            Label::new("No outline available"),
        )
        .expect("outline body");
    ui.set_hidden(empty, true);
    Nodes {
        filter,
        tree,
        empty,
    }
}

fn outline_key(shell: &Shell) -> Key {
    (
        shell.session.active_id(),
        shell.session.doc.view().buffer().change_count(),
        shell.session.doc.base_scope(),
    )
}

impl Shell {
    /// True while the right panel shows the Outline tab.
    pub(super) fn outline_active(&self) -> bool {
        let m = &self.session.window().right_panel;
        m.visible
            && m.tabs
                .get(m.active_index())
                .is_some_and(|t| t.id == "outline")
    }

    /// The tree node that takes the focus when the panel is focused.
    pub(super) fn outline_focus(&self) -> Option<NodeId> {
        self.outline_active()
            .then(|| self.outline_tab.nodes.map(|n| n.tree))
            .flatten()
    }

    /// Runs the outline's refresh and follow-caret logic. Returns whether
    /// the window needs a redraw; `next` is when to call again, if pending.
    pub(super) fn outline_update(&mut self, now: Instant) -> bool {
        // A closed document's provider goes with it.
        let session = &self.session;
        self.outline_tab
            .providers
            .retain(|d, _| session.document(*d).is_some());
        if self.outline_tab.nodes.is_none() {
            return false;
        }
        if !self.outline_active() {
            // Shown again later: recompute at once, whatever changed.
            self.outline_tab.seen = None;
            self.outline_tab.due = None;
            self.outline_tab.pending = false;
            return false;
        }
        let key = outline_key(self);
        match self.outline_tab.seen.take() {
            Some(prev) if prev == key => {}
            Some(prev) if prev.0 == key.0 && prev.2 == key.2 => {
                // An edit: wait until it has been quiet for a while.
                self.outline_tab.due = Some(now + REFRESH_DEBOUNCE);
            }
            _ => self.outline_tab.due = Some(now),
        }
        self.outline_tab.seen = Some(key);
        let mut redraw = false;
        if self.outline_tab.due.is_some_and(|d| now >= d) {
            self.outline_tab.due = None;
            redraw |= self.outline_refresh();
        } else if self.outline_tab.pending {
            redraw |= self.outline_refresh();
        }
        self.outline_follow();
        redraw
    }

    /// When [`outline_update`](Self::outline_update) should run next.
    pub(super) fn outline_next(&self, now: Instant) -> Option<Instant> {
        if !self.outline_active() {
            return None;
        }
        if self.outline_tab.pending {
            return Some(now + POLL);
        }
        self.outline_tab.due
    }

    /// Asks for the outline; applies it if the worker has answered.
    fn outline_refresh(&mut self) -> bool {
        let doc = self.session.active_id();
        let rows = match self.outline_tab.providers.get(&doc) {
            Some((_, items)) => provider_rows(items),
            None => {
                let Some(nodes) = self.session.doc.outline_nonblocking() else {
                    self.outline_tab.pending = true;
                    return false;
                };
                rows(&nodes)
            }
        };
        self.outline_tab.pending = false;
        let shape_changed =
            self.outline_tab.shown_doc != Some(doc) || !same_shape(&rows, &self.outline_tab.rows);
        self.outline_tab.spots = spots(&rows);
        self.outline_tab.rows = rows;
        self.outline_tab.rows_doc = Some(doc);
        if shape_changed {
            self.outline_rebuild(true);
        }
        true
    }

    /// Rebuilds the tree from the rows, the filter and the sort. `save`
    /// keeps the expansion the user made in the tree so far.
    pub(super) fn outline_rebuild(&mut self, save: bool) {
        let Some(nodes) = self.outline_tab.nodes else {
            return;
        };
        if save
            && !self.outline_tab.shown_filtered
            && let (Some(old), Some(tree)) = (
                self.outline_tab.shown_doc,
                self.ui.widget::<TreeView>(nodes.tree),
            )
        {
            let collapsed = self
                .outline_tab
                .shown_folders
                .iter()
                .copied()
                .filter(|f| !tree.is_expanded(*f))
                .collect();
            self.outline_tab.collapsed.insert(old, collapsed);
        }
        let filtered = !self.outline_tab.filter.trim().is_empty();
        let view = sorted(
            filter(&self.outline_tab.rows, &self.outline_tab.filter),
            self.outline_tab.sort,
        );
        let folders = folder_ids(&view);
        let collapsed = match self.outline_tab.rows_doc {
            Some(doc) if !filtered => self.outline_tab.collapsed.get(&doc).cloned(),
            _ => None,
        }
        .unwrap_or_default();
        let empty = self.outline_tab.rows.is_empty();
        if let Some(tree) = self.ui.widget_mut::<TreeView>(nodes.tree) {
            tree.set_roots(entries(&view));
            for f in &folders {
                if filtered || !collapsed.contains(f) {
                    tree.expand(*f);
                } else {
                    tree.collapse(*f);
                }
            }
            self.outline_tab.seen_sel = tree.selected();
        }
        self.ui.set_hidden(nodes.tree, empty);
        self.ui.set_hidden(nodes.filter, empty);
        self.ui.set_hidden(nodes.empty, !empty);
        self.outline_tab.shown_doc = self.outline_tab.rows_doc;
        self.outline_tab.shown_folders = folders;
        self.outline_tab.shown_filtered = filtered;
    }

    /// Whether the `outline_follow_caret` setting is on (default true).
    fn outline_follow_setting(&self) -> bool {
        self.session
            .doc
            .settings()
            .is_none_or(|s| s.get_bool("outline_follow_caret", true))
    }

    /// Selects (and reveals) the deepest symbol at the caret. Leaves the
    /// focus and the editor alone.
    fn outline_follow(&mut self) {
        let Some(nodes) = self.outline_tab.nodes else {
            return;
        };
        if !self.outline_active() || !self.outline_follow_setting() {
            return;
        }
        let Some(caret) = self.session.doc.view().selection().last().map(|r| r.b) else {
            return;
        };
        let Some(target) = spot_at(&self.outline_tab.spots, caret) else {
            return;
        };
        if let Some(tree) = self.ui.widget_mut::<TreeView>(nodes.tree)
            && tree.selected() != Some(target)
            && tree.node(target).is_some()
        {
            self.outline_tab.seen_sel = Some(target);
            tree.reveal(target);
        }
    }

    /// Called after input: a selection the user made in the tree selects
    /// that symbol in the editor.
    pub(super) fn outline_selection_changed(&mut self) {
        let Some(nodes) = self.outline_tab.nodes else {
            return;
        };
        let sel = self
            .ui
            .widget::<TreeView>(nodes.tree)
            .and_then(TreeView::selected);
        if sel == self.outline_tab.seen_sel {
            return;
        }
        self.outline_tab.seen_sel = sel;
        if let Some(id) = sel {
            self.outline_select_in_editor(id);
        }
    }

    /// The region of the symbol of row `id`.
    pub(super) fn outline_region(&self, id: u64) -> Option<Range<usize>> {
        self.outline_tab
            .spots
            .iter()
            .find(|s| s.id == id)
            .map(|s| s.region.clone())
    }

    fn outline_select_in_editor(&mut self, id: u64) {
        let Some(region) = self.outline_region(id) else {
            return;
        };
        self.session.select_region(region);
        self.follow = true;
        self.frame = None;
    }

    /// The tree's `open_file` action: selects the symbol; `permanent` (a
    /// double click, Enter) also moves the focus to the editor.
    pub(super) fn outline_activate(&mut self, id: u64, permanent: bool) {
        self.outline_tab.seen_sel = Some(id);
        self.outline_select_in_editor(id);
        if permanent {
            self.ui.set_focus(Some(self.n.embed));
        }
    }

    /// The filter's text changed.
    pub(super) fn outline_set_filter(&mut self, text: &str) {
        if self.outline_tab.filter == text {
            return;
        }
        self.outline_tab.filter = text.to_string();
        self.outline_rebuild(true);
    }

    /// Escape in the filter: clears it. False if it was empty.
    pub(super) fn outline_clear_filter(&mut self) -> bool {
        let Some(nodes) = self.outline_tab.nodes else {
            return false;
        };
        if self.outline_tab.filter.is_empty() {
            return false;
        }
        if let Some(tl) = self.ui.widget_mut::<TextLine>(nodes.filter) {
            tl.set_text("");
        }
        self.outline_set_filter("");
        true
    }

    /// The `outline_sort`, `outline_collapse_all` and `outline_expand_all`
    /// commands.
    pub(super) fn outline_command(&mut self, name: &str, args: &Value) {
        match name {
            "outline_sort" => {
                let by = match args.get("by").and_then(Value::as_str) {
                    Some("name") => Sort::Name,
                    Some("position") | None => Sort::Position,
                    Some(other) => {
                        self.set_message(format!("Unknown outline sort \"{other}\""));
                        return;
                    }
                };
                if by != self.outline_tab.sort {
                    self.outline_tab.sort = by;
                    self.outline_rebuild(true);
                }
            }
            "outline_collapse_all" => {
                if let Some(doc) = self.outline_tab.rows_doc {
                    let all = folder_ids(&self.outline_tab.rows).into_iter().collect();
                    self.outline_tab.collapsed.insert(doc, all);
                }
                self.outline_rebuild(false);
            }
            "outline_expand_all" => {
                if let Some(doc) = self.outline_tab.rows_doc {
                    self.outline_tab.collapsed.remove(&doc);
                }
                self.outline_rebuild(false);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(
        name: &str,
        start: usize,
        kind: Option<SymbolKind>,
        children: Vec<OutlineNode>,
    ) -> OutlineNode {
        OutlineNode {
            name: name.into(),
            region: start..start + name.len(),
            kind,
            children,
        }
    }

    #[test]
    fn ids_follow_the_name_path() {
        let a = rows(&[node(
            "A",
            0,
            Some(SymbolKind::Class),
            vec![node("f", 5, None, vec![])],
        )]);
        let b = rows(&[
            node("X", 0, None, vec![]),
            node(
                "A",
                9,
                Some(SymbolKind::Class),
                vec![node("f", 14, None, vec![])],
            ),
        ]);
        // Moving A down a slot keeps its id (and its children's).
        assert_eq!(a[0].id, b[1].id);
        assert_eq!(a[0].children[0].id, b[1].children[0].id);
        // Same-named siblings (overloads) get distinct ids.
        let o = rows(&[node("f", 0, None, vec![]), node("f", 9, None, vec![])]);
        assert_ne!(o[0].id, o[1].id);
        assert_ne!(a[0].children[0].id, a[0].id);
        assert!(same_shape(
            &a,
            &rows(&[node(
                "A",
                40,
                Some(SymbolKind::Class),
                vec![node("f", 50, None, vec![])]
            )])
        ));
    }

    #[test]
    fn caret_picks_the_deepest_symbol_started_last() {
        let r = rows(&[node(
            "C",
            0,
            Some(SymbolKind::Class),
            vec![node("m", 10, Some(SymbolKind::Function), vec![])],
        )]);
        let s = spots(&r);
        assert_eq!(spot_at(&s, 0), Some(r[0].id));
        assert_eq!(spot_at(&s, 10), Some(r[0].children[0].id));
        assert_eq!(spot_at(&s, 12), Some(r[0].children[0].id));
    }

    #[test]
    fn labels_and_sections() {
        assert_eq!(label("## Install", Some(SymbolKind::Section)), "Install");
        assert_eq!(label("#", Some(SymbolKind::Section)), "#");
        assert_eq!(label("#x", None), "#x");
    }

    #[test]
    fn filter_keeps_matches_and_their_ancestors() {
        let r = rows(&[node(
            "Parser",
            0,
            Some(SymbolKind::Class),
            vec![
                node("parse_expr", 9, Some(SymbolKind::Function), vec![]),
                node("reset", 30, Some(SymbolKind::Function), vec![]),
            ],
        )]);
        let f = filter(&r, "pexpr");
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].name, "Parser");
        assert_eq!(f[0].children.len(), 1);
        assert_eq!(f[0].children[0].name, "parse_expr");
        assert!(filter(&r, "zzz").is_empty());
    }
}
