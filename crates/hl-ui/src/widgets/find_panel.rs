//! The find / replace / find-in-files panel (the bottom panel of Sublime
//! Text).
//!
//! # Structure
//!
//! [`FindPanel::build`] creates a vertical node of class `find_panel`
//! (width fill, height fit; the caller places it, normally at the bottom of
//! the window) with these rows (class `find_panel_row`, horizontal):
//!
//! 1. **options**: six [`OptionToggle`] nodes (class `icon_button_control`,
//!    glyphs `.*` regex, `Aa` case, `“”` whole word, `⟲` wrap, `≡` in
//!    selection, `✦` highlight matches). A toggle that is on has the
//!    `selected` attribute.
//! 2. **find**: `Label` "Find:", a [`TextLine`] (class `text_line_control`),
//!    and `Button`s (class `button_control`) *Find*, *Find Prev*, *Find All*
//!    (Find and Replace modes).
//! 3. **replace** (Replace and Find in Files modes): label "Replace:", a
//!    `TextLine`, and in Replace mode the buttons *Replace* and
//!    *Replace All*.
//! 4. **where** (Find in Files only): label "Where:", a `TextLine`, and the
//!    buttons *Find* (find in files) and *Replace* (find and replace in
//!    files).
//!
//! [`FindPanel::set_mode`] only toggles `LayoutStyle::hidden` on rows and
//! buttons; nothing is rebuilt. Fields keep their text across mode switches.
//!
//! # Frame loop integration
//!
//! A `TextLine` emits no notification the panel could use, and buttons would
//! otherwise carry stale arguments, so (like `QuickPanel`) the panel is
//! *polled*: after every `Ui::dispatch` the app calls [`FindPanel::sync`],
//! which returns the panel's own pending [`Action`]s (keyboard commands,
//! incremental find, history changes) to run alongside `Ui::take_actions`.
//! `sync` also refreshes the `selected` attribute of the toggles and the
//! arguments of the buttons, so a button click (an ordinary `Button` action
//! in `Ui::take_actions`) always carries the current pattern and options.
//!
//! # Actions (Sublime command names)
//!
//! All options are JSON booleans named like the fields of
//! `hl_search::FindOptions`: `regex`, `case_sensitive`, `whole_word`, `wrap`,
//! `in_selection`, `highlight_matches`, `preserve_case`.
//!
//! - `find_next {pattern, <options>}`, `find_prev`, `find_all`
//! - `replace_next {pattern, replacement, <options>}`, `replace_all`
//! - `find_in_files {pattern, where, <options>}`, plus `replacement` when the
//!   *Replace* button of the Find in Files mode was used
//! - `find_incremental {pattern, <options>}`: in incremental mode (Find mode
//!   only), emitted by `sync` when the pattern or an option changed by user
//!   action (typing, history, toggles); never for programmatic
//!   [`set_pattern`](FindPanel::set_pattern) / [`set_options`](FindPanel::set_options)
//! - `hide_panel {}`: Escape
//!
//! # Keys (when anything inside the panel has focus)
//!
//! | Key | Command |
//! |---|---|
//! | Enter | `find_next`; in the replace field (Replace mode) `replace_next`; in Find in Files mode `find_in_files` |
//! | Shift+Enter | `find_prev` |
//! | Alt+Enter | `find_all` |
//! | Primary+Alt+Enter | `replace_all` (Replace mode; otherwise like Alt+Enter) |
//! | Escape | `hide_panel` |
//! | Up / Down in the find field | previous / next pattern from the history |
//! | Alt+R, Alt+C, Alt+W, Alt+P, Alt+S, Alt+H, Alt+A | toggle regex, case sensitive, whole word, wrap around, in selection, highlight matches, preserve case (Sublime's Alt+A) |
//!
//! Enter and the option keys take effect on the next `sync`.
//!
//! # History
//!
//! The app records patterns with [`FindPanel::push_history`] (typically when
//! a find command runs); the last 20 distinct patterns are kept. Up / Down
//! in the find field walk through them; going past the newest entry restores
//! the text that was being typed.

use serde_json::{Map, Value, json};

use super::text_line::TextLine;
use super::{Button, Label};
use crate::event::{Button as MouseButton, Event, Handled, KeyCode, KeyInput};
use crate::geom::{Axis, Insets, Point, Size};
use crate::tree::{Action, EventCx, LayoutStyle, Length, MeasureCx, NodeId, PaintCx, Ui, Widget};
use crate::widget_any;

/// Maximum number of remembered patterns.
const HISTORY_LIMIT: usize = 20;

/// What the panel is currently for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FindMode {
    /// Find only.
    Find,
    /// Find and replace.
    Replace,
    /// Find (and replace) in files.
    FindInFiles,
}

/// One of the option toggles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FindOption {
    /// Regular expression.
    Regex,
    /// Case sensitive.
    CaseSensitive,
    /// Whole word.
    WholeWord,
    /// Wrap around.
    Wrap,
    /// In selection.
    InSelection,
    /// Highlight matches.
    HighlightMatches,
    /// Preserve the case of the matched text when replacing.
    PreserveCase,
}

impl FindOption {
    /// All options in display order.
    pub const ALL: [FindOption; 7] = [
        FindOption::Regex,
        FindOption::CaseSensitive,
        FindOption::WholeWord,
        FindOption::Wrap,
        FindOption::InSelection,
        FindOption::HighlightMatches,
        FindOption::PreserveCase,
    ];

    /// The JSON argument name (same as `hl_search::FindOptions`).
    pub fn name(self) -> &'static str {
        match self {
            FindOption::Regex => "regex",
            FindOption::CaseSensitive => "case_sensitive",
            FindOption::WholeWord => "whole_word",
            FindOption::Wrap => "wrap",
            FindOption::InSelection => "in_selection",
            FindOption::HighlightMatches => "highlight_matches",
            FindOption::PreserveCase => "preserve_case",
        }
    }

    /// The glyph on the toggle.
    pub fn glyph(self) -> &'static str {
        match self {
            FindOption::Regex => ".*",
            FindOption::CaseSensitive => "Aa",
            FindOption::WholeWord => "\u{201c}\u{201d}",
            FindOption::Wrap => "\u{27f2}",
            FindOption::InSelection => "\u{2261}",
            FindOption::HighlightMatches => "\u{2726}",
            FindOption::PreserveCase => "AB",
        }
    }

    /// The key (with Alt) that toggles the option.
    pub fn key(self) -> char {
        match self {
            FindOption::Regex => 'r',
            FindOption::CaseSensitive => 'c',
            FindOption::WholeWord => 'w',
            FindOption::Wrap => 'p',
            FindOption::InSelection => 's',
            FindOption::HighlightMatches => 'h',
            FindOption::PreserveCase => 'a',
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|o| o.name() == name)
    }

    fn from_key(c: char) -> Option<Self> {
        let c = c.to_ascii_lowercase();
        Self::ALL.into_iter().find(|o| o.key() == c)
    }
}

/// The option flags of the panel; the names mirror `hl_search::FindOptions`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FindPanelOptions {
    /// Regular expression.
    pub regex: bool,
    /// Case sensitive.
    pub case_sensitive: bool,
    /// Whole word.
    pub whole_word: bool,
    /// Wrap around.
    pub wrap: bool,
    /// Only in the selection.
    pub in_selection: bool,
    /// Highlight all matches.
    pub highlight_matches: bool,
    /// Preserve the case of the match when replacing.
    pub preserve_case: bool,
}

impl Default for FindPanelOptions {
    /// Same defaults as `hl_search::FindOptions` (wrap and highlight on).
    fn default() -> Self {
        Self {
            regex: false,
            case_sensitive: false,
            whole_word: false,
            wrap: true,
            in_selection: false,
            highlight_matches: true,
            preserve_case: false,
        }
    }
}

impl FindPanelOptions {
    /// Whether `option` is on.
    pub fn get(&self, option: FindOption) -> bool {
        match option {
            FindOption::Regex => self.regex,
            FindOption::CaseSensitive => self.case_sensitive,
            FindOption::WholeWord => self.whole_word,
            FindOption::Wrap => self.wrap,
            FindOption::InSelection => self.in_selection,
            FindOption::HighlightMatches => self.highlight_matches,
            FindOption::PreserveCase => self.preserve_case,
        }
    }

    /// Set `option`.
    pub fn set(&mut self, option: FindOption, on: bool) {
        match option {
            FindOption::Regex => self.regex = on,
            FindOption::CaseSensitive => self.case_sensitive = on,
            FindOption::WholeWord => self.whole_word = on,
            FindOption::Wrap => self.wrap = on,
            FindOption::InSelection => self.in_selection = on,
            FindOption::HighlightMatches => self.highlight_matches = on,
            FindOption::PreserveCase => self.preserve_case = on,
        }
    }
}

/// A command the panel can produce.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    FindNext,
    FindPrev,
    FindAll,
    ReplaceNext,
    ReplaceAll,
    FindInFiles,
    ReplaceInFiles,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pending {
    Cmd(Kind),
    /// History step; `true` = older.
    History(bool),
}

struct Texts {
    pattern: String,
    replacement: String,
    where_: String,
}

fn make_action(kind: Kind, opts: &FindPanelOptions, t: &Texts) -> (&'static str, Value) {
    let mut m = Map::new();
    m.insert("pattern".into(), json!(t.pattern));
    match kind {
        Kind::ReplaceNext | Kind::ReplaceAll | Kind::ReplaceInFiles => {
            m.insert("replacement".into(), json!(t.replacement));
        }
        _ => {}
    }
    if matches!(kind, Kind::FindInFiles | Kind::ReplaceInFiles) {
        m.insert("where".into(), json!(t.where_));
    }
    for o in FindOption::ALL {
        m.insert(o.name().into(), json!(opts.get(o)));
    }
    let name = match kind {
        Kind::FindNext => "find_next",
        Kind::FindPrev => "find_prev",
        Kind::FindAll => "find_all",
        Kind::ReplaceNext => "replace_next",
        Kind::ReplaceAll => "replace_all",
        Kind::FindInFiles | Kind::ReplaceInFiles => "find_in_files",
    };
    (name, Value::Object(m))
}

/// A small focusable toggle button for one [`FindOption`]. Sets its own
/// `selected` attribute and tells the parent (`Event::Child` named
/// `toggle` with `{"option", "on"}`).
#[derive(Debug)]
pub struct OptionToggle {
    option: FindOption,
}

impl OptionToggle {
    /// A toggle for `option`.
    pub fn new(option: FindOption) -> Self {
        Self { option }
    }

    fn toggle(&self, cx: &mut EventCx<'_>) {
        let on = !cx.attrs.has("selected");
        cx.set_attr("selected", on);
        cx.notify_parent("toggle", json!({ "option": self.option.name(), "on": on }));
    }
}

impl Widget for OptionToggle {
    fn measure(&mut self, cx: &mut MeasureCx<'_>, _max: Size) -> Size {
        let style = cx.text_style();
        cx.text.measure(self.option.glyph(), &style)
    }

    fn paint(&self, cx: &mut PaintCx<'_>) {
        let style = cx.text_style();
        let w = self.option.glyph().chars().count() as f32 * style.size_px * 0.6;
        let origin = Point::new(
            cx.content.x + ((cx.content.w - w) / 2.0).max(0.0),
            cx.content.y,
        );
        cx.list.text(origin, self.option.glyph().to_string(), style);
    }

    fn event(&mut self, cx: &mut EventCx<'_>, ev: &Event) -> Handled {
        match ev {
            Event::PointerDown {
                button: MouseButton::Left,
                ..
            } => Handled::Yes,
            Event::PointerUp {
                pos,
                button: MouseButton::Left,
                ..
            } => {
                if cx.rect.contains(*pos) {
                    self.toggle(cx);
                }
                Handled::Yes
            }
            Event::Key(k)
                if matches!(k.code, KeyCode::Enter | KeyCode::Char(' ')) && !k.mods.alt =>
            {
                self.toggle(cx);
                Handled::Yes
            }
            _ => Handled::No,
        }
    }

    fn focusable(&self) -> bool {
        true
    }

    widget_any!();
}

#[derive(Debug, Clone)]
struct ButtonSlot {
    node: NodeId,
    kind: Kind,
    modes: &'static [FindMode],
}

#[derive(Debug, Clone)]
struct Ids {
    find: NodeId,
    replace: NodeId,
    where_: NodeId,
    replace_row: NodeId,
    where_row: NodeId,
    toggles: Vec<(FindOption, NodeId)>,
    buttons: Vec<ButtonSlot>,
}

/// The panel widget (state only; the fields are child nodes). See the
/// [module docs](self).
#[derive(Debug)]
pub struct FindPanel {
    mode: FindMode,
    options: FindPanelOptions,
    incremental: bool,
    ids: Ids,
    pending: Vec<Pending>,
    options_changed: bool,
    seen_generation: u64,
    history: Vec<String>,
    history_pos: Option<usize>,
    draft: String,
}

const FIND_MODES: &[FindMode] = &[FindMode::Find, FindMode::Replace];
const REPLACE_ONLY: &[FindMode] = &[FindMode::Replace];
const FILES_ONLY: &[FindMode] = &[FindMode::FindInFiles];

fn row_layout() -> LayoutStyle {
    LayoutStyle {
        axis: Axis::Horizontal,
        width: Length::Fill(1.0),
        height: Length::Fit,
        gap: 6.0,
        ..LayoutStyle::default()
    }
}

fn label_layout() -> LayoutStyle {
    LayoutStyle {
        width: Length::Fixed(64.0),
        height: Length::Fixed(24.0),
        ..LayoutStyle::default()
    }
}

fn field_layout() -> LayoutStyle {
    LayoutStyle {
        width: Length::Fill(1.0),
        height: Length::Fixed(24.0),
        ..LayoutStyle::default()
    }
}

fn button_layout() -> LayoutStyle {
    LayoutStyle {
        height: Length::Fixed(24.0),
        padding: Insets::hv(8.0, 2.0),
        ..LayoutStyle::default()
    }
}

fn dummy_ids(n: NodeId) -> Ids {
    Ids {
        find: n,
        replace: n,
        where_: n,
        replace_row: n,
        where_row: n,
        toggles: Vec::new(),
        buttons: Vec::new(),
    }
}

impl FindPanel {
    /// Build the panel under `parent` in `mode` and return its node. The
    /// caller positions it (normally a flow child at the bottom of the
    /// window). The find field has no focus yet; see [`FindPanel::focus_find`].
    pub fn build(ui: &mut Ui, parent: NodeId, mode: FindMode) -> NodeId {
        let panel = ui
            .add(
                parent,
                "find_panel",
                LayoutStyle {
                    axis: Axis::Vertical,
                    width: Length::Fill(1.0),
                    height: Length::Fit,
                    gap: 4.0,
                    padding: Insets::all(4.0),
                    ..LayoutStyle::default()
                },
                // Placeholder ids; replaced below once the children exist.
                FindPanel::new(mode, dummy_ids(parent)),
            )
            .expect("find panel parent must exist");

        // Options row.
        let opt_row = ui
            .add(panel, "find_panel_row", row_layout(), super::Container)
            .expect("panel exists");
        let mut toggles = Vec::new();
        for o in FindOption::ALL {
            let id = ui
                .add(
                    opt_row,
                    "icon_button_control",
                    LayoutStyle {
                        width: Length::Fixed(28.0),
                        height: Length::Fixed(24.0),
                        ..LayoutStyle::default()
                    },
                    OptionToggle::new(o),
                )
                .expect("row exists");
            toggles.push((o, id));
        }

        // Find row.
        let find_row = ui
            .add(panel, "find_panel_row", row_layout(), super::Container)
            .expect("panel exists");
        let _ = ui.add(
            find_row,
            "label_control",
            label_layout(),
            Label::new("Find:"),
        );
        let find = ui
            .add(
                find_row,
                "text_line_control",
                field_layout(),
                TextLine::new(),
            )
            .expect("row exists");
        let mut buttons = Vec::new();
        let mut button =
            |ui: &mut Ui, row: NodeId, label: &str, kind: Kind, modes: &'static [FindMode]| {
                let node = ui
                    .add(
                        row,
                        "button_control",
                        button_layout(),
                        Button::new(label, "", Value::Null),
                    )
                    .expect("row exists");
                buttons.push(ButtonSlot { node, kind, modes });
            };
        button(ui, find_row, "Find", Kind::FindNext, FIND_MODES);
        button(ui, find_row, "Find Prev", Kind::FindPrev, FIND_MODES);
        button(ui, find_row, "Find All", Kind::FindAll, FIND_MODES);

        // Replace row.
        let replace_row = ui
            .add(panel, "find_panel_row", row_layout(), super::Container)
            .expect("panel exists");
        let _ = ui.add(
            replace_row,
            "label_control",
            label_layout(),
            Label::new("Replace:"),
        );
        let replace = ui
            .add(
                replace_row,
                "text_line_control",
                field_layout(),
                TextLine::new(),
            )
            .expect("row exists");
        button(ui, replace_row, "Replace", Kind::ReplaceNext, REPLACE_ONLY);
        button(
            ui,
            replace_row,
            "Replace All",
            Kind::ReplaceAll,
            REPLACE_ONLY,
        );

        // Where row.
        let where_row = ui
            .add(panel, "find_panel_row", row_layout(), super::Container)
            .expect("panel exists");
        let _ = ui.add(
            where_row,
            "label_control",
            label_layout(),
            Label::new("Where:"),
        );
        let where_ = ui
            .add(
                where_row,
                "text_line_control",
                field_layout(),
                TextLine::new(),
            )
            .expect("row exists");
        button(ui, where_row, "Find", Kind::FindInFiles, FILES_ONLY);
        button(ui, where_row, "Replace", Kind::ReplaceInFiles, FILES_ONLY);

        let ids = Ids {
            find,
            replace,
            where_,
            replace_row,
            where_row,
            toggles,
            buttons,
        };
        if let Some(p) = ui.widget_mut::<FindPanel>(panel) {
            p.ids = ids;
        }
        Self::apply_mode(ui, panel);
        Self::refresh(ui, panel);
        panel
    }

    fn new(mode: FindMode, ids: Ids) -> Self {
        Self {
            mode,
            options: FindPanelOptions::default(),
            incremental: false,
            ids,
            pending: Vec::new(),
            options_changed: false,
            seen_generation: 0,
            history: Vec::new(),
            history_pos: None,
            draft: String::new(),
        }
    }

    fn state(ui: &Ui, panel: NodeId) -> Option<&FindPanel> {
        ui.widget::<FindPanel>(panel)
    }

    /// The current mode.
    pub fn mode(ui: &Ui, panel: NodeId) -> Option<FindMode> {
        Self::state(ui, panel).map(|p| p.mode)
    }

    /// Switch mode: shows and hides rows and buttons (no rebuild). If the
    /// focused node got hidden, focus moves to the find field.
    pub fn set_mode(ui: &mut Ui, panel: NodeId, mode: FindMode) {
        let Some(p) = ui.widget_mut::<FindPanel>(panel) else {
            return;
        };
        p.mode = mode;
        Self::apply_mode(ui, panel);
        if let Some(f) = ui.focused()
            && !ui.focus_order().contains(&f)
        {
            Self::focus_find(ui, panel);
        }
    }

    fn apply_mode(ui: &mut Ui, panel: NodeId) {
        let Some(p) = Self::state(ui, panel) else {
            return;
        };
        let (mode, ids) = (p.mode, p.ids.clone());
        let set = |ui: &mut Ui, id: NodeId, hidden: bool| {
            if let Some(l) = ui.layout_mut(id) {
                l.hidden = hidden;
            }
        };
        set(ui, ids.replace_row, mode == FindMode::Find);
        set(ui, ids.where_row, mode != FindMode::FindInFiles);
        for b in &ids.buttons {
            set(ui, b.node, !b.modes.contains(&mode));
        }
    }

    /// Whether incremental find is on.
    pub fn incremental(ui: &Ui, panel: NodeId) -> bool {
        Self::state(ui, panel).is_some_and(|p| p.incremental)
    }

    /// Turn incremental find on or off (see the module docs).
    pub fn set_incremental(ui: &mut Ui, panel: NodeId, on: bool) {
        if let Some(p) = ui.widget_mut::<FindPanel>(panel) {
            p.incremental = on;
        }
    }

    /// The current options.
    pub fn options(ui: &Ui, panel: NodeId) -> FindPanelOptions {
        Self::state(ui, panel).map_or_else(FindPanelOptions::default, |p| p.options)
    }

    /// Set the options (updates the toggles; emits nothing).
    pub fn set_options(ui: &mut Ui, panel: NodeId, options: FindPanelOptions) {
        if let Some(p) = ui.widget_mut::<FindPanel>(panel) {
            p.options = options;
        }
        Self::refresh(ui, panel);
    }

    fn line_text(ui: &Ui, id: NodeId) -> String {
        ui.widget::<TextLine>(id)
            .map(|t| t.text().to_string())
            .unwrap_or_default()
    }

    /// The find pattern as typed.
    pub fn pattern(ui: &Ui, panel: NodeId) -> String {
        Self::state(ui, panel).map_or_else(String::new, |p| Self::line_text(ui, p.ids.find))
    }

    /// Replace the find pattern (e.g. "use selection for find"); the caret
    /// goes to the end. Emits nothing, not even in incremental mode.
    pub fn set_pattern(ui: &mut Ui, panel: NodeId, pattern: &str) {
        let Some(find) = Self::state(ui, panel).map(|p| p.ids.find) else {
            return;
        };
        let generation = ui.widget_mut::<TextLine>(find).map(|t| {
            t.set_text(pattern);
            t.generation()
        });
        if let (Some(g), Some(p)) = (generation, ui.widget_mut::<FindPanel>(panel)) {
            p.seen_generation = g;
            p.history_pos = None;
        }
        Self::refresh(ui, panel);
    }

    /// The replacement text.
    pub fn replacement(ui: &Ui, panel: NodeId) -> String {
        Self::state(ui, panel).map_or_else(String::new, |p| Self::line_text(ui, p.ids.replace))
    }

    /// Set the replacement text.
    pub fn set_replacement(ui: &mut Ui, panel: NodeId, text: &str) {
        if let Some(id) = Self::state(ui, panel).map(|p| p.ids.replace)
            && let Some(t) = ui.widget_mut::<TextLine>(id)
        {
            t.set_text(text);
        }
        Self::refresh(ui, panel);
    }

    /// The "Where" text of Find in Files.
    pub fn where_text(ui: &Ui, panel: NodeId) -> String {
        Self::state(ui, panel).map_or_else(String::new, |p| Self::line_text(ui, p.ids.where_))
    }

    /// Set the "Where" text.
    pub fn set_where(ui: &mut Ui, panel: NodeId, text: &str) {
        if let Some(id) = Self::state(ui, panel).map(|p| p.ids.where_)
            && let Some(t) = ui.widget_mut::<TextLine>(id)
        {
            t.set_text(text);
        }
        Self::refresh(ui, panel);
    }

    /// The find field's node.
    pub fn find_field(ui: &Ui, panel: NodeId) -> Option<NodeId> {
        Self::state(ui, panel).map(|p| p.ids.find)
    }

    /// The replace field's node.
    pub fn replace_field(ui: &Ui, panel: NodeId) -> Option<NodeId> {
        Self::state(ui, panel).map(|p| p.ids.replace)
    }

    /// The where field's node.
    pub fn where_field(ui: &Ui, panel: NodeId) -> Option<NodeId> {
        Self::state(ui, panel).map(|p| p.ids.where_)
    }

    /// The toggle node of `option`.
    pub fn toggle_node(ui: &Ui, panel: NodeId, option: FindOption) -> Option<NodeId> {
        Self::state(ui, panel)?
            .ids
            .toggles
            .iter()
            .find(|(o, _)| *o == option)
            .map(|(_, n)| *n)
    }

    /// Focus the find field and select its text.
    pub fn focus_find(ui: &mut Ui, panel: NodeId) {
        let Some(find) = Self::state(ui, panel).map(|p| p.ids.find) else {
            return;
        };
        ui.set_focus(Some(find));
        if let Some(t) = ui.widget_mut::<TextLine>(find) {
            t.select_all();
        }
    }

    /// Remember `pattern` (ignored when empty; duplicates move to the
    /// newest position; at most 20 are kept).
    pub fn push_history(ui: &mut Ui, panel: NodeId, pattern: &str) {
        let Some(p) = ui.widget_mut::<FindPanel>(panel) else {
            return;
        };
        p.history_pos = None;
        if pattern.is_empty() {
            return;
        }
        p.history.retain(|h| h != pattern);
        p.history.push(pattern.to_string());
        if p.history.len() > HISTORY_LIMIT {
            let extra = p.history.len() - HISTORY_LIMIT;
            p.history.drain(..extra);
        }
    }

    /// The remembered patterns, oldest first.
    pub fn history(ui: &Ui, panel: NodeId) -> Vec<String> {
        Self::state(ui, panel).map_or_else(Vec::new, |p| p.history.clone())
    }

    fn history_step(&mut self, older: bool, current: &str) -> Option<String> {
        let len = self.history.len();
        if len == 0 {
            return None;
        }
        let pos = match (older, self.history_pos) {
            (true, None) => {
                self.draft = current.to_string();
                len - 1
            }
            (true, Some(0)) | (false, None) => return None,
            (true, Some(i)) => i - 1,
            (false, Some(i)) if i + 1 < len => i + 1,
            (false, Some(_)) => {
                self.history_pos = None;
                return Some(self.draft.clone());
            }
        };
        self.history_pos = Some(pos);
        Some(self.history[pos].clone())
    }

    fn texts(ui: &Ui, ids: &Ids) -> Texts {
        Texts {
            pattern: Self::line_text(ui, ids.find),
            replacement: Self::line_text(ui, ids.replace),
            where_: Self::line_text(ui, ids.where_),
        }
    }

    /// Update the toggles' `selected` attribute and the buttons' arguments.
    fn refresh(ui: &mut Ui, panel: NodeId) {
        let Some(p) = Self::state(ui, panel) else {
            return;
        };
        let (ids, opts) = (p.ids.clone(), p.options);
        let texts = Self::texts(ui, &ids);
        for (o, node) in &ids.toggles {
            ui.set_attr(*node, "selected", opts.get(*o));
        }
        for b in &ids.buttons {
            let (name, args) = make_action(b.kind, &opts, &texts);
            if let Some(btn) = ui.widget_mut::<Button>(b.node) {
                btn.command = name.to_string();
                btn.args = args;
            }
        }
    }

    /// Poll the panel after dispatching events; see the
    /// [module docs](self). Returns the actions the panel itself produced.
    pub fn sync(ui: &mut Ui, panel: NodeId) -> Vec<Action> {
        let Some(p) = ui.widget_mut::<FindPanel>(panel) else {
            return Vec::new();
        };
        let pending = std::mem::take(&mut p.pending);
        let options_changed = std::mem::take(&mut p.options_changed);
        let ids = p.ids.clone();

        // History steps rewrite the find field.
        let mut history_changed = false;
        for item in &pending {
            if let Pending::History(older) = item {
                let current = Self::line_text(ui, ids.find);
                let next = ui
                    .widget_mut::<FindPanel>(panel)
                    .and_then(|p| p.history_step(*older, &current));
                if let Some(text) = next {
                    if let Some(t) = ui.widget_mut::<TextLine>(ids.find) {
                        t.set_text(text);
                    }
                    history_changed = true;
                }
            }
        }
        let generation = ui
            .widget::<TextLine>(ids.find)
            .map_or(0, TextLine::generation);
        let Some(p) = ui.widget_mut::<FindPanel>(panel) else {
            return Vec::new();
        };
        let text_changed = generation != p.seen_generation;
        p.seen_generation = generation;
        if text_changed && !history_changed {
            p.history_pos = None;
        }
        let (mode, opts, incremental) = (p.mode, p.options, p.incremental);

        Self::refresh(ui, panel);
        let texts = Self::texts(ui, &ids);
        let mut out = Vec::new();
        let mut push = |kind_name: &str, args: Value| {
            out.push(Action {
                source: panel,
                command: kind_name.to_string(),
                args,
            });
        };
        if incremental && mode == FindMode::Find && (text_changed || options_changed) {
            let (_, args) = make_action(Kind::FindNext, &opts, &texts);
            push("find_incremental", args);
        }
        for item in pending {
            if let Pending::Cmd(kind) = item {
                let (name, args) = make_action(kind, &opts, &texts);
                push(name, args);
            }
        }
        out
    }

    fn key(&mut self, cx: &mut EventCx<'_>, k: KeyInput) -> Handled {
        let m = k.mods;
        match k.code {
            KeyCode::Escape => {
                cx.emit("hide_panel", json!({}));
                Handled::Yes
            }
            KeyCode::Char(c) if m.alt && !m.shift => {
                let Some(option) = FindOption::from_key(c) else {
                    return Handled::No;
                };
                let on = !self.options.get(option);
                self.options.set(option, on);
                self.options_changed = true;
                cx.request_paint();
                Handled::Yes
            }
            KeyCode::Enter => {
                let kind = if self.mode == FindMode::FindInFiles {
                    Kind::FindInFiles
                } else if m.alt && m.primary() && self.mode == FindMode::Replace {
                    Kind::ReplaceAll
                } else if m.alt {
                    Kind::FindAll
                } else if m.shift {
                    Kind::FindPrev
                } else if self.mode == FindMode::Replace && cx.target == self.ids.replace {
                    Kind::ReplaceNext
                } else {
                    Kind::FindNext
                };
                self.pending.push(Pending::Cmd(kind));
                cx.request_paint();
                Handled::Yes
            }
            KeyCode::Up | KeyCode::Down
                if cx.target == self.ids.find && !m.shift && !m.alt && !m.ctrl && !m.super_ =>
            {
                self.pending.push(Pending::History(k.code == KeyCode::Up));
                cx.request_paint();
                Handled::Yes
            }
            _ => Handled::No,
        }
    }
}

impl Widget for FindPanel {
    fn event(&mut self, cx: &mut EventCx<'_>, ev: &Event) -> Handled {
        match ev {
            Event::Child { name, args, .. } if name == "toggle" => {
                let option = args
                    .get("option")
                    .and_then(Value::as_str)
                    .and_then(FindOption::from_name);
                let on = args.get("on").and_then(Value::as_bool);
                if let (Some(option), Some(on)) = (option, on) {
                    self.options.set(option, on);
                    self.options_changed = true;
                    cx.request_paint();
                }
                Handled::Yes
            }
            Event::Key(k) => self.key(cx, *k),
            _ => Handled::No,
        }
    }

    widget_any!();
}
