//! The right panel's plugin tabs (Phase 3 of `docs/right-sidebar-plan.md`):
//! a tree, an HTML page, or a chat (a transcript with an input box below).
//!
//! The window model keeps each tab's title, kind, owner and callback tokens
//! ([`RightPanel`](crate::window::RightPanel)); the content lives here, per
//! tab, and is applied to the tab's body by [`Shell::sync_side_panels`]:
//!
//! - **tree**: a [`TreeView`] of [`PanelItem`]s. A selection fires
//!   `select_token` with `[item, "preview"]` (single click, arrows) or
//!   `[item, "open"]` (double click, Enter).
//! - **html**: an [`HtmlSheetView`] laid out at the body's width. Link
//!   clicks run `subl:` links as commands; other links fire `navigate_token`
//!   with `[href]`.
//! - **chat**: the html transcript above an [`Embed`] showing the chat input,
//!   a hidden Document (an output panel that is not listed). Enter fires
//!   `submit_token` with `[text]` and clears the input (`side_panel_submit`,
//!   context `side_panel_input`); Shift+Enter inserts a line.
//!
//! Plugin tabs are not saved; when their host restarts they are removed
//! ([`Shell::drop_plugin_panels`]).

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use hl_render::TextViewFrame;
use hl_text::Region;
use hl_ui::widgets::Embed;
use hl_ui::widgets::tree_view::{Entry, TreeView};
use hl_ui::{Action, Axis, LayoutStyle, Length, MonoMeasure, NodeId, Point, TextMeasure};
use serde_json::{Value, json};

use super::outline::fnv1a;
use super::{Shell, UI_FONT_SIZE};
use crate::document::LayoutEnv as DocLayoutEnv;
use crate::html_sheet::{HtmlSheetView, SHEET_PAD, parse_subl_href, render_sheet};
use crate::window::{DocId, PanelKind, PanelSource, PanelTab, PanelTokens};

/// The height of a chat's input box, in logical pixels (about four lines).
pub const SIDE_INPUT_HEIGHT: f32 = 90.0;

/// One item of a plugin tree or outline (see the Phase 3 protocol).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PanelItem {
    pub id: String,
    pub label: String,
    pub kind: Option<String>,
    pub annotation: Option<String>,
    /// `[start, end)` in characters; only outline items use it.
    pub region: Option<Range<usize>>,
    pub children: Vec<PanelItem>,
}

/// Parses the `items` of `side_panel.set_tree` / `view.set_outline`. Ids
/// must be unique within the whole tree.
pub(crate) fn parse_items(v: &Value) -> Result<Vec<PanelItem>, String> {
    let arr = v.as_array().ok_or("items must be an array")?;
    parse_level(arr, &mut HashSet::new())
}

fn parse_level(arr: &[Value], ids: &mut HashSet<String>) -> Result<Vec<PanelItem>, String> {
    arr.iter()
        .map(|v| {
            let id = v
                .get("id")
                .and_then(Value::as_str)
                .ok_or("a tree item needs a string id")?
                .to_owned();
            if !ids.insert(id.clone()) {
                return Err(format!("duplicate tree item id \"{id}\""));
            }
            let label = v
                .get("label")
                .and_then(Value::as_str)
                .ok_or_else(|| format!("tree item \"{id}\" needs a string label"))?
                .to_owned();
            let text = |k: &str| match v.get(k) {
                None | Some(Value::Null) => Ok(None),
                Some(Value::String(s)) => Ok(Some(s.clone())),
                Some(_) => Err(format!("tree item \"{id}\": {k} must be a string")),
            };
            let region = match v.get("region") {
                None | Some(Value::Null) => None,
                Some(Value::Array(a)) if a.len() == 2 => {
                    let (Some(s), Some(e)) = (a[0].as_u64(), a[1].as_u64()) else {
                        return Err(format!("tree item \"{id}\": region must be [start, end]"));
                    };
                    if e < s {
                        return Err(format!("tree item \"{id}\": region ends before it starts"));
                    }
                    Some(s as usize..e as usize)
                }
                Some(_) => return Err(format!("tree item \"{id}\": region must be [start, end]")),
            };
            let children = match v.get("children") {
                None | Some(Value::Null) => Vec::new(),
                Some(Value::Array(c)) => parse_level(c, ids)?,
                Some(_) => return Err(format!("tree item \"{id}\": children must be an array")),
            };
            Ok(PanelItem {
                kind: text("kind")?,
                annotation: text("annotation")?,
                id,
                label,
                region,
                children,
            })
        })
        .collect()
}

/// The tree entries of `items`; `ids` maps each row id back to its item id.
fn tree_entries(items: &[PanelItem], ids: &mut HashMap<u64, String>) -> Vec<Entry> {
    items
        .iter()
        .map(|it| {
            let row = fnv1a(it.id.as_bytes());
            ids.insert(row, it.id.clone());
            // The tree has no annotation column: it follows the label.
            let label = match &it.annotation {
                Some(a) => format!("{}  {a}", it.label),
                None => it.label.clone(),
            };
            let e = if it.children.is_empty() {
                Entry::file(row, label)
            } else {
                Entry::folder(row, label).with_children(tree_entries(&it.children, ids))
            };
            match &it.kind {
                Some(k) => e.with_attr(format!("kind_{k}")),
                None => e,
            }
        })
        .collect()
}

/// The row ids of the items that have children.
fn folder_rows(items: &[PanelItem]) -> Vec<u64> {
    let mut out = Vec::new();
    for it in items {
        if !it.children.is_empty() {
            out.push(fnv1a(it.id.as_bytes()));
            out.extend(folder_rows(&it.children));
        }
    }
    out
}

/// A chat's input box: the hidden document and its embed.
#[derive(Debug)]
pub(super) struct ChatInput {
    pub doc: DocId,
    pub name: String,
    pub node: NodeId,
    pub frame: Option<TextViewFrame>,
    /// What `frame` was laid out for: `(change count, size, scale)`.
    sig: Option<(u64, (u32, u32), u32)>,
}

/// One plugin tab's content and nodes.
#[derive(Debug)]
pub(super) struct SidePanel {
    pub id: String,
    pub kind: PanelKind,
    /// The tab's body (the node the tab's content lives in).
    body: NodeId,
    /// Tree: the tree view and its items.
    tree: Option<NodeId>,
    items: Vec<PanelItem>,
    tree_dirty: bool,
    ids: HashMap<u64, String>,
    shown_folders: Vec<u64>,
    seen_sel: Option<u64>,
    /// Html and chat: the page node and its source. `version` changes with
    /// the source; the page is rendered again when it or the size changes.
    page: Option<NodeId>,
    html: String,
    version: u64,
    page_sig: Option<(u64, (u32, u32), u32)>,
    /// Scroll to the end after the next render (an append while at the end).
    pin: bool,
    pub input: Option<ChatInput>,
}

impl SidePanel {
    fn new(id: &str, kind: PanelKind, body: NodeId) -> SidePanel {
        SidePanel {
            id: id.to_owned(),
            kind,
            body,
            tree: None,
            items: Vec::new(),
            tree_dirty: false,
            ids: HashMap::new(),
            shown_folders: Vec::new(),
            seen_sel: None,
            page: None,
            html: String::new(),
            version: 0,
            page_sig: None,
            pin: false,
            input: None,
        }
    }
}

impl Shell {
    // ---- plugin API -----------------------------------------------------------

    /// `window.create_side_panel`: adds the plugin tab, or updates the title
    /// and tokens of the plugin's own tab `id` (its content is kept).
    pub(crate) fn side_panel_create(
        &mut self,
        host: usize,
        id: &str,
        title: &str,
        kind: PanelKind,
        tokens: PanelTokens,
    ) -> Result<(), String> {
        self.session
            .window_mut()
            .right_panel
            .add_plugin_tab(host, id, title, kind, tokens)?;
        self.sync_right_panel();
        self.sync_side_panels();
        Ok(())
    }

    /// `side_panel.show`: shows the tab (and focuses it when `focus`).
    pub(crate) fn side_panel_show(&mut self, id: &str, focus: bool) -> Result<(), String> {
        if !self.session.window_mut().right_panel.show(id) {
            return Err(format!("no side panel \"{id}\""));
        }
        if focus {
            self.focus_right_panel();
        } else {
            self.sync_right_panel();
        }
        self.sync_side_panels();
        Ok(())
    }

    /// `side_panel.close`: removes a plugin tab. Built-in tabs cannot close.
    pub(crate) fn side_panel_close(&mut self, id: &str) -> Result<(), String> {
        self.check_plugin_tab(id)?;
        self.session.window_mut().right_panel.remove_plugin_tab(id);
        self.sync_right_panel();
        Ok(())
    }

    /// `side_panel.set_tree`: replaces the items of a tree tab.
    pub(crate) fn side_panel_set_tree(
        &mut self,
        id: &str,
        items: Vec<PanelItem>,
    ) -> Result<(), String> {
        let p = self.side_panel_mut(id, &[PanelKind::Tree])?;
        p.items = items;
        p.tree_dirty = true;
        self.sync_side_panels();
        Ok(())
    }

    /// `side_panel.set_html` (replaces the page or transcript) and
    /// `side_panel.append_html` (adds to it, keeping the end in view when it
    /// was in view). Html and chat tabs only.
    pub(crate) fn side_panel_html(
        &mut self,
        id: &str,
        html: &str,
        append: bool,
    ) -> Result<(), String> {
        let pinned = append && self.side_page_at_bottom(id);
        let p = self.side_panel_mut(id, &[PanelKind::Html, PanelKind::Chat])?;
        if append {
            p.html.push_str(html);
        } else {
            p.html = html.to_owned();
        }
        p.version += 1;
        p.pin |= pinned;
        self.sync_side_panels();
        Ok(())
    }

    /// `side_panel.input_view`: the chat's input document (created with the
    /// tab, so this only looks it up).
    pub(crate) fn side_panel_input_view(&mut self, id: &str) -> Result<DocId, String> {
        let p = self.side_panel_mut(id, &[PanelKind::Chat])?;
        p.input
            .as_ref()
            .map(|i| i.doc)
            .ok_or_else(|| format!("side panel \"{id}\" has no input"))
    }

    /// `view.set_outline` (`items` `Some`) and its `null` (`None`): the
    /// outline of document `doc` comes from the host `host`, or from syntax
    /// again.
    pub(crate) fn set_outline_provider(
        &mut self,
        doc: DocId,
        host: usize,
        items: Option<Vec<PanelItem>>,
    ) {
        match items {
            Some(items) => {
                self.outline_tab.providers.insert(doc, (host, items));
            }
            None => {
                self.outline_tab.providers.remove(&doc);
            }
        }
        // Shown at once, if the Outline is on screen.
        self.outline_tab.force_refresh();
    }

    /// The host `host` restarted: its tabs and outline providers go.
    pub fn drop_plugin_panels(&mut self, host: usize) {
        self.outline_tab
            .providers
            .retain(|_, (owner, _)| *owner != host);
        self.session.window_mut().right_panel.remove_host_tabs(host);
        self.outline_tab.force_refresh();
        self.sync_right_panel();
    }

    fn check_plugin_tab(&self, id: &str) -> Result<&PanelTab, String> {
        let tab = self
            .session
            .window()
            .right_panel
            .tab(id)
            .ok_or_else(|| format!("no side panel \"{id}\""))?;
        if tab.source == PanelSource::Builtin {
            return Err(format!(
                "side panel \"{id}\" is built in and cannot be closed"
            ));
        }
        Ok(tab)
    }

    /// The content of plugin tab `id`, which must be one of `kinds`.
    fn side_panel_mut(&mut self, id: &str, kinds: &[PanelKind]) -> Result<&mut SidePanel, String> {
        let tab = self
            .session
            .window()
            .right_panel
            .tab(id)
            .ok_or_else(|| format!("no side panel \"{id}\""))?;
        if tab.source == PanelSource::Builtin {
            return Err(format!("side panel \"{id}\" is built in"));
        }
        if !kinds.contains(&tab.kind) {
            let want = kinds
                .iter()
                .map(|k| k.name())
                .collect::<Vec<_>>()
                .join(" or ");
            return Err(format!(
                "side panel \"{id}\" is a {}, not a {want}",
                tab.kind.name()
            ));
        }
        self.side_panel_by_id(id)
            .ok_or_else(|| format!("side panel \"{id}\" has no content yet"))
    }

    fn side_panel_by_id(&mut self, id: &str) -> Option<&mut SidePanel> {
        self.side_panels.iter_mut().find(|p| p.id == id)
    }

    /// Whether the page of html or chat tab `id` is scrolled to its end.
    /// True when it has no layout yet (new text then shows).
    fn side_page_at_bottom(&self, id: &str) -> bool {
        let Some(node) = self
            .side_panels
            .iter()
            .find(|p| p.id == id)
            .and_then(|p| p.page)
        else {
            return true;
        };
        let Some(r) = self.ui.rect(node) else {
            return true;
        };
        self.ui
            .widget::<HtmlSheetView>(node)
            .is_none_or(|w| w.at_bottom(r.h))
    }

    // ---- building and syncing ---------------------------------------------------

    /// Lays out the body of a new plugin tab (called by
    /// `sync_right_panel`).
    pub(super) fn build_side_panel(&mut self, body: NodeId, tab: &PanelTab) {
        let colors = self.session.doc.colors();
        let mut p = SidePanel::new(&tab.id, tab.kind, body);
        match tab.kind {
            PanelKind::Tree => {
                p.tree = Some(
                    self.ui
                        .add(
                            body,
                            "side_panel_tree",
                            LayoutStyle {
                                clip: true,
                                ..LayoutStyle::fill(Axis::Vertical)
                            },
                            TreeView::new().with_chevron_toggle(),
                        )
                        .expect("side panel body"),
                );
            }
            PanelKind::Html | PanelKind::Chat => {
                let is_chat = tab.kind == PanelKind::Chat;
                let page_style = LayoutStyle {
                    clip: true,
                    ..LayoutStyle::fill(Axis::Vertical)
                };
                p.page = Some(
                    self.ui
                        .add(
                            body,
                            "side_panel_html",
                            page_style,
                            HtmlSheetView::new(colors.background).with_focusable(!is_chat),
                        )
                        .expect("side panel body"),
                );
                if is_chat {
                    let name = format!("side-panel {}", tab.id);
                    let doc = self.session.create_output_panel(&name, true);
                    let markdown = self.session.resolve_syntax("Markdown");
                    if let Some(d) = self.session.document_mut(doc) {
                        if let Some(syntax) = markdown {
                            d.set_syntax_id(syntax);
                        }
                        // A message box, not a code view: undo (output
                        // panels have none), wrapped lines, no gutter.
                        d.view_mut().set_undo_limit(None);
                        if let Some(st) = d.settings() {
                            for (key, value) in [
                                ("gutter", false),
                                ("line_numbers", false),
                                ("word_wrap", true),
                                ("scroll_past_end", false),
                                ("highlight_line", false),
                            ] {
                                st.set(key, Value::Bool(value));
                            }
                        }
                        d.apply_settings();
                    }
                    let embed = Embed {
                        bg: Some(colors.background),
                    };
                    let node = self
                        .ui
                        .add(
                            body,
                            "side_panel_input",
                            LayoutStyle {
                                width: Length::Fill(1.0),
                                height: Length::Fixed(SIDE_INPUT_HEIGHT),
                                clip: true,
                                ..LayoutStyle::default()
                            },
                            embed,
                        )
                        .expect("side panel body");
                    p.input = Some(ChatInput {
                        doc,
                        name,
                        node,
                        frame: None,
                        sig: None,
                    });
                }
            }
        }
        self.side_panels.push(p);
    }

    /// Drops the content of plugin tabs that are gone (and their input
    /// documents).
    pub(super) fn retain_side_panels(&mut self, tabs: &[PanelTab]) {
        let mut gone = Vec::new();
        self.side_panels.retain(|p| {
            let keep = tabs.iter().any(|t| t.id == p.id);
            if !keep {
                gone.push(p.input.as_ref().map(|i| i.name.clone()));
            }
            keep
        });
        for name in gone.into_iter().flatten() {
            self.session.destroy_output_panel(&name);
        }
    }

    /// Applies the plugin tabs' content to their nodes: trees rebuilt when
    /// their items changed, pages rendered at the body's size, chat inputs
    /// laid out. Cheap when nothing changed.
    pub(super) fn sync_side_panels(&mut self) {
        let mut panels = std::mem::take(&mut self.side_panels);
        for p in &mut panels {
            if p.tree_dirty {
                self.rebuild_side_tree(p);
            }
            self.render_side_page(p);
            self.layout_side_input(p);
        }
        self.side_panels = panels;
    }

    fn rebuild_side_tree(&mut self, p: &mut SidePanel) {
        let Some(tree) = p.tree else { return };
        p.tree_dirty = false;
        // Folders the user collapsed stay collapsed.
        let collapsed: HashSet<u64> = match self.ui.widget::<TreeView>(tree) {
            Some(t) => p
                .shown_folders
                .iter()
                .copied()
                .filter(|f| !t.is_expanded(*f))
                .collect(),
            None => HashSet::new(),
        };
        p.ids.clear();
        let roots = tree_entries(&p.items, &mut p.ids);
        let folders = folder_rows(&p.items);
        if let Some(t) = self.ui.widget_mut::<TreeView>(tree) {
            t.set_roots(roots);
            for f in &folders {
                if collapsed.contains(f) {
                    t.collapse(*f);
                } else {
                    t.expand(*f);
                }
            }
            p.seen_sel = t.selected();
        }
        p.shown_folders = folders;
    }

    /// Renders the page of an html or chat tab when its source, its size or
    /// the scale changed; keeps it at the end when asked.
    fn render_side_page(&mut self, p: &mut SidePanel) {
        let Some(node) = p.page else { return };
        let Some(r) = self.ui.rect(node).filter(|r| r.w >= 1.0 && r.h >= 1.0) else {
            return;
        };
        let s = self.scale;
        let sig = (
            p.version,
            (r.w.round() as u32, r.h.round() as u32),
            s.to_bits(),
        );
        if p.page_sig == Some(sig) {
            return;
        }
        let pad = SHEET_PAD * s;
        let vars = self.session.doc.scheme().minihtml_vars();
        let bg = self.session.doc.colors().background;
        let sel = self.session.doc.colors().selection;
        let text = self.text.clone();
        let mut measurer;
        let m: &mut dyn TextMeasure = match &text {
            Some(t) => {
                measurer = t.borrow_mut();
                &mut *measurer
            }
            None => &mut MonoMeasure,
        };
        let layout = render_sheet(&p.html, r.w - 2.0 * pad, UI_FONT_SIZE * s, s, vars, m);
        let pin = std::mem::take(&mut p.pin);
        if let Some(w) = self.ui.widget_mut::<HtmlSheetView>(node) {
            w.set_layout(layout, bg, pad);
            if let Some(c) = sel {
                w.set_selection_color(c);
            }
            if pin {
                w.scroll_to_bottom(r.h);
            }
        }
        p.page_sig = Some(sig);
    }

    /// Lays out a chat's input document at its embed's size, when either
    /// changed.
    fn layout_side_input(&mut self, p: &mut SidePanel) {
        let Some(input) = p.input.as_mut() else {
            return;
        };
        let Some(r) = self
            .ui
            .rect(input.node)
            .filter(|r| r.w >= 1.0 && r.h >= 1.0)
        else {
            return;
        };
        let Some(metrics) = self.metrics.clone() else {
            return;
        };
        let size = (r.w.round() as u32, r.h.round() as u32);
        let cc = self
            .session
            .document(input.doc)
            .map_or(0, |d| d.view().buffer().change_count());
        let key = (cc, size, self.scale.to_bits());
        if input.sig == Some(key) && input.frame.is_some() {
            return;
        }
        let area = self
            .session
            .document(input.doc)
            .map_or(size, |d| d.text_area(size, self.scale));
        self.session.set_doc_layout_env(
            input.doc,
            Some(DocLayoutEnv {
                metrics: metrics.clone(),
                text: self.text.clone(),
                font: self.session.font().clone(),
                size_px: area,
                scale: self.scale,
            }),
        );
        let mut m = metrics.borrow_mut();
        input.frame = self
            .session
            .layout_doc(input.doc, size, self.scale, false, &mut *m);
        drop(m);
        input.sig = Some(key);
    }

    /// The chat inputs' embeds and frames, for the renderer (`editor_frames`).
    pub(super) fn side_input_frames(&self) -> Vec<(NodeId, &TextViewFrame)> {
        self.side_panels
            .iter()
            .filter_map(|p| {
                let i = p.input.as_ref()?;
                Some((i.node, i.frame.as_ref()?))
            })
            .collect()
    }

    // ---- focus and keys -----------------------------------------------------------

    /// The node that takes the focus when the right panel is shown: the
    /// Outline's tree, the plugin tab's main node, or its body.
    pub(super) fn right_panel_focus_target(&self) -> Option<NodeId> {
        if let Some(n) = self.outline_focus() {
            return Some(n);
        }
        let model = &self.session.window().right_panel;
        let tab = model.tabs.get(model.active_index())?;
        let p = self.side_panels.iter().find(|p| p.id == tab.id)?;
        match p.kind {
            PanelKind::Tree => p.tree,
            PanelKind::Html => p.page,
            PanelKind::Chat => p.input.as_ref().map(|i| i.node).or(p.page),
        }
        .or(Some(p.body))
    }

    /// The chat input document whose embed has the keyboard focus.
    pub(super) fn side_input_focus_doc(&self) -> Option<DocId> {
        let f = self.ui.focused()?;
        self.side_panels
            .iter()
            .find_map(|p| p.input.as_ref().filter(|i| i.node == f).map(|i| i.doc))
    }

    /// The chat input's node under the window point `pos`, if any.
    pub(super) fn side_input_node_at(&self, pos: Point) -> Option<NodeId> {
        let hit = self.ui.hit_test(pos)?;
        self.side_panels
            .iter()
            .filter_map(|p| p.input.as_ref())
            .map(|i| i.node)
            .find(|n| *n == hit)
    }

    /// A click in chat input `node` at window point `pos`: focuses it and
    /// puts the caret at the point (a drag does not select).
    pub(super) fn side_input_click(&mut self, node: NodeId, pos: Point) {
        let Some(r) = self.ui.rect(node) else {
            return;
        };
        let Some(metrics) = self.metrics.clone() else {
            return;
        };
        let Some(input) = self
            .side_panels
            .iter()
            .filter_map(|p| p.input.as_ref())
            .find(|i| i.node == node)
        else {
            return;
        };
        let doc = input.doc;
        if let Some(frame) = input.frame.as_ref() {
            let y = (pos.y - r.y).clamp(0.0, frame.size_px.1 as f32 - 1.0);
            let hit = metrics.borrow_mut().hit_test(frame, pos.x - r.x, y);
            if let Some(d) = self.session.document_mut(doc) {
                let buf = d.view().buffer();
                let at = match hit {
                    Some((i, col)) => buf.line_region(frame.lines[i].number).a + col,
                    None => buf.len(),
                };
                d.view_mut()
                    .set_selection(hl_selection::Selection::from_regions([Region::point(at)]));
            }
        }
        self.ui.set_focus(Some(node));
    }

    /// Keys for a plugin html page that has the keyboard focus (scrolling,
    /// select all, copy). True when the page used the key.
    pub(super) fn side_page_key(&mut self, press: &hl_keymap::KeyPress) -> bool {
        use crate::html_sheet::SheetKey;
        let Some(f) = self.ui.focused() else {
            return false;
        };
        let Some(node) = self
            .side_panels
            .iter()
            .find_map(|p| p.page.filter(|n| *n == f))
        else {
            return false;
        };
        let Some(h) = self.ui.rect(node).map(|r| r.h) else {
            return false;
        };
        let k = super::ui_key(press);
        let Some(w) = self.ui.widget_mut::<HtmlSheetView>(node) else {
            return false;
        };
        match w.key(k, h) {
            SheetKey::Ignored => false,
            SheetKey::Handled => true,
            SheetKey::Copy(text) => {
                if !text.is_empty() {
                    self.session.clipboard_set(text);
                }
                true
            }
        }
    }

    /// `side_panel_submit`: sends the focused chat input's text and clears
    /// it. Blank input is not sent.
    pub(super) fn side_panel_submit(&mut self) {
        let Some(doc) = self.side_input_focus_doc() else {
            return;
        };
        let Some(panel) = self
            .side_panels
            .iter()
            .find(|p| p.input.as_ref().is_some_and(|i| i.doc == doc))
        else {
            return;
        };
        let tok = self
            .session
            .window()
            .right_panel
            .tab(&panel.id)
            .and_then(|t| t.tokens.submit);
        let Some(d) = self.session.document_mut(doc) else {
            return;
        };
        let text = d.view().buffer().text();
        if text.trim().is_empty() {
            return;
        }
        let len = d.view().buffer().len();
        d.view_mut().edit_replace(Region::new(0, len), "");
        if let Some(tok) = tok {
            self.queue_plugin_callback(tok, json!([text]));
        }
    }

    // ---- actions and selection --------------------------------------------------

    /// Handles the actions of plugin tabs' nodes: tree rows (`open_file`)
    /// and page links (`html_sheet_navigate`). True when it handled `a`.
    pub(super) fn side_panel_action(&mut self, a: &Action) -> bool {
        let Some(p) = self
            .side_panels
            .iter()
            .find(|p| p.tree == Some(a.source) || p.page == Some(a.source))
        else {
            return false;
        };
        let (id, tree) = (p.id.clone(), p.tree);
        let tok = self
            .session
            .window()
            .right_panel
            .tab(&id)
            .map(|t| t.tokens)
            .unwrap_or_default();
        if Some(a.source) == tree {
            if a.command != "open_file" {
                return true;
            }
            let Some(row) = a.args.get("id").and_then(Value::as_u64) else {
                return true;
            };
            let transient = a.args.get("transient").and_then(Value::as_bool) == Some(true);
            let Some(p) = self.side_panels.iter_mut().find(|p| p.id == id) else {
                return true;
            };
            p.seen_sel = Some(row);
            let Some(item) = p.ids.get(&row).cloned() else {
                return true;
            };
            let how = if transient { "preview" } else { "open" };
            if let Some(t) = tok.select {
                self.queue_plugin_callback(t, json!([item, how]));
            }
            return true;
        }
        if a.command == "html_sheet_navigate" {
            let href = a.args.get("href").and_then(Value::as_str).unwrap_or("");
            if let Some((name, args)) = parse_subl_href(href) {
                self.run_command(&name, &args);
            } else if let Some(t) = tok.navigate {
                self.queue_plugin_callback(t, json!([href]));
            }
        }
        true
    }

    /// After input: a row the user selected in a plugin tree (arrow keys
    /// select without an action) fires `select_token` as a preview.
    pub(super) fn side_panel_selection_changed(&mut self) {
        let mut fire = Vec::new();
        for p in &mut self.side_panels {
            let Some(tree) = p.tree else { continue };
            let sel = self
                .ui
                .widget::<TreeView>(tree)
                .and_then(TreeView::selected);
            if sel == p.seen_sel {
                continue;
            }
            p.seen_sel = sel;
            if let Some(item) = sel.and_then(|s| p.ids.get(&s).cloned()) {
                fire.push((p.id.clone(), item));
            }
        }
        for (id, item) in fire {
            let tok = self
                .session
                .window()
                .right_panel
                .tab(&id)
                .and_then(|t| t.tokens.select);
            if let Some(t) = tok {
                self.queue_plugin_callback(t, json!([item, "preview"]));
            }
        }
    }

    /// Closes plugin tab `id` from its close button: fires `close_token`
    /// and removes the tab. Built-in tabs are not closed.
    pub(crate) fn side_panel_closed_by_user(&mut self, id: &str) {
        let Ok(tab) = self.check_plugin_tab(id) else {
            return;
        };
        let tok = tab.tokens.close;
        self.session.window_mut().right_panel.remove_plugin_tab(id);
        self.sync_right_panel();
        if let Some(t) = tok {
            self.queue_plugin_callback(t, json!([]));
        }
    }

    /// The chat input's document of panel `id` (tests).
    #[cfg(test)]
    pub(crate) fn side_input_doc(&self, id: &str) -> Option<DocId> {
        self.side_panels
            .iter()
            .find(|p| p.id == id)?
            .input
            .as_ref()
            .map(|i| i.doc)
    }

    /// Fires a UI action from the node of plugin tab `id` (its tree, or its
    /// page for `html_sheet_navigate`), as the widgets would (tests).
    #[cfg(test)]
    pub(crate) fn side_panel_test_action(&mut self, id: &str, command: &str, args: Value) {
        let node = self
            .side_panels
            .iter()
            .find(|p| p.id == id)
            .and_then(|p| p.tree.or(p.page))
            .expect("a tree or page node");
        self.handle_action(Action {
            source: node,
            command: command.to_owned(),
            args,
        });
    }

    /// The outline providers: `(document, owning host)` (tests).
    #[cfg(test)]
    pub(crate) fn outline_providers_for_test(&self) -> Vec<(DocId, usize)> {
        self.outline_tab
            .providers
            .iter()
            .map(|(d, (host, _))| (*d, *host))
            .collect()
    }
}

/// The tree row id of item `item` (tests).
#[cfg(test)]
pub(crate) fn row_id_for_test(item: &str) -> u64 {
    fnv1a(item.as_bytes())
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::time::Instant;

    use hl_ui::MonoMeasure;
    use hl_ui::widgets::tree_view::TreeView;
    use serde_json::json;

    use super::*;
    use crate::paths::DataDirs;
    use crate::session::Session;
    use crate::window::PanelTokens;

    /// A shell over a two-line file in a temporary folder.
    fn shell() -> (tempfile::TempDir, Shell) {
        let t = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(t.path()).unwrap().join("proj");
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("a.txt");
        std::fs::write(&file, "abc\ndef\n").unwrap();
        let session = Session::with_args(
            DataDirs::at(t.path().join("data")),
            &[file],
            std::slice::from_ref(&root),
            false,
        )
        .unwrap();
        let mut sh = Shell::new(session);
        sh.set_gfx(
            Rc::new(RefCell::new(MonoMeasure)),
            Rc::new(RefCell::new(crate::shell::tests::Fake)),
        );
        sh.resize((1000, 700), 1.0);
        (t, sh)
    }

    #[test]
    fn the_chat_transcript_sits_above_a_four_line_input() {
        let (_t, mut sh) = shell();
        sh.side_panel_create(0, "chat", "Chat", PanelKind::Chat, PanelTokens::default())
            .unwrap();
        sh.side_panel_show("chat", false).unwrap();
        sh.side_panel_html("chat", "<p>hello</p>", false).unwrap();
        sh.paint();
        let p = sh.side_panels.iter().find(|p| p.id == "chat").unwrap();
        let page = sh.ui.rect(p.page.unwrap()).expect("transcript laid out");
        let input_node = p.input.as_ref().unwrap().node;
        let input = sh.ui.rect(input_node).expect("input laid out");
        assert!(page.h > 0.0 && input.h > 0.0);
        assert!(
            page.y + page.h <= input.y + 0.5,
            "transcript {page:?} above input {input:?}"
        );
        // A click in the input focuses it.
        let (x, y) = (input.x + 5.0, input.y + 5.0);
        sh.pointer_down(x, y, hl_ui::MouseButton::Left, hl_keymap::Modifiers::NONE);
        assert_eq!(sh.ui.focused(), Some(input_node));
        let expect = (SIDE_INPUT_HEIGHT * sh.scale).round();
        assert!((input.h - expect).abs() <= 1.0, "input is {} px", input.h);
        // The input has a frame to draw, and it is a real document.
        assert!(sh.editor_frames().iter().any(|(n, _)| *n == input_node));
        let doc = sh.side_input_doc("chat").expect("input document");
        // A message box: no gutter, wrapped lines, undo.
        let frame = sh
            .editor_frames()
            .into_iter()
            .find(|(n, _)| *n == input_node)
            .map(|(_, f)| f.gutter)
            .unwrap();
        let d = sh.session.document(doc).unwrap();
        assert!(!d.show_gutter(), "no gutter");
        assert!(d.view().settings().word_wrap, "wraps");
        assert!(!frame, "frame without a gutter");
        // Its input is not a listed panel or tab.
        assert!(sh.session.panel_names().is_empty());
    }

    #[test]
    fn a_tree_tab_lists_its_items_with_annotations_and_kinds() {
        let (_t, mut sh) = shell();
        sh.side_panel_create(0, "t", "T", PanelKind::Tree, PanelTokens::default())
            .unwrap();
        sh.side_panel_show("t", false).unwrap();
        let items = parse_items(&json!([
            {"id": "c", "label": "Cls", "kind": "class", "annotation": "2", "children": [
                {"id": "m", "label": "m", "kind": "method"}]},
            {"id": "x", "label": "x"}
        ]))
        .unwrap();
        sh.side_panel_set_tree("t", items).unwrap();
        sh.paint();
        let p = sh.side_panels.iter().find(|p| p.id == "t").unwrap();
        let tree = sh.ui.widget::<TreeView>(p.tree.unwrap()).unwrap();
        let rows: Vec<u64> = tree.visible_rows().iter().map(|(id, _)| *id).collect();
        assert_eq!(
            rows,
            vec![
                row_id_for_test("c"),
                row_id_for_test("m"),
                row_id_for_test("x")
            ],
            "folders start expanded"
        );
        assert_eq!(
            tree.node(row_id_for_test("c")).unwrap().entry.label,
            "Cls  2"
        );
        assert!(
            tree.node(row_id_for_test("m")).is_some(),
            "children are in the tree"
        );
    }

    #[test]
    fn an_outline_provider_replaces_the_syntax_outline_and_follows_regions() {
        let (_t, mut sh) = shell();
        let doc = sh.session.active_id();
        sh.session.window_mut().right_panel.show("outline");
        sh.sync_right_panel();
        sh.paint();
        let items = parse_items(&json!([
            {"id": "a", "label": "Alpha", "kind": "class", "region": [0, 3], "children": [
                {"id": "b", "label": "beta", "region": [4, 7]}]},
            {"id": "n", "label": "no region"}
        ]))
        .unwrap();
        sh.set_outline_provider(doc, 0, Some(items));
        for _ in 0..3 {
            sh.outline_update(Instant::now());
        }
        let nodes = sh.outline_tab.nodes.unwrap();
        let tree = sh.ui.widget::<TreeView>(nodes.tree).unwrap();
        let rows: Vec<u64> = tree.visible_rows().iter().map(|(id, _)| *id).collect();
        assert_eq!(rows[0], row_id_for_test("a"));
        assert_eq!(sh.outline_region(row_id_for_test("a")), Some(0..3));
        assert_eq!(sh.outline_region(row_id_for_test("b")), Some(4..7));
        assert_eq!(
            sh.outline_region(row_id_for_test("n")),
            None,
            "no region, no spot"
        );
        // Dropped: the provider's items go.
        sh.set_outline_provider(doc, 0, None);
        assert!(sh.outline_providers_for_test().is_empty());
    }
}
