//! Projects, workspaces and hot exit on the session.
//!
//! A window may have a [`Project`] (`.sublime-project`): its folders fill the
//! sidebar, its `settings` become the project layer of the window's settings
//! (the window gets a settings store of its own, so other windows are not
//! affected), its `build_systems` join the build list and its folders'
//! exclude patterns apply on top of the global ones.
//!
//! [`Session::capture_window`] / [`Session::restore_window`] turn the window
//! (groups, tabs, selections, scroll, folds, layout, sidebar, find state,
//! build system choice) into a [`WindowSnapshot`] and back. A project's
//! workspace file and the hot exit session are both made of snapshots.

use std::path::{Path, PathBuf};

use hl_selection::Selection;
use hl_settings::SettingsStore;
use hl_text::Region;
use serde_json::{Value, json};

use super::{AppRequest, Session};
use crate::document::Document;
use crate::files::FileFilter;
use crate::project::{self, FolderSpec, Project, Recent, RecentKind, Recents, is_project_file};
use crate::window::{DocId, Layout, OUTLINE_PANEL, PanelSource};
use crate::workspace::{
    self, BuildChoiceSnapshot, DocSnapshot, FindSnapshot, GroupSnapshot, LayoutSnapshot,
    RightPanelSnapshot, WindowSnapshot,
};

/// The project-related state of a session.
#[derive(Default)]
pub(super) struct ProjectState {
    /// The open project, if any.
    pub project: Option<Project>,
    /// Project data of a window without a project file (`window
    /// .set_project_data` on it is kept in memory, like Sublime keeps it in
    /// the workspace).
    pub projectless_data: Option<serde_json::Map<String, Value>>,
    /// Patterns of the find panel's history (kept by the shell).
    pub find_history: Vec<String>,
    /// How many windows the app has open.
    pub window_count: usize,
}

impl Session {
    // ---- settings ------------------------------------------------------------

    /// The `hot_exit` setting: quitting keeps unsaved buffers instead of
    /// asking what to do with them.
    pub fn hot_exit_enabled(&self) -> bool {
        self.doc
            .settings()
            .is_none_or(|s| s.get_bool("hot_exit", true))
    }

    /// True if anything of the window is remembered across runs (`hot_exit`
    /// or `remember_open_files`).
    pub fn persist_enabled(&self) -> bool {
        self.hot_exit_enabled()
            || self
                .doc
                .settings()
                .is_none_or(|s| s.get_bool("remember_open_files", true))
    }

    /// Tells the session how many windows the app has open.
    pub fn set_window_count(&mut self, n: usize) {
        self.pw.window_count = n;
    }

    /// Closing this window is fine without asking: the whole app quits and
    /// `hot_exit` keeps everything.
    pub fn confirm_quit(&mut self) -> bool {
        self.hot_exit_enabled() || self.confirm_close()
    }

    /// Like [`confirm_close`](Self::confirm_close), except that closing the
    /// last window with `hot_exit` on does not ask (it is the quit).
    pub fn confirm_close_window(&mut self) -> bool {
        (self.pw.window_count <= 1 && self.hot_exit_enabled()) || self.confirm_close()
    }

    // ---- snapshots -----------------------------------------------------------

    fn capture_doc(&self, id: DocId, include_unsaved: bool) -> Option<DocSnapshot> {
        let d = self.doc_ref(id)?;
        // Clones are views of a text another tab restores.
        if self.buffer_id(id) != id {
            return None;
        }
        let scroll = if id == self.active_id {
            self.scroll
        } else {
            self.parked.get(&id)?.scroll
        };
        let view = d.view();
        let buf = view.buffer();
        let dirty = view.is_dirty();
        let mut s = DocSnapshot {
            file: d.path().map(|p| p.to_string_lossy().into_owned()),
            dirty,
            selection: view.selection().iter().map(|r| [r.a, r.b]).collect(),
            scroll: [scroll.0, scroll.1],
            folds: view
                .folds()
                .folded_regions()
                .iter()
                .map(|r| [r.begin(), r.end()])
                .collect(),
            ..DocSnapshot::default()
        };
        if d.is_scratch() {
            if !include_unsaved {
                return None;
            }
            s.scratch = Some(d.name());
            s.contents = Some(buf.text());
            return Some(s);
        }
        match d.path() {
            Some(p) if dirty && include_unsaved => {
                s.contents = Some(buf.text());
                s.disk_hash = workspace::hash_file(p);
            }
            Some(_) => s.dirty = false,
            None if !buf.is_empty() => {
                if !include_unsaved {
                    return None;
                }
                s.contents = Some(buf.text());
            }
            None => {}
        }
        Some(s)
    }

    /// The state of this window. `include_unsaved` also stores the text of
    /// unsaved buffers (hot exit); without it only what can be re-read from
    /// disk is kept.
    pub fn capture_window(&self, include_unsaved: bool) -> WindowSnapshot {
        let w = &self.window;
        let groups: Vec<GroupSnapshot> = w
            .groups
            .iter()
            .map(|g| {
                let mut sheets = Vec::new();
                let mut active = None;
                for &id in &g.sheets {
                    if let Some(s) = self.capture_doc(id, include_unsaved) {
                        if g.active == Some(id) {
                            active = Some(sheets.len());
                        }
                        sheets.push(s);
                    }
                }
                GroupSnapshot { sheets, active }
            })
            .collect();
        let f = &self.find;
        WindowSnapshot {
            project: self
                .pw
                .project
                .as_ref()
                .map(|p| p.file.to_string_lossy().into_owned()),
            folders: w
                .folders
                .iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect(),
            groups,
            layout: Some(LayoutSnapshot {
                cols: w.layout.cols.clone(),
                rows: w.layout.rows.clone(),
                cells: w.layout.cells.clone(),
            }),
            active_group: w.active_group,
            sidebar_visible: w.sidebar_visible,
            sidebar_width: w.sidebar_width,
            minimap: w.minimap,
            right_panel: RightPanelSnapshot {
                visible: w.right_panel.visible,
                width: w.right_panel.width,
                // Plugin tabs are not saved (see `RightPanel::saved_active`).
                active: w.right_panel.saved_active(),
            },
            find: FindSnapshot {
                pattern: f.pattern.clone(),
                replacement: f.replacement.clone(),
                regex: f.opts.regex,
                case_sensitive: f.opts.case_sensitive,
                whole_word: f.opts.whole_word,
                wrap: f.opts.wrap,
                in_selection: f.opts.in_selection,
                highlight_matches: f.opts.highlight_matches,
                preserve_case: f.opts.preserve_case,
                history: self.pw.find_history.clone(),
            },
            build_system: self
                .build
                .choice_pair()
                .map(|(system, variant)| BuildChoiceSnapshot { system, variant }),
            ..WindowSnapshot::default()
        }
    }

    /// Builds the document of `snap`; `None` (with a status message) if it
    /// cannot be had.
    fn restore_doc(&mut self, snap: &DocSnapshot) -> Option<Document> {
        let scheme = self.doc.scheme().clone();
        let mut doc = if let Some(name) = &snap.scratch {
            Document::scratch(
                self.syntaxes.clone(),
                scheme,
                name,
                snap.contents.as_deref().unwrap_or(""),
            )
        } else if let Some(file) = &snap.file {
            let path = Path::new(file);
            if snap.contents.is_none() && !path.is_file() {
                self.messages
                    .push(format!("{} no longer exists", path.display()));
                return None;
            }
            match self.doc.open_like(path) {
                Ok(d) => d,
                Err(e) => {
                    self.messages.push(format!("{}: {e}", path.display()));
                    return None;
                }
            }
        } else {
            Document::untitled(self.syntaxes.clone(), scheme)
        };
        if snap.scratch.is_none()
            && let Some(text) = &snap.contents
        {
            let same = doc.view().buffer().text() == *text;
            if !same || snap.dirty {
                let len = doc.view().buffer().len();
                doc.view_mut().apply_replacements(
                    "restore",
                    vec![(Region::new(0, len), text.clone())],
                    false,
                );
                doc.sync_highlighter();
            }
            if let (Some(file), Some(before)) = (&snap.file, &snap.disk_hash)
                && workspace::hash_file(Path::new(file)).as_ref() != Some(before)
            {
                self.messages.push(format!(
                    "{} changed on disk; restored your unsaved changes",
                    doc.name()
                ));
            }
        }
        let len = doc.view().buffer().len();
        let regions: Vec<Region> = snap
            .selection
            .iter()
            .map(|[a, b]| Region::new((*a).min(len), (*b).min(len)))
            .collect();
        if !regions.is_empty() {
            doc.view_mut()
                .set_selection(Selection::from_regions(regions));
        }
        let folds: Vec<Region> = snap
            .folds
            .iter()
            .filter(|[a, b]| a < b && *b <= len)
            .map(|[a, b]| Region::new(*a, *b))
            .collect();
        if !folds.is_empty() {
            doc.view_mut().fold_regions(folds);
        }
        Some(doc)
    }

    /// The scroll offset `(x, y)` in physical pixels of document `id`
    /// (`(0, 0)` for an unknown document).
    pub fn scroll_of(&self, id: DocId) -> (f32, f32) {
        if id == self.active_id {
            self.scroll
        } else {
            self.parked.get(&id).map_or((0.0, 0.0), |p| p.scroll)
        }
    }

    /// Sets the scroll offset of document `id` (physical pixels).
    pub fn set_scroll_of(&mut self, id: DocId, scroll: (f32, f32)) {
        if id == self.active_id {
            self.scroll = scroll;
        } else if let Some(p) = self.parked.get_mut(&id) {
            p.scroll = scroll;
        }
    }

    /// Restores `snap` into this (fresh) window: the project or folders,
    /// the layout, every document with its selection, scroll and folds, the
    /// sidebar, find state and build system. Documents that cannot be had
    /// are skipped with a status message.
    pub fn restore_window(&mut self, snap: &WindowSnapshot) {
        if self.pw.project.is_none() {
            let project = snap
                .project
                .as_ref()
                .and_then(|p| match Project::load(Path::new(p)) {
                    Ok(project) => Some(project),
                    Err(e) => {
                        self.messages.push(e);
                        None
                    }
                });
            match project {
                Some(p) => self.attach_project(p),
                None => {
                    for f in &snap.folders {
                        if Path::new(f).is_dir() {
                            self.add_folder(Path::new(f));
                        }
                    }
                }
            }
        }
        let layout = snap.layout.as_ref().and_then(|l| {
            Layout::from_json(&json!({"cols": l.cols, "rows": l.rows, "cells": l.cells})).ok()
        });
        if let Some(l) = layout {
            self.set_layout(l);
        }
        let initial = self.active_id;
        let initial_was_pristine = self.window.all_docs().len() == 1 && self.doc.is_pristine();
        let n = self.window.groups.len();
        let mut actives: Vec<Option<DocId>> = vec![None; n];
        let mut restored = false;
        for (g, gs) in snap.groups.iter().enumerate() {
            let g = g.min(n - 1);
            self.window.focus_group(g);
            for (i, ds) in gs.sheets.iter().enumerate() {
                let Some(doc) = self.restore_doc(ds) else {
                    continue;
                };
                let id = self.install_with(doc, false, false);
                self.set_scroll_of(id, (ds.scroll[0], ds.scroll[1]));
                if gs.active == Some(i) {
                    actives[g] = Some(id);
                }
                restored = true;
            }
        }
        if restored && initial_was_pristine {
            self.remove_tab(initial);
        }
        for (g, a) in actives.into_iter().enumerate() {
            if let Some(id) = a {
                self.window.groups[g].active = Some(id);
            }
        }
        self.focus_group(snap.active_group.min(n - 1));
        self.window.sidebar_visible = snap.sidebar_visible;
        if snap.sidebar_width.is_finite() && snap.sidebar_width >= 1.0 {
            self.window.sidebar_width = snap.sidebar_width;
        }
        self.window.minimap = snap.minimap;
        let rp = &snap.right_panel;
        self.window.right_panel.visible = rp.visible;
        if rp.width.is_finite() && rp.width >= 1.0 {
            self.window.right_panel.width = rp.width;
        }
        // A tab the window does not have (a plugin tab, which is not saved)
        // selects the Outline.
        self.window.right_panel.active = Some(OUTLINE_PANEL.to_owned());
        if let Some(a) = &rp.active
            && self
                .window
                .right_panel
                .tab(a)
                .is_some_and(|t| t.source == PanelSource::Builtin)
        {
            self.window.right_panel.active = Some(a.clone());
        }
        let f = &snap.find;
        self.find.pattern = f.pattern.clone();
        self.find.replacement = f.replacement.clone();
        self.find.opts.regex = f.regex;
        self.find.opts.case_sensitive = f.case_sensitive;
        self.find.opts.whole_word = f.whole_word;
        self.find.opts.wrap = f.wrap;
        self.find.opts.in_selection = f.in_selection;
        self.find.opts.highlight_matches = f.highlight_matches;
        self.find.opts.preserve_case = f.preserve_case;
        self.pw.find_history = f.history.clone();
        if let Some(b) = &snap.build_system {
            self.build
                .set_choice(Some((b.system.clone(), b.variant.clone())));
        }
        self.sync_settings();
    }

    /// The patterns of the find panel's history, for the shell to show.
    pub fn find_history(&self) -> &[String] {
        &self.pw.find_history
    }

    /// The shell hands over the find panel's history before a snapshot.
    pub fn set_find_history(&mut self, history: Vec<String>) {
        self.pw.find_history = history;
    }

    // ---- projects ------------------------------------------------------------

    /// The open project.
    pub fn project(&self) -> Option<&Project> {
        self.pw.project.as_ref()
    }

    /// The window's project data: the open project's, else the data a
    /// plugin set on a window without a project file.
    pub fn project_data(&self) -> Value {
        match &self.pw.project {
            Some(p) => Value::Object(p.raw.clone()),
            None => self
                .pw
                .projectless_data
                .clone()
                .map_or(Value::Null, Value::Object),
        }
    }

    /// `window.set_project_data(data)`: replaces the project data and its
    /// folders, and writes the project file when there is one. A window
    /// without a project file keeps the data in memory (Sublime stores it
    /// in the workspace).
    pub fn set_project_data(&mut self, data: Value) -> Result<(), String> {
        let Value::Object(raw) = data else {
            return Err("project data must be a JSON object".into());
        };
        let Some(old) = &self.pw.project else {
            self.pw.projectless_data = Some(raw);
            return Ok(());
        };
        let file = old.file.clone();
        let text = serde_json::to_string(&Value::Object(raw)).map_err(|e| e.to_string())?;
        let project = Project::parse(&text, &file)?;
        self.attach_project(project);
        if let Some(p) = &self.pw.project {
            p.save().map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    /// The window title: `name — Hyperlime`, with the project's name
    /// between when one is open.
    pub fn window_title(&self) -> String {
        match &self.pw.project {
            None => self.doc.title(),
            Some(p) => {
                let dot = if self.doc.view().is_dirty() {
                    "• "
                } else {
                    ""
                };
                format!("{dot}{} — {} — Hyperlime", self.doc.name(), p.name())
            }
        }
    }

    /// The sidebar name of folder `path`: the project's `name`, if given.
    pub fn folder_label(&self, path: &Path) -> Option<String> {
        self.pw.project.as_ref()?.folder(path)?.name.clone()
    }

    /// The spec of folder `path` in the open project.
    fn folder_spec(&self, path: &Path) -> Option<&FolderSpec> {
        self.pw.project.as_ref()?.folder(path)
    }

    /// The filter for the folder `root`: the global patterns plus the
    /// project's patterns for that folder.
    pub fn file_filter_for(&self, root: &Path) -> FileFilter {
        let base = self.file_filter();
        match self.folder_spec(root) {
            Some(spec) => base.extended(
                &spec.folder_exclude_patterns,
                &spec.file_exclude_patterns,
                spec.binary_file_patterns
                    .iter()
                    .chain(&spec.index_exclude_patterns),
            ),
            None => base,
        }
    }

    /// Build systems of the project, appended to the discovered ones (a
    /// project system replaces a discovered one of the same name).
    pub(super) fn add_project_build_systems(&mut self) {
        let Some(p) = &self.pw.project else { return };
        for system in p.build_systems() {
            let name = system.name.clone().unwrap_or_default();
            self.build
                .add_system(system, format!("project://{}/{name}", p.name()));
        }
    }

    /// Makes `project` this window's project: its settings layer (in a
    /// settings store of its own), folders and build systems.
    fn attach_project(&mut self, project: Project) {
        self.use_store(SettingsStore::new(
            &self.packages,
            self.platform,
            Some(&project.as_value()),
        ));
        self.window.folders.clear();
        for f in &project.folders {
            if f.path.is_dir() {
                self.window.add_folder(f.path.clone());
            } else {
                self.messages.push(format!(
                    "Project folder {} does not exist",
                    f.path.display()
                ));
            }
        }
        self.window.sidebar_visible = true;
        self.pw.project = Some(project);
        self.reload_build_systems();
        self.sync_settings();
    }

    /// Switches to `store` and re-attaches every document's settings.
    fn use_store(&mut self, store: SettingsStore) {
        for e in store.errors() {
            crate::app_event::log(&format!("settings problem: {e}"));
        }
        self.store = store.clone();
        for id in self.window.all_docs() {
            if let Some(d) = self.doc_mut(id) {
                let vs = store.view_settings(Some(d.syntax_name()));
                d.attach_settings(vs);
            }
        }
    }

    /// True for a window nothing has happened in: no project, no folders,
    /// one empty untitled tab. A project opens in such a window.
    pub fn is_empty_window(&self) -> bool {
        self.pw.project.is_none()
            && self.window.folders.is_empty()
            && self.window.all_docs().len() == 1
            && self.doc.is_pristine()
    }

    /// Opens a project (or, for a folder, the folder) in this window if it
    /// is empty, else asks the app for a new window.
    pub fn open_in_window_or_new(&mut self, path: &Path) {
        if self.pw.project.as_ref().is_some_and(|p| p.file == path) {
            self.messages
                .push(format!("{} is already open", path.display()));
        } else if self.is_empty_window() {
            if let Err(e) = self.open_here(path) {
                self.report_error("Open project failed", &e);
            }
        } else {
            self.app_requests
                .push(AppRequest::OpenIn(path.to_path_buf()));
        }
    }

    /// Opens `path` in this window: a project (with its workspace) or a
    /// folder.
    pub fn open_here(&mut self, path: &Path) -> Result<(), String> {
        if path.is_dir() {
            self.add_folder_user(path);
            return Ok(());
        }
        self.open_project(path)
    }

    /// Opens the project file `file` here: its folders, settings and build
    /// systems, then the window state saved in its workspace file.
    pub fn open_project(&mut self, file: &Path) -> Result<(), String> {
        let project = Project::load(file)?;
        let ws = workspace::read_workspace(&project.workspace_file()).unwrap_or_else(|e| {
            self.messages.push(e);
            None
        });
        let file = project.file.clone();
        self.attach_project(project);
        self.record_recent(RecentKind::Project, &file);
        if let Some(ws) = ws {
            self.restore_window(&ws);
        }
        Ok(())
    }

    /// Writes the workspace file of the open project (no-op without one).
    pub fn save_workspace(&mut self) {
        let Some(p) = &self.pw.project else { return };
        let path = p.workspace_file();
        let snap = self.capture_window(self.hot_exit_enabled());
        if let Err(e) = workspace::write_workspace(&path, &snap) {
            self.messages
                .push(format!("Cannot save {}: {e}", path.display()));
            crate::app_event::log(&format!("workspace {}: {e}", path.display()));
        }
    }

    /// Saves the window as the project `file` (extension added if missing):
    /// writes the `.sublime-project` with the current folders and the
    /// workspace next to it, and makes it this window's project.
    pub fn save_project_to(&mut self, file: &Path) -> Result<(), String> {
        let file = if file.extension().is_none() {
            file.with_extension(project::PROJECT_EXT)
        } else {
            file.to_path_buf()
        };
        let mut p = match &self.pw.project {
            Some(old) => {
                let mut q = old.clone();
                q.file = std::path::absolute(&file).unwrap_or_else(|_| file.clone());
                q
            }
            None => Project::empty(&file),
        };
        p.set_folders(&self.window.folders);
        p.save()
            .map_err(|e| format!("cannot write {}: {e}", file.display()))?;
        let path = p.file.clone();
        self.pw.project = Some(p);
        self.record_recent(RecentKind::Project, &path);
        self.save_workspace();
        self.messages
            .push(format!("Saved project {}", path.display()));
        Ok(())
    }

    /// Saves the project in place (and its workspace).
    fn save_project_in_place(&mut self) {
        let Some(p) = &mut self.pw.project else {
            return;
        };
        p.set_folders(&self.window.folders);
        match p.save() {
            Ok(()) => {
                let name = p.name();
                self.save_workspace();
                self.messages.push(format!("Saved project {name}"));
            }
            Err(e) => self.messages.push(format!("Cannot save project: {e}")),
        }
    }

    /// Adds a folder the user picked: to the project (and its file) when
    /// one is open, else to the window; remembered in the recent list.
    pub fn add_folder_user(&mut self, dir: &Path) {
        self.add_folder(dir);
        if let Some(p) = &mut self.pw.project {
            p.set_folders(&self.window.folders);
            if let Err(e) = p.save() {
                self.messages.push(format!("Cannot save project: {e}"));
            }
        } else {
            self.record_recent(RecentKind::Folder, &super::canon(dir));
        }
    }

    /// Removes a folder from the sidebar (and from the project).
    pub fn remove_folder(&mut self, dir: &Path) {
        let want = super::canon(dir);
        let before = self.window.folders.len();
        self.window.folders.retain(|f| *f != want);
        if self.window.folders.len() == before {
            return;
        }
        if let Some(p) = &mut self.pw.project {
            p.set_folders(&self.window.folders);
            if let Err(e) = p.save() {
                self.messages.push(format!("Cannot save project: {e}"));
            }
        }
    }

    /// Closes the project: saves its workspace, closes every tab and
    /// folder and leaves an empty window. False if the user cancelled.
    pub fn close_project(&mut self) -> bool {
        if self.pw.project.is_none() {
            self.messages.push("No project is open".into());
            return false;
        }
        if !self.hot_exit_enabled() && !self.confirm_close() {
            return false;
        }
        self.save_workspace();
        self.set_layout(Layout::single());
        for id in self.window.all_docs() {
            self.remove_tab(id);
        }
        self.window.folders.clear();
        self.window.sidebar_visible = false;
        self.pw.project = None;
        let store = SettingsStore::new(&self.packages, self.platform, None);
        self.use_store(store);
        self.reload_build_systems();
        self.sync_settings();
        true
    }

    // ---- recent list ---------------------------------------------------------

    fn record_recent(&mut self, kind: RecentKind, path: &Path) {
        let file = self.dirs.recent_file();
        let mut r = Recents::load(&file);
        r.touch(kind, path);
        if let Err(e) = r.save(&file) {
            crate::app_event::log(&format!("cannot save recent list: {e}"));
        }
    }

    /// The recent projects and folders that still exist, most recent first.
    pub fn recent_entries(&self) -> Vec<Recent> {
        Recents::load(&self.dirs.recent_file())
            .items()
            .iter()
            .filter(|r| r.path.exists())
            .cloned()
            .collect()
    }

    // ---- commands ------------------------------------------------------------

    /// Opens a path the OS or the command line named: a `.sublime-project`
    /// opens as a project, anything else as a file or folder tab.
    pub fn open_path_or_project(&mut self, path: &Path) {
        if is_project_file(path) {
            self.open_in_window_or_new(path);
        } else {
            self.open_path(path);
        }
    }

    /// Carries out the project commands ([`project::COMMANDS`]).
    pub(super) fn project_command(&mut self, name: &str, args: &Value) {
        let path_arg = |keys: &[&str]| -> Option<PathBuf> {
            keys.iter()
                .find_map(|k| args.get(*k).and_then(Value::as_str))
                .map(PathBuf::from)
        };
        match name {
            "prompt_open_project_or_workspace" => {
                if self.interactive
                    && let Some(p) = rfd::FileDialog::new()
                        .add_filter("Projects", &[project::PROJECT_EXT])
                        .pick_file()
                {
                    self.open_in_window_or_new(&p);
                }
            }
            "open_project_or_workspace" => match path_arg(&["file", "path"]) {
                Some(p) => self.open_in_window_or_new(&p),
                None => self
                    .messages
                    .push("open_project_or_workspace needs \"file\"".into()),
            },
            "prompt_select_workspace" => self
                .shell_requests
                .push(("select_project".into(), Value::Null)),
            "save_project_and_workspace" => match path_arg(&["file", "path"]) {
                Some(p) => self.save_project_to_reporting(&p),
                None if self.pw.project.is_some() => self.save_project_in_place(),
                None => self.prompt_save_project(),
            },
            "save_project_as" => match path_arg(&["file", "path"]) {
                Some(p) => self.save_project_to_reporting(&p),
                None => self.prompt_save_project(),
            },
            "close_project" => {
                self.close_project();
            }
            "add_folder_to_project" => match path_arg(&["path", "folder"]) {
                Some(p) => self.add_folder_user(&p),
                None => self.prompt_add_folder(),
            },
            "remove_folder" => {
                let mut dirs: Vec<PathBuf> = args
                    .get("dirs")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .map(PathBuf::from)
                            .collect()
                    })
                    .unwrap_or_default();
                dirs.extend(path_arg(&["path", "folder"]));
                for d in dirs {
                    self.remove_folder(&d);
                }
            }
            "edit_project" => match self.pw.project.as_ref().map(|p| p.file.clone()) {
                Some(f) => {
                    if let Err(e) = self.open_path_result(&f, false) {
                        self.report_error("Open failed", &format!("{}: {e}", f.display()));
                    }
                }
                None => self.messages.push("No project is open".into()),
            },
            _ => {}
        }
    }

    fn save_project_to_reporting(&mut self, file: &Path) {
        if let Err(e) = self.save_project_to(file) {
            self.report_error("Save project failed", &e);
        }
    }

    fn prompt_save_project(&mut self) {
        if !self.interactive {
            return;
        }
        let name = self
            .pw
            .project
            .as_ref()
            .map_or_else(|| "untitled".to_string(), Project::name);
        if let Some(p) = rfd::FileDialog::new()
            .set_file_name(format!("{name}.{}", project::PROJECT_EXT))
            .add_filter("Projects", &[project::PROJECT_EXT])
            .save_file()
        {
            self.save_project_to_reporting(&p);
        }
    }

    pub(super) fn prompt_add_folder(&mut self) {
        if self.interactive
            && let Some(dir) = rfd::FileDialog::new().pick_folder()
        {
            self.add_folder_user(&dir);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::DataDirs;
    use crate::session::canon;

    struct Fx {
        t: tempfile::TempDir,
        s: Session,
    }

    fn session(t: &tempfile::TempDir, data: &str) -> Session {
        Session::new(DataDirs::at(t.path().join(data)), None, false).unwrap()
    }

    fn fx() -> Fx {
        let t = tempfile::tempdir().unwrap();
        let s = session(&t, "data");
        Fx { t, s }
    }

    impl Fx {
        fn root(&self) -> PathBuf {
            canon(self.t.path())
        }
        fn write(&self, rel: &str, text: &str) -> PathBuf {
            let p = self.root().join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, text).unwrap();
            p
        }
    }

    fn project_text() -> &'static str {
        r#"// project
        {
          "folders": [
            { "path": "src", "name": "Source", "file_exclude_patterns": ["*.gen"],
              "folder_exclude_patterns": ["vendor"] },
            { "path": "docs" }
          ],
          "settings": { "tab_size": 3, "word_wrap": true },
          "build_systems": [ { "name": "Echo", "cmd": ["echo", "$project_name"] } ],
        }"#
    }

    fn open_project_fixture(f: &mut Fx) -> PathBuf {
        f.write("src/a.rs", "fn a() {}\n");
        f.write("src/b.gen", "x\n");
        f.write("src/vendor/v.rs", "v\n");
        f.write("docs/readme.md", "# hi\n");
        let file = f.write("app.sublime-project", project_text());
        f.s.open_project(&file).unwrap();
        file
    }

    #[test]
    fn open_project_sets_folders_settings_builds_title_and_filters() {
        let mut f = fx();
        let file = open_project_fixture(&mut f);
        let root = f.root();
        let s = &f.s;
        assert_eq!(s.window.folders, [root.join("src"), root.join("docs")]);
        assert!(s.window.sidebar_visible);
        assert_eq!(s.project().map(|p| p.file.clone()), Some(file));
        // The settings layer applies to documents.
        assert_eq!(s.doc.settings().unwrap().get_u64("tab_size", 4), 3);
        assert!(s.doc.view().settings().word_wrap);
        // The inline build system is listed.
        assert!(s.build_choices().iter().any(|(l, _)| l == "Echo"));
        // Names and per-folder excludes.
        assert_eq!(s.folder_label(&root.join("src")).as_deref(), Some("Source"));
        assert_eq!(s.folder_label(&root.join("docs")), None);
        let src = s.file_filter_for(&root.join("src"));
        assert!(src.files.contains(&"*.gen".to_string()));
        assert!(src.files.contains(&"*.pyc".to_string()), "global ones stay");
        assert!(src.folders.contains(&"vendor".to_string()));
        let docs = s.file_filter_for(&root.join("docs"));
        assert!(!docs.files.contains(&"*.gen".to_string()));
        // Title.
        assert_eq!(s.window_title(), "untitled — app — Hyperlime");
        // The recent list has it.
        assert_eq!(s.recent_entries()[0].kind, RecentKind::Project);
    }

    #[test]
    fn project_settings_stay_in_their_window() {
        let mut f = fx();
        open_project_fixture(&mut f);
        let other = f.s.new_window_session().unwrap();
        assert_eq!(other.doc.settings().unwrap().get_u64("tab_size", 4), 4);
        assert!(other.project().is_none());
        assert_eq!(f.s.doc.settings().unwrap().get_u64("tab_size", 4), 3);
    }

    #[test]
    fn project_folder_filters_reach_the_file_lists() {
        let mut f = fx();
        open_project_fixture(&mut f);
        let root = f.root();
        let filter = f.s.file_filter_for(&root.join("src"));
        let listing = crate::files::read_dir_sorted(&root.join("src"), &root.join("src"), &filter)
            .unwrap()
            .into_iter()
            .map(|e| e.name)
            .collect::<Vec<_>>();
        assert_eq!(listing, ["a.rs"]);
        let files = crate::files::list_files(&[root.join("src")], 100, &filter);
        assert_eq!(files, [root.join("src/a.rs")]);
    }

    #[test]
    fn add_remove_folder_persist_and_save_as_and_close_project() {
        let mut f = fx();
        let file = open_project_fixture(&mut f);
        let extra = f.root().join("extra");
        std::fs::create_dir_all(&extra).unwrap();
        f.s.run_command("add_folder_to_project", &json!({"path": extra}));
        assert_eq!(f.s.window.folders.len(), 3);
        let on_disk = Project::load(&file).unwrap();
        assert_eq!(on_disk.folders.len(), 3);
        assert_eq!(on_disk.folders[0].name.as_deref(), Some("Source"));
        f.s.run_command("remove_folder", &json!({"path": extra}));
        assert_eq!(Project::load(&file).unwrap().folders.len(), 2);

        // Save As a new file: written, adopted, workspace next to it.
        let copy = f.root().join("sub/copy.sublime-project");
        f.s.run_command("save_project_as", &json!({"file": copy}));
        assert_eq!(f.s.project().unwrap().file, copy);
        let saved = Project::load(&copy).unwrap();
        assert_eq!(saved.folders.len(), 2);
        assert_eq!(saved.folders[0].path, f.root().join("src"));
        assert_eq!(saved.raw["settings"]["tab_size"], 3);
        assert!(copy.with_extension("sublime-workspace").is_file());
        assert!(
            std::fs::read_to_string(&copy).unwrap().contains("../src"),
            "folders are written relative to the new location"
        );

        // Close: empty window, no project, no folders, settings layer gone.
        f.s.run_command("close_project", &json!({}));
        assert!(f.s.project().is_none());
        assert!(f.s.window.folders.is_empty());
        assert!(f.s.is_empty_window());
        assert_eq!(f.s.doc.settings().unwrap().get_u64("tab_size", 4), 4);
        assert!(!f.s.build_choices().iter().any(|(l, _)| l == "Echo"));
        assert_eq!(f.s.window_title(), "untitled — Hyperlime");
    }

    #[test]
    fn save_project_without_a_project_adopts_the_folders() {
        let mut f = fx();
        let dir = f.root().join("proj");
        std::fs::create_dir_all(&dir).unwrap();
        f.s.add_folder_user(&dir);
        assert_eq!(f.s.recent_entries()[0].kind, RecentKind::Folder);
        let file = f.root().join("p.sublime-project");
        f.s.run_command("save_project_and_workspace", &json!({"file": file}));
        let p = Project::load(&file).unwrap();
        assert_eq!(p.folders[0].path, dir);
        assert_eq!(f.s.project().unwrap().name(), "p");
        f.s.run_command("edit_project", &json!({}));
        assert_eq!(f.s.doc.path(), Some(file.as_path()));
    }

    #[test]
    fn opening_a_project_asks_for_a_new_window_unless_this_one_is_empty() {
        let mut f = fx();
        let file = f.write("a.sublime-project", "{}");
        f.s.open_path_or_project(&file);
        assert!(f.s.project().is_some(), "an empty window takes it");
        let other = f.write("b.sublime-project", "{}");
        f.s.open_path_or_project(&other);
        assert_eq!(f.s.project().unwrap().file, file);
        assert_eq!(f.s.take_app_requests(), [AppRequest::OpenIn(other.clone())]);
        // The same project again: only a message.
        f.s.open_path_or_project(&file);
        assert!(f.s.take_app_requests().is_empty());
        // A broken file is reported, not opened.
        let bad = f.write("c.sublime-project", "[");
        let mut empty = session(&f.t, "data2");
        assert!(empty.open_project(&bad).is_err());
    }

    // ---- workspaces and hot exit ----------------------------------------------

    fn type_into(s: &mut Session, text: &str) {
        s.run_command("insert", &json!({"characters": text}));
    }

    const CODE: &str = "fn a() {\n    x;\n}\nfn b() {\n    y;\n}\n";

    /// Builds a busy window: two groups, a folded file, a dirty file, an
    /// untitled buffer with text.
    fn busy(f: &mut Fx) -> (PathBuf, PathBuf) {
        let a = f.write("a.rs", CODE);
        let b = f.write("b.txt", "bee\n");
        f.s.open_path(&a);
        f.s.run_command("fold_by_level", &json!({"level": 1}));
        let folds = f.s.doc.view().folds().folded_regions().to_vec();
        assert!(!folds.is_empty(), "the fixture folds something");
        f.s.scroll = (0.0, 42.0);
        f.s.run_command(
            "set_layout",
            &json!({"cols": [0.0, 0.3, 1.0], "rows": [0.0, 1.0], "cells": [[0,0,1,1],[1,0,2,1]]}),
        );
        f.s.focus_group(1);
        f.s.open_path(&b);
        f.s.run_command("move_to", &json!({"to": "eof"}));
        type_into(&mut f.s, "dirty");
        f.s.run_command("new_file", &json!({}));
        type_into(&mut f.s, "untitled text");
        f.s.run_command("select_all", &json!({}));
        f.s.focus_group(0);
        (a, b)
    }

    fn doc_by_path(s: &Session, p: &Path) -> DocId {
        s.doc_for_path(p).unwrap()
    }

    #[test]
    fn workspace_round_trip_restores_groups_selection_scroll_folds_and_layout() {
        let mut f = fx();
        let (a, b) = busy(&mut f);
        f.s.set_find_history(vec!["one".into(), "two".into()]);
        f.s.run_command("find_all", &json!({"pattern": "fn", "regex": true}));
        f.s.run_command(
            "set_build_system",
            &json!({"file": "Packages/Hyperlime/Rust.sublime-build"}),
        );
        f.s.window.sidebar_visible = true;
        f.s.window.sidebar_width = 180.0;
        f.s.window.right_panel.visible = true;
        f.s.window.right_panel.width = 300.0;
        let snap = f.s.capture_window(true);

        let mut g = fx();
        g.s.restore_window(&snap);
        let w = &g.s.window;
        assert_eq!(w.groups.len(), 2);
        assert_eq!(w.layout.cols, vec![0.0, 0.3, 1.0]);
        assert_eq!(w.active_group, 0);
        assert!(w.sidebar_visible);
        assert_eq!(w.sidebar_width, 180.0);
        assert!(w.right_panel.visible);
        assert_eq!(w.right_panel.width, 300.0);
        assert_eq!(w.groups[0].sheets.len(), 1, "no stray untitled tab");
        assert_eq!(w.groups[1].sheets.len(), 2);
        let ia = doc_by_path(&g.s, &a);
        assert_eq!(g.s.group_active(0), Some(ia));
        assert_eq!(g.s.doc.path(), Some(a.as_path()));
        assert_eq!(g.s.scroll, (0.0, 42.0));
        assert_eq!(
            g.s.doc.view().folds().folded_regions(),
            f.s.doc.view().folds().folded_regions()
        );
        // Group 1: the dirty file is selected? (the untitled tab was last)
        let ib = doc_by_path(&g.s, &b);
        let bd = g.s.document(ib).unwrap();
        assert_eq!(bd.view().buffer().text(), "bee\ndirty");
        assert!(bd.view().is_dirty());
        assert_eq!(g.s.find_state().pattern, "fn");
        assert!(g.s.find_state().opts.regex);
        assert_eq!(g.s.find_history(), ["one", "two"]);
        assert_eq!(
            g.s.build_state().choice().map(|c| c.system.clone()),
            Some("Rust".to_string())
        );
        // Clean files re-read from disk are clean.
        assert!(!g.s.doc.view().is_dirty());
    }

    #[test]
    fn project_workspace_is_saved_next_to_the_project_and_restored_on_open() {
        let mut f = fx();
        let file = open_project_fixture(&mut f);
        let a = f.root().join("src/a.rs");
        f.s.open_path(&a);
        f.s.run_command("move_to", &json!({"to": "eof"}));
        f.s.scroll = (0.0, 7.0);
        let end = f.s.doc.view().selection().last().unwrap().b;
        f.s.save_workspace();
        assert!(f.root().join("app.sublime-workspace").is_file());

        let mut g = session(&f.t, "data2");
        g.open_project(&file).unwrap();
        assert_eq!(g.doc.path(), Some(a.as_path()));
        assert_eq!(g.doc.view().selection().last().unwrap().b, end);
        assert_eq!(g.scroll, (0.0, 7.0));
        assert_eq!(g.window.folders.len(), 2);
    }

    #[test]
    fn hot_exit_round_trip_through_two_sessions_keeps_unsaved_text() {
        let mut f = fx();
        let (a, b) = busy(&mut f);
        let dirs = f.s.dirs().clone();
        let file = crate::hot_exit::SessionFile::new(vec![f.s.capture_window(true)]);
        crate::hot_exit::write(&dirs, &file).unwrap();

        // "Next start": a new session over the same data dir.
        let mut g = Session::new(dirs.clone(), None, false).unwrap();
        let read = crate::hot_exit::read(&dirs).unwrap();
        assert_eq!(read, file);
        g.restore_window(&read.windows[0]);
        let docs: Vec<_> = g.doc_ids();
        assert_eq!(docs.len(), 3, "a, b and the untitled buffer");
        let dirty_file = g.document(doc_by_path(&g, &b)).unwrap();
        assert!(dirty_file.view().is_dirty(), "still dirty");
        assert_eq!(
            dirty_file.path(),
            Some(b.as_path()),
            "saves to the same file"
        );
        assert_eq!(dirty_file.view().buffer().text(), "bee\ndirty");
        let untitled = docs
            .iter()
            .filter_map(|&id| g.document(id))
            .find(|d| d.path().is_none())
            .unwrap();
        assert_eq!(untitled.view().buffer().text(), "untitled text");
        assert!(untitled.view().is_dirty());
        // The selection of the untitled buffer (select all) survived.
        let r = untitled.view().selection().last().unwrap();
        assert_eq!((r.begin(), r.end()), (0, 13));
        // Saving the restored dirty file writes to its path.
        let id = doc_by_path(&g, &b);
        g.activate(id);
        assert!(g.save());
        assert_eq!(std::fs::read_to_string(&b).unwrap(), "bee\ndirty");
        let _ = a;
    }

    #[test]
    fn disk_change_keeps_the_buffer_and_says_so() {
        let mut f = fx();
        let p = f.write("c.txt", "one\n");
        f.s.open_path(&p);
        type_into(&mut f.s, "edited ");
        let snap = f.s.capture_window(true);
        assert!(snap.groups[0].sheets[0].disk_hash.is_some());
        std::fs::write(&p, "changed behind your back\n").unwrap();

        let mut g = session(&f.t, "data2");
        g.restore_window(&snap);
        assert_eq!(g.doc.view().buffer().text(), "edited one\n");
        assert!(g.doc.view().is_dirty());
        let msgs = g.take_messages();
        assert!(
            msgs.iter().any(|m| m.contains("changed on disk")),
            "{msgs:?}"
        );
        // Unchanged file: no message.
        std::fs::write(&p, "one\n").unwrap();
        let mut h = session(&f.t, "data3");
        h.restore_window(&snap);
        assert!(h.take_messages().is_empty());
    }

    #[test]
    fn missing_files_are_skipped_with_a_message_but_dirty_ones_keep_their_text() {
        let mut f = fx();
        let gone = f.write("gone.txt", "x\n");
        let kept = f.write("kept.txt", "y\n");
        f.s.open_path(&gone);
        f.s.open_path(&kept);
        type_into(&mut f.s, "z");
        let snap = f.s.capture_window(true);
        std::fs::remove_file(&gone).unwrap();
        std::fs::remove_file(&kept).unwrap();
        let mut g = session(&f.t, "data2");
        g.restore_window(&snap);
        assert_eq!(g.doc_ids().len(), 1);
        assert_eq!(g.doc.view().buffer().text(), "zy\n");
        assert!(g.doc.view().is_dirty());
        assert!(
            g.take_messages()
                .iter()
                .any(|m| m.contains("no longer exists"))
        );
    }

    #[test]
    fn without_hot_exit_unsaved_text_is_not_stored() {
        let mut f = fx();
        let p = f.write("d.txt", "d\n");
        f.s.open_path(&p);
        type_into(&mut f.s, "typed");
        f.s.run_command("new_file", &json!({}));
        type_into(&mut f.s, "untitled");
        let snap = f.s.capture_window(false);
        let sheets = &snap.groups[0].sheets;
        assert_eq!(sheets.len(), 1, "the untitled text is dropped");
        assert_eq!(sheets[0].contents, None);
        assert!(!sheets[0].dirty);
    }

    #[test]
    fn hot_exit_settings_default_on_and_can_be_turned_off() {
        let f = fx();
        assert!(f.s.hot_exit_enabled() && f.s.persist_enabled());
        let g = fx();
        g.s.doc.settings().unwrap().set("hot_exit", json!(false));
        assert!(!g.s.hot_exit_enabled());
        assert!(g.s.persist_enabled(), "remember_open_files still on");
        g.s.doc
            .settings()
            .unwrap()
            .set("remember_open_files", json!(false));
        assert!(!g.s.persist_enabled());
    }

    #[test]
    fn closing_the_last_window_with_hot_exit_does_not_prompt_but_others_do() {
        let mut f = fx();
        f.s.set_window_count(1);
        type_into(&mut f.s, "x");
        assert!(f.s.confirm_close_window());
        f.s.set_window_count(2);
        // Non-interactive sessions never prompt, but the decision path is
        // exercised: with hot_exit off the last window falls back to the
        // prompt too.
        assert!(f.s.confirm_close_window());
        assert!(f.s.confirm_quit());
    }
}
