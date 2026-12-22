//! Context menus, the sidebar file operations and the input panel of the
//! shell.
//!
//! # Popup menus
//!
//! Context menus are drawn in the window (not as native pop-ups: muda's
//! pop-up entry points are `unsafe`, which this crate forbids, and an
//! in-window menu behaves the same on every platform). A menu is a quick
//! panel overlay at the pointer ([`Shell::open_menu`]): one row per
//! [`Entry`], a check mark column, the shortcut text on the right, `▸` for
//! submenus. Typing filters the rows (handy for the long Syntax list).
//! Choosing a command row runs it in this window; choosing a submenu row
//! replaces the panel with the submenu; a disabled row just closes the
//! menu.
//!
//! The menus come from [`crate::menu_model`] through the session:
//! the editor ([`Shell::editor_context_menu`], a right click), tabs
//! (`tab_context_menu`), the sidebar (`context_menu` from the tree) and the
//! status bar segments (`status_bar_menu`).
//!
//! # Input panel
//!
//! `sidebar_new_file`'s name prompt, `sidebar_new_folder` and
//! `sidebar_rename` ask for a name in an [`InputPanel`] at the bottom of the
//! window. Enter carries it out ([`Shell::input_accept`]), Escape or a
//! click elsewhere cancels.

use std::path::{Path, PathBuf};

use hl_ui::widgets::quick_panel::{QuickPanel, QuickPanelItem};
use hl_ui::{NodeId, Point, Rect};
use serde_json::{Value, json};

use super::{GotoQuery, OPEN_FILES, Overlay, OverlayKind, Shell, Target};
use crate::input_panel::{self, InputPanel};
use crate::menu_model::Entry;
use crate::sidebar_ops;

/// Logical width of a popup menu.
const MENU_WIDTH: f32 = 320.0;

/// The width of a popup menu (logical px): plugin menus use it too.
pub(super) fn menu_width() -> f32 {
    MENU_WIDTH
}
/// Rows a popup menu shows before it scrolls (see `open_overlay_at`).
const MENU_ROWS: usize = 10;

/// What the open input panel will do with its text.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum InputKind {
    /// Create a file in this folder.
    NewFile(PathBuf),
    /// Create a folder in this folder.
    NewFolder(PathBuf),
    /// Rename this path.
    Rename(PathBuf),
    /// A plugin's `window.show_input_panel`: Enter fires `done` with the
    /// text, every change `change` with the text, Escape or a click outside
    /// `cancel` (all as `callback` notifications to the host).
    Plugin {
        done: u64,
        change: Option<u64>,
        cancel: u64,
        /// The input generation the change callback was last sent for.
        sent_generation: u64,
    },
}

/// The open input panel.
#[derive(Debug)]
pub(super) struct InputState {
    pub(super) node: NodeId,
    pub(super) kind: InputKind,
}

/// The row text of an entry: check column, caption, submenu arrow.
fn row_text(e: &Entry) -> String {
    let mark = if e.checked {
        "\u{2713} "
    } else if e.checkbox {
        "   "
    } else {
        ""
    };
    format!("{mark}{}", e.caption)
}

impl Shell {
    /// The menu bar's menus with the entries that depend on the window's
    /// panels adjusted: "Show Console" reads "Hide Console" while the
    /// console is shown.
    pub fn main_menu_entries(&mut self) -> Vec<Entry> {
        let mut entries = self.session.main_menu_entries();
        if self.output_panel_visible() && self.active_panel.as_deref() == Some("output.console") {
            fn rename(es: &mut [Entry]) {
                for e in es {
                    let console = e.command.as_deref() == Some("show_panel")
                        && e.args.get("panel").and_then(Value::as_str) == Some("console");
                    if console {
                        e.caption = "Hide Console".into();
                    }
                    rename(&mut e.children);
                }
            }
            rename(&mut entries);
        }
        entries
    }

    // ---- popup menus -----------------------------------------------------

    /// Where a menu of `rows` rows (`row_h` logical px each) goes: its
    /// top-left corner near `(x, y)` (physical px), moved left and up as far
    /// as needed to stay inside the window. The height is the panel's
    /// starting one; it fits itself to its rows.
    pub(super) fn menu_rect(&self, x: f32, y: f32, rows: usize, row_h: f32) -> Rect {
        let (win_w, win_h) = (
            self.size_px.0 as f32 / self.scale,
            self.size_px.1 as f32 / self.scale,
        );
        let w = MENU_WIDTH.min(win_w);
        // Input row + rows + chrome, as the panel will size itself.
        let est_h = 42.0 + rows.min(MENU_ROWS) as f32 * row_h;
        let rx = (x / self.scale).min(win_w - w).max(0.0);
        let ry = (y / self.scale).min(win_h - est_h - 4.0).max(0.0);
        Rect::new(rx, ry, w, 28.0)
    }

    /// Shows `entries` as a popup menu with its top-left corner near the
    /// window position `(x, y)` (physical px), kept inside the window.
    /// Separators are not shown.
    pub(super) fn open_menu(&mut self, entries: Vec<Entry>, x: f32, y: f32) {
        self.hide_overlay();
        self.close_input();
        self.session.hide_popup();
        let mut items = Vec::new();
        let mut targets = Vec::new();
        for e in entries.iter().filter(|e| !e.separator) {
            let mut item = QuickPanelItem::new(row_text(e));
            if e.is_submenu() {
                item = item.with_annotation("\u{25B8}");
                targets.push(if e.enabled {
                    Target::Menu(e.children.clone(), (x, y))
                } else {
                    Target::Nothing
                });
            } else {
                if let Some(s) = &e.shortcut {
                    item = item.with_annotation(s);
                }
                targets.push(match &e.command {
                    Some(c) if e.enabled => Target::Command(c.clone(), e.args.clone()),
                    _ => Target::Nothing,
                });
            }
            items.push(item);
        }
        if items.is_empty() {
            return;
        }
        let rect = self.menu_rect(x, y, items.len(), 26.0);
        let overlay = Overlay {
            kind: OverlayKind::Menu,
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
        };
        self.open_overlay_at(overlay, QuickPanel::new(items), rect, "", "Filter");
    }

    /// The editor's context menu at `(x, y)` (window px): the buffer
    /// position there picks the spelling entries (a misspelled word under
    /// the pointer, not at the caret).
    pub(super) fn editor_context_menu(&mut self, x: f32, y: f32) {
        let point = if self.over_editor(x, y) {
            let (lx, ly) = self.local((x, y));
            self.point_at(lx, ly)
        } else {
            None
        };
        let entries = self.session.context_menu_entries_at(point);
        self.open_menu(entries, x, y);
    }

    /// The shell commands of the menus: `context_menu` (sidebar row or the
    /// editor), `tab_context_menu`, `status_bar_menu`, `reveal_in_side_bar`
    /// and the `sidebar_*` file operations.
    pub(super) fn menu_command(&mut self, name: &str, args: &Value) {
        let pos = |args: &Value| {
            let n = |k: &str, d: f32| args.get(k).and_then(Value::as_f64).map_or(d, |v| v as f32);
            (n("x", self.ed.mouse_pos.0), n("y", self.ed.mouse_pos.1))
        };
        let path_arg = |k: &str| args.get(k).and_then(Value::as_str).map(PathBuf::from);
        match name {
            "context_menu" => {
                let (x, y) = pos(args);
                match args.get("id").and_then(Value::as_u64) {
                    Some(id) => self.sidebar_context_menu(id, x, y),
                    None => self.editor_context_menu(x, y),
                }
            }
            "tab_context_menu" => {
                if let Some(id) = args.get("id").and_then(Value::as_u64) {
                    let (x, y) = pos(args);
                    let entries = self.session.tab_menu_entries(id);
                    self.open_menu(entries, x, y);
                }
            }
            "status_bar_menu" => {
                if let Some(seg) = args.get("segment").and_then(Value::as_str) {
                    let (x, y) = pos(args);
                    let entries = self.session.status_menu_entries(seg);
                    self.open_menu(entries, x, y);
                }
            }
            "reveal_in_side_bar" => self.reveal_in_side_bar(args),
            "sidebar_new_file" => {
                if let Some(dir) = path_arg("dir") {
                    self.open_input(InputKind::NewFile(dir), "New file name:", "");
                }
            }
            "sidebar_new_folder" => {
                if let Some(dir) = path_arg("dir") {
                    self.open_input(InputKind::NewFolder(dir), "New folder name:", "");
                }
            }
            "sidebar_rename" => {
                if let Some(p) = path_arg("path") {
                    let current = p
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    self.open_input(InputKind::Rename(p), "Rename to:", &current);
                }
            }
            "sidebar_delete" => {
                if let Some(p) = path_arg("path") {
                    self.delete_path(&p);
                }
            }
            "sidebar_reveal" => {
                if let Some(p) = path_arg("path") {
                    self.reveal_path(&p);
                }
            }
            "sidebar_copy_path" => {
                if let Some(p) = path_arg("path") {
                    self.session.clipboard_set(p.to_string_lossy().into_owned());
                    self.set_message("Copied the path".into());
                }
            }
            _ => self.default_file_command(name, args),
        }
    }

    /// The Default package's file commands
    /// ([`DEFAULT_FILE_COMMANDS`](crate::commands::DEFAULT_FILE_COMMANDS)),
    /// with Sublime's argument names: `dirs` / `paths` / `files` lists (the
    /// first entry is used where one path is meant), `file`, `dir`, `url`.
    fn default_file_command(&mut self, name: &str, args: &Value) {
        let list = |k: &str| -> Vec<PathBuf> {
            args.get(k)
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(PathBuf::from)
                        .collect()
                })
                .unwrap_or_default()
        };
        let one = |k: &str| list(k).into_iter().next();
        let str_arg = |k: &str| args.get(k).and_then(Value::as_str).map(str::to_owned);
        let active_path = self.session.doc.path().map(Path::to_path_buf);
        match name {
            "new_file_at" => {
                if let Some(dir) = one("dirs") {
                    self.open_input(InputKind::NewFile(dir), "New file name:", "");
                }
            }
            "new_folder" => {
                if let Some(dir) = one("dirs") {
                    self.open_input(InputKind::NewFolder(dir), "New folder name:", "");
                }
            }
            "rename_path" => {
                if let Some(p) = one("paths") {
                    let current = p
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    self.open_input(InputKind::Rename(p), "Rename to:", &current);
                }
            }
            "delete_file" => {
                for p in list("files") {
                    self.delete_path(&p);
                }
            }
            "delete_folder" => {
                for p in list("dirs") {
                    self.delete_path(&p);
                }
            }
            "open_containing_folder" => {
                if let Some(p) = str_arg("file").map(PathBuf::from).or(active_path) {
                    self.reveal_path(&p);
                }
            }
            "open_dir" => {
                if let Some(d) = str_arg("dir") {
                    // Revealing a child selects nothing visible: open the
                    // folder itself.
                    self.reveal_path(&PathBuf::from(d).join("."));
                }
            }
            "find_in_folder" => {
                let dirs: Vec<String> = list("dirs")
                    .iter()
                    .map(|d| d.to_string_lossy().into_owned())
                    .collect();
                self.run_command(
                    "show_panel",
                    &serde_json::json!({"panel": "find_in_files", "where": dirs.join(", ")}),
                );
            }
            "copy_path" | "copy_file_name" => {
                let Some(p) = active_path else {
                    self.set_message("The file has not been saved".into());
                    return;
                };
                let text = if name == "copy_path" {
                    p.to_string_lossy().into_owned()
                } else {
                    p.file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default()
                };
                self.session.clipboard_set(text);
                self.set_message(if name == "copy_path" {
                    "Copied the path".into()
                } else {
                    "Copied the file name".into()
                });
            }
            "open_url" => match str_arg("url") {
                Some(url) if sidebar_ops::is_openable_url(&url) => {
                    #[cfg(test)]
                    {
                        self.opened_url = Some(url.clone());
                    }
                    #[cfg(not(test))]
                    if let Err(e) = sidebar_ops::open_url(&url) {
                        self.set_message(format!("Could not open {url}: {e}"));
                    }
                }
                Some(url) => self.set_message(format!("Not opening {url}: unsupported scheme")),
                None => {}
            },
            _ => {}
        }
    }

    // ---- sidebar -------------------------------------------------------------

    /// The path of sidebar row `id` (a folder entry, or a row of the OPEN
    /// FILES section).
    fn sidebar_path(&self, id: u64) -> Option<PathBuf> {
        if id > OPEN_FILES {
            return self
                .session
                .document(id - OPEN_FILES)
                .and_then(|d| d.path().map(Path::to_path_buf));
        }
        self.tree.paths.get(&id).cloned()
    }

    fn sidebar_context_menu(&mut self, id: u64, x: f32, y: f32) {
        let Some(path) = self.sidebar_path(id) else {
            return;
        };
        let is_root = id <= OPEN_FILES && self.tree.folders.contains(&path);
        let is_dir = path.is_dir();
        let mut entries = crate::menu_model::sidebar_menu(&path, is_dir, is_root);
        if !is_dir && crate::git::find_repo(&path).is_some() {
            entries.extend(crate::menu_model::git_sidebar_entries(&path));
        }
        self.open_menu(entries, x, y);
    }

    /// Reloads the sidebar listing of `dir` after a file operation.
    fn refresh_dir(&mut self, dir: &Path) {
        self.sync_dir(dir);
    }

    fn delete_path(&mut self, path: &Path) {
        match sidebar_ops::move_to_trash(path) {
            Ok(()) => {
                self.session.path_deleted(path);
                self.drain_session();
                if let Some(parent) = path.parent() {
                    self.refresh_dir(parent);
                }
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
                self.set_message(format!("Moved {} to the Trash", name.unwrap_or_default()));
            }
            Err(e) => self.set_message(format!("Delete failed: {e}")),
        }
    }

    fn reveal_path(&mut self, path: &Path) {
        #[cfg(test)]
        {
            self.revealed_in_finder = Some(path.to_path_buf());
        }
        #[cfg(not(test))]
        if let Err(e) = sidebar_ops::reveal(path) {
            self.set_message(format!("Reveal failed: {e}"));
        }
        let _ = path;
    }

    /// `reveal_in_side_bar {id}`: shows the sidebar with tab `id`'s file
    /// selected.
    fn reveal_in_side_bar(&mut self, args: &Value) {
        if let Some(id) = args.get("id").and_then(Value::as_u64) {
            self.session.activate(id);
            self.drain_session();
        }
        self.session.window_mut().sidebar_visible = true;
        self.tree.revealed = None;
        self.reveal_active_file();
    }

    // ---- input panel ---------------------------------------------------------

    /// Opens a plugin input panel (`window.show_input_panel`) above the
    /// status bar. There is no input view behind it this wave (the panel is
    /// a widget), so the API returns `0`.
    pub fn open_plugin_input(
        &mut self,
        caption: &str,
        initial: &str,
        done: u64,
        change: Option<u64>,
        cancel: u64,
    ) {
        self.open_input(
            InputKind::Plugin {
                done,
                change,
                cancel,
                sent_generation: 0,
            },
            caption,
            initial,
        );
        // The initial text is not a change: start from its generation.
        if let Some(i) = &mut self.input
            && let InputKind::Plugin {
                sent_generation, ..
            } = &mut i.kind
        {
            *sent_generation = input_panel::InputPanel::generation(&self.ui, i.node).unwrap_or(0);
        }
    }

    /// Opens the input panel above the status bar.
    fn open_input(&mut self, kind: InputKind, prompt: &str, initial: &str) {
        self.hide_overlay();
        self.close_input();
        self.ensure_layout();
        let win_w = self.size_px.0 as f32 / self.scale;
        let status_top = self
            .ui
            .rect(self.n.status)
            .map_or(self.size_px.1 as f32, |r| r.y)
            / self.scale;
        let rect = Rect::new(
            12.0,
            (status_top - input_panel::HEIGHT - 8.0).max(0.0),
            (win_w - 24.0).max(100.0),
            input_panel::HEIGHT,
        );
        let node = InputPanel::build(&mut self.ui, self.n.root, rect, prompt, initial);
        self.input = Some(InputState { node, kind });
        self.ensure_layout();
    }

    /// Closes the input panel without doing anything. A plugin input panel
    /// is cancelled: its `cancel` token fires.
    pub(super) fn close_input(&mut self) {
        if let Some(i) = self.input.take() {
            if let InputKind::Plugin { cancel, .. } = i.kind {
                self.queue_plugin_callback(cancel, json!([]));
            }
            self.ui.remove(i.node);
            self.ui.set_focus(Some(self.n.embed));
            self.frame = None;
        }
    }

    /// True if the input panel is open and `pos` is outside it.
    pub(super) fn input_outside(&self, pos: Point) -> bool {
        let Some(i) = &self.input else { return false };
        let mut cur = self.ui.hit_test(pos);
        while let Some(n) = cur {
            if n == i.node {
                return false;
            }
            cur = self.ui.parent(n);
        }
        true
    }

    /// Enter in the input panel: carries out the operation with the text.
    pub(super) fn input_accept(&mut self) {
        let Some(state) = self.input.as_ref() else {
            return;
        };
        if matches!(state.kind, InputKind::Plugin { .. }) {
            // A plugin input panel: the done token fires with the text (no
            // cancel token, the panel is accepted).
            let state = self.input.take().unwrap();
            let text = InputPanel::text(&self.ui, state.node).unwrap_or_default();
            let InputKind::Plugin { done, .. } = state.kind else {
                return;
            };
            self.ui.remove(state.node);
            self.ui.set_focus(Some(self.n.embed));
            self.frame = None;
            self.queue_plugin_callback(done, json!([text]));
            return;
        }
        let text = InputPanel::text(&self.ui, state.node).unwrap_or_default();
        let kind = state.kind.clone();
        if let Err(e) = sidebar_ops::validate_name(&text) {
            // Keep the panel open so the name can be fixed.
            self.set_message(e);
            return;
        }
        self.close_input();
        match kind {
            InputKind::NewFile(dir) => match sidebar_ops::create_file(&dir, &text) {
                Ok(p) => {
                    self.refresh_dir(&dir);
                    self.session.open_path(&p);
                    self.drain_session();
                }
                Err(e) => self.set_message(e),
            },
            InputKind::NewFolder(dir) => match sidebar_ops::create_dir(&dir, &text) {
                Ok(_) => self.refresh_dir(&dir),
                Err(e) => self.set_message(e),
            },
            InputKind::Rename(path) => match sidebar_ops::rename(&path, &text) {
                Ok(new) => {
                    self.session.path_renamed(&path, &new);
                    self.drain_session();
                    if let Some(parent) = path.parent() {
                        self.refresh_dir(parent);
                    }
                }
                Err(e) => self.set_message(e),
            },
            // Handled (and returned) before the name validation above.
            InputKind::Plugin { .. } => {}
        }
    }

    /// True while the input panel is open.
    #[cfg(test)]
    pub fn input_open(&self) -> bool {
        self.input.is_some()
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use hl_keymap::{KeyPress, Platform};
    use hl_render::{FrameLine, TextViewFrame, WrapRows};
    use hl_ui::MonoMeasure;
    use hl_ui::widgets::find_panel::FindPanel;
    use hl_ui::widgets::status_bar::StatusBar;
    use hl_ui::widgets::tab_bar::TabBar;
    use hl_ui::widgets::text_line::TextLine;
    use serde_json::json;

    use super::*;
    use crate::frame::{self, Metrics};
    use crate::paths::DataDirs;
    use crate::session::Session;

    /// Fixed-pitch metrics, as in the shell tests.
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
        root: PathBuf,
        s: Shell,
    }

    impl Fx {
        fn root(&self) -> PathBuf {
            let _ = &self.t;
            self.root.clone()
        }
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
        fn rows(&self) -> Vec<String> {
            self.s.overlay_rows()
        }
        /// Chooses the menu row whose text contains `needle`.
        fn choose(&mut self, needle: &str) {
            let panel = self.s.overlay.as_ref().unwrap().panel;
            let p = self.s.ui.widget::<QuickPanel>(panel).unwrap();
            let i = p
                .filtered_indices()
                .into_iter()
                .find(|&i| p.items()[i].trigger.contains(needle))
                .unwrap_or_else(|| panic!("no row {needle} in {:?}", self.rows()));
            let target = self.s.overlay.as_ref().unwrap().targets[i].clone();
            self.s.close_overlay(false, false);
            self.s.run_target(&target);
        }
        /// Fills the input panel and presses Enter.
        fn answer(&mut self, text: &str) {
            let node = self.s.input.as_ref().expect("input panel open").node;
            let input = self.s.ui.children(node)[1];
            self.s
                .ui
                .widget_mut::<TextLine>(input)
                .unwrap()
                .set_text(text);
            self.key("enter");
        }
        fn tree_row_id(&self, path: &Path) -> u64 {
            *self
                .s
                .tree
                .paths
                .iter()
                .find(|(_, p)| p.as_path() == path)
                .map(|(i, _)| i)
                .unwrap_or_else(|| panic!("{} not in the tree", path.display()))
        }
        /// The paths of the entries the sidebar currently lists.
        fn listed(&self) -> Vec<PathBuf> {
            let t = self
                .s
                .ui
                .widget::<hl_ui::widgets::tree_view::TreeView>(self.s.n.tree)
                .unwrap();
            t.visible_rows()
                .iter()
                .filter_map(|(id, _)| t.node(*id)?.entry.path.clone())
                .map(PathBuf::from)
                .collect()
        }
        fn titles(&mut self) -> Vec<String> {
            self.s.paint();
            self.s
                .ui
                .widget::<TabBar>(self.s.n.tabs)
                .unwrap()
                .tabs()
                .iter()
                .map(|t| t.title.clone())
                .collect()
        }
    }

    fn fx() -> Fx {
        fx_with(None)
    }

    /// The fixture, with `prefs` as the User Preferences.
    fn fx_with(prefs: Option<serde_json::Value>) -> Fx {
        let t = tempfile::tempdir().unwrap();
        if let Some(p) = prefs {
            let dirs = DataDirs::at(t.path().join("data"));
            std::fs::create_dir_all(dirs.user()).unwrap();
            std::fs::write(dirs.user_preferences(), p.to_string()).unwrap();
        }
        let root = std::fs::canonicalize(t.path()).unwrap().join("proj");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        for (n, c) in [
            ("a.txt", "alpha\nbeta\n"),
            ("b.txt", "two\n"),
            ("c.txt", "three\n"),
            ("sub/d.txt", "deep\n"),
        ] {
            std::fs::write(root.join(n), c).unwrap();
        }
        let opened: Vec<PathBuf> = ["a.txt", "b.txt", "c.txt"]
            .iter()
            .map(|n| root.join(n))
            .collect();
        let session = Session::with_args(
            DataDirs::at(t.path().join("data")),
            &opened,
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
            .run_command("select_by_index", &json!({"index": 0}));
        s.ensure_layout();
        Fx { t, root, s }
    }

    #[test]
    fn editor_context_menu_comes_from_the_context_files() {
        let mut f = fx();
        f.s.menu_command("context_menu", &json!({"x": 300.0, "y": 200.0}));
        assert!(f.s.overlay_visible());
        let rows = f.rows();
        assert!(rows.iter().any(|r| r.contains("Cut")));
        assert!(rows.iter().any(|r| r.contains("Select All")));
        // Choosing Select All runs it in this window.
        f.choose("Select All");
        assert!(!f.s.overlay_visible());
        let sel = f.s.session.doc.view().selection().iter().next().unwrap();
        assert_eq!((sel.begin(), sel.end()), (0, 11));
    }

    #[test]
    fn right_click_in_the_editor_opens_the_context_menu() {
        let mut f = fx();
        let r = f.s.editor_rect().unwrap();
        let (x, y) = (r.x + 120.0, r.y + 40.0);
        f.s.pointer_down(x, y, hl_ui::MouseButton::Right, hl_keymap::Modifiers::NONE);
        f.s.pointer_up(x, y, hl_ui::MouseButton::Right, hl_keymap::Modifiers::NONE);
        assert!(f.s.overlay_visible());
        assert!(f.rows().iter().any(|r| r.contains("Paste")));
        // A click elsewhere dismisses it.
        f.s.pointer_down(
            5.0,
            5.0,
            hl_ui::MouseButton::Left,
            hl_keymap::Modifiers::NONE,
        );
        assert!(!f.s.overlay_visible());
    }

    #[test]
    fn right_click_on_a_misspelled_word_offers_suggestions() {
        use crate::spell::tests::{FAKE_PROVIDER, have_python};
        if !have_python() {
            return;
        }
        let mut f = fx_with(Some(json!({
            "spell_check": true,
            "spell_check_provider": ["python3", "-c", FAKE_PROVIDER],
        })));
        // "alpha" and "beta" are unknown to the fake provider.
        let end = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while f.s.session.doc.plugin_regions_mapped("spell").len() < 2
            && std::time::Instant::now() < end
        {
            f.s.session.update_spelling(0..2);
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(f.s.session.doc.plugin_regions_mapped("spell").len(), 2);
        f.s.ensure_frame();
        let r = f.s.editor_rect().unwrap();
        let line_h = frame::line_height(&f.s.frame.as_ref().unwrap().font, 1.0);
        // Right click on "beta" (line 1, column 2) with the caret at 0.
        let (x, y) = (r.x + 40.0 + 2.0 * 8.0, r.y + line_h * 1.5);
        f.s.pointer_down(x, y, hl_ui::MouseButton::Right, hl_keymap::Modifiers::NONE);
        f.s.pointer_up(x, y, hl_ui::MouseButton::Right, hl_keymap::Modifiers::NONE);
        let rows = f.rows();
        assert_eq!(
            rows[..3],
            ["No Suggestions", "Add to Dictionary", "Ignore"],
            "{rows:?}"
        );
        assert_eq!(rows[3], "Cut");
        f.choose("Ignore");
        let ignored = f.s.session.doc.settings().unwrap().get("ignored_words");
        assert_eq!(ignored, Some(json!(["beta"])));

        // A right click away from a misspelling: the plain menu.
        f.s.menu_command("context_menu", &json!({"x": r.x + 300.0, "y": y}));
        assert_eq!(f.rows()[0], "Cut");
    }

    #[test]
    fn menu_is_placed_inside_the_window() {
        let mut f = fx();
        f.s.menu_command("context_menu", &json!({"x": 990.0, "y": 695.0}));
        f.s.ensure_layout();
        let o = f.s.overlay.as_ref().unwrap();
        let r = f.s.ui.rect(o.panel).unwrap();
        assert!(r.x >= 0.0 && r.right() <= 1000.0, "{r:?}");
        assert!(r.y >= 0.0 && r.bottom() <= 700.0, "{r:?}");
    }

    #[test]
    fn tab_context_menu_closes_tabs() {
        let mut f = fx();
        let ids = f.s.session.doc_ids();
        f.s.menu_command(
            "tab_context_menu",
            &json!({"id": ids[1], "x": 100.0, "y": 20.0}),
        );
        let rows = f.rows();
        assert_eq!(rows[0], "Close");
        assert!(rows.iter().any(|r| r.contains("Close Other Tabs")));
        assert!(rows.iter().any(|r| r.contains("Close Tabs to the Right")));
        assert!(rows.iter().any(|r| r.contains("New File")));
        assert!(rows.iter().any(|r| r.contains("Reveal in Side Bar")));
        f.choose("Close Tabs to the Right");
        assert_eq!(f.titles(), ["a.txt", "b.txt"]);
        f.s.menu_command("tab_context_menu", &json!({"id": ids[1]}));
        f.choose("Close Other Tabs");
        assert_eq!(f.titles(), ["b.txt"]);
        f.s.menu_command("tab_context_menu", &json!({"id": ids[1]}));
        f.choose("Close");
        assert!(!f.titles().contains(&"b.txt".to_string()));
    }

    #[test]
    fn tab_menu_reveals_the_file_in_the_side_bar() {
        let mut f = fx();
        f.s.session.window_mut().sidebar_visible = false;
        let ids = f.s.session.doc_ids();
        f.s.menu_command("tab_context_menu", &json!({"id": ids[2]}));
        f.choose("Reveal in Side Bar");
        assert!(f.s.session.window().sidebar_shown());
        assert_eq!(f.s.session.active_id(), ids[2]);
        let revealed = f.s.tree.revealed.clone().unwrap();
        assert_eq!(revealed, f.root().join("c.txt"));
    }

    #[test]
    fn status_bar_menus() {
        let mut f = fx();
        // Indentation: tab width 2 via the menu.
        f.s.menu_command("status_bar_menu", &json!({"segment": "indentation"}));
        assert!(f.rows().iter().any(|r| r.contains("Tab Width: 2")));
        f.choose("Tab Width: 2");
        assert_eq!(f.s.session.status_info().indentation, "Tab Size: 2");
        f.s.menu_command("status_bar_menu", &json!({"segment": "indentation"}));
        assert!(
            f.rows()
                .iter()
                .any(|r| r.starts_with("\u{2713} Tab Width: 2"))
        );
        f.choose("Indent Using Spaces");
        assert_eq!(f.s.session.status_info().indentation, "Spaces: 2");
        // Line endings.
        f.s.menu_command("status_bar_menu", &json!({"segment": "line_endings"}));
        assert_eq!(f.rows().len(), 3);
        f.choose("Windows");
        assert_eq!(f.s.session.status_info().line_endings, "Windows");
        // Syntax: the long list is filterable and scrolls.
        f.s.menu_command("status_bar_menu", &json!({"segment": "syntax"}));
        assert!(f.rows().len() > 10);
        f.typ("rust");
        assert!(f.rows().iter().any(|r| r.contains("Rust")));
        f.choose("Rust");
        assert_eq!(f.s.session.status_info().syntax, "Rust");
    }

    #[test]
    fn encoding_menu_opens_submenus() {
        let mut f = fx();
        f.s.menu_command("status_bar_menu", &json!({"segment": "encoding"}));
        assert_eq!(f.rows().len(), 2);
        assert!(f.rows()[0].ends_with('\u{25B8}') || f.rows()[0].contains("Save with Encoding"));
        f.choose("Save with Encoding");
        assert!(f.s.overlay_visible());
        assert!(f.rows().iter().any(|r| r.contains("UTF-16 LE")));
        f.choose("UTF-8 with BOM");
        assert!(f.s.session.doc.format().bom);
        f.s.menu_command("status_bar_menu", &json!({"segment": "encoding"}));
        f.choose("Save with Encoding");
        assert!(
            f.rows()
                .iter()
                .any(|r| r.starts_with("\u{2713} UTF-8 with BOM"))
        );
    }

    #[test]
    fn disabled_rows_do_nothing() {
        let mut f = fx();
        let ids = f.s.session.doc_ids();
        f.s.menu_command("tab_context_menu", &json!({"id": ids[2]}));
        f.choose("Close Tabs to the Right"); // last tab: disabled
        assert_eq!(f.titles().len(), 3);
        assert!(!f.s.overlay_visible());
    }

    #[test]
    fn sidebar_menu_for_files_and_folders() {
        let mut f = fx();
        let file = f.root().join("a.txt");
        let id = f.tree_row_id(&file);
        f.s.menu_command("context_menu", &json!({"id": id, "x": 50.0, "y": 80.0}));
        let rows = f.rows();
        for want in [
            "New File",
            "New Folder",
            "Rename",
            "Delete",
            "Reveal in",
            "Copy Path",
        ] {
            assert!(rows.iter().any(|r| r.contains(want)), "{want} in {rows:?}");
        }
        f.choose("Copy Path");
        assert_eq!(
            f.s.session.clipboard_get(),
            file.to_string_lossy().into_owned()
        );
        f.s.menu_command("context_menu", &json!({"id": id}));
        f.choose("Reveal in");
        assert_eq!(f.s.revealed_in_finder.as_deref(), Some(file.as_path()));
        // The top-level folder cannot be renamed or deleted from here.
        let root_id = f.tree_row_id(&f.root());
        f.s.menu_command("context_menu", &json!({"id": root_id}));
        f.choose("Rename");
        assert!(!f.s.input_open());
        f.s.menu_command("context_menu", &json!({"id": root_id}));
        f.choose("Delete");
        assert!(f.root().is_dir());
    }

    #[test]
    fn new_file_and_new_folder_through_the_input_panel() {
        let mut f = fx();
        let root = f.root();
        let sub = root.join("sub");
        let sub_id = f.tree_row_id(&sub);
        f.s.menu_command("context_menu", &json!({"id": sub_id}));
        f.choose("New File");
        assert!(f.s.input_open());
        // Enter on an empty name keeps the panel open.
        f.answer("");
        assert!(f.s.input_open());
        f.answer("made.txt");
        assert!(!f.s.input_open());
        assert!(sub.join("made.txt").is_file());
        assert_eq!(f.s.session.doc.path(), Some(sub.join("made.txt").as_path()));
        // Existing names are refused with a message.
        f.s.menu_command("sidebar_new_file", &json!({"dir": sub.to_string_lossy()}));
        f.answer("made.txt");
        assert!(f.s.status_message().unwrap().contains("already exists"));
        // New folder; Escape cancels another prompt.
        f.s.menu_command(
            "sidebar_new_folder",
            &json!({"dir": root.to_string_lossy()}),
        );
        f.answer("fresh");
        assert!(root.join("fresh").is_dir());
        f.s.menu_command(
            "sidebar_new_folder",
            &json!({"dir": root.to_string_lossy()}),
        );
        f.key("escape");
        assert!(!f.s.input_open());
        assert!(!root.join("fresh2").exists());
        // The new entries show in the tree.
        assert!(f.listed().contains(&root.join("fresh")));
    }

    #[test]
    fn plugin_input_panel_done_change_and_cancel() {
        let mut f = fx();
        f.s.open_plugin_input("Name:", "ab", 41, Some(42), 43);
        assert!(f.s.input_open());
        // The initial text is not reported as a change.
        f.s.process_actions();
        assert_eq!(f.s.take_plugin_callbacks(), vec![]);
        // Typing reports on_change with the current text (the initial text
        // is selected, so typing replaces it).
        f.typ("c");
        assert_eq!(f.s.take_plugin_callbacks(), vec![(42, json!(["c"]))]);
        // Enter reports on_done with the text (and no cancel).
        f.key("enter");
        assert!(!f.s.input_open());
        assert_eq!(f.s.take_plugin_callbacks(), vec![(41, json!(["c"]))]);
        // Escape reports on_cancel.
        f.s.open_plugin_input("Name:", "", 51, None, 53);
        f.key("escape");
        assert!(!f.s.input_open());
        assert_eq!(f.s.take_plugin_callbacks(), vec![(53, json!([]))]);
        // Opening a new panel cancels the open one.
        f.s.open_plugin_input("A:", "", 61, None, 63);
        f.s.open_plugin_input("B:", "", 64, None, 65);
        assert_eq!(f.s.take_plugin_callbacks(), vec![(63, json!([]))]);
        f.key("escape");
        assert_eq!(f.s.take_plugin_callbacks(), vec![(65, json!([]))]);
    }

    #[test]
    fn rename_updates_the_open_tab_and_the_tree() {
        let mut f = fx();
        let root = f.root();
        let a = root.join("a.txt");
        let id = f.tree_row_id(&a);
        f.s.menu_command("context_menu", &json!({"id": id}));
        f.choose("Rename");
        // The prompt starts with the current name.
        let node = f.s.input.as_ref().unwrap().node;
        let input = f.s.ui.children(node)[1];
        assert_eq!(f.s.ui.widget::<TextLine>(input).unwrap().text(), "a.txt");
        f.answer("z.txt");
        assert!(!a.exists() && root.join("z.txt").is_file());
        assert!(f.titles().contains(&"z.txt".to_string()));
        assert!(!f.titles().contains(&"a.txt".to_string()));
        assert!(f.listed().contains(&root.join("z.txt")));
        assert!(!f.listed().contains(&a));
        // Renaming onto an existing file fails and leaves both alone.
        let b_id = f.tree_row_id(&root.join("b.txt"));
        f.s.menu_command("context_menu", &json!({"id": b_id}));
        f.choose("Rename");
        f.answer("c.txt");
        assert!(root.join("b.txt").is_file() && root.join("c.txt").is_file());
        assert!(f.s.status_message().unwrap().contains("already exists"));
    }

    #[test]
    fn delete_moves_to_the_trash_and_closes_the_tab() {
        let mut f = fx();
        let root = f.root();
        let c = root.join("c.txt");
        let id = f.tree_row_id(&c);
        f.s.menu_command("context_menu", &json!({"id": id}));
        f.choose("Delete");
        assert!(!c.exists());
        assert!(!f.titles().contains(&"c.txt".to_string()));
        assert!(!f.listed().contains(&c), "deleted file still listed");
        assert!(f.s.status_message().unwrap().contains("Trash"));
        let sb = f.s.ui.widget::<StatusBar>(f.s.n.status).unwrap();
        assert!(sb.position().starts_with("Line"));
    }

    #[test]
    fn default_package_file_commands() {
        let mut f = fx();
        let root = f.root();
        let a = root.join("a.txt");
        let dirs = json!({"dirs": [root.join("sub").to_string_lossy()]});
        // new_file_at / new_folder / rename_path prompt like the sidebar.
        f.s.run_command("new_file_at", &dirs);
        f.answer("n.txt");
        assert!(root.join("sub/n.txt").is_file());
        f.s.run_command("new_folder", &dirs);
        f.answer("inner");
        assert!(root.join("sub/inner").is_dir());
        f.s.run_command(
            "rename_path",
            &json!({"paths": [root.join("b.txt").to_string_lossy()]}),
        );
        f.answer("bee.txt");
        assert!(root.join("bee.txt").is_file());
        // delete_file / delete_folder take lists.
        f.s.run_command(
            "delete_file",
            &json!({"files": [root.join("sub/n.txt").to_string_lossy()]}),
        );
        assert!(!root.join("sub/n.txt").exists());
        f.s.run_command(
            "delete_folder",
            &json!({"dirs": [root.join("sub/inner").to_string_lossy()]}),
        );
        assert!(!root.join("sub/inner").exists());
        // copy_path / copy_file_name use the active file.
        f.s.run_command("select_by_index", &json!({"index": 0}));
        f.s.run_command("copy_path", &json!({}));
        assert_eq!(f.s.session.clipboard_get(), a.to_string_lossy());
        f.s.run_command("copy_file_name", &json!({}));
        assert_eq!(f.s.session.clipboard_get(), "a.txt");
        f.s.run_command("open_containing_folder", &json!({}));
        assert_eq!(f.s.revealed_in_finder.as_deref(), Some(a.as_path()));
        // find_in_folder opens Find in Files with the folders as "where".
        f.s.run_command("find_in_folder", &dirs);
        assert!(f.s.find_panel_visible());
        assert_eq!(
            FindPanel::where_text(&f.s.ui, f.s.n.find),
            root.join("sub").to_string_lossy()
        );
        // open_url only hands web and mail links to the system.
        f.s.run_command("open_url", &json!({"url": "https://example.com/x"}));
        assert_eq!(f.s.opened_url.as_deref(), Some("https://example.com/x"));
        f.s.run_command("open_url", &json!({"url": "file:///bin/sh"}));
        assert_eq!(f.s.opened_url.as_deref(), Some("https://example.com/x"));
        assert!(f.s.status_message().unwrap().contains("unsupported"));
    }

    #[test]
    fn close_by_index_commands() {
        let mut f = fx();
        f.s.run_command("close_to_right_by_index", &json!({"group": 0, "index": 1}));
        assert_eq!(f.titles(), ["a.txt", "b.txt"]);
        f.s.run_command("close_others_by_index", &json!({"index": 1}));
        assert_eq!(f.titles(), ["b.txt"]);
    }

    #[test]
    fn clicking_outside_the_input_panel_cancels_it() {
        let mut f = fx();
        let root = f.root();
        f.s.menu_command("sidebar_new_file", &json!({"dir": root.to_string_lossy()}));
        assert!(f.s.input_open());
        f.s.pointer_down(
            500.0,
            100.0,
            hl_ui::MouseButton::Left,
            hl_keymap::Modifiers::NONE,
        );
        assert!(!f.s.input_open());
    }
}
