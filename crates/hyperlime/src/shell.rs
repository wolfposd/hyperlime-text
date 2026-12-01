//! The window shell: lays the whole window out with `hl-ui` and routes input
//! between the UI tree and the embedded editor.
//!
//! ```text
//! window (vertical)
//! ├─ main row (horizontal)
//! │  ├─ sidebar_container ── sidebar_tree (TreeView; hidden without folders)
//! │  └─ editor column (vertical)
//! │     ├─ editor_area (one absolutely placed `editor_group` per group)
//! │     │  └─ editor_group (vertical): tabset_control (TabBar) + embed
//! │     ├─ find_panel (FindPanel; hidden until shown)
//! │     └─ output_panel (build output; replaces the find panel while shown)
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
//! [`Shell::editor_frames`] and is drawn into the embed by the renderer.
//!
//! # Coordinates
//!
//! The editor frame lives in local coordinates `(0, 0)..embed size`. Mouse
//! positions are window coordinates in physical pixels and are translated by
//! the embed rectangle's (rounded) origin before they reach the frame logic.
//!
//! # Editor groups
//!
//! The window model ([`crate::window::Layout`]) arranges one or more groups
//! in the editor area. Each group has its own tab bar and its own embed; the
//! *focused* group's embed is `n.embed` (its document is `session.doc`, its
//! frame is `frame`), the others get side frames built from their parked
//! documents. A click, a tab click or `focus_group` moves the focus; keys go
//! to the focused group. The boundaries between groups are splitters that
//! the shell hit-tests and drags itself.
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
use hl_render::{FOLD_COLUMN, FoldButton, TextViewFrame};
use hl_selection::Selection;
use hl_style::{Rgba, ViewColors};
use hl_text::Region;
use hl_ui::widgets::find_panel::{FindMode, FindPanel};
use hl_ui::widgets::quick_panel::{QuickPanel, QuickPanelItem};
use hl_ui::widgets::status_bar::StatusBar;
use hl_ui::widgets::tab_bar::{Tab, TabBar};
use hl_ui::widgets::text_line::TextLine;
use hl_ui::widgets::tree_view::{Entry, TreeView};
use hl_ui::widgets::{Container, Embed, Splitter};
use hl_ui::{
    Action, Axis, DisplayList, Event, KeyCode, KeyInput, LayoutEnv, LayoutStyle, Length, Mods,
    MouseButton, NodeId, Point, Size, TextMeasure, Ui,
};
use serde_json::{Value, json};

use crate::app_event;
use crate::build_panel::OutputView;
use crate::document::LayoutEnv as DocLayoutEnv;
use crate::files::{self, DirEntryInfo};
use crate::find_ops;
use crate::frame::{self, Metrics};
use crate::input_panel;
use crate::menu_model::Entry as MenuEntry;
use crate::mouse::{
    AUTOSCROLL_TICK, ClickTracker, Drag, Granularity, autoscroll_delta, overshoot, unit_at,
};
use crate::session::{AppRequest, RunResult, Session};
use crate::theme::{self, UiTheme};
use crate::window::{DocId, Layout};

mod menus;
mod project;

/// Logical width of the sidebar.
pub const SIDEBAR_WIDTH: f32 = 240.0;
/// Logical UI font size.
pub const UI_FONT_SIZE: f32 = 12.0;
/// Most files Goto Anything lists.
pub const GOTO_FILE_CAP: usize = 50_000;
/// How long a status message stays.
const MESSAGE_TIME: Duration = Duration::from_secs(4);

/// The nodes of one editor group.
#[derive(Clone, Copy, Debug)]
struct GroupNodes {
    container: NodeId,
    tabs: NodeId,
    embed: NodeId,
}

/// The visible 1px line of one interior splitter.
#[derive(Clone, Copy, Debug)]
struct DividerNode {
    node: NodeId,
    /// A column splitter (between left and right groups)?
    vertical: bool,
    /// The grid line index.
    index: usize,
}

/// A tab being dragged by its tab bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TabDrag {
    id: DocId,
    /// The group whose bar the drag started in.
    from: usize,
}

/// Where a dragged tab would land.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DropTarget {
    /// The target group (never the source group).
    pub group: usize,
    /// The insertion index when over the group's tab bar; `None` over its
    /// editor (the tab is appended).
    pub index: Option<usize>,
}

/// What the side frames were built from: each group's document and embed
/// size, the focused group and the scale factor (as bits).
type SideSig = (Vec<(Option<DocId>, (u32, u32))>, usize, u32);

/// Logical pixels of background left visible between two groups.
const GROUP_GAP: f32 = 1.0;
/// How near (logical px) the pointer must be to a splitter to grab it.
const SPLITTER_GRAB: f32 = 3.0;

/// The node ids of the permanent parts of the window.
#[derive(Clone, Copy, Debug)]
struct Nodes {
    root: NodeId,
    sidebar: NodeId,
    tree: NodeId,
    /// The editor area holding the groups.
    area: NodeId,
    /// The focused group's tab bar.
    tabs: NodeId,
    /// The focused group's embed.
    embed: NodeId,
    find: NodeId,
    output: NodeId,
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
    /// Write `value` to the setting `key` (a theme / colour-scheme picker).
    Picker(&'static str, String),
    /// Select a symbol (char range) of the current document.
    Symbol(std::ops::Range<usize>),
    /// Open a submenu at a window position (physical px).
    Menu(Vec<MenuEntry>, (f32, f32)),
    Nothing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OverlayKind {
    Palette,
    Goto,
    /// A quick panel that previews and writes one setting (`theme` or
    /// `color_scheme`).
    Picker,
    /// A popup menu (see `menus`).
    Menu,
    /// A plugin's `window.show_quick_panel`: the rows are plain items and
    /// the result goes to the host as `callback` notifications.
    Plugin(PluginQuick),
}

/// The callback tokens of a plugin quick panel (`window.show_quick_panel`):
/// `select_token` gets `[index]` on accept and `[-1]` on cancel,
/// `highlight_token` (if the plugin gave one) `[index]` per highlight.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PluginQuick {
    select_token: u64,
    highlight_token: Option<u64>,
}

/// One plugin output panel (`window.create_output_panel`): a hidden scratch
/// document shown at the bottom of the window while its panel is visible.
#[derive(Clone, Copy, Debug)]
struct PanelEntry {
    id: DocId,
    unlisted: bool,
}

/// What the output panel widget (`n.output`) currently shows.
#[derive(Clone, Debug, PartialEq, Eq)]
enum OutputSource {
    /// The build output (`output.exec`).
    Build,
    /// A plugin output panel's document (`output.NAME`).
    Panel(String),
}

/// State of a settings picker overlay: which setting it writes, and the
/// view-local value it replaced (restored when the picker is dismissed
/// without a selection).
struct PickerState {
    key: &'static str,
    saved: Option<Value>,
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
    /// `@symbol` in the current file.
    Symbol,
    /// `file@symbol`: symbols of another file (not supported yet).
    FileSymbol,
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
    if q.contains('@') {
        return GotoQuery::FileSymbol;
    }
    if q.contains('#') {
        return GotoQuery::Word;
    }
    GotoQuery::Files
}

/// Letter and name shown for a symbol kind.
fn symbol_kind(k: Option<hl_syntax::SymbolKind>) -> Option<(&'static str, &'static str)> {
    use hl_syntax::SymbolKind as K;
    Some(match k? {
        K::Function => ("f", "function"),
        K::Class => ("c", "class"),
        K::Struct => ("s", "struct"),
        K::Enum => ("e", "enum"),
        K::Trait => ("t", "trait"),
        K::Module => ("m", "module"),
        K::Type => ("T", "type"),
        K::Constant => ("k", "constant"),
        K::Section => ("h", "section"),
    })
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
    /// Set while a settings picker (theme / colour scheme) is open.
    picker: Option<PickerState>,
    /// Goto Symbol: the symbols of the current file, read on first use.
    symbols: Option<Vec<hl_syntax::Symbol>>,
    /// The caret and scroll before a symbol preview moved them.
    saved: Option<(Selection, (f32, f32))>,
    /// A symbol preview moved the caret.
    previewed: bool,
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
    /// A drag that started on the minimap.
    minimap_drag: bool,
}

/// The window shell. See the [module docs](self).
pub struct Shell {
    /// The documents and commands.
    pub session: Session,
    ui: Ui,
    n: Nodes,
    style: UiTheme,
    colors: ViewColors,
    /// The boolean settings the current `style` was built from.
    theme_bools: HashMap<String, Value>,
    text: Option<Rc<RefCell<dyn TextMeasure>>>,
    metrics: Option<Rc<RefCell<dyn Metrics>>>,
    size_px: (u32, u32),
    scale: f32,
    overlay: Option<Overlay>,
    tree: TreeState,
    ed: EditorInput,
    frame: Option<TextViewFrame>,
    follow: bool,
    /// The nodes of every group, in group order.
    groups: Vec<GroupNodes>,
    /// The rectangle (logical px, relative to the area) last given to each
    /// group container.
    group_rects: Vec<Option<hl_ui::Rect>>,
    /// The layout the group containers were last fitted to.
    applied_layout: Option<Layout>,
    /// Frames of the groups that are not focused (`None` for the focused
    /// one and for empty groups). Valid while `frame` is.
    side_frames: Vec<Option<TextViewFrame>>,
    /// What `side_frames` were built from.
    side_sig: Option<SideSig>,
    /// The side frames must be rebuilt (scroll, highlights, settings).
    side_dirty: bool,
    /// The group that had focus at the last sync.
    seen_group: usize,
    /// A splitter drag: (vertical?, grid line index).
    splitter: Option<(bool, usize)>,
    /// The visible lines of the interior splitters.
    dividers: Vec<DividerNode>,
    /// The rectangle (logical px, relative to the area) of each divider.
    divider_rects: Vec<hl_ui::Rect>,
    /// A tab drag in progress (announced by the tab bar).
    tab_drag: Option<TabDrag>,
    /// Where the dragged tab would be dropped (another group, or this
    /// window when the tab comes from another window).
    tab_drop: Option<DropTarget>,
    /// The tab drag was cancelled or handed to another window: the tab bar
    /// still holds the pointer, so its `move_tab` at the release is ignored.
    tab_drag_abandoned: bool,
    /// The drop indicator node.
    drop_node: Option<NodeId>,
    /// Requests for the application, taken by [`Shell::take_app_requests`].
    app_requests: Vec<AppRequest>,
    /// Plugins changed something; the window needs a redraw.
    plugin_redraw: bool,
    message_deadline: Option<Instant>,
    goto_cache: Option<(Vec<PathBuf>, Vec<PathBuf>)>,
    /// The pattern currently outlined in the editor (find panel open).
    outline: Option<(String, hl_search::FindOptions)>,
    /// The build output version last copied into the output panel.
    output_version: Option<u64>,
    /// The completion popup node and what it was last built from.
    popup_node: Option<NodeId>,
    popup_state: Option<(crate::language::Popup, hl_ui::Rect)>,
    /// The input panel (sidebar prompts); see `menus`.
    input: Option<menus::InputState>,
    /// `callback` notifications waiting for the plugin host:
    /// `(token, args)` (quick panel / input panel results).
    plugin_callbacks: Vec<(u64, Value)>,
    /// The plugin output panels by name (`create_output_panel`).
    panels: HashMap<String, PanelEntry>,
    /// The panel currently shown (`show_panel`), e.g. `"find"` or
    /// `"output.exec"`; `window.active_panel`.
    active_panel: Option<String>,
    /// What the output panel widget shows (see [`OutputSource`]).
    output_source: OutputSource,
    /// The plugin panel document version last copied into the output panel.
    panel_version: Option<(DocId, u64)>,
    /// The last path `sidebar_reveal` was asked for (tests do not spawn the
    /// file manager).
    #[cfg(test)]
    revealed_in_finder: Option<PathBuf>,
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

/// Adds the container, tab bar and embed of one group to `area`.
fn add_group_nodes(ui: &mut Ui, area: NodeId) -> GroupNodes {
    let container = ui
        .add(
            area,
            "editor_group",
            LayoutStyle {
                axis: Axis::Vertical,
                position: hl_ui::Position::Absolute(hl_ui::Rect::new(0.0, 0.0, 0.0, 0.0)),
                clip: true,
                ..LayoutStyle::default()
            },
            Container,
        )
        .expect("area");
    let tabs = ui
        .add(
            container,
            "tabset_control",
            LayoutStyle {
                width: Length::Fill(1.0),
                height: Length::Fit,
                clip: true,
                ..LayoutStyle::default()
            },
            TabBar::new(),
        )
        .expect("group");
    let embed = ui
        .add(
            container,
            "editor_view",
            LayoutStyle::fill(Axis::Vertical),
            Embed::default(),
        )
        .expect("group");
    GroupNodes {
        container,
        tabs,
        embed,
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
        let area = ui
            .add(
                column,
                "editor_area",
                LayoutStyle {
                    clip: true,
                    ..LayoutStyle::fill(Axis::Vertical)
                },
                Container,
            )
            .expect("column");
        let first = add_group_nodes(&mut ui, area);
        let (tabs, embed) = (first.tabs, first.embed);
        let find = FindPanel::build(&mut ui, column, FindMode::Find);
        ui.set_hidden(find, true);
        let output = ui
            .add(
                column,
                "output_panel",
                LayoutStyle {
                    width: Length::Fill(1.0),
                    height: Length::Fixed(200.0),
                    clip: true,
                    ..LayoutStyle::default()
                },
                OutputView::new(),
            )
            .expect("column");
        ui.set_hidden(output, true);
        let status = StatusBar::build(&mut ui, root);
        ui.set_focus(Some(embed));
        let n = Nodes {
            root,
            sidebar,
            tree,
            area,
            tabs,
            embed,
            find,
            output,
            status,
        };
        let colors = session.doc.colors();
        let vs = session.doc.settings().cloned();
        let settings_map = vs.as_ref().map(|s| s.to_map()).unwrap_or_default();
        let theme_name = theme::theme_setting(&settings_map);
        let theme_bools = theme::setting_booleans(&settings_map);
        let style = UiTheme::build(&theme_name, session.packages(), &colors, &theme_bools);
        let mut shell = Shell {
            session,
            ui,
            n,
            style,
            colors,
            theme_bools,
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
                minimap_drag: false,
            },
            frame: None,
            follow: true,
            groups: vec![first],
            group_rects: vec![None],
            applied_layout: None,
            side_frames: vec![None],
            side_sig: None,
            side_dirty: true,
            seen_group: 0,
            splitter: None,
            dividers: Vec::new(),
            divider_rects: Vec::new(),
            tab_drag: None,
            tab_drop: None,
            tab_drag_abandoned: false,
            drop_node: None,
            app_requests: Vec::new(),
            plugin_redraw: false,
            message_deadline: None,
            goto_cache: None,
            outline: None,
            output_version: None,
            popup_node: None,
            popup_state: None,
            input: None,
            plugin_callbacks: Vec::new(),
            panels: HashMap::new(),
            active_panel: None,
            output_source: OutputSource::Build,
            panel_version: None,
            #[cfg(test)]
            revealed_in_finder: None,
        };
        if let Some(e) = shell.ui.widget_mut::<Embed>(embed) {
            e.bg = Some(colors.background);
        }
        shell.load_find_history();
        let queued = shell.session.take_app_requests();
        shell.app_requests.extend(queued);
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
        self.side_dirty = true;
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
        self.size_output_panel();
    }

    /// The window title.
    pub fn title(&self) -> String {
        self.session.window_title()
    }

    /// True once a command asked to quit.
    pub fn exit_requested(&self) -> bool {
        self.session.exit_requested()
    }

    /// Forget the built editor frame (the document or scroll changed).
    pub fn invalidate(&mut self) {
        self.frame = None;
        self.side_dirty = true;
    }

    /// Requests for the application (open a new window), queued by commands.
    pub fn take_app_requests(&mut self) -> Vec<AppRequest> {
        std::mem::take(&mut self.app_requests)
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
        // The groups are placed from the area's size, which is only known
        // after a layout: lay out again until they stop moving.
        for _ in 0..3 {
            {
                let mut t = text.borrow_mut();
                self.ui.layout(&mut LayoutEnv {
                    styles: &self.style,
                    text: &mut *t,
                });
            }
            if !self.fit_groups() {
                break;
            }
        }
    }

    /// Gives every group container its cell of the editor area (leaving a
    /// gap on interior right / bottom edges for the splitter). True if a
    /// rectangle changed, so the tree needs another layout.
    fn fit_groups(&mut self) -> bool {
        let Some(area) = self.ui.rect(self.n.area) else {
            return false;
        };
        let s = self.scale;
        let (aw, ah) = ((area.w / s).round(), (area.h / s).round());
        if aw < 1.0 || ah < 1.0 {
            return false;
        }
        let mut changed = false;
        for i in 0..self.groups.len() {
            let Some((x0, y0, x1, y1)) = self.session.window().layout.rect(i) else {
                continue;
            };
            let left = (x0 * aw).round();
            let top = (y0 * ah).round();
            let mut right = (x1 * aw).round();
            let mut bottom = (y1 * ah).round();
            if x1 < 1.0 - 1e-4 {
                right -= GROUP_GAP;
            }
            if y1 < 1.0 - 1e-4 {
                bottom -= GROUP_GAP;
            }
            let rect =
                hl_ui::Rect::new(left, top, (right - left).max(1.0), (bottom - top).max(1.0));
            if self.group_rects.get(i).copied().flatten() == Some(rect) {
                continue;
            }
            if let Some(l) = self.ui.layout_mut(self.groups[i].container) {
                l.position = hl_ui::Position::Absolute(rect);
            }
            self.group_rects[i] = Some(rect);
            changed = true;
        }
        changed |= self.sync_dividers(aw, ah);
        if changed {
            self.frame = None;
            self.side_dirty = true;
        }
        changed
    }

    /// Creates, moves and removes the divider nodes so there is one 1px line
    /// per interior splitter, drawn in the gap between the groups. True if a
    /// node changed.
    fn sync_dividers(&mut self, aw: f32, ah: f32) -> bool {
        let layout = self.session.window().layout.clone();
        let mut want: Vec<(bool, usize, hl_ui::Rect)> = Vec::new();
        for (vertical, lines, other) in [
            (true, &layout.cols, &layout.rows),
            (false, &layout.rows, &layout.cols),
        ] {
            for (j, &line) in lines
                .iter()
                .enumerate()
                .take(lines.len().saturating_sub(1))
                .skip(1)
            {
                // The extent along the line: the cells touching it.
                let (mut lo, mut hi) = (f32::MAX, f32::MIN);
                for c in &layout.cells {
                    let (a, b, p, q) = if vertical {
                        (c[0], c[2], c[1], c[3])
                    } else {
                        (c[1], c[3], c[0], c[2])
                    };
                    if a == j || b == j {
                        lo = lo.min(other[p]);
                        hi = hi.max(other[q]);
                    }
                }
                if lo >= hi {
                    continue;
                }
                let at = (line * if vertical { aw } else { ah }).round() - GROUP_GAP;
                let (start, end) = if vertical {
                    ((lo * ah).round(), (hi * ah).round())
                } else {
                    ((lo * aw).round(), (hi * aw).round())
                };
                let rect = if vertical {
                    hl_ui::Rect::new(at, start, GROUP_GAP, end - start)
                } else {
                    hl_ui::Rect::new(start, at, end - start, GROUP_GAP)
                };
                want.push((vertical, j, rect));
            }
        }
        let mut changed = false;
        while self.dividers.len() > want.len() {
            if let Some(d) = self.dividers.pop() {
                self.ui.remove(d.node);
            }
            self.divider_rects.pop();
            changed = true;
        }
        for (i, (vertical, index, rect)) in want.into_iter().enumerate() {
            if i >= self.dividers.len() {
                let node = self
                    .ui
                    .add(
                        self.n.area,
                        "splitter_control",
                        LayoutStyle {
                            position: hl_ui::Position::Absolute(rect),
                            ..LayoutStyle::default()
                        },
                        Splitter,
                    )
                    .expect("area");
                self.dividers.push(DividerNode {
                    node,
                    vertical,
                    index,
                });
                self.divider_rects.push(rect);
                changed = true;
                continue;
            }
            self.dividers[i].vertical = vertical;
            self.dividers[i].index = index;
            if self.divider_rects[i] != rect {
                if let Some(l) = self.ui.layout_mut(self.dividers[i].node) {
                    l.position = hl_ui::Position::Absolute(rect);
                }
                self.divider_rects[i] = rect;
                changed = true;
            }
        }
        changed
    }

    /// Marks the divider under the pointer (`hover`) or being dragged
    /// (`pressed`) so the theme can brighten it.
    fn update_divider_state(&mut self, hot: Option<(bool, usize)>) {
        let dragging = self.splitter;
        for d in self.dividers.clone() {
            let this = Some((d.vertical, d.index));
            self.ui
                .set_attr(d.node, "pressed", dragging.is_some() && dragging == this);
            self.ui
                .set_attr(d.node, "hover", dragging.is_none() && hot == this);
        }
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
            size_px: self.session.doc.text_area(self.editor_size(), self.scale),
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
        let want = self.session.window().minimap;
        self.session.doc.set_minimap_override(want);
        if self.frame.is_some() {
            self.ensure_side_frames();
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
        drop(m);
        self.ensure_side_frames();
    }

    /// The physical size of group `g`'s embed.
    fn group_embed_size(&self, g: usize) -> (u32, u32) {
        self.groups
            .get(g)
            .and_then(|gn| self.ui.rect(gn.embed))
            .filter(|r| r.w >= 1.0 && r.h >= 1.0)
            .map_or((0, 0), |r| (r.w.round() as u32, r.h.round() as u32))
    }

    /// Builds the frames of the groups that are not focused, if what they
    /// show changed.
    fn ensure_side_frames(&mut self) {
        let ag = self.session.window().active_group;
        let sig: Vec<(Option<DocId>, (u32, u32))> = (0..self.groups.len())
            .map(|g| (self.session.group_active(g), self.group_embed_size(g)))
            .collect();
        let key = (sig, ag, self.scale.to_bits());
        if !self.side_dirty
            && self.side_sig.as_ref() == Some(&key)
            && self.side_frames.len() == self.groups.len()
        {
            return;
        }
        let Some(metrics) = self.metrics.clone() else {
            return;
        };
        let mut frames: Vec<Option<TextViewFrame>> = Vec::with_capacity(self.groups.len());
        for (g, &(_, size)) in key.0.iter().enumerate() {
            frames.push(if g == ag || size.0 == 0 || size.1 == 0 {
                None
            } else {
                let mut m = metrics.borrow_mut();
                self.session.layout_group(g, size, self.scale, &mut *m)
            });
        }
        self.side_frames = frames;
        self.side_sig = Some(key);
        self.side_dirty = false;
    }

    /// Lays everything out and returns the display list of the whole window
    /// (the editor is an embed; see [`editor_frame`](Self::editor_frame)).
    pub fn paint(&mut self) -> DisplayList {
        self.ensure_frame();
        self.sync_popup();
        self.ui.paint()
    }

    /// Where the caret's word starts, in window pixels: `(x, y, line
    /// height)` of the row the caret is on.
    fn popup_anchor(&mut self, prefix_chars: usize) -> Option<(f32, f32, f32)> {
        let metrics = self.metrics.clone()?;
        let frame = self.frame.as_ref()?;
        let (line, col) = self.session.doc.caret_display();
        let l = frame::caret_row(frame, line, col)?;
        let lh = frame::line_height(self.session.font(), frame.scale_factor);
        let x = metrics.borrow_mut().x_for_col(
            frame,
            &frame.lines[l],
            col.saturating_sub(prefix_chars),
        );
        let y = l as f32 * lh - frame.scroll_px.1;
        let (ox, oy) = self.origin();
        Some((ox + x, oy + y, lh))
    }

    /// Creates, moves, updates or removes the completion popup node to
    /// match the session's popup.
    fn sync_popup(&mut self) {
        use crate::completion_popup::CompletionList;
        let want = self.session.popup().cloned();
        let anchor = match &want {
            Some(p) if self.overlay.is_none() => self.popup_anchor(p.prefix.chars().count()),
            _ => None,
        };
        let (Some(p), Some((ax, ay, lh))) = (want, anchor) else {
            if let Some(n) = self.popup_node.take() {
                self.ui.remove(n);
            }
            self.popup_state = None;
            return;
        };
        let node = match self.popup_node.filter(|n| self.ui.contains(*n)) {
            Some(n) => n,
            None => {
                let Some(n) = self.ui.add(
                    self.n.root,
                    "quick_panel",
                    LayoutStyle {
                        position: hl_ui::Position::Absolute(hl_ui::Rect::new(0.0, 0.0, 10.0, 10.0)),
                        clip: true,
                        ..LayoutStyle::default()
                    },
                    CompletionList::default(),
                ) else {
                    return;
                };
                self.popup_node = Some(n);
                self.popup_state = None;
                n
            }
        };
        let s = self.scale;
        let (win_w, win_h) = (self.size_px.0 as f32 / s, self.size_px.1 as f32 / s);
        let (w, h) = {
            let mut tmp = CompletionList::default();
            tmp.set(&p.items, p.selected);
            tmp.wanted_size(UI_FONT_SIZE)
        };
        let x = (ax / s).min(win_w - w - 4.0).max(0.0);
        let below = (ay + lh) / s + 2.0;
        let y = if below + h > win_h - 24.0 {
            (ay / s - h - 2.0).max(0.0)
        } else {
            below
        };
        let rect = hl_ui::Rect::new(x, y, w, h);
        if self.popup_state.as_ref() == Some(&(p.clone(), rect)) {
            return;
        }
        if let Some(l) = self.ui.layout_mut(node) {
            l.position = hl_ui::Position::Absolute(rect);
        }
        if let Some(list) = self.ui.widget_mut::<CompletionList>(node) {
            list.set(&p.items, p.selected);
        }
        self.popup_state = Some((p, rect));
        self.ensure_layout();
    }

    /// The popup node's rows as text, for tests.
    #[cfg(test)]
    pub fn popup_visible(&self) -> bool {
        self.popup_node.is_some_and(|n| self.ui.contains(n))
    }

    /// The editor's embed node and its frame, valid after [`paint`](Self::paint).
    #[cfg(test)]
    pub fn editor_frame(&self) -> Option<(NodeId, &TextViewFrame)> {
        self.frame.as_ref().map(|f| (self.n.embed, f))
    }

    /// The embed node and frame of every non-empty group, in group order,
    /// valid after [`paint`](Self::paint). The renderer draws the `i`-th
    /// entry with its slot `i`.
    pub fn editor_frames(&self) -> Vec<(NodeId, &TextViewFrame)> {
        let Some(focused) = self.frame.as_ref() else {
            return Vec::new();
        };
        let ag = self.session.window().active_group;
        self.groups
            .iter()
            .enumerate()
            .filter_map(|(g, gn)| {
                if g == ag {
                    Some((gn.embed, focused))
                } else {
                    self.side_frames.get(g)?.as_ref().map(|f| (gn.embed, f))
                }
            })
            .collect()
    }

    /// What to clear the window to.
    pub fn clear_color(&self) -> Rgba {
        self.style.window_bg()
    }

    /// Like [`paint`](Self::paint) for snapshots: waits for the highlighter
    /// to deliver the visible lines first.
    pub fn paint_blocking(&mut self) -> DisplayList {
        self.ensure_frame();
        let mut waited = self.session.doc.wait_highlighted();
        for g in 0..self.groups.len() {
            if g != self.session.window().active_group {
                waited |= self.session.wait_group_highlighted(g);
            }
        }
        if waited {
            self.frame = None;
            self.side_dirty = true;
            self.ensure_frame();
        }
        self.sync_popup();
        self.ui.paint()
    }

    // ---- model → UI ----------------------------------------------------------

    fn sync_ui(&mut self) {
        let colors = self.session.doc.colors();
        let vs = self.session.doc.settings().cloned();
        let settings_map = vs.as_ref().map(|s| s.to_map()).unwrap_or_default();
        let theme_name = theme::theme_setting(&settings_map);
        let theme_bools = theme::setting_booleans(&settings_map);
        if colors != self.colors
            || theme_name != self.style.name()
            || theme_bools != self.theme_bools
        {
            self.colors = colors;
            self.theme_bools = theme_bools.clone();
            self.style =
                UiTheme::build(&theme_name, self.session.packages(), &colors, &theme_bools);
            // Re-resolve every element's style at the next layout.
            let _ = self.ui.layout_mut(self.n.root);
            self.frame = None;
            self.side_dirty = true;
        }
        self.sync_groups();
        // Status bar.
        let info = self.session.status_info();
        let stale = self.ui.widget::<StatusBar>(self.n.status).is_some_and(|s| {
            s.position() != info.position
                || s.indentation() != info.indentation
                || s.line_endings() != info.line_endings
                || s.encoding() != info.encoding
                || s.syntax() != info.syntax
                || s.status_entries() != &info.statuses
        });
        if stale && let Some(s) = self.ui.widget_mut::<StatusBar>(self.n.status) {
            s.set_position(info.position);
            s.set_indentation(info.indentation);
            s.set_line_endings(info.line_endings);
            s.set_encoding(info.encoding);
            s.set_syntax(info.syntax);
            s.set_status_entries(&info.statuses);
        }
        self.sync_output_panel();
        // Sidebar.
        let shown = self.session.window().sidebar_shown();
        self.ui.set_hidden(self.n.sidebar, !shown);
        if self.tree.folders != self.session.window().folders {
            self.rebuild_tree();
        }
        self.sync_open_files();
        self.reveal_active_file();
    }

    /// Makes the group nodes match the window model: one per group, the
    /// focused group's nodes in `n`, tabs and embed backgrounds up to date.
    fn sync_groups(&mut self) {
        let n = self.session.window().groups.len();
        let mut structure_changed = false;
        while self.groups.len() < n {
            let g = add_group_nodes(&mut self.ui, self.n.area);
            self.groups.push(g);
            self.group_rects.push(None);
            structure_changed = true;
        }
        while self.groups.len() > n {
            if let Some(g) = self.groups.pop() {
                self.ui.remove(g.container);
            }
            self.group_rects.pop();
            structure_changed = true;
        }
        self.side_frames.resize_with(n, || None);
        let layout = self.session.window().layout.clone();
        if self.applied_layout.as_ref() != Some(&layout) {
            self.applied_layout = Some(layout);
            // New cells: the containers are fitted again after this layout.
            self.group_rects.iter_mut().for_each(|r| *r = None);
            let _ = self.ui.layout_mut(self.n.area);
            structure_changed = true;
        }
        let ag = self.session.window().active_group.min(n - 1);
        if ag != self.seen_group || structure_changed {
            self.seen_group = ag;
            self.frame = None;
            self.side_dirty = true;
            self.follow = true;
        }
        self.n.tabs = self.groups[ag].tabs;
        self.n.embed = self.groups[ag].embed;
        // Keyboard focus follows the focused group (unless it sits in a panel).
        if self
            .ui
            .focused()
            .is_some_and(|f| f != self.n.embed && self.groups.iter().any(|g| g.embed == f))
        {
            self.ui.set_focus(Some(self.n.embed));
        }
        for g in 0..n {
            let nodes = self.groups[g];
            let tabs: Vec<Tab> = self
                .session
                .group_sheet_infos(g)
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
                .widget::<TabBar>(nodes.tabs)
                .is_some_and(|b| b.tabs() != tabs)
                && let Some(b) = self.ui.widget_mut::<TabBar>(nodes.tabs)
            {
                b.set_tabs(tabs);
            }
            let bg = self
                .session
                .group_doc(g)
                .map_or(self.colors.background, |d| d.colors().background);
            if self
                .ui
                .widget::<Embed>(nodes.embed)
                .is_some_and(|e| e.bg != Some(bg))
                && let Some(e) = self.ui.widget_mut::<Embed>(nodes.embed)
            {
                e.bg = Some(bg);
            }
        }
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
        let filter = self.session.file_filter_for(&root);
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
            let name = self.session.folder_label(&f).unwrap_or_else(|| {
                f.file_name()
                    .map_or_else(|| f.display().to_string(), |n| n.to_string_lossy().into())
            });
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
            .all_sheet_infos()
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

    /// Plugins changed documents, settings or messages of this window
    /// outside its own input handling.
    pub fn plugin_changed(&mut self) {
        self.drain_session();
        self.plugin_redraw = true;
    }

    /// Whether plugins changed something since the last call.
    pub fn take_plugin_redraw(&mut self) -> bool {
        std::mem::take(&mut self.plugin_redraw)
    }

    fn drain_session(&mut self) {
        for (name, args) in self.session.take_shell_requests() {
            self.shell_command(&name, &args);
        }
        for m in self.session.take_messages() {
            self.set_message(m);
        }
        let reqs = self.session.take_app_requests();
        self.app_requests.extend(reqs);
        self.follow = true;
        self.frame = None;
    }

    fn shell_command(&mut self, name: &str, args: &Value) {
        match name {
            "show_overlay" => self.show_overlay(args),
            "hide_overlay" => self.hide_overlay(),
            "show_panel" => self.show_panel(args),
            "hide_panel" => self.hide_panel(),
            "build_select" => self.open_build_select(),
            "select_project" => self.open_project_picker(),
            "toggle_minimap" => {
                let on = !self.session.doc.minimap_on();
                self.session.window_mut().minimap = Some(on);
                self.update_layout_env();
            }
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
            "select_ui_theme" => {
                let choices = theme::theme_choices(self.session.packages());
                self.open_picker("theme", choices);
            }
            "select_color_scheme" => {
                let choices = theme::scheme_choices(self.session.packages());
                self.open_picker("color_scheme", choices);
            }
            "context_menu" | "tab_context_menu" | "status_bar_menu" | "reveal_in_side_bar"
            | "sidebar_new_file" | "sidebar_new_folder" | "sidebar_rename" | "sidebar_delete"
            | "sidebar_reveal" | "sidebar_copy_path" => self.menu_command(name, args),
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
            "move_tab" if self.tab_drag_abandoned => {}
            "drag_tab_start" => {
                if let Some(id) = a.args.get("id").and_then(Value::as_u64)
                    && let Some(from) = self.session.window().group_of(id)
                {
                    self.tab_drag = Some(TabDrag { id, from });
                }
            }
            "input_panel_accept" => self.input_accept(),
            "input_panel_cancel" => self.close_input(),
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
            "quick_panel_highlight" => {
                if let Some(i) = a.args.get("index").and_then(Value::as_u64) {
                    self.picker_preview(i as usize);
                    // A plugin quick panel reports the highlight.
                    let hl = match self.overlay.as_ref().map(|o| &o.kind) {
                        Some(OverlayKind::Plugin(p)) => p.highlight_token,
                        _ => None,
                    };
                    if let Some(tok) = hl {
                        self.queue_plugin_callback(tok, json!([i]));
                    }
                }
                // Goto Symbol previews the highlighted symbol.
                let target = a
                    .args
                    .get("index")
                    .and_then(Value::as_u64)
                    .and_then(|i| self.overlay.as_ref()?.targets.get(i as usize).cloned());
                if let Some(Target::Symbol(r)) = target {
                    if let Some(o) = &mut self.overlay {
                        o.previewed = true;
                    }
                    self.session.select_region(r);
                    self.follow = true;
                    self.frame = None;
                }
            }
            "output_open_line" => {
                if let Some(l) = a.args.get("line").and_then(Value::as_u64) {
                    self.session.open_result_at_line(l as usize);
                    self.drain_session();
                }
            }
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
            self.sync_plugin_input();
            actions.extend(self.ui.take_actions());
            if actions.is_empty() {
                break;
            }
            for a in actions {
                self.handle_action(a);
            }
        }
    }

    /// Sends a plugin input panel's `on_change` callback when its text
    /// changed since the last poll.
    fn sync_plugin_input(&mut self) {
        let Some(i) = &self.input else { return };
        let (node, tok, sent) = match &i.kind {
            menus::InputKind::Plugin {
                change: Some(tok),
                sent_generation,
                ..
            } => (i.node, *tok, *sent_generation),
            _ => return,
        };
        let Some(g) = input_panel::InputPanel::generation(&self.ui, node) else {
            return;
        };
        if g == sent {
            return;
        }
        if let Some(i) = &mut self.input
            && let menus::InputKind::Plugin {
                sent_generation, ..
            } = &mut i.kind
        {
            *sent_generation = g;
        }
        let text = input_panel::InputPanel::text(&self.ui, node).unwrap_or_default();
        self.queue_plugin_callback(tok, json!([text]));
    }

    // ---- find panel ---------------------------------------------------------------

    /// True while the find panel is shown.
    pub fn find_panel_visible(&self) -> bool {
        !self.ui.is_hidden(self.n.find)
    }

    fn show_panel(&mut self, args: &Value) {
        self.hide_overlay();
        let panel = args.get("panel").and_then(Value::as_str).unwrap_or("find");
        if let Some(name) = panel.strip_prefix("output.") {
            if self.panels.contains_key(name) {
                self.show_plugin_output_panel(name, args);
            } else if name == "exec" {
                self.show_output_panel(args);
            } else {
                app_event::log(&format!("panel {panel} is not implemented yet"));
            }
            return;
        }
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
        self.ui.set_hidden(self.n.output, true);
        self.ui.set_hidden(self.n.find, false);
        FindPanel::focus_find(&mut self.ui, self.n.find);
        self.active_panel = Some(panel.to_string());
        self.frame = None;
    }

    fn hide_panel(&mut self) {
        self.ui.set_hidden(self.n.find, true);
        self.ui.set_hidden(self.n.output, true);
        self.ui.set_focus(Some(self.n.embed));
        self.active_panel = None;
        self.frame = None;
    }

    // ---- build output panel -----------------------------------------------------------

    /// True while the build output panel is shown.
    pub fn output_panel_visible(&self) -> bool {
        !self.ui.is_hidden(self.n.output)
    }

    /// The panel takes about 30% of the window height.
    fn size_output_panel(&mut self) {
        let h = (self.size_px.1 as f32 / self.scale * 0.3).round().max(80.0);
        if let Some(l) = self.ui.layout_mut(self.n.output) {
            l.height = Length::Fixed(h);
        }
    }

    /// `show_panel {"panel": "output.exec"}`: replaces the find panel.
    fn show_output_panel(&mut self, args: &Value) {
        let toggle = args.get("toggle").and_then(Value::as_bool).unwrap_or(false);
        if toggle && self.output_panel_visible() {
            self.hide_panel();
            return;
        }
        self.ui.set_hidden(self.n.find, true);
        self.size_output_panel();
        self.output_source = OutputSource::Build;
        self.output_version = None;
        self.ui.set_hidden(self.n.output, false);
        self.ui.set_focus(Some(self.n.embed));
        self.active_panel = Some("output.exec".to_string());
        self.frame = None;
        self.sync_output_panel();
    }

    /// `show_panel {"panel": "output.NAME"}` for a plugin output panel:
    /// shows its document's text in the output panel widget.
    fn show_plugin_output_panel(&mut self, name: &str, args: &Value) {
        let shown = self.active_panel.as_deref() == Some(format!("output.{name}").as_str());
        let toggle = args.get("toggle").and_then(Value::as_bool).unwrap_or(false);
        if toggle && shown && self.output_panel_visible() {
            self.hide_panel();
            return;
        }
        self.ui.set_hidden(self.n.find, true);
        self.size_output_panel();
        self.output_source = OutputSource::Panel(name.to_string());
        self.panel_version = None;
        self.ui.set_hidden(self.n.output, false);
        self.ui.set_focus(Some(self.n.embed));
        self.active_panel = Some(format!("output.{name}"));
        self.frame = None;
        self.sync_output_panel();
    }

    /// The colours and font of the output panel widget, from the editor's.
    fn output_look(&self) -> (Rgba, Rgba, Option<String>, f32) {
        let colors = self.session.doc.colors();
        let font = self.session.font();
        let family = font.family.clone().unwrap_or_else(|| {
            if cfg!(target_os = "macos") {
                "Menlo"
            } else {
                "DejaVu Sans Mono"
            }
            .to_string()
        });
        let size = (font.size_pt - 1.0).max(8.0);
        (
            colors.background,
            Rgba::WHITE.with_alpha(215).over(colors.background),
            Some(family),
            size,
        )
    }

    /// Copies the shown output into the panel widget when it changed: the
    /// build output for `output.exec`, a plugin panel's document text for
    /// `output.NAME` (read-only display; refreshed on every change count).
    pub(crate) fn sync_output_panel(&mut self) {
        if self.output_source == OutputSource::Build {
            let b = self.session.build_state();
            if self.output_version == Some(b.version()) {
                return;
            }
            self.output_version = Some(b.version());
            let lines = b.lines().to_vec();
            let errors = b.error_lines();
            let look = self.output_look();
            if let Some(v) = self.ui.widget_mut::<OutputView>(self.n.output) {
                v.set_lines(lines);
                v.set_error_lines(errors);
                v.set_look(look.0, look.1, look.2, look.3);
            }
            return;
        }
        let OutputSource::Panel(name) = self.output_source.clone() else {
            return;
        };
        let Some(id) = self.panels.get(&name).map(|e| e.id) else {
            return;
        };
        let Some(doc) = self.session.document(id) else {
            return;
        };
        let cc = doc.view().buffer().change_count();
        if self.panel_version == Some((id, cc)) {
            return;
        }
        let text = doc.view().buffer().text();
        let lines: Vec<String> = text
            .split('\n')
            .map(|l| l.strip_suffix('\r').unwrap_or(l).to_string())
            .collect();
        let look = self.output_look();
        self.panel_version = Some((id, cc));
        if let Some(v) = self.ui.widget_mut::<OutputView>(self.n.output) {
            v.set_lines(lines);
            v.set_error_lines(std::iter::empty());
            v.set_look(look.0, look.1, look.2, look.3);
        }
    }

    /// `build {"select": true}`: a quick panel of systems and variants.
    fn open_build_select(&mut self) {
        self.hide_overlay();
        let choices = self.session.build_choices();
        if choices.is_empty() {
            self.set_message("No build systems".into());
            return;
        }
        let mut items = Vec::new();
        let mut targets = Vec::new();
        for (label, args) in choices {
            items.push(QuickPanelItem::new(&label));
            targets.push(Target::Command("build".into(), args));
        }
        self.open_overlay(
            Overlay {
                kind: OverlayKind::Palette,
                panel: self.n.root,
                targets,
                query: String::new(),
                mode: GotoQuery::Files,
                entries: Vec::new(),
                picker: None,
                symbols: None,
                saved: None,
                previewed: false,
            },
            QuickPanel::new(items),
            "",
            "Select build system",
        );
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

    /// Closes the overlay, undoing a symbol preview (cancel).
    fn hide_overlay(&mut self) {
        self.close_overlay(true, true);
    }

    /// `cancel`: the overlay was dismissed (a plugin panel's select token
    /// then fires with `-1`); false when a row was accepted.
    fn close_overlay(&mut self, restore: bool, cancel: bool) {
        if let Some(o) = self.overlay.take() {
            if cancel && let OverlayKind::Plugin(p) = &o.kind {
                self.queue_plugin_callback(p.select_token, json!([-1]));
            }
            if let Some(p) = &o.picker {
                // Dismissed without a selection: restore the view-local value
                // the preview replaced.
                if let Some(vs) = self.session.doc.settings().cloned() {
                    match &p.saved {
                        Some(v) => vs.set(p.key, v.clone()),
                        None => vs.erase(p.key),
                    }
                }
                self.session.sync_settings();
            }
            self.ui.remove(o.panel);
            self.ui.set_focus(Some(self.n.embed));
            self.frame = None;
            if let (true, true, Some((sel, scroll))) = (restore, o.previewed, o.saved) {
                self.session.doc.view_mut().set_selection(sel);
                self.session.scroll = scroll;
                self.follow = false;
            }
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
        self.session.hide_popup();
        let initial = args
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        match kind {
            OverlayKind::Palette => self.open_palette(),
            OverlayKind::Goto => self.open_goto(&initial),
            OverlayKind::Picker | OverlayKind::Menu | OverlayKind::Plugin(_) => {}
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
                picker: None,
                symbols: None,
                saved: None,
                previewed: false,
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
                // Labels use `/` separators on every platform.
                let rel = rel.to_string_lossy().replace('\\', "/");
                return if folders.len() > 1 {
                    let name = f
                        .file_name()
                        .map_or_else(String::new, |n| format!("{}/", n.to_string_lossy()));
                    format!("{name}{rel}")
                } else {
                    rel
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
                let mut files = Vec::new();
                for f in &folders {
                    let filter = self.session.file_filter_for(f);
                    let room = GOTO_FILE_CAP.saturating_sub(files.len());
                    files.extend(files::list_files(std::slice::from_ref(f), room, &filter));
                }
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
                picker: None,
                symbols: None,
                saved: Some((
                    self.session.doc.view().selection().clone(),
                    self.session.scroll,
                )),
                previewed: false,
            },
            QuickPanel::new(items).with_path_matching(true),
            initial,
            "Go to file, @symbol or :line",
        );
    }

    /// Opens a quick panel over `choices` that previews each row by writing
    /// it to the view-local setting `key` (`"theme"` or `"color_scheme"`),
    /// writes the chosen one to the User Preferences on select, and restores
    /// the previous value on cancel.
    fn open_picker(&mut self, key: &'static str, choices: Vec<theme::Choice>) {
        // Only a view-local value is replaced by the preview; a value coming
        // from a lower layer must stay untouched on cancel.
        let saved = self.session.doc.settings().and_then(|s| {
            (s.layer_of(key) == Some(hl_settings::Layer::View))
                .then(|| s.get(key))
                .flatten()
        });
        let items: Vec<QuickPanelItem> = choices
            .iter()
            .map(|c| QuickPanelItem::new(&c.display))
            .collect();
        let targets: Vec<Target> = choices
            .into_iter()
            .map(|c| Target::Picker(key, c.value))
            .collect();
        let placeholder = match key {
            "theme" => "Select UI theme",
            _ => "Select color scheme",
        };
        self.open_overlay(
            Overlay {
                kind: OverlayKind::Picker,
                panel: self.n.root,
                targets,
                query: String::new(),
                mode: GotoQuery::Files,
                entries: Vec::new(),
                picker: Some(PickerState { key, saved }),
                symbols: None,
                saved: None,
                previewed: false,
            },
            QuickPanel::new(items),
            "",
            placeholder,
        );
    }

    /// Previews the highlighted picker row: writes its value to the
    /// view-local `key` (the style is rebuilt on the next layout).
    fn picker_preview(&mut self, index: usize) {
        let Some(o) = &self.overlay else { return };
        if o.kind != OverlayKind::Picker {
            return;
        }
        let Some(Target::Picker(key, value)) = o.targets.get(index) else {
            return;
        };
        let (key, value) = (*key, Value::String(value.clone()));
        if let Some(vs) = self.session.doc.settings().cloned() {
            vs.set(key, value);
        }
        self.session.sync_settings();
    }

    fn open_overlay(
        &mut self,
        overlay: Overlay,
        panel: QuickPanel,
        initial: &str,
        placeholder: &str,
    ) {
        let w = self.size_px.0 as f32 / self.scale;
        self.open_overlay_at(
            overlay,
            panel,
            QuickPanel::top_centre(w),
            initial,
            placeholder,
        );
    }

    /// [`open_overlay`](Self::open_overlay) at a given logical rectangle.
    fn open_overlay_at(
        &mut self,
        mut overlay: Overlay,
        panel: QuickPanel,
        rect: hl_ui::Rect,
        initial: &str,
        placeholder: &str,
    ) {
        let node = QuickPanel::build_with(
            &mut self.ui,
            self.n.root,
            rect,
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
        let rebuild = mode != o.mode || !matches!(mode, GotoQuery::Files | GotoQuery::Symbol);
        let entries = o.entries.clone();
        let need_symbols = mode == GotoQuery::Symbol && o.symbols.is_none();
        if let Some(o) = &mut self.overlay {
            o.query = q.clone();
        }
        if !rebuild {
            return;
        }
        if need_symbols {
            let syms = self.session.doc.symbols();
            if let Some(o) = &mut self.overlay {
                o.symbols = Some(syms);
            }
        }
        let syms = self
            .overlay
            .as_ref()
            .and_then(|o| o.symbols.clone())
            .unwrap_or_default();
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
            GotoQuery::Symbol => {
                let buf = self.session.doc.view().buffer();
                syms.iter()
                    .map(|s| {
                        let line = buf.line_of(s.region.start) + 1;
                        let item = QuickPanelItem::new(format!("@{}", s.name))
                            .with_annotation(format!(":{line}"));
                        let item = match symbol_kind(s.kind) {
                            Some((letter, name)) => item.with_kind(letter, name),
                            None => item,
                        };
                        (item, Target::Symbol(s.region.clone()))
                    })
                    .unzip()
            }
            GotoQuery::FileSymbol => (
                vec![
                    QuickPanelItem::new(&q)
                        .with_details(["Symbols of other files are not yet supported"]),
                ],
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
        let plugin = match self.overlay.as_ref().map(|o| &o.kind) {
            Some(OverlayKind::Plugin(p)) => Some(*p),
            _ => None,
        };
        let target = self
            .overlay
            .as_ref()
            .and_then(|o| o.targets.get(index))
            .cloned();
        self.close_overlay(false, false);
        if let Some(p) = plugin {
            // A plugin quick panel: the done token fires with the index.
            self.queue_plugin_callback(p.select_token, json!([index]));
            return;
        }
        if let Some(t) = target {
            self.run_target(&t);
        }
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
            Target::Picker(key, value) => {
                // The view-local preview was restored by hide_overlay; now
                // persist the choice in the User Preferences and reload.
                if let Err(e) = self
                    .session
                    .save_preference(key, &Value::String(value.clone()))
                {
                    app_event::log(&format!("save {key}: {e}"));
                }
                let _ = self.ui.layout_mut(self.n.root);
                self.frame = None;
            }
            Target::Symbol(r) => {
                self.session.select_region(r.clone());
                self.follow = true;
                self.frame = None;
            }
            Target::Menu(entries, (x, y)) => self.open_menu(entries.clone(), *x, *y),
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

    // ---- plugin panels -----------------------------------------------------------

    /// Queues a `callback` notification for the plugin host: `(token, args)`.
    /// The host flushes the queue from the event loop
    /// ([`crate::plugins::PluginHost::after_input`]).
    pub fn queue_plugin_callback(&mut self, token: u64, args: Value) {
        self.plugin_callbacks.push((token, args));
    }

    /// The queued `callback` notifications, taken.
    pub fn take_plugin_callbacks(&mut self) -> Vec<(u64, Value)> {
        std::mem::take(&mut self.plugin_callbacks)
    }

    /// Opens a plugin quick panel (`window.show_quick_panel`) over `items`.
    /// `select_token` gets `[index]` on accept and `[-1]` when the panel is
    /// cancelled (including by a newer overlay opening); `highlight_token`,
    /// if any, `[index]` per highlight change. `selected_index` is the
    /// initially highlighted original item index (`-1`: the first).
    pub fn open_plugin_quick_panel(
        &mut self,
        items: Vec<QuickPanelItem>,
        selected_index: i64,
        placeholder: &str,
        select_token: u64,
        highlight_token: Option<u64>,
    ) {
        // Only one overlay at a time: this cancels the previous one (its
        // select token fires with -1).
        self.hide_overlay();
        self.session.hide_popup();
        self.open_overlay(
            Overlay {
                kind: OverlayKind::Plugin(PluginQuick {
                    select_token,
                    highlight_token,
                }),
                panel: self.n.root,
                targets: Vec::new(),
                query: String::new(),
                mode: GotoQuery::Files,
                entries: Vec::new(),
                picker: None,
                symbols: None,
                saved: None,
                previewed: false,
            },
            QuickPanel::new(items),
            "",
            placeholder,
        );
        if selected_index >= 0
            && let Some(o) = &self.overlay
            && let Some(p) = self.ui.widget_mut::<QuickPanel>(o.panel)
        {
            p.select_original(selected_index as usize);
        }
    }

    /// `window.create_output_panel`: a hidden scratch document named `name`
    /// (no tab, not in `window.views()`), shown while its panel is visible.
    /// Returns its id; an existing panel of that name is returned as is.
    pub fn create_output_panel(&mut self, name: &str, unlisted: bool) -> DocId {
        if let Some(e) = self.panels.get(name) {
            return e.id;
        }
        let doc = self.session.new_scratch_doc(name, "");
        let id = self.session.add_hidden_doc(doc);
        self.panels
            .insert(name.to_owned(), PanelEntry { id, unlisted });
        id
    }

    /// The document of the output panel `name`, if it exists.
    pub fn panel_doc(&self, name: &str) -> Option<DocId> {
        self.panels.get(name).map(|e| e.id)
    }

    /// The panel name (`"exec"`) whose document is `id`, if any.
    pub fn panel_name_of(&self, id: DocId) -> Option<String> {
        self.panels
            .iter()
            .find(|(_, e)| e.id == id)
            .map(|(n, _)| n.clone())
    }

    /// `window.destroy_output_panel`: drops the panel and its document (and
    /// hides the panel if it was shown).
    pub fn destroy_output_panel(&mut self, name: &str) {
        if let Some(e) = self.panels.remove(name) {
            if self.output_source == OutputSource::Panel(name.to_string()) {
                self.hide_panel();
            }
            self.session.remove_hidden_doc(e.id);
        }
    }

    /// `window.panels`: the listed panels, as `"output.NAME"`.
    pub fn panel_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .panels
            .iter()
            .filter(|(_, e)| !e.unlisted)
            .map(|(n, _)| format!("output.{n}"))
            .collect();
        names.sort();
        names
    }

    /// `window.active_panel`: the shown panel's name, e.g. `"output.exec"`.
    pub fn active_panel(&self) -> Option<String> {
        self.active_panel.clone()
    }

    /// The lines the output panel widget currently shows (tests).
    #[cfg(test)]
    pub fn output_panel_lines(&self) -> Vec<String> {
        self.ui
            .widget::<OutputView>(self.n.output)
            .map(|v| v.lines().to_vec())
            .unwrap_or_default()
    }

    // ---- input: pointer ---------------------------------------------------------------

    fn editor_focused(&self) -> bool {
        self.ui
            .focused()
            .is_none_or(|f| self.groups.iter().any(|g| g.embed == f))
    }

    /// The group whose area (tab bar or text) contains the window point.
    fn group_at_point(&self, pos: Point) -> Option<usize> {
        let mut cur = self.ui.hit_test(pos);
        while let Some(n) = cur {
            if let Some(g) = self.groups.iter().position(|g| g.container == n) {
                return Some(g);
            }
            cur = self.ui.parent(n);
        }
        None
    }

    /// The group whose cell contains the window point (tab bar or editor).
    /// Unlike [`group_at_point`](Self::group_at_point) it ignores overlay
    /// nodes, and the divider gaps belong to the group on their left / top.
    fn group_cell_at(&self, pos: Point) -> Option<usize> {
        let area = self.ui.rect(self.n.area)?;
        if !area.contains(pos) {
            return None;
        }
        let (x, y) = ((pos.x - area.x) / self.scale, (pos.y - area.y) / self.scale);
        self.group_rects.iter().position(|r| {
            r.is_some_and(|r| {
                x >= r.x && x < r.right() + GROUP_GAP && y >= r.y && y < r.bottom() + GROUP_GAP
            })
        })
    }

    /// Where a tab released at window point `(x, y)` would land: the group
    /// under it (never `exclude`) and, over its tab bar, the insertion index.
    fn drop_target_at(&self, x: f32, y: f32, exclude: Option<usize>) -> Option<DropTarget> {
        let group = self
            .group_cell_at(Point::new(x, y))
            .filter(|&g| Some(g) != exclude)?;
        let nodes = self.groups[group];
        let over_bar = self
            .ui
            .rect(nodes.tabs)
            .is_some_and(|r| y >= r.y && y < r.bottom());
        let index = over_bar
            .then(|| {
                let content = self.ui.content_rect(nodes.tabs)?;
                let bar = self.ui.widget::<TabBar>(nodes.tabs)?;
                Some(bar.insertion_index(x, content))
            })
            .flatten();
        Some(DropTarget { group, index })
    }

    /// Follows a tab drag: where would the tab land if released at `(x, y)`?
    fn update_tab_drop(&mut self, x: f32, y: f32) {
        let Some(drag) = self.tab_drag else { return };
        let target = self.drop_target_at(x, y, Some(drag.from));
        self.set_tab_drop(target);
    }

    /// The document whose tab is being dragged from this window, if any.
    pub fn tab_drag_id(&self) -> Option<DocId> {
        self.tab_drag.map(|d| d.id)
    }

    /// What the drag ghost shows for the dragged tab, while the pointer
    /// (window-local physical px) is outside the tab strip the drag started
    /// in. `None` without a drag, or while over that strip (the strip itself
    /// is the feedback there, like Sublime).
    pub fn tab_drag_ghost(&mut self, x: f32, y: f32) -> Option<crate::ghost::GhostContent> {
        let drag = self.tab_drag?;
        self.ensure_layout();
        let over_strip = self
            .groups
            .get(drag.from)
            .and_then(|g| self.ui.rect(g.tabs))
            .is_some_and(|r| r.contains(hl_ui::Point::new(x, y)));
        if over_strip {
            return None;
        }
        let info = self
            .session
            .all_sheet_infos()
            .into_iter()
            .find(|s| s.id == drag.id)?;
        Some(crate::ghost::GhostContent::new(
            info.title,
            info.dirty,
            &self.session.doc.colors(),
        ))
    }

    /// Gives up the tab drag of this window (Escape, or the app takes the
    /// drop to another window / a new window). Returns the dragged document.
    /// The tab bar's own press stays until the button is released; its
    /// reorder is suppressed.
    pub fn abandon_tab_drag(&mut self) -> Option<DocId> {
        let id = self.tab_drag_id();
        if id.is_some() {
            self.tab_drag = None;
            self.tab_drag_abandoned = true;
            self.set_tab_drop(None);
        }
        id
    }

    /// A tab from another window is dragged over this one: shows where it
    /// would land when `pos` (physical px, window-local) is given, hides the
    /// indicator on `None`. Any group qualifies.
    pub fn foreign_tab_hover(&mut self, pos: Option<(f32, f32)>) {
        self.ensure_layout();
        let target = pos.and_then(|(x, y)| self.drop_target_at(x, y, None));
        self.set_tab_drop(target);
    }

    /// The drop target of the last hover: group and insertion index.
    pub fn tab_drop_target(&self) -> Option<DropTarget> {
        self.tab_drop
    }

    /// Documents came or went behind the shell's back (a tab moved between
    /// windows): refresh everything derived from the session.
    pub fn tabs_changed(&mut self) {
        self.drain_session();
        self.invalidate();
        self.follow = true;
    }

    /// Sets the drop target and shows / moves / hides the indicator.
    fn set_tab_drop(&mut self, target: Option<DropTarget>) {
        if self.tab_drop == target && (target.is_none() == self.drop_node.is_none()) {
            return;
        }
        self.tab_drop = target;
        if let Some(n) = self.drop_node.take() {
            self.ui.remove(n);
        }
        let Some(t) = target else { return };
        let Some(area) = self.ui.rect(self.n.area) else {
            return;
        };
        let nodes = self.groups[t.group];
        let s = self.scale;
        let rect = match t.index {
            None => self.group_rects.get(t.group).copied().flatten(),
            Some(i) => {
                let content = self.ui.content_rect(nodes.tabs);
                let bar = self.ui.rect(nodes.tabs);
                match (content, bar, self.ui.widget::<TabBar>(nodes.tabs)) {
                    (Some(c), Some(b), Some(w)) => {
                        let x = w.boundary_x(i, c);
                        Some(hl_ui::Rect::new(
                            (x - area.x) / s - 1.0,
                            (b.y - area.y) / s,
                            2.0,
                            b.h / s,
                        ))
                    }
                    _ => None,
                }
            }
        };
        let Some(rect) = rect else { return };
        let node = self
            .ui
            .add(
                self.n.area,
                if t.index.is_some() {
                    "tab_drop_indicator"
                } else {
                    "tab_drop_overlay"
                },
                LayoutStyle {
                    position: hl_ui::Position::Absolute(rect),
                    ..LayoutStyle::default()
                },
                Container,
            )
            .expect("area");
        self.drop_node = Some(node);
    }

    /// The button went up: drop the dragged tab into the target group.
    fn finish_tab_drag(&mut self) {
        let drag = self.tab_drag.take();
        let target = self.tab_drop;
        self.set_tab_drop(None);
        if let (Some(d), Some(t)) = (drag, target)
            && self.session.move_tab_to_group(d.id, t.group, t.index)
        {
            self.drain_session();
            self.frame = None;
            self.side_dirty = true;
            self.follow = true;
        }
    }

    /// The splitter under the window point: `(vertical, grid line)`.
    fn splitter_at(&self, x: f32, y: f32) -> Option<(bool, usize)> {
        let area = self.ui.rect(self.n.area)?;
        if area.w < 1.0 || area.h < 1.0 || self.groups.len() < 2 {
            return None;
        }
        if x < area.x || y < area.y || x > area.right() || y > area.bottom() {
            return None;
        }
        // Only the gap and the groups' edges count; widgets above (an
        // overlay) keep their clicks.
        let tol = SPLITTER_GRAB * self.scale;
        self.session.window().layout.splitter_at(
            (x - area.x) / area.w,
            (y - area.y) / area.h,
            tol / area.w,
            tol / area.h,
        )
    }

    /// The mouse cursor the splitter under `(x, y)` wants: `Some(true)` for
    /// a column splitter (resize left / right).
    pub fn splitter_cursor(&self, x: f32, y: f32) -> Option<bool> {
        let hit = self.splitter.or_else(|| self.splitter_at(x, y));
        hit.map(|(vertical, _)| vertical)
    }

    /// Moves the dragged splitter to the window point.
    fn drag_splitter(&mut self, x: f32, y: f32) {
        let Some((vertical, idx)) = self.splitter else {
            return;
        };
        let Some(area) = self.ui.rect(self.n.area) else {
            return;
        };
        let to = if vertical {
            (x - area.x) / area.w
        } else {
            (y - area.y) / area.h
        };
        let before = self.session.window().layout.clone();
        self.session
            .window_mut()
            .layout
            .drag_splitter(vertical, idx, to);
        if self.session.window().layout != before {
            self.frame = None;
            self.side_dirty = true;
        }
    }

    /// The pointer moved to `(x, y)` (physical px).
    pub fn pointer_moved(&mut self, x: f32, y: f32) {
        self.ensure_layout();
        self.ed.mouse_pos = (x, y);
        let hot = self.splitter.or_else(|| self.splitter_at(x, y));
        self.update_divider_state(hot);
        if self.splitter.is_some() {
            self.drag_splitter(x, y);
            return;
        }
        self.ui.dispatch(&Event::PointerMove(Point::new(x, y)));
        self.process_actions();
        if self.tab_drag.is_some() {
            self.update_tab_drop(x, y);
        }
        self.update_hover();
        if self.ed.minimap_drag {
            let (_, ly) = self.local((x, y));
            self.minimap_scroll(ly);
        }
        if self.ed.drag.is_some() {
            self.mouse_drag();
        }
    }

    /// The pointer left the window.
    pub fn pointer_left(&mut self) {
        if self.session.doc.set_fold_hover(false) {
            self.frame = None;
        }
        self.ui.dispatch(&Event::PointerLeave);
        self.update_divider_state(None);
    }

    /// True if the pointer at `(x, y)` is over the editor (text cursor).
    pub fn over_editor(&self, x: f32, y: f32) -> bool {
        let hit = self.ui.hit_test(Point::new(x, y));
        hit.is_some() && self.groups.iter().any(|g| Some(g.embed) == hit)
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
        if self.input_outside(pos) {
            self.close_input();
            return;
        }
        if button == MouseButton::Left
            && let Some(sp) = self.splitter_at(x, y)
        {
            self.splitter = Some(sp);
            self.update_divider_state(Some(sp));
            return;
        }
        self.session.hide_popup();
        // A click in another group focuses it first (the click then lands
        // in the newly focused group).
        if let Some(g) = self.group_at_point(pos)
            && g != self.session.window().active_group
        {
            self.session.focus_group(g);
            self.drain_session();
            self.side_dirty = true;
            self.ensure_layout();
        }
        let over_editor = self.over_editor(x, y);
        self.ui.dispatch(&Event::PointerDown {
            pos,
            button,
            clicks,
            mods: mods_from(mods),
        });
        self.process_actions();
        if over_editor && button == MouseButton::Right {
            self.editor_context_menu(x, y);
            return;
        }
        if over_editor && button == MouseButton::Left {
            let (lx, ly) = self.local((x, y));
            if self.minimap_left().is_some_and(|l| lx >= l) {
                self.ed.minimap_drag = true;
                self.minimap_scroll(ly);
            } else if !self.fold_click(lx, ly) {
                self.editor_mouse_down(mods_from(mods), u32::from(clicks));
            }
        }
    }

    /// A mouse button went up.
    pub fn pointer_up(&mut self, x: f32, y: f32, button: MouseButton, mods: Modifiers) {
        self.ensure_layout();
        if button == MouseButton::Left && self.tab_drag.is_some() {
            self.update_tab_drop(x, y);
        }
        self.ui.dispatch(&Event::PointerUp {
            pos: Point::new(x, y),
            button,
            mods: mods_from(mods),
        });
        self.process_actions();
        if button == MouseButton::Left {
            self.finish_tab_drag();
            self.tab_drag_abandoned = false;
            self.splitter = None;
            let hot = self.splitter_at(x, y);
            self.update_divider_state(hot);
            self.end_drag();
        }
    }

    /// Stop any drag selection (button released or focus lost).
    pub fn end_drag(&mut self) {
        self.tab_drag = None;
        self.set_tab_drop(None);
        self.ed.drag = None;
        self.ed.minimap_drag = false;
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
            // The group under the pointer scrolls, focused or not.
            let g = self
                .group_at_point(pos)
                .unwrap_or(self.session.window().active_group);
            self.session.scroll_group(g, dx, dy);
            self.frame = None;
            self.side_dirty = true;
        }
    }

    /// Scroll the editor by line-based wheel steps: `lines` of text lines.
    pub fn line_height_px(&self) -> f32 {
        frame::line_height(self.session.font(), self.scale)
    }

    // ---- plugin API geometry (view.* viewport methods) --------------------------------

    /// The layout context of document `doc`'s view for the plugin API:
    /// font, scale, the document's scroll, and the editor's size/origin in
    /// the window. `None` if the document is not open. Without a window
    /// layout the size falls back to the window's `size_px`.
    pub fn view_geom(&self, doc: DocId) -> Option<crate::plugins::geom::ViewGeom> {
        let ses = &self.session;
        let d = ses.document(doc)?;
        Some(crate::plugins::geom::ViewGeom {
            font: ses.font().clone(),
            scale: self.scale,
            scroll_px: ses.scroll_of(doc),
            size_px: self.editor_size(),
            origin_px: self.origin(),
            gutter: true,
            fold_buttons: d.fold_buttons(),
        })
    }

    /// Sets document `doc`'s scroll (physical px), stops caret following and
    /// drops the built frame.
    pub fn set_view_scroll(&mut self, doc: DocId, scroll: (f32, f32)) {
        self.session.set_scroll_of(doc, scroll);
        self.follow = false;
        self.frame = None;
        self.side_dirty = true;
    }

    /// `view.set_viewport_position`: scrolls `doc` to `xy` (DIPs).
    pub fn plugin_set_viewport_position(&mut self, doc: DocId, xy: (f32, f32)) {
        let Some(g) = self.view_geom(doc) else {
            return;
        };
        let scroll = self.session.document(doc).map_or((0.0, 0.0), |d| {
            crate::plugins::geom::clamp_viewport_scroll(d, &g, xy)
        });
        self.set_view_scroll(doc, scroll);
    }

    /// `view.show`: scrolls `doc` minimally to reveal `region`.
    pub fn plugin_show(
        &mut self,
        doc: DocId,
        region: Region,
        show_surrounds: bool,
        keep_to_left: bool,
    ) {
        let Some(g) = self.view_geom(doc) else {
            return;
        };
        let scroll = self.session.document(doc).map_or((0.0, 0.0), |d| {
            crate::plugins::geom::scroll_to_reveal(d, &g, region, show_surrounds, keep_to_left)
        });
        self.set_view_scroll(doc, scroll);
    }

    /// `view.show_at_center`: scrolls `doc` so `region` is centered.
    pub fn plugin_show_at_center(&mut self, doc: DocId, region: Region) {
        let Some(g) = self.view_geom(doc) else {
            return;
        };
        let scroll = self.session.document(doc).map_or((0.0, 0.0), |d| {
            crate::plugins::geom::scroll_to_center(d, &g, region)
        });
        self.set_view_scroll(doc, scroll);
    }

    // ---- input: editor mouse -----------------------------------------------------------

    /// Buffer position under an editor-local point.
    fn point_at(&mut self, x: f32, y: f32) -> Option<usize> {
        self.ensure_frame();
        let frame = self.frame.as_ref()?;
        let m = self.metrics.as_ref()?;
        let y = y.clamp(0.0, frame.size_px.1 as f32 - 1.0);
        let buf = self.session.doc.view().buffer();
        let view_has_folds = !self.session.doc.view().folds().is_empty();
        let hit = m.borrow_mut().hit_test(frame, x, y);
        Some(match hit {
            Some((i, col)) => {
                let line = frame.lines[i].number;
                if view_has_folds {
                    self.session.doc.view().display_line(line).pos_of(col)
                } else {
                    buf.line_region(line).a + col
                }
            }
            None => buf.len(),
        })
    }

    /// Editor-local x where the minimap starts, if it is shown.
    fn minimap_left(&mut self) -> Option<f32> {
        let w = self.session.doc.minimap_width_px(self.scale);
        (w > 0.0).then(|| self.editor_size().0 as f32 - w)
    }

    /// Scroll the editor so the minimap line at editor-local `y` is centred.
    fn minimap_scroll(&mut self, y: f32) {
        self.ensure_frame();
        let lh = self.line_height_px();
        if let Some(top) = self.session.doc.minimap_target(y) {
            let s = &mut self.session;
            s.doc.scroll_to_visible(top, lh, &mut s.scroll);
            self.frame = None;
        }
    }

    /// Show the open-fold arrows while the pointer is over the gutter.
    fn update_hover(&mut self) {
        if !self.session.doc.fold_buttons() {
            return;
        }
        let (x, y) = self.local(self.ed.mouse_pos);
        let over = self.over_editor(self.ed.mouse_pos.0, self.ed.mouse_pos.1)
            && y >= 0.0
            && x < self.gutter_width();
        if self.session.doc.set_fold_hover(over) {
            self.frame = None;
        }
    }

    /// A click at editor-local `(x, y)` on a fold arrow or a fold marker:
    /// toggles / unfolds it. True if it was one.
    fn fold_click(&mut self, x: f32, y: f32) -> bool {
        self.ensure_frame();
        let Some(metrics) = self.metrics.clone() else {
            return false;
        };
        let lh = self.line_height_px();
        let gw = self.gutter_width();
        let Some(frame) = self.frame.as_ref() else {
            return false;
        };
        let i = ((y + frame.scroll_px.1) / lh).floor();
        if y < 0.0 || i < 0.0 {
            return false;
        }
        let Some(line) = frame.lines.get(i as usize) else {
            return false;
        };
        let fold_w = (FOLD_COLUMN * self.scale).round();
        if frame.fold_buttons && x >= gw - fold_w && x < gw {
            if line.first_row && line.fold_button != FoldButton::None {
                let n = line.number;
                self.session
                    .doc
                    .run_command("toggle_fold", &json!({"line": n}));
                self.frame = None;
                return true;
            }
            return false;
        }
        let mut hit = None;
        for &c in &line.fold_markers {
            let mut m = metrics.borrow_mut();
            let (x0, x1) = (m.x_for_col(frame, line, c), m.x_for_col(frame, line, c + 1));
            if x >= x0 && x < x1 {
                hit = Some(c);
            }
        }
        let Some(col) = hit else { return false };
        let dl = self.session.doc.view().display_line(line.number);
        if let Some((_, f)) = dl.markers().into_iter().find(|&(c, _)| c == col) {
            let probe = Region::new(f.begin() + 1, f.end().max(f.begin() + 1));
            self.session.doc.view_mut().unfold_regions(&[probe]);
            self.frame = None;
            return true;
        }
        false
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
        if press.key == Key::Escape && press.mods == Modifiers::NONE && self.tab_drag.is_some() {
            self.abandon_tab_drag();
            return true;
        }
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
        if self.editor_focused()
            && press.mods == Modifiers::NONE
            && self.session.popup().is_some()
            && matches!(press.key, Key::Up | Key::Down)
        {
            self.session
                .popup_move(if press.key == Key::Down { 1 } else { -1 });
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
            // Parse with the session's (host) platform: "primary" is ⌘ on
            // macOS and Ctrl elsewhere, and the keymap binds accordingly.
            let p = KeyPress::parse(k, self.s.session.platform()).unwrap();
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
        let want_annotation = if cfg!(target_os = "macos") {
            "⌘S"
        } else {
            "Ctrl+S"
        };
        assert_eq!(save.annotation, want_annotation);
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
        // A plain text file has no symbols; file@symbol is unsupported.
        f.run("show_overlay", json!({"overlay": "goto", "text": "@"}));
        f.typ("x");
        assert!(f.s.overlay_rows().is_empty());
        f.run("show_overlay", json!({"overlay": "goto", "text": "b.txt@"}));
        assert_eq!(f.s.overlay_rows().len(), 1);
    }

    fn plugin_items() -> Vec<QuickPanelItem> {
        vec![
            QuickPanelItem::new("alpha"),
            QuickPanelItem::new("beta").with_details(["a detail"]),
            QuickPanelItem::new("gamma")
                .with_annotation("ann")
                .with_kind("f", "function"),
        ]
    }

    #[test]
    fn plugin_quick_panel_highlight_select_and_cancel() {
        let mut f = fx(FILES, true);
        f.s.open_plugin_quick_panel(plugin_items(), 1, "pick one", 11, Some(12));
        assert!(f.s.overlay_visible());
        assert_eq!(f.s.overlay_rows(), ["alpha", "beta", "gamma"]);
        // The initial highlight (selected_index = 1) is reported once the
        // actions are processed.
        f.s.process_actions();
        assert_eq!(f.s.take_plugin_callbacks(), vec![(12, json!([1]))]);
        // Moving the highlight reports it; filtering keeps the original index.
        f.key("down");
        assert_eq!(f.s.take_plugin_callbacks(), vec![(12, json!([2]))]);
        f.typ("alp");
        assert_eq!(f.s.overlay_rows(), ["alpha"]);
        f.s.take_plugin_callbacks();
        // Enter accepts: the select token fires with the original index.
        f.key("enter");
        assert!(!f.s.overlay_visible());
        assert_eq!(f.s.take_plugin_callbacks(), vec![(11, json!([0]))]);
        // Escape cancels: the select token fires with -1.
        f.s.open_plugin_quick_panel(plugin_items(), -1, "pick", 21, None);
        f.key("escape");
        assert!(!f.s.overlay_visible());
        assert_eq!(f.s.take_plugin_callbacks(), vec![(21, json!([-1]))]);
        // Opening a new panel cancels the open one (its token fires -1).
        f.s.open_plugin_quick_panel(plugin_items(), -1, "pick", 31, None);
        f.s.open_plugin_quick_panel(plugin_items(), -1, "pick", 32, None);
        assert_eq!(f.s.take_plugin_callbacks(), vec![(31, json!([-1]))]);
        f.key("escape");
        assert_eq!(f.s.take_plugin_callbacks(), vec![(32, json!([-1]))]);
        // A native overlay cancels a plugin panel the same way.
        f.s.open_plugin_quick_panel(plugin_items(), -1, "pick", 41, None);
        f.run("show_overlay", json!({"overlay": "command_palette"}));
        assert!(f.s.overlay_visible());
        assert_eq!(f.s.take_plugin_callbacks(), vec![(41, json!([-1]))]);
    }

    #[test]
    fn plugin_output_panel_lifecycle_and_display() {
        let mut f = fx(FILES, true);
        let tabs = f.s.session.doc_ids();
        let id = f.s.create_output_panel("log", false);
        // A hidden document: no tab, not among the window's views.
        assert!(!f.s.session.window().contains(id));
        assert_eq!(f.s.session.doc_ids(), tabs);
        assert_eq!(f.s.panel_doc("log"), Some(id));
        assert_eq!(f.s.panel_doc("nope"), None);
        assert_eq!(f.s.panel_names(), ["output.log"]);
        // Unlisted panels are not listed.
        f.s.create_output_panel("secret", true);
        assert_eq!(f.s.panel_names(), ["output.log"]);
        // It is a writable scratch document.
        let doc = f.s.session.document_mut(id).unwrap();
        doc.view_mut().edit_replace(Region::point(0), "one\ntwo\n");
        assert!(doc.is_scratch());
        // show_panel shows it in the output widget and reports active_panel.
        f.run("show_panel", json!({"panel": "output.log"}));
        assert!(f.s.output_panel_visible());
        assert_eq!(f.s.active_panel().as_deref(), Some("output.log"));
        assert_eq!(f.s.output_panel_lines(), ["one", "two", ""]);
        // Edits refresh the display (change count).
        f.s.session
            .document_mut(id)
            .unwrap()
            .view_mut()
            .edit_replace(Region::point(8), "three\n");
        f.s.sync_output_panel();
        assert_eq!(f.s.output_panel_lines(), ["one", "two", "three", ""]);
        // toggle hides it again.
        f.run("show_panel", json!({"panel": "output.log", "toggle": true}));
        assert!(!f.s.output_panel_visible());
        assert_eq!(f.s.active_panel(), None);
        // The build panel still works and takes over the widget.
        f.run("show_panel", json!({"panel": "output.exec"}));
        assert!(f.s.output_panel_visible());
        assert_eq!(f.s.active_panel().as_deref(), Some("output.exec"));
        // hide_panel clears the active panel.
        f.run("hide_panel", Value::Null);
        assert!(!f.s.output_panel_visible());
        assert_eq!(f.s.active_panel(), None);
        // destroy drops the document and hides a shown panel.
        f.run("show_panel", json!({"panel": "output.log"}));
        assert!(f.s.output_panel_visible());
        f.s.destroy_output_panel("log");
        assert_eq!(f.s.panel_doc("log"), None);
        assert!(f.s.session.document(id).is_none());
        assert!(!f.s.output_panel_visible());
        assert_eq!(f.s.active_panel(), None);
        // An unknown output panel is a no-op with a log line.
        f.run("show_panel", json!({"panel": "output.unknown"}));
        assert!(!f.s.output_panel_visible());
    }

    const RS: &[(&str, &str)] = &[
        (
            "a.rs",
            "fn alpha() {}\n\nfn beta() {}\n\nfn gamma() {\n    (1 + (2))\n}\n",
        ),
        ("b.txt", "hello_world helper\n"),
    ];

    fn caret_line(f: &Fx) -> usize {
        f.s.session.doc.caret().0
    }

    #[test]
    fn goto_symbol_lists_filters_previews_and_jumps() {
        let mut f = fx(RS, false);
        f.run("show_overlay", json!({"overlay": "goto", "text": "@"}));
        let mut all = f.s.overlay_rows();
        all.sort();
        assert_eq!(all, ["@alpha", "@beta", "@gamma"]);
        f.typ("gam");
        assert_eq!(f.s.overlay_rows()[0], "@gamma");
        // The highlighted symbol is previewed (the caret moved)...
        assert_eq!(caret_line(&f), 4);
        // ... and Escape puts everything back.
        f.key("escape");
        assert!(!f.s.overlay_visible());
        assert_eq!(f.s.session.doc.caret(), (0, 0));
        // Selecting jumps and selects the name.
        f.run("show_overlay", json!({"overlay": "goto", "text": "@bet"}));
        f.key("enter");
        let doc = &f.s.session.doc;
        let r = doc.view().selection().last().unwrap();
        assert_eq!(doc.view().buffer().substr(r), "beta");
        assert_eq!(caret_line(&f), 2);
    }

    #[test]
    fn goto_symbol_binding_and_goto_definition_message() {
        let mut f = fx(RS, false);
        f.key("primary+r"); // ⌘R on macOS, Ctrl+R elsewhere; both bound
        assert!(f.s.overlay_visible());
        assert_eq!(f.s.overlay_rows().len(), 3);
        f.key("escape");
        f.run("select_by_index", json!({"index": 1}));
        f.run("move_to", json!({"to": "eof"}));
        f.key("f12");
        assert_eq!(f.s.status_message(), Some("Definition not found"));
    }

    #[test]
    fn completion_popup_is_a_node_near_the_caret() {
        let mut f = fx(RS, false);
        f.run("select_by_index", json!({"index": 1}));
        f.run("move_to", json!({"to": "eof"}));
        f.typ("he");
        f.s.paint();
        assert!(f.s.popup_visible());
        let n = f.s.popup_node.unwrap();
        let r = f.s.ui.rect(n).unwrap();
        let caret_y = f.s.ime_area().map_or(0.0, |a| a.1);
        assert!(r.y > caret_y, "below the caret: {r:?} vs {caret_y}");
        // Down moves the highlight, Tab commits and the node goes away.
        let second = f.s.session.popup().unwrap().items[1].item.trigger.clone();
        f.key("down");
        f.key("tab");
        f.s.paint();
        assert!(!f.s.popup_visible());
        assert!(f.text().ends_with(&format!("\n{second}")) || f.text().contains(&second));
    }

    #[test]
    fn bracket_outline_reaches_the_frame() {
        let mut f = fx(RS, false);
        f.run("move_to", json!({"to": "eof"}));
        for _ in 0..2 {
            f.run("move", json!({"by": "lines", "forward": false}));
        }
        for _ in 0..5 {
            f.run("move", json!({"by": "characters", "forward": true}));
        }
        f.s.paint();
        let (_, frame) = f.s.editor_frame().unwrap();
        let row = frame.lines.iter().find(|l| l.number == 5).unwrap();
        assert_eq!(row.outlines, vec![(4, 5), (12, 13)]);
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
    fn plugin_statuses_show_in_the_status_bar_sorted_by_key() {
        let mut f = fx(FILES, false);
        {
            let doc = &mut f.s.session.doc;
            doc.set_plugin_status("zz".into(), "last".into());
            doc.set_plugin_status("aa".into(), "first".into());
            doc.set_plugin_status("mm".into(), "mid".into());
        }
        let list = f.s.paint();
        let texts: Vec<&str> = list
            .cmds
            .iter()
            .filter_map(|c| match c {
                hl_ui::DrawCmd::Text { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        let at = |t: &str| texts.iter().position(|x| *x == t).unwrap();
        // Sorted by key, before the built-in position text.
        assert!(at("first") < at("mid") && at("mid") < at("last"));
        assert!(at("last") < at("Line 1, Column 1"));
        // The widget holds them sorted too.
        let sb = f.s.ui.widget::<StatusBar>(f.s.n.status).unwrap();
        let keys: Vec<&str> = sb.statuses().map(|(k, _)| k).collect();
        assert_eq!(keys, ["aa", "mm", "zz"]);
        // Erasing one updates the bar on the next paint.
        f.s.session.doc.erase_plugin_status("mm");
        let list = f.s.paint();
        assert!(
            !list
                .cmds
                .iter()
                .any(|c| matches!(c, hl_ui::DrawCmd::Text { text, .. } if text == "mid"))
        );
    }

    #[test]
    fn plugin_regions_reach_the_frame_minimap_and_follow_edits() {
        use hl_render::{GutterIcon, RegionDraw};
        let mut f = fx(FILES, false);
        {
            let doc = &mut f.s.session.doc;
            doc.add_plugin_regions(
                "err".into(),
                vec![hl_text::Region::new(0, 5), hl_text::Region::new(6, 6)],
                "region.redish".into(),
                "bookmark".into(),
                0,
            );
            doc.add_plugin_regions(
                "ghost".into(),
                vec![hl_text::Region::new(0, 1)],
                "".into(),
                "".into(),
                512 | 2, // HIDDEN | HIDE_ON_MINIMAP
            );
        }
        f.s.paint();
        let (_, fr) = f.s.editor_frame().unwrap();
        // a.txt is "alpha\nbeta\ngamma\n": line 0 is [0, 5).
        let l0 = fr.lines.iter().find(|l| l.number == 0).unwrap();
        assert!(
            l0.decorations
                .iter()
                .any(|d| d.range == (0, 5) && d.draw == RegionDraw::FillOutline)
        );
        // The empty region (6, 6) has no DRAW_EMPTY: not drawn.
        assert!(!l0.decorations.iter().any(|d| d.range.0 == 6));
        assert_eq!(l0.gutter_icon.map(|(i, _)| i), Some(GutterIcon::Bookmark));
        // HIDDEN draws nothing anywhere: exactly one decoration in the frame.
        assert_eq!(
            fr.lines.iter().flat_map(|l| l.decorations.iter()).count(),
            1
        );
        // On the minimap too (the HIDE_ON_MINIMAP set is skipped).
        let m = fr.minimap.as_ref().expect("minimap shown");
        assert_eq!(m.rows[0].decos.len(), 1);
        assert_eq!((m.rows[0].decos[0].0, m.rows[0].decos[0].1), (0, 5));
        // An edit moves the regions in the next frame.
        f.run("insert", json!({"characters": "xy"}));
        f.s.paint();
        let (_, fr) = f.s.editor_frame().unwrap();
        let l0 = fr.lines.iter().find(|l| l.number == 0).unwrap();
        assert!(l0.decorations.iter().any(|d| d.range == (2, 7)));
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

    // ---- build systems ----

    /// A window whose package set holds a `Tmp` build system running `cmd`.
    fn build_fx(cmd: &str) -> Fx {
        let mut f = fx(
            &[
                ("a.txt", "alpha\n"),
                ("x.rs", "fn main() {\n    let a = 1;\n    let bad = 2;\n}\n"),
            ],
            true,
        );
        let dir = f.s.session.dirs().packages().join("Tmp");
        std::fs::create_dir_all(&dir).unwrap();
        let sys = json!({
            "name": "Tmp",
            "shell_cmd": cmd,
            "file_regex": r"^(?P<file>[^:]+):(?P<line>\d+):(?P<column>\d+): (?P<message>.*)$",
        });
        std::fs::write(dir.join("Tmp.sublime-build"), sys.to_string()).unwrap();
        f.s.session.reload_settings();
        f
    }

    fn wait_build(f: &mut Fx) {
        for _ in 0..1000 {
            f.s.poll_background();
            if !f.s.session.build_state().is_running() {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("build did not finish");
    }

    fn proj_file(f: &Fx, name: &str) -> String {
        f.t.path()
            .join("proj")
            .join(name)
            .to_string_lossy()
            .into_owned()
    }

    #[test]
    fn build_streams_output_parses_errors_and_f4_opens_them() {
        let script = if cfg!(windows) {
            // cmd's `echo` keeps a trailing space before `&`; put it right
            // after the text so the output line matches the Unix one.
            r"echo x.rs:3:5: error: boom& exit /b 2"
        } else {
            r"printf 'x.rs:3:5: error: boom\n'; exit 2"
        };
        let mut f = build_fx(script);
        f.run("build", json!({}));
        assert!(f.s.output_panel_visible());
        wait_build(&mut f);
        let lines = f.s.session.build_state().lines().to_vec();
        assert_eq!(lines[0], "x.rs:3:5: error: boom");
        assert_eq!(lines[1], "");
        assert!(
            lines[2].starts_with("[Finished in ") && lines[2].ends_with("s with exit code 2]"),
            "{lines:?}"
        );
        assert_eq!(f.s.session.build_state().error_lines(), vec![0]);
        let errs = f.s.session.build_state().errors();
        assert_eq!((errs[0].line, errs[0].column), (Some(3), Some(5)));
        assert!(errs[0].file.ends_with("proj/x.rs"));
        // The panel shows it after the next paint.
        f.s.paint();
        assert_eq!(
            f.s.ui
                .widget::<OutputView>(f.s.n.output)
                .unwrap()
                .line_count(),
            3
        );
        // F4 opens x.rs at line 3, column 5 and reports the message.
        f.run("next_result", json!({}));
        assert!(f.s.session.doc.path().unwrap().ends_with("x.rs"));
        assert_eq!(f.s.session.doc.caret(), (2, 4));
        assert_eq!(f.s.status_message(), Some("error: boom"));
        // With a single error, prev_result wraps onto it again.
        f.run("prev_result", json!({}));
        assert_eq!(f.s.session.doc.caret(), (2, 4));
    }

    #[test]
    fn double_click_on_an_error_line_opens_it() {
        let script = if cfg!(windows) {
            r"echo x.rs:2:1: warning: hmm"
        } else {
            r"printf 'x.rs:2:1: warning: hmm\n'"
        };
        let mut f = build_fx(script);
        f.run("build", json!({}));
        wait_build(&mut f);
        f.s.paint();
        let r = f.s.ui.rect(f.s.n.output).unwrap();
        // The first output line sits just under the panel's top padding.
        let (x, y) = (r.x + 40.0, r.y + 14.0);
        f.s.pointer_down(x, y, MouseButton::Left, Modifiers::NONE);
        f.s.pointer_up(x, y, MouseButton::Left, Modifiers::NONE);
        f.s.pointer_down(x, y, MouseButton::Left, Modifiers::NONE);
        f.s.pointer_up(x, y, MouseButton::Left, Modifiers::NONE);
        assert!(f.s.session.doc.path().unwrap().ends_with("x.rs"));
        assert_eq!(f.s.session.doc.caret(), (1, 0));
    }

    #[test]
    fn cancel_build_reports_cancelled() {
        let mut f = build_fx("sleep 30");
        f.run("build", json!({}));
        assert!(f.s.session.build_state().is_running());
        f.run("cancel_build", json!({}));
        wait_build(&mut f);
        assert_eq!(
            f.s.session.build_state().lines().last().unwrap(),
            "[Cancelled]"
        );
    }

    #[test]
    fn output_panel_replaces_the_find_panel() {
        let mut f = fx(FILES, false);
        f.run("show_panel", json!({"panel": "output.exec"}));
        assert!(f.s.output_panel_visible() && !f.s.find_panel_visible());
        f.run("show_panel", json!({"panel": "find"}));
        assert!(!f.s.output_panel_visible() && f.s.find_panel_visible());
        f.run("show_panel", json!({"panel": "output.exec"}));
        f.run("hide_panel", json!({}));
        assert!(!f.s.output_panel_visible() && !f.s.find_panel_visible());
        // Roughly 30% of the 700px window.
        f.run("show_panel", json!({"panel": "output.exec"}));
        f.s.paint();
        let h = f.s.ui.rect(f.s.n.output).unwrap().h;
        assert!((205.0..=215.0).contains(&h), "{h}");
    }

    #[test]
    fn build_select_lists_systems_with_variants_and_remembers_the_choice() {
        let mut f = build_fx("true");
        f.run("build", json!({"select": true}));
        assert!(f.s.overlay_visible());
        let rows = f.s.overlay_rows();
        for want in ["Rust", "Rust - Run", "Tmp", "Make - Clean", "Python"] {
            assert!(rows.iter().any(|r| r == want), "{want} in {rows:?}");
        }
        f.s.overlay_select(rows.iter().position(|r| r == "Tmp").unwrap());
        assert!(!f.s.overlay_visible());
        assert_eq!(f.s.session.build_state().choice().unwrap().system, "Tmp");
        wait_build(&mut f);
        // Automatic again.
        f.run("set_build_system", json!({"file": ""}));
        assert!(f.s.session.build_state().choice().is_none());
    }

    #[test]
    fn building_saves_modified_files_first() {
        let mut f = build_fx("head -1 x.rs");
        f.run("open_file", json!({"file": proj_file(&f, "x.rs")}));
        f.typ("// hi");
        f.run("build", json!({"system": "Tmp"}));
        wait_build(&mut f);
        assert_eq!(f.s.session.build_state().lines()[0], "// hifn main() {");
    }

    #[test]
    fn automatic_selection_picks_rust_for_rust_files() {
        let mut f = build_fx("true");
        f.run("open_file", json!({"file": proj_file(&f, "x.rs")}));
        let rows: Vec<String> =
            f.s.session
                .build_choices()
                .into_iter()
                .map(|c| c.0)
                .collect();
        let pos = |n: &str| rows.iter().position(|r| r == n).unwrap();
        // Matching systems (Rust, and Tmp which matches everything) precede
        // the others.
        assert!(pos("Rust") < pos("Python") && pos("Tmp") < pos("Python"));
    }

    const CODE: &str = "fn a() {\n    x;\n}\nz\n";

    #[test]
    fn gutter_arrow_and_marker_clicks_fold_and_unfold() {
        let mut f = fx(&[("a.txt", CODE), ("b.txt", "x")], false);
        f.s.paint();
        let r = f.s.editor_rect().unwrap();
        let fr = f.s.editor_frame().unwrap().1;
        assert!(fr.fold_buttons);
        assert_eq!(fr.lines[0].fold_button, FoldButton::Open);
        assert_eq!(fr.lines[1].fold_button, FoldButton::None);
        // Click the fold column (x in 26..40) of line 0.
        f.s.pointer_down(r.x + 33.0, r.y + 10.0, MouseButton::Left, Modifiers::NONE);
        f.s.pointer_up(r.x + 33.0, r.y + 10.0, MouseButton::Left, Modifiers::NONE);
        assert_eq!(f.s.session.doc.view().folds().folded_regions().len(), 1);
        f.s.paint();
        let fr = f.s.editor_frame().unwrap().1;
        let nums: Vec<usize> = fr.lines.iter().map(|l| l.number).collect();
        assert_eq!(&nums[..2], &[0, 2]);
        assert_eq!(fr.lines[0].fold_button, FoldButton::Folded);
        assert_eq!(fr.lines[0].fold_markers, vec![8]);
        // Clicking the marker (cols 8..9 = x 104..112) unfolds.
        f.s.pointer_down(r.x + 106.0, r.y + 10.0, MouseButton::Left, Modifiers::NONE);
        f.s.pointer_up(r.x + 106.0, r.y + 10.0, MouseButton::Left, Modifiers::NONE);
        assert!(f.s.session.doc.view().folds().is_empty());
        // Clicking text of a folded line puts the caret by buffer position.
        f.run("fold", Value::Null);
        f.s.paint();
        f.s.pointer_down(r.x + 60.0, r.y + 30.0, MouseButton::Left, Modifiers::NONE);
        f.s.pointer_up(r.x + 60.0, r.y + 30.0, MouseButton::Left, Modifiers::NONE);
        assert_eq!(f.s.session.doc.caret().0, 2);
    }

    #[test]
    fn fold_hover_shows_open_arrows_in_the_frame() {
        let mut f = fx(&[("a.txt", CODE), ("b.txt", "x")], false);
        f.s.paint();
        let r = f.s.editor_rect().unwrap();
        assert!(!f.s.editor_frame().unwrap().1.fold_hover);
        f.s.pointer_moved(r.x + 10.0, r.y + 10.0);
        f.s.paint();
        assert!(f.s.editor_frame().unwrap().1.fold_hover);
        f.s.pointer_moved(r.x + 200.0, r.y + 10.0);
        f.s.paint();
        assert!(!f.s.editor_frame().unwrap().1.fold_hover);
    }

    #[test]
    fn toggle_minimap_and_click_scrolls() {
        let text: String = (0..600).map(|i| format!("line {i}\n")).collect();
        let mut f = fx(&[("a.txt", &text), ("b.txt", "x")], false);
        f.s.paint();
        let r = f.s.editor_rect().unwrap();
        let fr = f.s.editor_frame().unwrap().1;
        let mm = fr.minimap.as_ref().expect("minimap on by default");
        assert_eq!(mm.width_px, 90.0);
        assert_eq!(fr.size_px.0 as f32, r.w.round());
        // Click 300px down the minimap: 150 lines of 2px each (the minimap
        // content is taller than the view, offset 0 at the top).
        let x = r.x + r.w - 20.0;
        f.s.pointer_down(x, r.y + 300.0, MouseButton::Left, Modifiers::NONE);
        f.s.pointer_up(x, r.y + 300.0, MouseButton::Left, Modifiers::NONE);
        assert!(
            f.s.session.scroll.1 > 100.0 * 20.0,
            "{:?}",
            f.s.session.scroll
        );
        assert_eq!(
            f.s.session.doc.caret().0,
            0,
            "clicking does not move the caret"
        );
        f.run("toggle_minimap", Value::Null);
        f.s.paint();
        assert!(f.s.editor_frame().unwrap().1.minimap.is_none());
        f.run("toggle_minimap", Value::Null);
        f.s.paint();
        assert!(f.s.editor_frame().unwrap().1.minimap.is_some());
    }

    // ---- editor groups -------------------------------------------------------

    const TWO_COLS: &str =
        r#"{"cols": [0.0, 0.5, 1.0], "rows": [0.0, 1.0], "cells": [[0,0,1,1],[1,0,2,1]]}"#;
    const GRID: &str = r#"{"cols": [0.0, 0.5, 1.0], "rows": [0.0, 0.5, 1.0], "cells": [[0,0,1,1],[1,0,2,1],[0,1,1,2],[1,1,2,2]]}"#;

    fn layout(f: &mut Fx, json: &str) {
        f.run("set_layout", serde_json::from_str(json).unwrap());
        f.s.paint();
    }

    fn group_rect(f: &Fx, g: usize) -> hl_ui::Rect {
        f.s.ui.rect(f.s.groups[g].embed).unwrap()
    }

    fn group_tabs(f: &Fx, g: usize) -> Vec<String> {
        f.s.ui
            .widget::<TabBar>(f.s.groups[g].tabs)
            .unwrap()
            .tabs()
            .iter()
            .map(|t| t.title.clone())
            .collect()
    }

    fn click(f: &mut Fx, x: f32, y: f32) {
        f.s.pointer_down(x, y, MouseButton::Left, Modifiers::NONE);
        f.s.pointer_up(x, y, MouseButton::Left, Modifiers::NONE);
    }

    #[test]
    fn two_columns_split_the_area_with_their_own_tabs_and_frames() {
        let mut f = fx(FILES, false);
        layout(&mut f, TWO_COLS);
        assert_eq!(f.s.groups.len(), 2);
        assert_eq!(group_tabs(&f, 0), ["a.txt", "b.txt"]);
        assert!(group_tabs(&f, 1).is_empty());
        // The active tab (a.txt) moves to the right group and takes the focus.
        f.run("move_to_group", json!({"group": 1}));
        f.s.paint();
        assert_eq!(group_tabs(&f, 0), ["b.txt"]);
        assert_eq!(group_tabs(&f, 1), ["a.txt"]);
        assert_eq!(f.s.session.window().active_group, 1);
        let (r0, r1) = (group_rect(&f, 0), group_rect(&f, 1));
        assert!(
            r0.right() <= r1.x && (r0.w - r1.w).abs() <= 2.0,
            "{r0:?} {r1:?}"
        );
        assert!((r0.y - r1.y).abs() < 0.5 && r0.h > 100.0);
        assert!(r0.w + r1.w > 990.0 && r1.right() <= 1000.0);
        // One frame per group, each showing its own document; the focused
        // group's embed is `n.embed`, and the status bar follows it.
        let frames = f.s.editor_frames();
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].0, f.s.groups[0].embed);
        assert_eq!(frames[1].0, f.s.groups[1].embed);
        assert_eq!(f.s.n.embed, f.s.groups[1].embed);
        let line_text = |fr: &TextViewFrame| fr.lines[0].text.clone();
        assert_eq!(line_text(frames[0].1), "one two one");
        assert_eq!(line_text(frames[1].1), "alpha");
        let sb = f.s.ui.widget::<StatusBar>(f.s.n.status).unwrap();
        assert_eq!(sb.position(), "Line 1, Column 1");
        assert!(f.s.title().contains("a.txt"));
        // The sidebar's open files still list every tab.
        assert_eq!(f.s.tree.open_files.len(), 2);
    }

    #[test]
    fn an_unsaved_tab_is_named_after_its_first_line() {
        let mut f = fx(FILES, false);
        let selected = |f: &Fx| {
            f.s.ui
                .widget::<TabBar>(f.s.groups[0].tabs)
                .unwrap()
                .tabs()
                .iter()
                .find(|t| t.selected)
                .map(|t| t.title.clone())
                .unwrap()
        };
        f.run("new_file", json!({}));
        f.s.paint();
        assert_eq!(selected(&f), "untitled");
        f.typ("  fn main() {");
        f.key("enter");
        f.typ("body");
        f.s.paint();
        assert_eq!(selected(&f), "fn main() {");
        assert!(f.s.title().starts_with("• fn main() {"));
    }

    #[test]
    fn grid_layout_places_four_groups() {
        let mut f = fx(FILES, false);
        layout(&mut f, GRID);
        assert_eq!(f.s.groups.len(), 4);
        let r: Vec<_> = (0..4).map(|g| group_rect(&f, g)).collect();
        assert!(r[0].right() <= r[1].x && r[2].right() <= r[3].x);
        assert!(r[0].bottom() <= r[2].y && r[1].bottom() <= r[3].y);
        assert!((r[0].x - r[2].x).abs() < 0.5 && (r[1].x - r[3].x).abs() < 0.5);
        // Focusing an empty group gives it an untitled tab.
        f.run("focus_group", json!({"group": 3}));
        f.s.paint();
        assert_eq!(group_tabs(&f, 3), ["untitled"]);
        assert_eq!(f.s.session.window().active_group, 3);
        assert_eq!(f.s.editor_frames().len(), 2, "groups 1 and 2 are empty");
    }

    #[test]
    fn clicking_a_group_focuses_it_and_places_the_caret() {
        let mut f = fx(FILES, false);
        layout(&mut f, TWO_COLS);
        f.run("move_to_group", json!({"group": 1}));
        f.s.paint();
        // Group 1 holds a.txt (focused); click in group 0 (b.txt) at line 0, col 3.
        let r0 = group_rect(&f, 0);
        click(&mut f, r0.x + 64.0, r0.y + 5.0);
        assert_eq!(f.s.session.window().active_group, 0);
        assert!(f.s.title().contains("b.txt"));
        assert_eq!(f.s.session.doc.caret(), (0, 3));
        // A click in group 1 sets its own caret and leaves b.txt alone.
        let r1 = group_rect(&f, 1);
        click(&mut f, r1.x + 64.0, r1.y + 25.0);
        assert_eq!(f.s.session.window().active_group, 1);
        assert_eq!(f.s.session.doc.caret(), (1, 3));
        let b = f.s.session.window().groups[0].active.unwrap();
        assert_eq!(f.s.session.document(b).unwrap().caret(), (0, 3));
        // Keys go to the focused group's document only.
        f.typ("Z");
        assert!(f.text().starts_with("alpha\nbetZa"));
        assert_eq!(
            f.s.session.document(b).unwrap().view().buffer().text(),
            "one two one\n"
        );
    }

    #[test]
    fn clicking_a_tab_in_another_group_selects_it_and_focuses_that_group() {
        let mut f = fx(FILES, false);
        layout(&mut f, TWO_COLS);
        f.run("move_to_group", json!({"group": 1}));
        f.s.paint();
        let rect = f.s.ui.rect(f.s.groups[0].tabs).unwrap();
        click(&mut f, rect.x + 30.0, rect.y + rect.h / 2.0);
        f.s.paint();
        assert_eq!(f.s.session.window().active_group, 0);
        assert!(f.s.title().contains("b.txt"));
    }

    fn press(f: &mut Fx, x: f32, y: f32) {
        f.s.pointer_down(x, y, MouseButton::Left, Modifiers::NONE);
    }

    fn release(f: &mut Fx, x: f32, y: f32) {
        f.s.pointer_up(x, y, MouseButton::Left, Modifiers::NONE);
    }

    #[test]
    fn dragging_a_tab_across_the_bar_reorders_it() {
        let mut f = fx(FILES, false);
        f.s.paint();
        let r = f.s.ui.rect(f.s.groups[0].tabs).unwrap();
        let y = r.y + r.h / 2.0;
        press(&mut f, r.x + 30.0, y);
        f.s.pointer_moved(r.x + 60.0, y);
        f.s.pointer_moved(r.x + 150.0, y);
        release(&mut f, r.x + 150.0, y);
        f.s.paint();
        assert_eq!(group_tabs(&f, 0), ["b.txt", "a.txt"]);
    }

    #[test]
    fn dragging_an_unselected_tab_left_reorders_it() {
        let mut f = fx(FILES, false);
        f.s.paint();
        let r = f.s.ui.rect(f.s.groups[0].tabs).unwrap();
        let y = r.y + r.h / 2.0;
        // b.txt is the second tab and not selected.
        press(&mut f, r.x + 130.0, y);
        f.s.pointer_moved(r.x + 100.0, y);
        f.s.pointer_moved(r.x + 20.0, y);
        release(&mut f, r.x + 20.0, y);
        f.s.paint();
        assert_eq!(group_tabs(&f, 0), ["b.txt", "a.txt"]);
    }

    /// Two columns: `b.txt` on the left, `a.txt` (focused) on the right.
    fn split_fx() -> Fx {
        let mut f = fx(FILES, false);
        layout(&mut f, TWO_COLS);
        f.run("move_to_group", json!({"group": 1}));
        f.s.paint();
        assert_eq!(group_tabs(&f, 0), ["b.txt"]);
        assert_eq!(group_tabs(&f, 1), ["a.txt"]);
        f
    }

    fn bar_y(f: &Fx, g: usize) -> f32 {
        let r = f.s.ui.rect(f.s.groups[g].tabs).unwrap();
        r.y + r.h / 2.0
    }

    #[test]
    fn dragging_a_tab_onto_another_groups_tab_bar_inserts_it_there() {
        let mut f = split_fx();
        let (r0, r1) = (
            f.s.ui.rect(f.s.groups[0].tabs).unwrap(),
            f.s.ui.rect(f.s.groups[1].tabs).unwrap(),
        );
        assert!(f.s.tab_drop_target().is_none());
        // Grab b.txt in the left bar, leave it, hover the left end of the
        // right bar (before a.txt).
        {
            let y = bar_y(&f, 0);
            press(&mut f, r0.x + 30.0, y);
        }
        f.s.pointer_moved(r0.x + 60.0, bar_y(&f, 0));
        assert!(f.s.tab_drop_target().is_none(), "still over its own bar");
        f.s.pointer_moved(r1.x + 10.0, bar_y(&f, 1));
        assert_eq!(
            f.s.tab_drop_target(),
            Some(DropTarget {
                group: 1,
                index: Some(0)
            })
        );
        assert!(f.s.drop_node.is_some(), "an insertion marker is shown");
        // Past a.txt's midpoint: after it.
        f.s.pointer_moved(r1.x + 70.0, bar_y(&f, 1));
        assert_eq!(f.s.tab_drop_target().unwrap().index, Some(1));
        f.s.pointer_moved(r1.x + 10.0, bar_y(&f, 1));
        {
            let y = bar_y(&f, 1);
            release(&mut f, r1.x + 10.0, y);
        }
        f.s.paint();
        assert!(f.s.tab_drop_target().is_none() && f.s.drop_node.is_none());
        assert_eq!(group_tabs(&f, 1), ["b.txt", "a.txt"]);
        assert_eq!(f.s.session.window().active_group, 1);
        assert!(f.s.title().contains("b.txt"), "the moved tab is focused");
    }

    #[test]
    fn dragging_a_tab_onto_another_groups_editor_appends_it() {
        let mut f = split_fx();
        let r0 = f.s.ui.rect(f.s.groups[0].tabs).unwrap();
        let e1 = group_rect(&f, 1);
        {
            let y = bar_y(&f, 0);
            press(&mut f, r0.x + 30.0, y);
        }
        f.s.pointer_moved(r0.x + 60.0, bar_y(&f, 0));
        f.s.pointer_moved(e1.x + 50.0, e1.y + 80.0);
        assert_eq!(
            f.s.tab_drop_target(),
            Some(DropTarget {
                group: 1,
                index: None
            })
        );
        assert!(f.s.drop_node.is_some(), "the target group is highlighted");
        release(&mut f, e1.x + 50.0, e1.y + 80.0);
        f.s.paint();
        assert_eq!(group_tabs(&f, 1), ["a.txt", "b.txt"]);
        assert!(f.s.title().contains("b.txt"));
        assert_eq!(f.s.session.window().active_group, 1);
        assert!(f.s.drop_node.is_none());
    }

    #[test]
    fn dropping_a_tab_on_its_own_groups_editor_does_nothing() {
        let mut f = split_fx();
        let r1 = f.s.ui.rect(f.s.groups[1].tabs).unwrap();
        let e1 = group_rect(&f, 1);
        {
            let y = bar_y(&f, 1);
            press(&mut f, r1.x + 30.0, y);
        }
        f.s.pointer_moved(r1.x + 60.0, bar_y(&f, 1));
        f.s.pointer_moved(e1.x + 50.0, e1.y + 80.0);
        assert!(f.s.tab_drop_target().is_none());
        assert!(f.s.drop_node.is_none());
        release(&mut f, e1.x + 50.0, e1.y + 80.0);
        f.s.paint();
        assert_eq!(group_tabs(&f, 1), ["a.txt"]);
        assert_eq!(group_tabs(&f, 0), ["b.txt"]);
    }

    #[test]
    fn leaving_every_group_cancels_the_drop() {
        let mut f = split_fx();
        let r1 = f.s.ui.rect(f.s.groups[1].tabs).unwrap();
        let r0 = f.s.ui.rect(f.s.groups[0].tabs).unwrap();
        {
            let y = bar_y(&f, 0);
            press(&mut f, r0.x + 30.0, y);
        }
        f.s.pointer_moved(r0.x + 60.0, bar_y(&f, 0));
        f.s.pointer_moved(r1.x + 10.0, bar_y(&f, 1));
        assert!(f.s.tab_drop_target().is_some());
        f.s.pointer_moved(5.0, 690.0);
        assert!(f.s.tab_drop_target().is_none());
        release(&mut f, 5.0, 690.0);
        f.s.paint();
        assert_eq!(group_tabs(&f, 0), ["b.txt"]);
        assert_eq!(group_tabs(&f, 1), ["a.txt"]);
    }

    /// A second window (shell) for `f`'s app, with a split layout.
    fn other_window(f: &Fx) -> Shell {
        let mut g = Shell::new(f.s.session.new_window_session().unwrap());
        g.set_gfx(
            Rc::new(RefCell::new(MonoMeasure)),
            Rc::new(RefCell::new(Fake)),
        );
        g.resize((1000, 700), 1.0);
        g.run_command("set_layout", &serde_json::from_str(TWO_COLS).unwrap());
        g.paint();
        g
    }

    /// Starts dragging b.txt out of the left group (it becomes "in flight").
    fn start_drag(f: &mut Fx) -> DocId {
        let r0 = f.s.ui.rect(f.s.groups[0].tabs).unwrap();
        let y = r0.y + r0.h / 2.0;
        press(f, r0.x + 30.0, y);
        f.s.pointer_moved(r0.x + 60.0, y);
        f.s.tab_drag_id().expect("drag announced")
    }

    #[test]
    fn a_tab_from_another_window_shows_drop_indicators_here() {
        let f = split_fx();
        let mut g = other_window(&f);
        let r1 = g.ui.rect(g.groups[1].tabs).unwrap();
        let e0 = g.ui.rect(g.groups[0].embed).unwrap();
        // Over a tab bar: an insertion marker, any group qualifies.
        g.foreign_tab_hover(Some((r1.x + 10.0, r1.y + r1.h / 2.0)));
        let t = g.tab_drop_target().unwrap();
        assert_eq!((t.group, t.index.is_some()), (1, true));
        assert!(g.drop_node.is_some());
        // Over the left group's editor: the group overlay.
        g.foreign_tab_hover(Some((e0.x + 20.0, e0.y + 40.0)));
        assert_eq!(
            g.tab_drop_target(),
            Some(DropTarget {
                group: 0,
                index: None
            })
        );
        // Leaving clears it.
        g.foreign_tab_hover(None);
        assert!(g.tab_drop_target().is_none() && g.drop_node.is_none());
        g.foreign_tab_hover(Some((-5.0, -5.0)));
        assert!(g.tab_drop_target().is_none());
    }

    #[test]
    fn the_drag_survives_the_pointer_leaving_the_window() {
        let mut f = split_fx();
        let id = start_drag(&mut f);
        f.s.pointer_moved(-300.0, 400.0);
        f.s.pointer_moved(2400.0, 900.0);
        assert_eq!(f.s.tab_drag_id(), Some(id));
        f.s.pointer_left();
        assert_eq!(f.s.tab_drag_id(), Some(id));
    }

    #[test]
    fn an_abandoned_drag_does_not_reorder_when_the_button_goes_up() {
        let mut f = split_fx();
        // Two tabs in the left group so a reorder would be visible.
        f.run("move_to_group", json!({"group": 0}));
        f.s.paint();
        assert_eq!(group_tabs(&f, 0).len(), 2);
        let before = group_tabs(&f, 0);
        let r0 = f.s.ui.rect(f.s.groups[0].tabs).unwrap();
        let y = r0.y + r0.h / 2.0;
        press(&mut f, r0.x + 30.0, y);
        f.s.pointer_moved(r0.x + 60.0, y);
        assert!(f.s.abandon_tab_drag().is_some());
        f.s.pointer_moved(r0.x + 190.0, y);
        release(&mut f, r0.x + 190.0, y);
        f.s.paint();
        assert_eq!(group_tabs(&f, 0), before);
        // A later ordinary drag works again.
        press(&mut f, r0.x + 30.0, y);
        f.s.pointer_moved(r0.x + 60.0, y);
        f.s.pointer_moved(r0.x + 190.0, y);
        release(&mut f, r0.x + 190.0, y);
        f.s.paint();
        assert_ne!(group_tabs(&f, 0), before);
    }

    #[test]
    fn the_drag_ghost_shows_only_outside_the_own_tab_strip() {
        let mut f = split_fx();
        assert!(f.s.tab_drag_ghost(0.0, 0.0).is_none(), "no drag, no ghost");
        let id = start_drag(&mut f);
        let r0 = f.s.ui.rect(f.s.groups[0].tabs).unwrap();
        let title =
            f.s.session
                .all_sheet_infos()
                .into_iter()
                .find(|s| s.id == id)
                .unwrap()
                .title;
        // Over the strip the drag started in: the strip is the feedback.
        assert!(f.s.tab_drag_ghost(r0.x + 80.0, r0.y + r0.h / 2.0).is_none());
        // Below the strip, over another group, or outside the window: ghost.
        let e1 = f.s.ui.rect(f.s.groups[1].embed).unwrap();
        for (x, y) in [
            (r0.x + 80.0, r0.y + r0.h + 120.0),
            (e1.x + 40.0, e1.y + 40.0),
            (-300.0, 400.0),
        ] {
            let g = f.s.tab_drag_ghost(x, y).expect("ghost outside the strip");
            assert_eq!(g.title, title);
            assert!(!g.dirty);
        }
        // Escape ends the drag: no ghost anywhere.
        f.key("escape");
        assert!(f.s.tab_drag_ghost(-300.0, 400.0).is_none());
    }

    #[test]
    fn escape_cancels_a_tab_drag() {
        let mut f = split_fx();
        let r1 = f.s.ui.rect(f.s.groups[1].tabs).unwrap();
        start_drag(&mut f);
        f.s.pointer_moved(r1.x + 10.0, r1.y + r1.h / 2.0);
        assert!(f.s.tab_drop_target().is_some());
        f.key("escape");
        assert!(f.s.tab_drag_id().is_none() && f.s.tab_drop_target().is_none());
        release(&mut f, r1.x + 10.0, r1.y + r1.h / 2.0);
        f.s.paint();
        assert_eq!(group_tabs(&f, 0), ["b.txt"], "nothing moved");
        assert_eq!(group_tabs(&f, 1), ["a.txt"]);
    }

    #[test]
    fn a_tab_dropped_in_another_window_leaves_both_shells_consistent() {
        let mut f = split_fx();
        let mut g = other_window(&f);
        let id = start_drag(&mut f);
        let r1 = g.ui.rect(g.groups[1].tabs).unwrap();
        g.foreign_tab_hover(Some((r1.x + 10.0, r1.y + r1.h / 2.0)));
        let t = g.tab_drop_target().unwrap();
        g.foreign_tab_hover(None);
        f.s.abandon_tab_drag();
        let r0 = f.s.ui.rect(f.s.groups[0].tabs).unwrap();
        release(&mut f, r0.x + 60.0, r0.y + r0.h / 2.0);
        assert!(
            f.s.session
                .move_doc_to_group(id, &mut g.session, Some(t.group), t.index)
                .is_some()
        );
        f.s.tabs_changed();
        g.tabs_changed();
        f.s.paint();
        g.paint();
        let tabs = |g: &Shell, n: usize| -> Vec<String> {
            g.ui.widget::<TabBar>(g.groups[n].tabs)
                .unwrap()
                .tabs()
                .iter()
                .map(|t| t.title.clone())
                .collect()
        };
        assert_eq!(group_tabs(&f, 1), ["a.txt"]);
        assert_eq!(tabs(&g, 1), ["b.txt"]);
        assert!(g.title().contains("b.txt"), "{}", g.title());
        assert!(g.drop_node.is_none());
    }

    #[test]
    fn move_to_group_in_the_tab_context_menu() {
        let mut f = split_fx();
        let id = f.s.session.window().groups[0].sheets[0];
        let entries = f.s.session.tab_menu_entries(id);
        let sub = entries
            .iter()
            .find(|e| e.caption == "Move to Group")
            .unwrap();
        let captions: Vec<_> = sub.children.iter().map(|e| e.caption.clone()).collect();
        assert_eq!(captions, ["Group 2"], "only the other groups are listed");
        let c = &sub.children[0];
        f.run(c.command.as_deref().unwrap(), c.args.clone());
        f.s.paint();
        assert_eq!(group_tabs(&f, 1), ["a.txt", "b.txt"]);
        assert_eq!(f.s.session.window().active_group, 1);
        // The existing shortcut command still moves the active tab.
        f.run("move_to_group", json!({"group": 0}));
        f.s.paint();
        assert_eq!(group_tabs(&f, 0).last().map(String::as_str), Some("b.txt"));
    }

    #[test]
    fn interior_splitters_get_a_visible_themed_divider() {
        let mut f = fx(FILES, false);
        assert!(f.s.dividers.is_empty(), "a single group has no divider");
        layout(&mut f, GRID);
        assert_eq!(f.s.dividers.len(), 2, "one column and one row splitter");
        for d in f.s.dividers.clone() {
            let r = f.s.ui.rect(d.node).unwrap();
            if d.vertical {
                assert!(r.w == 1.0 && r.h > 100.0, "{r:?}");
            } else {
                assert!(r.h == 1.0 && r.w > 100.0, "{r:?}");
            }
        }
        layout(&mut f, TWO_COLS);
        assert_eq!(f.s.dividers.len(), 1);
        // Hovering brightens it, dragging presses it.
        let area = f.s.ui.rect(f.s.n.area).unwrap();
        let (x, y) = (area.x + area.w * 0.5, area.y + 100.0);
        f.s.pointer_moved(x, y);
        let n = f.s.dividers[0].node;
        assert!(f.s.ui.attrs(n).unwrap().has("hover"));
        f.s.pointer_down(x, y, MouseButton::Left, Modifiers::NONE);
        assert!(f.s.ui.attrs(n).unwrap().has("pressed"));
        f.s.pointer_up(x, y, MouseButton::Left, Modifiers::NONE);
        assert!(!f.s.ui.attrs(n).unwrap().has("pressed"));
        layout(
            &mut f,
            r#"{"cols": [0.0, 1.0], "rows": [0.0, 1.0], "cells": [[0,0,1,1]]}"#,
        );
        assert!(f.s.dividers.is_empty());
    }

    #[test]
    fn scrolling_a_group_leaves_the_others_alone() {
        let long: String = (0..300).map(|i| format!("line {i}\n")).collect();
        let long2: String = (0..300).map(|i| format!("other {i}\n")).collect();
        let mut f = fx(&[("a.txt", &long), ("b.txt", &long2)], false);
        layout(&mut f, TWO_COLS);
        f.run("move_to_group", json!({"group": 1}));
        f.s.paint();
        let focused_scroll = f.s.session.scroll;
        // Scroll the (unfocused) left group down by 400 px.
        let r0 = group_rect(&f, 0);
        f.s.scroll(r0.x + 50.0, r0.y + 50.0, 0.0, -400.0);
        f.s.paint();
        let frames = f.s.editor_frames();
        let top0 = frames[0].1.lines[0].number;
        assert!(top0 >= 10, "{top0}");
        assert_eq!(frames[1].1.lines[0].number, 0);
        assert_eq!(f.s.session.scroll, focused_scroll);
        assert_eq!(
            f.s.session.window().active_group,
            1,
            "scrolling does not focus"
        );
        // And the focused group scrolls on its own.
        let r1 = group_rect(&f, 1);
        f.s.scroll(r1.x + 50.0, r1.y + 50.0, 0.0, -200.0);
        f.s.paint();
        let frames = f.s.editor_frames();
        assert!(frames[1].1.lines[0].number >= 5);
        assert_eq!(frames[0].1.lines[0].number, top0);
    }

    #[test]
    fn closing_groups_moves_their_tabs_into_the_remaining_one() {
        let mut f = fx(FILES, false);
        layout(&mut f, TWO_COLS);
        f.run("move_to_group", json!({"group": 1}));
        f.s.paint();
        assert_eq!(group_tabs(&f, 1), ["a.txt"]);
        layout(
            &mut f,
            r#"{"cols": [0.0, 1.0], "rows": [0.0, 1.0], "cells": [[0,0,1,1]]}"#,
        );
        assert_eq!(f.s.groups.len(), 1);
        assert_eq!(group_tabs(&f, 0), ["b.txt", "a.txt"]);
        assert!(
            f.s.title().contains("a.txt"),
            "the focused document stays focused"
        );
        assert_eq!(f.s.editor_frames().len(), 1);
    }

    #[test]
    fn splitter_drag_resizes_the_columns() {
        let mut f = fx(FILES, false);
        layout(&mut f, TWO_COLS);
        f.run("move_to_group", json!({"group": 1}));
        f.s.paint();
        let area = f.s.ui.rect(f.s.n.area).unwrap();
        let y = area.y + area.h / 2.0;
        let x = area.x + area.w * 0.5;
        assert_eq!(f.s.splitter_cursor(x, y), Some(true));
        assert_eq!(f.s.splitter_cursor(x - 100.0, y), None);
        f.s.pointer_down(x, y, MouseButton::Left, Modifiers::NONE);
        f.s.pointer_moved(area.x + area.w * 0.7, y);
        f.s.pointer_up(area.x + area.w * 0.7, y, MouseButton::Left, Modifiers::NONE);
        f.s.paint();
        let l = &f.s.session.window().layout;
        assert!((l.cols[1] - 0.7).abs() < 0.01, "{:?}", l.cols);
        let (r0, r1) = (group_rect(&f, 0), group_rect(&f, 1));
        assert!(r0.w > r1.w * 2.0, "{r0:?} {r1:?}");
        assert_eq!(
            f.s.session.window().active_group,
            1,
            "a splitter drag does not click"
        );
        // Frames follow the new sizes.
        let frames = f.s.editor_frames();
        assert_eq!(frames[0].1.size_px.0, r0.w.round() as u32);
        assert_eq!(frames[1].1.size_px.0, r1.w.round() as u32);
    }

    #[test]
    fn closing_the_last_tab_of_a_group_focuses_a_neighbour() {
        let mut f = fx(FILES, false);
        layout(&mut f, TWO_COLS);
        f.run("move_to_group", json!({"group": 1}));
        f.run("close", Value::Null);
        f.s.paint();
        assert!(group_tabs(&f, 1).is_empty());
        assert_eq!(f.s.session.window().active_group, 0);
        assert!(f.s.title().contains("b.txt"));
        assert!(!f.s.exit_requested());
    }

    #[test]
    fn layout_commands_are_bound_and_in_the_palette() {
        let mut f = fx(FILES, false);
        let want = if cfg!(target_os = "macos") {
            "super+alt+2"
        } else {
            "alt+shift+2"
        };
        f.key(want);
        f.s.paint();
        assert_eq!(f.s.groups.len(), 2);
        f.key("ctrl+1");
        assert_eq!(f.s.session.window().active_group, 0);
        f.key("ctrl+2");
        assert_eq!(f.s.session.window().active_group, 1);
        f.key("ctrl+shift+1");
        assert_eq!(f.s.session.window().active_group, 0);
        // Group 1 got an untitled tab when it was focused; it moved along.
        assert_eq!(f.s.session.window().groups[0].sheets.len(), 3);
        let caps: Vec<_> =
            f.s.session
                .palette_entries()
                .into_iter()
                .map(|e| e.caption)
                .collect();
        for c in [
            "View: Layout: Columns: 2",
            "View: Layout: Grid: 4",
            "View: Layout: Single",
        ] {
            assert!(caps.iter().any(|x| x == c), "{c}");
        }
        // An invalid layout is reported, not applied.
        f.run(
            "set_layout",
            json!({"cols": [0.0], "rows": [0.0, 1.0], "cells": []}),
        );
        assert_eq!(f.s.session.window().groups.len(), 2);
    }

    #[test]
    fn new_window_request_reaches_the_app_and_close_window_exits() {
        let mut f = fx(FILES, false);
        f.run("new_window", Value::Null);
        assert_eq!(f.s.take_app_requests(), [AppRequest::NewWindow]);
        assert!(f.s.take_app_requests().is_empty());
        assert!(!f.s.exit_requested());
        f.run("close_window", Value::Null);
        assert!(f.s.exit_requested());
        assert!(!f.s.session.quit_requested());
    }
    #[test]
    fn project_name_in_title_folder_name_in_sidebar_and_quick_switch() {
        let mut f = fx(FILES, false);
        let root = crate::session::canon(f.t.path());
        std::fs::create_dir_all(root.join("src")).unwrap();
        let file = root.join("demo.sublime-project");
        std::fs::write(
            &file,
            r#"{ "folders": [ { "path": "src", "name": "Sources" } ] }"#,
        )
        .unwrap();
        // Nothing recent yet: a message, no panel.
        f.run("prompt_select_workspace", json!({}));
        assert!(!f.s.overlay_visible());
        // This window has tabs, so the project asks for a new window.
        f.run("open_project_or_workspace", json!({ "file": file }));
        assert_eq!(f.s.take_app_requests(), [AppRequest::OpenIn(file.clone())]);
        // A fresh window takes it.
        let session = f.s.session.new_window_session().unwrap();
        let mut g = Shell::new(session);
        g.set_gfx(
            Rc::new(RefCell::new(MonoMeasure)),
            Rc::new(RefCell::new(Fake)),
        );
        g.resize((1000, 700), 1.0);
        g.run_command("open_project_or_workspace", &json!({ "file": file }));
        assert_eq!(g.title(), "untitled \u{2014} demo \u{2014} Hyperlime");
        g.paint();
        let t = g.ui.widget::<TreeView>(g.n.tree).unwrap();
        let labels: Vec<String> = t
            .visible_rows()
            .iter()
            .map(|(id, _)| t.node(*id).unwrap().entry.label.clone())
            .collect();
        assert!(labels.contains(&"Sources".to_string()), "{labels:?}");
        // Quick Switch Project lists the recent project.
        g.run_command("prompt_select_workspace", &json!({}));
        assert!(g.overlay_visible());
        assert!(
            g.overlay_rows()[0].starts_with("demo"),
            "{:?}",
            g.overlay_rows()
        );
    }
}
