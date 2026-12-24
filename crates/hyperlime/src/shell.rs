//! The window shell: lays the whole window out with `hl-ui` and routes input
//! between the UI tree and the embedded editor.
//!
//! ```text
//! window (vertical)
//! ├─ main row (horizontal)
//! │  ├─ sidebar_container ── sidebar_tree (TreeView; hidden without folders)
//! │  ├─ sidebar_divider (Splitter; drag to resize; hidden with the sidebar)
//! │  ├─ editor column (vertical)
//! │  │  ├─ editor_area (one absolutely placed `editor_group` per group)
//! │  │  │  └─ editor_group (vertical): tabset_control (TabBar) + embed
//! │  │  ├─ find_panel (FindPanel; hidden until shown)
//! │  │  └─ output_panel (an output panel's document in a real editor view;
//! │  │     replaces the find panel while shown)
//! │  ├─ right_panel_divider (Splitter; drag to resize; hidden with the panel)
//! │  └─ right_sidebar_container (vertical; hidden unless shown)
//! │     ├─ side_tabset_control (TabBar: one tab per right panel tab)
//! │     └─ side_panel_content (one side_panel_body per tab; only the
//! │        selected one is shown)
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
use std::collections::{HashMap, HashSet};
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
use hl_ui::widgets::{Container, Embed, Label, Splitter};
use hl_ui::{
    Action, Axis, DisplayList, Event, KeyCode, KeyInput, LayoutEnv, LayoutStyle, Length, Mods,
    MonoMeasure, MouseButton, NodeId, Point, Rect, Size, TextMeasure, Ui, Widget, widget_any,
};
use serde_json::{Value, json};

use crate::app_event;
use crate::document::LayoutEnv as DocLayoutEnv;
use crate::files::{self, DirEntryInfo};
use crate::frame::{self, Metrics};
use crate::html_popup::{self, HtmlPopup};
use crate::input_panel;
use crate::menu_model::Entry as MenuEntry;
use crate::mouse::{AUTOSCROLL_TICK, ClickTracker, Drag, autoscroll_delta, overshoot};
use crate::session::{AppRequest, RunResult, Session};
use crate::theme::{self, UiTheme};
use crate::window::{DocId, Layout, PanelSource, RightPanel};

mod menus;
mod outline;
mod project;
pub(crate) mod side_panels;

/// Logical width of the sidebar.
pub const SIDEBAR_WIDTH: f32 = 240.0;
/// Logical width of the right panel when it is first shown.
pub const RIGHT_PANEL_WIDTH: f32 = 260.0;
/// The narrowest the right panel can be dragged to (logical px).
const RIGHT_PANEL_MIN: f32 = 150.0;
/// The narrowest the sidebar can be dragged to (logical px).
const SIDEBAR_MIN: f32 = 120.0;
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

/// What an HTML sheet page was rendered from: the document, its content
/// version, the page size (physical px) and the scale (bits).
type SheetSig = (DocId, u64, (u32, u32), u32);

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

/// What the panel frame was built from: the shown panel's document, the
/// panel embed's size, the scale factor (as bits) and the document's change
/// count (plugin edits rebuild the frame).
type PanelSig = (Option<DocId>, Option<(u32, u32)>, u32, u64);

/// Logical pixels of background left visible between two groups.
const GROUP_GAP: f32 = 1.0;
/// How far (DIPs) the pointer may stray from a popup, or move without getting
/// nearer to it, before `HIDE_ON_MOUSE_MOVE_AWAY` hides it.
const POPUP_MOUSE_SLACK: f32 = 8.0;
/// How near (logical px) the pointer must be to a splitter to grab it.
const SPLITTER_GRAB: f32 = 3.0;
/// Thickness of the line above the output panel (logical px); dragging it
/// resizes the panel.
const PANEL_DIVIDER: f32 = 3.0;

/// The body of one right panel tab. Focusable, so the keyboard can go into
/// the panel; it paints nothing itself.
#[derive(Debug, Default)]
struct PanelBody;

impl Widget for PanelBody {
    fn focusable(&self) -> bool {
        true
    }

    widget_any!();
}

/// The node ids of the permanent parts of the window.
#[derive(Clone, Copy, Debug)]
struct Nodes {
    root: NodeId,
    sidebar: NodeId,
    tree: NodeId,
    /// The editor area holding the groups.
    area: NodeId,
    /// The divider between the sidebar and the editor column.
    sidebar_divider: NodeId,
    /// The divider between the editor column and the right panel.
    right_divider: NodeId,
    /// The right panel (`right_sidebar_container`).
    right_panel: NodeId,
    /// The right panel's tab strip.
    side_tabs: NodeId,
    /// The right panel's content: one body per tab.
    side_content: NodeId,
    /// The focused group's tab bar.
    tabs: NodeId,
    /// The focused group's embed.
    embed: NodeId,
    find: NodeId,
    /// The output panel area (hidden unless a panel is shown).
    output: NodeId,
    /// The embed showing the shown panel's document.
    panel_embed: NodeId,
    /// The grabbable line on top of the output panel.
    panel_divider: NodeId,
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
    /// Open a symbol location (Goto Definition / Reference / Symbol in
    /// Project).
    Location(Box<crate::symbol_index::Location>),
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

/// Where a plugin quick panel (`window.show_quick_panel`) opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanelPlace {
    /// At the top centre, like the command palette.
    Top,
    /// Like a dropdown where the mouse last went down (the click that
    /// asked for it).
    Pointer,
    /// Just above the focused chat input, growing upward, like a completion
    /// menu (the top centre when no chat input has the focus).
    AboveInput,
}

/// The callback tokens of a plugin quick panel (`window.show_quick_panel`):
/// `select_token` gets `[index]` on accept and `[-1]` on cancel,
/// `highlight_token` (if the plugin gave one) `[index]` per highlight.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PluginQuick {
    select_token: u64,
    highlight_token: Option<u64>,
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
fn symbol_kind(
    k: Option<hl_syntax::SymbolKind>,
) -> Option<(&'static str, &'static str, &'static str)> {
    use hl_syntax::SymbolKind as K;
    Some(match k? {
        K::Function => ("f", "function", "function"),
        K::Class => ("c", "class", "type"),
        K::Struct => ("s", "struct", "type"),
        K::Enum => ("e", "enum", "type"),
        K::Trait => ("t", "trait", "type"),
        K::Module => ("m", "module", "namespace"),
        K::Type => ("T", "type", "type"),
        K::Constant => ("k", "constant", "variable"),
        K::Section => ("h", "section", "navigation"),
    })
}

/// The kind-badge category of an index kind name (`class` is a type).
fn k_category(kind: &str) -> &str {
    match kind {
        "class" | "struct" | "enum" | "trait" | "type" => "type",
        "module" => "namespace",
        "constant" => "variable",
        "section" => "navigation",
        other => other,
    }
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
    /// Set while the palette collects a plugin command's arguments through
    /// its `input()` handlers (input mode).
    input: Option<InputFlow>,
}

/// The kind of one step of an input chain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InputKind {
    Text,
    List,
    Back,
}

/// One live `input()` handler of the chain: the host-side id, the arg key
/// (the handler's `name()`) and, in list mode, the rows and their values.
#[derive(Clone, Debug)]
struct InputStep {
    id: u64,
    arg: String,
    kind: InputKind,
    placeholder: String,
    initial_text: String,
    initial_selection: Vec<(usize, usize)>,
    breadcrumb: String,
    /// List mode: `(row, value)` per original item.
    items: Vec<(QuickPanelItem, Value)>,
    /// List mode: the initially highlighted original item (`-1`: the first).
    selected: i64,
    /// Whether `confirm` already ran for this step.
    confirmed: bool,
}

/// The palette's input mode: a plugin command whose arguments are collected
/// step by step through its `input()` handlers.
#[derive(Clone, Debug)]
struct InputFlow {
    command: String,
    /// The args collected so far (confirmed values merged under their key).
    args: Value,
    /// The chain, oldest first; the last one is being asked now.
    steps: Vec<InputStep>,
    /// The query the live preview was last computed for.
    last_query: String,
}

impl InputFlow {
    /// Records a confirmed value under the current step's arg key.
    fn confirm_current(&mut self, value: Value) {
        if let Some(step) = self.steps.last_mut() {
            step.confirmed = true;
            if let Some(obj) = self.args.as_object_mut() {
                obj.insert(step.arg.clone(), value);
            }
        }
    }

    /// Pops the current step, dropping its arg (BackInputHandler / Escape).
    fn pop_step(&mut self) -> Option<InputStep> {
        let step = self.steps.pop()?;
        if let Some(obj) = self.args.as_object_mut() {
            obj.remove(&step.arg);
        }
        Some(step)
    }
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
    /// The folder row a file is being opened from: it stays under the
    /// pointer when OPEN FILES above it grows.
    opened_from: Option<u64>,
}

/// Tree id of the OPEN FILES section. Its rows use `OPEN_FILES + doc id`,
/// far above the ids handed out for folder entries, so they never collide
/// and stay stable while folders are reloaded.
const OPEN_FILES: u64 = 1 << 62;

/// Editor-side input state (mouse, scroll, caret following).
struct EditorInput {
    mouse_pos: (f32, f32),
    /// Where the last mouse button went down (physical px): a plugin menu
    /// opened by that click shows there.
    press_pos: (f32, f32),
    clicks: ClickTracker,
    drag: Option<Drag>,
    /// The drag started in the output panel (it selects there).
    drag_panel: bool,
    /// The drag started in a chat input (the embed node selects there).
    drag_side: Option<NodeId>,
    autoscroll_last: Option<Instant>,
    last_ime: Option<(i32, i32)>,
    /// A drag that started on the minimap.
    minimap_drag: bool,
    /// Dragging the scroll bar's thumb, grabbed this far below its top.
    scrollbar_grab: Option<f32>,
    /// Dragging the horizontal scroll bar's thumb, grabbed this far right
    /// of its left edge.
    hscrollbar_grab: Option<f32>,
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
    /// The chat input that had the focus when the overlay opened: it gets
    /// the focus back when the overlay closes (else the editor does).
    overlay_return: Option<NodeId>,
    tree: TreeState,
    ed: EditorInput,
    frame: Option<TextViewFrame>,
    follow: bool,
    /// The active document, its selection and change count when the session
    /// was last drained: draining scrolls to the caret only when one of them
    /// changed (background work, such as highlighting the lines scrolled
    /// to, must not pull the view back to the caret).
    caret_sig: Option<(DocId, Selection, u64)>,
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
    /// When the scroll bars were last used (wheel scroll, a drag, the
    /// pointer over one): they show for a moment, then fade out.
    scrollbar_active: Option<Instant>,
    /// The same for the output panel's scroll bars, which fade on their own
    /// so scrolling the editor doesn't show them (and vice versa).
    panel_scrollbar_active: Option<Instant>,
    /// What `side_frames` were built from.
    side_sig: Option<SideSig>,
    /// The side frames must be rebuilt (scroll, highlights, settings).
    side_dirty: bool,
    /// The group that had focus at the last sync.
    seen_group: usize,
    /// A splitter drag: (vertical?, grid line index).
    splitter: Option<(bool, usize)>,
    /// The output panel's height (logical px) once the user dragged it;
    /// else 30% of the window.
    panel_height: Option<f32>,
    /// The panel divider is being dragged.
    panel_drag: bool,
    /// The sidebar's divider is being dragged (its width follows the pointer).
    sidebar_drag: bool,
    /// The sidebar width the sidebar node was last synced to.
    applied_sidebar_width: Option<f32>,
    /// The right panel's divider is being dragged (its width follows the
    /// pointer).
    right_drag: bool,
    /// Each right panel tab's body node, by tab id.
    side_bodies: Vec<(String, NodeId)>,
    /// The right panel model the nodes were last synced to.
    applied_right: Option<RightPanel>,
    /// The plugin tabs' content and nodes (see `side_panels`).
    side_panels: Vec<side_panels::SidePanel>,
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
    /// The document the outline was last applied to (the find target).
    outline_doc: Option<DocId>,
    /// The right panel's Outline tab.
    outline_tab: outline::OutlineState,
    /// The completion popup node and what it was last built from.
    popup_node: Option<NodeId>,
    popup_state: Option<(crate::language::Popup, hl_ui::Rect)>,
    /// The plugin HTML popup node, and `(doc, content version, rect)` it was
    /// last laid out for.
    html_popup_node: Option<NodeId>,
    /// Per group: the HTML sheet page laid over the editor view (created on
    /// first use, hidden unless the group's active tab is an HTML sheet) and
    /// what it was rendered from.
    sheet_nodes: Vec<Option<NodeId>>,
    sheet_sigs: Vec<Option<SheetSig>>,
    html_popup_state: Option<(DocId, u64, hl_ui::Rect)>,
    /// The phantom / annotation box nodes by anchor, with the document,
    /// content version and rect they were last synced to.
    phantom_nodes:
        std::collections::BTreeMap<crate::phantoms::BoxAnchor, (NodeId, DocId, u64, hl_ui::Rect)>,
    /// The pointer's best position so far (DIPs) on its way to the HTML
    /// popup, for `HIDE_ON_MOUSE_MOVE_AWAY`. `None` before the first move.
    html_popup_from: Option<Point>,
    /// A pending `on_hover`: pointer pos, zone, deadline.
    hover_pending: Option<((f32, f32), u8, Instant)>,
    /// The `(pos, zone)` an `on_hover` was last fired for (fires once per
    /// rest position).
    hover_fired: Option<((f32, f32), u8)>,
    /// The input panel (sidebar prompts); see `menus`.
    input: Option<menus::InputState>,
    /// `callback` notifications waiting for the plugin host:
    /// `(token, args)` (quick panel / input panel results).
    plugin_callbacks: Vec<(u64, Value)>,
    /// The panel currently shown (`show_panel`), e.g. `"find"` or
    /// `"output.exec"`; `window.active_panel`.
    active_panel: Option<String>,
    /// The shown output panel's frame (built at the panel embed's size).
    panel_frame: Option<TextViewFrame>,
    /// What `panel_frame` was built from (see [`PanelSig`]).
    panel_sig: Option<PanelSig>,
    /// The panel frame must be rebuilt.
    panel_dirty: bool,
    /// Scroll the panel to its end (new output) until the user scrolls up.
    /// Not to its caret: a caret the user put on an earlier line must not
    /// pull the view back there.
    panel_follow: bool,
    /// The panel was scrolled to its end: new console lines keep it there.
    panel_tail: bool,
    /// The last path `sidebar_reveal` was asked for (tests do not spawn the
    /// file manager).
    #[cfg(test)]
    revealed_in_finder: Option<PathBuf>,
    /// The session's `vcs_version` the sidebar badges show.
    vcs_seen: u64,
    /// Watches the sidebar's folders for entries created, removed or
    /// renamed on disk.
    folder_watch: Option<crate::folder_watch::FolderWatch>,
    /// The last URL `open_url` would have opened (tests only).
    #[cfg(test)]
    opened_url: Option<String>,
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
        let sidebar_divider = ui
            .add(
                main_row,
                "splitter_control",
                LayoutStyle {
                    axis: Axis::Vertical,
                    width: Length::Fixed(PANEL_DIVIDER),
                    height: Length::Fill(1.0),
                    ..LayoutStyle::default()
                },
                Splitter,
            )
            .expect("row");
        ui.set_hidden(sidebar_divider, true);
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
        // The right panel: a divider, then the panel with its tab strip and
        // one body per tab (see `sync_right_panel`). Hidden until shown.
        let right_divider = ui
            .add(
                main_row,
                "splitter_control",
                LayoutStyle {
                    axis: Axis::Vertical,
                    width: Length::Fixed(PANEL_DIVIDER),
                    height: Length::Fill(1.0),
                    ..LayoutStyle::default()
                },
                Splitter,
            )
            .expect("row");
        let right_panel = ui
            .add(
                main_row,
                "right_sidebar_container",
                LayoutStyle {
                    axis: Axis::Vertical,
                    width: Length::Fixed(RIGHT_PANEL_WIDTH),
                    height: Length::Fill(1.0),
                    clip: true,
                    ..LayoutStyle::default()
                },
                Container,
            )
            .expect("row");
        let side_tabs = ui
            .add(
                right_panel,
                "side_tabset_control",
                LayoutStyle {
                    width: Length::Fill(1.0),
                    height: Length::Fit,
                    clip: true,
                    ..LayoutStyle::default()
                },
                TabBar::new(),
            )
            .expect("right panel");
        let side_content = ui
            .add(
                right_panel,
                "side_panel_content",
                LayoutStyle {
                    clip: true,
                    ..LayoutStyle::fill(Axis::Vertical)
                },
                Container,
            )
            .expect("right panel");
        ui.set_hidden(right_divider, true);
        ui.set_hidden(right_panel, true);
        let first = add_group_nodes(&mut ui, area);
        let (tabs, embed) = (first.tabs, first.embed);
        let find = FindPanel::build(&mut ui, column, FindMode::Find);
        ui.set_hidden(find, true);
        let output = ui
            .add(
                column,
                "output_panel",
                LayoutStyle {
                    axis: Axis::Vertical,
                    width: Length::Fill(1.0),
                    height: Length::Fixed(200.0),
                    clip: true,
                    ..LayoutStyle::default()
                },
                Container,
            )
            .expect("column");
        // A line between the text view and the panel (themed like the
        // splitters).
        let panel_divider = ui
            .add(
                output,
                "splitter_control",
                LayoutStyle {
                    width: Length::Fill(1.0),
                    height: Length::Fixed(PANEL_DIVIDER),
                    ..LayoutStyle::default()
                },
                Splitter,
            )
            .expect("output panel");
        // The shown output panel's document, as a real editor view.
        let panel_embed = ui
            .add(
                output,
                "editor_view",
                LayoutStyle::fill(Axis::Vertical),
                Embed::default(),
            )
            .expect("output panel");
        ui.set_hidden(output, true);
        let status = StatusBar::build(&mut ui, root);
        ui.set_focus(Some(embed));
        let n = Nodes {
            root,
            sidebar,
            tree,
            area,
            sidebar_divider,
            right_divider,
            right_panel,
            side_tabs,
            side_content,
            tabs,
            embed,
            find,
            output,
            panel_embed,
            panel_divider,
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
            overlay_return: None,
            tree: TreeState::default(),
            ed: EditorInput {
                mouse_pos: (0.0, 0.0),
                press_pos: (0.0, 0.0),
                clicks: ClickTracker::default(),
                drag: None,
                drag_panel: false,
                drag_side: None,
                autoscroll_last: None,
                last_ime: None,
                minimap_drag: false,
                scrollbar_grab: None,
                hscrollbar_grab: None,
            },
            frame: None,
            follow: true,
            caret_sig: None,
            groups: vec![first],
            group_rects: vec![None],
            applied_layout: None,
            side_frames: vec![None],
            scrollbar_active: None,
            panel_scrollbar_active: None,
            side_sig: None,
            side_dirty: true,
            seen_group: 0,
            splitter: None,
            panel_height: None,
            panel_drag: false,
            sidebar_drag: false,
            applied_sidebar_width: None,
            right_drag: false,
            side_bodies: Vec::new(),
            applied_right: None,
            side_panels: Vec::new(),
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
            outline_doc: None,
            outline_tab: outline::OutlineState::default(),
            popup_node: None,
            popup_state: None,
            html_popup_node: None,
            sheet_nodes: vec![None],
            sheet_sigs: vec![None],
            html_popup_state: None,
            phantom_nodes: std::collections::BTreeMap::new(),
            html_popup_from: None,
            hover_pending: None,
            hover_fired: None,
            input: None,
            plugin_callbacks: Vec::new(),
            active_panel: None,
            panel_frame: None,
            panel_sig: None,
            panel_dirty: true,
            panel_follow: true,
            panel_tail: true,
            vcs_seen: u64::MAX,
            folder_watch: None,
            #[cfg(test)]
            revealed_in_finder: None,
            #[cfg(test)]
            opened_url: None,
        };
        if let Some(e) = shell.ui.widget_mut::<Embed>(embed) {
            e.bg = Some(colors.background);
        }
        if let Some(e) = shell.ui.widget_mut::<Embed>(panel_embed) {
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

    /// Forget the built editor frames (the document or scroll changed).
    pub fn invalidate(&mut self) {
        self.frame = None;
        self.side_dirty = true;
        self.panel_dirty = true;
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
            text: self.text.clone(),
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
        let target = self
            .session
            .find_doc_id()
            .unwrap_or(self.session.active_id());
        let same = match (&spec, &self.outline) {
            (Some((p, o)), Some((q, r))) => {
                p == q
                    && (o.regex, o.case_sensitive, o.whole_word)
                        == (r.regex, r.case_sensitive, r.whole_word)
            }
            (None, None) => true,
            _ => false,
        };
        if !same || self.outline_doc != Some(target) {
            if let Some(old) = self.outline_doc
                && old != target
                && let Some(d) = self.session.document_mut(old)
            {
                d.set_match_outline(None);
            }
            if let Some(d) = self.session.document_mut(target) {
                d.set_match_outline(spec.clone());
            }
            self.outline = spec;
            self.outline_doc = Some(target);
            self.frame = None;
            self.panel_dirty = true;
        }
        let want = self.session.window().minimap;
        self.session.doc.set_minimap_override(want);
        if self.frame.is_some() {
            self.ensure_side_frames();
            self.ensure_panel_frame();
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
        self.ensure_panel_frame();
    }

    /// The document of the shown output panel, if an output panel is shown.
    fn shown_doc(&self) -> Option<DocId> {
        self.active_panel
            .as_deref()
            .and_then(|p| p.strip_prefix("output."))
            .and_then(|name| self.session.find_output_panel(name))
    }

    /// The panel embed's rectangle in window pixels, when shown.
    fn panel_embed_rect(&self) -> Option<hl_ui::Rect> {
        self.ui
            .rect(self.n.panel_embed)
            .filter(|r| r.w >= 1.0 && r.h >= 1.0)
    }

    /// Builds the shown panel's frame at the panel embed's size, if it
    /// changed. The panel's document keeps its own scroll offset.
    fn ensure_panel_frame(&mut self) {
        if self.ui.is_hidden(self.n.output) {
            if self.panel_frame.is_some() {
                self.panel_frame = None;
                self.panel_sig = None;
            }
            return;
        }
        let doc = self.shown_doc();
        let size = self
            .panel_embed_rect()
            .map(|r| (r.w.round() as u32, r.h.round() as u32));
        let cc = doc
            .and_then(|d| self.session.document(d))
            .map_or(0, |d| d.view().buffer().change_count());
        let key = (doc, size, self.scale.to_bits(), cc);
        if !self.panel_dirty
            && self.panel_sig == Some(key)
            && self.panel_frame.is_some()
            && doc.is_some()
        {
            return;
        }
        let Some(metrics) = self.metrics.clone() else {
            return;
        };
        let Some(size) = size else {
            return;
        };
        let Some(doc) = doc else {
            self.panel_frame = None;
            self.panel_sig = Some(key);
            self.panel_dirty = false;
            return;
        };
        // Wrap-aware motion needs the panel's own layout env.
        let area = self
            .session
            .document(doc)
            .map_or(size, |d| d.text_area(size, self.scale));
        self.session.set_doc_layout_env(
            doc,
            Some(DocLayoutEnv {
                metrics: metrics.clone(),
                text: self.text.clone(),
                font: self.session.font().clone(),
                size_px: area,
                scale: self.scale,
            }),
        );
        if std::mem::take(&mut self.panel_follow) {
            // To the end; the layout clamps it to the last line.
            let (x, _) = self.session.scroll_of(doc);
            self.session.set_scroll_of(doc, (x, 1e12));
        }
        let mut m = metrics.borrow_mut();
        self.panel_frame = self
            .session
            .layout_doc(doc, size, self.scale, false, &mut *m);
        drop(m);
        self.panel_sig = Some(key);
        self.panel_dirty = false;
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
                // The group's document measures text like the focused one
                // does: phantom boxes (a Markdown preview) are laid out with
                // it, and without it a fixed-pitch stand-in spaces the words.
                if let Some(doc) = self.session.group_active(g) {
                    let area = self
                        .session
                        .document(doc)
                        .map_or(size, |d| d.text_area(size, self.scale));
                    self.session.set_doc_layout_env(
                        doc,
                        Some(DocLayoutEnv {
                            metrics: metrics.clone(),
                            text: self.text.clone(),
                            font: self.session.font().clone(),
                            size_px: area,
                            scale: self.scale,
                        }),
                    );
                }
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
        // Spelling marks for the lines shown last time (the provider answers
        // asynchronously, so a first frame without them is fine).
        if let Some((a, b)) = self
            .frame
            .as_ref()
            .and_then(|f| Some((f.lines.first()?.number, f.lines.last()?.number + 1)))
            && self.session.update_spelling(a..b)
        {
            self.frame = None;
        }
        self.ensure_frame();
        self.sync_popup();
        self.sync_html_popup();
        self.sync_html_sheets();
        self.sync_side_panels();
        self.sync_phantoms();
        self.fade_scrollbars(Instant::now());
        self.ui.paint()
    }

    /// How visible scroll bars last used at `active` are at `now` (0 hidden,
    /// 1 shown).
    fn fade_of(active: Option<Instant>, now: Instant) -> f32 {
        let Some(at) = active else {
            return 0.0;
        };
        let e = now.saturating_duration_since(at);
        if e <= SCROLLBAR_HOLD {
            1.0
        } else {
            1.0 - ((e - SCROLLBAR_HOLD).as_secs_f32() / SCROLLBAR_FADE.as_secs_f32()).min(1.0)
        }
    }

    /// How visible the editor's scroll bars are at `now`.
    fn scrollbar_visibility(&self, now: Instant) -> f32 {
        if self.ed.scrollbar_grab.is_some() || self.ed.hscrollbar_grab.is_some() {
            return 1.0;
        }
        Self::fade_of(self.scrollbar_active, now)
    }

    /// Sets the scroll bars' opacity in the built frames.
    fn fade_scrollbars(&mut self, now: Instant) {
        let alpha = |v: f32| (crate::document::SCROLLBAR_ALPHA as f32 * v).round() as u8;
        let a = alpha(self.scrollbar_visibility(now));
        let pa = alpha(Self::fade_of(self.panel_scrollbar_active, now));
        let frames = self
            .frame
            .iter_mut()
            .chain(self.side_frames.iter_mut().flatten())
            .map(|f| (f, a))
            .chain(self.panel_frame.iter_mut().map(|f| (f, pa)));
        for (f, a) in frames {
            if let Some(sb) = &mut f.scrollbar {
                sb.color = sb.color.with_alpha(a);
            }
            if let Some(sb) = &mut f.hscrollbar {
                sb.color = sb.color.with_alpha(a);
            }
        }
    }

    /// The editor's scroll bars were used: show them (again) from now.
    fn touch_scrollbars(&mut self) {
        self.scrollbar_active = Some(Instant::now());
    }

    /// The output panel's scroll bars were used: show them from now.
    fn touch_panel_scrollbars(&mut self) {
        self.panel_scrollbar_active = Some(Instant::now());
    }

    /// Shows, hides and (re)renders the HTML sheet page of every group whose
    /// active tab is an HTML sheet. The page is a node laid over the group's
    /// editor view, which keeps showing the sheet's empty read-only buffer
    /// underneath.
    fn sync_html_sheets(&mut self) {
        use crate::html_sheet::{HtmlSheetView, SHEET_PAD, render_image, render_sheet};
        let n = self.groups.len();
        self.sheet_nodes.resize(n, None);
        self.sheet_sigs.resize(n, None);
        for g in 0..n {
            let nodes = self.groups[g];
            let node = self.sheet_nodes[g].filter(|n| self.ui.contains(*n));
            // An HTML sheet's markup, or an image sheet's file.
            let want = self.session.group_active(g).and_then(|d| {
                let doc = self.session.document(d)?;
                let (content, v) = match doc.html_contents() {
                    Some((c, v)) => (Ok(c.to_owned()), v),
                    None if doc.is_image_sheet() => (Err(doc.path()?.to_path_buf()), 0),
                    None => return None,
                };
                let colors = doc.colors();
                Some((
                    d,
                    content,
                    v,
                    colors.background,
                    colors.selection,
                    doc.scheme().minihtml_vars(),
                ))
            });
            let Some((d, content, version, bg, sel_color, vars)) = want else {
                if let Some(node) = node {
                    self.ui.set_hidden(node, true);
                }
                self.sheet_sigs[g] = None;
                continue;
            };
            let (Some(er), Some(cr)) = (self.ui.rect(nodes.embed), self.ui.rect(nodes.container))
            else {
                continue;
            };
            if er.w < 1.0 || er.h < 1.0 {
                continue;
            }
            let s = self.scale;
            let rect = Rect::new((er.x - cr.x) / s, (er.y - cr.y) / s, er.w / s, er.h / s);
            let mut relayout = node.is_none();
            let node = match node {
                Some(node) => node,
                None => {
                    let node = self
                        .ui
                        .add(
                            nodes.container,
                            "html_sheet",
                            LayoutStyle {
                                position: hl_ui::Position::Absolute(rect),
                                clip: true,
                                ..LayoutStyle::default()
                            },
                            HtmlSheetView::new(bg),
                        )
                        .expect("group");
                    self.sheet_nodes[g] = Some(node);
                    node
                }
            };
            if self.ui.is_hidden(node) {
                self.ui.set_hidden(node, false);
                relayout = true;
            }
            if let Some(l) = self.ui.layout_mut(node)
                && l.position != hl_ui::Position::Absolute(rect)
            {
                l.position = hl_ui::Position::Absolute(rect);
                relayout = true;
            }
            let sig: SheetSig = (
                d,
                version,
                (er.w.round() as u32, er.h.round() as u32),
                s.to_bits(),
            );
            if self.sheet_sigs[g] != Some(sig) {
                let pad = SHEET_PAD * s;
                let mut measurer;
                let m: &mut dyn TextMeasure = match &self.text {
                    Some(t) => {
                        measurer = t.borrow_mut();
                        &mut *measurer
                    }
                    None => &mut MonoMeasure,
                };
                let (iw, ih) = (er.w - 2.0 * pad, er.h - 2.0 * pad);
                let layout = match &content {
                    Ok(html) => render_sheet(html, iw, UI_FONT_SIZE * s, s, vars, m),
                    Err(path) => render_image(path, iw, ih, UI_FONT_SIZE * s, s, vars, m),
                };
                if let Some(w) = self.ui.widget_mut::<HtmlSheetView>(node) {
                    w.set_layout(layout, bg, pad);
                    if let Some(c) = sel_color {
                        w.set_selection_color(c);
                    }
                }
                self.sheet_sigs[g] = Some(sig);
            }
            if relayout {
                self.ensure_layout();
            }
        }
    }

    /// Keys for the page of the active group's HTML or image sheet:
    /// scrolling, select all and copy (see [`HtmlSheetView::key`]). True
    /// when the sheet used the key.
    ///
    /// [`HtmlSheetView::key`]: crate::html_sheet::HtmlSheetView::key
    fn html_sheet_key(&mut self, press: &KeyPress) -> bool {
        use crate::html_sheet::{HtmlSheetView, SheetKey};
        let g = self.session.window().active_group;
        let Some(node) = self.sheet_nodes.get(g).copied().flatten() else {
            return false;
        };
        let is_sheet = self
            .session
            .group_active(g)
            .is_some_and(|d| !self.session.is_text_sheet(d));
        if !is_sheet || !self.ui.contains(node) || self.ui.is_hidden(node) {
            return false;
        }
        let Some(h) = self.ui.rect(node).map(|r| r.h) else {
            return false;
        };
        let k = ui_key(press);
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
        let y = frame.row_tops()[l] - frame.scroll_px.1;
        let (ox, oy) = self.origin();
        Some((ox + x, oy + y, lh))
    }

    /// Creates, moves, updates or removes the completion popup node to
    /// match the session's popup.
    fn sync_popup(&mut self) {
        use crate::completion_popup::CompletionList;
        let want = self.session.popup().cloned();
        // The auto-complete menu hides the plugin popup unless it
        // cooperates with it.
        if want.is_some()
            && let Some(p) = self.session.doc.plugin_popup()
            && p.flags & crate::plugins::POPUP_COOPERATE_WITH_AUTO_COMPLETE == 0
        {
            self.hide_html_popup();
        }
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

    // ---- plugin HTML popup (view.show_popup) -----------------------------------

    /// Creates, moves, updates or removes the HTML popup node to match the
    /// active document's plugin popup. Called from [`paint`](Self::paint).
    fn sync_html_popup(&mut self) {
        let want = self.session.doc_ids().into_iter().find_map(|d| {
            self.session
                .document(d)
                .and_then(|doc| doc.plugin_popup().map(|p| (d, p.clone())))
        });
        let Some((d, p)) = want else {
            self.remove_html_popup_node();
            self.html_popup_state = None;
            self.html_popup_from = None;
            return;
        };
        let node = match self.html_popup_node.filter(|n| self.ui.contains(*n)) {
            Some(n) => n,
            None => {
                let Some(n) = self.ui.add(
                    self.n.root,
                    "html_popup",
                    LayoutStyle {
                        position: hl_ui::Position::Absolute(hl_ui::Rect::new(0.0, 0.0, 10.0, 10.0)),
                        clip: true,
                        ..LayoutStyle::default()
                    },
                    HtmlPopup::new(self.colors),
                ) else {
                    return;
                };
                self.html_popup_node = Some(n);
                self.html_popup_state = None;
                n
            }
        };
        // (Re)render the content when it changed.
        let rerender = match &self.html_popup_state {
            Some((sd, v, _)) => *sd != d || *v != p.version,
            None => true,
        };
        if rerender {
            let vars = self
                .session
                .document(d)
                .map(|doc| doc.scheme().minihtml_vars())
                .unwrap_or_default();
            let mut measurer;
            let m: &mut dyn TextMeasure = match &self.text {
                Some(t) => {
                    measurer = t.borrow_mut();
                    &mut *measurer
                }
                None => &mut MonoMeasure,
            };
            let layout = html_popup::render_popup(
                &p.content,
                p.max_width,
                UI_FONT_SIZE,
                self.scale,
                vars,
                m,
            );
            if let Some(w) = self.ui.widget_mut::<HtmlPopup>(node) {
                w.set_layout(layout);
            }
        }
        // Position: below the anchor line, above when there is no room,
        // clamped to the window and to max_width/max_height (DIPs).
        let Some(g) = self.view_geom(d) else {
            self.remove_html_popup_node();
            self.html_popup_state = None;
            return;
        };
        let doc = match self.session.document(d) {
            Some(doc) => doc,
            None => return,
        };
        let pt = if p.location >= 0 {
            p.location as usize
        } else {
            doc.view()
                .selection()
                .regions()
                .first()
                .map_or(0, |r| r.region.b)
        };
        let (ax, ay) = crate::plugins::geom::text_to_window(doc, &g, pt);
        let lh = g.line_height();
        let (win_w, win_h) = (
            self.size_px.0 as f32 / self.scale,
            self.size_px.1 as f32 / self.scale,
        );
        let want_px = self
            .ui
            .widget::<HtmlPopup>(node)
            .map(|w| w.wanted_size())
            .unwrap_or_default();
        let w = (want_px.w / self.scale).min(p.max_width).max(1.0);
        let h = (want_px.h / self.scale).min(p.max_height).max(1.0);
        let x = ax.min(win_w - w - 4.0).max(0.0);
        let below = ay + lh + 2.0;
        let (room_below, room_above) = ((win_h - 4.0 - below).max(1.0), (ay - 2.0).max(1.0));
        // Too tall for both: the larger side, and the content scrolls.
        let (y, h) = if h <= room_below || (h > room_above && room_below >= room_above) {
            (below, h.min(room_below))
        } else {
            let h = h.min(room_above);
            (ay - h - 2.0, h)
        };
        let rect = hl_ui::Rect::new(x, y, w, h);
        if self.html_popup_state.as_ref() == Some(&(d, p.version, rect)) {
            return;
        }
        if let Some(l) = self.ui.layout_mut(node) {
            l.position = hl_ui::Position::Absolute(rect);
        }
        self.html_popup_state = Some((d, p.version, rect));
        self.ensure_layout();
    }

    /// Removes the HTML popup node, if any.
    fn remove_html_popup_node(&mut self) {
        if let Some(n) = self.html_popup_node.take() {
            self.ui.remove(n);
        }
    }

    // ---- phantoms and region annotations (view.add_phantom / add_regions
    //      annotations) ---------------------------------------------------------

    /// Syncs the phantom/annotation box nodes with the documents shown in
    /// the editor groups and the panel: creates, moves, updates and removes
    /// the [`crate::phantoms::HtmlBox`] nodes. Called from
    /// [`paint`](Self::paint).
    fn sync_phantoms(&mut self) {
        use crate::phantoms::{BoxAnchor, HtmlBox, PhantomPlace};
        // Every visible text view: (document, frame, embed rect). `ui.rect`
        // answers in physical pixels, while an absolute node position is in
        // DIPs, so the box rects below divide by the scale after adding the
        // embed's origin.
        let mut views: Vec<(DocId, &TextViewFrame, Rect)> = Vec::new();
        if let Some(f) = self.frame.as_ref()
            && let Some(r) = self
                .ui
                .rect(self.n.embed)
                .filter(|r| r.w >= 1.0 && r.h >= 1.0)
        {
            views.push((self.session.active_id(), f, r));
        }
        let ag = self.session.window().active_group;
        for (g, gn) in self.groups.iter().enumerate() {
            if g == ag {
                continue;
            }
            if let (Some(f), Some(r)) = (
                self.side_frames.get(g).and_then(|f| f.as_ref()),
                self.ui.rect(gn.embed).filter(|r| r.w >= 1.0 && r.h >= 1.0),
            ) && let Some(d) = self.session.group_active(g)
            {
                views.push((d, f, r));
            }
        }
        if let (Some(f), Some(r)) = (self.panel_frame.as_ref(), self.panel_embed_rect())
            && let Some(d) = self.shown_doc()
        {
            views.push((d, f, r));
        }

        let font = self.session.font().clone();
        let scale = self.scale;
        // The boxes each view wants: (anchor, doc, window rect, layout, border).
        type WantBox = (
            BoxAnchor,
            DocId,
            Rect,
            std::rc::Rc<hl_minihtml::Layout>,
            Option<hl_style::Rgba>,
        );
        let mut want: Vec<WantBox> = Vec::new();
        for (d, frame, embed) in &views {
            let Some(doc) = self.session.document(*d) else {
                continue;
            };
            let mut measurer;
            let m: &mut dyn TextMeasure = match &self.text {
                Some(t) => {
                    measurer = t.borrow_mut();
                    &mut *measurer
                }
                None => &mut MonoMeasure,
            };
            let metrics = self.metrics.clone();
            // Phantoms below their line.
            let boxes = doc.phantom_boxes(frame, &font, scale, m);
            let places: Vec<PhantomPlace> = boxes.iter().map(|b| b.place.clone()).collect();
            let rects = match &metrics {
                Some(mt) => {
                    let mut mt = mt.borrow_mut();
                    let text_left = mt.gutter_width_px(frame) + crate::phantoms::TEXT_PAD * scale
                        - frame.scroll_px.0;
                    let mut x_of = |line: usize, col: usize| {
                        let row = frame::caret_row(frame, line, col).unwrap_or(0);
                        mt.x_for_col(frame, &frame.lines[row], col)
                    };
                    crate::phantoms::phantom_rects(frame, &places, &mut x_of, text_left)
                }
                None => Vec::new(),
            };
            for (b, (id, r)) in boxes.iter().zip(rects.iter()) {
                debug_assert_eq!(b.id, *id);
                let wr = Rect::new(
                    (embed.x + r.x) / scale,
                    (embed.y + r.y) / scale,
                    r.w / scale,
                    r.h / scale,
                );
                want.push((BoxAnchor::Phantom(b.id), *d, wr, b.layout.clone(), None));
            }
            // Region annotations, right-aligned at the region's last line.
            let anns = doc.annotation_boxes(frame, &font, scale, m);
            let lh = frame::line_height(&font, scale);
            let tops = frame.row_tops();
            let area_w = doc.text_area(frame.size_px, scale).0 as f32;
            for ann in &anns {
                let Some(row) = frame
                    .lines
                    .iter()
                    .enumerate()
                    .rev()
                    .find(|(_, l)| l.number == ann.line)
                    .map(|(i, _)| i)
                else {
                    continue;
                };
                let bw = (ann.layout.size.w + 2.0 * crate::phantoms::BOX_PAD).min(area_w);
                let bh = ann.layout.size.h + 2.0 * crate::phantoms::BOX_PAD;
                // At the view's edge, however far it is scrolled sideways.
                let x = (area_w - bw).max(0.0);
                let y = tops[row] - frame.scroll_px.1;
                let wr = Rect::new(
                    (embed.x + x) / scale,
                    (embed.y + y) / scale,
                    bw / scale,
                    bh / scale,
                );
                want.push((
                    BoxAnchor::Annotation(ann.key.clone(), ann.index),
                    *d,
                    wr,
                    ann.layout.clone(),
                    ann.border,
                ));
                let _ = lh;
            }
        }

        // Remove stale nodes.
        let stale: Vec<BoxAnchor> = self
            .phantom_nodes
            .keys()
            .filter(|a| !want.iter().any(|(wa, ..)| wa == *a))
            .cloned()
            .collect();
        let had_stale = !stale.is_empty();
        for a in stale {
            if let Some((n, ..)) = self.phantom_nodes.remove(&a) {
                self.ui.remove(n);
            }
        }
        // Add or update.
        let mut changed = false;
        for (anchor, d, wr, layout, border) in want {
            let version = self
                .session
                .document(d)
                .map_or(0, |doc| doc.phantom_version());
            let background = matches!(anchor, BoxAnchor::Annotation(..))
                .then(|| views.iter().find(|(vd, ..)| *vd == d))
                .flatten()
                .map(|(_, f, _)| f.colors.background);
            let clip = views
                .iter()
                .find(|(vd, ..)| *vd == d)
                .map_or_else(|| Rect::new(0.0, 0.0, 0.0, 0.0), |(_, _, r)| *r);
            match self.phantom_nodes.get_mut(&anchor) {
                Some((n, nd, ver, rect)) => {
                    if *nd != d || *ver != version || *rect != wr {
                        if let Some(w) = self.ui.widget_mut::<HtmlBox>(*n) {
                            w.set_layout((*layout).clone());
                            w.border = border;
                            w.background = background;
                            w.clip = clip;
                        }
                        if let Some(l) = self.ui.layout_mut(*n) {
                            l.position = hl_ui::Position::Absolute(wr);
                        }
                        *nd = d;
                        *ver = version;
                        *rect = wr;
                        changed = true;
                    }
                }
                None => {
                    let mut w = HtmlBox::new(anchor.clone(), clip);
                    w.set_layout((*layout).clone());
                    w.border = border;
                    w.background = background;
                    let Some(n) = self.ui.add(
                        self.n.root,
                        "html_box",
                        LayoutStyle {
                            position: hl_ui::Position::Absolute(wr),
                            clip: true,
                            ..LayoutStyle::default()
                        },
                        w,
                    ) else {
                        continue;
                    };
                    self.ui.send_below_floats(n);
                    self.phantom_nodes.insert(anchor, (n, d, version, wr));
                    changed = true;
                }
            }
        }
        if changed || had_stale {
            self.ensure_layout();
        }
    }

    /// The phantom/annotation boxes shown in the last paint, for tests:
    /// `(anchor, rect in window DIPs)`.
    #[cfg(test)]
    pub fn phantom_shown(&self) -> Vec<(crate::phantoms::BoxAnchor, Rect)> {
        self.phantom_nodes
            .iter()
            .map(|(a, (_, _, _, r))| (a.clone(), *r))
            .collect()
    }

    /// The window-DIPs point of the link `href` in the box `anchor`, for
    /// tests.
    #[cfg(test)]
    pub fn box_link_point(
        &self,
        anchor: &crate::phantoms::BoxAnchor,
        href: &str,
    ) -> Option<(f32, f32)> {
        let (n, ..) = self.phantom_nodes.get(anchor)?;
        let rect = self.ui.rect(*n)?;
        let w = self.ui.widget::<crate::phantoms::HtmlBox>(*n)?;
        let l = w.layout()?;
        let (lr, _) = l.links.iter().find(|(_, h)| h == href)?;
        Some((
            rect.x + crate::phantoms::BOX_PAD + lr.x + 1.0,
            rect.y + crate::phantoms::BOX_PAD + lr.y + 1.0,
        ))
    }

    /// Hides the plugin popup of `doc` (if visible) and fires its `on_hide`
    /// callback token. All hide paths (Escape, typing, caret move, mouse,
    /// scroll, a newer popup, auto-complete) go through here.
    pub fn hide_html_popup(&mut self) {
        let d = self
            .html_popup_state
            .map(|(d, _, _)| d)
            .unwrap_or_else(|| self.session.active_id());
        let Some(doc) = self.session.document_mut(d) else {
            return;
        };
        if let Some(p) = doc.hide_plugin_popup()
            && let Some(tok) = p.hide_token
        {
            self.queue_plugin_callback(tok, json!([]));
        }
        self.remove_html_popup_node();
        self.html_popup_state = None;
        self.html_popup_from = None;
    }

    /// The plugin popup's node rect in logical DIPs, for tests.
    #[cfg(test)]
    pub fn html_popup_rect(&self) -> Option<hl_ui::Rect> {
        self.html_popup_state.map(|(_, _, r)| r)
    }

    /// True while a plugin popup node is shown, for tests.
    #[cfg(test)]
    pub fn html_popup_visible(&self) -> bool {
        self.html_popup_node.is_some_and(|n| self.ui.contains(n))
    }

    /// The rendered popup layout (links in content coordinates), for tests.
    #[cfg(test)]
    pub fn html_popup_layout(&self) -> Option<&hl_minihtml::Layout> {
        self.html_popup_node
            .and_then(|n| self.ui.widget::<HtmlPopup>(n))
            .and_then(|w| w.layout())
    }

    /// The popup flags of the visible popup (0 when none), for tests and
    /// input handling.
    fn html_popup_flags(&self) -> u32 {
        self.session.doc.plugin_popup().map_or(0, |p| p.flags)
    }

    /// Hides the popup when the selection moved since it was shown, unless
    /// `KEEP_ON_SELECTION_MODIFIED` is set. Called after input.
    fn html_popup_selection_changed(&mut self) {
        let Some(p) = self.session.doc.plugin_popup() else {
            return;
        };
        if p.flags & crate::plugins::POPUP_KEEP_ON_SELECTION_MODIFIED != 0 {
            return;
        }
        let sel: Vec<(usize, usize)> = self
            .session
            .doc
            .view()
            .selection()
            .regions()
            .iter()
            .map(|r| (r.region.a, r.region.b))
            .collect();
        if sel != p.sel_at_show {
            self.hide_html_popup();
        }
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
        let mut out: Vec<(NodeId, &TextViewFrame)> = self
            .groups
            .iter()
            .enumerate()
            .filter_map(|(g, gn)| {
                if g == ag {
                    Some((gn.embed, focused))
                } else {
                    self.side_frames.get(g)?.as_ref().map(|f| (gn.embed, f))
                }
            })
            .collect();
        // The shown output panel's view, drawn into the panel embed.
        if let Some(f) = self.panel_frame.as_ref()
            && !self.ui.is_hidden(self.n.output)
        {
            out.push((self.n.panel_embed, f));
        }
        out.extend(self.side_input_frames());
        out
    }

    /// The shown output panel's embed node and frame, valid after
    /// [`paint`](Self::paint).
    #[cfg(test)]
    pub fn panel_frame(&self) -> Option<(NodeId, &TextViewFrame)> {
        self.panel_frame.as_ref().map(|f| (self.n.panel_embed, f))
    }

    /// What to clear the window to.
    pub fn clear_color(&self) -> Rgba {
        self.style.window_bg()
    }

    /// Like [`paint`](Self::paint) for snapshots: waits for the highlighter
    /// to deliver the visible lines first.
    pub fn paint_blocking(&mut self) -> DisplayList {
        // Input normally refreshes this; a snapshot has none.
        self.update_layout_env();
        self.frame = None;
        self.ensure_frame();
        let mut waited = self.session.doc.wait_highlighted();
        for g in 0..self.groups.len() {
            if g != self.session.window().active_group {
                waited |= self.session.wait_group_highlighted(g);
            }
        }
        if let Some(doc) = self.shown_doc() {
            waited |= self.session.wait_doc_highlighted(doc);
        }
        if waited {
            self.frame = None;
            self.side_dirty = true;
            self.panel_dirty = true;
            self.ensure_frame();
        }
        self.sync_popup();
        self.sync_html_popup();
        self.sync_side_panels();
        self.sync_phantoms();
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
        let warning = crate::mem_limit::warning().unwrap_or_default();
        if let Some(s) = self.ui.widget_mut::<StatusBar>(self.n.status)
            && s.warning() != warning
        {
            s.set_warning(warning);
        }
        if stale && let Some(s) = self.ui.widget_mut::<StatusBar>(self.n.status) {
            s.set_position(info.position);
            s.set_indentation(info.indentation);
            s.set_line_endings(info.line_endings);
            s.set_encoding(info.encoding);
            s.set_syntax(info.syntax);
            s.set_status_entries(&info.statuses);
        }
        // The panel area shows the shown output panel's document.
        if let Some(doc) = self.shown_doc()
            && let Some(d) = self.session.document(doc)
        {
            let bg = d.colors().background;
            if self
                .ui
                .widget::<Embed>(self.n.panel_embed)
                .is_some_and(|e| e.bg != Some(bg))
                && let Some(e) = self.ui.widget_mut::<Embed>(self.n.panel_embed)
            {
                e.bg = Some(bg);
            }
        }
        self.sync_vcs_badges();
        // Sidebar; no status bar in distraction free mode.
        let shown = self.session.window().sidebar_shown();
        self.ui.set_hidden(self.n.sidebar, !shown);
        self.sync_sidebar(shown);
        self.sync_right_panel();
        let df = self.session.window().distraction_free.is_some();
        let hide_status = df || !self.session.window().status_bar_visible;
        if self.ui.is_hidden(self.n.status) != hide_status {
            self.ui.set_hidden(self.n.status, hide_status);
        }
        // ... and no tab bars.
        let hide_tabs = df || !self.session.window().tabs_visible;
        let tab_nodes: Vec<NodeId> = self.groups.iter().map(|g| g.tabs).collect();
        for t in tab_nodes {
            if self.ui.contains(t) && self.ui.is_hidden(t) != hide_tabs {
                self.ui.set_hidden(t, hide_tabs);
                self.frame = None;
            }
        }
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
                        .with_selected(i.selected)
                        .with_also_selected(i.also_selected);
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
        // New console lines while the console is shown.
        if self.output_panel_visible()
            && self.active_panel.as_deref() == Some("output.console")
            && self.session.sync_console()
        {
            self.panel_dirty = true;
            self.panel_follow = self.panel_tail;
            self.frame = None;
            redraw = true;
        }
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
        // Fading scroll bars: kept up while the pointer is over one, then
        // a redraw per step of the fade.
        if self.over_scrollbar(self.ed.mouse_pos.0, self.ed.mouse_pos.1) {
            // Appearing under the pointer needs a redraw too.
            redraw |= self.scrollbar_visibility(now) < 1.0;
            self.scrollbar_active = Some(now);
        }
        // The sidebar tree fades its own bars.
        if let Some(t) = self.ui.widget::<TreeView>(self.n.tree) {
            let (r, n) = t.tick_scrollbars(now);
            redraw |= r;
            if let Some(n) = n {
                next = Some(next.map_or(n, |m: Instant| m.min(n)));
            }
        }
        for active in [&mut self.scrollbar_active, &mut self.panel_scrollbar_active] {
            let Some(at) = *active else { continue };
            let fade_from = at + SCROLLBAR_HOLD;
            let gone = fade_from + SCROLLBAR_FADE;
            if now < fade_from {
                next = Some(next.map_or(fade_from, |n: Instant| n.min(fade_from)));
            } else {
                redraw = true;
                if now < gone {
                    let step = now + FADE_STEP;
                    next = Some(next.map_or(step, |n: Instant| n.min(step)));
                } else {
                    *active = None;
                }
            }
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
        // on_hover: the mouse rested over the text for HOVER_DELAY.
        if let Some((pos, zone, deadline)) = self.hover_pending
            && now >= deadline
            && self.hover_fired != Some((pos, zone))
        {
            self.hover_fired = Some((pos, zone));
            self.fire_on_hover(pos, zone);
            // The definitions popup (show_definitions); a plugin's hover
            // popup replaces it when it arrives.
            redraw =
                zone == crate::plugins::HOVER_TEXT && !self.session.doc.plugin_popup_visible() && {
                    let (lx, ly) = self.local(pos);
                    self.point_at(lx, ly)
                        .is_some_and(|pt| self.session.show_definitions_popup(pt))
                };
        }
        // Only while it is still to come: a deadline in the past (already
        // fired) would make the event loop wake up again at once, forever.
        if let Some((pos, zone, deadline)) = self.hover_pending
            && self.hover_fired != Some((pos, zone))
        {
            next = Some(next.map_or(deadline, |n: Instant| n.min(deadline)));
        }
        if self.outline_update(now) {
            redraw = true;
        }
        if let Some(n) = self.outline_next(now) {
            next = Some(next.map_or(n, |m: Instant| m.min(n)));
        }
        Tick { redraw, next }
    }

    /// Records where the mouse rests, for `on_hover` (see [`Self::tick`]).
    fn update_hover_pending(&mut self, x: f32, y: f32) {
        if self.overlay.is_some() || !self.over_editor(x, y) {
            self.hover_pending = None;
            return;
        }
        let (lx, ly) = self.local((x, y));
        let zone = if lx < self.gutter_width() {
            crate::plugins::HOVER_GUTTER
        } else {
            match self.point_at(lx, ly) {
                Some(pt) => {
                    // Past the end of the hovered row's text is the margin
                    // (not past the hovered position: the hit test rounds
                    // to the nearest boundary, often left of the pointer).
                    let buf = self.session.doc.view().buffer();
                    let number = buf.line_of(pt);
                    let line = buf.line_region(number);
                    let col = pt - line.a;
                    let x_end = self.metrics.as_ref().map_or(f32::MAX, |m| {
                        self.frame.as_ref().map_or(f32::MAX, |f| {
                            let rows = f.lines.iter().filter(|l| l.number == number);
                            rows.clone()
                                .rfind(|l| l.row_start <= col)
                                .or_else(|| rows.clone().next())
                                .map_or(f32::MAX, |l| {
                                    let end = l.row_start + l.text.chars().count();
                                    m.borrow_mut().x_for_col(f, l, end)
                                })
                        })
                    });
                    if lx >= x_end {
                        crate::plugins::HOVER_MARGIN
                    } else {
                        crate::plugins::HOVER_TEXT
                    }
                }
                None => crate::plugins::HOVER_TEXT,
            }
        };
        let pos = (x, y);
        if self.hover_pending.map(|(p, _, _)| p) == Some(pos) {
            return;
        }
        self.hover_pending = Some((pos, zone, Instant::now() + crate::plugins::HOVER_DELAY));
        self.hover_fired = None;
    }

    /// Sends the `on_hover` event notification to the host, if a listener
    /// implements it.
    fn fire_on_hover(&mut self, pos: (f32, f32), zone: u8) {
        let Some(host) = self.session.plugin_host().cloned() else {
            return;
        };
        if !host.borrow().has_hook("on_hover") {
            return;
        }
        let (lx, ly) = self.local(pos);
        let point = self.point_at(lx, ly).unwrap_or(0);
        let view = crate::plugins::view_id(self.session.key(), self.session.active_id());
        host.borrow_mut().notify(
            "event",
            json!({
                "name": "on_hover",
                "view_id": view,
                "window_id": self.session.key(),
                "point": point,
                "hover_zone": zone,
            }),
        );
    }

    /// `HIDE_ON_MOUSE_MOVE` / `HIDE_ON_MOUSE_MOVE_AWAY` on a pointer move.
    fn html_popup_mouse_moved(&mut self, x: f32, y: f32) {
        let flags = self.html_popup_flags();
        if flags & crate::plugins::POPUP_HIDE_ON_MOUSE_MOVE != 0 {
            self.hide_html_popup();
            return;
        }
        let rect = self.html_popup_state.map(|(_, _, r)| r);
        let (Some(r), true) = (
            rect,
            flags & crate::plugins::POPUP_HIDE_ON_MOUSE_MOVE_AWAY != 0,
        ) else {
            self.html_popup_from = None;
            return;
        };
        // In DIPs. The pointer may rest on the popup and on the word it is
        // about, and take any way between them that leads to the popup.
        let now = Point::new(x / self.scale, y / self.scale);
        let away = |p: Point| {
            let dx = (r.x - p.x).max(p.x - r.right()).max(0.0);
            let dy = (r.y - p.y).max(p.y - r.bottom()).max(0.0);
            dx.hypot(dy)
        };
        let at_home = away(now) <= POPUP_MOUSE_SLACK
            || self.html_popup_word_rect().is_some_and(|w| w.contains(now));
        match self.html_popup_from {
            Some(from) if !at_home && away(now) >= away(from) => {
                // Not nearer than before: a trembling hand, or leaving.
                if (now.x - from.x).hypot(now.y - from.y) > POPUP_MOUSE_SLACK {
                    self.hide_html_popup();
                }
            }
            _ => self.html_popup_from = Some(now),
        }
    }

    /// Runs the command of a `subl:` link (`sublime.command_url`) in a popup,
    /// phantom or annotation; a hover popup is done with then.
    fn run_link_command(&mut self, href: Option<&str>, in_popup: bool) {
        if let Some((name, args)) = href.and_then(crate::html_sheet::parse_subl_href) {
            let hover = crate::plugins::POPUP_HIDE_ON_MOUSE_MOVE_AWAY;
            if in_popup && self.html_popup_flags() & hover != 0 {
                self.hide_html_popup();
            }
            self.run_command(&name, &args);
        }
    }

    /// Where the word the popup is shown for is in the window, in DIPs.
    fn html_popup_word_rect(&self) -> Option<hl_ui::Rect> {
        let (d, _, _) = self.html_popup_state?;
        let doc = self.session.document(d)?;
        let at = usize::try_from(doc.plugin_popup()?.location).ok()?;
        let g = self.view_geom(d)?;
        let (word, start) = doc.word_at(at);
        let (x0, y0) = crate::plugins::geom::text_to_window(doc, &g, start);
        let (x1, y1) = crate::plugins::geom::text_to_window(doc, &g, start + word.chars().count());
        // (A word broken by soft wrap only counts as its first part.)
        let w = if y1 == y0 { x1 - x0 } else { g.em_width() };
        Some(hl_ui::Rect::new(x0, y0, w, g.line_height()))
    }

    /// True if `(x, y)` is over the HTML popup.
    fn over_html_popup(&self, x: f32, y: f32) -> bool {
        self.html_popup_node.is_some() && self.ui.hit_test(Point::new(x, y)) == self.html_popup_node
    }

    /// True if `(x, y)` is over a link of the HTML popup.
    pub fn over_popup_link(&self, x: f32, y: f32) -> bool {
        self.over_html_popup(x, y)
            && self.html_popup_node.is_some_and(|n| {
                let (Some(r), Some(w)) = (self.ui.rect(n), self.ui.widget::<HtmlPopup>(n)) else {
                    return false;
                };
                w.link_at(r, Point::new(x, y)).is_some()
            })
    }

    /// The OS asked us to open `paths` (Finder, Dock drop): each opens in a
    /// tab.
    pub fn open_files(&mut self, paths: &[PathBuf]) {
        self.session.open_files(paths);
        self.drain_session();
    }

    /// Opens what another process's command line asks for (see
    /// [`crate::instance`]): projects, folders, files (at their line and
    /// column), stdin text in a new tab, then the command. Returns the tabs
    /// it opened (for `--wait`).
    pub fn open_request(&mut self, r: &crate::instance::Request) -> Vec<DocId> {
        let mut tabs = Vec::new();
        for p in &r.projects {
            self.session.open_files(std::slice::from_ref(p));
        }
        for f in &r.folders {
            self.session.add_folder(f);
        }
        for f in &r.files {
            self.session.open_path(&f.path);
            let id = self.session.active_id();
            if self
                .session
                .doc
                .path()
                .is_some_and(|p| crate::session::canon(p) == crate::session::canon(&f.path))
            {
                if let Some(line) = f.line {
                    self.session.goto_row_col(line - 1, f.col.unwrap_or(1) - 1);
                }
                tabs.push(id);
            }
        }
        if let Some(text) = &r.stdin {
            self.session.run_command("new_file", &Value::Null);
            self.session
                .run_command("append", &serde_json::json!({ "characters": text }));
            self.session
                .run_command("move_to", &serde_json::json!({"to": "bof"}));
            tabs.push(self.session.active_id());
        }
        if let Some(cmd) = &r.command {
            let (name, args) = cmd.trim().split_once(' ').unwrap_or((cmd.trim(), ""));
            let args = serde_json::from_str(args.trim()).unwrap_or(Value::Null);
            self.run_command(name, &args);
        }
        self.drain_session();
        if !r.folders.is_empty() {
            self.rebuild_tree();
        }
        tabs
    }

    /// Picks up finished background work. True if a redraw is needed.
    pub fn poll_background(&mut self) -> bool {
        let opened = self.session.poll_background();
        self.drain_session();
        self.sync_watched_dirs();
        opened
    }

    /// Re-reads the shown folders the watcher reported as changed.
    fn sync_watched_dirs(&mut self) {
        let Some(w) = &self.folder_watch else { return };
        let mut dirs = w.take_changed();
        dirs.sort();
        for d in dirs {
            if self.sync_dir(&d) {
                self.side_dirty = true;
            }
        }
    }

    /// Re-reads the listing of `dir` if the sidebar shows it loaded: new
    /// entries appear, gone ones disappear, the others keep their state
    /// (expansion, loaded children). True if the entries changed.
    fn sync_dir(&mut self, dir: &Path) -> bool {
        let Some(id) = self
            .tree
            .paths
            .iter()
            .find(|(_, p)| p.as_path() == dir)
            .map(|(i, _)| *i)
        else {
            return false;
        };
        let Some(old) = self
            .ui
            .widget::<TreeView>(self.n.tree)
            .and_then(|t| t.node(id))
            .filter(|n| n.loaded)
            .map(|n| n.children.clone())
        else {
            return false;
        };
        let by_path: HashMap<PathBuf, u64> = old
            .iter()
            .filter_map(|c| self.tree.paths.get(c).map(|p| (p.clone(), *c)))
            .collect();
        let mut fresh = self.dir_entries(dir);
        let mut kept = HashSet::new();
        for e in &mut fresh {
            let path = self.tree.paths.get(&e.id).cloned();
            if let Some(old_id) = path.and_then(|p| by_path.get(&p).copied()) {
                self.tree.paths.remove(&e.id);
                e.id = old_id;
                kept.insert(old_id);
            }
        }
        // Forget the paths of gone entries and everything below them.
        for (p, i) in &by_path {
            if !kept.contains(i) {
                self.tree.paths.retain(|_, q| !q.starts_with(p));
            }
        }
        let new_ids: Vec<u64> = fresh.iter().map(|e| e.id).collect();
        let changed = new_ids != old;
        if let Some(t) = self.ui.widget_mut::<TreeView>(self.n.tree) {
            t.merge_children(id, fresh);
        }
        changed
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
                let entry = match self.session.vcs_attribute(&e.path, e.is_dir) {
                    Some(a) => entry.with_attr(a),
                    None => entry,
                };
                entry.with_path(e.path.to_string_lossy())
            })
            .collect()
    }

    /// Updates the sidebar's git badges after the repository state changed.
    fn sync_vcs_badges(&mut self) {
        let v = self.session.vcs_version();
        if v == self.vcs_seen {
            return;
        }
        self.vcs_seen = v;
        let entries: Vec<(u64, PathBuf)> = self
            .tree
            .paths
            .iter()
            .map(|(i, p)| (*i, p.clone()))
            .collect();
        let Some(t) = self.ui.widget_mut::<TreeView>(self.n.tree) else {
            return;
        };
        let mut changed = false;
        for (id, path) in entries {
            let is_dir = t
                .node(id)
                .is_some_and(|n| n.entry.kind == hl_ui::widgets::tree_view::EntryKind::Folder);
            let attr = self.session.vcs_attribute(&path, is_dir);
            changed |= t.set_attributes(id, "vcs_", attr.as_slice());
        }
        // The OPEN FILES rows.
        for (doc, _, _) in &self.tree.open_files {
            let attr = self.session.doc_vcs_attribute(*doc);
            changed |= t.set_attributes(OPEN_FILES + doc, "vcs_", attr.as_slice());
        }
        if changed {
            self.side_dirty = true;
        }
    }

    fn rebuild_tree(&mut self) {
        self.tree.folders = self.session.window().folders.clone();
        let watched = self.folder_watch.as_ref().map(|w| w.roots().to_vec());
        if watched.as_ref() != Some(&self.tree.folders) {
            self.folder_watch = if self.tree.folders.is_empty() {
                None
            } else {
                crate::folder_watch::FolderWatch::new(
                    &self.tree.folders,
                    self.session.wake_handle(),
                )
            };
        }
        self.tree.paths.clear();
        self.tree.revealed = None;
        let mut roots = vec![
            Entry::folder(OPEN_FILES, "OPEN FILES")
                .with_attr("open_files")
                .with_icon_class("none")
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
                let e = if *dirty { e.with_attr("dirty") } else { e };
                // The file's git badge, as in the folders.
                match self.session.doc_vcs_attribute(*doc) {
                    Some(a) => e.with_attr(a),
                    None => e,
                }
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
        let opened_from = self.tree.opened_from;
        let updated = self
            .ui
            .widget_mut::<TreeView>(self.n.tree)
            .is_some_and(|t| {
                // Without such a row, the folders stay put once OPEN FILES is
                // scrolled out of view.
                let anchor = opened_from.or_else(|| {
                    let top = t.visible_range(0.0).start;
                    let (id, _) = *t.visible_rows().get(top)?;
                    (id < OPEN_FILES).then_some(id)
                });
                t.set_children_in_place(OPEN_FILES, entries, anchor)
            });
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
        let doc = &self.session.doc;
        let sig = (
            self.session.active_id(),
            doc.view().selection().clone(),
            doc.view().buffer().change_count(),
        );
        if self.caret_sig.as_ref() != Some(&sig) {
            self.caret_sig = Some(sig);
            self.follow = true;
        }
        self.frame = None;
        self.panel_dirty = true;
    }

    fn shell_command(&mut self, name: &str, args: &Value) {
        match name {
            "show_overlay" => self.show_overlay(args),
            "hide_overlay" => self.hide_overlay(),
            "show_panel" => self.show_panel(args),
            "hide_panel" => self.hide_panel(),
            "build_select" => self.open_build_select(),
            "paste_from_history" => self.open_paste_history(),
            "show_locations" => self.open_locations(args),
            "show_suggestions" => self.open_suggestions(args),
            "show_choices" => self.open_choices(args),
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
            "toggle_right_panel" => self.session.window_mut().right_panel.toggle(),
            "show_right_panel" => self.show_right_panel(args),
            "next_right_panel_tab" => self.session.window_mut().right_panel.next_tab(),
            "prev_right_panel_tab" => self.session.window_mut().right_panel.prev_tab(),
            "focus_right_panel" => self.focus_right_panel(),
            "side_panel_submit" => self.side_panel_submit(),
            "outline_sort" | "outline_collapse_all" | "outline_expand_all" => {
                self.outline_command(name, args)
            }
            "toggle_regex"
            | "toggle_case_sensitive"
            | "toggle_whole_word"
            | "toggle_preserve_case"
            | "toggle_in_selection" => {
                let mut o = FindPanel::options(&self.ui, self.n.find);
                let flag = match name {
                    "toggle_regex" => &mut o.regex,
                    "toggle_case_sensitive" => &mut o.case_sensitive,
                    "toggle_whole_word" => &mut o.whole_word,
                    "toggle_preserve_case" => &mut o.preserve_case,
                    _ => &mut o.in_selection,
                };
                *flag = !*flag;
                FindPanel::set_options(&mut self.ui, self.n.find, o);
            }
            "refresh_folder_list" => self.rebuild_tree(),
            "toggle_status_bar" => {
                let w = self.session.window_mut();
                w.status_bar_visible = !w.status_bar_visible;
            }
            "toggle_tabs" => {
                let w = self.session.window_mut();
                w.tabs_visible = !w.tabs_visible;
            }
            "toggle_menu" => {
                let w = self.session.window_mut();
                w.menu_visible = !w.menu_visible;
            }
            "slurp_find_string" => {
                let t = self.session.slurp_selection();
                if !t.is_empty() {
                    self.session.set_find_pattern(&t);
                    FindPanel::set_pattern(&mut self.ui, self.n.find, &t);
                }
            }
            "slurp_replace_string" => {
                let t = self.session.slurp_selection();
                if !t.is_empty() {
                    self.session.set_find_replacement(&t);
                    FindPanel::set_replacement(&mut self.ui, self.n.find, &t);
                }
            }
            "show_at_center" => {
                let doc = self.session.active_id();
                let region = self
                    .session
                    .document(doc)
                    .and_then(|d| d.view().selection().last());
                if let Some(region) = region {
                    self.plugin_show_at_center(doc, region);
                }
            }
            "scroll_lines" => {
                // Positive `amount` scrolls the text down (towards the top
                // of the file), like Sublime's `scroll_lines`.
                let amount = args.get("amount").and_then(Value::as_f64).unwrap_or(1.0) as f32;
                let doc = self.session.active_id();
                if let Some(g) = self.view_geom(doc) {
                    let g_idx = self.session.window().active_group;
                    self.session
                        .scroll_group(g_idx, 0.0, amount * g.line_height_px());
                    self.follow = false;
                    self.frame = None;
                    self.side_dirty = true;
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
            name if crate::commands::DEFAULT_FILE_COMMANDS.contains(&name) => {
                self.menu_command(name, args)
            }
            other => app_event::log(&format!("unhandled shell command {other}")),
        }
    }

    fn handle_action(&mut self, a: Action) {
        // Plugin tabs' trees and pages.
        if self.side_panel_action(&a) {
            return;
        }
        // The Outline tab's tree and filter (their ids are not the editor's).
        if let Some(nodes) = self.outline_tab.nodes {
            if a.source == nodes.tree {
                if a.command == "open_file"
                    && let Some(id) = a.args.get("id").and_then(Value::as_u64)
                {
                    let permanent = !a
                        .args
                        .get("transient")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    self.outline_activate(id, permanent);
                }
                return;
            }
            if a.source == nodes.filter && a.command == "outline_filter_changed" {
                let text = a
                    .args
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                self.outline_set_filter(text);
                return;
            }
        }
        // The right panel's tab strip only selects tabs; its drag and close
        // actions mean nothing for the editor's tabs.
        if a.source == self.n.side_tabs {
            let tab = a
                .args
                .get("id")
                .and_then(Value::as_u64)
                .and_then(|i| self.session.window().right_panel.tabs.get(i as usize))
                .cloned();
            match (a.command.as_str(), tab) {
                ("select_tab", Some(t)) => {
                    self.session.window_mut().right_panel.active = Some(t.id);
                }
                ("close_tab", Some(t)) => self.side_panel_closed_by_user(&t.id),
                _ => {}
            }
            return;
        }
        match a.command.as_str() {
            "quick_panel_select" => {
                if let Some(i) = a.args.get("index").and_then(Value::as_u64) {
                    self.overlay_select(i as usize);
                }
            }
            "quick_panel_cancel" => {
                // In input mode, Escape goes back one argument first.
                if !self.input_back() {
                    self.hide_overlay();
                }
            }
            "popup_navigate" => {
                self.session.link_clicked();
                if let Some(href) = a.args.get("href").and_then(Value::as_str)
                    && self.session.hover_navigate(href)
                {
                    self.drain_session();
                } else if let Some(href) = a.args.get("href").and_then(Value::as_str)
                    && let Some(tok) = self
                        .session
                        .doc
                        .plugin_popup()
                        .and_then(|p| p.navigate_token)
                {
                    self.queue_plugin_callback(tok, json!([href]));
                }
                self.run_link_command(a.args.get("href").and_then(Value::as_str), true);
            }
            // Primary+click on a tab: multi-select (Sublime 4).
            "toggle_tab_selection" => {
                if let Some(id) = a.args.get("id").and_then(Value::as_u64) {
                    self.session.toggle_sheet_selected(id);
                    self.drain_session();
                }
            }
            // Text selected on an HTML sheet page is copied (primary+C).
            "html_sheet_copy" => {
                if let Some(t) = a.args.get("text").and_then(Value::as_str)
                    && !t.is_empty()
                {
                    self.session.clipboard_set(t.to_owned());
                }
            }
            // A link click on an HTML sheet page: `subl:` runs a command,
            // http(s) opens the browser.
            "html_sheet_navigate" => {
                let href = a.args.get("href").and_then(Value::as_str).unwrap_or("");
                if let Some((name, args)) = crate::html_sheet::parse_subl_href(href) {
                    self.run_command(&name, &args);
                } else if href.starts_with("http://") || href.starts_with("https://") {
                    self.run_command("open_url", &json!({ "url": href }));
                }
            }
            // A link click in a phantom or region annotation box.
            "html_box_navigate" => {
                let href = a.args.get("href").and_then(Value::as_str).unwrap_or("");
                let tok = match a.args.get("kind").and_then(Value::as_str) {
                    Some("phantom") => a.args.get("id").and_then(Value::as_u64).and_then(|id| {
                        self.session.doc_ids().into_iter().find_map(|d| {
                            self.session
                                .document(d)
                                .and_then(|doc| doc.plugin_phantom_navigate_token(id))
                        })
                    }),
                    Some("annotation") => {
                        a.args.get("key").and_then(Value::as_str).and_then(|key| {
                            self.session.doc_ids().into_iter().find_map(|d| {
                                self.session
                                    .document(d)
                                    .and_then(|doc| doc.plugin_region_navigate_token(key))
                            })
                        })
                    }
                    _ => None,
                };
                if let Some(tok) = tok {
                    self.queue_plugin_callback(tok, json!([href]));
                }
                self.run_link_command(Some(href), false);
            }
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
            // A file in the sidebar's folders: a single click only selects
            // the row, unless previews are on.
            "open_file" if a.source == self.n.tree => {
                let click = a.args.get("transient").and_then(Value::as_bool) == Some(true);
                let preview = self
                    .session
                    .doc
                    .settings()
                    .is_some_and(|s| s.get_bool("preview_on_click", false));
                if click && !preview {
                    return;
                }
                self.tree.opened_from = a.args.get("id").and_then(Value::as_u64);
                self.run_command(&a.command, &a.args);
                self.sync_open_files();
                self.tree.opened_from = None;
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
                    // A list input handler previews the highlighted row as
                    // its detail line.
                    let preview = self
                        .overlay
                        .as_ref()
                        .and_then(|o| o.input.as_ref())
                        .and_then(|f| f.steps.last())
                        .filter(|s| s.kind == InputKind::List)
                        .and_then(|s| {
                            s.items
                                .get(i as usize)
                                .map(|(_, v)| (s.id, v.clone(), i as usize))
                        });
                    if let Some((id, value, row)) = preview
                        && let Some(prev) = self.input_host_call(id, "preview", &value, true)
                        && let Some(text) = prev.as_str()
                        && let Some(panel) = self.overlay.as_ref().map(|o| o.panel)
                    {
                        if let Some(p) = self.ui.widget_mut::<QuickPanel>(panel)
                            && let Some(item) = p.items().get(row)
                        {
                            let mut item = item.clone();
                            item.details = vec![text.to_string()];
                            p.set_item(row, item);
                        }
                        if let Some(a) = QuickPanel::sync(&mut self.ui, panel) {
                            self.ui.emit(a.source, a.command, a.args);
                        }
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
        self.outline_selection_changed();
        self.side_panel_selection_changed();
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
            self.show_output_panel(name, args);
            return;
        }
        if panel == "console" {
            self.show_output_panel("console", args);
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
        if mode == FindMode::FindInFiles
            && let Some(w) = args.get("where").and_then(Value::as_str)
        {
            FindPanel::set_where(&mut self.ui, self.n.find, w);
        }
        let sel = self.session.slurp_selection();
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
        self.session.set_find_target(None);
        self.active_panel = Some(panel.to_string());
        self.panel_dirty = true;
        self.frame = None;
    }

    fn hide_panel(&mut self) {
        // Closing the build output also takes its inline errors off the
        // text (Show Build Results brings them back).
        if self.active_panel.as_deref() == Some("output.exec") {
            self.session.set_build_errors_shown(false);
        }
        self.ui.set_hidden(self.n.find, true);
        self.ui.set_hidden(self.n.output, true);
        self.ui.set_focus(Some(self.n.embed));
        self.active_panel = None;
        self.session.set_find_target(None);
        // F4 keeps working on the build panel after the panel is hidden.
        let exec = self.session.find_output_panel("exec");
        self.session.set_result_panel(exec);
        self.panel_dirty = true;
        self.frame = None;
    }

    // ---- output panels -----------------------------------------------------------

    /// True while an output panel is shown in the bottom panel area.
    pub fn output_panel_visible(&self) -> bool {
        !self.ui.is_hidden(self.n.output)
    }

    /// The panel takes about 30% of the window height.
    fn size_output_panel(&mut self) {
        let win = self.size_px.1 as f32 / self.scale;
        let h = self
            .panel_height
            .map_or((win * 0.3).round(), |h| h.min(win * 0.85))
            .max(80.0);
        if let Some(l) = self.ui.layout_mut(self.n.output) {
            l.height = Length::Fixed(h);
        }
    }

    /// `show_panel {"panel": "output.NAME"}`: shows the panel's document in
    /// the panel area as a real editor view and focuses it. The build panel
    /// `exec` is created on demand (before the first build). Unknown panels
    /// are logged, as before.
    fn show_output_panel(&mut self, name: &str, args: &Value) {
        let shown = self.active_panel.as_deref() == Some(format!("output.{name}").as_str());
        let toggle = args.get("toggle").and_then(Value::as_bool).unwrap_or(false);
        if toggle && shown && self.output_panel_visible() {
            self.hide_panel();
            return;
        }
        let id = match self.session.find_output_panel(name) {
            Some(id) => id,
            None if name == "exec" => self.session.create_output_panel("exec", true),
            None if name == "console" => {
                self.session.sync_console();
                match self.session.find_output_panel("console") {
                    Some(id) => id,
                    None => return,
                }
            }
            None => {
                app_event::log(&format!("panel output.{name} is not implemented yet"));
                return;
            }
        };
        if name == "exec" {
            self.session.set_build_errors_shown(true);
        }
        self.ui.set_hidden(self.n.find, true);
        self.size_output_panel();
        self.ui.set_hidden(self.n.output, false);
        self.active_panel = Some(format!("output.{name}"));
        // While a panel is shown it is the find and result-navigation target.
        self.session.set_result_panel(Some(id));
        self.session.set_find_target(Some(id));
        self.panel_dirty = true;
        self.panel_follow = true;
        self.panel_tail = true;
        self.ui.set_focus(Some(self.n.panel_embed));
        self.frame = None;
    }

    /// `paste_from_history`: a quick panel of the texts copied or cut in
    /// this window, newest first; choosing one pastes it.
    fn open_paste_history(&mut self) {
        self.hide_overlay();
        let history = self.session.clipboard_history();
        if history.is_empty() {
            self.set_message("The clipboard history is empty".into());
            return;
        }
        let mut items = Vec::new();
        let mut targets = Vec::new();
        for text in history {
            let first = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
            let mut label: String = first.trim().chars().take(80).collect();
            if label.chars().count() < first.trim().chars().count() {
                label.push('\u{2026}');
            }
            let lines = text.lines().count();
            let mut item = QuickPanelItem::new(label);
            if lines > 1 {
                item = item.with_annotation(format!("{lines} lines"));
            }
            items.push(item);
            targets.push(Target::Command("paste".into(), json!({ "text": text })));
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
                input: None,
            },
            QuickPanel::new(items),
            "",
            "Paste from history",
        );
    }

    /// The `show_locations` shell request (Goto Definition / Reference with
    /// several results, Goto Symbol in Project): a quick panel of symbols
    /// with their file and line; choosing one opens it.
    fn open_locations(&mut self, args: &Value) {
        self.hide_overlay();
        let title = args.get("title").and_then(Value::as_str).unwrap_or("");
        let Some(list) = args.get("locations").and_then(Value::as_array) else {
            return;
        };
        let mut items = Vec::with_capacity(list.len());
        let mut targets = Vec::with_capacity(list.len());
        for v in list {
            let text = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_owned();
            let num = |k: &str| v.get(k).and_then(Value::as_u64).unwrap_or(0) as usize;
            let loc = crate::symbol_index::Location {
                path: PathBuf::from(text("path")),
                name: text("name"),
                row: num("row"),
                col: num("col"),
                kind: v.get("kind").and_then(Value::as_str).map(str::to_owned),
                syntax: String::new(),
                doc: v.get("doc").and_then(Value::as_u64),
            };
            let mut item = QuickPanelItem::new(&loc.name).with_details([format!(
                "{}:{}",
                text("display"),
                loc.row + 1
            )]);
            if let Some(k) = &loc.kind {
                let kind = hl_snippets::Kind::named(k_category(k));
                if !kind.letter.is_empty() {
                    item = item.with_kind(kind.letter.clone(), k.clone());
                    if let Some(c) = crate::completion_popup::kind_color(&kind.category) {
                        item = item.with_kind_color(c);
                    }
                }
            }
            items.push(item);
            targets.push(Target::Location(Box::new(loc)));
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
                input: None,
            },
            QuickPanel::new(items),
            "",
            title,
        );
    }

    /// `spell_suggestions`: a quick panel of replacements for the word at
    /// the caret, then "Add to dictionary" and "Ignore".
    fn open_suggestions(&mut self, args: &Value) {
        self.hide_overlay();
        let word = args
            .get("word")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let (a, b) = (args.get("a").cloned(), args.get("b").cloned());
        let mut items = Vec::new();
        let mut targets = Vec::new();
        for s in args
            .get("suggestions")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            items.push(QuickPanelItem::new(s));
            targets.push(Target::Command(
                "spell_replace".into(),
                json!({"a": a, "b": b, "text": s}),
            ));
        }
        items.push(QuickPanelItem::new(format!(
            "Add \u{201c}{word}\u{201d} to dictionary"
        )));
        targets.push(Target::Command("add_word".into(), json!({ "word": word })));
        items.push(QuickPanelItem::new(format!(
            "Ignore \u{201c}{word}\u{201d}"
        )));
        targets.push(Target::Command(
            "ignore_word".into(),
            json!({ "word": word }),
        ));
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
                input: None,
            },
            QuickPanel::new(items),
            "",
            "Spelling",
        );
    }

    /// The `show_choices` shell request (the debugger's configuration,
    /// call stack and variables pickers): `{"title", "items": [{"label",
    /// "detail"?, "command", "args"?}]}`; choosing a row runs its command.
    fn open_choices(&mut self, args: &Value) {
        self.hide_overlay();
        let title = args.get("title").and_then(Value::as_str).unwrap_or("");
        let mut items = Vec::new();
        let mut targets = Vec::new();
        for v in args
            .get("items")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let label = v.get("label").and_then(Value::as_str).unwrap_or("");
            let mut item = QuickPanelItem::new(label);
            if let Some(d) = v
                .get("detail")
                .and_then(Value::as_str)
                .filter(|d| !d.is_empty())
            {
                item = item.with_details([d.to_owned()]);
            }
            items.push(item);
            targets.push(Target::Command(
                v.get("command")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                v.get("args").cloned().unwrap_or(Value::Null),
            ));
        }
        if items.is_empty() {
            return;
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
                input: None,
            },
            QuickPanel::new(items),
            "",
            title,
        );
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
                input: None,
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
            if cancel && let Some(flow) = &o.input {
                // Tell the host: confirmed steps are dropped, the live one
                // gets cancel().
                for step in &flow.steps {
                    let method = if step.confirmed { "drop" } else { "cancel" };
                    self.input_host_call(step.id, method, &Value::Null, false);
                }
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
            let back = self
                .overlay_return
                .take()
                .filter(|&n| self.side_input_doc_of(n).is_some());
            self.ui.set_focus(Some(back.unwrap_or(self.n.embed)));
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
                input: None,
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
                input: None,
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
                input: None,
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
        if self.overlay.is_none() {
            self.overlay_return = self
                .ui
                .focused()
                .filter(|&n| self.side_input_doc_of(n).is_some());
        }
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
        // Input mode: keep the live text preview up to date.
        if self
            .overlay
            .as_ref()
            .and_then(|o| o.input.as_ref())
            .is_some()
        {
            self.sync_input_preview();
            return;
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
                            Some((letter, name, cat)) => {
                                let item = item.with_kind(letter, name);
                                match crate::completion_popup::kind_color(cat) {
                                    Some(c) => item.with_kind_color(c),
                                    None => item,
                                }
                            }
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
        // Input mode: Enter confirms the current argument.
        if self
            .overlay
            .as_ref()
            .and_then(|o| o.input.as_ref())
            .is_some()
        {
            self.input_confirm(index);
            return;
        }
        let palette = matches!(
            self.overlay.as_ref().map(|o| &o.kind),
            Some(OverlayKind::Palette)
        );
        let plugin = match self.overlay.as_ref().map(|o| &o.kind) {
            Some(OverlayKind::Plugin(p)) => Some(*p),
            _ => None,
        };
        let target = self
            .overlay
            .as_ref()
            .and_then(|o| o.targets.get(index))
            .cloned();
        // A palette entry naming a plugin command with an `input()` handler
        // switches the palette into input mode instead of running now.
        if palette
            && let Some(Target::Command(name, args)) = &target
            && self.palette_start_input(name, args)
        {
            return;
        }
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
            Target::Location(loc) => {
                self.session.open_location(loc);
                self.drain_session();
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

    // ---- command input handlers (palette input mode) -----------------------------

    /// `input.call` on the plugin host for the palette's input mode; while it
    /// waits, the host's API calls get read-only access to the active
    /// document (like `on_query_context`). `fast` is the 200 ms timeout for
    /// `preview` / `validate`.
    fn input_host_call(&mut self, id: u64, method: &str, arg: &Value, fast: bool) -> Option<Value> {
        let host = self.session.plugin_host()?.clone();
        let mut h = host.try_borrow_mut().ok()?;
        let view = {
            let s = &self.session;
            crate::plugins::view_id(s.key(), s.active_id())
        };
        let doc = &self.session.doc;
        h.input_call_doc(doc, view, id, method, arg, fast)
    }

    /// When a palette entry names a plugin command whose `input(args)` returns
    /// a handler, switch the open palette into input mode for it (the command
    /// runs once every argument is collected). False for native commands and
    /// plugin commands without a handler.
    fn palette_start_input(&mut self, name: &str, args: &Value) -> bool {
        let Some((_kind, info)) = self.session.plugin_input_handler(name, args) else {
            return false;
        };
        if let Some(o) = &mut self.overlay {
            o.input = Some(InputFlow {
                command: name.to_owned(),
                args: args.clone(),
                steps: Vec::new(),
                last_query: String::new(),
            });
        }
        self.push_input_step(info, None);
        true
    }

    /// Pushes a new step onto the input chain and shows it. `prev_arg` is the
    /// value just confirmed by the previous step (its `description(arg)` is
    /// the breadcrumb); `None` for the first step, whose breadcrumb is the
    /// command's `input_description()`.
    fn push_input_step(&mut self, info: crate::plugins::InputHandlerInfo, prev_arg: Option<Value>) {
        use crate::plugins::InputHandlerKind as K;
        let kind = match info.kind {
            K::Text => InputKind::Text,
            K::List => InputKind::List,
            K::Back => InputKind::Back,
        };
        let breadcrumb = match &prev_arg {
            Some(arg) => self
                .input_host_call(info.id, "description", arg, false)
                .and_then(|v| v.as_str().map(str::to_owned))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| info.placeholder.clone()),
            None => info.description.clone(),
        };
        let mut step = InputStep {
            id: info.id,
            arg: info.name.clone(),
            kind,
            placeholder: info.placeholder.clone(),
            initial_text: info.initial_text.clone(),
            initial_selection: info.initial_selection.clone(),
            breadcrumb,
            items: Vec::new(),
            selected: -1,
            confirmed: false,
        };
        if kind == InputKind::List
            && let Some(v) = self.input_host_call(info.id, "list_items", &Value::Null, false)
        {
            if let Some(items) = v.get("items").and_then(Value::as_array) {
                for it in items {
                    let value = it.get("value").cloned().unwrap_or(Value::Null);
                    match crate::plugins::api::quick_item(it) {
                        Ok(item) => step.items.push((item, value)),
                        Err(e) => app_event::log(&format!("input list item: {e}")),
                    }
                }
            }
            step.selected = v
                .get("selected_index")
                .and_then(Value::as_i64)
                .unwrap_or(-1);
        }
        if let Some(o) = &mut self.overlay
            && let Some(flow) = &mut o.input
        {
            flow.steps.push(step);
        }
        self.apply_input_ui(None);
    }

    /// Reconfigures the palette panel for the current input step:
    /// breadcrumb, placeholder, initial text / selection, rows and whether
    /// the query filters them. `reseed` replaces the initial text (going
    /// back re-asks an argument with its previous value).
    fn apply_input_ui(&mut self, reseed: Option<Value>) {
        let Some(o) = &self.overlay else { return };
        let Some(flow) = &o.input else { return };
        let Some(step) = flow.steps.last() else {
            return;
        };
        let panel = o.panel;
        let kind = step.kind;
        let placeholder = step.placeholder.clone();
        let mut initial_text = step.initial_text.clone();
        if let Some(Value::String(s)) = &reseed {
            initial_text = s.clone();
        }
        let initial_selection = step.initial_selection.clone();
        let breadcrumb = step.breadcrumb.clone();
        let selected = step.selected;
        let items: Vec<QuickPanelItem> = if kind == InputKind::List {
            step.items.iter().map(|(i, _)| i.clone()).collect()
        } else {
            // Free text: one unfiltered row carrying the live preview.
            vec![QuickPanelItem::new("")]
        };
        if let Some(p) = self.ui.widget_mut::<QuickPanel>(panel) {
            p.set_filtering(kind == InputKind::List);
            p.set_breadcrumb(breadcrumb);
            p.set_items(items);
        }
        QuickPanel::set_input_placeholder(&mut self.ui, panel, &placeholder);
        QuickPanel::set_input_text(&mut self.ui, panel, &initial_text);
        if kind == InputKind::Text
            && let Some(&(a, b)) = initial_selection.first()
        {
            QuickPanel::select_input(&mut self.ui, panel, a, b);
        }
        if kind == InputKind::List
            && selected >= 0
            && let Some(p) = self.ui.widget_mut::<QuickPanel>(panel)
        {
            p.select_original(selected as usize);
        }
        self.sync_overlay();
        self.frame = None;
    }

    /// Enter on an input-mode row: validate, confirm, then either run the
    /// command (chain over) or advance to / pop back from the next handler.
    fn input_confirm(&mut self, index: usize) {
        let Some(o) = &self.overlay else { return };
        let Some(flow) = &o.input else { return };
        let Some(step) = flow.steps.last() else {
            return;
        };
        let panel = o.panel;
        let (id, kind, items) = (step.id, step.kind, step.items.clone());
        let query = self
            .ui
            .widget::<QuickPanel>(panel)
            .map(|p| p.query().to_string())
            .unwrap_or_default();
        let value = if kind == InputKind::List {
            items
                .get(index)
                .map(|(_, v)| v.clone())
                .unwrap_or(Value::Null)
        } else {
            Value::String(query)
        };
        if self.input_host_call(id, "validate", &value, true) == Some(json!(false)) {
            self.set_message("Invalid input".to_string());
            return;
        }
        self.input_host_call(id, "confirm", &value, false);
        let next = self.input_host_call(id, "next", &value, false);
        // A null answer (or a dead host) ends the chain.
        if next.as_ref().is_none_or(Value::is_null) {
            // Chain over: run the command with every collected argument.
            let (command, args) = {
                let Some(o) = &mut self.overlay else { return };
                let Some(flow) = &mut o.input else { return };
                flow.confirm_current(value);
                (flow.command.clone(), flow.args.clone())
            };
            self.finish_input_flow();
            self.close_overlay(false, false);
            self.run_command(&command, &args);
            return;
        };
        let Some(info) = next.and_then(|v| crate::plugins::InputHandlerInfo::from_value(&v)) else {
            app_event::log("input handler next_input returned an unreadable descriptor");
            return;
        };
        if info.kind == crate::plugins::InputHandlerKind::Back {
            // Pop back to the previous argument.
            self.input_host_call(info.id, "drop", &Value::Null, false);
            let popped = self
                .overlay
                .as_mut()
                .and_then(|o| o.input.as_mut())
                .and_then(InputFlow::pop_step);
            if let Some(p) = popped {
                self.input_host_call(p.id, "drop", &Value::Null, false);
            }
            let reseed = self
                .overlay
                .as_ref()
                .and_then(|o| o.input.as_ref())
                .and_then(|f| f.steps.last().map(|s| s.arg.clone()))
                .and_then(|arg| {
                    self.overlay
                        .as_ref()
                        .and_then(|o| o.input.as_ref())
                        .and_then(|f| f.args.get(&arg).cloned())
                });
            self.apply_input_ui(reseed);
            return;
        }
        {
            let Some(o) = &mut self.overlay else { return };
            let Some(flow) = &mut o.input else { return };
            flow.confirm_current(value.clone());
        }
        self.push_input_step(info, Some(value));
    }

    /// Escape in input mode: back to the previous argument, or (at the first
    /// step) let the caller close the palette, which cancels the handler.
    /// True while the palette stays in input mode.
    fn input_back(&mut self) -> bool {
        let Some(o) = &self.overlay else { return false };
        let Some(flow) = &o.input else { return false };
        if flow.steps.len() <= 1 {
            return false;
        }
        let popped = self
            .overlay
            .as_mut()
            .and_then(|o| o.input.as_mut())
            .and_then(InputFlow::pop_step);
        if let Some(p) = popped {
            let method = if p.confirmed { "drop" } else { "cancel" };
            self.input_host_call(p.id, method, &Value::Null, false);
        }
        let reseed = self
            .overlay
            .as_ref()
            .and_then(|o| o.input.as_ref())
            .and_then(|f| f.steps.last().map(|s| s.arg.clone()))
            .and_then(|arg| {
                self.overlay
                    .as_ref()
                    .and_then(|o| o.input.as_ref())
                    .and_then(|f| f.args.get(&arg).cloned())
            });
        self.apply_input_ui(reseed);
        true
    }

    /// Forgets every step's handler in the host (the chain completed).
    fn finish_input_flow(&mut self) {
        let steps = self
            .overlay
            .as_ref()
            .and_then(|o| o.input.as_ref())
            .map(|f| {
                f.steps
                    .iter()
                    .map(|s| (s.id, s.confirmed))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        for (id, confirmed) in steps {
            self.input_host_call(
                id,
                if confirmed { "drop" } else { "cancel" },
                &Value::Null,
                false,
            );
        }
    }

    /// Live preview of a text input step: when the query changed, ask the
    /// host for `preview(text)` and show it as the single unfiltered row.
    fn sync_input_preview(&mut self) {
        let Some(o) = &self.overlay else { return };
        let Some(flow) = &o.input else { return };
        let Some(step) = flow.steps.last() else {
            return;
        };
        if step.kind != InputKind::Text {
            return;
        }
        let panel = o.panel;
        let id = step.id;
        let last = flow.last_query.clone();
        let query = self
            .ui
            .widget::<QuickPanel>(panel)
            .map(|p| p.query().to_string())
            .unwrap_or_default();
        if query == last {
            return;
        }
        if let Some(o) = &mut self.overlay
            && let Some(f) = &mut o.input
        {
            f.last_query = query.clone();
        }
        if let Some(prev) = self.input_host_call(id, "preview", &Value::String(query.clone()), true)
        {
            let text = prev.as_str().unwrap_or("").to_string();
            if let Some(p) = self.ui.widget_mut::<QuickPanel>(panel) {
                p.set_item(0, QuickPanelItem::new(text));
            }
            if let Some(a) = QuickPanel::sync(&mut self.ui, panel) {
                self.ui.emit(a.source, a.command, a.args);
            }
        }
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
    /// `place` says where it opens.
    pub fn open_plugin_quick_panel(
        &mut self,
        items: Vec<QuickPanelItem>,
        selected_index: i64,
        placeholder: &str,
        select_token: u64,
        highlight_token: Option<u64>,
        place: PanelPlace,
    ) {
        // Where the chat input is, before hiding anything moves the focus.
        let input_box = match place {
            PanelPlace::AboveInput => self.focused_input_box(),
            _ => None,
        };
        // Only one overlay at a time: this cancels the previous one (its
        // select token fires with -1).
        self.hide_overlay();
        self.session.hide_popup();
        let details = items.iter().map(|i| i.details.len()).max().unwrap_or(0);
        let row_h = 26.0 + details as f32 * 18.0;
        let rows = items.len();
        let mut panel = QuickPanel::new(items);
        let rect = match (place, input_box) {
            (PanelPlace::Pointer, _) => {
                let (x, y) = self.ed.press_pos;
                self.menu_rect(x, y, rows, row_h)
            }
            (PanelPlace::AboveInput, Some(b)) => {
                let win_w = self.size_px.0 as f32 / self.scale;
                let (bx, by, bw) = (b.x / self.scale, b.y / self.scale, b.w / self.scale);
                let w = bw.max(menus::menu_width()).min(win_w);
                let x = bx.min(win_w - w).max(0.0);
                let bottom = (by - 4.0).max(0.0);
                panel = panel.with_bottom_at(bottom);
                Rect::new(x, (bottom - 28.0).max(0.0), w, 28.0)
            }
            _ => QuickPanel::top_centre(self.size_px.0 as f32 / self.scale),
        };
        self.open_overlay_at(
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
                input: None,
            },
            panel,
            rect,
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

    /// `window.destroy_output_panel`: drops the panel and its document (and
    /// hides the panel if it was shown).
    pub fn destroy_output_panel(&mut self, name: &str) {
        if self.session.destroy_output_panel(name).is_some()
            && self.active_panel.as_deref() == Some(format!("output.{name}").as_str())
        {
            self.hide_panel();
        }
        self.panel_dirty = true;
    }

    /// `window.active_panel`: the shown panel's name, e.g. `"output.exec"`.
    pub fn active_panel(&self) -> Option<String> {
        self.active_panel.clone()
    }

    /// The lines the shown output panel's view displays (tests).
    #[cfg(test)]
    pub fn output_panel_lines(&self) -> Vec<String> {
        self.panel_frame
            .as_ref()
            .map(|f| f.lines.iter().map(|l| l.text.clone()).collect())
            .unwrap_or_default()
    }

    // ---- input: pointer ---------------------------------------------------------------

    fn editor_focused(&self) -> bool {
        self.ui
            .focused()
            .is_none_or(|f| self.groups.iter().any(|g| g.embed == f))
    }

    /// True while the output panel's view has the keyboard focus.
    fn panel_focused(&self) -> bool {
        !self.ui.is_hidden(self.n.output) && self.ui.focused() == Some(self.n.panel_embed)
    }

    /// True if the pointer at `(x, y)` is over the output panel's view.
    /// When the topmost node at `pos` is a phantom or annotation box: the
    /// embed (a group's, or the panel's) it sits over.
    fn embed_under_phantom(&self, pos: Point) -> Option<NodeId> {
        let hit = self.ui.hit_test(pos)?;
        if !self.phantom_nodes.values().any(|(n, ..)| *n == hit) {
            return None;
        }
        let panel = (!self.ui.is_hidden(self.n.output)).then_some(self.n.panel_embed);
        self.groups
            .iter()
            .map(|g| g.embed)
            .chain(panel)
            .find(|&n| self.ui.rect(n).is_some_and(|r| r.contains(pos)))
    }

    fn over_panel(&self, x: f32, y: f32) -> bool {
        !self.ui.is_hidden(self.n.output)
            && self.ui.hit_test(Point::new(x, y)) == Some(self.n.panel_embed)
    }

    /// The panel embed's origin in window pixels.
    fn panel_origin(&self) -> (f32, f32) {
        self.ui
            .rect(self.n.panel_embed)
            .map_or((0.0, 0.0), |r| (r.x.round(), r.y.round()))
    }

    /// Window point → panel-local point.
    fn panel_local(&self, pos: (f32, f32)) -> (f32, f32) {
        let (ox, oy) = self.panel_origin();
        (pos.0 - ox, pos.1 - oy)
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
        if self.panel_drag || self.panel_divider_at(x, y) {
            return Some(false);
        }
        if self.sidebar_drag || self.sidebar_divider_at(x, y) {
            return Some(true);
        }
        if self.right_drag || self.right_divider_at(x, y) {
            return Some(true);
        }
        let hit = self.splitter.or_else(|| self.splitter_at(x, y));
        hit.map(|(vertical, _)| vertical)
    }

    /// True over the line on top of the shown output panel (a little
    /// generous so it is easy to grab).
    fn panel_divider_at(&self, x: f32, y: f32) -> bool {
        if !self.output_panel_visible() {
            return false;
        }
        let Some(r) = self.ui.rect(self.n.output) else {
            return false;
        };
        let tol = SPLITTER_GRAB * self.scale;
        x >= r.x && x <= r.right() && y >= r.y - tol && y <= r.y + PANEL_DIVIDER * self.scale + tol
    }

    /// Drags the panel's top edge to the window point `y`.
    fn drag_panel_divider(&mut self, y: f32) {
        let Some(r) = self.ui.rect(self.n.output) else {
            return;
        };
        self.panel_height = Some(((r.bottom() - y) / self.scale).max(80.0));
        self.size_output_panel();
        self.panel_dirty = true;
        self.frame = None;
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

    // ---- right panel -----------------------------------------------------------

    /// Makes the right panel's nodes match the window model: visibility,
    /// width, the tab strip and one body per tab, of which only the selected
    /// one is shown. Does nothing when the model has not changed.
    fn sync_right_panel(&mut self) {
        let model = self.session.window().right_panel.clone();
        if self.applied_right.as_ref() == Some(&model) {
            return;
        }
        self.applied_right = Some(model.clone());
        self.ui.set_hidden(self.n.right_panel, !model.visible);
        self.ui.set_hidden(self.n.right_divider, !model.visible);
        if let Some(l) = self.ui.layout_mut(self.n.right_panel) {
            l.width = Length::Fixed(model.width);
        }
        let active = model.active_index();
        let tabs: Vec<Tab> = model
            .tabs
            .iter()
            .enumerate()
            .map(|(i, t)| {
                Tab::new(i as u64, t.title.clone())
                    .with_selected(i == active)
                    .with_no_close(t.source == PanelSource::Builtin)
            })
            .collect();
        if let Some(bar) = self.ui.widget_mut::<TabBar>(self.n.side_tabs) {
            bar.set_tabs(tabs);
        }
        // Bodies of tabs that are gone go; new tabs get one.
        let mut kept = Vec::new();
        for (id, node) in std::mem::take(&mut self.side_bodies) {
            if model.tabs.iter().any(|t| t.id == id) {
                kept.push((id, node));
            } else {
                self.ui.remove(node);
            }
        }
        self.side_bodies = kept;
        self.retain_side_panels(&model.tabs);
        for t in &model.tabs {
            if self.side_bodies.iter().any(|(id, _)| *id == t.id) {
                continue;
            }
            let body = self
                .ui
                .add(
                    self.n.side_content,
                    "side_panel_body",
                    LayoutStyle::fill(Axis::Vertical),
                    PanelBody,
                )
                .expect("right panel");
            if t.id == "outline" {
                self.outline_tab.nodes = Some(outline::build_body(&mut self.ui, body));
            } else if t.source != PanelSource::Builtin {
                self.build_side_panel(body, t);
            } else {
                self.ui.add(
                    body,
                    "side_panel_label",
                    LayoutStyle::default(),
                    Label::new(format!("No {} available", t.title.to_lowercase())),
                );
            }
            self.side_bodies.push((t.id.clone(), body));
        }
        let selected = model.tabs.get(active).map(|t| t.id.clone());
        for (id, node) in &self.side_bodies {
            self.ui.set_hidden(*node, selected.as_ref() != Some(id));
        }
        // Keyboard focus never stays in a panel that is hidden or whose tab
        // went away: it goes to the editor or to the selected tab's body.
        if self.right_panel_focused() {
            let target = if model.visible {
                self.right_panel_focus_target()
                    .or_else(|| self.active_side_body())
            } else {
                None
            };
            self.ui.set_focus(Some(target.unwrap_or(self.n.embed)));
        }
    }

    /// True if `node` is the right panel or one of its descendants.
    fn in_right_panel(&self, node: Option<NodeId>) -> bool {
        std::iter::successors(node, |&n| self.ui.parent(n)).any(|n| n == self.n.right_panel)
    }

    /// True while the keyboard focus is inside the right panel.
    fn right_panel_focused(&self) -> bool {
        self.in_right_panel(self.ui.focused())
    }

    /// The body of the selected right panel tab.
    fn active_side_body(&self) -> Option<NodeId> {
        let model = &self.session.window().right_panel;
        let id = &model.tabs.get(model.active_index())?.id;
        self.side_bodies
            .iter()
            .find(|(i, _)| i == id)
            .map(|(_, n)| *n)
    }

    /// Moves the keyboard focus to the selected tab's body (shows the panel
    /// first when it is hidden).
    fn focus_right_panel(&mut self) {
        self.session.window_mut().right_panel.visible = true;
        self.sync_right_panel();
        if let Some(target) = self
            .right_panel_focus_target()
            .or_else(|| self.active_side_body())
        {
            self.ui.set_focus(Some(target));
        }
    }

    /// The `show_right_panel` command: shows tab `panel` (or just the panel
    /// when there is no `panel` argument), focusing it when `focus` is true.
    fn show_right_panel(&mut self, args: &Value) {
        let id = args.get("panel").and_then(Value::as_str);
        let shown = match id {
            Some(id) => self.session.window_mut().right_panel.show(id),
            None => {
                self.session.window_mut().right_panel.visible = true;
                true
            }
        };
        if !shown {
            self.set_message(format!("No right panel tab \"{}\"", id.unwrap_or_default()));
            return;
        }
        if args.get("focus").and_then(Value::as_bool).unwrap_or(false) {
            self.focus_right_panel();
        }
    }

    /// True over the right panel's divider (a little generous, so it is easy
    /// to grab). False while the panel is hidden.
    fn right_divider_at(&self, x: f32, y: f32) -> bool {
        self.vertical_divider_at(self.n.right_divider, x, y)
    }

    /// True over the sidebar's divider (a little generous, so it is easy to
    /// grab). False while the sidebar is hidden.
    fn sidebar_divider_at(&self, x: f32, y: f32) -> bool {
        self.vertical_divider_at(self.n.sidebar_divider, x, y)
    }

    /// True over the vertical divider `node` when it is shown.
    fn vertical_divider_at(&self, node: NodeId, x: f32, y: f32) -> bool {
        if self.ui.is_hidden(node) {
            return false;
        }
        let Some(r) = self.ui.rect(node) else {
            return false;
        };
        let tol = SPLITTER_GRAB * self.scale;
        x >= r.x - tol && x <= r.right() + tol && y >= r.y && y <= r.bottom()
    }

    /// Makes the sidebar's nodes match the window model: the divider is
    /// shown with the sidebar, and the sidebar takes the model's width.
    fn sync_sidebar(&mut self, shown: bool) {
        self.ui.set_hidden(self.n.sidebar_divider, !shown);
        let width = self.session.window().sidebar_width;
        if self.applied_sidebar_width != Some(width) {
            self.applied_sidebar_width = Some(width);
            if let Some(l) = self.ui.layout_mut(self.n.sidebar) {
                l.width = Length::Fixed(width);
            }
        }
    }

    /// Drags the sidebar's right edge to the window point `x`: the width is
    /// the distance to the window's left edge, clamped to the minimum and to
    /// half the window width.
    fn drag_sidebar(&mut self, x: f32) {
        let Some(r) = self.ui.rect(self.n.sidebar) else {
            return;
        };
        let window_w = self.size_px.0 as f32 / self.scale;
        let max = (window_w * 0.5).max(SIDEBAR_MIN);
        let width = ((x - r.x) / self.scale).clamp(SIDEBAR_MIN, max);
        if (self.session.window().sidebar_width - width).abs() > f32::EPSILON {
            self.session.window_mut().sidebar_width = width;
            self.frame = None;
            self.side_dirty = true;
        }
    }

    /// Drags the right panel's left edge to the window point `x`: the width
    /// is the distance to the window's right edge, clamped to the minimum and
    /// to half the window width.
    fn drag_right_panel(&mut self, x: f32) {
        let Some(r) = self.ui.rect(self.n.right_panel) else {
            return;
        };
        let window_w = self.size_px.0 as f32 / self.scale;
        let max = (window_w * 0.5).max(RIGHT_PANEL_MIN);
        let width = ((r.right() - x) / self.scale).clamp(RIGHT_PANEL_MIN, max);
        if (self.session.window().right_panel.width - width).abs() > f32::EPSILON {
            self.session.window_mut().right_panel.width = width;
            self.frame = None;
            self.side_dirty = true;
        }
    }

    /// The pointer moved to `(x, y)` (physical px).
    pub fn pointer_moved(&mut self, x: f32, y: f32) {
        self.ensure_layout();
        self.ed.mouse_pos = (x, y);
        self.html_popup_mouse_moved(x, y);
        self.update_hover_pending(x, y);
        let hot = self.splitter.or_else(|| self.splitter_at(x, y));
        self.update_divider_state(hot);
        let over = self.panel_divider_at(x, y);
        self.ui.set_attr(
            self.n.panel_divider,
            "hover",
            !self.panel_drag && over && hot.is_none(),
        );
        let over_sidebar = self.sidebar_divider_at(x, y);
        self.ui.set_attr(
            self.n.sidebar_divider,
            "hover",
            !self.sidebar_drag && over_sidebar,
        );
        let over_right = self.right_divider_at(x, y);
        self.ui.set_attr(
            self.n.right_divider,
            "hover",
            !self.right_drag && over_right,
        );
        if self.panel_drag {
            self.drag_panel_divider(y);
            return;
        }
        if self.sidebar_drag {
            self.drag_sidebar(x);
            return;
        }
        if self.right_drag {
            self.drag_right_panel(x);
            return;
        }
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
        if let Some(grab) = self.ed.scrollbar_grab {
            let (_, ly) = self.local((x, y));
            self.scrollbar_scroll(ly, grab);
        }
        if let Some(grab) = self.ed.hscrollbar_grab {
            let (lx, _) = self.local((x, y));
            self.hscrollbar_scroll(lx, grab);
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
    /// Whether `(x, y)` is over the editor's scroll bar.
    pub fn over_scrollbar(&self, x: f32, y: f32) -> bool {
        if !self.over_editor(x, y) {
            return false;
        }
        let (lx, ly) = self.local((x, y));
        let d = &self.session.doc;
        d.scrollbar_hit(lx, ly).is_some() || d.hscrollbar_hit(lx, ly).is_some()
    }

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
        self.ed.press_pos = (x, y);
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
        if button == MouseButton::Left && self.panel_divider_at(x, y) {
            self.panel_drag = true;
            self.ui.set_attr(self.n.panel_divider, "pressed", true);
            return;
        }
        if button == MouseButton::Left && self.sidebar_divider_at(x, y) {
            self.sidebar_drag = true;
            self.ui.set_attr(self.n.sidebar_divider, "pressed", true);
            return;
        }
        if button == MouseButton::Left && self.right_divider_at(x, y) {
            self.right_drag = true;
            self.ui.set_attr(self.n.right_divider, "pressed", true);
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
        let over_panel = self.over_panel(x, y);
        let over_popup = self.over_html_popup(x, y);
        self.ui.dispatch(&Event::PointerDown {
            pos,
            button,
            clicks,
            mods: mods_from(mods),
        });
        self.process_actions();
        if button == MouseButton::Left
            && let Some(node) = self.side_input_node_at(pos)
        {
            self.side_input_press(node, pos, mods_from(mods), u32::from(clicks));
        }
        if over_panel {
            // Clicking the panel focuses its view; the editor regains focus
            // on a click in its own area (and the find target with it).
            self.ui.set_focus(Some(self.n.panel_embed));
        } else if over_editor {
            self.session.set_find_target(None);
        }
        // A click in the right panel focuses the selected tab's body.
        if button == MouseButton::Left
            && self.in_right_panel(self.ui.hit_test(pos))
            && !self.right_panel_focused()
        {
            self.focus_right_panel();
        }
        if over_editor && button == MouseButton::Right {
            self.editor_context_menu(x, y);
            return;
        }
        if over_panel && button == MouseButton::Left {
            self.panel_mouse_down(mods_from(mods), u32::from(clicks));
        }
        if over_editor && button == MouseButton::Left {
            let (lx, ly) = self.local((x, y));
            self.ensure_frame();
            if let Some(grab) = self.session.doc.scrollbar_hit(lx, ly) {
                self.ed.scrollbar_grab = Some(grab);
                self.scrollbar_scroll(ly, grab);
            } else if let Some(grab) = self.session.doc.hscrollbar_hit(lx, ly) {
                self.ed.hscrollbar_grab = Some(grab);
                self.hscrollbar_scroll(lx, grab);
            } else if self.minimap_left().is_some_and(|l| lx >= l) {
                self.ed.minimap_drag = true;
                self.minimap_scroll(ly);
            } else if !self.fold_click(lx, ly) {
                self.editor_mouse_down(mods_from(mods), u32::from(clicks));
            }
        }
        // A click elsewhere hides the popup when a mouse flag asks for it.
        // (In the popup it may be a link's, which acts on release.)
        let flags = self.html_popup_flags();
        if !over_popup
            && flags
                & (crate::plugins::POPUP_HIDE_ON_MOUSE_MOVE
                    | crate::plugins::POPUP_HIDE_ON_MOUSE_MOVE_AWAY)
                != 0
        {
            self.hide_html_popup();
        }
        self.html_popup_selection_changed();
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
            self.panel_drag = false;
            self.ui.set_attr(self.n.panel_divider, "pressed", false);
            self.sidebar_drag = false;
            self.ui.set_attr(self.n.sidebar_divider, "pressed", false);
            self.right_drag = false;
            self.ui.set_attr(self.n.right_divider, "pressed", false);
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
        self.ed.drag_panel = false;
        self.ed.drag_side = None;
        self.ed.minimap_drag = false;
        let h = self.ed.hscrollbar_grab.take().is_some();
        if self.ed.scrollbar_grab.take().is_some() || h {
            // The fade starts when the drag ends.
            self.touch_scrollbars();
        }
        self.ed.autoscroll_last = None;
    }

    /// Wheel or trackpad scroll over `(x, y)`; positive `dy` scrolls towards
    /// the top of the content (winit's convention).
    pub fn scroll(&mut self, x: f32, y: f32, dx: f32, dy: f32) {
        self.ensure_layout();
        let pos = Point::new(x, y);
        let over_popup = self.over_html_popup(x, y);
        let handled = self.ui.dispatch(&Event::Scroll {
            pos,
            delta: Point::new(-dx, -dy),
        });
        self.process_actions();
        // A phantom box over a view lets the wheel through to the view under
        // it (a Markdown preview is one box as tall as the view).
        let under = self.embed_under_phantom(pos);
        if !handled && let Some(node) = self.side_input_node_at(pos) {
            self.scroll_side_input(node, dy);
        } else if !handled && (self.over_panel(x, y) || under == Some(self.n.panel_embed)) {
            self.scroll_panel(dx, dy);
        } else if !handled
            && (self.over_editor(x, y)
                || under.is_some_and(|n| self.groups.iter().any(|g| g.embed == n)))
        {
            // The group under the pointer scrolls, focused or not.
            let g = self
                .group_at_point(pos)
                .or_else(|| self.groups.iter().position(|g| Some(g.embed) == under))
                .unwrap_or(self.session.window().active_group);
            self.session.scroll_group(g, dx, dy);
            self.frame = None;
            self.side_dirty = true;
            if dx != 0.0 || dy != 0.0 {
                self.touch_scrollbars();
            }
        }
        let flags = self.html_popup_flags();
        if !over_popup
            && flags
                & (crate::plugins::POPUP_HIDE_ON_MOUSE_MOVE
                    | crate::plugins::POPUP_HIDE_ON_MOUSE_MOVE_AWAY)
                != 0
        {
            self.hide_html_popup();
        }
    }

    /// Wheel scroll over the output panel: scrolls the panel's document and
    /// stops following its caret unless the scroll reached the bottom.
    fn scroll_panel(&mut self, dx: f32, dy: f32) {
        let Some(doc) = self.shown_doc() else { return };
        let mut sc = self.session.scroll_of(doc);
        sc.0 -= dx;
        sc.1 -= dy;
        // Clamp like the frame build does, and follow only at the bottom.
        let (lh, h) = match self.panel_frame.as_ref() {
            Some(f) => (
                frame::line_height(&f.font, f.scale_factor),
                f.size_px.1 as f32,
            ),
            None => (self.line_height_px(), 1.0),
        };
        let lines = self
            .session
            .document(doc)
            .map_or(1, |d| {
                d.view()
                    .fold_index()
                    .visible_count(d.view().buffer().line_count())
            })
            .max(1);
        let ex = self
            .session
            .document(doc)
            .map_or(crate::phantoms::PhantomExtras::default(), |d| {
                d.last_phantom_extras().clone()
            });
        let max = frame::max_scroll_y(lines, lh, h, &ex);
        sc.1 = sc.1.clamp(0.0, max);
        sc.0 = sc.0.max(0.0);
        self.session.set_scroll_of(doc, sc);
        self.panel_tail = sc.1 >= max - 1.0;
        self.panel_follow = self.panel_tail;
        self.panel_dirty = true;
        if dx != 0.0 || dy != 0.0 {
            self.touch_panel_scrollbars();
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
        // The shown output panel's view is laid out in the panel embed.
        let (size_px, origin_px) =
            if self.shown_doc() == Some(doc) && self.panel_embed_rect().is_some() {
                let r = self.panel_embed_rect().unwrap();
                (
                    (r.w.round() as u32, r.h.round() as u32),
                    (r.x.round(), r.y.round()),
                )
            } else {
                (self.editor_size(), self.origin())
            };
        // Phantom heights are rendered at the text width, with the window's
        // measurer when it has one.
        let font = ses.font().clone();
        let width = d.text_area(size_px, self.scale).0 as f32;
        let mut measurer;
        let m: &mut dyn hl_ui::TextMeasure = match &self.text {
            Some(t) => {
                measurer = t.borrow_mut();
                &mut *measurer
            }
            None => &mut hl_ui::MonoMeasure,
        };
        let extras = d.phantom_extras_ref(width, &font, self.scale, m);
        Some(crate::plugins::geom::ViewGeom {
            font,
            scale: self.scale,
            scroll_px: ses.scroll_of(doc),
            size_px,
            origin_px,
            gutter: d.show_gutter(),
            fold_buttons: d.fold_buttons(),
            extras,
        })
    }

    /// Sets document `doc`'s scroll (physical px), stops caret following and
    /// drops the built frame.
    pub fn set_view_scroll(&mut self, doc: DocId, scroll: (f32, f32)) {
        self.session.set_scroll_of(doc, scroll);
        self.follow = false;
        self.frame = None;
        self.side_dirty = true;
        if self.shown_doc() == Some(doc) {
            self.panel_dirty = true;
        }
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
        let view_has_folds = self.session.doc.view().has_display_pieces();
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

    /// Scroll the editor so the scroll bar's thumb, grabbed `grab` below its
    /// top, is at editor-local `y`.
    fn scrollbar_scroll(&mut self, y: f32, grab: f32) {
        self.touch_scrollbars();
        self.ensure_frame();
        let lh = self.line_height_px();
        if let Some(top) = self.session.doc.scrollbar_target(y, grab) {
            let s = &mut self.session;
            s.doc.scroll_to_visible(top, lh, &mut s.scroll);
            self.frame = None;
        }
    }

    /// Scroll the editor sideways so the horizontal scroll bar's thumb,
    /// grabbed `grab` right of its left edge, is at editor-local `x`.
    fn hscrollbar_scroll(&mut self, x: f32, grab: f32) {
        self.touch_scrollbars();
        self.ensure_frame();
        if let Some(sx) = self.session.doc.hscrollbar_target(x, grab) {
            self.session.scroll.0 = sx;
            self.frame = None;
        }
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
        let view = self.session.doc.view();
        let seps = view.settings().word_separators.clone();
        let existing: Vec<Region> = view.selection().iter().collect();
        let drag = Drag::for_press(
            view.buffer(),
            &seps,
            count,
            mods.primary(),
            mods.shift,
            existing,
            p,
        );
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
        if self.ed.drag_panel {
            self.panel_mouse_drag();
            return;
        }
        if let Some(node) = self.ed.drag_side {
            self.side_input_drag(node);
            return;
        }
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

    // ---- input: output panel mouse -------------------------------------------------

    /// Buffer position under a panel-local point.
    fn panel_point_at(&mut self, x: f32, y: f32) -> Option<usize> {
        self.ensure_frame();
        let frame = self.panel_frame.as_ref()?;
        let m = self.metrics.as_ref()?;
        let doc = self.shown_doc()?;
        let y = y.clamp(0.0, frame.size_px.1 as f32 - 1.0);
        let d = self.session.document(doc)?;
        let buf = d.view().buffer();
        let view_has_folds = d.view().has_display_pieces();
        let hit = m.borrow_mut().hit_test(frame, x, y);
        Some(match hit {
            Some((i, col)) => {
                let line = frame.lines[i].number;
                if view_has_folds {
                    d.view().display_line(line).pos_of(col)
                } else {
                    buf.line_region(line).a + col
                }
            }
            None => buf.len(),
        })
    }

    /// A click at panel-local `(x, y)`: sets the panel's selection (word /
    /// line on repeated clicks, additive with primary, extending with
    /// shift); a double click opens the result on that line, if any.
    fn panel_mouse_down(&mut self, mods: Mods, count: u32) {
        let (x, y) = self.panel_local(self.ed.mouse_pos);
        let Some(p) = self.panel_point_at(x, y) else {
            return;
        };
        let Some(doc) = self.shown_doc() else { return };
        let (drag, regions, line) = {
            let Some(d) = self.session.document(doc) else {
                return;
            };
            let v = d.view();
            let buf = v.buffer();
            let seps = v.settings().word_separators.clone();
            let existing: Vec<Region> = v.selection().iter().collect();
            let drag = Drag::for_press(buf, &seps, count, mods.primary(), mods.shift, existing, p);
            let regions = drag.regions_at(buf, &seps, p);
            (drag, regions, buf.line_of(p))
        };
        self.ed.drag = Some(drag);
        self.ed.drag_panel = true;
        if let Some(d) = self.session.document_mut(doc) {
            d.view_mut().set_selection(Selection::from_regions(regions));
        }
        self.panel_dirty = true;
        if count >= 2 {
            // A double click opens the result on that line, if any.
            self.session.open_result_at_line(line);
            self.drain_session();
        }
    }

    /// Extends the panel's drag selection to the pointer.
    fn panel_mouse_drag(&mut self) {
        let Some(drag) = self.ed.drag.clone() else {
            return;
        };
        let Some(doc) = self.shown_doc() else { return };
        let (x, y) = self.panel_local(self.ed.mouse_pos);
        let w = self.panel_embed_rect().map_or(0.0, |r| r.w);
        let x = x.clamp(0.0, (w - 1.0).max(0.0));
        let Some(p) = self.panel_point_at(x, y) else {
            return;
        };
        let Some(d) = self.session.document_mut(doc) else {
            return;
        };
        let view = d.view();
        let regions = drag.regions_at(view.buffer(), &view.settings().word_separators, p);
        if regions != view.selection().iter().collect::<Vec<_>>() {
            d.view_mut().set_selection(Selection::from_regions(regions));
            self.panel_dirty = true;
        }
    }

    /// `(dx, dy)`: how far the pointer is outside the text area being
    /// drag-selected in (the output panel's, for a drag that started there).
    fn pointer_overshoot(&mut self) -> (f32, f32) {
        if self.ed.drag_panel {
            let Some(r) = self.panel_embed_rect() else {
                return (0.0, 0.0);
            };
            let (x, y) = self.panel_local(self.ed.mouse_pos);
            return (overshoot(x, 0.0, r.w), overshoot(y, 0.0, r.h));
        }
        if let Some(node) = self.ed.drag_side {
            let Some(r) = self.ui.rect(node) else {
                return (0.0, 0.0);
            };
            let x = self.ed.mouse_pos.0 - r.x;
            let y = self.ed.mouse_pos.1 - r.y;
            return (overshoot(x, 0.0, r.w), overshoot(y, 0.0, r.h));
        }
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
        if self.ed.drag_panel {
            // The panel scrolls, not the editor above it.
            self.scroll_panel(-sx, -sy);
            self.panel_mouse_drag();
            return;
        }
        if let Some(node) = self.ed.drag_side {
            self.scroll_side_input(node, -sy);
            self.side_input_drag(node);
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
        let y = frame.row_tops()[l] - frame.scroll_px.1;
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
        // Escape hides a visible plugin popup (and is consumed by it).
        if press.key == Key::Escape
            && press.mods == Modifiers::NONE
            && self.session.doc.plugin_popup().is_some()
        {
            self.hide_html_popup();
            return true;
        }
        // A typed character hides the popup when HIDE_ON_CHARACTER_EVENT.
        let hide_on_char = text.is_some()
            && self.html_popup_flags() & crate::plugins::POPUP_HIDE_ON_CHARACTER_EVENT != 0;
        self.ensure_layout();
        self.update_layout_env();
        let in_right_panel = self.right_panel_focused();
        self.session.set_right_panel_focus(in_right_panel);
        let input_doc = self.side_input_focus_doc();
        self.session.set_side_panel_input_focus(input_doc.is_some());
        let in_outline_filter = self
            .outline_tab
            .nodes
            .is_some_and(|n| self.ui.focused() == Some(n.filter));
        if in_outline_filter && press.key == Key::Escape && press.mods == Modifiers::NONE {
            // The first Escape clears the filter, the next one leaves it.
            if !self.outline_clear_filter() {
                self.ui.set_focus(Some(self.n.embed));
            }
            return true;
        }
        if in_right_panel && press.key == Key::Escape && press.mods == Modifiers::NONE {
            self.ui.set_focus(Some(self.n.embed));
            return true;
        }
        // A plugin's chat input takes the keys (its document, as the output
        // panel does); a plugin page scrolls with them.
        if let Some(doc) = input_doc {
            let outcome = self.session.handle_press_in(doc, press);
            if outcome == crate::session::KeyOutcome::Unbound
                && let Some(t) = text.and_then(|t| {
                    crate::keymap::insertable_text(self.session.platform(), press.mods, t)
                })
            {
                let args = json!({ "characters": t });
                self.session.run_command_in(doc, "insert", &args);
                if let Some(tok) = self.side_input_trigger(doc, t) {
                    self.queue_plugin_callback(tok, json!([t]));
                }
            }
            self.drain_session();
            self.process_actions();
            return true;
        }
        if self.side_page_key(&press) {
            return true;
        }
        if self.panel_focused() {
            // Keys go to the shown output panel's view; Escape hides the
            // panel and returns the focus to the editor, as Sublime does.
            if press.key == Key::Escape && press.mods == Modifiers::NONE {
                self.hide_panel();
                return true;
            }
            let target = self.shown_doc().unwrap_or(self.session.active_id());
            let outcome = self.session.handle_press_in(target, press);
            self.drain_session();
            self.process_actions();
            return !matches!(outcome, crate::session::KeyOutcome::Unbound);
        }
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
        if self.editor_focused() && self.html_sheet_key(&press) {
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
        let handled = match outcome {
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
                    true
                } else {
                    false
                }
            }
        };
        // Hide rules that depend on the edit having landed: a typed
        // character (HIDE_ON_CHARACTER_EVENT) or a selection change.
        if hide_on_char {
            self.hide_html_popup();
        }
        self.html_popup_selection_changed();
        handled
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

/// How long the scroll bars stay fully shown after use (the sidebar's
/// bars use the same timing).
const SCROLLBAR_HOLD: Duration = hl_ui::scrollbar::HOLD;
/// How long they take to fade out.
const SCROLLBAR_FADE: Duration = hl_ui::scrollbar::FADE;
/// Redraw interval while fading.
const FADE_STEP: Duration = hl_ui::scrollbar::FADE_STEP;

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
    pub(super) struct Fake;
    impl Metrics for Fake {
        fn x_for_col(&mut self, f: &TextViewFrame, l: &FrameLine, col: usize) -> f32 {
            40.0 + col.min(l.text.chars().count()) as f32 * 8.0 - f.scroll_px.0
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

    /// Adds a right panel tab with a placeholder title.
    fn add_right_tab(f: &mut Fx, id: &str) {
        f.s.session
            .window_mut()
            .right_panel
            .tabs
            .push(crate::window::PanelTab {
                id: id.into(),
                title: id.into(),
                kind: crate::window::PanelKind::Chat,
                source: PanelSource::Builtin,
                tokens: Default::default(),
            });
    }

    #[test]
    fn right_panel_is_hidden_by_default_and_toggles_on_the_right() {
        let mut f = fx(FILES, true);
        f.s.paint();
        assert!(f.s.ui.is_hidden(f.s.n.right_panel));
        assert!(f.s.ui.is_hidden(f.s.n.right_divider));
        let before = f.s.editor_rect().unwrap();
        f.run("toggle_right_panel", Value::Null);
        f.s.paint();
        let panel = f.s.ui.rect(f.s.n.right_panel).unwrap();
        assert!(!f.s.ui.is_hidden(f.s.n.right_panel));
        assert_eq!(panel.w, RIGHT_PANEL_WIDTH);
        assert!((panel.right() - 1000.0).abs() < 1.0, "at the right edge");
        // The editor column gives the width up; the embed stays left of it.
        let after = f.s.editor_rect().unwrap();
        assert!(after.w < before.w - RIGHT_PANEL_WIDTH + 1.0, "{after:?}");
        assert!(after.right() <= panel.x, "{after:?} {panel:?}");
        f.run("toggle_right_panel", Value::Null);
        f.s.paint();
        assert!(f.s.ui.is_hidden(f.s.n.right_panel));
        assert!((f.s.editor_rect().unwrap().w - before.w).abs() < 1.0);
    }

    #[test]
    fn right_panel_splitter_drag_resizes_within_limits() {
        let mut f = fx(FILES, true);
        f.run("show_right_panel", json!({"panel": "outline"}));
        f.s.paint();
        let div = f.s.ui.rect(f.s.n.right_divider).unwrap();
        let y = div.y + div.h / 2.0;
        assert_eq!(f.s.splitter_cursor(div.x, y), Some(true));
        assert_eq!(f.s.splitter_cursor(div.x - 100.0, y), None);
        f.s.pointer_down(div.x, y, MouseButton::Left, Modifiers::NONE);
        f.s.pointer_moved(700.0, y);
        f.s.pointer_up(700.0, y, MouseButton::Left, Modifiers::NONE);
        f.s.paint();
        assert_eq!(f.s.session.window().right_panel.width, 300.0);
        assert_eq!(f.s.ui.rect(f.s.n.right_panel).unwrap().w, 300.0);
        // Clamped to half the window ...
        f.s.pointer_down(
            f.s.ui.rect(f.s.n.right_divider).unwrap().x,
            y,
            MouseButton::Left,
            Modifiers::NONE,
        );
        f.s.pointer_moved(0.0, y);
        f.s.pointer_up(0.0, y, MouseButton::Left, Modifiers::NONE);
        assert_eq!(f.s.session.window().right_panel.width, 500.0);
        // ... and to the minimum.
        f.s.pointer_down(
            f.s.ui.rect(f.s.n.right_divider).unwrap().x,
            y,
            MouseButton::Left,
            Modifiers::NONE,
        );
        f.s.pointer_moved(990.0, y);
        f.s.pointer_up(990.0, y, MouseButton::Left, Modifiers::NONE);
        assert_eq!(f.s.session.window().right_panel.width, 150.0);
        assert!(
            f.s.session.window().active_group == 0,
            "a drag does not click"
        );
    }

    #[test]
    fn sidebar_splitter_drag_resizes_within_limits() {
        let mut f = fx(FILES, true);
        f.s.paint();
        assert_eq!(f.s.session.window().sidebar_width, SIDEBAR_WIDTH);
        assert!(!f.s.ui.is_hidden(f.s.n.sidebar_divider));
        let div = f.s.ui.rect(f.s.n.sidebar_divider).unwrap();
        let y = div.y + div.h / 2.0;
        assert!((div.x - SIDEBAR_WIDTH).abs() < 1.0, "{div:?}");
        assert_eq!(f.s.splitter_cursor(div.x, y), Some(true));
        assert_eq!(f.s.splitter_cursor(div.x + 100.0, y), None);
        // A drag to 400 px sets the width to the pointer's distance from the
        // sidebar's left edge, and the editor column moves right with it.
        f.s.pointer_down(div.x, y, MouseButton::Left, Modifiers::NONE);
        f.s.pointer_moved(400.0, y);
        f.s.pointer_up(400.0, y, MouseButton::Left, Modifiers::NONE);
        f.s.paint();
        assert_eq!(f.s.session.window().sidebar_width, 400.0);
        assert_eq!(f.s.ui.rect(f.s.n.sidebar).unwrap().w, 400.0);
        let div = f.s.ui.rect(f.s.n.sidebar_divider).unwrap();
        assert!((div.x - 400.0).abs() < 1.0, "{div:?}");
        assert!(f.s.editor_rect().unwrap().x >= 400.0 - 1.0);
        // Clamped to half the window ...
        f.s.pointer_down(div.x, y, MouseButton::Left, Modifiers::NONE);
        f.s.pointer_moved(990.0, y);
        f.s.pointer_up(990.0, y, MouseButton::Left, Modifiers::NONE);
        assert_eq!(f.s.session.window().sidebar_width, 500.0);
        // ... and to the minimum.
        let div = f.s.ui.rect(f.s.n.sidebar_divider).unwrap();
        f.s.pointer_down(div.x, y, MouseButton::Left, Modifiers::NONE);
        f.s.pointer_moved(0.0, y);
        f.s.pointer_up(0.0, y, MouseButton::Left, Modifiers::NONE);
        assert_eq!(f.s.session.window().sidebar_width, SIDEBAR_MIN);
        // Hidden with the sidebar: no divider to grab.
        f.run("toggle_side_bar", Value::Null);
        f.s.paint();
        assert!(f.s.ui.is_hidden(f.s.n.sidebar_divider));
        assert_eq!(f.s.splitter_cursor(SIDEBAR_MIN, y), None);
    }

    #[test]
    fn right_panel_commands_select_and_focus_tabs() {
        let mut f = fx(FILES, true);
        add_right_tab(&mut f, "agent");
        f.s.paint();
        // An unknown tab changes nothing and says so.
        f.run("show_right_panel", json!({"panel": "nope", "focus": true}));
        assert!(!f.s.session.window().right_panel.visible);
        assert!(f.s.status_message().is_some_and(|m| m.contains("nope")));
        // Show the agent tab and focus it: the keyboard is in the panel.
        f.run("show_right_panel", json!({"panel": "agent", "focus": true}));
        f.s.paint();
        assert_eq!(
            f.s.session.window().right_panel.active.as_deref(),
            Some("agent")
        );
        assert!(f.s.right_panel_focused());
        assert!(!f.s.ui.is_hidden(f.s.side_bodies[1].1));
        assert!(f.s.ui.is_hidden(f.s.side_bodies[0].1), "one body shown");
        // Wrapping tab steps; the tab strip's own selection follows.
        f.run("next_right_panel_tab", Value::Null);
        f.s.paint();
        assert_eq!(
            f.s.session.window().right_panel.active.as_deref(),
            Some("outline")
        );
        assert!(f.s.ui.is_hidden(f.s.side_bodies[1].1));
        assert_eq!(
            f.s.ui.widget::<TabBar>(f.s.n.side_tabs).unwrap().selected(),
            Some(0)
        );
        // The strip's select action picks a tab (and nothing in the editor).
        let doc_tab = f.s.session.active_id();
        f.s.handle_action(Action {
            source: f.s.n.side_tabs,
            command: "select_tab".into(),
            args: json!({"id": 1}),
        });
        assert_eq!(
            f.s.session.window().right_panel.active.as_deref(),
            Some("agent")
        );
        assert_eq!(f.s.session.active_id(), doc_tab);
        f.run("prev_right_panel_tab", Value::Null);
        assert_eq!(
            f.s.session.window().right_panel.active.as_deref(),
            Some("outline")
        );
        // Escape in the panel returns the focus to the editor.
        f.run("focus_right_panel", Value::Null);
        assert!(f.s.right_panel_focused());
        f.key("escape");
        assert!(!f.s.right_panel_focused());
        assert!(f.s.editor_focused());
        // Hiding the panel also moves the focus back to the editor.
        f.run("focus_right_panel", Value::Null);
        f.run("toggle_right_panel", Value::Null);
        f.s.paint();
        assert!(!f.s.right_panel_focused());
        assert!(f.s.editor_focused());
    }

    const PY: &str = "class Parser:\n    def parse(self):\n        pass\n\ndef main():\n    pass\n";

    /// Ticks until `done` holds (the worker computes the outline).
    fn settle_outline(f: &mut Fx, done: impl Fn(&Fx) -> bool) {
        let end = Instant::now() + Duration::from_secs(60);
        while !done(f) && Instant::now() < end {
            f.s.tick(Instant::now());
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(done(f), "outline settled");
    }

    fn outline_tree(f: &Fx) -> &TreeView {
        let n = f.s.outline_tab.nodes.expect("outline body");
        f.s.ui.widget::<TreeView>(n.tree).expect("tree")
    }

    /// The visible rows as `(label, depth)`.
    fn outline_rows(f: &Fx) -> Vec<(String, usize)> {
        let t = outline_tree(f);
        t.visible_rows()
            .iter()
            .map(|&(id, d)| (t.node(id).unwrap().entry.label.clone(), d))
            .collect()
    }

    fn outline_id(f: &Fx, label: &str) -> u64 {
        let t = outline_tree(f);
        t.visible_rows()
            .iter()
            .map(|&(id, _)| id)
            .find(|&id| t.node(id).unwrap().entry.label == label)
            .unwrap_or_else(|| panic!("no row {label}"))
    }

    /// A Python file with the outline panel shown on its Outline tab.
    fn outline_fx(src: &str) -> Fx {
        let mut f = fx(&[("m.py", src)], false);
        f.run("show_right_panel", json!({"panel": "outline"}));
        f.s.paint();
        f
    }

    #[test]
    fn outline_shows_nested_nodes_and_kinds() {
        let mut f = outline_fx(PY);
        settle_outline(&mut f, |f| outline_rows(f).len() == 3);
        assert_eq!(
            outline_rows(&f),
            [("Parser", 0), ("parse", 1), ("main", 0)].map(|(l, d)| (l.to_string(), d))
        );
        let t = outline_tree(&f);
        let class = t.node(outline_id(&f, "Parser")).unwrap();
        assert!(class.entry.has_attr("kind_class"));
        assert_eq!(
            class.entry.icon_class.as_deref(),
            Some("icon_outline_class")
        );
        assert!(
            t.is_expanded(outline_id(&f, "Parser")),
            "folders start expanded"
        );
        assert!(
            outline_tree(&f)
                .node(outline_id(&f, "parse"))
                .unwrap()
                .entry
                .has_attr("kind_function")
        );
    }

    #[test]
    fn outline_says_so_without_symbols() {
        let mut f = fx(FILES, false); // a.txt: no syntax symbols
        f.run("show_right_panel", json!({"panel": "outline"}));
        f.s.paint();
        let empty = f.s.outline_tab.nodes.unwrap().empty;
        settle_outline(&mut f, |f| {
            !f.s.ui.is_hidden(f.s.outline_tab.nodes.unwrap().empty)
        });
        assert!(!f.s.ui.is_hidden(empty));
        assert!(f.s.ui.is_hidden(f.s.outline_tab.nodes.unwrap().tree));
    }

    #[test]
    fn outline_click_selects_the_symbol_and_keeps_focus() {
        let mut f = outline_fx(PY);
        settle_outline(&mut f, |f| outline_rows(f).len() == 3);
        let tree = f.s.outline_tab.nodes.unwrap().tree;
        f.s.ui.set_focus(Some(tree));
        let id = outline_id(&f, "parse");
        // A single click: open_file with transient, as the tree emits it.
        f.s.handle_action(Action {
            source: tree,
            command: "open_file".into(),
            args: json!({"id": id, "transient": true}),
        });
        f.s.process_actions();
        let region = f.s.outline_region(id).unwrap();
        let sel = f.s.session.doc.view().selection().last().unwrap();
        assert_eq!((sel.a, sel.b), (region.start, region.end));
        assert_eq!(
            f.s.ui.focused(),
            Some(tree),
            "a single click keeps the focus"
        );
        // Arrow-key selection in the tree selects the symbol too.
        let main_id = outline_id(&f, "main");
        f.s.ui
            .widget_mut::<TreeView>(tree)
            .unwrap()
            .select(Some(main_id));
        f.s.process_actions();
        let main = f.s.outline_region(outline_id(&f, "main")).unwrap();
        let sel = f.s.session.doc.view().selection().last().unwrap();
        assert_eq!(sel.a, main.start);
        // Double click (or Enter): the editor gets the focus.
        f.s.handle_action(Action {
            source: tree,
            command: "open_file".into(),
            args: json!({"id": id}),
        });
        assert_eq!(f.s.ui.focused(), Some(f.s.n.embed));
    }

    #[test]
    fn outline_follow_caret_selects_the_deepest_symbol_without_focus() {
        let mut f = outline_fx(PY);
        settle_outline(&mut f, |f| outline_rows(f).len() == 3);
        f.s.ui.set_focus(Some(f.s.n.embed));
        // Line 2 ("        pass") is inside parse.
        f.s.session.goto_row_col(2, 10);
        f.s.tick(Instant::now());
        let t = outline_tree(&f);
        assert_eq!(t.selected(), Some(outline_id(&f, "parse")));
        assert_eq!(
            f.s.ui.focused(),
            Some(f.s.n.embed),
            "follow keeps the focus"
        );
        f.s.session.goto_row_col(4, 6);
        f.s.tick(Instant::now());
        assert_eq!(outline_tree(&f).selected(), Some(outline_id(&f, "main")));
    }

    #[test]
    fn outline_follow_caret_can_be_turned_off() {
        let mut f = outline_fx(PY);
        settle_outline(&mut f, |f| outline_rows(f).len() == 3);
        assert!(
            f.s.session
                .doc
                .settings()
                .unwrap()
                .get_bool("outline_follow_caret", true)
        );
        f.run("toggle_setting", json!({"setting": "outline_follow_caret"}));
        assert!(
            !f.s.session
                .doc
                .settings()
                .unwrap()
                .get_bool("outline_follow_caret", true)
        );
        f.s.session.goto_row_col(2, 10);
        f.s.tick(Instant::now());
        assert_eq!(outline_tree(&f).selected(), None);
    }

    #[test]
    fn outline_filter_narrows_and_escape_clears_then_leaves() {
        let mut f = outline_fx(PY);
        settle_outline(&mut f, |f| outline_rows(f).len() == 3);
        let filter = f.s.outline_tab.nodes.unwrap().filter;
        f.s.ui.set_focus(Some(filter));
        f.typ("pars");
        assert_eq!(
            outline_rows(&f),
            [("Parser", 0), ("parse", 1)].map(|(l, d)| (l.to_string(), d))
        );
        f.key("Escape");
        assert_eq!(outline_rows(&f).len(), 3, "first Escape clears the filter");
        assert_eq!(f.s.ui.focused(), Some(filter));
        f.key("Escape");
        assert_eq!(f.s.ui.focused(), Some(f.s.n.embed), "second Escape leaves");
    }

    #[test]
    fn outline_sort_by_name_and_back() {
        let mut f = outline_fx("def zeta():\n    pass\n\ndef alpha():\n    pass\n");
        settle_outline(&mut f, |f| outline_rows(f).len() == 2);
        assert_eq!(outline_rows(&f)[0].0, "zeta");
        f.run("outline_sort", json!({"by": "name"}));
        assert_eq!(outline_rows(&f)[0].0, "alpha");
        f.run("outline_sort", json!({"by": "position"}));
        assert_eq!(outline_rows(&f)[0].0, "zeta");
    }

    #[test]
    fn outline_refreshes_after_a_debounced_edit() {
        let mut f = outline_fx(PY);
        settle_outline(&mut f, |f| outline_rows(f).len() == 3);
        f.run("insert", json!({"characters": "def added():\n    pass\n"}));
        let t0 = Instant::now();
        f.s.tick(t0); // notices the edit: due 300 ms later
        f.s.tick(t0 + Duration::from_millis(100));
        assert_eq!(
            outline_rows(&f).len(),
            3,
            "not yet: the edit is still fresh"
        );
        f.s.tick(t0 + Duration::from_millis(400));
        settle_outline(&mut f, |f| outline_rows(f).len() == 4);
        assert!(
            outline_rows(&f)
                .iter()
                .any(|(l, d)| l == "added" && *d == 0)
        );
    }

    #[test]
    fn outline_collapsed_folders_survive_a_refresh() {
        let mut f = outline_fx(PY);
        settle_outline(&mut f, |f| outline_rows(f).len() == 3);
        let parser = outline_id(&f, "Parser");
        let tree = f.s.outline_tab.nodes.unwrap().tree;
        f.s.ui
            .widget_mut::<TreeView>(tree)
            .unwrap()
            .collapse(parser);
        assert_eq!(outline_rows(&f).len(), 2);
        // A new symbol at the end changes the outline's shape (so the tree is
        // rebuilt) but no earlier row's index path.
        f.s.session.goto_row_col(99, 0);
        f.run("insert", json!({"characters": "def added():\n    pass\n"}));
        let t0 = Instant::now();
        f.s.tick(t0);
        f.s.tick(t0 + Duration::from_millis(400));
        settle_outline(&mut f, |f| outline_rows(f).len() == 3);
        assert!(!outline_tree(&f).is_expanded(parser), "still collapsed");
        assert_eq!(
            outline_rows(&f),
            [("Parser", 0), ("main", 0), ("added", 0)].map(|(l, d)| (l.to_string(), d))
        );
        f.run("outline_expand_all", Value::Null);
        assert_eq!(outline_rows(&f).len(), 4);
        f.run("outline_collapse_all", Value::Null);
        assert_eq!(outline_rows(&f).len(), 3);
    }

    #[test]
    fn right_panel_is_hidden_by_distraction_free_and_restored() {
        let mut f = fx(FILES, true);
        f.run("show_right_panel", json!({"panel": "outline"}));
        f.s.paint();
        assert!(!f.s.ui.is_hidden(f.s.n.right_panel));
        f.run("toggle_distraction_free", Value::Null);
        f.s.paint();
        assert!(f.s.ui.is_hidden(f.s.n.right_panel));
        assert!(f.s.ui.is_hidden(f.s.n.right_divider));
        f.run("toggle_distraction_free", Value::Null);
        f.s.paint();
        assert!(!f.s.ui.is_hidden(f.s.n.right_panel));
        assert!(f.s.session.window().right_panel.visible);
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
    fn a_plugin_quick_panel_near_the_pointer_opens_where_the_mouse_went_down() {
        let mut f = fx(FILES, true);
        let rect = |f: &mut Fx| {
            f.s.ensure_layout();
            let panel = f.s.overlay.as_ref().unwrap().panel;
            f.s.ui.rect(panel).unwrap()
        };
        f.s.ed.press_pos = (300.0, 120.0);
        f.s.open_plugin_quick_panel(plugin_items(), -1, "pick", 51, None, PanelPlace::Pointer);
        let r = rect(&mut f);
        assert_eq!((r.x, r.y), (300.0, 120.0));
        // Near the window's right and bottom edges it moves in to fit.
        f.key("escape");
        f.s.ed.press_pos = (990.0, 690.0);
        f.s.open_plugin_quick_panel(plugin_items(), -1, "pick", 52, None, PanelPlace::Pointer);
        let r = rect(&mut f);
        assert!(r.x + r.w <= 1000.0 && r.y + r.h <= 700.0, "{r:?}");
        assert!(r.x < 990.0 && r.y < 690.0, "{r:?}");
        // Without near_pointer it stays at the top centre.
        f.key("escape");
        f.s.open_plugin_quick_panel(plugin_items(), -1, "pick", 53, None, PanelPlace::Top);
        let r = rect(&mut f);
        assert!((r.x + r.w / 2.0 - 500.0).abs() < 1.0, "{r:?}");
    }

    #[test]
    fn plugin_quick_panel_highlight_select_and_cancel() {
        let mut f = fx(FILES, true);
        f.s.open_plugin_quick_panel(plugin_items(), 1, "pick one", 11, Some(12), PanelPlace::Top);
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
        f.s.open_plugin_quick_panel(plugin_items(), -1, "pick", 21, None, PanelPlace::Top);
        f.key("escape");
        assert!(!f.s.overlay_visible());
        assert_eq!(f.s.take_plugin_callbacks(), vec![(21, json!([-1]))]);
        // Opening a new panel cancels the open one (its token fires -1).
        f.s.open_plugin_quick_panel(plugin_items(), -1, "pick", 31, None, PanelPlace::Top);
        f.s.open_plugin_quick_panel(plugin_items(), -1, "pick", 32, None, PanelPlace::Top);
        assert_eq!(f.s.take_plugin_callbacks(), vec![(31, json!([-1]))]);
        f.key("escape");
        assert_eq!(f.s.take_plugin_callbacks(), vec![(32, json!([-1]))]);
        // A native overlay cancels a plugin panel the same way.
        f.s.open_plugin_quick_panel(plugin_items(), -1, "pick", 41, None, PanelPlace::Top);
        f.run("show_overlay", json!({"overlay": "command_palette"}));
        assert!(f.s.overlay_visible());
        assert_eq!(f.s.take_plugin_callbacks(), vec![(41, json!([-1]))]);
    }

    /// A one-window `Workspace` over the test shell, for a real plugin host.
    struct OneWs<'a>(&'a mut Shell);

    impl crate::plugins::Workspace for OneWs<'_> {
        fn window_keys(&self) -> Vec<u64> {
            vec![self.0.session.key()]
        }
        fn session(&mut self, key: u64) -> Option<&mut Session> {
            if key == self.0.session.key() {
                Some(&mut self.0.session)
            } else {
                None
            }
        }
        fn session_ref(&self, key: u64) -> Option<&Session> {
            if key == self.0.session.key() {
                Some(&self.0.session)
            } else {
                None
            }
        }
        fn run_command(&mut self, _key: u64, name: &str, args: &Value) {
            self.0.run_command(name, args);
        }
        fn shell(&mut self, _key: u64) -> Option<&mut Shell> {
            Some(self.0)
        }
    }

    #[test]
    fn input_flow_records_and_pops_arguments() {
        let mut flow = InputFlow {
            command: "c".into(),
            args: json!({"a": 1}),
            steps: Vec::new(),
            last_query: String::new(),
        };
        flow.steps.push(InputStep {
            id: 1,
            arg: "x".into(),
            kind: InputKind::List,
            placeholder: String::new(),
            initial_text: String::new(),
            initial_selection: Vec::new(),
            breadcrumb: String::new(),
            items: Vec::new(),
            selected: -1,
            confirmed: false,
        });
        flow.confirm_current(json!(2));
        assert_eq!(flow.args, json!({"a": 1, "x": 2}));
        assert!(flow.steps[0].confirmed);
        let popped = flow.pop_step().unwrap();
        assert_eq!(popped.arg, "x");
        assert_eq!(flow.args, json!({"a": 1}));
        assert!(flow.steps.is_empty());
        assert!(flow.pop_step().is_none());
    }

    /// A plugin with a `ListInputHandler` chained into a `TextInputHandler`,
    /// exposed in the palette by an args-less `.sublime-commands` entry.
    const PICKER_PLUGIN: &str = r#"
import sublime, sublime_plugin

class PickThingCommand(sublime_plugin.WindowCommand):
    def input(self, args):
        return StageInputHandler()

    def input_description(self):
        return "Pick a stage"

    def run(self, stage=None, note_text=None):
        sublime.set_clipboard("ran:%s:%s" % (stage, note_text))

class StageInputHandler(sublime_plugin.ListInputHandler):
    def placeholder(self):
        return "Stage"

    def list_items(self):
        return [("One", 1), ("Two", 2), "plain"]

    def preview(self, item):
        return "chose %r" % (item,)

    def validate(self, item):
        return item != 2

    def next_input(self, args):
        return NoteTextInputHandler()

class NoteTextInputHandler(sublime_plugin.TextInputHandler):
    def placeholder(self):
        return "Note"

    def description(self, text):
        return "Note: %s" % (text,)

    def preview(self, text):
        return sublime.Html("<b>%d</b> chars" % len(text))

    def validate(self, text):
        return len(text) > 0

    def next_input(self, args):
        return None
"#;

    /// The real Python host: the palette switches into input mode for a
    /// plugin command with an `input()` handler, walks the
    /// ListInputHandler -> TextInputHandler chain (validate, preview,
    /// breadcrumb, Escape-back) and runs the command with the collected args.
    #[test]
    fn real_host_palette_input_handler_chain_list_then_text() {
        let has_python = std::process::Command::new("python3")
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success());
        if !has_python {
            eprintln!("python3 not found; skipping");
            return;
        }
        // The package files must exist before the session scans Packages.
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("proj");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        for (n, c) in FILES {
            std::fs::write(root.join(n), c).unwrap();
        }
        let data = t.path().join("data");
        let pkg = data.join("Packages").join("Picker");
        std::fs::create_dir_all(&pkg).unwrap();
        std::fs::write(pkg.join("picker.py"), PICKER_PLUGIN).unwrap();
        std::fs::write(
            pkg.join("Picker.sublime-commands"),
            r#"[{"caption": "Pick thing", "command": "pick_thing"}]"#,
        )
        .unwrap();
        let session = Session::with_args(
            DataDirs::at(data.clone()),
            &[root.join("a.txt"), root.join("b.txt")],
            std::slice::from_ref(&root),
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
            .run_command("select_by_index", &json!({ "index": 0 }));
        s.ensure_layout();
        let mut f = Fx { t, s };
        let dirs = f.s.session.dirs().clone();
        let host: crate::plugins::HostRef = Rc::new(RefCell::new(crate::plugins::PluginHost::new(
            dirs,
            "python3".into(),
            std::sync::Arc::new(|| {}),
        )));
        {
            let mut ws = OneWs(&mut f.s);
            host.borrow_mut().start(&mut ws);
        }
        assert!(host.borrow_mut().is_running(), "host failed to start");
        f.s.session.set_plugin_host(host.clone());
        let key = f.s.session.key();

        // Open the palette, pick the plugin entry (its file omits args).
        f.run("show_overlay", json!({ "overlay": "command_palette" }));
        assert!(f.s.overlay_visible());
        f.typ("pick");
        let rows = f.s.overlay_rows();
        let at = rows
            .iter()
            .position(|r| r == "Pick thing")
            .expect("entry listed");
        for _ in 0..at {
            f.key("down");
        }
        f.key("enter");
        // Input mode: the list step, breadcrumb = input_description().
        assert!(f.s.overlay_visible());
        assert_eq!(f.s.overlay_rows(), ["One", "Two", "plain"]);
        {
            let o = f.s.overlay.as_ref().unwrap();
            let flow = o.input.as_ref().unwrap();
            assert_eq!(flow.command, "pick_thing");
            assert_eq!(flow.steps.len(), 1);
            assert_eq!(flow.steps[0].kind, InputKind::List);
            assert_eq!(flow.steps[0].breadcrumb, "Pick a stage");
            assert_eq!(flow.steps[0].placeholder, "Stage");
        }
        // Highlighting "Two" previews it as the row's detail line.
        f.key("down");
        {
            let o = f.s.overlay.as_ref().unwrap();
            let p = f.s.ui.widget::<QuickPanel>(o.panel).unwrap();
            assert_eq!(p.items()[1].details, ["chose 2"]);
        }
        // "Two" fails validate: the palette stays in input mode.
        f.key("enter");
        assert!(f.s.overlay_visible());
        assert_eq!(f.s.status_message(), Some("Invalid input"));
        // Back up to "One" and confirm: the chain advances to the text step.
        f.key("up");
        f.key("enter");
        {
            let o = f.s.overlay.as_ref().unwrap();
            let flow = o.input.as_ref().unwrap();
            assert_eq!(flow.steps.len(), 2);
            assert_eq!(flow.steps[1].kind, InputKind::Text);
            assert_eq!(flow.steps[1].breadcrumb, "Note: 1");
            assert_eq!(flow.steps[1].placeholder, "Note");
            assert_eq!(flow.args, json!({ "stage": 1 }));
        }
        // Escape pops back to the list step (its arg is dropped).
        f.key("escape");
        {
            let o = f.s.overlay.as_ref().unwrap();
            let flow = o.input.as_ref().unwrap();
            assert_eq!(flow.steps.len(), 1);
            assert_eq!(flow.steps[0].kind, InputKind::List);
            // The confirmed list arg survives; only the popped step's is dropped.
            assert_eq!(flow.args, json!({ "stage": 1 }));
        }
        assert_eq!(f.s.overlay_rows(), ["One", "Two", "plain"]);
        // Confirm "One" again, then type the note: the live preview row shows
        // the Html preview stripped to plain text.
        f.key("enter");
        f.typ("ab");
        assert_eq!(f.s.overlay_rows(), ["2 chars"]);
        f.key("enter");
        // The chain is over: the palette closed and the command was queued
        // with both arguments.
        assert!(!f.s.overlay_visible());
        let unknown = f.s.session.take_unknown_commands();
        assert_eq!(unknown.len(), 1);
        let (name, args, doc) = &unknown[0];
        assert_eq!(name, "pick_thing");
        assert_eq!(*args, json!({ "stage": 1, "note_text": "ab" }));
        let doc = *doc;
        let mut ws = OneWs(&mut f.s);
        assert!(
            host.borrow_mut()
                .run_command(&mut ws, key, Some(doc), name, args)
        );
        assert_eq!(f.s.session.clipboard_get(), "ran:1:ab");
        host.borrow_mut().shutdown();
    }

    #[test]
    fn plugin_output_panel_lifecycle_and_display() {
        let mut f = fx(FILES, true);
        let tabs = f.s.session.doc_ids();
        let id = f.s.session.create_output_panel("log", false);
        // A hidden document: no tab, not among the window's views.
        assert!(!f.s.session.window().contains(id));
        assert_eq!(f.s.session.doc_ids(), tabs);
        assert_eq!(f.s.session.find_output_panel("log"), Some(id));
        assert_eq!(f.s.session.find_output_panel("nope"), None);
        assert_eq!(f.s.session.panel_names(), ["output.log"]);
        // Unlisted panels are not listed.
        f.s.session.create_output_panel("secret", true);
        assert_eq!(f.s.session.panel_names(), ["output.log"]);
        // It is a writable scratch document.
        let doc = f.s.session.document_mut(id).unwrap();
        doc.view_mut().edit_replace(Region::point(0), "one\ntwo\n");
        assert!(doc.is_scratch());
        // show_panel shows it as a real view in the panel area and focuses it.
        f.run("show_panel", json!({"panel": "output.log"}));
        assert!(f.s.output_panel_visible());
        assert_eq!(f.s.active_panel().as_deref(), Some("output.log"));
        assert_eq!(f.s.ui.focused(), Some(f.s.n.panel_embed));
        f.s.paint();
        let (embed, frame) = f.s.panel_frame().expect("panel frame after paint");
        assert_eq!(embed, f.s.n.panel_embed);
        assert_eq!(
            frame
                .lines
                .iter()
                .map(|l| l.text.as_str())
                .collect::<Vec<_>>(),
            ["one", "two", ""]
        );
        assert!(
            f.s.editor_frames()
                .iter()
                .any(|(n, _)| *n == f.s.n.panel_embed)
        );
        // Edits refresh the panel's view on the next paint.
        f.s.session
            .document_mut(id)
            .unwrap()
            .view_mut()
            .edit_replace(Region::point(8), "three\n");
        f.s.paint();
        assert_eq!(f.s.output_panel_lines(), ["one", "two", "three", ""]);
        // toggle hides it again and returns the focus to the editor.
        f.run("show_panel", json!({"panel": "output.log", "toggle": true}));
        assert!(!f.s.output_panel_visible());
        assert_eq!(f.s.active_panel(), None);
        assert_eq!(f.s.ui.focused(), Some(f.s.n.embed));
        // The build panel takes over the same area.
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
        assert_eq!(f.s.session.find_output_panel("log"), None);
        assert!(f.s.session.document(id).is_none());
        assert!(!f.s.output_panel_visible());
        assert_eq!(f.s.active_panel(), None);
        // An unknown output panel is a no-op with a log line.
        f.run("show_panel", json!({"panel": "output.unknown"}));
        assert!(!f.s.output_panel_visible());
    }

    #[test]
    fn panel_view_selection_copy_and_escape() {
        let mut f = fx(FILES, false);
        let id = f.s.session.create_output_panel("log", false);
        f.s.session
            .document_mut(id)
            .unwrap()
            .view_mut()
            .edit_replace(Region::point(0), "alpha beta\ngamma delta\n");
        f.run("show_panel", json!({"panel": "output.log"}));
        f.s.paint();
        assert_eq!(f.s.ui.focused(), Some(f.s.n.panel_embed));
        // A click in the panel selects in the panel's document (not the editor).
        let r = f.s.ui.rect(f.s.n.panel_embed).unwrap();
        click(&mut f, r.x + 60.0, r.y + 10.0); // row 0, col 3 with the fake metrics
        let sel = f.s.session.document(id).unwrap().view().selection().clone();
        assert_eq!(sel.iter().collect::<Vec<_>>(), vec![Region::point(3)]);
        assert_eq!(
            f.s.session
                .doc
                .view()
                .selection()
                .iter()
                .collect::<Vec<_>>(),
            vec![Region::point(0)]
        );
        // Keys go to the panel while it is focused: "down" moves its caret.
        f.key("down");
        assert_eq!(
            f.s.session
                .document(id)
                .unwrap()
                .view()
                .selection()
                .iter()
                .collect::<Vec<_>>(),
            vec![Region::point(14)]
        );
        // Copy (primary+c) copies the panel's selection.
        f.key("primary+a");
        f.key("primary+c");
        assert_eq!(f.s.session.clipboard_get(), "alpha beta\ngamma delta\n");
        // Escape hides the panel and returns focus to the editor.
        f.key("escape");
        assert!(!f.s.output_panel_visible());
        assert_eq!(f.s.ui.focused(), Some(f.s.n.embed));
        // Clicking the editor moves the focus (and the find target) back.
        f.run("show_panel", json!({"panel": "output.log"}));
        let e = f.s.ui.rect(f.s.n.embed).unwrap();
        click(&mut f, e.x + 100.0, e.y + 100.0);
        assert_eq!(f.s.ui.focused(), Some(f.s.n.embed));
        assert_eq!(f.s.session.find_doc_id(), None);
    }

    #[test]
    fn panel_view_result_navigation_and_read_only() {
        let mut f = build_fx("true");
        let id = f.s.session.create_output_panel("log", false);
        {
            let doc = f.s.session.document_mut(id).unwrap();
            doc.view_mut()
                .edit_replace(Region::point(0), "x.rs:2:1: warning: hmm\nplain line\n");
            let vs = doc.settings().unwrap().clone();
            vs.set(
                "result_file_regex",
                json!(r"^(?P<file>[^:]+):(?P<line>\d+):(?P<column>\d+): (?P<message>.*)$"),
            );
            vs.set("result_base_dir", json!(f.t.path().join("proj")));
            vs.set("gutter", json!(false));
            vs.set("line_numbers", json!(false));
            doc.set_read_only(true);
            doc.apply_settings();
        }
        f.run("show_panel", json!({"panel": "output.log"}));
        f.s.paint();
        // The panel's gutter settings are honoured in its frame.
        let (_, frame) = f.s.panel_frame().unwrap();
        assert!(!frame.gutter);
        // The panel is the result-navigation target: F4 opens x.rs at 2:1.
        f.run("next_result", json!({}));
        assert!(f.s.session.doc.path().unwrap().ends_with("x.rs"));
        assert_eq!(f.s.session.doc.caret(), (1, 0));
        // A read-only panel refuses edits (user and plugin paths).
        assert!(f.s.session.document(id).unwrap().is_read_only());
        f.run("show_panel", json!({"panel": "output.log"}));
        f.key("a");
        assert_eq!(
            f.s.session.document(id).unwrap().view().buffer().text(),
            "x.rs:2:1: warning: hmm\nplain line\n"
        );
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
        // Prose: let typing open the popup anywhere.
        f.run(
            "set_setting",
            json!({"setting": "auto_complete_selector", "value": ""}),
        );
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

    /// The middle of the folder row of `name` in the sidebar, in window px.
    fn sidebar_row(f: &mut Fx, name: &str) -> (f32, f32) {
        f.s.paint();
        let id =
            *f.s.tree
                .paths
                .iter()
                .find(|(_, p)| p.ends_with(name))
                .unwrap()
                .0;
        let r = f.s.ui.rect(f.s.n.tree).unwrap();
        let t = f.s.ui.widget::<TreeView>(f.s.n.tree).unwrap();
        let row_h = t.content_height() / t.visible_rows().len() as f32;
        let row = t.row_of(id).unwrap() as f32;
        (r.x + 60.0, r.y + (row + 0.5) * row_h - t.scroll_offset())
    }

    #[test]
    fn a_single_click_in_the_sidebar_only_selects_unless_previews_are_on() {
        let mut f = fx(FILES, true);
        let active = f.s.session.doc.name();
        let (x, y) = sidebar_row(&mut f, "c.txt");
        click(&mut f, x, y);
        f.s.paint();
        assert_eq!(f.s.session.sheet_infos().len(), 2, "no tab opened");
        assert_eq!(f.s.session.doc.name(), active);
        let t = f.s.ui.widget::<TreeView>(f.s.n.tree).unwrap();
        let sel = t.selected().unwrap();
        assert!(
            f.s.tree.paths[&sel].ends_with("c.txt"),
            "the row is selected"
        );

        // The second click opens it, as a normal tab.
        click(&mut f, x, y);
        assert_eq!(f.s.session.doc.name(), "c.txt");
        let infos = f.s.session.sheet_infos();
        assert_eq!(infos.len(), 3);
        assert!(infos.iter().all(|i| !i.transient));

        // With `preview_on_click` a single click opens a preview.
        let mut f = fx(FILES, true);
        let vs = f.s.session.doc.settings().cloned().unwrap();
        vs.set("preview_on_click", json!(true));
        let (x, y) = sidebar_row(&mut f, "c.txt");
        click(&mut f, x, y);
        let infos = f.s.session.sheet_infos();
        assert!(infos.iter().any(|i| i.transient && i.title == "c.txt"));
    }

    #[test]
    fn a_file_opened_from_the_sidebar_stays_under_the_pointer() {
        let names: Vec<String> = (0..60).map(|i| format!("f{i:02}.txt")).collect();
        let many: Vec<(&str, &str)> = names.iter().map(|n| (n.as_str(), "x\n")).collect();
        // Few files (everything fits without scrolling) and many.
        for files in [FILES, &many[..]] {
            let mut f = fx(files, true);
            for (name, _) in &files[2..4] {
                let name = name.rsplit('/').next().unwrap();
                if name == "d.txt" {
                    continue; // in a closed folder
                }
                let (x, y) = sidebar_row(&mut f, name);
                let tabs = f.s.session.sheet_infos().len();
                click(&mut f, x, y);
                click(&mut f, x, y);
                assert_eq!(f.s.session.doc.name(), name);
                assert_eq!(f.s.session.sheet_infos().len(), tabs + 1);
                let (_, now) = sidebar_row(&mut f, name);
                assert!((now - y).abs() < 0.5, "{name} moved from {y} to {now}");
            }
            // Scrolling up gets to the top again.
            let t = f.s.ui.widget_mut::<TreeView>(f.s.n.tree).unwrap();
            assert!(t.scroll_offset() > 0.0);
            t.set_scroll_offset(0.0);
            assert_eq!(t.scroll_offset(), 0.0);
            if files.len() == FILES.len() {
                t.set_scroll_offset(100.0);
                assert_eq!(t.scroll_offset(), 0.0, "all fits: nothing to scroll");
            }
            // A file opened in another way leaves the top of the list alone.
            let last = f.t.path().join("proj").join(files[1].0);
            f.run("close_file", Value::Null);
            f.run("open_file", json!({"path": last.to_string_lossy()}));
            f.s.paint();
            let t = f.s.ui.widget::<TreeView>(f.s.n.tree).unwrap();
            assert_eq!(t.scroll_offset(), 0.0);
        }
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
                Vec::new(),
                String::new(),
                None,
                None,
            );
            doc.add_plugin_regions(
                "ghost".into(),
                vec![hl_text::Region::new(0, 1)],
                "".into(),
                "".into(),
                512 | 2, // HIDDEN | HIDE_ON_MINIMAP
                Vec::new(),
                String::new(),
                None,
                None,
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
        // The build output is the `exec` panel's document now.
        let exec = f.s.session.find_output_panel("exec").expect("exec panel");
        wait_build(&mut f);
        let lines = f.s.session.build_lines();
        assert_eq!(lines[0], "x.rs:3:5: error: boom");
        assert_eq!(lines[1], "");
        assert!(
            lines[2].starts_with("[Finished in ") && lines[2].ends_with("s with exit code 2]"),
            "{lines:?}"
        );
        assert_eq!(
            f.s.session.document(exec).unwrap().view().buffer().text(),
            lines.join("\n")
        );
        let errs = f.s.session.build_errors();
        assert_eq!(errs.len(), 1);
        assert_eq!(errs[0].0, 0, "the error is on output line 0");
        assert_eq!((errs[0].1.line, errs[0].1.column), (Some(3), Some(5)));
        assert!(errs[0].1.file.ends_with("proj/x.rs"));
        // The panel shows it after the next paint, as a real view.
        f.s.paint();
        let (_, frame) = f.s.panel_frame().expect("panel frame");
        assert!(!frame.gutter, "output panels show no gutter");
        assert_eq!(frame.lines[0].text.as_str(), "x.rs:3:5: error: boom");
        assert!(
            f.s.editor_frames()
                .iter()
                .any(|(n, _)| *n == f.s.n.panel_embed)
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
        let r = f.s.ui.rect(f.s.n.panel_embed).unwrap();
        // The first output line is the first frame row (20 px with the fake
        // metrics); a column inside the text area.
        let (x, y) = (r.x + 60.0, r.y + 10.0);
        f.s.pointer_down(x, y, MouseButton::Left, Modifiers::NONE);
        f.s.pointer_up(x, y, MouseButton::Left, Modifiers::NONE);
        f.s.pointer_down(x, y, MouseButton::Left, Modifiers::NONE);
        f.s.pointer_up(x, y, MouseButton::Left, Modifiers::NONE);
        assert!(f.s.session.doc.path().unwrap().ends_with("x.rs"));
        assert_eq!(f.s.session.doc.caret(), (1, 0));
    }

    #[test]
    fn closing_the_build_panel_hides_the_inline_errors_and_showing_it_brings_them_back() {
        // A relative file name: an absolute Windows path has a colon of its
        // own, which the regex would split at. (cmd's `echo` keeps a trailing
        // space before `&`, so the text goes right before it.)
        let script = if cfg!(windows) {
            "echo x.rs:3:9: error: bad name& exit /b 1"
        } else {
            "echo 'x.rs:3:9: error: bad name'; exit 1"
        };
        let mut f = build_fx("true");
        let file = proj_file(&f, "x.rs");
        let sys = json!({
            "name": "Fails",
            "shell_cmd": script,
            "file_regex": r"^(?P<file>[^:]+):(?P<line>\d+):(?P<column>\d+): (?P<message>.*)$",
        });
        let dir = f.s.session.dirs().packages().join("Tmp");
        std::fs::write(dir.join("Fails.sublime-build"), sys.to_string()).unwrap();
        f.s.session.reload_settings();
        f.run("open_file", json!({"file": file}));
        f.run("build", json!({"system": "Fails"}));
        wait_build(&mut f);
        f.s.poll_background();
        let boxes = |f: &Fx| f.s.session.doc.plugin_phantoms_mapped_ref().len();
        assert_eq!(boxes(&f), 1, "the build's error shows under its line");
        // Closing the panel takes the boxes off the text.
        f.run("hide_panel", json!({}));
        f.s.poll_background();
        assert_eq!(boxes(&f), 0);
        // Showing the build output puts them back.
        f.run("show_panel", json!({"panel": "output.exec"}));
        f.s.poll_background();
        assert_eq!(boxes(&f), 1);
        // The commands do the same without the panel.
        f.run("hide_build_errors", json!({}));
        f.s.poll_background();
        assert_eq!(boxes(&f), 0);
        f.run("show_build_errors", json!({}));
        f.s.poll_background();
        assert_eq!(boxes(&f), 1);
    }

    #[test]
    fn cancel_build_reports_cancelled() {
        let mut f = build_fx("sleep 30");
        f.run("build", json!({}));
        assert!(f.s.session.build_state().is_running());
        f.run("cancel_build", json!({}));
        wait_build(&mut f);
        assert!(
            f.s.session.build_lines().iter().any(|l| l == "[Cancelled]"),
            "{:?}",
            f.s.session.build_lines()
        );
    }

    #[test]
    fn a_build_target_runs_that_window_command_with_the_system_as_arguments() {
        let mut f = build_fx("true");
        let dir = f.s.session.dirs().packages().join("Tmp");
        let sys = json!({
            "name": "Targeted",
            "target": "my_exec",
            "shell_cmd": "make ${file_base_name}",
            "file_regex": "^(x)$",
            "variants": [{"name": "V", "shell_cmd": "v"}],
        });
        std::fs::write(dir.join("Targeted.sublime-build"), sys.to_string()).unwrap();
        f.s.session.reload_settings();
        f.run("open_file", json!({"file": proj_file(&f, "x.rs")}));
        let _ = f.s.session.take_unknown_commands();
        f.run("build", json!({"system": "Targeted"}));
        // Not the built-in runner.
        assert!(!f.s.session.build_state().is_running());
        let got = f.s.session.take_unknown_commands();
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].0, "my_exec");
        assert_eq!(got[0].1["shell_cmd"], "make x");
        assert_eq!(got[0].1["file_regex"], "^(x)$");
        for key in ["target", "variants", "name"] {
            assert!(got[0].1.get(key).is_none(), "{key} leaked: {:?}", got[0].1);
        }
        // Cancelling asks the same command to kill.
        f.run("cancel_build", json!({}));
        let got = f.s.session.take_unknown_commands();
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(
            (got[0].0.as_str(), &got[0].1),
            ("my_exec", &json!({"kill": true}))
        );
        // Switching to the built-in runner kills the target's build first.
        f.run("build", json!({"system": "Tmp"}));
        let names: Vec<String> =
            f.s.session
                .take_unknown_commands()
                .into_iter()
                .map(|c| c.0)
                .collect();
        assert_eq!(names, ["my_exec"]);
        wait_build(&mut f);
    }

    #[test]
    fn the_exec_target_stays_with_the_built_in_runner() {
        let mut f = build_fx("echo hi");
        let dir = f.s.session.dirs().packages().join("Tmp");
        let sys = json!({"name": "E", "target": "exec", "shell_cmd": "echo hi"});
        std::fs::write(dir.join("E.sublime-build"), sys.to_string()).unwrap();
        f.s.session.reload_settings();
        let _ = f.s.session.take_unknown_commands();
        f.run("build", json!({"system": "E"}));
        assert!(f.s.session.take_unknown_commands().is_empty());
        wait_build(&mut f);
        assert!(f.s.session.build_lines().iter().any(|l| l.contains("hi")));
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
    fn goto_symbol_in_project_lists_and_opens_indexed_symbols() {
        let mut f = fx(
            &[
                ("a.rs", "fn alpha() {}\n"),
                ("b.rs", "fn beta() {}\n"),
                ("c.rs", "\n\nfn gamma_closed() {}\n"),
            ],
            true,
        );
        f.s.session.sync_settings();
        let ix = f.s.session.symbol_index().expect("indexed");
        assert!(ix.wait_idle(std::time::Duration::from_secs(120)));
        // The default key binding (Ctrl/Cmd+Shift+R) opens the panel.
        f.key("primary+shift+r");
        assert!(f.s.overlay_visible());
        let rows = f.s.overlay_rows();
        for want in ["alpha", "beta", "gamma_closed"] {
            assert!(rows.iter().any(|r| r == want), "{want} in {rows:?}");
        }
        // Choosing the closed file's symbol opens it at the symbol.
        let i = rows.iter().position(|r| r == "gamma_closed").unwrap();
        f.s.overlay_select(i);
        assert!(!f.s.overlay_visible());
        let doc = &f.s.session.doc;
        assert!(doc.path().unwrap().ends_with("c.rs"));
        let sel = doc.view().selection().last().unwrap();
        assert_eq!(doc.view().buffer().rowcol(sel.begin()), (2, 3));
    }

    #[test]
    fn remote_requests_open_files_at_positions_stdin_and_commands() {
        let mut f = fx(&[("a.txt", "one\ntwo\nthree\n"), ("b.txt", "b\n")], true);
        let root = f.t.path().join("proj");
        std::fs::write(root.join("c.txt"), "x\ny\nzzzz\n").unwrap();
        let req = crate::instance::Request {
            files: vec![crate::instance::FileArg {
                path: root.join("c.txt"),
                line: Some(3),
                col: Some(2),
            }],
            stdin: Some("piped text\n".into()),
            command: Some("insert {\"characters\": \"!\"}".into()),
            ..crate::instance::Request::default()
        };
        let tabs = f.s.open_request(&req);
        assert_eq!(tabs.len(), 2, "the file and the stdin tab");
        // The command ran in the stdin tab (the active one, caret at 0).
        assert_eq!(f.text(), "!piped text\n");
        f.s.session.activate(tabs[0]);
        let doc = &f.s.session.doc;
        assert!(doc.path().unwrap().ends_with("c.txt"));
        let sel = doc.view().selection().last().unwrap();
        assert_eq!(doc.view().buffer().rowcol(sel.b), (2, 1));
    }

    #[test]
    fn sidebar_follows_files_created_and_deleted_on_disk() {
        let mut f = fx(
            &[("a.txt", "a\n"), ("b.txt", "b\n"), ("c.txt", "c\n")],
            true,
        );
        // Folders are kept by their canonical path.
        let root = std::fs::canonicalize(f.t.path().join("proj")).unwrap();
        let id_of = |f: &Fx, p: &Path| {
            f.s.tree
                .paths
                .iter()
                .find(|(_, q)| q.as_path() == p)
                .map(|(i, _)| *i)
        };
        f.s.paint();
        // Expand `sub`: it must stay expanded when its parent is re-read.
        let sub = id_of(&f, &root.join("sub"))
            .unwrap_or_else(|| panic!("{:?}", f.s.tree.paths.values().collect::<Vec<_>>()));
        f.s.ui
            .widget_mut::<TreeView>(f.s.n.tree)
            .unwrap()
            .expand(sub);
        f.s.load_folder(sub);
        std::fs::write(root.join("new.txt"), "").unwrap();
        std::fs::write(root.join("sub").join("inner.txt"), "").unwrap();
        std::fs::remove_file(root.join("c.txt")).unwrap();
        let end = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let done = |f: &Fx| {
            id_of(f, &root.join("new.txt")).is_some()
                && id_of(f, &root.join("sub").join("inner.txt")).is_some()
                && id_of(f, &root.join("c.txt")).is_none()
        };
        while !done(&f) && std::time::Instant::now() < end {
            f.s.poll_background();
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(
            done(&f),
            "{:?}",
            f.s.tree.paths.values().collect::<Vec<_>>()
        );
        let t = f.s.ui.widget::<TreeView>(f.s.n.tree).unwrap();
        assert!(t.is_expanded(sub), "sub stays expanded");
        assert_eq!(id_of(&f, &root.join("sub")), Some(sub), "same entry");
        let inner = id_of(&f, &root.join("sub").join("inner.txt")).unwrap();
        assert!(t.row_of(inner).is_some(), "shown in the expanded folder");
    }

    #[test]
    fn sidebar_shows_git_badges() {
        let mut f = fx(&[("a.txt", "a\n"), ("b.txt", "b\n")], true);
        // Repositories are keyed by their canonical root (`/var` is a
        // symlink to `/private/var` on macOS).
        let root = std::fs::canonicalize(f.t.path().join("proj")).unwrap();
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .arg("-C")
                .arg(&root)
                .args([
                    "-c",
                    "user.name=t",
                    "-c",
                    "user.email=t@t",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(args)
                .output()
                .is_ok_and(|o| o.status.success())
        };
        if !git(&["init", "-q"]) {
            return; // no git
        }
        assert!(git(&["add", "-A"]) && git(&["commit", "-qm", "init"]));
        std::fs::write(root.join("b.txt"), "changed\n").unwrap();
        std::fs::write(root.join("new.txt"), "n\n").unwrap();
        f.s.session.sync_settings();
        // b.txt is open in a tab, by a path that need not be canonical.
        let b_doc =
            f.s.session
                .doc_ids()
                .into_iter()
                .find(|&id| {
                    f.s.session
                        .document(id)
                        .and_then(|d| d.path())
                        .is_some_and(|p| p.ends_with("b.txt"))
                })
                .expect("b.txt is open");
        let end = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while f.s.session.repo_state(&root).is_none() && std::time::Instant::now() < end {
            f.s.poll_background();
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        // The OPEN FILES row gets its badge from the state change alone
        // (no rebuild).
        f.s.paint();
        let open_attrs = |f: &Fx| -> Vec<String> {
            let t = f.s.ui.widget::<TreeView>(f.s.n.tree).unwrap();
            t.node(OPEN_FILES + b_doc).unwrap().entry.attributes.clone()
        };
        assert!(
            open_attrs(&f).contains(&"vcs_modified".to_owned()),
            "{:?}",
            open_attrs(&f)
        );
        f.s.rebuild_tree();
        f.s.paint();
        assert!(open_attrs(&f).contains(&"vcs_modified".to_owned()));
        let attrs_of = |f: &Fx, name: &str| -> Vec<String> {
            let id =
                f.s.tree
                    .paths
                    .iter()
                    .find(|(_, p)| p.file_name().is_some_and(|n| n == name))
                    .map(|(i, _)| *i)
                    .unwrap_or_else(|| panic!("{name} in the tree"));
            let t = f.s.ui.widget::<TreeView>(f.s.n.tree).unwrap();
            t.node(id).unwrap().entry.attributes.clone()
        };
        assert!(attrs_of(&f, "b.txt").contains(&"vcs_modified".to_owned()));
        assert!(attrs_of(&f, "new.txt").contains(&"vcs_untracked".to_owned()));
        assert!(!attrs_of(&f, "a.txt").iter().any(|a| a.starts_with("vcs_")));
        // Committing everything clears the badges (set_attributes in place).
        assert!(git(&["add", "-A"]) && git(&["commit", "-qm", "two"]));
        let v = f.s.session.vcs_version();
        f.s.session.refresh_vcs();
        let end = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while (f.s.session.vcs_version() == v || f.s.session.doc_vcs_attribute(b_doc).is_some())
            && std::time::Instant::now() < end
        {
            f.s.poll_background();
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(f.s.session.repo_state(&root).is_some());
        f.s.paint();
        assert!(!attrs_of(&f, "b.txt").iter().any(|a| a.starts_with("vcs_")));
        assert!(!open_attrs(&f).iter().any(|a| a.starts_with("vcs_")));
    }

    #[test]
    fn paste_from_history_and_distraction_free() {
        let mut f = fx(FILES, true);
        f.run("paste_from_history", Value::Null);
        assert!(!f.s.overlay_visible());
        // Copy two texts (the second spans two lines), newest first.
        f.run("select_all", Value::Null);
        f.run("copy", Value::Null);
        f.run("move_to", json!({"to": "bof"}));
        f.run("expand_selection", json!({"to": "line"}));
        f.run("copy", Value::Null);
        f.run("paste_from_history", Value::Null);
        assert!(f.s.overlay_visible());
        // Rows show the first line: the line copied last, then the whole
        // text (whose "3 lines" is the annotation).
        assert_eq!(f.s.overlay_rows(), ["alpha", "alpha"]);
        f.s.overlay_select(1);
        assert!(!f.s.overlay_visible());
        assert!(
            f.text().starts_with("alpha\nbeta\ngamma\n"),
            "{:?}",
            f.text()
        );

        // Distraction free hides the sidebar and status bar, then restores.
        f.s.paint();
        assert!(!f.s.ui.is_hidden(f.s.n.status));
        f.run("toggle_distraction_free", Value::Null);
        f.s.paint();
        assert!(f.s.ui.is_hidden(f.s.n.status));
        assert!(f.s.ui.is_hidden(f.s.n.sidebar));
        assert!(f.s.ui.is_hidden(f.s.groups[0].tabs), "no tab bar");
        f.run("toggle_distraction_free", Value::Null);
        f.s.paint();
        assert!(!f.s.ui.is_hidden(f.s.groups[0].tabs));
        assert!(!f.s.ui.is_hidden(f.s.n.status));
        assert!(!f.s.ui.is_hidden(f.s.n.sidebar));
    }

    #[test]
    fn find_option_toggles_flip_the_panels_options() {
        let mut f = fx(FILES, false);
        let o = |f: &Fx| FindPanel::options(&f.s.ui, f.s.n.find);
        let before = o(&f);
        for (cmd, get) in [
            (
                "toggle_regex",
                (|o: hl_ui::widgets::find_panel::FindPanelOptions| o.regex) as fn(_) -> bool,
            ),
            ("toggle_case_sensitive", |o| o.case_sensitive),
            ("toggle_whole_word", |o| o.whole_word),
            ("toggle_preserve_case", |o| o.preserve_case),
            ("toggle_in_selection", |o| o.in_selection),
        ] {
            let was = get(o(&f));
            f.run(cmd, Value::Null);
            assert_eq!(get(o(&f)), !was, "{cmd}");
            f.run(cmd, Value::Null);
            assert_eq!(get(o(&f)), was, "{cmd} twice");
        }
        assert_eq!(o(&f), before);
    }

    #[test]
    fn refresh_folder_list_shows_files_created_behind_the_editors_back() {
        let mut f = fx(FILES, true);
        let late = f.t.path().join("proj").join("late.txt");
        let listed = |f: &Fx| f.s.tree.paths.values().any(|p| p.ends_with("late.txt"));
        std::fs::write(&late, "x").unwrap();
        assert!(!listed(&f), "not seen before a refresh");
        f.run("refresh_folder_list", Value::Null);
        assert!(listed(&f));
    }

    #[test]
    fn the_status_bar_and_tabs_can_be_toggled_apart_from_distraction_free() {
        let mut f = fx(FILES, true);
        f.s.paint();
        assert!(!f.s.ui.is_hidden(f.s.n.status));
        f.run("toggle_status_bar", Value::Null);
        f.s.paint();
        assert!(f.s.ui.is_hidden(f.s.n.status));
        assert!(!f.s.ui.is_hidden(f.s.groups[0].tabs), "tabs stay");
        f.run("toggle_tabs", Value::Null);
        f.s.paint();
        assert!(f.s.ui.is_hidden(f.s.groups[0].tabs));
        f.run("toggle_status_bar", Value::Null);
        f.run("toggle_tabs", Value::Null);
        f.s.paint();
        assert!(!f.s.ui.is_hidden(f.s.n.status));
        assert!(!f.s.ui.is_hidden(f.s.groups[0].tabs));
        f.run("toggle_menu", Value::Null);
        assert!(!f.s.session.window().menu_visible);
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
        assert_eq!(f.s.session.build_lines()[0], "// hifn main() {");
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
    fn background_work_does_not_scroll_back_to_the_caret() {
        // 100 lines, caret on the last: scrolling to the top must stick
        // while background results (highlighting, git, ...) come in.
        let text: String = (0..100).map(|i| format!("line {i}\n")).collect();
        let mut f = fx(&[("a.txt", &text)], false);
        f.run("move_to", json!({"to": "eof"}));
        f.s.paint();
        assert!(f.s.session.scroll.1 > 0.0, "the caret is revealed");
        let r = f.s.editor_rect().unwrap();
        f.s.scroll(r.x + 100.0, r.y + 100.0, 0.0, 1e6);
        f.s.paint();
        assert_eq!(f.s.session.scroll.1, 0.0);
        for _ in 0..3 {
            f.s.poll_background();
            f.s.plugin_changed();
            f.s.paint();
        }
        assert_eq!(f.s.session.scroll.1, 0.0, "stays at the top");
        // Moving the caret reveals it again.
        f.key("up");
        f.s.paint();
        assert!(f.s.session.scroll.1 > 0.0);
    }

    #[test]
    fn a_long_line_gets_a_horizontal_scrollbar_that_drags() {
        let mut f = fx(&[("a.txt", "short\n"), ("b.txt", "x")], false);
        f.s.paint();
        assert!(f.s.editor_frame().unwrap().1.hscrollbar.is_none(), "fits");
        let text = format!("{}\nshort\n", "word ".repeat(400));
        let mut f = fx(&[("a.txt", &text), ("b.txt", "x")], false);
        f.s.paint();
        let r = f.s.editor_rect().unwrap();
        let sb = f.s.editor_frame().unwrap().1.hscrollbar.expect("bar");
        assert!(sb.y + sb.height <= r.h && sb.y > r.h - 20.0, "{sb:?} {r:?}");
        let (left, w) = sb.thumb;
        assert!(w < r.w / 2.0, "{sb:?}");
        // Drag the thumb to the right end: the line's end comes into view.
        let y = r.y + sb.y + sb.height / 2.0;
        f.s.pointer_down(r.x + left + w / 2.0, y, MouseButton::Left, Modifiers::NONE);
        f.s.pointer_moved(r.x + r.w + 100.0, y);
        f.s.pointer_up(r.x + r.w + 100.0, y, MouseButton::Left, Modifiers::NONE);
        f.s.paint();
        assert!(f.s.session.scroll.0 > 1000.0, "{:?}", f.s.session.scroll);
        assert_eq!(f.s.session.doc.caret(), (0, 0), "the caret stays");
        let sb = f.s.editor_frame().unwrap().1.hscrollbar.unwrap();
        assert!(sb.thumb.0 > left, "{sb:?}");
        assert!(sb.color.a > 0, "shown after the drag");
    }

    #[test]
    fn scrollbar_shows_and_drags() {
        let mut f = fx(&[("a.txt", "short\n"), ("b.txt", "x")], false);
        f.s.paint();
        assert!(f.s.editor_frame().unwrap().1.scrollbar.is_none(), "fits");
        let text: String = (0..600).map(|i| format!("line {i}\n")).collect();
        let mut f = fx(&[("a.txt", &text), ("b.txt", "x")], false);
        f.s.paint();
        let r = f.s.editor_rect().unwrap();
        let sb = f.s.editor_frame().unwrap().1.scrollbar.expect("scroll bar");
        assert_eq!(sb.thumb.0, 0.0, "at the top");
        assert!(sb.x + sb.width <= r.w && sb.x > r.w - 20.0, "{sb:?} {r:?}");
        // Drag the thumb to the bottom: the view ends up at the end.
        let x = r.x + sb.x + sb.width / 2.0;
        let y0 = r.y + sb.thumb.1 / 2.0;
        f.s.pointer_down(x, y0, MouseButton::Left, Modifiers::NONE);
        f.s.pointer_moved(x, r.y + r.h + 100.0);
        f.s.pointer_up(x, r.y + r.h + 100.0, MouseButton::Left, Modifiers::NONE);
        f.s.paint();
        let sb = f.s.editor_frame().unwrap().1.scrollbar.unwrap();
        assert!(
            (sb.thumb.0 + sb.thumb.1 - r.h).abs() < 2.0,
            "thumb at the bottom: {sb:?}"
        );
        assert!(
            f.s.session.scroll.1 > 500.0 * 10.0,
            "{:?}",
            f.s.session.scroll
        );
        assert_eq!(f.s.session.doc.caret().0, 0, "the caret stays");
        // A click on the track near the top scrolls back up there.
        f.s.pointer_down(x, r.y + 1.0, MouseButton::Left, Modifiers::NONE);
        f.s.pointer_up(x, r.y + 1.0, MouseButton::Left, Modifiers::NONE);
        f.s.paint();
        assert_eq!(f.s.session.scroll.1, 0.0);
    }

    #[test]
    fn the_console_panel_shows_the_log_and_follows_it() {
        let mut f = fx(&[("a.txt", "x")], false);
        crate::console::push("startup, version: test");
        f.run("show_panel", json!({"panel": "console", "toggle": true}));
        assert!(f.s.output_panel_visible());
        let id = f.s.session.find_output_panel("console").unwrap();
        let text = |f: &Fx| {
            f.s.session
                .document(id)
                .unwrap()
                .view()
                .buffer()
                .text()
                .to_string()
        };
        assert!(text(&f).contains("startup, version: test"));
        // New lines arrive on the next tick.
        crate::console::push("reloading plugin Default.block");
        assert!(f.s.tick(Instant::now()).redraw);
        assert!(text(&f).contains("reloading plugin Default.block"));
        assert!(!f.s.tick(Instant::now()).redraw, "nothing new, no redraw");
        // Toggled off again.
        f.run("show_panel", json!({"panel": "console", "toggle": true}));
        assert!(!f.s.output_panel_visible());
    }

    #[test]
    fn the_panel_divider_is_three_pixels_and_resizes_the_panel() {
        let mut f = fx(&[("a.txt", "x")], false);
        f.run("show_panel", json!({"panel": "console"}));
        f.s.paint();
        let d = f.s.ui.rect(f.s.n.panel_divider).unwrap();
        assert_eq!(d.h, 3.0 * f.s.scale);
        let before = f.s.ui.rect(f.s.n.output).unwrap().h;
        let (x, y) = (d.x + 100.0, d.y + 1.0);
        assert_eq!(f.s.splitter_cursor(x, y), Some(false), "row resize cursor");
        // Drag it up by 100 px: the panel grows by as much.
        f.s.pointer_down(x, y, MouseButton::Left, Modifiers::NONE);
        f.s.pointer_moved(x, y - 100.0);
        f.s.pointer_up(x, y - 100.0, MouseButton::Left, Modifiers::NONE);
        f.s.paint();
        let after = f.s.ui.rect(f.s.n.output).unwrap().h;
        assert!((after - before - 100.0).abs() <= 2.0, "{before} -> {after}");
        // The size sticks when the panel is shown again.
        f.run("show_panel", json!({"panel": "console", "toggle": true}));
        f.run("show_panel", json!({"panel": "console"}));
        f.s.paint();
        assert_eq!(f.s.ui.rect(f.s.n.output).unwrap().h, after);
        // Not over the divider: no resize cursor.
        assert_eq!(f.s.splitter_cursor(x, d.y - 40.0), None);
    }

    #[test]
    fn the_view_menu_offers_to_hide_the_console_while_it_is_shown() {
        fn console_item(f: &mut Fx) -> String {
            let menus = f.s.main_menu_entries();
            let view = menus.iter().find(|m| m.caption == "View").unwrap();
            view.children
                .iter()
                .find(|e| e.caption.ends_with("Console"))
                .unwrap()
                .caption
                .clone()
        }
        let mut f = fx(&[("a.txt", "x")], false);
        assert_eq!(console_item(&mut f), "Show Console");
        f.run("show_panel", json!({"panel": "console", "toggle": true}));
        assert_eq!(console_item(&mut f), "Hide Console");
        f.run("show_panel", json!({"panel": "output.exec"}));
        assert_eq!(console_item(&mut f), "Show Console");
        f.run("hide_panel", json!({}));
        assert_eq!(console_item(&mut f), "Show Console");
    }

    #[test]
    fn the_console_panel_stays_as_small_as_the_log() {
        let mut f = fx(&[("a.txt", "x")], false);
        f.run("show_panel", json!({"panel": "console"}));
        for i in 0..crate::console::MAX_LINES + 500 {
            crate::console::push(&format!("flood {i}"));
        }
        let started = Instant::now();
        assert!(f.s.tick(Instant::now()).redraw);
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "one batched edit"
        );
        let id = f.s.session.find_output_panel("console").unwrap();
        let lines =
            f.s.session
                .document(id)
                .unwrap()
                .view()
                .buffer()
                .line_count();
        assert!(lines <= crate::console::MAX_LINES + 1, "{lines}");
        let text =
            f.s.session
                .document(id)
                .unwrap()
                .view()
                .buffer()
                .text()
                .to_string();
        assert!(text.contains(&format!("flood {}", crate::console::MAX_LINES + 499)));
        // Neither the lines nor the trimmed-off text stay in the undo history.
        let history = f.s.session.document(id).unwrap().view().history();
        assert_eq!(history.transaction_count(), 0);
    }

    #[test]
    fn the_console_panel_scrolls() {
        let mut f = fx(&[("a.txt", "x")], false);
        for i in 0..3000 {
            crate::console::push(&format!("console line {i}"));
        }
        f.run("show_panel", json!({"panel": "console"}));
        f.s.paint();
        let id = f.s.shown_doc().unwrap();
        let end = f.s.session.scroll_of(id).1;
        assert!(end > 0.0, "starts at the newest line: {end}");
        let p = f.s.ui.rect(f.s.n.output).unwrap();
        f.s.scroll(p.x + 50.0, p.y + 30.0, 0.0, 200.0);
        f.s.paint();
        let up = f.s.session.scroll_of(id).1;
        assert!(up < end, "wheel up scrolls up: {up} < {end}");
        // A tick without new lines leaves it there.
        f.s.tick(Instant::now());
        f.s.paint();
        assert_eq!(f.s.session.scroll_of(id).1, up);
    }

    #[test]
    fn scrolling_the_console_does_not_jump_back_to_its_caret() {
        let mut f = fx(&[("a.txt", "x")], false);
        for i in 0..300 {
            crate::console::push(&format!("console line {i}"));
        }
        f.run("show_panel", json!({"panel": "console"}));
        f.s.paint();
        let id = f.s.shown_doc().unwrap();
        let end = f.s.session.scroll_of(id).1;
        let p = f.s.ui.rect(f.s.n.output).unwrap();
        // Scroll to the top and put the caret in the first visible row.
        f.s.scroll(p.x + 50.0, p.y + 30.0, 0.0, 1e6);
        f.s.paint();
        assert_eq!(f.s.session.scroll_of(id).1, 0.0);
        f.s.pointer_down(p.x + 60.0, p.y + 15.0, MouseButton::Left, Modifiers::NONE);
        f.s.pointer_up(p.x + 60.0, p.y + 15.0, MouseButton::Left, Modifiers::NONE);
        f.s.paint();
        let caret = f.s.session.document(id).unwrap().caret();
        assert!(caret.0 < 5, "{caret:?}");
        // Scrolling down a bit, then all the way: no jump back to the caret.
        for dy in [-100.0, -1e6] {
            f.s.scroll(p.x + 50.0, p.y + 30.0, 0.0, dy);
            f.s.paint();
            f.s.tick(Instant::now());
            f.s.paint();
            let y = f.s.session.scroll_of(id).1;
            assert!(y >= 100.0 - 1.0, "scrolled by {dy}: at {y}");
        }
        let at = f.s.session.scroll_of(id).1;
        assert!((at - end).abs() <= 1.0, "at the end: {at} vs {end}");
        // New lines while at the end keep it at the (new) end.
        crate::console::push("one more line");
        f.s.tick(Instant::now());
        f.s.paint();
        assert!(f.s.session.scroll_of(id).1 > end, "follows the new line");
        assert_eq!(
            f.s.session.document(id).unwrap().caret(),
            caret,
            "caret stays"
        );
    }

    #[test]
    fn drag_selecting_in_the_console_autoscrolls_it_not_the_editor() {
        let text: String = (0..100).map(|i| format!("line {i}\n")).collect();
        let mut f = fx(&[("a.txt", &text)], false);
        for i in 0..300 {
            crate::console::push(&format!("console line {i}"));
        }
        f.run("show_panel", json!({"panel": "console"}));
        f.s.paint();
        let id = f.s.shown_doc().unwrap();
        let p = f.s.ui.rect(f.s.n.panel_embed).unwrap();
        f.s.scroll(p.x + 50.0, p.y + 30.0, 0.0, 1e6);
        f.s.paint();
        assert_eq!(f.s.session.scroll_of(id).1, 0.0, "console at the top");
        assert_eq!(f.s.session.scroll.1, 0.0, "editor at the top");
        // Press on a console row, then drag below the console and hold.
        f.s.pointer_down(p.x + 40.0, p.y + 10.0, MouseButton::Left, Modifiers::NONE);
        f.s.pointer_moved(p.x + 40.0, p.y + p.h + 40.0);
        let t0 = Instant::now();
        for i in 1..=20 {
            f.s.tick(t0 + AUTOSCROLL_TICK * i);
            f.s.paint();
        }
        assert_eq!(f.s.session.scroll.1, 0.0, "the editor does not move");
        assert!(f.s.session.scroll_of(id).1 > 0.0, "the console scrolls");
        let sel =
            f.s.session
                .document(id)
                .unwrap()
                .view()
                .selection()
                .iter()
                .next()
                .unwrap();
        assert!(sel.b > sel.a + 100, "the selection grows with it: {sel:?}");
        f.s.pointer_up(
            p.x + 40.0,
            p.y + p.h + 40.0,
            MouseButton::Left,
            Modifiers::NONE,
        );
        assert_eq!(
            f.s.session.doc.caret(),
            (0, 0),
            "editor selection untouched"
        );
    }

    #[test]
    fn a_fired_hover_does_not_keep_the_event_loop_awake() {
        let mut f = fx(&[("a.txt", "hello world\n"), ("b.txt", "x")], false);
        f.s.paint();
        let r = f.s.editor_rect().unwrap();
        f.s.pointer_moved(r.x + 60.0, r.y + 10.0);
        let (_, _, deadline) = f.s.hover_pending.expect("pending hover");
        // Due: it fires; afterwards nothing is scheduled for the same
        // (past) deadline, or the loop would spin at full CPU.
        let t = f.s.tick(deadline + Duration::from_millis(1));
        assert_ne!(t.next, Some(deadline), "a past deadline is rescheduled");
        let t = f.s.tick(deadline + Duration::from_secs(5));
        assert_eq!(t.next, None, "idle once fired");
    }

    #[test]
    fn console_and_editor_scrollbars_show_independently() {
        let text: String = (0..600).map(|i| format!("line {i}\n")).collect();
        let mut f = fx(&[("a.txt", &text)], false);
        for i in 0..300 {
            crate::console::push(&format!("console line {i}"));
        }
        f.run("show_panel", json!({"panel": "console"}));
        f.s.paint();
        let ed = |f: &Fx| {
            f.s.editor_frame()
                .unwrap()
                .1
                .scrollbar
                .as_ref()
                .unwrap()
                .color
                .a
        };
        let pa = |f: &Fx| {
            f.s.panel_frame()
                .unwrap()
                .1
                .scrollbar
                .as_ref()
                .unwrap()
                .color
                .a
        };
        assert_eq!((ed(&f), pa(&f)), (0, 0), "hidden until used");
        // Scrolling the console shows its bar, not the editor's.
        let p = f.s.ui.rect(f.s.n.output).unwrap();
        f.s.scroll(p.x + 50.0, p.y + 30.0, 0.0, 50.0);
        f.s.paint();
        assert_eq!(
            pa(&f),
            crate::document::SCROLLBAR_ALPHA,
            "console bar shown"
        );
        assert_eq!(ed(&f), 0, "editor bar stays hidden");
        // And the other way round.
        f.s.panel_scrollbar_active = None;
        let r = f.s.editor_rect().unwrap();
        f.s.scroll(r.x + 100.0, r.y + 100.0, 0.0, -50.0);
        f.s.paint();
        assert_eq!(ed(&f), crate::document::SCROLLBAR_ALPHA, "editor bar shown");
        assert_eq!(pa(&f), 0, "console bar stays hidden");
    }

    #[test]
    fn scrollbar_fades_after_scrolling() {
        let text: String = (0..600).map(|i| format!("line {i}\n")).collect();
        let mut f = fx(&[("a.txt", &text), ("b.txt", "x")], false);
        let alpha = |f: &Fx| f.s.editor_frame().unwrap().1.scrollbar.unwrap().color.a;
        f.s.paint();
        assert_eq!(alpha(&f), 0, "hidden until used");
        let r = f.s.editor_rect().unwrap();
        f.s.scroll(r.x + 100.0, r.y + 100.0, 0.0, -50.0);
        f.s.paint();
        assert_eq!(
            alpha(&f),
            crate::document::SCROLLBAR_ALPHA,
            "shown after a scroll"
        );
        let t0 = f.s.scrollbar_active.unwrap();
        // Shown for a second (the next tick is due when the fade starts) ...
        let t = f.s.tick(t0 + Duration::from_millis(500));
        assert_eq!(t.next, Some(t0 + SCROLLBAR_HOLD));
        // ... then fading, a redraw per step ...
        let mid = t0 + SCROLLBAR_HOLD + SCROLLBAR_FADE / 2;
        let t = f.s.tick(mid);
        assert!(t.redraw);
        assert_eq!(t.next, Some(mid + FADE_STEP));
        f.s.fade_scrollbars(mid);
        let a = alpha(&f);
        assert!(a > 0 && a < crate::document::SCROLLBAR_ALPHA, "{a}");
        // ... and gone.
        let end = t0 + SCROLLBAR_HOLD + SCROLLBAR_FADE;
        assert!(f.s.tick(end).redraw);
        assert!(f.s.scrollbar_active.is_none());
        f.s.fade_scrollbars(end);
        assert_eq!(alpha(&f), 0);
        // The pointer over the bar brings it back.
        let sb = f.s.editor_frame().unwrap().1.scrollbar.unwrap();
        f.s.pointer_moved(r.x + sb.x + 1.0, r.y + 10.0);
        assert!(f.s.tick(Instant::now()).redraw);
        f.s.paint();
        assert_eq!(alpha(&f), crate::document::SCROLLBAR_ALPHA);
    }

    #[test]
    fn dropped_files_open_and_folders_join_the_sidebar() {
        let mut f = fx(&[("a.txt", "a\n")], false);
        let other = f.t.path().join("dropped");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join("d.txt"), "dropped text\n").unwrap();
        // What the window does for each dropped item.
        f.s.open_files(&[other.join("d.txt")]);
        assert_eq!(f.text(), "dropped text\n", "the file opens and is active");
        f.s.open_files(std::slice::from_ref(&other));
        let canon = std::fs::canonicalize(&other).unwrap();
        assert!(
            f.s.session.window().folders.contains(&canon),
            "{:?}",
            f.s.session.window().folders
        );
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
    fn a_document_in_an_unfocused_group_measures_text_like_the_focused_one() {
        let mut f = fx(FILES, false);
        layout(&mut f, TWO_COLS);
        f.run("move_to_group", json!({"group": 1}));
        f.s.paint();
        // Focus is in group 1; the document of group 0 is parked.
        let parked = f.s.session.group_active(0).unwrap();
        f.s.paint();
        assert!(
            f.s.session
                .document(parked)
                .unwrap()
                .layout_env()
                .is_some_and(|e| e.text.is_some()),
            "a parked document lays its phantom boxes out with the window's measurer"
        );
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

    // ---- Benchmarks (`cargo test --release -p hyperlime bench_ -- --ignored --nocapture`).
    // They time the editor core (command, buffer, highlighting, frame
    // building) with fake font metrics; GPU shaping and drawing are not
    // included. See PLAN.md "Performance" for the targets.

    /// A Rust-ish source of `lines` lines.
    fn bench_source(lines: usize) -> String {
        let mut s = String::new();
        for i in 0..lines {
            match i % 6 {
                0 => s.push_str(&format!("/// Doc comment for item {i}.\n")),
                1 => s.push_str(&format!(
                    "pub fn item_{i}(x: u32, name: &str) -> Option<u32> {{\n"
                )),
                2 => s.push_str("    let msg = format!(\"value {} of {}\", x, name);\n"),
                3 => s.push_str("    if x > 10 { return Some(x * 2); } // fast path\n"),
                4 => s.push_str("    None\n"),
                _ => s.push_str("}\n"),
            }
        }
        s
    }

    fn percentile(sorted: &[Duration], p: f64) -> Duration {
        sorted[((sorted.len() - 1) as f64 * p).round() as usize]
    }

    /// Paints, waits until the visible lines are highlighted and paints
    /// again with the new colours.
    fn settle(f: &mut Fx) {
        f.s.paint();
        f.s.session.doc.wait_highlighted();
        f.s.poll_background();
        f.s.paint();
    }

    #[test]
    #[ignore = "benchmark"]
    fn bench_typing_latency() {
        for lines in [1_000, 50_000] {
            let src = bench_source(lines);
            let mut f = fx(&[("big.rs", src.as_str())], false);
            settle(&mut f);
            // Type in the middle of the file.
            f.s.session.goto_row_col(lines / 2, 0);
            settle(&mut f);
            let mut keys = Vec::new();
            let mut recolor = Vec::new();
            for c in "let value = compute(42); // typed\n"
                .chars()
                .cycle()
                .take(300)
            {
                let t = Instant::now();
                let k = if c == '\n' {
                    "enter".to_owned()
                } else {
                    c.to_string()
                };
                f.key(&k);
                f.s.paint();
                keys.push(t.elapsed());
                if std::env::var_os("HL_BENCH_TRACE").is_some()
                    && t.elapsed() > Duration::from_millis(20)
                {
                    eprintln!("slow key {k:?} {:?}", t.elapsed());
                }
                settle(&mut f);
                recolor.push(t.elapsed());
            }
            keys.sort();
            recolor.sort();
            eprintln!(
                "BENCH typing {lines} lines: keystroke+frame p50 {:?} p99 {:?} max {:?}; until recoloured p50 {:?} p99 {:?}",
                percentile(&keys, 0.5),
                percentile(&keys, 0.99),
                keys[keys.len() - 1],
                percentile(&recolor, 0.5),
                percentile(&recolor, 0.99),
            );
        }
    }

    /// Jumping between the ends of a 1M-line file: every UI-thread step
    /// (the key with its frame, then background polls and frames while
    /// the highlighter catches up) must stay short.
    #[test]
    #[ignore = "benchmark"]
    fn bench_jump_in_large_file() {
        let src: String = (0..1_000_000)
            .map(|i| format!("let x{i} = {i}; // line {i}\n"))
            .collect();
        let mut f = fx(&[("big.rs", src.as_str())], false);
        settle(&mut f);
        let mut worst = Duration::ZERO;
        for (round, k) in ["primary+down", "primary+up", "primary+down", "primary+up"]
            .iter()
            .enumerate()
        {
            let t = Instant::now();
            f.key(k);
            let key = t.elapsed();
            let t = Instant::now();
            f.s.paint();
            let paint = t.elapsed();
            eprintln!("round {round} {k}: key {key:?} paint {paint:?}");
            worst = worst.max(key).max(paint);
            let end = Instant::now() + Duration::from_secs(3);
            while Instant::now() < end {
                let t = Instant::now();
                f.s.poll_background();
                let poll = t.elapsed();
                let t = Instant::now();
                f.s.paint();
                let paint = t.elapsed();
                if poll.max(paint) > Duration::from_millis(30) {
                    eprintln!("  slow: poll {poll:?} paint {paint:?}");
                }
                worst = worst.max(poll).max(paint);
                std::thread::sleep(Duration::from_millis(16));
            }
        }
        eprintln!("BENCH jump 1M lines: worst UI step {worst:?}");
    }

    /// Resident memory of this process in bytes (Linux only).
    fn rss_bytes() -> Option<u64> {
        let statm = std::fs::read_to_string("/proc/self/statm").ok()?;
        let pages: u64 = statm.split_whitespace().nth(1)?.parse().ok()?;
        Some(pages * 4096)
    }

    #[test]
    #[ignore = "benchmark"]
    fn bench_memory_per_buffer() {
        let src = bench_source(400_000); // ≈ 14 MB
        let mut f = fx(&[("small.txt", "x\n")], false);
        settle(&mut f);
        let path = f.t.path().join("proj/big.rs");
        std::fs::write(&path, &src).unwrap();
        let Some(before) = rss_bytes() else {
            eprintln!("BENCH memory: /proc/self/statm unavailable");
            return;
        };
        let t = Instant::now();
        f.s.session.open_files(std::slice::from_ref(&path));
        let loaded = rss_bytes().unwrap();
        settle(&mut f);
        let opened = t.elapsed();
        let after = rss_bytes().unwrap();
        // The idle parse of the whole file (its checkpoints stay cached).
        std::thread::sleep(Duration::from_secs(8));
        f.s.poll_background();
        let parsed = rss_bytes().unwrap();
        eprintln!(
            "BENCH memory stages: loaded +{:.1} MB, visible highlighted +{:.1} MB, fully parsed +{:.1} MB",
            (loaded.saturating_sub(before)) as f64 / 1_048_576.0,
            (after.saturating_sub(before)) as f64 / 1_048_576.0,
            (parsed.saturating_sub(before)) as f64 / 1_048_576.0,
        );
        let mb = |b: u64| b as f64 / 1_048_576.0;
        eprintln!(
            "BENCH memory: file {:.1} MB, resident +{:.1} MB ({:.2}x), open+highlight {:?}",
            mb(src.len() as u64),
            mb(after.saturating_sub(before)),
            after.saturating_sub(before) as f64 / src.len() as f64,
            opened,
        );
    }

    #[test]
    fn primary_click_on_tabs_multi_selects() {
        let mut f = fx(FILES, false);
        let c = f.t.path().join("proj/c.txt");
        f.s.session.open_path(&c);
        f.s.session
            .run_command("select_by_index", &json!({"index": 0}));
        f.s.paint();
        let primary = Modifiers {
            super_: cfg!(target_os = "macos"),
            ctrl: !cfg!(target_os = "macos"),
            ..Modifiers::NONE
        };
        let tab_mid = |s: &Shell, i: usize| {
            let r = s.ui.rect(s.n.tabs).unwrap();
            let t =
                s.ui.widget::<TabBar>(s.n.tabs)
                    .unwrap()
                    .tab_rect(i, r)
                    .unwrap();
            (t.x + t.w * 0.4, t.y + t.h / 2.0)
        };
        let click = |s: &mut Shell, (x, y): (f32, f32), m: Modifiers| {
            s.pointer_down(x, y, MouseButton::Left, m);
            s.pointer_up(x, y, MouseButton::Left, m);
            s.paint();
        };
        let first = f.s.session.active_id();
        let p = tab_mid(&f.s, 2);
        click(&mut f.s, p, primary);
        let sel = f.s.session.selected_sheets_in_group(0);
        assert_eq!(sel.len(), 2, "{sel:?}");
        assert!(sel.contains(&first));
        assert_ne!(f.s.session.active_id(), first, "the clicked tab is active");
        let bar = f.s.ui.widget::<TabBar>(f.s.n.tabs).unwrap();
        assert_eq!(bar.tabs().iter().filter(|t| t.selected).count(), 1);
        assert_eq!(bar.tabs().iter().filter(|t| t.also_selected).count(), 1);
        // Primary+click on a selected tab removes it again.
        let p = tab_mid(&f.s, 0);
        click(&mut f.s, p, primary);
        assert_eq!(f.s.session.selected_sheets_in_group(0).len(), 1);
        // Add it back, then a plain click selects one tab only.
        click(&mut f.s, p, primary);
        assert_eq!(f.s.session.selected_sheets_in_group(0).len(), 2);
        let p = tab_mid(&f.s, 1);
        click(&mut f.s, p, Modifiers::NONE);
        assert_eq!(f.s.session.selected_sheets_in_group(0).len(), 1);
    }

    #[test]
    fn image_file_opens_in_a_centred_image_sheet() {
        let mut f = fx(FILES, false);
        let path = f.t.path().join("proj/pic.png");
        let mut png = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut png, 30, 20);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            let mut w = enc.write_header().unwrap();
            w.write_image_data(&[255; 30 * 20 * 4]).unwrap();
        }
        std::fs::write(&path, &png).unwrap();
        f.s.session.open_path(&path);
        let d = f.s.session.active_id();
        assert!(f.s.session.is_image_sheet(d));
        assert!(!f.s.session.is_text_sheet(d));
        assert_eq!(f.s.session.doc.name(), "pic.png");
        let list = f.s.paint();
        let r = f.s.editor_rect().unwrap();
        let img = list
            .cmds
            .iter()
            .find_map(|c| match c {
                hl_ui::DrawCmd::Image { rect, image, .. } if image.width == 30 => Some(*rect),
                _ => None,
            })
            .expect("the image is drawn");
        assert_eq!((img.w, img.h), (30.0, 20.0), "not scaled up");
        let (cx, cy) = (img.x + img.w / 2.0, img.y + img.h / 2.0);
        assert!((cx - (r.x + r.w / 2.0)).abs() <= 1.0, "{img:?} in {r:?}");
        assert!((cy - (r.y + r.h / 2.0)).abs() <= 1.0, "{img:?} in {r:?}");
        // Saving never writes the empty buffer over the picture.
        f.s.session.run_command("save", &json!({}));
        assert_eq!(std::fs::read(&path).unwrap(), png);
        // Opening it again selects the same tab.
        f.s.session
            .run_command("select_by_index", &json!({"index": 0}));
        f.s.session.open_path(&path);
        assert_eq!(f.s.session.active_id(), d);
    }
}
