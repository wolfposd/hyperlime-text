//! The window shell: lays the whole window out with `hl-ui` and routes input
//! between the UI tree and the embedded editor.
//!
//! ```text
//! window (vertical)
//! ├─ main row (horizontal)
//! │  ├─ sidebar_container ── sidebar_tree (TreeView; hidden without folders)
//! │  └─ editor column (vertical)
//! │     ├─ tabset_control (TabBar)
//! │     ├─ embed (the editor text view)
//! │     └─ find_panel (FindPanel; hidden until shown)
//! ├─ status_bar
//! └─ quick_panel (absolute overlay; only while shown)
//! ```
//!
//! # Frame loop
//!
//! The window system calls the input methods ([`Shell::pointer_down`],
//! [`Shell::key`], …), which convert them into `hl-ui` events and dispatch
//! them to the [`Ui`] *first*. Widget [`Action`]s are run through the command
//! registry. Input the UI does not claim goes to the editor path (keymap,
//! commands, selection by mouse) when the editor has focus or the pointer is
//! over it. [`Shell::paint`] returns the UI display list; the editor's
//! [`TextViewFrame`] (built at the size of the embed rectangle) comes from
//! [`Shell::editor_frame`] and is drawn into the embed by the renderer.
//!
//! # Coordinates
//!
//! The editor frame lives in local coordinates `(0, 0)..embed size`. Mouse
//! positions are window coordinates in physical pixels and are translated by
//! the embed rectangle's (rounded) origin before they reach the frame logic.
//!
//! The shell is independent of winit and the GPU: text measurement comes from
//! two shared handles ([`Shell::set_gfx`]), so tests drive it with fakes.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use hl_fuzzy::Matcher as FuzzyMatcher;
use hl_keymap::{Key, KeyPress, Modifiers, display_chord};
use hl_render::TextViewFrame;
use hl_selection::Selection;
use hl_style::{Rgba, ViewColors};
use hl_text::Region;
use hl_ui::widgets::find_panel::{FindMode, FindPanel};
use hl_ui::widgets::quick_panel::{QuickPanel, QuickPanelItem};
use hl_ui::widgets::status_bar::StatusBar;
use hl_ui::widgets::tab_bar::{Tab, TabBar};
use hl_ui::widgets::text_line::TextLine;
use hl_ui::widgets::tree_view::{Entry, TreeView};
use hl_ui::widgets::{Container, Embed};
use hl_ui::{
    Action, Axis, DisplayList, Event, KeyCode, KeyInput, LayoutEnv, LayoutStyle, Length, Mods,
    MouseButton, NodeId, Point, Size, TextMeasure, Ui,
};
use serde_json::{Value, json};

use crate::app_event;
use crate::document::LayoutEnv as DocLayoutEnv;
use crate::files::{self, DirEntryInfo};
use crate::find_ops;
use crate::frame::{self, Metrics};
use crate::mouse::{
    AUTOSCROLL_TICK, ClickTracker, Drag, Granularity, autoscroll_delta, overshoot, unit_at,
};
use crate::session::{RunResult, Session};
use crate::theme::AppStyle;
use crate::window::DocId;

/// Logical width of the sidebar.
pub const SIDEBAR_WIDTH: f32 = 240.0;
/// Logical UI font size.
pub const UI_FONT_SIZE: f32 = 12.0;
/// Most files Goto Anything lists.
pub const GOTO_FILE_CAP: usize = 50_000;
/// How long a status message stays.
const MESSAGE_TIME: Duration = Duration::from_secs(4);

/// The node ids of the permanent parts of the window.
#[derive(Clone, Copy, Debug)]
struct Nodes {
    root: NodeId,
    sidebar: NodeId,
    tree: NodeId,
    tabs: NodeId,
    embed: NodeId,
    find: NodeId,
    status: NodeId,
}

/// What selecting a row of the open quick panel does.
#[derive(Clone, Debug, PartialEq)]
enum Target {
    Command(String, Value),
    Open(PathBuf),
    Doc(DocId),
    /// Go to a line of the current document, a file or a tab.
    Line {
        file: Option<Box<Target>>,
        line: usize,
    },
    Nothing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OverlayKind {
    Palette,
    Goto,
}

/// How Goto Anything reads its query.
#[derive(Clone, Debug, PartialEq, Eq)]
enum GotoQuery {
    /// Fuzzy file / tab names.
    Files,
    /// `:N` in the current file.
    Line(usize),
    /// `name:N`: line `N` of the file matching `name`.
    FileLine(String, usize),
    /// `@symbol`.
    Symbol,
    /// `#word`.
    Word,
}

fn parse_goto(q: &str) -> GotoQuery {
    if let Some(n) = q.strip_prefix(':') {
        return GotoQuery::Line(n.trim().parse().unwrap_or(1));
    }
    if q.starts_with('@') {
        return GotoQuery::Symbol;
    }
    if q.starts_with('#') {
        return GotoQuery::Word;
    }
    if let Some((file, n)) = q.rsplit_once(':')
        && !file.is_empty()
    {
        let n = n.trim();
        if n.is_empty() {
            return GotoQuery::FileLine(file.to_string(), 1);
        }
        if n.bytes().all(|b| b.is_ascii_digit())
            && let Ok(line) = n.parse()
        {
            return GotoQuery::FileLine(file.to_string(), line);
        }
    }
    if q.contains('@') || q.contains('#') {
        return GotoQuery::Symbol;
    }
    GotoQuery::Files
}

/// A file or tab Goto Anything can open.
#[derive(Clone, Debug)]
struct GotoEntry {
    label: String,
    target: Target,
}

struct Overlay {
    kind: OverlayKind,
    panel: NodeId,
    targets: Vec<Target>,
    /// Goto: the query the items were built for, and what they are.
    query: String,
    mode: GotoQuery,
    entries: Vec<GotoEntry>,
}

/// The sidebar's folder model.
#[derive(Default)]
struct TreeState {
    folders: Vec<PathBuf>,
    next_id: u64,
    paths: HashMap<u64, PathBuf>,
    /// What the OPEN FILES section currently shows: (doc, title, dirty).
    open_files: Vec<(DocId, String, bool)>,
    /// The active file last revealed in the tree.
    revealed: Option<PathBuf>,
}

/// Tree id of the OPEN FILES section. Its rows use `OPEN_FILES + doc id`,
/// far above the ids handed out for folder entries, so they never collide
/// and stay stable while folders are reloaded.
const OPEN_FILES: u64 = 1 << 62;

/// Editor-side input state (mouse, scroll, caret following).
struct EditorInput {
    mouse_pos: (f32, f32),
    clicks: ClickTracker,
    drag: Option<Drag>,
    autoscroll_last: Option<Instant>,
    last_ime: Option<(i32, i32)>,
}

/// The window shell. See the [module docs](self).
pub struct Shell {
    /// The documents and commands.
    pub session: Session,
    ui: Ui,
    n: Nodes,
    style: AppStyle,
    colors: ViewColors,
    text: Option<Rc<RefCell<dyn TextMeasure>>>,
    metrics: Option<Rc<RefCell<dyn Metrics>>>,
    size_px: (u32, u32),
    scale: f32,
    overlay: Option<Overlay>,
    tree: TreeState,
    ed: EditorInput,
    frame: Option<TextViewFrame>,
    follow: bool,
    message_deadline: Option<Instant>,
    goto_cache: Option<(Vec<PathBuf>, Vec<PathBuf>)>,
    /// The pattern currently outlined in the editor (find panel open).
    outline: Option<(String, hl_search::FindOptions)>,
}

impl std::fmt::Debug for Shell {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Shell")
            .field("session", &self.session)
            .finish_non_exhaustive()
    }
}

fn mods_from(m: Modifiers) -> Mods {
    Mods {
        shift: m.shift,
        ctrl: m.ctrl,
        alt: m.alt,
        super_: m.super_,
    }
}

/// The `hl-ui` key for a key press.
pub fn ui_key(press: &KeyPress) -> KeyInput {
    let code = match press.key {
        Key::Left => KeyCode::Left,
        Key::Right => KeyCode::Right,
        Key::Up => KeyCode::Up,
        Key::Down => KeyCode::Down,
        Key::Home => KeyCode::Home,
        Key::End => KeyCode::End,
        Key::PageUp => KeyCode::PageUp,
        Key::PageDown => KeyCode::PageDown,
        Key::Backspace => KeyCode::Backspace,
        Key::Delete => KeyCode::Delete,
        Key::Enter | Key::KeypadEnter => KeyCode::Enter,
        Key::Escape => KeyCode::Escape,
        Key::Tab => KeyCode::Tab,
        Key::Space => KeyCode::Char(' '),
        Key::Char(c) => KeyCode::Char(c),
        _ => KeyCode::Other,
    };
    KeyInput {
        code,
        mods: mods_from(press.mods),
    }
}

impl Shell {
    /// A window around `session`. Call [`set_gfx`](Self::set_gfx) and
    /// [`resize`](Self::resize) before painting.
    pub fn new(session: Session) -> Shell {
        let mut ui = Ui::new("window", Container);
        let root = ui.root();
        let main_row = ui
            .add(
                root,
                "main_row",
                LayoutStyle {
                    axis: Axis::Horizontal,
                    width: Length::Fill(1.0),
                    height: Length::Fill(1.0),
                    ..LayoutStyle::default()
                },
                Container,
            )
            .expect("root");
        let sidebar = ui
            .add(
                main_row,
                "sidebar_container",
                LayoutStyle {
                    axis: Axis::Vertical,
                    width: Length::Fixed(SIDEBAR_WIDTH),
                    height: Length::Fill(1.0),
                    clip: true,
                    ..LayoutStyle::default()
                },
                Container,
            )
            .expect("row");
        let tree = ui
            .add(
                sidebar,
                "sidebar_tree",
                LayoutStyle {
                    clip: true,
                    ..LayoutStyle::fill(Axis::Vertical)
                },
                TreeView::new(),
            )
            .expect("sidebar");
        let column = ui
            .add(
                main_row,
                "editor_column",
                LayoutStyle::fill(Axis::Vertical),
                Container,
            )
            .expect("row");
        let tabs = ui
            .add(
                column,
                "tabset_control",
                LayoutStyle {
                    width: Length::Fill(1.0),
                    height: Length::Fit,
                    clip: true,
                    ..LayoutStyle::default()
                },
                TabBar::new(),
            )
            .expect("column");
        let embed = ui
            .add(
                column,
                "editor_view",
                LayoutStyle::fill(Axis::Vertical),
                Embed::default(),
            )
            .expect("column");
        let find = FindPanel::build(&mut ui, column, FindMode::Find);
        ui.set_hidden(find, true);
        let status = StatusBar::build(&mut ui, root);
        ui.set_focus(Some(embed));
        let n = Nodes {
            root,
            sidebar,
            tree,
            tabs,
            embed,
            find,
            status,
        };
        let colors = session.doc.colors();
        let mut shell = Shell {
            session,
            ui,
            n,
            style: AppStyle::from_colors(&colors),
            colors,
            text: None,
            metrics: None,
            size_px: (1000, 700),
            scale: 1.0,
            overlay: None,
            tree: TreeState::default(),
            ed: EditorInput {
                mouse_pos: (0.0, 0.0),
                clicks: ClickTracker::default(),
                drag: None,
                autoscroll_last: None,
                last_ime: None,
            },
            frame: None,
            follow: true,
            message_deadline: None,
            goto_cache: None,
            outline: None,
        };
        if let Some(e) = shell.ui.widget_mut::<Embed>(embed) {
            e.bg = Some(colors.background);
        }
        shell
    }

    /// Hands the shell the UI text measurer and the editor's text metrics
    /// (the same renderers that draw).
    pub fn set_gfx(
        &mut self,
        text: Rc<RefCell<dyn TextMeasure>>,
        metrics: Rc<RefCell<dyn Metrics>>,
    ) {
        self.text = Some(text);
        self.metrics = Some(metrics);
        self.frame = None;
    }

    /// The window size in physical pixels and the scale factor.
    pub fn resize(&mut self, size_px: (u32, u32), scale: f32) {
        self.size_px = (size_px.0.max(1), size_px.1.max(1));
        self.scale = scale;
        self.ui.set_viewport(
            Size::new(self.size_px.0 as f32, self.size_px.1 as f32),
            scale,
            UI_FONT_SIZE,
        );
        self.frame = None;
    }

    /// The window title.
    pub fn title(&self) -> String {
        self.session.doc.title()
    }

    /// True once a command asked to quit.
    pub fn exit_requested(&self) -> bool {
        self.session.exit_requested()
    }

    /// Forget the built editor frame (the document or scroll changed).
    pub fn invalidate(&mut self) {
        self.frame = None;
    }

    // ---- layout and paint ---------------------------------------------------

    fn ensure_layout(&mut self) {
        self.sync_ui();
        if !self.ui.needs_layout() {
            return;
        }
        let Some(text) = self.text.clone() else {
            return;
        };
        let mut t = text.borrow_mut();
        self.ui.layout(&mut LayoutEnv {
            styles: &self.style,
            text: &mut *t,
        });
    }

    /// The editor's rectangle in window pixels (the embed node).
    #[cfg(test)]
    pub fn editor_rect(&mut self) -> Option<hl_ui::Rect> {
        self.ensure_layout();
        self.ui.rect(self.n.embed)
    }

    fn origin(&self) -> (f32, f32) {
        self.ui
            .rect(self.n.embed)
            .map_or((0.0, 0.0), |r| (r.x.round(), r.y.round()))
    }

    fn local(&self, pos: (f32, f32)) -> (f32, f32) {
        let (ox, oy) = self.origin();
        (pos.0 - ox, pos.1 - oy)
    }

    fn editor_size(&self) -> (u32, u32) {
        self.ui
            .rect(self.n.embed)
            .filter(|r| r.w >= 1.0 && r.h >= 1.0)
            .map_or(self.size_px, |r| (r.w.round() as u32, r.h.round() as u32))
    }

    /// Tells the active document how this window measures text (for
    /// wrap-aware motion).
    fn update_layout_env(&mut self) {
        self.ensure_layout();
        let Some(metrics) = self.metrics.clone() else {
            return;
        };
        let env = DocLayoutEnv {
            metrics,
            font: self.session.font().clone(),
            size_px: self.editor_size(),
            scale: self.scale,
        };
        self.session.doc.set_layout_env(Some(env));
    }

    /// The pattern to outline: the find panel's, when it is open on a find
    /// or replace mode with `highlight_matches` on.
    fn outline_spec(&self) -> Option<(String, hl_search::FindOptions)> {
        if !self.find_panel_visible()
            || FindPanel::mode(&self.ui, self.n.find) == Some(FindMode::FindInFiles)
        {
            return None;
        }
        let o = FindPanel::options(&self.ui, self.n.find);
        let pattern = FindPanel::pattern(&self.ui, self.n.find);
        if !o.highlight_matches || pattern.is_empty() {
            return None;
        }
        let opts = hl_search::FindOptions {
            regex: o.regex,
            case_sensitive: o.case_sensitive,
            whole_word: o.whole_word,
            ..hl_search::FindOptions::default()
        };
        Some((pattern, opts))
    }

    fn ensure_frame(&mut self) {
        self.ensure_layout();
        let spec = self.outline_spec();
        let same = match (&spec, &self.outline) {
            (Some((p, o)), Some((q, r))) => {
                p == q
                    && (o.regex, o.case_sensitive, o.whole_word)
                        == (r.regex, r.case_sensitive, r.whole_word)
            }
            (None, None) => true,
            _ => false,
        };
        if !same {
            self.session.doc.set_match_outline(spec.clone());
            self.outline = spec;
            self.frame = None;
        }
        if self.frame.is_some() {
            return;
        }
        let Some(metrics) = self.metrics.clone() else {
            return;
        };
        let size = self.editor_size();
        if size.0 == 0 || size.1 == 0 {
            return;
        }
        let follow = std::mem::take(&mut self.follow);
        let font = self.session.font().clone();
        let colors = self.session.doc.colors();
        let mut m = metrics.borrow_mut();
        let s = &mut self.session;
        self.frame = Some(s.doc.layout(
            size,
            self.scale,
            &font,
            &colors,
            &mut s.scroll,
            follow,
            &mut *m,
        ));
    }

    /// Lays everything out and returns the display list of the whole window
    /// (the editor is an embed; see [`editor_frame`](Self::editor_frame)).
    pub fn paint(&mut self) -> DisplayList {
        self.ensure_frame();
        self.ui.paint()
    }

    /// The editor's embed node and its frame, valid after [`paint`](Self::paint).
    pub fn editor_frame(&self) -> Option<(NodeId, &TextViewFrame)> {
        self.frame.as_ref().map(|f| (self.n.embed, f))
    }

    /// What to clear the window to.
    pub fn clear_color(&self) -> Rgba {
        self.style.chrome()
    }

    /// Like [`paint`](Self::paint) for snapshots: waits for the highlighter
    /// to deliver the visible lines first.
    pub fn paint_blocking(&mut self) -> DisplayList {
        self.ensure_frame();
        if self.session.doc.wait_highlighted() {
            self.frame = None;
            self.ensure_frame();
        }
        self.ui.paint()
    }

    // ---- model → UI ----------------------------------------------------------

    fn sync_ui(&mut self) {
        let colors = self.session.doc.colors();
        if colors != self.colors {
            self.colors = colors;
            self.style = AppStyle::from_colors(&colors);
            if let Some(e) = self.ui.widget_mut::<Embed>(self.n.embed) {
                e.bg = Some(colors.background);
            }
        }
        // Tabs.
        let tabs: Vec<Tab> = self
            .session
            .sheet_infos()
            .into_iter()
            .map(|i| {
                let t = Tab::new(i.id, i.title)
                    .with_dirty(i.dirty)
                    .with_transient(i.transient)
                    .with_selected(i.selected);
                match i.path {
                    Some(p) => t.with_tooltip(p.display().to_string()),
                    None => t,
                }
            })
            .collect();
        if self
            .ui
            .widget::<TabBar>(self.n.tabs)
            .is_some_and(|b| b.tabs() != tabs)
            && let Some(b) = self.ui.widget_mut::<TabBar>(self.n.tabs)
        {
            b.set_tabs(tabs);
        }
        // Status bar.
        let info = self.session.status_info();
        let stale = self.ui.widget::<StatusBar>(self.n.status).is_some_and(|s| {
            s.position() != info.position
                || s.indentation() != info.indentation
                || s.line_endings() != info.line_endings
                || s.encoding() != info.encoding
                || s.syntax() != info.syntax
        });
        if stale && let Some(s) = self.ui.widget_mut::<StatusBar>(self.n.status) {
            s.set_position(info.position);
            s.set_indentation(info.indentation);
            s.set_line_endings(info.line_endings);
            s.set_encoding(info.encoding);
            s.set_syntax(info.syntax);
        }
        // Sidebar.
        let shown = self.session.window().sidebar_shown();
        self.ui.set_hidden(self.n.sidebar, !shown);
        if self.tree.folders != self.session.window().folders {
            self.rebuild_tree();
        }
        self.sync_open_files();
        self.reveal_active_file();
    }

    /// Selects the active tab's file in the tree when it lies inside an
    /// open folder, loading and expanding the folders above it.
    fn reveal_active_file(&mut self) {
        // Folders are stored canonical; tabs may hold the path as typed.
        let Some(path) = self.session.doc.path().map(crate::session::canon) else {
            return;
        };
        if self.tree.revealed.as_ref() == Some(&path) {
            return;
        }
        self.tree.revealed = Some(path.clone());
        let Some(root) = self
            .tree
            .folders
            .iter()
            .filter(|f| path.starts_with(f))
            .max_by_key(|f| f.components().count())
            .cloned()
        else {
            return;
        };
        let Ok(rel) = path.strip_prefix(&root) else {
            return;
        };
        let mut chain = vec![root.clone()];
        let mut cur = root;
        for c in rel.components() {
            cur = cur.join(c);
            chain.push(cur.clone());
        }
        let id_of = |paths: &HashMap<u64, PathBuf>, p: &Path| {
            paths
                .iter()
                .find(|(_, q)| q.as_path() == p)
                .map(|(i, _)| *i)
        };
        let last = chain.len() - 1;
        for (i, p) in chain.iter().enumerate() {
            let Some(id) = id_of(&self.tree.paths, p) else {
                return;
            };
            if i == last {
                if let Some(t) = self.ui.widget_mut::<TreeView>(self.n.tree) {
                    t.reveal(id);
                }
                break;
            }
            let needs_load = self
                .ui
                .widget_mut::<TreeView>(self.n.tree)
                .is_some_and(|t| t.expand(id));
            if needs_load {
                self.load_folder(id);
            }
        }
    }

    fn set_message(&mut self, text: String) {
        if let Some(s) = self.ui.widget_mut::<StatusBar>(self.n.status) {
            s.set_message(text, MESSAGE_TIME);
        }
        self.message_deadline = Some(Instant::now() + MESSAGE_TIME);
    }

    /// The transient status message, if one shows.
    #[cfg(test)]
    pub fn status_message(&self) -> Option<&str> {
        self.ui
            .widget::<StatusBar>(self.n.status)
            .and_then(StatusBar::message)
    }

    /// Housekeeping for the event loop: auto-scroll while a drag selection
    /// is held outside the text, status message expiry. Returns whether to
    /// redraw and when to call again.
    pub fn tick(&mut self, now: Instant) -> Tick {
        let mut redraw = false;
        let mut next = None;
        if self.message_deadline.is_some_and(|d| now >= d) {
            self.message_deadline = None;
            if let Some(s) = self.ui.widget_mut::<StatusBar>(self.n.status) {
                s.tick(now);
            }
            redraw = true;
        }
        if let Some(d) = self.message_deadline {
            next = Some(d);
        }
        let outside = self.ed.drag.is_some() && {
            let (dx, dy) = self.pointer_overshoot();
            dx != 0.0 || dy != 0.0
        };
        if outside {
            let last = *self.ed.autoscroll_last.get_or_insert(now);
            if now.duration_since(last) >= AUTOSCROLL_TICK {
                self.ed.autoscroll_last = Some(now);
                self.autoscroll_step(now.duration_since(last));
                redraw = true;
            }
            let last = self.ed.autoscroll_last.unwrap_or(now);
            let at = last + AUTOSCROLL_TICK;
            next = Some(next.map_or(at, |n: Instant| n.min(at)));
        } else {
            self.ed.autoscroll_last = None;
        }
        Tick { redraw, next }
    }

    /// The OS asked us to open `paths` (Finder, Dock drop): each opens in a
    /// tab.
    pub fn open_files(&mut self, paths: &[PathBuf]) {
        self.session.open_files(paths);
        self.drain_session();
    }

    /// Picks up finished background work. True if a redraw is needed.
    pub fn poll_background(&mut self) -> bool {
        let opened = self.session.poll_background();
        self.drain_session();
        opened
    }

    // ---- sidebar ---------------------------------------------------------------

    /// Reloads settings after a change on disk; refreshes the sidebar and
    /// Goto Anything's file list if the exclude settings changed.
    pub fn reload_settings(&mut self) -> bool {
        let before = format!("{:?}", self.session.file_filter());
        let changed = self.session.reload_settings();
        if format!("{:?}", self.session.file_filter()) != before {
            self.goto_cache = None;
            self.rebuild_tree();
        }
        changed
    }

    fn dir_entries(&mut self, dir: &Path) -> Vec<Entry> {
        let root = self
            .tree
            .folders
            .iter()
            .filter(|f| dir.starts_with(f))
            .max_by_key(|f| f.components().count())
            .cloned()
            .unwrap_or_else(|| dir.to_path_buf());
        let filter = self.session.file_filter();
        let listing: Vec<DirEntryInfo> = files::read_dir_sorted(dir, &root, &filter)
            .unwrap_or_else(|e| {
                app_event::log(&format!("read {}: {e}", dir.display()));
                Vec::new()
            });
        listing
            .into_iter()
            .map(|e| {
                self.tree.next_id += 1;
                let id = self.tree.next_id;
                self.tree.paths.insert(id, e.path.clone());
                let entry = if e.is_dir {
                    Entry::folder(id, &e.name)
                } else {
                    Entry::file(id, &e.name)
                };
                entry.with_path(e.path.to_string_lossy())
            })
            .collect()
    }

    fn rebuild_tree(&mut self) {
        self.tree.folders = self.session.window().folders.clone();
        self.tree.paths.clear();
        self.tree.revealed = None;
        let mut roots = vec![
            Entry::folder(OPEN_FILES, "OPEN FILES")
                .with_attr("open_files")
                .with_children(self.open_file_entries()),
        ];
        let mut root_ids = vec![OPEN_FILES];
        for f in self.tree.folders.clone() {
            self.tree.next_id += 1;
            let id = self.tree.next_id;
            self.tree.paths.insert(id, f.clone());
            let name = f
                .file_name()
                .map_or_else(|| f.display().to_string(), |n| n.to_string_lossy().into());
            let children = self.dir_entries(&f);
            roots.push(
                Entry::folder(id, name)
                    .with_path(f.to_string_lossy())
                    .with_children(children),
            );
            root_ids.push(id);
        }
        if let Some(t) = self.ui.widget_mut::<TreeView>(self.n.tree) {
            t.set_roots(roots);
            for id in root_ids {
                t.expand(id);
            }
        }
    }

    fn open_file_entries(&self) -> Vec<Entry> {
        self.tree
            .open_files
            .iter()
            .map(|(doc, title, dirty)| {
                let e = Entry::file(OPEN_FILES + doc, title);
                if *dirty { e.with_attr("dirty") } else { e }
            })
            .collect()
    }

    /// Refresh the OPEN FILES section when tabs open, close, rename or get dirty.
    fn sync_open_files(&mut self) {
        let now: Vec<(DocId, String, bool)> = self
            .session
            .sheet_infos()
            .into_iter()
            .map(|i| (i.id, i.title, i.dirty))
            .collect();
        if now == self.tree.open_files {
            return;
        }
        self.tree.open_files = now;
        let entries = self.open_file_entries();
        let updated = self
            .ui
            .widget_mut::<TreeView>(self.n.tree)
            .is_some_and(|t| t.set_children(OPEN_FILES, entries));
        if !updated {
            // First sync: the section doesn't exist yet.
            self.rebuild_tree();
        }
    }

    fn load_folder(&mut self, id: u64) {
        let Some(path) = self.tree.paths.get(&id).cloned() else {
            return;
        };
        let children = self.dir_entries(&path);
        if let Some(t) = self.ui.widget_mut::<TreeView>(self.n.tree) {
            t.set_children(id, children);
        }
    }

    // ---- commands ---------------------------------------------------------------

    /// Runs a command: window and UI commands here, the rest in the session.
    pub fn run_command(&mut self, name: &str, args: &Value) -> RunResult {
        self.update_layout_env();
        let r = self.session.run_command(name, args);
        self.drain_session();
        r
    }

    fn drain_session(&mut self) {
        for (name, args) in self.session.take_shell_requests() {
            self.shell_command(&name, &args);
        }
        for m in self.session.take_messages() {
            self.set_message(m);
        }
        self.follow = true;
        self.frame = None;
    }

    fn shell_command(&mut self, name: &str, args: &Value) {
        match name {
            "show_overlay" => self.show_overlay(args),
            "hide_overlay" => self.hide_overlay(),
            "show_panel" => self.show_panel(args),
            "hide_panel" => self.hide_panel(),
            "toggle_side_bar" => {
                let w = self.session.window_mut();
                w.sidebar_visible = !w.sidebar_visible;
            }
            "slurp_find_string" => {
                let t = find_ops::slurp(&self.session.doc);
                if !t.is_empty() {
                    self.session.set_find_pattern(&t);
                    FindPanel::set_pattern(&mut self.ui, self.n.find, &t);
                }
            }
            "load_folder" => {
                if let Some(id) = args.get("id").and_then(Value::as_u64) {
                    self.load_folder(id);
                }
            }
            "context_menu" | "tab_context_menu" | "status_bar_menu" => {
                app_event::log(&format!("{name} {args} (menus are not implemented yet)"));
            }
            other => app_event::log(&format!("unhandled shell command {other}")),
        }
    }

    fn handle_action(&mut self, a: Action) {
        match a.command.as_str() {
            "quick_panel_select" => {
                if let Some(i) = a.args.get("index").and_then(Value::as_u64) {
                    self.overlay_select(i as usize);
                }
            }
            "quick_panel_cancel" => self.hide_overlay(),
            "open_file"
                if a.args.get("path").is_none()
                    && a.args
                        .get("id")
                        .and_then(Value::as_u64)
                        .is_some_and(|i| i > OPEN_FILES) =>
            {
                let id = a.args["id"].as_u64().unwrap_or_default() - OPEN_FILES;
                self.run_command("select_tab", &json!({ "id": id }));
            }
            "quick_panel_highlight" => {}
            "copy" | "cut" => {
                if let Some(t) = a.args.get("text").and_then(Value::as_str) {
                    self.session.clipboard_set(t.to_string());
                }
            }
            c => {
                let remember = matches!(
                    c,
                    "find_next" | "find_prev" | "find_all" | "replace_next" | "replace_all"
                );
                if remember && let Some(p) = a.args.get("pattern").and_then(Value::as_str) {
                    FindPanel::push_history(&mut self.ui, self.n.find, p);
                }
                self.run_command(c, &a.args);
            }
        }
    }

    /// Runs the actions widgets emitted and polls the panels until quiet.
    fn process_actions(&mut self) {
        for _ in 0..8 {
            let mut actions = self.ui.take_actions();
            if self.find_panel_visible() {
                actions.extend(FindPanel::sync(&mut self.ui, self.n.find));
            }
            self.sync_overlay();
            actions.extend(self.ui.take_actions());
            if actions.is_empty() {
                break;
            }
            for a in actions {
                self.handle_action(a);
            }
        }
    }

    // ---- find panel ---------------------------------------------------------------

    /// True while the find panel is shown.
    pub fn find_panel_visible(&self) -> bool {
        !self.ui.is_hidden(self.n.find)
    }

    fn show_panel(&mut self, args: &Value) {
        self.hide_overlay();
        let panel = args.get("panel").and_then(Value::as_str).unwrap_or("find");
        let (mode, incremental) = match panel {
            "find" => (FindMode::Find, false),
            "replace" => (FindMode::Replace, false),
            "find_in_files" => (FindMode::FindInFiles, false),
            "incremental_find" => (FindMode::Find, true),
            other => {
                app_event::log(&format!("panel {other} is not implemented yet"));
                return;
            }
        };
        let toggle = args.get("toggle").and_then(Value::as_bool).unwrap_or(false);
        if toggle
            && self.find_panel_visible()
            && FindPanel::mode(&self.ui, self.n.find) == Some(mode)
        {
            self.hide_panel();
            return;
        }
        FindPanel::set_mode(&mut self.ui, self.n.find, mode);
        FindPanel::set_incremental(&mut self.ui, self.n.find, incremental);
        let sel = find_ops::slurp(&self.session.doc);
        if !sel.is_empty() {
            FindPanel::set_pattern(&mut self.ui, self.n.find, &sel);
            self.session.set_find_pattern(&sel);
        } else {
            // Show the last pattern again when the field is empty.
            let last = self.session.find_state().pattern.clone();
            if FindPanel::pattern(&self.ui, self.n.find).is_empty() && !last.is_empty() {
                FindPanel::set_pattern(&mut self.ui, self.n.find, &last);
            }
        }
        self.ui.set_hidden(self.n.find, false);
        FindPanel::focus_find(&mut self.ui, self.n.find);
        self.frame = None;
    }

    fn hide_panel(&mut self) {
        self.ui.set_hidden(self.n.find, true);
        self.ui.set_focus(Some(self.n.embed));
        self.frame = None;
    }

    // ---- quick panel ---------------------------------------------------------------

    /// True while the command palette or Goto Anything is shown.
    #[cfg(test)]
    pub fn overlay_visible(&self) -> bool {
        self.overlay.is_some()
    }

    /// The rows the open overlay lists right now (filtered, best first).
    #[cfg(test)]
    pub fn overlay_rows(&self) -> Vec<String> {
        let Some(o) = &self.overlay else {
            return Vec::new();
        };
        self.ui
            .widget::<QuickPanel>(o.panel)
            .map(|p| {
                p.filtered_indices()
                    .into_iter()
                    .map(|i| p.items()[i].trigger.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    fn hide_overlay(&mut self) {
        if let Some(o) = self.overlay.take() {
            self.ui.remove(o.panel);
            self.ui.set_focus(Some(self.n.embed));
            self.frame = None;
        }
    }

    fn show_overlay(&mut self, args: &Value) {
        let which = args
            .get("overlay")
            .and_then(Value::as_str)
            .unwrap_or("command_palette");
        let kind = match which {
            "command_palette" => OverlayKind::Palette,
            "goto" => OverlayKind::Goto,
            other => {
                app_event::log(&format!("overlay {other} is not implemented yet"));
                return;
            }
        };
        if self.overlay.as_ref().is_some_and(|o| o.kind == kind) && kind == OverlayKind::Palette {
            self.hide_overlay();
            return;
        }
        self.hide_overlay();
        let initial = args
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        match kind {
            OverlayKind::Palette => self.open_palette(),
            OverlayKind::Goto => self.open_goto(&initial),
        }
    }

    fn open_palette(&mut self) {
        let platform = self.session.platform();
        let mut items = Vec::new();
        let mut targets = Vec::new();
        for e in self.session.palette_entries() {
            let mut item = QuickPanelItem::new(&e.caption);
            if let Some(chord) = self
                .session
                .keymap()
                .bindings_for(&e.command, &e.args)
                .first()
            {
                item = item.with_annotation(display_chord(chord, platform));
            }
            items.push(item);
            targets.push(Target::Command(e.command, e.args));
        }
        self.open_overlay(
            Overlay {
                kind: OverlayKind::Palette,
                panel: self.n.root,
                targets,
                query: String::new(),
                mode: GotoQuery::Files,
                entries: Vec::new(),
            },
            QuickPanel::new(items),
            "",
            "Type a command",
        );
    }

    /// The label of `path` for Goto Anything: relative to its open folder.
    fn path_label(&self, path: &Path) -> String {
        let folders = &self.session.window().folders;
        let path = &crate::session::canon(path);
        for f in folders {
            if let Ok(rel) = path.strip_prefix(f) {
                let rel = rel.to_string_lossy();
                return if folders.len() > 1 {
                    let name = f
                        .file_name()
                        .map_or_else(String::new, |n| format!("{}/", n.to_string_lossy()));
                    format!("{name}{rel}")
                } else {
                    rel.into_owned()
                };
            }
        }
        path.to_string_lossy().into_owned()
    }

    fn goto_entries(&mut self) -> Vec<GotoEntry> {
        let folders = self.session.window().folders.clone();
        let files = match &self.goto_cache {
            Some((key, files)) if *key == folders => files.clone(),
            _ => {
                let files = files::list_files(&folders, GOTO_FILE_CAP, &self.session.file_filter());
                self.goto_cache = Some((folders, files.clone()));
                files
            }
        };
        let mut out = Vec::new();
        let mut seen = Vec::new();
        for id in self.session.doc_ids() {
            let Some(d) = self.session.document(id) else {
                continue;
            };
            match d.path() {
                Some(p) => {
                    seen.push(p.to_path_buf());
                    out.push(GotoEntry {
                        label: self.path_label(p),
                        target: Target::Doc(id),
                    });
                }
                None => out.push(GotoEntry {
                    label: d.name(),
                    target: Target::Doc(id),
                }),
            }
        }
        let seen: std::collections::HashSet<PathBuf> = seen
            .into_iter()
            .map(|p| std::fs::canonicalize(&p).unwrap_or(p))
            .collect();
        for f in files {
            if seen.contains(&std::fs::canonicalize(&f).unwrap_or_else(|_| f.clone())) {
                continue;
            }
            out.push(GotoEntry {
                label: self.path_label(&f),
                target: Target::Open(f),
            });
        }
        out
    }

    fn goto_items(entries: &[GotoEntry]) -> (Vec<QuickPanelItem>, Vec<Target>) {
        entries
            .iter()
            .map(|e| (QuickPanelItem::new(&e.label), e.target.clone()))
            .unzip()
    }

    fn open_goto(&mut self, initial: &str) {
        let entries = self.goto_entries();
        let (items, targets) = Self::goto_items(&entries);
        self.open_overlay(
            Overlay {
                kind: OverlayKind::Goto,
                panel: self.n.root,
                targets,
                query: String::new(),
                mode: GotoQuery::Files,
                entries,
            },
            QuickPanel::new(items).with_path_matching(true),
            initial,
            "Go to file, @symbol or :line",
        );
    }

    fn open_overlay(
        &mut self,
        mut overlay: Overlay,
        panel: QuickPanel,
        initial: &str,
        placeholder: &str,
    ) {
        let w = self.size_px.0 as f32 / self.scale;
        let node = QuickPanel::build_with(
            &mut self.ui,
            self.n.root,
            QuickPanel::top_centre(w),
            panel.with_max_rows(10),
            placeholder,
        );
        overlay.panel = node;
        if !initial.is_empty()
            && let Some(input) = self.ui.children(node).first().copied()
            && let Some(t) = self.ui.widget_mut::<TextLine>(input)
        {
            t.set_text(initial);
        }
        self.overlay = Some(overlay);
        // Lay out once so the panel's chrome is known, then fit its height.
        self.ensure_layout();
        QuickPanel::sync(&mut self.ui, node);
        self.sync_overlay();
        self.frame = None;
    }

    /// Re-reads the query of Goto Anything and rebuilds its rows when the
    /// syntax changed (`:12`, `name:12`, `@sym`).
    fn sync_overlay(&mut self) {
        let Some(panel) = self.overlay.as_ref().map(|o| o.panel) else {
            return;
        };
        if !self.ui.contains(panel) {
            self.overlay = None;
            return;
        }
        let first = QuickPanel::sync(&mut self.ui, panel);
        if let Some(a) = first {
            self.ui.emit(a.source, a.command, a.args);
        }
        let Some(o) = &self.overlay else { return };
        if o.kind != OverlayKind::Goto {
            return;
        }
        let q = self
            .ui
            .widget::<QuickPanel>(panel)
            .map(|p| p.query().to_string())
            .unwrap_or_default();
        if q == o.query {
            return;
        }
        let mode = parse_goto(&q);
        let rebuild = mode != o.mode || mode != GotoQuery::Files;
        let entries = o.entries.clone();
        if let Some(o) = &mut self.overlay {
            o.query = q.clone();
        }
        if !rebuild {
            return;
        }
        let (items, targets) = match &mode {
            GotoQuery::Files => Self::goto_items(&entries),
            GotoQuery::Line(n) => (
                vec![QuickPanelItem::new(&q).with_details([format!("Go to line {n}")])],
                vec![Target::Line {
                    file: None,
                    line: *n,
                }],
            ),
            GotoQuery::FileLine(file, n) => {
                let mut m = FuzzyMatcher::for_paths();
                let ranked = m.rank(file, &entries, |e| e.label.as_str(), 30);
                ranked
                    .into_iter()
                    .map(|r| {
                        (
                            QuickPanelItem::new(format!("{}:{n}", r.item.label)),
                            Target::Line {
                                file: Some(Box::new(r.item.target.clone())),
                                line: *n,
                            },
                        )
                    })
                    .unzip()
            }
            GotoQuery::Symbol => (
                vec![QuickPanelItem::new(&q).with_details(["Symbol search is not yet supported"])],
                vec![Target::Nothing],
            ),
            GotoQuery::Word => (
                vec![QuickPanelItem::new(&q).with_details(["Word search is not yet supported"])],
                vec![Target::Nothing],
            ),
        };
        if let Some(o) = &mut self.overlay {
            o.mode = mode;
            o.targets = targets;
        }
        if let Some(p) = self.ui.widget_mut::<QuickPanel>(panel) {
            p.set_items(items);
        }
        if let Some(a) = QuickPanel::sync(&mut self.ui, panel) {
            self.ui.emit(a.source, a.command, a.args);
        }
    }

    fn overlay_select(&mut self, index: usize) {
        let Some(target) = self
            .overlay
            .as_ref()
            .and_then(|o| o.targets.get(index))
            .cloned()
        else {
            return;
        };
        self.hide_overlay();
        self.run_target(&target);
    }

    fn run_target(&mut self, t: &Target) {
        match t {
            Target::Command(name, args) => {
                self.run_command(name, args);
            }
            Target::Open(p) => {
                self.session.open_path(p);
                self.drain_session();
            }
            Target::Doc(id) => {
                self.session.activate(*id);
                self.drain_session();
            }
            Target::Line { file, line } => {
                if let Some(f) = file {
                    self.run_target(f);
                }
                self.goto_line(*line);
            }
            Target::Nothing => {}
        }
    }

    fn goto_line(&mut self, line: usize) {
        let doc = &mut self.session.doc;
        let (pt, _) = {
            let buf = doc.view().buffer();
            let l = line
                .saturating_sub(1)
                .min(buf.line_count().saturating_sub(1));
            (buf.text_point(l, 0), l)
        };
        doc.view_mut()
            .set_selection(Selection::from_regions([Region::point(pt)]));
        self.follow = true;
        self.frame = None;
    }

    // ---- input: pointer ---------------------------------------------------------------

    fn editor_focused(&self) -> bool {
        self.ui.focused().is_none_or(|f| f == self.n.embed)
    }

    /// The pointer moved to `(x, y)` (physical px).
    pub fn pointer_moved(&mut self, x: f32, y: f32) {
        self.ensure_layout();
        self.ed.mouse_pos = (x, y);
        self.ui.dispatch(&Event::PointerMove(Point::new(x, y)));
        self.process_actions();
        if self.ed.drag.is_some() {
            self.mouse_drag();
        }
    }

    /// The pointer left the window.
    pub fn pointer_left(&mut self) {
        self.ui.dispatch(&Event::PointerLeave);
    }

    /// True if the pointer at `(x, y)` is over the editor (text cursor).
    pub fn over_editor(&self, x: f32, y: f32) -> bool {
        self.ui.hit_test(Point::new(x, y)) == Some(self.n.embed)
    }

    fn in_overlay(&self, pos: Point) -> bool {
        let Some(o) = &self.overlay else { return false };
        let mut cur = self.ui.hit_test(pos);
        while let Some(n) = cur {
            if n == o.panel {
                return true;
            }
            cur = self.ui.parent(n);
        }
        false
    }

    /// A mouse button went down at `(x, y)`.
    pub fn pointer_down(&mut self, x: f32, y: f32, button: MouseButton, mods: Modifiers) {
        self.ensure_layout();
        self.ed.mouse_pos = (x, y);
        let pos = Point::new(x, y);
        let clicks = self.ed.clicks.register(Instant::now(), (x, y)).min(255) as u8;
        if self.overlay.is_some() && !self.in_overlay(pos) {
            // A click outside the quick panel dismisses it.
            self.hide_overlay();
            return;
        }
        let over_editor = self.over_editor(x, y);
        self.ui.dispatch(&Event::PointerDown {
            pos,
            button,
            clicks,
            mods: mods_from(mods),
        });
        self.process_actions();
        if over_editor && button == MouseButton::Left {
            self.editor_mouse_down(mods_from(mods), u32::from(clicks));
        }
    }

    /// A mouse button went up.
    pub fn pointer_up(&mut self, x: f32, y: f32, button: MouseButton, mods: Modifiers) {
        self.ensure_layout();
        self.ui.dispatch(&Event::PointerUp {
            pos: Point::new(x, y),
            button,
            mods: mods_from(mods),
        });
        self.process_actions();
        if button == MouseButton::Left {
            self.end_drag();
        }
    }

    /// Stop any drag selection (button released or focus lost).
    pub fn end_drag(&mut self) {
        self.ed.drag = None;
        self.ed.autoscroll_last = None;
    }

    /// Wheel or trackpad scroll over `(x, y)`; positive `dy` scrolls towards
    /// the top of the content (winit's convention).
    pub fn scroll(&mut self, x: f32, y: f32, dx: f32, dy: f32) {
        self.ensure_layout();
        let pos = Point::new(x, y);
        let handled = self.ui.dispatch(&Event::Scroll {
            pos,
            delta: Point::new(-dx, -dy),
        });
        self.process_actions();
        if !handled && self.over_editor(x, y) {
            self.session.scroll.0 -= dx;
            self.session.scroll.1 -= dy;
            self.frame = None;
        }
    }

    /// Scroll the editor by line-based wheel steps: `lines` of text lines.
    pub fn line_height_px(&self) -> f32 {
        frame::line_height(self.session.font(), self.scale)
    }

    // ---- input: editor mouse -----------------------------------------------------------

    /// Buffer position under an editor-local point.
    fn point_at(&mut self, x: f32, y: f32) -> Option<usize> {
        self.ensure_frame();
        let frame = self.frame.as_ref()?;
        let m = self.metrics.as_ref()?;
        let y = y.clamp(0.0, frame.size_px.1 as f32 - 1.0);
        let buf = self.session.doc.view().buffer();
        let hit = m.borrow_mut().hit_test(frame, x, y);
        Some(match hit {
            Some((i, col)) => buf.line_region(frame.lines[i].number).a + col,
            None => buf.len(),
        })
    }

    fn set_regions(&mut self, regions: Vec<Region>) {
        self.session
            .doc
            .view_mut()
            .set_selection(Selection::from_regions(regions));
        self.frame = None;
    }

    fn set_preedit(&mut self, preedit: Option<frame::Preedit>) {
        if self.session.doc.has_preedit() == preedit.is_some() && preedit.is_none() {
            return;
        }
        self.session.doc.set_preedit(preedit);
        self.follow = true;
        self.ed.last_ime = None;
        self.frame = None;
    }

    fn editor_mouse_down(&mut self, mods: Mods, count: u32) {
        // Clicking commits the composition in native editors; here it is
        // dropped, so hit-testing never sees spliced text.
        self.set_preedit(None);
        let (x, y) = self.local(self.ed.mouse_pos);
        let Some(p) = self.point_at(x, y) else { return };
        let gran = Granularity::for_count(count);
        let view = self.session.doc.view();
        let seps = view.settings().word_separators.clone();
        let existing: Vec<Region> = view.selection().iter().collect();
        let drag = if mods.primary() {
            Drag {
                base: existing,
                anchor: unit_at(view.buffer(), &seps, gran, p),
                gran,
            }
        } else if mods.shift && count == 1 && !existing.is_empty() {
            let mut base = existing;
            let last = base.pop().expect("non-empty");
            Drag {
                base,
                anchor: Region::point(last.a),
                gran,
            }
        } else {
            Drag {
                base: Vec::new(),
                anchor: unit_at(view.buffer(), &seps, gran, p),
                gran,
            }
        };
        let regions = drag.regions_at(view.buffer(), &seps, p);
        self.ed.drag = Some(drag);
        self.set_regions(regions);
    }

    fn gutter_width(&mut self) -> f32 {
        self.ensure_frame();
        match (self.frame.as_ref(), self.metrics.as_ref()) {
            (Some(f), Some(m)) => m.borrow_mut().gutter_width_px(f),
            _ => 0.0,
        }
    }

    fn mouse_drag(&mut self) {
        let Some(drag) = self.ed.drag.clone() else {
            return;
        };
        let (x, y) = self.local(self.ed.mouse_pos);
        let gutter = self.gutter_width();
        let w = self.editor_size().0 as f32;
        let x = x.clamp(gutter, (w - 1.0).max(gutter));
        let Some(p) = self.point_at(x, y) else { return };
        let view = self.session.doc.view();
        let regions = drag.regions_at(view.buffer(), &view.settings().word_separators, p);
        if regions != view.selection().iter().collect::<Vec<_>>() {
            self.set_regions(regions);
        }
    }

    /// `(dx, dy)`: how far the pointer is outside the text area.
    fn pointer_overshoot(&mut self) -> (f32, f32) {
        let gutter = self.gutter_width();
        let (w, h) = self.editor_size();
        let (x, y) = self.local(self.ed.mouse_pos);
        let dx = if self.session.doc.view().settings().word_wrap {
            0.0
        } else {
            overshoot(x, gutter, w as f32)
        };
        (dx, overshoot(y, 0.0, h as f32))
    }

    fn autoscroll_step(&mut self, dt: Duration) {
        let (dx, dy) = self.pointer_overshoot();
        let (sx, sy) = (
            autoscroll_delta(dx, self.scale, dt),
            autoscroll_delta(dy, self.scale, dt),
        );
        if sx == 0.0 && sy == 0.0 {
            return;
        }
        self.session.scroll.0 += sx;
        self.session.scroll.1 += sy;
        self.frame = None;
        self.mouse_drag();
    }

    /// Where the IME candidate window goes: `(x, y, line height)` of the
    /// caret in window pixels, while the editor has focus.
    pub fn ime_area(&mut self) -> Option<(f32, f32, f32)> {
        if !self.editor_focused() {
            return None;
        }
        self.ensure_frame();
        let frame = self.frame.as_ref()?;
        let (line, col) = self.session.doc.caret_display();
        let l = frame::caret_row(frame, line, col)?;
        let lh = frame::line_height(self.session.font(), frame.scale_factor);
        let x = self
            .metrics
            .as_ref()?
            .borrow_mut()
            .x_for_col(frame, &frame.lines[l], col);
        let y = l as f32 * lh - frame.scroll_px.1;
        let (ox, oy) = self.origin();
        let key = ((ox + x) as i32, (oy + y) as i32);
        if self.ed.last_ime == Some(key) {
            return None;
        }
        self.ed.last_ime = Some(key);
        Some((ox + x, oy + y, lh))
    }

    /// Set (or clear) the IME composition text at the carets.
    pub fn set_ime_preedit(&mut self, preedit: Option<frame::Preedit>) {
        if self.editor_focused() {
            self.set_preedit(preedit);
        }
    }

    // ---- input: keys -----------------------------------------------------------------

    /// A key press. `text` is what the key would type (for unbound keys).
    /// Returns true if the press was used.
    pub fn key(&mut self, press: KeyPress, text: Option<&str>) -> bool {
        self.ensure_layout();
        self.update_layout_env();
        if !self.editor_focused() {
            let k = ui_key(&press);
            if k.code == KeyCode::Char('v')
                && k.mods.primary()
                && let Some(f) = self.ui.focused()
                && self.ui.widget::<TextLine>(f).is_some()
            {
                let t = self.session.clipboard_get().replace(['\n', '\r'], " ");
                if let Some(tl) = self.ui.widget_mut::<TextLine>(f) {
                    tl.insert_text(&t);
                }
                self.process_actions();
                return true;
            }
            if self.ui.dispatch(&Event::Key(k)) {
                self.process_actions();
                return true;
            }
            if let Some(t) = text.and_then(|t| {
                crate::keymap::insertable_text(self.session.platform(), press.mods, t)
            }) && self.ui.dispatch(&Event::Text(t.to_string()))
            {
                self.process_actions();
                return true;
            }
        } else if press.key == Key::Escape
            && press.mods == Modifiers::NONE
            && self.find_panel_visible()
        {
            self.hide_panel();
            return true;
        }
        let outcome = self.session.handle_press(press);
        self.drain_session();
        self.process_actions();
        match outcome {
            crate::session::KeyOutcome::Ran
            | crate::session::KeyOutcome::Pending
            | crate::session::KeyOutcome::Consumed => true,
            crate::session::KeyOutcome::Unbound => {
                if self.editor_focused()
                    && let Some(t) = text.and_then(|t| {
                        crate::keymap::insertable_text(self.session.platform(), press.mods, t)
                    })
                {
                    let t = t.to_string();
                    self.run_command("insert", &json!({ "characters": t }));
                    return true;
                }
                false
            }
        }
    }

    /// Committed text (IME): into the focused widget or the editor.
    pub fn commit_text(&mut self, text: &str) {
        self.ensure_layout();
        if self.editor_focused() {
            self.set_preedit(None);
            self.run_command("insert", &json!({ "characters": text }));
        } else {
            self.ui.dispatch(&Event::Text(text.to_string()));
            self.process_actions();
        }
    }

    /// Feeds `text` to the focused widget as typed input (snapshot `--type`).
    pub fn type_text(&mut self, text: &str) {
        self.ensure_layout();
        self.commit_text(text);
    }

    /// Window focus was lost.
    pub fn focus_lost(&mut self) {
        self.set_preedit(None);
        self.end_drag();
    }
}

/// What [`Shell::tick`] found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tick {
    /// The window needs a redraw.
    pub redraw: bool,
    /// When to call [`Shell::tick`] again, if something is pending.
    pub next: Option<Instant>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::DataDirs;
    use hl_render::{FrameLine, WrapRows};
    use hl_resources::Platform;
    use hl_ui::MonoMeasure;
    use hl_ui::widgets::tree_view::TreeView;

    /// Fixed-pitch metrics: 8 px per column after a 40 px gutter, 20 px lines.
    struct Fake;
    impl Metrics for Fake {
        fn x_for_col(&mut self, f: &TextViewFrame, _l: &FrameLine, col: usize) -> f32 {
            40.0 + col as f32 * 8.0 - f.scroll_px.0
        }
        fn gutter_width_px(&mut self, _f: &TextViewFrame) -> f32 {
            40.0
        }
        fn wrap_rows(
            &mut self,
            _: &hl_render::FontConfig,
            _: f32,
            _: &str,
            _: f32,
        ) -> Rc<WrapRows> {
            Rc::new(WrapRows::single())
        }
        fn wrap_width_px(&mut self, _: &TextViewFrame, _: usize) -> f32 {
            800.0
        }
        fn char_x_offsets(&mut self, _: &hl_render::FontConfig, _: f32, t: &str) -> Vec<f32> {
            (0..=t.chars().count()).map(|i| i as f32 * 8.0).collect()
        }
        fn hit_test(&mut self, f: &TextViewFrame, x: f32, y: f32) -> Option<(usize, usize)> {
            let row = (y / frame::line_height(&f.font, f.scale_factor)) as usize;
            (row < f.lines.len()).then(|| (row, ((x - 40.0) / 8.0 + 0.5).max(0.0) as usize))
        }
    }

    struct Fx {
        t: tempfile::TempDir,
        s: Shell,
    }

    fn fx(files: &[(&str, &str)], folder: bool) -> Fx {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("proj");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        for (n, c) in files {
            std::fs::write(root.join(n), c).unwrap();
        }
        let opened: Vec<PathBuf> = files.iter().take(2).map(|(n, _)| root.join(n)).collect();
        let folders = if folder { vec![root] } else { vec![] };
        let session = Session::with_args(
            DataDirs::at(t.path().join("data")),
            &opened,
            &folders,
            false,
        )
        .unwrap();
        let mut s = Shell::new(session);
        s.set_gfx(
            Rc::new(RefCell::new(MonoMeasure)),
            Rc::new(RefCell::new(Fake)),
        );
        s.resize((1000, 700), 1.0);
        s.session
            .run_command("select_by_index", &json!({"index": 0}));
        s.ensure_layout();
        Fx { t, s }
    }

    impl Fx {
        fn key(&mut self, k: &str) {
            let p = KeyPress::parse(k, Platform::Osx).unwrap();
            let text = (k.chars().count() == 1).then_some(k);
            self.s.key(p, text);
        }
        fn typ(&mut self, text: &str) {
            for c in text.chars() {
                self.key(&c.to_string());
            }
        }
        fn text(&self) -> String {
            self.s.session.doc.view().buffer().text()
        }
        fn run(&mut self, name: &str, args: Value) {
            self.s.run_command(name, &args);
        }
    }

    const FILES: &[(&str, &str)] = &[
        ("a.txt", "alpha\nbeta\ngamma\n"),
        ("b.txt", "one two one\n"),
        ("c.txt", "third\n"),
        ("sub/d.txt", "deep\n"),
    ];

    #[test]
    fn layout_has_sidebar_tabs_editor_status() {
        let mut f = fx(FILES, true);
        let embed = f.s.editor_rect().unwrap();
        // Sidebar on the left (240 wide), tab strip above the editor.
        assert!(embed.x >= SIDEBAR_WIDTH - 1.0 && embed.y > 5.0);
        assert!(embed.bottom() < 700.0 && embed.right() <= 1000.0);
        let no_folder = fx(FILES, false);
        let mut nf = no_folder;
        assert!(nf.s.editor_rect().unwrap().x < 1.0);
        f.run("toggle_side_bar", Value::Null);
        assert!(f.s.editor_rect().unwrap().x < 1.0);
    }

    #[test]
    fn tabs_status_and_title_follow_the_session() {
        let mut f = fx(FILES, true);
        f.s.paint();
        let bar = f.s.ui.widget::<TabBar>(f.s.n.tabs).unwrap();
        let titles: Vec<_> = bar.tabs().iter().map(|t| t.title.clone()).collect();
        assert_eq!(titles, ["a.txt", "b.txt"]);
        assert_eq!(bar.selected(), Some(f.s.session.active_id()));
        let sb = f.s.ui.widget::<StatusBar>(f.s.n.status).unwrap();
        assert_eq!(sb.position(), "Line 1, Column 1");
        assert_eq!(sb.syntax(), "Plain Text");
        f.run("save", Value::Null);
        assert!(f.s.status_message().is_some_and(|m| m.starts_with("Saved")));
    }

    #[test]
    fn mouse_coordinates_are_translated_by_the_embed_origin() {
        let mut f = fx(FILES, true);
        f.s.paint();
        let r = f.s.editor_rect().unwrap();
        // Local (40 + 8*3, 20 + 5): line 1, column 3 of a.txt ("beta").
        f.s.pointer_down(r.x + 64.0, r.y + 25.0, MouseButton::Left, Modifiers::NONE);
        f.s.pointer_up(r.x + 64.0, r.y + 25.0, MouseButton::Left, Modifiers::NONE);
        assert_eq!(f.s.session.doc.caret(), (1, 3));
        // A click on the tab strip (above the embed) does not move the caret.
        f.s.pointer_down(r.x + 64.0, r.y - 5.0, MouseButton::Left, Modifiers::NONE);
        assert_eq!(f.s.session.doc.caret(), (1, 3));
        assert!(!f.s.over_editor(r.x + 5.0, r.y - 5.0));
        assert!(f.s.over_editor(r.x + 5.0, r.y + 5.0));
    }

    #[test]
    fn typing_goes_to_the_focused_widget_not_the_editor() {
        let mut f = fx(FILES, true);
        f.run("show_overlay", json!({"overlay": "command_palette"}));
        assert!(f.s.overlay_visible());
        f.typ("zzz");
        assert_eq!(f.text(), "alpha\nbeta\ngamma\n"); // unchanged
        f.key("escape");
        assert!(!f.s.overlay_visible());
        f.typ("Q");
        assert!(f.text().starts_with('Q'));
    }

    #[test]
    fn palette_lists_commands_with_key_annotations_and_runs_selection() {
        let mut f = fx(FILES, true);
        f.key("primary+shift+p");
        assert!(f.s.overlay_visible());
        let panel = f.s.overlay.as_ref().unwrap().panel;
        let qp = f.s.ui.widget::<QuickPanel>(panel).unwrap();
        let save = qp
            .items()
            .iter()
            .find(|i| i.trigger == "File: Save")
            .unwrap();
        assert_eq!(save.annotation, "⌘S");
        f.typ("new file");
        assert_eq!(f.s.overlay_rows()[0], "File: New File");
        f.key("enter");
        assert!(!f.s.overlay_visible());
        assert_eq!(f.s.session.window().sheets().len(), 3);
    }

    #[test]
    fn goto_anything_files_line_and_file_line() {
        let mut f = fx(FILES, true);
        f.run(
            "show_overlay",
            json!({"overlay": "goto", "show_files": true}),
        );
        let rows = f.s.overlay_rows();
        // Open tabs first, then the remaining files; paths are folder-relative.
        assert_eq!(&rows[..2], ["a.txt", "b.txt"]);
        assert!(rows.contains(&"sub/d.txt".to_string()) && rows.contains(&"c.txt".to_string()));
        f.typ("d.tx");
        assert_eq!(f.s.overlay_rows()[0], "sub/d.txt");
        f.key("enter");
        assert_eq!(f.s.session.doc.name(), "d.txt");
        // :N in the current file.
        f.run("select_by_index", json!({"index": 0}));
        f.run("show_overlay", json!({"overlay": "goto", "text": ":"}));
        f.typ("3");
        f.key("enter");
        assert_eq!(f.s.session.doc.caret().0, 2);
        // name:N opens the file at the line.
        f.run("show_overlay", json!({"overlay": "goto"}));
        f.typ("a.txt:2");
        assert_eq!(f.s.overlay_rows()[0], "a.txt:2");
        f.key("enter");
        assert_eq!(
            (f.s.session.doc.name().as_str(), f.s.session.doc.caret().0),
            ("a.txt", 1)
        );
        // @symbol is reported as unsupported.
        f.run("show_overlay", json!({"overlay": "goto", "text": "@"}));
        f.typ("x");
        assert_eq!(f.s.overlay_rows().len(), 1);
        f.key("enter");
        assert!(!f.s.overlay_visible() || f.s.overlay_rows().len() == 1);
    }

    #[test]
    fn goto_query_syntax() {
        assert_eq!(parse_goto("main"), GotoQuery::Files);
        assert_eq!(parse_goto(":42"), GotoQuery::Line(42));
        assert_eq!(
            parse_goto("main.rs:7"),
            GotoQuery::FileLine("main.rs".into(), 7)
        );
        assert_eq!(parse_goto("@foo"), GotoQuery::Symbol);
        assert_eq!(parse_goto("#foo"), GotoQuery::Word);
    }

    #[test]
    fn find_panel_prefills_finds_and_replaces_through_panel_actions() {
        let mut f = fx(FILES, true);
        f.run("select_by_index", json!({"index": 1})); // "one two one"
        f.run("move_to", json!({"to": "bof"}));
        f.run("expand_selection", json!({"to": "word"}));
        f.run("show_panel", json!({"panel": "replace"}));
        assert!(f.s.find_panel_visible());
        assert_eq!(FindPanel::pattern(&f.s.ui, f.s.n.find), "one");
        assert_eq!(
            FindPanel::mode(&f.s.ui, f.s.n.find),
            Some(FindMode::Replace)
        );
        // Enter in the find field selects the next match.
        f.key("enter");
        assert_eq!(
            f.s.session.doc.view().selection().last().unwrap().begin(),
            8
        );
        // Replace All (primary+alt+enter) is one undo step.
        FindPanel::set_replacement(&mut f.s.ui, f.s.n.find, "1");
        f.key("primary+alt+enter");
        assert_eq!(f.text(), "1 two 1\n");
        f.key("escape"); // closes the panel, focus back in the editor
        assert!(!f.s.find_panel_visible());
        f.key("primary+z");
        assert_eq!(f.text(), "one two one\n");
    }

    #[test]
    fn find_in_files_through_the_panel_opens_results() {
        let mut f = fx(FILES, true);
        f.run("show_panel", json!({"panel": "find_in_files"}));
        f.typ("deep");
        f.key("enter");
        for _ in 0..400 {
            if f.s.poll_background() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(f.s.session.doc.name(), "Find Results");
        assert!(f.text().contains("d.txt"));
    }

    #[test]
    fn sidebar_loads_folders_first_case_insensitive() {
        let mut f = fx(
            &[("Zed.txt", ""), ("apple.txt", ""), ("sub/x.txt", "")],
            true,
        );
        f.s.paint();
        let t = f.s.ui.widget::<TreeView>(f.s.n.tree).unwrap();
        let labels: Vec<String> = t
            .visible_rows()
            .iter()
            .map(|(id, _)| t.node(*id).unwrap().entry.label.clone())
            .collect();
        // OPEN FILES comes first, then the folder.
        assert_eq!(labels[0], "OPEN FILES");
        let proj = labels.iter().position(|l| l == "proj").unwrap();
        assert_eq!(labels[proj..], ["proj", "sub", "apple.txt", "Zed.txt"]);
        // Expanding a folder loads it lazily through `load_folder`.
        let sub = t.visible_rows()[proj + 1].0;
        f.run("load_folder", json!({"id": sub}));
        let t = f.s.ui.widget::<TreeView>(f.s.n.tree).unwrap();
        assert!(t.node(sub).unwrap().children.len() == 1);
    }

    #[test]
    fn toggle_side_bar_without_folders_lists_open_files() {
        let mut f = fx(FILES, false);
        assert!(f.s.session.window().folders.is_empty());
        f.s.paint();
        assert!(
            f.s.ui.is_hidden(f.s.n.sidebar),
            "hidden by default without folders"
        );
        f.run("toggle_side_bar", Value::Null);
        f.s.paint();
        assert!(
            !f.s.ui.is_hidden(f.s.n.sidebar),
            "toggle shows it without folders"
        );
        f.run("new_file", Value::Null);
        f.s.paint();
        let tabs = f.s.session.sheet_infos();
        assert!(tabs.len() >= 2);
        let t = f.s.ui.widget::<TreeView>(f.s.n.tree).unwrap();
        let rows: Vec<(u64, String)> = t
            .visible_rows()
            .iter()
            .map(|(id, _)| (*id, t.node(*id).unwrap().entry.label.clone()))
            .collect();
        assert_eq!(rows[0].1, "OPEN FILES");
        assert_eq!(rows.len(), 1 + tabs.len(), "one row per open tab");
        // Clicking an OPEN FILES row selects that tab.
        let first = tabs[0].id;
        assert!(!tabs[0].selected);
        f.s.handle_action(Action {
            source: f.s.n.tree,
            command: "open_file".into(),
            args: json!({"id": OPEN_FILES + first, "transient": true}),
        });
        assert!(f.s.session.sheet_infos()[0].selected);
        f.run("toggle_side_bar", Value::Null);
        f.s.paint();
        assert!(f.s.ui.is_hidden(f.s.n.sidebar));
    }

    #[test]
    fn tree_open_file_previews_in_a_transient_tab() {
        let mut f = fx(FILES, true);
        let p = f.t.path().join("proj/c.txt");
        f.run(
            "open_file",
            json!({"id": 1, "path": p.to_string_lossy(), "transient": true}),
        );
        assert_eq!(f.s.session.doc.name(), "c.txt");
        f.s.paint();
        let bar = f.s.ui.widget::<TabBar>(f.s.n.tabs).unwrap();
        assert!(bar.tabs().iter().any(|t| t.transient && t.title == "c.txt"));
    }

    #[test]
    fn sidebar_follows_the_active_tab() {
        let mut f = fx(FILES, true);
        f.s.paint();
        let base = f.t.path().to_path_buf();
        let canon = |p: &str| std::fs::canonicalize(base.join(p)).unwrap();
        let d = canon("proj/sub/d.txt");
        f.run("open_file", json!({"path": d.to_string_lossy()}));
        f.s.paint();
        let t = f.s.ui.widget::<TreeView>(f.s.n.tree).unwrap();
        let sel = t.selected().expect("a row is selected");
        assert_eq!(f.s.tree.paths.get(&sel), Some(&d));
        // The unloaded ancestor was loaded and expanded.
        let sub = canon("proj/sub");
        let sub_id = *f.s.tree.paths.iter().find(|(_, p)| **p == sub).unwrap().0;
        assert!(t.is_expanded(sub_id) && t.row_of(sel).is_some());
        // Switching back to another file moves the selection.
        let a = canon("proj/a.txt");
        f.run("open_file", json!({"path": a.to_string_lossy()}));
        f.s.paint();
        let t = f.s.ui.widget::<TreeView>(f.s.n.tree).unwrap();
        assert_eq!(f.s.tree.paths.get(&t.selected().unwrap()), Some(&a));
    }

    #[test]
    fn sidebar_hides_excluded_and_gitignored_entries() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("proj");
        std::fs::create_dir_all(root.join("target")).unwrap();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::write(root.join(".gitignore"), "/target\n").unwrap();
        std::fs::write(root.join("junk.pyc"), "").unwrap();
        std::fs::write(root.join("a.txt"), "").unwrap();
        let session =
            Session::with_args(DataDirs::at(t.path().join("data")), &[], &[root], false).unwrap();
        let mut s = Shell::new(session);
        s.set_gfx(
            Rc::new(RefCell::new(MonoMeasure)),
            Rc::new(RefCell::new(Fake)),
        );
        s.resize((1000, 700), 1.0);
        s.paint();
        let tree = s.ui.widget::<TreeView>(s.n.tree).unwrap();
        let labels: Vec<String> = tree
            .visible_rows()
            .iter()
            .filter_map(|(id, _)| tree.node(*id).map(|n| n.entry.label.clone()))
            .collect();
        assert!(labels.contains(&"src".to_string()) && labels.contains(&"a.txt".to_string()));
        for hidden in ["target", ".git", "junk.pyc"] {
            assert!(!labels.contains(&hidden.to_string()), "{hidden} shown");
        }
    }

    #[test]
    fn find_panel_outlines_matches_in_the_editor_frame() {
        let mut f = fx(FILES, false);
        f.run("select_by_index", json!({"index": 1}));
        f.run("show_panel", json!({"panel": "find"}));
        FindPanel::set_pattern(&mut f.s.ui, f.s.n.find, "one");
        f.s.paint();
        let fr = f.s.editor_frame().unwrap().1;
        let b = fr.lines.iter().find(|l| l.text == "one two one").unwrap();
        assert_eq!(b.outlines, vec![(0, 3), (8, 11)]);
        // highlight_matches off: no outlines.
        let mut o = FindPanel::options(&f.s.ui, f.s.n.find);
        o.highlight_matches = false;
        FindPanel::set_options(&mut f.s.ui, f.s.n.find, o);
        f.s.paint();
        let fr = f.s.editor_frame().unwrap().1;
        assert!(fr.lines.iter().all(|l| l.outlines.is_empty()));
        // Closing the panel clears them too.
        o.highlight_matches = true;
        FindPanel::set_options(&mut f.s.ui, f.s.n.find, o);
        f.run("hide_panel", json!({}));
        f.s.paint();
        assert!(
            f.s.editor_frame()
                .unwrap()
                .1
                .lines
                .iter()
                .all(|l| l.outlines.is_empty())
        );
    }

    #[test]
    fn save_message_shows_in_status_bar() {
        let mut f = fx(FILES, false);
        f.typ("x");
        f.key("primary+s");
        assert_eq!(f.s.status_message(), Some("Saved a.txt"));
    }
}
