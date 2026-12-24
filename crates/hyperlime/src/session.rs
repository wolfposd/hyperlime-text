//! The window-independent core of the app: the open documents (sheets), the
//! command registry, layered settings, the keymap and the clipboard. The
//! winit `App` and the [`Shell`](crate::shell::Shell) are thin layers around
//! it, and tests and the snapshot mode drive it directly.
//!
//! # Documents
//!
//! [`Window`] (see [`crate::window`]) says which documents are open and which
//! is active. The *active* document lives in [`Session::doc`] (with its scroll
//! offset in [`Session::scroll`]) so all text commands keep working on one
//! field; the others are parked in a map and swapped in by
//! [`activate`](Session::activate). A document's [`DocId`] is also its view id
//! in the command registry (macros, `last_command`).

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc;

use hl_commands::{CommandOutcome, Ctx, Dispatch, Macro, Menu, Palette};
use hl_keymap::{KeyPress, Keymap, Match, Matcher, Platform};
use hl_render::FontConfig;
use hl_resources::PackageSet;
use hl_search::files::{FilesRequest, format_find_results, search_files_collect};
use hl_search::filter::{Special, WhereFilter};
use hl_settings::SettingsStore;
use hl_syntax::{ColorScheme, Syntaxes};
use hl_text::Region;
use serde_json::{Value, json};

use crate::app_event;
use crate::commands::{self, Reg, Request, WindowCtx};
use crate::context::DocContext;
use crate::default_package;
use crate::dialogs::{self, Answer, Dialogs, FileRequest, Level};
use crate::document::Document;
use crate::find_ops::{self, FindState};
use crate::keymap::current_platform;
use crate::language::{LibraryHandle, Popup};
use crate::paths::DataDirs;
use crate::window::{DocId, Layout, Window};

mod build;
mod clones;
mod debug;
mod ext;
mod extra;
mod history;
mod marks;
mod menus;
mod panels;
mod projects;
mod result_phantoms;
mod spell;
pub(crate) mod symbols;
mod vcs;

/// Points minihtml's `res://Packages/...` image sources at the package
/// files under `dirs` (a lazily scanned, private package set, so rendering
/// needs no session). Re-run after a rescan to drop stale pictures.
fn install_image_loader(dirs: &DataDirs) {
    let roots = dirs.roots();
    let cell: RefCell<Option<PackageSet>> = RefCell::new(None);
    hl_minihtml::set_resource_loader(Some(Rc::new(move |path: &str| {
        let mut cell = cell.borrow_mut();
        let set = cell.get_or_insert_with(|| {
            let mut p = PackageSet::scan(&roots).unwrap_or_default();
            default_package::register(&mut p);
            p
        });
        set.load_binary_resource(path).ok()
    })));
}

/// Clipboard: the system one, or an in-memory stand-in for tests.
enum Clip {
    System(Option<arboard::Clipboard>),
    /// Shared by all windows of the process, like the system clipboard.
    Memory(Rc<RefCell<String>>),
}

impl Clip {
    fn get(&mut self) -> String {
        match self {
            Clip::System(c) => c
                .as_mut()
                .and_then(|c| c.get_text().ok())
                .unwrap_or_default(),
            Clip::Memory(s) => s.borrow().clone(),
        }
    }
    fn set(&mut self, t: String) {
        match self {
            Clip::System(c) => {
                if let Some(c) = c {
                    let _ = c.set_text(t);
                }
            }
            Clip::Memory(s) => *s.borrow_mut() = t,
        }
    }
}

/// What a key press did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyOutcome {
    /// A binding fired (or was unimplemented and consumed).
    Ran,
    /// A chord is waiting for its next key.
    Pending,
    /// The press broke a chord and was consumed.
    Consumed,
    /// No binding: the caller may insert the typed text.
    Unbound,
}

/// Result of [`Session::run_command`].
#[derive(Debug, Clone, PartialEq)]
pub enum RunResult {
    /// The command ran.
    Ran,
    /// No such command: consumed and logged.
    Unimplemented,
    /// The command reported an error.
    Failed(String),
}

/// What a window asks the application (the process around all windows) to
/// do. Taken by the shell ([`Session::take_app_requests`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppRequest {
    /// Open another window.
    NewWindow,
    /// Open a project file (or a folder) in a new window.
    OpenIn(PathBuf),
    /// Open the settings (read-only defaults beside the user's file) in a
    /// new window: `base_file`, `user_file` as in `edit_settings`.
    EditSettings {
        base_file: Option<String>,
        user_file: Option<String>,
        default: Option<String>,
    },
    /// Download Package Control into `Installed Packages`.
    InstallPackageControl,
    /// Download a Python for the plugin host into `Local/Python` and run
    /// the host on it (see [`crate::python_install`]).
    InstallPython(crate::python_install::Version),
    /// Download Node.js into `Local/Node`, for the coding agents (see
    /// [`crate::node_install`]).
    InstallNode,
    /// Toggle full screen for the window.
    ToggleFullScreen,
    /// Help ▸ Check for Updates (see [`crate::update`]).
    CheckForUpdates,
}

/// What [`Session::move_doc_to_group`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MoveOutcome {
    /// The tab now lives in the other window under this id.
    Moved(DocId),
    /// The other window already had the file: its tab was selected and the
    /// clean dragged copy closed.
    Merged,
    /// The other window already had the file and the dragged copy has
    /// unsaved changes: nothing moved, the other window was told.
    KeptBoth,
}

/// A document that is open but not the active one.
struct Parked {
    doc: Document,
    scroll: (f32, f32),
}

/// What the tab bar shows for one tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SheetInfo {
    /// The document.
    pub id: DocId,
    /// Tab title.
    pub title: String,
    /// Full path (tooltip).
    pub path: Option<PathBuf>,
    /// Unsaved changes.
    pub dirty: bool,
    /// Preview tab.
    pub transient: bool,
    /// The active tab.
    pub selected: bool,
    /// Selected along with the active tab (multi-select), not active.
    pub also_selected: bool,
}

/// The status bar's view of the active document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusInfo {
    /// `Line 3, Column 7`, or the selection size.
    pub position: String,
    /// `Spaces: 4` / `Tab Size: 4`.
    pub indentation: String,
    /// `Unix` / `Windows` / `Mac OS 9`.
    pub line_endings: String,
    /// `UTF-8`.
    pub encoding: String,
    /// The syntax name.
    pub syntax: String,
    /// The active view's `view.set_status` entries, sorted by key (shown in
    /// the status bar after the transient message).
    pub statuses: BTreeMap<String, String>,
}

/// What a new window takes over from the window that opened it.
struct Shared {
    store: SettingsStore,
    keymap: Keymap,
    syntaxes: Arc<Syntaxes>,
    library: LibraryHandle,
    clip: Option<Rc<RefCell<String>>>,
}

/// A find-in-files search running on a background thread.
struct FindJob {
    rx: mpsc::Receiver<Result<String, String>>,
}

/// The editor session. See the module docs.
pub struct Session {
    /// The active document.
    pub doc: Document,
    /// The active document's scroll offset `(x, y)` in physical pixels.
    pub scroll: (f32, f32),
    active_id: DocId,
    parked: HashMap<DocId, Parked>,
    window: Window,
    reg: Reg,
    win: WindowCtx,
    packages: PackageSet,
    store: SettingsStore,
    keymap: Keymap,
    matcher: Matcher,
    dirs: DataDirs,
    platform: Platform,
    syntaxes: Arc<Syntaxes>,
    /// The `.sublime-syntax` resources the registry was built from, so a
    /// reload can tell whether anything changed.
    syntax_resources: Vec<String>,
    clip: Clip,
    /// Dialogs plugins open (`sublime.message_dialog` and friends).
    dialogs: Box<dyn Dialogs>,
    interactive: bool,
    wake: Option<Arc<dyn Fn() + Send + Sync>>,
    exit: bool,
    quit_all: bool,
    app_requests: Vec<AppRequest>,
    font: FontConfig,
    scheme_name: String,
    theme_name: String,
    messages: Vec<String>,
    shell_requests: Vec<(String, Value)>,
    find: FindState,
    find_scope: Option<Vec<Region>>,
    find_job: Option<FindJob>,
    /// The document find commands work on when the bottom panel has focus
    /// (`None`: the active document).
    find_target: Option<DocId>,
    /// The output panels by name (`window.create_output_panel`, the build
    /// panel `exec`); see `session/panels.rs`.
    panels: panels::Panels,
    /// How many console lines the console panel has shown.
    console_synced: usize,
    build: build::BuildState,
    /// Breakpoints and the debugging session (see `session/debug.rs`).
    debug: debug::Debugger,
    library: LibraryHandle,
    popup: Option<Popup>,
    /// The keyboard focus is inside the right panel (the shell tells the
    /// session before each key, for the `right_panel_focus` context key).
    right_panel_focus: bool,
    /// The keyboard focus is in a right panel chat input (the shell tells
    /// the session before each key, for the `side_panel_input` context key).
    side_panel_input_focus: bool,
    /// How many `chain` commands are running inside each other.
    chain_depth: usize,
    /// Views that share their text (`clone_file`).
    clones: clones::Clones,
    /// The last `on_query_completions` round, whose late `CompletionList`s
    /// are merged into the popup (see [`Session::plugin_completions_arrived`]).
    completion_query: Option<CompletionQuery>,
    /// The prefix length the open popup (or running query) was asked with.
    popup_min: usize,
    /// Paths of closed tabs, newest last (`reopen_last_file`).
    closed_files: Vec<PathBuf>,
    /// The project symbol index (see `session/symbols.rs`), while the
    /// window has folders and `index_files` is on.
    symbol_index: Option<crate::symbol_index::SymbolIndex>,
    /// The folders the index was last configured for.
    index_folders: Option<Vec<PathBuf>>,
    /// Spell checking (see `session/spell.rs`).
    spell: spell::Spell,
    /// Git status and diff bases (see `session/vcs.rs`).
    vcs: vcs::Vcs,
    /// The locations the definitions hover popup links to.
    hover_locations: Vec<crate::symbol_index::Location>,
    /// The view stack and the jump history (see `session/history.rs`).
    history: history::History,
    /// Texts copied or cut, newest last (`paste_from_history`).
    clip_history: Vec<String>,
    /// Project, find history and window count (see [`projects`]).
    pw: projects::ProjectState,
    /// Process-unique id of this window, for plugin handles.
    key: u64,
    /// Commands no native handler knew, with the document they ran on (taken
    /// by the app, which offers them to plugins).
    unknown: Vec<(String, Value, DocId)>,
    /// `window.settings()` of plugins: per-window values, not persisted.
    window_settings: serde_json::Map<String, Value>,
    /// `Window.template_settings()`.
    window_template_settings: serde_json::Map<String, Value>,
    /// Answers keymap context keys nothing built in knows (plugins).
    context_hook: Option<ContextHook>,
    /// The running plugin host (command hooks, `on_pre_save`, palette/menu
    /// queries), installed by the app.
    plugins: Option<crate::plugins::HostRef>,
}

/// See [`Session::set_plugin_host`]: `(view id, document, key, operator,
/// operand, match_all)`.
pub type ContextHook =
    Rc<dyn Fn(u64, &Document, &str, hl_keymap::Operator, &Value, bool) -> Option<bool>>;

/// A question for the plugins' `on_query_completions`, see
/// [`Session::take_completion_question`].
#[derive(Debug, Clone)]
pub struct CompletionQuestion {
    /// The id late `CompletionList`s are tagged with.
    pub id: u64,
    /// The view it is about.
    pub view: u64,
    /// The word before the caret.
    pub prefix: String,
    /// The carets.
    pub locations: Vec<usize>,
}

/// What the plugins answered for the popup now shown, kept so lists they
/// fill later can be merged in while the caret stays put.
#[derive(Debug)]
struct CompletionQuery {
    /// The id the host tags late lists with.
    id: u64,
    /// Where it was asked: the document, the last caret, the prefix.
    doc: DocId,
    caret: usize,
    prefix: String,
    /// The shortest prefix the popup was opened for.
    min_prefix: usize,
    /// The items so far and their flags.
    items: Vec<hl_snippets::CompletionItem>,
    flags: u32,
    /// The items are those of the previous letter of the same word, shown
    /// until the plugins answer for this one.
    stale: bool,
    /// The plugins were asked.
    asked: bool,
}

/// Re-indents pasted `text` to `base` (see `Session::reindent_paste`).
/// `strip_first`: the first line also drops its own indentation.
fn reindent_lines(text: &str, base: &str, strip_first: bool) -> String {
    let lines: Vec<&str> = text.split('\n').collect();
    let ws = |l: &str| l.len() - l.trim_start_matches([' ', '\t']).len();
    let common = lines[1..]
        .iter()
        .filter(|l| !l.trim().is_empty())
        .map(|l| ws(l))
        .min()
        .unwrap_or(0);
    let mut out = Vec::with_capacity(lines.len());
    out.push(if strip_first {
        lines[0].trim_start_matches([' ', '\t']).to_owned()
    } else {
        lines[0].to_owned()
    });
    for l in &lines[1..] {
        if l.trim().is_empty() {
            out.push(String::new());
        } else {
            out.push(format!("{base}{}", &l[common.min(ws(l))..]));
        }
    }
    out.join("\n")
}

/// Texts kept for `paste_from_history`.
const MAX_CLIP_HISTORY: usize = 15;

/// Closed files remembered for `reopen_last_file`.
const MAX_CLOSED_FILES: usize = 32;

/// Source of completion query ids.
static NEXT_COMPLETION_QUERY: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Source of [`Session::key`]s.
static NEXT_WINDOW_KEY: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session")
            .field("doc", &self.doc)
            .finish_non_exhaustive()
    }
}

impl Session {
    /// Builds a session over `dirs` with at most one file. `interactive`
    /// allows dialogs and the system clipboard (off for tests and snapshots).
    #[cfg(test)]
    pub fn new(dirs: DataDirs, file: Option<&Path>, interactive: bool) -> Result<Session, String> {
        let files: Vec<PathBuf> = file.into_iter().map(Path::to_path_buf).collect();
        Self::with_args(dirs, &files, &[], interactive)
    }

    /// Builds a session that opens `files` in tabs and `folders` in the
    /// sidebar (a directory among `files` is treated as a folder). With
    /// nothing to open there is one untitled tab.
    pub fn with_args(
        dirs: DataDirs,
        files: &[PathBuf],
        folders: &[PathBuf],
        interactive: bool,
    ) -> Result<Session, String> {
        Self::build(dirs, files, folders, interactive, None)
    }

    /// A new window for the same app: its own documents, groups, folders
    /// and find / build state, sharing this window's settings store,
    /// keymap, syntaxes, snippet library and clipboard (the packages are
    /// scanned again; they are plain files). It starts with one untitled
    /// tab.
    pub fn new_window_session(&self) -> Result<Session, String> {
        let shared = Shared {
            // A project's settings layer belongs to its window only.
            store: if self.pw.project.is_some() {
                SettingsStore::new(&self.packages, self.platform, None)
            } else {
                self.store.clone()
            },
            keymap: self.keymap.clone(),
            syntaxes: self.syntaxes.clone(),
            library: self.library.clone(),
            clip: match &self.clip {
                Clip::Memory(m) => Some(m.clone()),
                Clip::System(_) => None,
            },
        };
        Self::build(self.dirs.clone(), &[], &[], self.interactive, Some(shared))
    }

    fn build(
        dirs: DataDirs,
        files: &[PathBuf],
        folders: &[PathBuf],
        interactive: bool,
        shared: Option<Shared>,
    ) -> Result<Session, String> {
        // Phase timings for `HL_LOG` (start-up performance).
        let mut lap = std::time::Instant::now();
        let mut phase = |name: &str| {
            let now = std::time::Instant::now();
            app_event::log(&format!(
                "startup: {name} {:.1} ms",
                (now - lap).as_secs_f64() * 1e3
            ));
            lap = now;
        };
        if let Err(e) = dirs.ensure() {
            app_event::log(&format!("cannot create {}: {e}", dirs.root.display()));
        }
        let mut packages = PackageSet::scan(&dirs.roots()).unwrap_or_else(|e| {
            app_event::log(&format!("package scan failed: {e}"));
            PackageSet::default()
        });
        default_package::register(&mut packages);
        for e in packages.scan_errors() {
            app_event::log(&format!("package problem: {e}"));
        }
        install_image_loader(&dirs);
        let platform = current_platform();
        let (store, keymap, library, syntaxes, shared_clip) = match shared {
            Some(sh) => (sh.store, sh.keymap, sh.library, sh.syntaxes, sh.clip),
            None => {
                phase("packages");
                let store = SettingsStore::new(&packages, platform, None);
                for e in store.errors() {
                    app_event::log(&format!("settings problem: {e}"));
                }
                phase("settings");
                let keymap = load_keymap(&packages, platform);
                phase("keymap");
                let library = load_library(&packages);
                phase("snippets");
                let syntaxes = Arc::new(load_syntaxes(&packages));
                phase("syntaxes");
                (store, keymap, library, syntaxes, None)
            }
        };
        let mut doc = Document::untitled(syntaxes.clone(), ColorScheme::default_dark());
        doc.attach_library(library.clone());
        let mut window = Window::new();
        let active_id = window.alloc_id();
        window.add_sheet(active_id, false);
        let syntax_resources = packages.find_resources("*.sublime-syntax");
        let mut s = Session {
            key: NEXT_WINDOW_KEY.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            unknown: Vec::new(),
            window_settings: serde_json::Map::new(),
            window_template_settings: serde_json::Map::new(),
            context_hook: None,
            plugins: None,
            doc,
            scroll: (0.0, 0.0),
            active_id,
            parked: HashMap::new(),
            window,
            reg: commands::build_registry(),
            win: WindowCtx::default(),
            packages,
            store,
            keymap,
            matcher: Matcher::new(),
            dirs,
            platform,
            syntax_resources,
            syntaxes,
            clip: if interactive {
                Clip::System(arboard::Clipboard::new().ok())
            } else {
                Clip::Memory(shared_clip.unwrap_or_default())
            },
            dialogs: if interactive {
                Box::new(dialogs::Native)
            } else {
                Box::new(dialogs::Silent)
            },
            interactive,
            wake: None,
            exit: false,
            quit_all: false,
            app_requests: Vec::new(),
            font: FontConfig::default(),
            scheme_name: String::new(),
            theme_name: String::new(),
            messages: Vec::new(),
            shell_requests: Vec::new(),
            find: FindState::default(),
            find_scope: None,
            find_job: None,
            find_target: None,
            panels: panels::Panels::default(),
            console_synced: 0,
            build: build::BuildState::default(),
            debug: debug::Debugger::default(),
            library,
            popup: None,
            right_panel_focus: false,
            side_panel_input_focus: false,
            chain_depth: 0,
            clones: clones::Clones::default(),
            completion_query: None,
            popup_min: 0,
            closed_files: Vec::new(),
            symbol_index: None,
            index_folders: None,
            hover_locations: Vec::new(),
            vcs: vcs::Vcs::default(),
            spell: spell::Spell::default(),
            history: history::History::default(),
            clip_history: Vec::new(),
            pw: projects::ProjectState::default(),
        };
        s.reload_build_systems();
        s.attach_settings();
        s.sync_settings();
        for f in folders {
            s.add_folder(f);
        }
        for f in files {
            if f.is_dir() {
                s.add_folder(f);
            } else if crate::project::is_project_file(f) {
                s.open_in_window_or_new(f);
            } else {
                s.open_path_result(f, false)
                    .map_err(|e| format!("{}: {e}", f.display()))?;
            }
        }
        Ok(s)
    }

    fn attach_settings(&mut self) {
        let vs = self.store.view_settings(Some(self.doc.syntax_name()));
        self.doc.attach_settings(vs);
    }

    /// The data directories.
    pub fn dirs(&self) -> &DataDirs {
        &self.dirs
    }

    /// The syntax registry shared by the documents.
    pub fn syntaxes(&self) -> &Syntaxes {
        &self.syntaxes
    }

    /// The window model (tabs, folders).
    pub fn window(&self) -> &Window {
        &self.window
    }

    /// The window model, mutably (sidebar toggle).
    pub fn window_mut(&mut self) -> &mut Window {
        &mut self.window
    }

    /// The active document's id.
    pub fn active_id(&self) -> DocId {
        self.active_id
    }

    /// The package overlay.
    pub fn packages(&self) -> &PackageSet {
        &self.packages
    }

    /// The loaded keymap.
    pub fn keymap(&self) -> &Keymap {
        &self.keymap
    }

    /// The platform key bindings are shown for.
    pub fn platform(&self) -> Platform {
        self.platform
    }

    /// The command registry.
    #[cfg(test)]
    pub fn registry(&self) -> &Reg {
        &self.reg
    }

    /// The command palette entries from all packages that can run now, with
    /// the caption of commands that describe themselves. Plugin commands
    /// are queried in the host (`command.query`), cached for this call (one
    /// palette open).
    pub fn palette_entries(&mut self) -> Vec<hl_commands::PaletteEntry> {
        let pal = Palette::from_packages(&self.packages, self.platform);
        self.sync_git_flags();
        self.sync_install_flags();
        let mut cache = HashMap::new();
        let mut out = Vec::new();
        for e in pal.entries {
            let st = {
                let env = hl_commands::Env {
                    app: &(),
                    window: &self.win,
                    view: Some(&self.doc),
                };
                match self.reg.query(&env, &e.command, &e.args) {
                    Some(st) => Some(st),
                    None => self.plugin_command_state(&mut cache, &e.command, &e.args),
                }
            };
            let Some(st) = st else {
                continue;
            };
            if !st.visible || !st.enabled {
                continue;
            }
            let mut entry = e.clone();
            if let Some(d) = st.description.filter(|d| !d.is_empty()) {
                entry.caption = d;
            }
            out.push(entry);
        }
        // Sublime lists every visible syntax as "Set Syntax: <Name>".
        let at = out
            .iter()
            .position(|e| e.caption.starts_with("Set Syntax:"))
            .unwrap_or(out.len());
        let set_syntax =
            self.syntax_choices()
                .into_iter()
                .map(|(name, arg)| hl_commands::PaletteEntry {
                    caption: format!("Set Syntax: {name}"),
                    command: "set_file_type".into(),
                    args: json!({ "syntax": arg }),
                    source: "Hyperlime/syntaxes".into(),
                });
        out.splice(at..at, set_syntax);
        out
    }

    /// The command palette from all packages.
    #[cfg(test)]
    pub fn palette(&self) -> Palette {
        Palette::from_packages(&self.packages, self.platform)
    }

    /// The main menu from all packages (for the UI wave).
    #[allow(dead_code)]
    pub fn main_menu(&self) -> Menu {
        let mut m = Menu::default();
        m.add_packages(&self.packages, "Main", self.platform);
        m
    }

    /// Calls `f` (from any thread) whenever new highlight spans or
    /// background results arrive.
    pub fn set_wake(&mut self, f: impl Fn() + Send + Sync + 'static) {
        let f: Arc<dyn Fn() + Send + Sync> = Arc::new(f);
        let g = f.clone();
        self.doc.set_highlight_wake(move || g());
        for p in self.parked.values() {
            let g = f.clone();
            p.doc.set_highlight_wake(move || g());
        }
        self.wake = Some(f);
    }

    /// The event loop's wake-up callback (see [`set_wake`](Self::set_wake)).
    pub fn wake_handle(&self) -> Option<Arc<dyn Fn() + Send + Sync>> {
        self.wake.clone()
    }

    /// The font in use (settings plus zoom).
    pub fn font(&self) -> &FontConfig {
        &self.font
    }

    /// True once a command asked to close this window (or quit).
    pub fn exit_requested(&self) -> bool {
        self.exit
    }

    /// True when the request was `exit`: every window should close, not
    /// just this one.
    pub fn quit_requested(&self) -> bool {
        self.quit_all
    }

    /// Forgets a pending exit (a quit another window's unsaved changes
    /// cancelled).
    pub fn cancel_exit(&mut self) {
        self.exit = false;
        self.quit_all = false;
    }

    /// Requests for the application (new window), queued by commands.
    pub fn take_app_requests(&mut self) -> Vec<AppRequest> {
        std::mem::take(&mut self.app_requests)
    }

    /// Replaces the dialogs plugins open (tests script them).
    #[cfg(test)]
    pub fn set_dialogs(&mut self, d: Box<dyn Dialogs>) {
        self.dialogs = d;
    }

    /// `sublime.message_dialog` / `error_message`: a modal box, or a status
    /// message when there is no window to show one in.
    pub fn plugin_message(&mut self, level: Level, text: &str) {
        self.dialogs.message(level, dialogs::DEFAULT_TITLE, text);
        if !self.dialogs.modal() {
            self.messages.push(text.to_owned());
        }
    }

    /// `sublime.ok_cancel_dialog` / `yes_no_cancel_dialog`.
    pub fn plugin_confirm(
        &mut self,
        title: &str,
        text: &str,
        yes: &str,
        no: Option<&str>,
    ) -> Answer {
        let title = if title.is_empty() {
            dialogs::DEFAULT_TITLE
        } else {
            title
        };
        self.dialogs.confirm(title, text, yes, no)
    }

    /// `sublime.open_dialog` / `save_dialog` / `select_folder_dialog`.
    pub fn plugin_pick(&mut self, request: &FileRequest) -> Vec<PathBuf> {
        self.dialogs.pick(request)
    }

    /// Reads the clipboard.
    pub fn clipboard_get(&mut self) -> String {
        self.clip.get()
    }

    /// Writes the clipboard.
    pub fn clipboard_set(&mut self, text: String) {
        self.clip.set(text);
    }

    /// Status messages produced since the last call ("Saved foo.rs").
    pub fn take_messages(&mut self) -> Vec<String> {
        std::mem::take(&mut self.messages)
    }

    /// Commands only the shell can run, queued by the registry.
    pub fn take_shell_requests(&mut self) -> Vec<(String, Value)> {
        std::mem::take(&mut self.shell_requests)
    }

    // ---- settings ---------------------------------------------------------

    /// Applies the layered settings to the document and the presentation.
    /// Returns true if anything visible changed.
    pub fn sync_settings(&mut self) -> bool {
        self.sync_symbol_index(false);
        self.sync_vcs();
        let mut changed = self.doc.apply_settings();
        // Hidden documents (output panels) follow their own view settings.
        for p in self.parked.values_mut() {
            changed |= p.doc.apply_settings();
        }
        let Some(s) = self.doc.settings().cloned() else {
            return changed;
        };
        let size = s.get_f64("font_size", 13.0) as f32;
        self.win.font_size = size;
        let family = s.get_str("font_face", "");
        let font = FontConfig {
            family: (!family.is_empty()).then_some(family),
            size_pt: self.win.font_override.unwrap_or(size).clamp(6.0, 72.0),
            zoom: self
                .win
                .font_override
                .map_or(1.0, |o| o.clamp(6.0, 72.0) / size.max(1.0)),
            ..FontConfig::default()
        };
        if font != self.font {
            self.font = font;
            changed = true;
        }
        let want = s.get_str("color_scheme", "");
        if want != self.scheme_name {
            self.scheme_name = want.clone();
            let scheme = self.load_scheme(&want);
            self.doc.set_scheme(scheme.clone());
            for p in self.parked.values_mut() {
                p.doc.set_scheme(scheme.clone());
            }
            changed = true;
        }
        let want_theme = s.get_str("theme", crate::theme::DEFAULT_THEME);
        if want_theme != self.theme_name {
            self.theme_name = want_theme;
            changed = true;
        }
        changed
    }

    /// Writes `key` = `value` to the User Preferences through the named
    /// settings save path (`Packages/User/Preferences.sublime-settings`) and
    /// re-reads the layered settings, so the change applies at once.
    pub fn save_preference(&mut self, key: &str, value: &Value) -> Result<(), String> {
        let prefs = self.store.load_settings("Preferences");
        prefs.set(key, value.clone());
        prefs
            .save(&self.dirs.user())
            .map_err(|e| format!("save {key}: {e}"))?;
        self.reload_settings();
        Ok(())
    }

    fn load_scheme(&self, res: &str) -> ColorScheme {
        if res.is_empty() {
            return ColorScheme::default_dark();
        }
        let loaded = self
            .packages
            .load_resource(res)
            .map_err(|e| e.to_string())
            .and_then(|t| {
                if res.ends_with(".tmTheme") {
                    ColorScheme::from_tmtheme(&t)
                } else {
                    ColorScheme::from_sublime_color_scheme(&t)
                }
                .map_err(|e| e.to_string())
            });
        loaded.unwrap_or_else(|e| {
            app_event::log(&format!("color scheme {res}: {e}"));
            ColorScheme::default_dark()
        })
    }

    /// Re-reads package files after a `.sublime-settings` change on disk and
    /// reloads the settings. Returns true if something visible changed.
    pub fn reload_settings(&mut self) -> bool {
        if let Err(e) = self.packages.rescan() {
            app_event::log(&format!("package rescan failed: {e}"));
        }
        install_image_loader(&self.dirs);
        self.store.reload(&self.packages);
        self.reload_syntaxes();
        self.sync_symbol_index(true);
        self.reload_build_systems();
        if let Ok(mut lib) = self.library.write() {
            *lib = hl_library(&self.packages);
        }
        for e in self.store.errors() {
            app_event::log(&format!("settings problem: {e}"));
        }
        app_event::log("settings reloaded");
        self.sync_settings()
    }

    /// Rebuilds the syntax registry when the packages' `.sublime-syntax`
    /// resources changed (a package installed or removed during the
    /// session); open documents re-resolve their syntax and re-highlight.
    /// A no-op when the set of resources is unchanged.
    pub fn reload_syntaxes(&mut self) {
        let paths = self.packages.find_resources("*.sublime-syntax");
        if paths == self.syntax_resources {
            return;
        }
        self.syntax_resources = paths;
        let syn = Arc::new(load_syntaxes(&self.packages));
        self.syntaxes = syn.clone();
        self.doc.replace_syntaxes(syn.clone());
        for p in self.parked.values_mut() {
            p.doc.replace_syntaxes(syn.clone());
        }
        app_event::log("syntaxes reloaded");
    }

    // ---- commands ---------------------------------------------------------

    /// Feeds a key press to the keymap (for the active document).
    pub fn handle_press(&mut self, press: KeyPress) -> KeyOutcome {
        let active = self.active_id;
        self.handle_press_in(active, press)
    }

    /// Feeds a key press to the keymap for document `target` (the active
    /// document, or the shown output panel while it has focus): the matched
    /// text commands then run on `target`.
    pub fn handle_press_in(&mut self, target: DocId, press: KeyPress) -> KeyOutcome {
        let was_pending = self.matcher.is_pending();
        let last = self
            .reg
            .last_command(target)
            .map(|(n, _)| n.to_owned())
            .unwrap_or_default();
        let m = {
            let hook = self.context_hook.clone();
            let vid = crate::plugins::view_id(self.key, target);
            let doc = if target == self.active_id {
                &self.doc
            } else {
                self.parked.get(&target).map_or(&self.doc, |p| &p.doc)
            };
            let q = |k: &str, op, operand: &Value, all| {
                hook.as_ref().and_then(|h| h(vid, doc, k, op, operand, all))
            };
            let ctx = DocContext::new(doc, &last)
                .with_popup(self.popup.is_some())
                .with_debugger(self.debug.state_name())
                .with_right_panel_focus(self.right_panel_focus)
                .with_side_panel_input(self.side_panel_input_focus)
                .with_plugins(&q);
            self.matcher.feed(&self.keymap, press, &ctx)
        };
        match m {
            Match::Command { command, args } => {
                self.run_command_in(target, &command, &args);
                KeyOutcome::Ran
            }
            Match::Pending => KeyOutcome::Pending,
            Match::NoMatch if was_pending => KeyOutcome::Consumed,
            Match::NoMatch => KeyOutcome::Unbound,
        }
    }

    /// Runs a command through the registry on the active document, then
    /// carries out queued window requests and re-syncs settings. Unknown
    /// commands are consumed and logged (`HL_LOG`).
    ///
    /// Before a text/window command runs, the plugins' `on_text_command` /
    /// `on_window_command` listeners may rewrite or cancel it; after it ran,
    /// `on_post_text_command` / `on_post_window_command` is told. Plugin
    /// commands (unknown here) are hooked where they run, in
    /// [`PluginHost::run_command`](crate::plugins::PluginHost::run_command).
    pub fn run_command(&mut self, name: &str, args: &Value) -> RunResult {
        let active = self.active_id;
        self.run_command_in(active, name, args)
    }

    /// Like [`run_command`](Self::run_command), but text commands run on
    /// document `target` (the shown output panel) instead of the active one.
    pub fn run_command_in(&mut self, target: DocId, name: &str, args: &Value) -> RunResult {
        let before = self.location();
        let r = self.run_command_in_inner(target, name, args);
        self.sync_clones();
        self.after_navigation(name, before);
        r
    }

    fn run_command_in_inner(&mut self, target: DocId, name: &str, args: &Value) -> RunResult {
        if name == "commit_completion"
            && self.popup.is_some()
            && args.get("text").is_none()
            && args.get("snippet").is_none()
        {
            self.commit_popup();
            return RunResult::Ran;
        }
        let mut name = name.to_owned();
        let mut args = args.clone();
        if name == "paste" && args.get("text").is_none() {
            args = json!({ "text": self.clip.get() });
        }
        if name == "paste_and_indent" {
            name = "paste".into();
            let text = args
                .get("text")
                .and_then(Value::as_str)
                .map_or_else(|| self.clip.get(), str::to_owned);
            args = json!({ "text": self.reindent_paste(&text) });
        }
        if name == "wrap_lines"
            && args.get("width").is_none()
            && let Some(w) = self.doc.wrap_lines_width()
        {
            args = json!({ "width": w });
        }
        let hooked = self.hook_kind(&name).map(str::to_owned);
        if let Some(kind) = &hooked {
            match self.before_command_hook(kind, &name, &args, target) {
                crate::plugins::CommandRewrite::Unchanged => {}
                crate::plugins::CommandRewrite::Replace(n, a) => {
                    name = n;
                    args = a;
                }
                crate::plugins::CommandRewrite::Cancel => return RunResult::Ran,
            }
        }
        let d = {
            let view = if target == self.active_id {
                Some(&mut self.doc)
            } else {
                self.parked.get_mut(&target).map(|p| &mut p.doc)
            };
            let mut ctx = Ctx {
                app: &mut (),
                window: &mut self.win,
                view,
                window_id: 1,
                view_id: Some(target),
            };
            self.reg.run(&mut ctx, &name, &args)
        };
        let result = match d {
            Dispatch::Unknown => {
                self.unknown.push((name.to_owned(), args.clone(), target));
                RunResult::Unimplemented
            }
            Dispatch::Cancelled => RunResult::Ran,
            Dispatch::Ran {
                scope,
                name: ran,
                outcome,
            } => {
                let kind = match scope {
                    hl_commands::Scope::Text => Some("text"),
                    hl_commands::Scope::Window => Some("window"),
                    hl_commands::Scope::Application => None,
                };
                if !matches!(outcome, CommandOutcome::Error(_))
                    && let Some(kind) = kind
                {
                    self.post_command_hook(kind, &ran, &args, target);
                }
                match outcome {
                    CommandOutcome::Handled => RunResult::Ran,
                    CommandOutcome::Clipboard(t) => {
                        self.remember_clip(&t);
                        self.clip.set(t);
                        RunResult::Ran
                    }
                    CommandOutcome::Error(e) => {
                        eprintln!("hyperlime: {name}: {e}");
                        RunResult::Failed(e)
                    }
                }
            }
        };
        let reqs = std::mem::take(&mut self.win.requests);
        for r in reqs {
            self.handle_request(r);
        }
        if !crate::commands::LANGUAGE_COMMANDS.contains(&name.as_str()) {
            self.update_popup(&name, &args);
        }
        self.refresh_transient();
        self.sync_settings();
        result
    }

    // ---- language features --------------------------------------------------

    /// The completion popup, if shown.
    pub fn popup(&self) -> Option<&Popup> {
        self.popup.as_ref()
    }

    /// Hides the completion popup.
    pub fn hide_popup(&mut self) {
        self.close_popup();
    }

    /// Hides the completion popup and forgets the plugins' pending answers.
    fn close_popup(&mut self) {
        self.popup = None;
        self.completion_query = None;
    }

    /// Moves the popup's highlight by `delta` rows (wrapping).
    pub fn popup_move(&mut self, delta: isize) {
        if let Some(p) = &mut self.popup {
            let n = p.items.len() as isize;
            p.selected = (p.selected as isize + delta).rem_euclid(n.max(1)) as usize;
        }
    }

    /// Inserts the highlighted completion and hides the popup. A command
    /// completion removes the prefix (unless the item keeps it) and runs.
    fn commit_popup(&mut self) {
        let Some(p) = self.popup.take() else { return };
        self.completion_query = None;
        let Some(c) = p.items.get(p.selected) else {
            return;
        };
        let prefix = if c.item.keep_prefix { "" } else { &p.prefix };
        let mut command = None;
        let args = match &c.item.insert {
            hl_snippets::Insert::Text(t) => json!({"prefix": prefix, "text": t}),
            hl_snippets::Insert::Snippet(s) => {
                json!({"prefix": prefix, "snippet": crate::language::trim_snippet(s)})
            }
            hl_snippets::Insert::Command(cmd) => {
                let (name, a) = cmd.split_once(' ').unwrap_or((cmd.as_str(), ""));
                let a = serde_json::from_str(a.trim()).unwrap_or_else(|_| json!({}));
                command = Some((name.trim().to_owned(), a));
                json!({"prefix": prefix, "text": ""})
            }
        };
        self.doc.run_command("commit_completion", &args);
        if let Some((name, a)) = command {
            self.run_command(&name, &a);
        }
        self.refresh_transient();
        self.sync_settings();
    }

    /// Opens (or recomputes) the popup for the prefix before the caret:
    /// the buffer words and the library, plus what the plugins offer. They
    /// are asked after this input (see
    /// [`take_completion_question`](Self::take_completion_question)); their
    /// items for the previous letter of the word stay until they answer.
    /// Hidden when there is nothing to offer.
    fn open_popup(&mut self, min_prefix: usize) {
        let last = self.completion_query.take();
        self.popup_min = min_prefix;
        let prefix = self.doc.view().completion_prefix();
        if prefix.chars().count() < min_prefix {
            self.popup = None;
            return;
        }
        if self.plugins.is_some() {
            let id = NEXT_COMPLETION_QUERY.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let caret = self.doc.view().selection().last().map_or(0, |r| r.b);
            let word = |caret: usize, prefix: &str| caret.saturating_sub(prefix.chars().count());
            let (items, flags) = last
                .filter(|q| {
                    q.doc == self.active_id && word(q.caret, &q.prefix) == word(caret, &prefix)
                })
                .map(|q| (q.items, q.flags))
                .unwrap_or_default();
            self.completion_query = Some(CompletionQuery {
                id,
                doc: self.active_id,
                caret,
                prefix,
                min_prefix,
                items,
                flags,
                stale: true,
                asked: false,
            });
        }
        self.popup = self.compute_popup(min_prefix);
    }

    /// What to ask the plugins for the popup now open, once. The host takes
    /// it after it told them about the change that led to it, so a language
    /// server knows the text it is asked about.
    pub fn take_completion_question(&mut self) -> Option<CompletionQuestion> {
        let view = crate::plugins::view_id(self.key, self.active_id);
        let q = self.completion_query.as_mut().filter(|q| !q.asked)?;
        q.asked = true;
        (q.doc == self.active_id).then(|| CompletionQuestion {
            id: q.id,
            view,
            prefix: q.prefix.clone(),
            locations: self.doc.view().selection().iter().map(|r| r.b).collect(),
        })
    }

    /// The popup for the current caret, with the plugins' items so far.
    fn compute_popup(&self, min_prefix: usize) -> Option<Popup> {
        let q = self.completion_query.as_ref();
        self.doc
            .compute_popup_with(min_prefix, q.map(|q| (q.items.as_slice(), q.flags)))
    }

    /// The plugins answered query `id`, or filled one of its
    /// `CompletionList`s late (`completions.update`): merges `items` into the popup if the caret
    /// and prefix are still where they were asked. True if the popup
    /// changed.
    pub fn plugin_completions_arrived(
        &mut self,
        id: u64,
        items: Vec<hl_snippets::CompletionItem>,
        flags: u32,
    ) -> bool {
        let Some(q) = self.completion_query.as_mut().filter(|q| q.id == id) else {
            return false;
        };
        let caret = self.doc.view().selection().last().map(|r| r.b);
        if q.doc != self.active_id
            || caret != Some(q.caret)
            || self.doc.view().completion_prefix() != q.prefix
        {
            self.completion_query = None;
            return false;
        }
        if std::mem::take(&mut q.stale) {
            q.items.clear();
            q.flags = 0;
        }
        q.items.extend(items);
        q.flags |= flags;
        let min = q.min_prefix;
        let selected = self
            .popup
            .as_ref()
            .and_then(|p| p.items.get(p.selected))
            .map(|c| c.item.trigger.clone());
        let mut popup = self.compute_popup(min);
        if let (Some(p), Some(t)) = (&mut popup, selected)
            && let Some(i) = p.items.iter().position(|c| c.item.trigger == t)
        {
            p.selected = i;
        }
        let changed = popup != self.popup;
        self.popup = popup;
        changed
    }

    /// Typing a word char opens or refreshes the popup (setting
    /// `auto_complete`, at least two chars of prefix, where the caret's
    /// scope matches `auto_complete_selector`); a char listed in the
    /// `auto_complete_triggers` setting opens it with any prefix; backspace
    /// refreshes it while shown; every other command hides it. A popup that
    /// opened with a shorter prefix (a trigger char, `auto_complete`) stays
    /// while its word is typed: `cart.` offers members, and so does `cart.a`.
    fn update_popup(&mut self, name: &str, args: &Value) {
        let typed = match (name, args.get("characters").and_then(Value::as_str)) {
            ("insert", Some(c)) => {
                let mut it = c.chars();
                match (it.next(), it.next()) {
                    (Some(ch), None) => Some(ch),
                    _ => None,
                }
            }
            _ => None,
        };
        let word = typed.is_some_and(|ch| ch.is_alphanumeric() || ch == '_');
        // Shown, or asked for and waiting for a plugin's answer.
        let open = self.popup.is_some() || self.completion_query.is_some();
        if !self.doc.auto_complete_enabled() {
            self.close_popup();
        } else if word && (open || self.doc.auto_complete_here()) {
            self.open_popup(if open { self.popup_min.min(2) } else { 2 });
        } else if name == "left_delete" && self.popup.is_some() {
            // Deleting the whole word hides it.
            self.open_popup(self.popup_min.clamp(1, 2));
        } else if typed.is_some_and(|ch| self.doc.is_auto_complete_trigger(ch)) {
            self.open_popup(0);
        } else {
            self.close_popup();
        }
    }

    fn language_request(&mut self, name: &str, args: &Value) {
        match name {
            "auto_complete" => self.open_popup(0),
            "hide_auto_complete" => self.close_popup(),
            "expand_tab_trigger" => {
                self.close_popup();
                match self.doc.tab_trigger() {
                    Some((prefix, body)) => {
                        self.doc.run_command(
                            "commit_completion",
                            &json!({"prefix": prefix, "snippet": body}),
                        );
                    }
                    None => {
                        self.doc.run_command("insert", &json!({"characters": "\t"}));
                    }
                }
            }
            "goto_definition" => {
                self.close_popup();
                self.goto_symbol(args, crate::symbol_index::Which::Definitions);
            }
            "goto_reference" => {
                self.close_popup();
                self.goto_symbol(args, crate::symbol_index::Which::References);
            }
            "goto_symbol_in_project" => {
                self.close_popup();
                self.goto_symbol_in_project();
            }
            "rebuild_index" => match self.symbol_index.as_mut() {
                Some(ix) => {
                    ix.rebuild();
                    self.messages.push("Rebuilding the index".into());
                }
                None => self.messages.push("No folders to index".into()),
            },
            "show_scope_name" => self.show_scope_name(),
            _ => {}
        }
    }

    /// `show_scope_name`: the scope stack of the first caret as a status
    /// message and as a popup at the caret — one scope per line, the colour
    /// scheme's style for the stack, and a "Copy" link that copies the
    /// scope string to the clipboard. Escape or a caret move hides the
    /// popup (the usual popup rules).
    fn show_scope_name(&mut self) {
        let caret = self.doc.view().selection().first().map_or(0, |r| r.b);
        let scope = self.doc.scope_or_base(caret);
        let scope = scope.trim_end().to_owned();
        self.messages.push(scope.clone());
        let mut html = String::from("<body id=\"show-scope-name\">");
        for s in scope.split_whitespace() {
            html.push_str(&format!("<div>{}</div>", symbols::escape_html(s)));
        }
        // The colour scheme's resolved style for the whole stack.
        let style = self.doc.scheme().style_for_scope(&scope);
        let fg = style.foreground;
        let hex = format!("#{:02x}{:02x}{:02x}", fg.r, fg.g, fg.b);
        let mut font = Vec::new();
        if style.font_style.bold {
            font.push("bold");
        }
        if style.font_style.italic {
            font.push("italic");
        }
        if style.font_style.underline {
            font.push("underline");
        }
        let style_text = if font.is_empty() {
            hex.clone()
        } else {
            format!("{hex}, {}", font.join(", "))
        };
        html.push_str(&format!(
            "<div class=\"meta\" style=\"color:{hex}\">{}</div>",
            symbols::escape_html(&style_text)
        ));
        html.push_str("<div><a href=\"hl-copy-scope\">Copy</a></div></body>");
        let sel_at_show = self
            .doc
            .view()
            .selection()
            .regions()
            .iter()
            .map(|r| (r.region.a, r.region.b))
            .collect();
        // Bump the version across popups so the window re-renders even
        // when the previous popup had the same one.
        let version = self.doc.plugin_popup().map_or(1, |p| p.version + 1);
        self.doc.set_plugin_popup(crate::document::PluginPopup {
            content: html,
            flags: 0,
            location: -1,
            max_width: 320.0,
            max_height: 240.0,
            navigate_token: None,
            copy_link: Some(("hl-copy-scope".to_owned(), scope)),
            hide_token: None,
            sel_at_show,
            version,
        });
    }

    /// Puts the caret at 0-based `row` / `col` (clamped) of the active
    /// document, and scrolls there.
    pub fn goto_row_col(&mut self, row: usize, col: usize) {
        let buf = self.doc.view().buffer();
        let row = row.min(buf.line_count().saturating_sub(1));
        let line = buf.line_region(row);
        let pt = (line.a + col).min(line.b);
        self.doc
            .view_mut()
            .set_selection(hl_selection::Selection::from_regions([Region::point(pt)]));
    }

    /// Selects `region` of the active document (a symbol).
    pub fn select_region(&mut self, region: std::ops::Range<usize>) {
        self.doc
            .view_mut()
            .set_selection(hl_selection::Selection::from_regions([Region::new(
                region.start,
                region.end,
            )]));
    }

    fn handle_request(&mut self, r: Request) {
        match r {
            Request::Save => {
                self.save();
            }
            Request::SaveAll => self.save_all(),
            Request::SaveAs => {
                self.save_as_prompt();
            }
            Request::Close => self.close_active(),
            Request::CloseWindow => {
                if self.confirm_close_window() {
                    self.exit = true;
                }
            }
            Request::Exit => {
                if self.confirm_quit() {
                    self.exit = true;
                    self.quit_all = true;
                }
            }
            Request::NewWindow => self.app_requests.push(AppRequest::NewWindow),
            Request::SetLayout(args) => match Layout::from_json(&args) {
                Ok(l) => self.set_layout(l),
                Err(e) => {
                    eprintln!("hyperlime: set_layout: {e}");
                    self.messages.push(format!("set_layout: {e}"));
                }
            },
            Request::FocusGroup(n) => {
                self.focus_group(n);
            }
            Request::FocusNeighbouringGroup(forward) => self.focus_neighbouring_group(forward),
            Request::MoveToGroup { group, id, index } => match id {
                Some(id) => {
                    self.move_tab_to_group(id, group, index);
                }
                None => {
                    self.move_to_group(group);
                }
            },
            Request::ReopenLastFile => {
                // Skip files that are gone or already open again.
                while let Some(p) = self.closed_files.pop() {
                    if let Some(id) = self.doc_for_path(&p) {
                        self.activate(id);
                        break;
                    }
                    if p.is_file() {
                        self.open_path(&p);
                        break;
                    }
                }
            }
            Request::NewFile => {
                let doc = Document::untitled(self.syntaxes.clone(), self.doc.scheme().clone());
                // Always a new tab: replacing a pristine untitled tab with
                // another one would look like nothing happened.
                self.install_with(doc, false, false);
            }
            Request::PromptOpen => {
                if self.interactive
                    && let Some(ps) = rfd::FileDialog::new().pick_files()
                {
                    for p in ps {
                        self.open_path_or_project(&p);
                    }
                }
            }
            Request::PromptAddFolder => self.prompt_add_folder(),
            Request::Project(name, args) => self.project_command(&name, &args),
            Request::OpenFile { file, transient } => {
                let p = self.expand(&file);
                if transient {
                    self.open_transient(&p);
                } else {
                    self.open_path(&p);
                }
            }
            Request::CloseTab(id) => {
                self.close_tab(id);
            }
            Request::SelectTab(id) => {
                self.activate(id);
            }
            Request::MoveTab { id, index } => {
                self.window.move_sheet(id, index);
            }
            Request::NextView => self.step_tab(true),
            Request::PrevView => self.step_tab(false),
            Request::SelectByIndex(i) => {
                if let Some(id) = self.window.at(i) {
                    self.activate(id);
                }
            }
            Request::Find(name, args) => self.find_command(&name, &args),
            Request::FindInFiles(args) => self.start_find_in_files(&args),
            Request::Shell(name, args) => self.shell_requests.push((name, args)),
            Request::Build(args) => self.build_command(&args),
            Request::CancelBuild => self.cancel_build(),
            Request::BuildErrors(shown) => self.set_build_errors_shown(shown),
            Request::NextResult(forward) => self.step_result(forward),
            Request::SetBuildSystem(args) => self.set_build_system(&args),
            Request::Language(name, args) => self.language_request(&name, &args),
            Request::RunMacroFile(f) => {
                if let Err(e) = self.run_macro_file(&f) {
                    eprintln!("hyperlime: run_macro_file {f}: {e}");
                    self.messages.push(format!("Macro {f}: {e}"));
                }
            }
            Request::ToggleRecordMacro => {
                let on = self.reg.toggle_record_macro();
                app_event::log(if on {
                    "macro recording started"
                } else {
                    "macro recording stopped"
                });
            }
            Request::RunMacro => {
                let mut ctx = Ctx {
                    app: &mut (),
                    window: &mut self.win,
                    view: Some(&mut self.doc),
                    window_id: 1,
                    view_id: Some(self.active_id),
                };
                if let Err(e) = self.reg.run_recorded_macro(&mut ctx) {
                    eprintln!("hyperlime: run_macro: {e}");
                }
            }
            Request::SaveMacro(name) => self.save_macro(name),
            Request::EditSettings {
                base_file,
                user_file,
                default,
            } => self.app_requests.push(AppRequest::EditSettings {
                base_file,
                user_file,
                default,
            }),
            Request::Ext(name, args) => self.ext_command(&name, &args),
        }
    }

    fn expand(&self, file: &str) -> PathBuf {
        PathBuf::from(file.replace("${packages}", &self.dirs.packages().to_string_lossy()))
    }

    /// Plays a macro file. `res://Packages/X/f.sublime-macro` and
    /// `Packages/X/f.sublime-macro` resolve in the package overlay; anything
    /// else is a filesystem path.
    pub fn run_macro_file(&mut self, file: &str) -> Result<usize, String> {
        let res = file.strip_prefix("res://").unwrap_or(file);
        let text = if res.starts_with("Packages/") {
            self.packages
                .load_resource(res)
                .map_err(|e| e.to_string())?
        } else {
            std::fs::read_to_string(res).map_err(|e| e.to_string())?
        };
        let m = Macro::parse(&text).map_err(|e| e.to_string())?;
        let mut ctx = Ctx {
            app: &mut (),
            window: &mut self.win,
            view: Some(&mut self.doc),
            window_id: 1,
            view_id: Some(self.active_id),
        };
        self.reg.run_macro(&mut ctx, &m).map_err(|e| e.to_string())
    }

    fn save_macro(&mut self, name: Option<String>) {
        let Some(json) = self.reg.save_macro_json() else {
            app_event::log("save_macro: no macro recorded");
            return;
        };
        let user = self.dirs.user();
        let path = match name {
            Some(n) => {
                let p = PathBuf::from(&n);
                let p = if p.is_absolute() { p } else { user.join(p) };
                if p.extension().is_some_and(|e| e == "sublime-macro") {
                    p
                } else {
                    p.with_extension("sublime-macro")
                }
            }
            None if self.interactive => {
                match rfd::FileDialog::new()
                    .set_directory(&user)
                    .set_file_name("Macro.sublime-macro")
                    .save_file()
                {
                    Some(p) => p,
                    None => return,
                }
            }
            None => user.join("Macro.sublime-macro"),
        };
        match crate::document::atomic_write(&path, json.as_bytes()) {
            Ok(()) => app_event::log(&format!("macro saved to {}", path.display())),
            Err(e) => eprintln!("hyperlime: save_macro {}: {e}", path.display()),
        }
    }

    /// Preferences / Key Bindings: the package defaults, read-only, in the
    /// left column and the user's file in the right one (as in Sublime).
    /// With only `base_file`, the user's file of the same name opens alone
    /// (LSP settings); with only `user_file`, that file alone; with
    /// neither, the user's Preferences beside Hyperlime's defaults.
    /// `default` is the snippet a missing user file starts with.
    /// `${packages}` and `${platform}` are expanded.
    pub fn edit_settings_here(
        &mut self,
        base_file: Option<String>,
        user_file: Option<String>,
        default: Option<String>,
    ) {
        let packages = self.dirs.packages();
        let platform = if cfg!(target_os = "macos") {
            "OSX"
        } else if cfg!(windows) {
            "Windows"
        } else {
            "Linux"
        };
        let expand = |f: &str| {
            PathBuf::from(
                f.replace("${packages}", &packages.to_string_lossy())
                    .replace("${platform}", platform),
            )
        };
        let (base, path) = match (base_file, user_file) {
            (Some(b), Some(u)) => (Some(expand(&b)), expand(&u)),
            (Some(b), None) => {
                let b = expand(&b);
                let name = b.file_name().map(|n| n.to_owned()).unwrap_or_default();
                (None, packages.join("User").join(name))
            }
            (None, Some(u)) => (None, expand(&u)),
            (None, None) => (
                Some(
                    packages
                        .join("Default")
                        .join("Preferences.sublime-settings"),
                ),
                self.dirs.user_preferences(),
            ),
        };
        // A new window starts with an empty untitled tab; it must not stay.
        let blank =
            (self.window.sheets().len() == 1 && self.doc.is_pristine()).then_some(self.active_id);
        if let Some(base) = base
            && self.show_defaults(&base)
        {
            // The user's file goes in the right column.
            self.window.focus_group(1);
        }
        let missing = !path.exists();
        self.open_path(&path);
        if let Some(b) = blank
            && b != self.active_id
            && self.window.contains(b)
            && self.doc_ref(b).is_some_and(|d| d.is_pristine())
        {
            self.remove_tab(b);
        }
        if missing && self.doc.path() == Some(path.as_path()) {
            let contents = default.unwrap_or_else(|| {
                "// Hyperlime user preferences. Keys here override Packages/Default/Preferences.sublime-settings.\n{\n\t$0\n}\n".to_string()
            });
            let _ = self
                .doc
                .run_command("insert_snippet", &json!({ "contents": contents }));
        }
    }

    /// Shows the package file `base` (a path under `Packages/`) read-only
    /// in the first group of a two-column layout, titled "file — Package".
    /// False (and a message) if it cannot be read.
    fn show_defaults(&mut self, base: &Path) -> bool {
        let Ok(rel) = base.strip_prefix(self.dirs.packages()) else {
            self.messages
                .push(format!("{} is not inside Packages", base.display()));
            return false;
        };
        let rel = rel.to_string_lossy().replace('\\', "/");
        let text = match self.packages.load_resource(&format!("Packages/{rel}")) {
            Ok(t) => t,
            Err(e) => {
                self.messages.push(format!("{rel}: {e}"));
                return false;
            }
        };
        let package = rel.split('/').next().unwrap_or_default();
        let file = rel.rsplit('/').next().unwrap_or_default();
        let name = format!("{file} \u{2014} {package}");
        if self.window.groups.len() < 2 {
            let two = json!({"cols": [0.0, 0.5, 1.0], "rows": [0.0, 1.0], "cells": [[0, 0, 1, 1], [1, 0, 2, 1]]});
            if let Ok(l) = Layout::from_json(&two) {
                self.set_layout(l);
            }
        }
        let shown = self.window.all_docs().into_iter().find(|&id| {
            self.doc_ref(id)
                .is_some_and(|d| d.is_scratch() && d.name() == name)
        });
        match shown {
            Some(id) => {
                self.activate(id);
            }
            None => {
                let mut doc = self.new_scratch_doc(&name, &text);
                if let Some(syn) = self.syntaxes.by_name("JSON") {
                    doc.set_syntax_id(syn);
                }
                doc.set_read_only(true);
                self.window.focus_group(0);
                self.install_with(doc, false, false);
            }
        }
        true
    }

    // ---- documents --------------------------------------------------------

    fn doc_ref(&self, id: DocId) -> Option<&Document> {
        if id == self.active_id {
            Some(&self.doc)
        } else {
            self.parked.get(&id).map(|p| &p.doc)
        }
    }

    fn doc_mut(&mut self, id: DocId) -> Option<&mut Document> {
        if id == self.active_id {
            Some(&mut self.doc)
        } else {
            self.parked.get_mut(&id).map(|p| &mut p.doc)
        }
    }

    /// The document with `id`.
    pub fn document(&self, id: DocId) -> Option<&Document> {
        self.doc_ref(id)
    }

    /// The document with `id`, mutably (plugin edits). Call
    /// [`after_external_edits`](Self::after_external_edits) when done.
    pub fn document_mut(&mut self, id: DocId) -> Option<&mut Document> {
        self.doc_mut(id)
    }

    /// Brings derived state up to date after documents were changed from
    /// outside the command path (plugins): highlighting, popups, settings.
    pub fn after_external_edits(&mut self) {
        self.sync_clones();
        self.doc.sync_highlighter();
        for p in self.parked.values_mut() {
            p.doc.sync_highlighter();
        }
        self.refresh_transient();
        self.sync_settings();
    }

    /// Installs the running plugin host: keymap context answers plus the
    /// command hooks (`on_text_command` / `on_window_command` /
    /// `on_post_*_command`), `on_pre_save` and palette/menu queries.
    pub fn set_plugin_host(&mut self, host: crate::plugins::HostRef) {
        self.context_hook = Some(crate::plugins::context_hook(&host));
        self.plugins = Some(host);
    }

    /// The running plugin host, if any (for shell-detected events like
    /// `on_hover`).
    pub fn plugin_host(&self) -> Option<&crate::plugins::HostRef> {
        self.plugins.as_ref()
    }

    /// True if the editor itself has a command `name`.
    pub fn is_native_command(&self, name: &str) -> bool {
        self.reg.contains(name)
    }

    /// The scope a command resolves to, as the hook kind (`"text"` /
    /// `"window"`); `None` for application commands and unknown (plugin)
    /// commands, which are hooked where they run.
    fn hook_kind(&self, name: &str) -> Option<&'static str> {
        match self.reg.scope_of(name, true) {
            Some(hl_commands::Scope::Text) => Some("text"),
            Some(hl_commands::Scope::Window) => Some("window"),
            _ => None,
        }
    }

    /// Asks the plugins' `on_text_command` / `on_window_command` listeners
    /// about a command about to run natively on document `target`.
    fn before_command_hook(
        &mut self,
        kind: &str,
        name: &str,
        args: &Value,
        target: DocId,
    ) -> crate::plugins::CommandRewrite {
        use crate::plugins::{CommandRewrite, SessionWs};
        let Some(host) = self.plugins.clone() else {
            return CommandRewrite::Unchanged;
        };
        let Ok(mut h) = host.try_borrow_mut() else {
            // The host is busy (a plugin call is running this command).
            return CommandRewrite::Unchanged;
        };
        let key = self.key;
        let mut ws = SessionWs(self);
        h.before_command(&mut ws, kind, key, Some(target), name, args)
    }

    /// Tells the plugins a command ran on document `target`
    /// (`on_post_text_command` / `on_post_window_command`).
    fn post_command_hook(&mut self, kind: &str, name: &str, args: &Value, target: DocId) {
        let Some(host) = self.plugins.clone() else {
            return;
        };
        let Ok(mut h) = host.try_borrow_mut() else {
            return;
        };
        h.post_command(kind, self.key, Some(target), name, args);
    }

    /// Before document `id` is written: the on-save settings
    /// (`trim_trailing_white_space_on_save`, `ensure_newline_at_eof_on_save`)
    /// and then `on_pre_save`, where plugins may edit the buffer (format on
    /// save); the edits are saved.
    fn pre_save_hook(&mut self, id: DocId) {
        if let Some(doc) = self.document_mut(id) {
            doc.apply_save_settings();
        }
        let Some(host) = self.plugins.clone() else {
            return;
        };
        let Ok(mut h) = host.try_borrow_mut() else {
            return;
        };
        let key = self.key;
        if let Some(doc) = self.document_mut(id) {
            h.pre_save_doc(key, id, doc);
        }
    }

    /// State of a command the registry doesn't know (a plugin command), as
    /// the host answers `command.query`; `cache` is per palette open / menu
    /// resolve. `None` when the host can't answer (down, slow, not a
    /// plugin command).
    fn plugin_command_state(
        &mut self,
        cache: &mut HashMap<(String, Value), Option<hl_commands::CommandState>>,
        name: &str,
        args: &Value,
    ) -> Option<hl_commands::CommandState> {
        use hl_commands::{CommandState, Scope};
        let key = (name.to_owned(), args.clone());
        if let Some(v) = cache.get(&key) {
            return v.clone();
        }
        let st = (|| {
            let host = self.plugins.clone()?;
            let mut h = host.try_borrow_mut().ok()?;
            let kind = h.commands().kind_of(name)?.to_owned();
            let view = crate::plugins::view_id(self.key, self.active_id);
            let what = json!(["is_enabled", "is_visible", "is_checked", "description"]);
            let r = h.query_command_session(self, view, &kind, name, args, &what)?;
            let get = |w: &str| r.get(w).cloned();
            Some(CommandState {
                scope: match kind.as_str() {
                    "text" => Scope::Text,
                    "window" => Scope::Window,
                    _ => Scope::Application,
                },
                enabled: get("is_enabled").and_then(|v| v.as_bool()).unwrap_or(false),
                visible: get("is_visible").and_then(|v| v.as_bool()).unwrap_or(true),
                checked: get("is_checked").and_then(|v| v.as_bool()).unwrap_or(false),
                description: get("description").and_then(|v| v.as_str().map(str::to_owned)),
            })
        })();
        cache.insert(key, st.clone());
        st
    }

    /// If `name` is a plugin command whose `input(args)` returns a handler,
    /// its kind and the handler descriptor (`command.query` `what: "input"`;
    /// see [`crate::plugins::InputHandlerInfo`]). `None` when the host can't
    /// answer (down, slow, not a plugin command, no handler). Used by the
    /// command palette before running an entry.
    pub fn plugin_input_handler(
        &self,
        name: &str,
        args: &Value,
    ) -> Option<(String, crate::plugins::InputHandlerInfo)> {
        let host = self.plugins.as_ref()?;
        let mut h = host.try_borrow_mut().ok()?;
        let kind = h.commands().kind_of(name)?.to_owned();
        let view = crate::plugins::view_id(self.key, self.active_id);
        let info = h.query_input_doc(&self.doc, view, &kind, self.key, name, args)?;
        Some((kind, info))
    }

    /// The settings store (plugins' `load_settings`).
    /// `update_check` and `update_check_url` (see [`crate::update`]).
    pub fn update_settings(&self) -> (bool, String) {
        let vs = self.store.view_settings(None);
        let url = vs.get_str("update_check_url", crate::update::DEFAULT_URL);
        let url = if url.trim().is_empty() {
            crate::update::DEFAULT_URL.to_owned()
        } else {
            url
        };
        (vs.get_bool("update_check", true), url)
    }

    pub fn settings_store(&self) -> &SettingsStore {
        &self.store
    }

    /// The current `color_scheme` setting (what `sublime.ui_info` reports).
    pub fn scheme_name(&self) -> &str {
        &self.scheme_name
    }

    /// The current `theme` setting (what `sublime.ui_info` reports).
    pub fn theme_name(&self) -> &str {
        &self.theme_name
    }

    /// Shows `m` in the status bar.
    pub fn push_message(&mut self, m: String) {
        self.messages.push(m);
    }

    /// Process-unique id of this window (stable for its lifetime).
    pub fn key(&self) -> u64 {
        self.key
    }

    /// Commands that had no native handler since the last call, with the
    /// document they were run on.
    pub fn take_unknown_commands(&mut self) -> Vec<(String, Value, DocId)> {
        std::mem::take(&mut self.unknown)
    }

    /// The window's own settings (`sublime.Window.settings()`).
    pub fn window_settings(&self) -> &serde_json::Map<String, Value> {
        &self.window_settings
    }

    /// `Window.template_settings()`.
    pub fn window_template_settings_mut(&mut self) -> &mut serde_json::Map<String, Value> {
        &mut self.window_template_settings
    }

    /// Mutable [`window_settings`](Self::window_settings).
    pub fn window_settings_mut(&mut self) -> &mut serde_json::Map<String, Value> {
        &mut self.window_settings
    }

    /// Whether commands without a native handler are waiting for plugins.
    pub fn has_unknown_commands(&self) -> bool {
        !self.unknown.is_empty()
    }

    /// Ids of every open document, in tab order.
    pub fn doc_ids(&self) -> Vec<DocId> {
        self.window.all_docs()
    }

    /// The tabs of the active group, for the tab bar.
    #[cfg(test)]
    pub fn sheet_infos(&self) -> Vec<SheetInfo> {
        self.group_sheet_infos(self.window.active_group)
    }

    /// The tabs of group `g`, for its tab bar.
    pub fn group_sheet_infos(&self, g: usize) -> Vec<SheetInfo> {
        let Some(group) = self.window.groups.get(g) else {
            return Vec::new();
        };
        group
            .sheets
            .iter()
            .filter_map(|&id| {
                let d = self.doc_ref(id)?;
                Some(SheetInfo {
                    id,
                    title: d.name(),
                    path: d.path().map(Path::to_path_buf),
                    dirty: d.view().is_dirty(),
                    transient: self.window.transient == Some(id),
                    selected: group.active == Some(id),
                    also_selected: group.active != Some(id) && group.also.contains(&id),
                })
            })
            .collect()
    }

    /// Every tab of every group (the sidebar's OPEN FILES).
    pub fn all_sheet_infos(&self) -> Vec<SheetInfo> {
        (0..self.window.groups.len())
            .flat_map(|g| self.group_sheet_infos(g))
            .collect()
    }

    // ---- editor groups ------------------------------------------------------

    /// Arranges the editor groups as `layout`. Tabs of groups that go away
    /// move to the last remaining group; the focused document stays focused.
    pub fn set_layout(&mut self, layout: Layout) {
        let prev = self.active_id;
        self.window.set_layout(layout);
        if self.window.contains(prev) {
            self.window.focus(prev);
        }
        self.close_popup();
    }

    /// Gives keyboard focus to group `n`. An empty group gets a fresh
    /// untitled tab (the focused group always shows a document). False if
    /// there is no such group.
    pub fn focus_group(&mut self, n: usize) -> bool {
        let Some(active) = self.window.groups.get(n).map(|g| g.active) else {
            return false;
        };
        match active {
            Some(id) => {
                self.activate(id);
            }
            None => {
                self.window.focus_group(n);
                let doc = Document::untitled(self.syntaxes.clone(), self.doc.scheme().clone());
                self.install(doc, false);
            }
        }
        true
    }

    fn focus_neighbouring_group(&mut self, forward: bool) {
        let n = self.window.groups.len();
        let cur = self.window.active_group;
        let next = if forward {
            (cur + 1) % n
        } else {
            (cur + n - 1) % n
        };
        self.focus_group(next);
    }

    /// Moves the active tab to group `n` and focuses it there.
    pub fn move_to_group(&mut self, n: usize) -> bool {
        let moved = self.window.move_to_group(self.active_id, n);
        if moved {
            self.close_popup();
        }
        moved
    }

    /// Moves tab `id` to group `n` at `index` (right of the group's selected
    /// tab if `None`), selects it there and focuses the group.
    pub fn move_tab_to_group(&mut self, id: DocId, n: usize, index: Option<usize>) -> bool {
        if !self.window.move_sheet_to_group(id, n, index) {
            return false;
        }
        self.activate(id);
        self.close_popup();
        true
    }

    /// The selected document of group `g`.
    pub fn group_active(&self, g: usize) -> Option<DocId> {
        self.window.groups.get(g)?.active
    }

    /// The selected document of group `g`, as a reference.
    pub fn group_doc(&self, g: usize) -> Option<&Document> {
        self.doc_ref(self.group_active(g)?)
    }

    /// Builds the frame of the (not focused) group `g`'s selected document
    /// at `size_px`, with its own scroll position. `None` if the group is
    /// empty or is the focused one (the shell lays that out itself).
    pub fn layout_group(
        &mut self,
        g: usize,
        size_px: (u32, u32),
        scale: f32,
        metrics: &mut dyn crate::frame::Metrics,
    ) -> Option<hl_render::TextViewFrame> {
        let id = self.group_active(g)?;
        if id == self.active_id {
            return None;
        }
        let font = self.font.clone();
        let minimap = self.window.minimap;
        let p = self.parked.get_mut(&id)?;
        p.doc.set_minimap_override(minimap);
        let colors = p.doc.colors();
        Some(p.doc.layout(
            size_px,
            scale,
            &font,
            &colors,
            &mut p.scroll,
            false,
            metrics,
        ))
    }

    /// Scrolls the selected document of group `g` by `(dx, dy)` pixels.
    pub fn scroll_group(&mut self, g: usize, dx: f32, dy: f32) {
        let Some(id) = self.group_active(g) else {
            return;
        };
        if id == self.active_id {
            self.scroll.0 -= dx;
            self.scroll.1 -= dy;
        } else if let Some(p) = self.parked.get_mut(&id) {
            p.scroll.0 -= dx;
            p.scroll.1 -= dy;
        }
    }

    /// Picks up new highlight spans of every open document. True if any
    /// arrived.
    pub fn poll_all_highlights(&mut self) -> bool {
        let mut any = self.doc.poll_highlights();
        for p in self.parked.values_mut() {
            any |= p.doc.poll_highlights();
        }
        any
    }

    /// Waits until the highlighter delivered the visible lines of group
    /// `g`'s selected document (snapshots). True if new spans arrived.
    pub fn wait_group_highlighted(&mut self, g: usize) -> bool {
        match self.group_active(g) {
            Some(id) if id == self.active_id => self.doc.wait_highlighted(),
            Some(id) => self
                .parked
                .get_mut(&id)
                .is_some_and(|p| p.doc.wait_highlighted()),
            None => false,
        }
    }

    /// Moves tab `id` into another window's session `dest`, into its group
    /// `group` (the focused one if `None` or out of range) at tab position
    /// `index` (right of the group's selected tab if `None`), and selects it
    /// there. No save prompt: the whole [`Document`] travels, so unsaved
    /// text, selections, folds, undo history, syntax and the scroll position
    /// are kept (the view settings are re-read from `dest`; the tab becomes
    /// a permanent one). A pristine untitled tab that is `dest`'s only tab
    /// is replaced.
    ///
    /// If `dest` already shows the same file the existing tab is selected
    /// instead: a clean dragged copy is dropped ([`MoveOutcome::Merged`]); a
    /// dirty one stays here untouched and `dest` reports it
    /// ([`MoveOutcome::KeptBoth`]), so no edits are ever lost. `None` if
    /// `id` is not open here.
    pub fn move_doc_to_group(
        &mut self,
        id: DocId,
        dest: &mut Session,
        group: Option<usize>,
        index: Option<usize>,
    ) -> Option<MoveOutcome> {
        if !self.window.contains(id) {
            return None;
        }
        let existing = self
            .doc_ref(id)
            .and_then(Document::path)
            .and_then(|p| dest.doc_for_path(p));
        if let Some(existing) = existing {
            dest.activate(existing);
            let dirty = self.doc_ref(id).is_some_and(|d| d.view().is_dirty());
            if dirty {
                let name = dest.doc.name().to_string();
                dest.messages
                    .push(format!("{name} is already open here; kept both copies"));
                return Some(MoveOutcome::KeptBoth);
            }
            self.remove_tab(id);
            return Some(MoveOutcome::Merged);
        }
        let parked = self.remove_tab_parked(id)?;
        let new_id = dest.adopt_tab(parked, group, index);
        Some(MoveOutcome::Moved(new_id))
    }

    /// Adds a document that came from another window as a permanent tab
    /// (see [`move_doc_to_group`](Self::move_doc_to_group)).
    fn adopt_tab(&mut self, parked: Parked, group: Option<usize>, index: Option<usize>) -> DocId {
        let Parked { mut doc, scroll } = parked;
        let id = self.window.alloc_id();
        let vs = self.store.view_settings(Some(doc.syntax_name()));
        doc.attach_settings(vs);
        doc.attach_library(self.library.clone());
        if let Some(w) = self.wake.clone() {
            doc.set_highlight_wake(move || w());
        }
        self.parked.insert(id, Parked { doc, scroll });
        let pristine = self.window.sheets().len() == 1
            && self.window.groups.len() == 1
            && self.window.active() == Some(self.active_id)
            && self.doc.is_pristine();
        let replaced = if pristine {
            let old = self.active_id;
            self.window.replace_sheet(old, id, false);
            Some(old)
        } else {
            self.window.add_sheet_to(id, group, index);
            None
        };
        self.activate(id);
        if let Some(old) = replaced {
            self.drop_doc(old);
        }
        self.close_popup();
        self.sync_settings();
        id
    }

    /// Paths of every open file.
    pub fn open_paths(&self) -> Vec<PathBuf> {
        self.window
            .all_docs()
            .into_iter()
            .filter_map(|id| self.doc_ref(id)?.path().map(Path::to_path_buf))
            .collect()
    }

    /// The tab that shows `path`, if it is open.
    pub fn doc_for_path(&self, path: &Path) -> Option<DocId> {
        let want = canon(path);
        self.window.all_docs().into_iter().find(|&id| {
            self.doc_ref(id)
                .and_then(Document::path)
                .is_some_and(|p| canon(p) == want)
        })
    }

    /// Adds `doc` as a new tab and activates it. A pristine untitled tab is
    /// replaced; a transient document replaces the current preview tab.
    fn install(&mut self, doc: Document, transient: bool) -> DocId {
        self.install_with(doc, transient, true)
    }

    /// [`install`](Self::install), choosing whether a pristine untitled tab
    /// may be replaced (opening a file: yes; `new_file`: no).
    fn install_with(
        &mut self,
        mut doc: Document,
        transient: bool,
        replace_pristine: bool,
    ) -> DocId {
        let id = self.window.alloc_id();
        let vs = self.store.view_settings(Some(doc.syntax_name()));
        doc.attach_settings(vs);
        doc.attach_library(self.library.clone());
        if let Some(w) = self.wake.clone() {
            doc.set_highlight_wake(move || w());
        }
        self.parked.insert(
            id,
            Parked {
                doc,
                scroll: (0.0, 0.0),
            },
        );
        let pristine = replace_pristine
            && self.window.sheets().len() == 1
            && self.window.active() == Some(self.active_id)
            && self.doc.is_pristine();
        let old_transient = self
            .window
            .transient
            .filter(|&t| self.window.contains(t) && t != id);
        let replaced = if pristine {
            let old = self.active_id;
            self.window.replace_sheet(old, id, transient);
            Some(old)
        } else if let (true, Some(t)) = (transient, old_transient) {
            self.window.replace_sheet(t, id, true);
            Some(t)
        } else {
            self.window.add_sheet(id, transient);
            None
        };
        self.activate(id);
        if let Some(old) = replaced {
            self.drop_doc(old);
        }
        self.restore_breakpoints(id);
        self.sync_settings();
        id
    }

    fn drop_doc(&mut self, id: DocId) {
        if id != self.active_id {
            self.parked.remove(&id);
        }
        self.reg.forget_view(id);
    }

    /// A fresh scratch document named `name` with the session's syntaxes
    /// and colour scheme (plugins' output panels).
    pub fn new_scratch_doc(&self, name: &str, text: &str) -> Document {
        Document::scratch(self.syntaxes.clone(), self.doc.scheme().clone(), name, text)
    }

    /// `window.new_html_sheet`: a new tab in `group` (`None` = the active
    /// group) showing the minihtml `contents`. Returns its id. The tab is
    /// selected unless `transient` replaces nothing; HTML sheets are never
    /// restored by hot exit.
    pub fn new_html_sheet(
        &mut self,
        name: &str,
        contents: &str,
        group: Option<usize>,
        transient: bool,
    ) -> DocId {
        let doc = Document::html_sheet(
            self.syntaxes.clone(),
            self.doc.scheme().clone(),
            name,
            contents,
        );
        if let Some(g) = group.filter(|&g| g < self.window.groups.len()) {
            self.window.active_group = g;
        }
        self.install_with(doc, transient, false)
    }

    /// Whether `id` is an HTML sheet rather than a text document.
    pub fn is_html_sheet(&self, id: DocId) -> bool {
        self.doc_ref(id).is_some_and(Document::is_html_sheet)
    }

    /// Whether `id` is an image sheet (an image file opened in a tab).
    pub fn is_image_sheet(&self, id: DocId) -> bool {
        self.doc_ref(id).is_some_and(Document::is_image_sheet)
    }

    /// Whether `id` is a text sheet, i.e. a view for plugins (neither an
    /// HTML nor an image sheet).
    pub fn is_text_sheet(&self, id: DocId) -> bool {
        self.doc_ref(id)
            .is_some_and(|d| !d.is_html_sheet() && !d.is_image_sheet())
    }

    /// The selected tabs of group `g`, in tab order (the active one plus
    /// any multi-selected ones).
    pub fn selected_sheets_in_group(&self, g: usize) -> Vec<DocId> {
        self.window
            .groups
            .get(g)
            .map_or_else(Vec::new, |gr| gr.selected())
    }

    /// Primary+click on tab `id`: adds it to (or removes it from) its
    /// group's selection; see [`Window::toggle_selected`].
    pub fn toggle_sheet_selected(&mut self, id: DocId) {
        let Some(g) = self.window.group_of(id) else {
            return;
        };
        let Some(active) = self.window.toggle_selected(id) else {
            return;
        };
        let also = std::mem::take(&mut self.window.groups[g].also);
        // `activate` selects the tab the plain way (clearing the others),
        // so the multi-selection is put back afterwards.
        self.activate(active);
        self.window.groups[g].also = also;
    }

    /// `Window.select_sheets`: see [`Window::select_sheets`].
    pub fn select_sheets(&mut self, ids: &[DocId]) {
        let Some(last) = self.window.select_sheets(ids) else {
            return;
        };
        let Some(g) = self.window.group_of(last) else {
            return;
        };
        let also = std::mem::take(&mut self.window.groups[g].also);
        self.activate(last);
        self.window.groups[g].also = also;
    }

    /// `Window.promote_sheet`: a transient (preview) tab becomes permanent.
    pub fn promote_sheet(&mut self, id: DocId) {
        self.window.make_permanent(id);
    }

    /// Adds `doc` as a *hidden* document: reachable by view id (plugins' output
    /// panels) but with no tab, so it never shows in `window.views()` or the
    /// tab bar. Returns its id.
    pub fn add_hidden_doc(&mut self, mut doc: Document) -> DocId {
        let id = self.window.alloc_id();
        let vs = self.store.view_settings(Some(doc.syntax_name()));
        doc.attach_settings(vs);
        doc.attach_library(self.library.clone());
        if let Some(w) = self.wake.clone() {
            doc.set_highlight_wake(move || w());
        }
        self.parked.insert(
            id,
            Parked {
                doc,
                scroll: (0.0, 0.0),
            },
        );
        id
    }

    /// Removes the hidden document `id` (see [`add_hidden_doc`](Self::add_hidden_doc)).
    /// False if `id` is a tab or unknown.
    pub fn remove_hidden_doc(&mut self, id: DocId) -> bool {
        if self.window.contains(id) || id == self.active_id {
            return false;
        }
        let removed = self.parked.remove(&id).is_some();
        if removed {
            self.reg.forget_view(id);
        }
        removed
    }

    /// Makes `id` the active document. False if it is not open.
    pub fn activate(&mut self, id: DocId) -> bool {
        if !self.window.contains(id) {
            return false;
        }
        if id != self.active_id {
            let Some(p) = self.parked.remove(&id) else {
                return false;
            };
            let old_doc = std::mem::replace(&mut self.doc, p.doc);
            let old_scroll = std::mem::replace(&mut self.scroll, p.scroll);
            self.parked.insert(
                self.active_id,
                Parked {
                    doc: old_doc,
                    scroll: old_scroll,
                },
            );
            self.active_id = id;
            self.history.switched();
            self.close_popup();
            self.doc.poll_highlights();
        }
        self.window.focus(id);
        self.history.activated(id);
        true
    }

    fn step_tab(&mut self, forward: bool) {
        if let Some(id) = self.window.neighbour(forward) {
            self.activate(id);
        }
    }

    /// A preview tab that was edited becomes a permanent tab.
    fn refresh_transient(&mut self) {
        if self.window.transient == Some(self.active_id) && self.doc.view().is_dirty() {
            self.window.make_permanent(self.active_id);
        }
    }

    /// Opens `path` in a tab (or selects its tab), reporting problems in a
    /// dialog (or on stderr when not interactive).
    pub fn open_path(&mut self, path: &Path) {
        if path.is_dir() {
            self.add_folder(path);
            return;
        }
        if let Err(e) = self.open_path_result(path, false) {
            self.report_error("Open failed", &format!("{}: {e}", path.display()));
        }
    }

    /// Opens `path` as the transient preview tab (a click in the sidebar).
    /// Files already open are just selected.
    pub fn open_transient(&mut self, path: &Path) {
        if let Err(e) = self.open_path_result(path, true) {
            self.report_error("Open failed", &format!("{}: {e}", path.display()));
        }
    }

    /// Opens `path` as a permanent tab (a double click on a preview makes it
    /// permanent).
    fn open_path_result(&mut self, path: &Path, transient: bool) -> Result<DocId, String> {
        if let Some(id) = self.doc_for_path(path) {
            self.activate(id);
            if !transient {
                self.window.make_permanent(id);
            }
            return Ok(id);
        }
        let doc = self.doc.open_like(path).map_err(|e| e.to_string())?;
        app_event::log(&format!("opened {}", path.display()));
        Ok(self.install(doc, transient))
    }

    /// The OS asked us to open `paths`: each opens in a tab (or selects its
    /// tab); folders go to the sidebar.
    pub fn open_files(&mut self, paths: &[PathBuf]) {
        app_event::log(&format!("open-files event: {paths:?}"));
        for p in paths {
            self.open_path_or_project(p);
        }
    }

    /// Adds an open folder to the sidebar.
    pub fn add_folder(&mut self, path: &Path) {
        self.window.add_folder(canon(path));
        self.window.sidebar_visible = true;
    }

    fn report_error(&mut self, title: &str, msg: &str) {
        if self.interactive {
            rfd::MessageDialog::new()
                .set_level(rfd::MessageLevel::Error)
                .set_title(title)
                .set_description(msg)
                .show();
        } else {
            eprintln!("hyperlime: {title}: {msg}");
        }
    }

    // ---- saving and closing ----------------------------------------------

    /// Saves to the document's path, asking for one if it has none.
    pub fn save(&mut self) -> bool {
        if self.doc.path().is_some() {
            self.pre_save_hook(self.active_id);
            return self.finish_save(|d| d.save());
        }
        self.save_as_prompt()
    }

    fn save_all(&mut self) {
        for id in self.window.all_docs() {
            let dirty = self
                .doc_mut(id)
                .is_some_and(|d| d.view().is_dirty() && d.path().is_some());
            if !dirty {
                continue;
            }
            self.pre_save_hook(id);
            let Some(d) = self.doc_mut(id) else { continue };
            let r = d.save();
            let name = d.name();
            let path = d.path().map(Path::to_path_buf);
            match r {
                Ok(()) => {
                    self.messages.push(format!("Saved {name}"));
                    self.mark_clones_saved(id);
                    self.index_saved(path);
                }
                Err(e) => self.report_error("Save failed", &e.to_string()),
            }
        }
    }

    fn save_as_prompt(&mut self) -> bool {
        if !self.interactive {
            return false;
        }
        let Some(p) = rfd::FileDialog::new()
            .set_file_name("untitled.txt")
            .save_file()
        else {
            return false;
        };
        self.pre_save_hook(self.active_id);
        self.finish_save(|d| d.save_as(&p))
    }

    fn finish_save(&mut self, f: impl FnOnce(&mut Document) -> std::io::Result<()>) -> bool {
        match f(&mut self.doc) {
            Ok(()) => {
                self.messages.push(format!("Saved {}", self.doc.name()));
                self.mark_clones_saved(self.active_id);
                let path = self.doc.path().map(Path::to_path_buf);
                self.index_saved(path);
                self.debug_saved(self.active_id);
                self.refresh_transient();
                self.window.make_permanent(self.active_id);
                true
            }
            Err(e) => {
                self.report_error("Save failed", &e.to_string());
                false
            }
        }
    }

    /// Closes the active tab. Closing the last tab leaves a fresh untitled
    /// one; closing that (empty) one closes the window.
    fn close_active(&mut self) {
        if self.window.all_docs().len() <= 1 && self.doc.is_pristine() {
            self.exit = true;
            return;
        }
        self.close_tab(self.active_id);
    }

    /// Closes tab `id`, asking about unsaved changes first. False if the
    /// user cancelled (or `id` is not open).
    pub fn close_tab(&mut self, id: DocId) -> bool {
        if !self.window.contains(id) || !self.confirm_close_doc(id) {
            return false;
        }
        if let Some(p) = self
            .doc_ref(id)
            .and_then(|d| d.path().map(Path::to_path_buf))
        {
            self.closed_files.retain(|c| *c != p);
            self.closed_files.push(p);
            if self.closed_files.len() > MAX_CLOSED_FILES {
                self.closed_files.remove(0);
            }
        }
        self.remove_tab(id);
        true
    }

    /// Takes tab `id` out of the window and returns its document. If it was
    /// the focused one the focus goes to the group's next tab, else to a
    /// neighbouring group that has tabs, else to a fresh untitled tab.
    fn remove_tab(&mut self, id: DocId) -> Option<Document> {
        self.remove_tab_parked(id).map(|p| p.doc)
    }

    /// [`remove_tab`](Self::remove_tab) that also hands back the scroll
    /// position.
    fn remove_tab_parked(&mut self, id: DocId) -> Option<Parked> {
        let gi = self.window.group_of(id)?;
        self.remember_breakpoints(id);
        self.history.closed(id);
        let was_active = id == self.active_id;
        let next = self.window.close(id);
        // A tab reached by following a definition goes back where it was
        // followed from, along with the rest of the trail.
        let origin = self
            .history
            .origin()
            .filter(|&d| was_active && self.window.contains(d));
        if let Some(from) = origin {
            let f = self.begin_follow();
            self.activate(from);
            self.end_follow(f);
        } else if was_active {
            match next {
                Some(n) => {
                    self.activate(n);
                }
                None => {
                    let groups = &self.window.groups;
                    let other = (0..gi)
                        .rev()
                        .find(|&g| groups[g].active.is_some())
                        .or_else(|| (gi + 1..groups.len()).find(|&g| groups[g].active.is_some()));
                    match other.and_then(|g| groups[g].active) {
                        Some(a) => {
                            self.activate(a);
                        }
                        None => {
                            let mut doc = Document::untitled(
                                self.syntaxes.clone(),
                                self.doc.scheme().clone(),
                            );
                            let vs = self.store.view_settings(Some(doc.syntax_name()));
                            doc.attach_settings(vs);
                            doc.attach_library(self.library.clone());
                            if let Some(w) = self.wake.clone() {
                                doc.set_highlight_wake(move || w());
                            }
                            let nid = self.window.alloc_id();
                            self.parked.insert(
                                nid,
                                Parked {
                                    doc,
                                    scroll: (0.0, 0.0),
                                },
                            );
                            self.window.add_sheet(nid, false);
                            self.activate(nid);
                        }
                    }
                }
            }
        }
        self.reg.forget_view(id);
        self.clones.forget(id);
        self.parked.remove(&id)
    }

    /// Adds a copied or cut text to the clipboard history (newest last,
    /// no duplicates, at most [`MAX_CLIP_HISTORY`]).
    fn remember_clip(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        self.clip_history.retain(|t| t != text);
        self.clip_history.push(text.to_owned());
        if self.clip_history.len() > MAX_CLIP_HISTORY {
            self.clip_history.remove(0);
        }
    }

    /// The clipboard history, newest first (`paste_from_history`).
    pub fn clipboard_history(&self) -> Vec<String> {
        self.clip_history.iter().rev().cloned().collect()
    }

    /// `paste_and_indent`: re-indents `text` (several lines) to the caret's
    /// line: the lines after the first lose their common indentation and get
    /// the caret line's instead; the first loses its own when the caret
    /// sits in the line's leading white space. Several carets paste as is.
    fn reindent_paste(&self, text: &str) -> String {
        let sel = self.doc.view().selection();
        if sel.len() != 1 || !text.contains('\n') {
            return text.to_owned();
        }
        let caret = sel.last().map_or(0, |r| r.begin());
        let buf = self.doc.view().buffer();
        let line = buf.substr(Region::new(buf.line_region(buf.line_of(caret)).a, caret));
        let at_indent = line.chars().all(|c| c == ' ' || c == '\t');
        let full = buf.substr(buf.line_region(buf.line_of(caret)));
        let base: String = full
            .chars()
            .take_while(|c| *c == ' ' || *c == '\t')
            .collect();
        reindent_lines(text, &base, at_indent)
    }

    /// True when it is fine to close document `id` (clean, saved, or
    /// discarded). Without dialogs (tests) unsaved changes are discarded.
    fn confirm_close_doc(&mut self, id: DocId) -> bool {
        // Another view still shows the text: nothing is lost.
        if self.has_other_view(id) {
            return true;
        }
        self.confirm_close_text(id)
    }

    fn confirm_close_text(&mut self, id: DocId) -> bool {
        let needs = self.doc_ref(id).is_some_and(Document::needs_save_prompt);
        if !needs || !self.interactive {
            return true;
        }
        self.activate(id);
        let r = rfd::MessageDialog::new()
            .set_level(rfd::MessageLevel::Warning)
            .set_title("Hyperlime")
            .set_description(format!("Save changes to {}?", self.doc.name()))
            .set_buttons(rfd::MessageButtons::YesNoCancelCustom(
                "Save".into(),
                "Don't Save".into(),
                "Cancel".into(),
            ))
            .show();
        match r {
            rfd::MessageDialogResult::Custom(s) if s == "Save" => self.save(),
            rfd::MessageDialogResult::Yes => self.save(),
            rfd::MessageDialogResult::Custom(s) if s == "Don't Save" => true,
            rfd::MessageDialogResult::No => true,
            _ => false,
        }
    }

    /// True when the whole window may close: every document is clean, saved
    /// or discarded.
    pub fn confirm_close(&mut self) -> bool {
        // A text shown in several tabs is asked about once, at its last tab.
        let all = self.window.all_docs();
        all.iter().enumerate().all(|(i, &id)| {
            let shown_later = all[i + 1..]
                .iter()
                .any(|o| self.clones.others(id).contains(o));
            shown_later || self.confirm_close_text(id)
        })
    }

    // ---- find and replace ------------------------------------------------

    /// The pattern, replacement and options of the last find.
    pub fn find_state(&self) -> &FindState {
        &self.find
    }

    /// Sets the pattern (find panel prefill, Cmd+E).
    pub fn set_find_pattern(&mut self, pattern: &str) {
        self.find.pattern = pattern.to_string();
        self.find_scope = None;
    }

    /// Sets the replacement text (Cmd+Shift+E).
    pub fn set_find_replacement(&mut self, replacement: &str) {
        self.find.replacement = replacement.to_string();
    }

    /// Declares whether the keyboard focus is inside the right panel (the
    /// `right_panel_focus` context key).
    pub fn set_right_panel_focus(&mut self, on: bool) {
        self.right_panel_focus = on;
    }

    /// Declares whether the keyboard focus is in a right panel chat input
    /// (the `side_panel_input` context key).
    pub fn set_side_panel_input_focus(&mut self, on: bool) {
        self.side_panel_input_focus = on;
    }

    /// Points the find commands at document `id` (the shown output panel
    /// while it has focus); `None` is the active document.
    pub fn set_find_target(&mut self, id: Option<DocId>) {
        self.find_target = id.filter(|&t| t != self.active_id && self.doc_ref(t).is_some());
        self.find_scope = None;
    }

    /// The find target's id, if any (the shown output panel).
    pub fn find_doc_id(&self) -> Option<DocId> {
        self.find_target
    }

    /// The document the find commands work on: the find target (a shown
    /// panel) if any, else the active document.
    pub fn find_doc_mut(&mut self) -> &mut Document {
        if let Some(id) = self.find_target
            && id != self.active_id
            && let Some(p) = self.parked.get_mut(&id)
        {
            return &mut p.doc;
        }
        &mut self.doc
    }

    /// The selected text of the find document (`slurp_find_string`).
    pub fn slurp_selection(&mut self) -> String {
        find_ops::slurp(self.find_doc_mut())
    }

    /// `find_under` / `find_under_prev` / `find_all_under`: finds the
    /// selected text (or the word at the caret, as a whole word) literally,
    /// keeping the find panel's case setting; the text becomes the find
    /// pattern.
    fn find_under(&mut self, name: &str) {
        let doc = self.find_doc_mut();
        let empty = doc.view().selection().last().is_none_or(|r| r.is_empty());
        let text = find_ops::slurp(doc);
        if text.is_empty() {
            return;
        }
        self.set_find_pattern(&text);
        let mut st = self.find.clone();
        st.opts.regex = false;
        st.opts.whole_word = empty;
        st.opts.in_selection = false;
        st.opts.wrap = true;
        let doc = self.find_doc_mut();
        let msg = match name {
            "find_all_under" => {
                let n = find_ops::find_all_matches(doc, &st, None);
                (n == 0).then(|| format!("Can't find \"{text}\""))
            }
            _ => find_ops::find_next(doc, &st, name == "find_under_prev", None)
                .is_none()
                .then(|| format!("Can't find \"{text}\"")),
        };
        if let Some(m) = msg {
            self.messages.push(m);
        }
    }

    fn find_command(&mut self, name: &str, args: &Value) {
        if matches!(name, "find_under" | "find_under_prev" | "find_all_under") {
            self.find_under(name);
            return;
        }
        let st = self.find.merged(args);
        if !st.opts.in_selection {
            self.find_scope = None;
        } else if self.find_scope.is_none() {
            let regs: Vec<Region> = self
                .find_doc_mut()
                .view()
                .selection()
                .iter()
                .filter(|r| !r.is_empty())
                .collect();
            self.find_scope = (!regs.is_empty()).then_some(regs);
        }
        self.find = st.clone();
        let scope = self.find_scope.clone();
        let within = scope.as_deref();
        let doc = self.find_doc_mut();
        let read_only = doc.is_read_only();
        let msg = match name {
            "find_next" | "find_prev" => {
                let found = find_ops::find_next(doc, &st, name == "find_prev", within);
                (found.is_none() && !st.pattern.is_empty())
                    .then(|| format!("Can't find \"{}\"", st.pattern))
            }
            "find_incremental" => {
                let origin = args.get("origin").and_then(Value::as_u64).map_or_else(
                    || doc.view().selection().last().map_or(0, |r| r.begin()),
                    |o| o as usize,
                );
                find_ops::find_from(doc, &st, origin);
                None
            }
            "find_all" => {
                let n = find_ops::find_all_matches(doc, &st, within);
                Some(match n {
                    0 => format!("Can't find \"{}\"", st.pattern),
                    1 => "1 match".to_string(),
                    n => format!("{n} matches"),
                })
            }
            "replace_next" if !read_only => match find_ops::replace_next(doc, &st) {
                None if !st.pattern.is_empty() => Some(format!("Can't find \"{}\"", st.pattern)),
                _ => None,
            },
            "replace_all" if !read_only => {
                let n = find_ops::replace_all_matches(doc, &st, within);
                Some(match n {
                    0 => format!("Can't find \"{}\"", st.pattern),
                    1 => "Replaced 1 occurrence".to_string(),
                    n => format!("Replaced {n} occurrences"),
                })
            }
            _ => None,
        };
        if let Some(m) = msg {
            self.messages.push(m);
        }
    }

    /// The sidebar / Goto Anything / find in files exclude settings.
    pub fn file_filter(&self) -> crate::files::FileFilter {
        crate::files::FileFilter::from_settings(&self.store.view_settings(None))
    }

    /// Starts a find in files (args: `pattern`, `where`, options). The
    /// result opens in a "Find Results" tab when
    /// [`poll_background`](Self::poll_background) sees it finished.
    pub fn start_find_in_files(&mut self, args: &Value) {
        let st = self.find.merged(args);
        self.find = st.clone();
        if st.pattern.is_empty() {
            return;
        }
        if args.get("replacement").is_some() {
            self.messages
                .push("Replace in files is not supported yet".into());
            return;
        }
        let where_text = args.get("where").and_then(Value::as_str).unwrap_or("");
        let mut filter = WhereFilter::parse(where_text);
        let open = self.open_paths();
        let mut roots: Vec<PathBuf> = Vec::new();
        for (sp, excluded) in &filter.specials {
            if *excluded {
                continue;
            }
            match sp {
                Special::OpenFiles => roots.extend(open.iter().cloned()),
                Special::OpenFolders | Special::ProjectFolders => {
                    roots.extend(self.window.folders.iter().cloned())
                }
                Special::Other(_) => {}
            }
        }
        if roots.is_empty() {
            roots = if self.window.folders.is_empty() {
                open
            } else {
                self.window.folders.clone()
            };
        }
        roots.dedup();
        // Global patterns plus each folder's own (the tokens apply to every
        // root, so one folder's patterns also skip matches in the others).
        let mut excludes: Vec<String> = self.file_filter().exclude_tokens();
        for r in &roots {
            for t in self.file_filter_for(r).exclude_tokens() {
                if !excludes.contains(&t) {
                    excludes.push(t);
                }
            }
        }
        filter.add_excludes(excludes.iter().map(String::as_str));
        let mut req = FilesRequest::new(&st.pattern, st.opts.clone(), roots);
        req.filter = filter;
        let (tx, rx) = mpsc::channel();
        let wake = self.wake.clone();
        let pattern = st.pattern.clone();
        let opts = st.opts.clone();
        let spawned = std::thread::Builder::new()
            .name("find-in-files".into())
            .spawn(move || {
                let out = search_files_collect(&req)
                    .map(|(results, sum)| {
                        format_find_results(&pattern, &opts, sum.files_searched, &results)
                    })
                    .map_err(|e| e.to_string());
                let _ = tx.send(out);
                if let Some(w) = wake {
                    w();
                }
            });
        match spawned {
            Ok(_) => {
                self.find_job = Some(FindJob { rx });
                self.messages
                    .push(format!("Searching for \"{}\"…", st.pattern));
            }
            Err(e) => self.messages.push(format!("Find in files failed: {e}")),
        }
    }

    /// Picks up finished background work (find in files). Returns true if a
    /// tab was opened.
    pub fn poll_background(&mut self) -> bool {
        let built = self.poll_build();
        let vcs = self.poll_vcs();
        let debugged = self.poll_debug();
        let errors = self.sync_result_phantoms();
        self.poll_find() || built || vcs || debugged || errors
    }

    fn poll_find(&mut self) -> bool {
        let Some(job) = &self.find_job else {
            return false;
        };
        let out = match job.rx.try_recv() {
            Ok(o) => o,
            Err(mpsc::TryRecvError::Empty) => return false,
            Err(mpsc::TryRecvError::Disconnected) => Err("search thread died".into()),
        };
        self.find_job = None;
        match out {
            Ok(text) => {
                let doc = Document::scratch(
                    self.syntaxes.clone(),
                    self.doc.scheme().clone(),
                    "Find Results",
                    &text,
                );
                self.install(doc, false);
                true
            }
            Err(e) => {
                self.messages.push(format!("Find in files: {e}"));
                false
            }
        }
    }

    /// True while a find in files runs.
    pub fn busy(&self) -> bool {
        self.find_job.is_some() || self.build.is_running()
    }

    // ---- status ----------------------------------------------------------

    /// What the status bar shows for the active document.
    pub fn status_info(&self) -> StatusInfo {
        let d = &self.doc;
        let view = d.view();
        let buf = view.buffer();
        let tab = view.settings().tab_size.max(1);
        let sel: Vec<_> = view.selection().iter().collect();
        let position = if sel.len() > 1 {
            format!("{} selection regions", sel.len())
        } else if let Some(r) = sel.first().filter(|r| !r.is_empty()) {
            let lines = buf.line_of(r.end()) - buf.line_of(r.begin()) + 1;
            if lines > 1 {
                format!("{lines} lines, {} characters selected", r.size())
            } else if r.size() == 1 {
                "1 character selected".to_string()
            } else {
                format!("{} characters selected", r.size())
            }
        } else {
            let caret = sel.first().map_or(0, |r| r.b);
            let (line, col) = buf.rowcol(caret);
            let start = buf.line_region(line).a;
            let mut visual = 0;
            for c in buf.substr(Region::new(start, start + col)).chars() {
                visual = if c == '\t' {
                    (visual / tab + 1) * tab
                } else {
                    visual + 1
                };
            }
            format!("Line {}, Column {}", line + 1, visual + 1)
        };
        let indentation = if view.settings().translate_tabs_to_spaces {
            format!("Spaces: {tab}")
        } else {
            format!("Tab Size: {tab}")
        };
        let f = d.format();
        let line_endings = match f.line_ending {
            hl_buffer::io::LineEnding::Unix => "Unix",
            hl_buffer::io::LineEnding::Windows => "Windows",
            hl_buffer::io::LineEnding::Mac => "Mac OS 9",
        };
        let mut encoding = f.encoding.name().to_string();
        if f.bom {
            encoding.push_str(" with BOM");
        }
        StatusInfo {
            position,
            indentation,
            line_endings: line_endings.to_string(),
            encoding,
            syntax: d.syntax_name().to_string(),
            statuses: {
                let mut st = d.plugin_statuses().clone();
                // Leads the list ('!' sorts before plugin keys).
                if let Some((done, total)) = self.symbol_index.as_ref().and_then(|ix| ix.progress())
                {
                    st.insert(INDEX_STATUS_KEY.into(), format!("Indexing {done}/{total}"));
                }
                if let Some(b) = self.git_branch() {
                    st.insert(GIT_STATUS_KEY.into(), format!("\u{2387} {b}"));
                }
                if let Some(d) = self.debug_status() {
                    st.insert(debug::DEBUG_STATUS_KEY.into(), d);
                }
                st
            },
        }
    }
}

/// The status bar key of the git branch (first of all entries).
pub const GIT_STATUS_KEY: &str = "!hl-git";

/// The status bar key of the indexing progress.
pub const INDEX_STATUS_KEY: &str = "!hl-index";

fn hl_library(packages: &PackageSet) -> hl_snippets::Library {
    let lib = hl_snippets::Library::load(packages);
    for (path, e) in &lib.errors {
        app_event::log(&format!("snippets problem: {path}: {e}"));
    }
    lib
}

/// The bundled syntaxes plus every package's `.sublime-syntax` files (a
/// package syntax wins over a bundled one of the same name or scope).
fn load_syntaxes(packages: &PackageSet) -> Syntaxes {
    let mut syn = Syntaxes::with_defaults();
    let items: Vec<(String, String)> = packages
        .find_resources("*.sublime-syntax")
        .into_iter()
        .filter_map(|p| packages.load_resource(&p).ok().map(|text| (text, p)))
        .collect();
    for (path, e) in syn.add_sublime_syntaxes(&items) {
        app_event::log(&format!("syntax problem: {path}: {e}"));
    }
    syn
}

fn load_library(packages: &PackageSet) -> LibraryHandle {
    Arc::new(std::sync::RwLock::new(hl_library(packages)))
}

/// `path` made absolute and symlink-free when possible.
pub(crate) fn canon(path: &Path) -> PathBuf {
    std::fs::canonicalize(path)
        .or_else(|_| std::path::absolute(path))
        .unwrap_or_else(|_| path.to_path_buf())
}

/// The keymap of all packages (Default, Hyperlime, others, User last); the
/// built-in default if the embedded package is somehow empty.
fn load_keymap(packages: &PackageSet, platform: Platform) -> Keymap {
    let km = Keymap::load(packages, platform);
    for e in km.errors() {
        app_event::log(&format!("keymap problem: {e}"));
    }
    if km.bindings().is_empty() {
        Keymap::hyperlime_default(platform)
    } else {
        km
    }
}

#[cfg(test)]
#[path = "language_tests.rs"]
mod language_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use hl_keymap::{ContextQuery, Operator};
    use hl_settings::Layer;

    struct Fx {
        // Held so the directory outlives the session.
        t: tempfile::TempDir,
        s: Session,
    }

    fn fx_with(file_text: Option<&str>) -> Fx {
        let t = tempfile::tempdir().unwrap();
        let file = file_text.map(|txt| {
            let p = t.path().join("f.txt");
            std::fs::write(&p, txt).unwrap();
            p
        });
        let s = Session::new(DataDirs::at(t.path().join("data")), file.as_deref(), false).unwrap();
        Fx { t, s }
    }

    fn fx() -> Fx {
        fx_with(None)
    }

    impl Fx {
        fn key(&mut self, k: &str) -> KeyOutcome {
            let p = KeyPress::parse(k, self.s.platform).unwrap();
            self.s.handle_press(p)
        }
        /// Types like the window: bound keys run, unbound ones insert.
        fn typ(&mut self, text: &str) {
            for c in text.chars() {
                let name = match c {
                    '\n' => "enter".to_owned(),
                    '\t' => "tab".to_owned(),
                    c => c.to_string(),
                };
                if self.key(&name) == KeyOutcome::Unbound {
                    self.s
                        .run_command("insert", &json!({"characters": c.to_string()}));
                }
            }
        }
        fn text(&self) -> String {
            self.s.doc.view().buffer().text()
        }
        fn user_prefs(&self, body: &str) {
            let p = self.s.dirs().user_preferences();
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, body).unwrap();
        }
    }

    #[test]
    fn data_dir_layout_created_and_embedded_resources_resolve() {
        let f = fx();
        let d = f.s.dirs();
        assert!(d.user().is_dir() && d.installed().is_dir());
        assert!(d.contains(&f.t.path().join("data")));
        let prefs =
            f.s.packages()
                .load_resource("Packages/Default/Preferences.sublime-settings")
                .unwrap();
        assert!(prefs.contains("font_size"));
        assert!(
            f.s.keymap().errors().is_empty(),
            "{:?}",
            f.s.keymap().errors()
        );
        assert!(!f.s.palette().entries.is_empty());
    }

    #[test]
    fn registry_has_text_and_window_commands() {
        use hl_commands::Scope;
        let f = fx();
        let reg = f.s.registry();
        let text = reg.names(Scope::Text);
        for n in hl_view::COMMAND_NAMES {
            assert!(text.contains(n), "{n}");
        }
        let win = reg.names(Scope::Window);
        for n in [
            "save",
            "prompt_save_as",
            "close",
            "close_window",
            "exit",
            "new_file",
            "prompt_open_file",
            "open_file",
            "run_macro_file",
            "toggle_record_macro",
            "run_macro",
            "save_macro",
            "increase_font_size",
            "decrease_font_size",
            "reset_font_size",
            "edit_settings",
        ] {
            assert!(win.contains(&n), "{n}");
        }
    }

    fn sel(f: &Fx) -> Vec<(usize, usize)> {
        f.s.doc
            .view()
            .selection()
            .iter()
            .map(|r| (r.a, r.b))
            .collect()
    }

    fn put_carets(f: &mut Fx, points: &[usize]) {
        f.s.doc
            .view_mut()
            .set_selection(hl_selection::Selection::from_regions(
                points.iter().map(|&p| Region::point(p)),
            ));
    }

    #[test]
    fn mark_set_swap_select_and_delete() {
        let mut f = fx();
        f.s.run_command("insert", &json!({"characters": "hello world"}));
        put_carets(&mut f, &[2]);
        f.s.run_command("set_mark", &Value::Null);
        assert_eq!(f.s.doc.plugin_regions_mapped("mark"), [Region::point(2)]);
        put_carets(&mut f, &[8]);
        f.s.run_command("select_to_mark", &Value::Null);
        assert_eq!(sel(&f), [(2, 8)]);
        put_carets(&mut f, &[8]);
        f.s.run_command("swap_with_mark", &Value::Null);
        assert_eq!(sel(&f), [(2, 2)]);
        assert_eq!(f.s.doc.plugin_regions_mapped("mark"), [Region::point(8)]);
        // The mark maps through edits.
        f.s.run_command("insert", &json!({"characters": "XX"}));
        assert_eq!(f.s.doc.plugin_regions_mapped("mark"), [Region::point(10)]);
        f.s.run_command("delete_to_mark", &Value::Null);
        assert_eq!(f.text(), "heXXrld");
        f.s.run_command("clear_bookmarks", &json!({"name": "mark"}));
        assert!(f.s.doc.plugin_regions_mapped("mark").is_empty());
    }

    /// Tests run in parallel: a kill in another one must not be yanked here.
    #[test]
    fn a_test_does_not_see_what_other_threads_kill() {
        let kill = |text: &str| {
            let mut f = fx();
            f.s.run_command("insert", &json!({"characters": text}));
            put_carets(&mut f, &[0]);
            f.s.run_command("add_to_kill_ring", &json!({"forward": true}));
        };
        marks::reset_kill_ring();
        kill("mine");
        std::thread::scope(|s| {
            s.spawn(|| kill("other"));
        });
        let mut f = fx();
        f.s.run_command("yank", &Value::Null);
        assert_eq!(f.text(), "mine");
    }

    #[test]
    fn kill_ring_extends_and_yanks() {
        marks::reset_kill_ring();
        let mut f = fx();
        f.s.run_command("insert", &json!({"characters": "one two\nthree\nfour"}));
        // Forward kills at the same caret extend the entry (repeated
        // ctrl+k): the rest of the line, its line break, the next line.
        // Each kill is followed by deleting what it recorded.
        for end in [7, 4, 8] {
            put_carets(&mut f, &[3]);
            f.s.run_command("add_to_kill_ring", &json!({"forward": true}));
            f.s.doc
                .view_mut()
                .set_selection(hl_selection::Selection::from_regions([Region::new(3, end)]));
            f.s.run_command("left_delete", &Value::Null);
        }
        assert_eq!(f.text(), "one\nfour");
        let end = f.text().len();
        put_carets(&mut f, &[end]);
        f.s.run_command("yank", &Value::Null);
        assert_eq!(f.text(), "one\nfour two\nthree");
        // A kill elsewhere starts a new entry.
        f.s.doc
            .view_mut()
            .set_selection(hl_selection::Selection::from_regions([Region::new(0, 3)]));
        f.s.run_command("add_to_kill_ring", &json!({"forward": false}));
        put_carets(&mut f, &[0]);
        f.s.run_command("yank", &Value::Null);
        assert!(f.text().starts_with("oneone\n"), "{}", f.text());
    }

    #[test]
    fn on_save_trims_white_space_and_ensures_a_final_newline() {
        let mut f = fx_with(Some("a  \nb\t"));
        let path = f.t.path().join("f.txt");
        f.s.run_command(
            "set_setting",
            &json!({"setting": "trim_trailing_white_space_on_save", "value": "all"}),
        );
        f.s.run_command(
            "set_setting",
            &json!({"setting": "ensure_newline_at_eof_on_save", "value": true}),
        );
        f.s.run_command("insert", &json!({"characters": "x "}));
        assert!(f.s.save());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "x a\nb\n");
        // One undo step per on-save edit, so the user can take them back.
        f.s.run_command("undo", &Value::Null);
        assert_eq!(f.text(), "x a\nb");
    }

    #[test]
    fn find_under_family() {
        let mut f = fx();
        f.s.run_command("insert", &json!({"characters": "ab abc ab x ab"}));
        put_carets(&mut f, &[1]);
        // Empty caret: the word, whole-word: skips "abc".
        f.s.run_command("find_under", &Value::Null);
        assert_eq!(sel(&f), [(7, 9)]);
        assert_eq!(f.s.find_state().pattern, "ab");
        f.s.run_command("find_under", &Value::Null);
        assert_eq!(sel(&f), [(12, 14)]);
        f.s.run_command("find_under_prev", &Value::Null);
        assert_eq!(sel(&f), [(7, 9)]);
        put_carets(&mut f, &[0]);
        f.s.run_command("find_all_under", &Value::Null);
        assert_eq!(sel(&f), [(0, 2), (7, 9), (12, 14)]);
        // A selection is found literally, inside words too.
        f.s.doc
            .view_mut()
            .set_selection(hl_selection::Selection::from_regions([Region::new(0, 2)]));
        f.s.run_command("find_all_under", &Value::Null);
        assert_eq!(sel(&f).len(), 4);
    }

    #[test]
    fn reindent_paste_lines() {
        assert_eq!(
            reindent_lines("a\n    b\n      c", "\t", false),
            "a\n\tb\n\t  c"
        );
        assert_eq!(
            reindent_lines("  x\n  y\n\n  z", "  ", true),
            "x\n  y\n\n  z"
        );
        let mut f = fx();
        f.s.run_command("insert", &json!({"characters": "fn f() {\n    "}));
        f.s.clipboard_set("if a {\n\tb();\n}".into());
        f.s.run_command("paste_and_indent", &Value::Null);
        assert_eq!(f.text(), "fn f() {\n    if a {\n    \tb();\n    }");
    }

    #[test]
    fn wrap_lines_uses_the_first_ruler() {
        let mut f = fx();
        f.s.run_command("set_setting", &json!({"setting": "rulers", "value": [9]}));
        f.s.run_command("insert", &json!({"characters": "aaa bbb ccc"}));
        f.s.run_command("wrap_lines", &Value::Null);
        assert_eq!(f.text(), "aaa bbb\nccc");
    }

    #[test]
    fn reopen_last_file_and_show_scope_name() {
        let mut f = fx_with(Some("hello"));
        let path = f.t.path().join("f.txt");
        f.s.run_command("show_scope_name", &Value::Null);
        assert_eq!(
            f.s.take_messages().last().map(String::as_str),
            Some("text.plain")
        );
        let id = f.s.active_id();
        assert!(f.s.close_tab(id));
        assert!(f.s.doc_for_path(&path).is_none());
        f.s.run_command("reopen_last_file", &Value::Null);
        let again = f.s.doc_for_path(&path).expect("reopened");
        assert_eq!(f.s.active_id(), again);
        // Nothing left to reopen: a no-op.
        f.s.run_command("reopen_last_file", &Value::Null);
        assert_eq!(f.s.active_id(), again);
    }

    #[test]
    fn show_scope_name_popup_and_copy_link() {
        let mut f = fx_with(Some("hello"));
        f.s.run_command("show_scope_name", &Value::Null);
        let popup = f.s.doc.plugin_popup().expect("a popup").clone();
        assert!(
            popup.content.contains("<div>text.plain</div>"),
            "{}",
            popup.content
        );
        assert!(popup.content.contains("href=\"hl-copy-scope\""));
        assert!(popup.navigate_token.is_none());
        // Another link is not ours (the popup stays).
        assert!(!f.s.hover_navigate("elsewhere"));
        assert!(f.s.doc.plugin_popup().is_some());
        // "Copy" copies the scope string and hides the popup.
        assert!(f.s.hover_navigate("hl-copy-scope"));
        assert_eq!(f.s.clipboard_get(), "text.plain");
        assert!(f.s.doc.plugin_popup().is_none());
        // A plugin popup (no copy link) is left to the plugin.
        f.s.run_command("show_scope_name", &Value::Null);
        f.s.doc.hide_plugin_popup();
        assert!(!f.s.hover_navigate("hl-copy-scope"));
    }

    #[test]
    fn plugins_can_add_a_jump_record_before_moving_the_caret() {
        let mut f = fx();
        let text: String = (0..40).map(|i| format!("line {i}\n")).collect();
        f.s.run_command("insert", &json!({"characters": text}));
        f.s.run_command("move_to", &json!({"to": "bof"}));
        // A short hop is no jump by itself; recording it makes it one.
        f.s.run_command("add_jump_record", &json!({"selection": [[5, 5]]}));
        f.s.run_command("move", &json!({"by": "lines", "forward": true}));
        f.s.run_command("jump_back", &Value::Null);
        assert_eq!(sel(&f), vec![(5, 5)]);
        // Without a selection the current one is recorded; past-the-end
        // positions are clamped.
        f.s.run_command("add_jump_record", &json!({"selection": [[9999, 9999]]}));
        f.s.run_command("move_to", &json!({"to": "bof"}));
        f.s.run_command("jump_back", &Value::Null);
        let end = f.s.doc.view().buffer().len();
        assert_eq!(sel(&f), vec![(end, end)]);
    }

    #[test]
    fn jump_history_and_view_stack() {
        let mut f = fx();
        let text: String = (0..40).map(|i| format!("line {i}\n")).collect();
        f.s.run_command("insert", &json!({"characters": text}));
        let end = sel(&f);
        // A move across many lines is a jump; a small move is not.
        f.s.run_command("move_to", &json!({"to": "bof"}));
        f.s.run_command("move", &json!({"by": "lines", "forward": true}));
        let near_top = sel(&f);
        f.s.run_command("move_to", &json!({"to": "eof"}));
        f.s.run_command("jump_back", &Value::Null);
        assert_eq!(sel(&f), near_top);
        f.s.run_command("jump_back", &Value::Null);
        assert_eq!(sel(&f), end);
        f.s.run_command("jump_forward", &Value::Null);
        assert_eq!(sel(&f), near_top);
        // Typing many lines is an edit, not a jump: the way back stays.
        f.s.run_command("insert", &json!({"characters": "\n".repeat(20)}));
        f.s.run_command("jump_back", &Value::Null);
        assert_eq!(sel(&f), end);

        // Switching tabs is a jump too; the view stack walks the MRU order.
        let a = f.s.active_id();
        f.s.run_command("new_file", &Value::Null);
        let b = f.s.active_id();
        f.s.run_command("new_file", &Value::Null);
        let c = f.s.active_id();
        f.s.run_command("jump_back", &Value::Null);
        assert_eq!(f.s.active_id(), b);
        f.s.run_command("select_tab", &json!({"id": c}));
        // MRU: c, b, a. Two presses walk to a; the walk then ends.
        f.s.run_command("next_view_in_stack", &Value::Null);
        assert_eq!(f.s.active_id(), b);
        f.s.run_command("next_view_in_stack", &Value::Null);
        assert_eq!(f.s.active_id(), a);
        f.s.run_command("move", &json!({"by": "characters", "forward": true}));
        // Now a is the most recent: one press goes back to c.
        f.s.run_command("next_view_in_stack", &Value::Null);
        assert_eq!(f.s.active_id(), c);
        f.s.run_command("prev_view_in_stack", &Value::Null);
        assert_eq!(f.s.active_id(), a);
    }

    #[test]
    fn distraction_free_restores_the_window() {
        let mut f = fx();
        f.s.window_mut().sidebar_visible = true;
        f.s.run_command("toggle_distraction_free", &Value::Null);
        assert!(!f.s.window().sidebar_visible);
        assert_eq!(f.s.window().minimap, Some(false));
        f.s.run_command("toggle_distraction_free", &Value::Null);
        assert!(f.s.window().sidebar_visible);
        assert_eq!(f.s.window().minimap, None);
        assert_eq!(
            f.s.app_requests
                .iter()
                .filter(|r| matches!(r, AppRequest::ToggleFullScreen))
                .count(),
            2
        );
    }

    #[test]
    fn indentation_is_detected_on_open_and_on_request() {
        let f = fx_with(Some("a {\n  b {\n    c\n  }\n}\n"));
        let st = f.s.doc.settings().unwrap();
        assert_eq!(st.get_u64("tab_size", 0), 2);
        assert!(st.get_bool("translate_tabs_to_spaces", false));
        // Off when the setting says so; the command still works.
        let mut f = fx();
        f.s.run_command("insert", &json!({"characters": "x\n\ty\n"}));
        f.s.run_command("detect_indentation", &Value::Null);
        assert!(
            !f.s.doc
                .settings()
                .unwrap()
                .get_bool("translate_tabs_to_spaces", true)
        );
        assert_eq!(
            f.s.take_messages().last().map(String::as_str),
            Some("Indentation: tabs")
        );
    }

    #[test]
    fn bookmarks_toggle_navigate_and_clear() {
        let mut f = fx();
        f.s.run_command("insert", &json!({"characters": "a\nb\nc\nd"}));
        put_carets(&mut f, &[2]);
        f.s.run_command("toggle_bookmark", &Value::Null);
        put_carets(&mut f, &[6]);
        f.s.run_command("toggle_bookmark", &Value::Null);
        let marks = f.s.doc.plugin_regions_mapped("bookmarks");
        assert_eq!(marks, [Region::point(2), Region::point(6)]);
        assert_eq!(f.s.doc.plugin_region("bookmarks").unwrap().icon, "bookmark");
        put_carets(&mut f, &[0]);
        f.s.run_command("next_bookmark", &Value::Null);
        assert_eq!(sel(&f), [(2, 2)]);
        f.s.run_command("next_bookmark", &Value::Null);
        assert_eq!(sel(&f), [(6, 6)]);
        f.s.run_command("next_bookmark", &Value::Null); // wraps
        assert_eq!(sel(&f), [(2, 2)]);
        f.s.run_command("prev_bookmark", &Value::Null); // wraps back
        assert_eq!(sel(&f), [(6, 6)]);
        f.s.run_command("select_all_bookmarks", &Value::Null);
        assert_eq!(sel(&f), [(2, 2), (6, 6)]);
        // Toggling on a bookmarked line removes it.
        put_carets(&mut f, &[7]);
        f.s.run_command("toggle_bookmark", &Value::Null);
        assert_eq!(
            f.s.doc.plugin_regions_mapped("bookmarks"),
            [Region::point(2)]
        );
        f.s.run_command("clear_bookmarks", &Value::Null);
        assert!(f.s.doc.plugin_regions_mapped("bookmarks").is_empty());
    }

    #[test]
    fn text_vs_window_dispatch() {
        let mut f = fx();
        f.s.run_command("insert", &json!({"characters": "abc"}));
        assert_eq!(f.text(), "abc");
        // Window command via the same path.
        assert_eq!(f.s.run_command("exit", &Value::Null), RunResult::Ran);
        assert!(f.s.exit_requested());
        // Unknown commands (plugin commands, typos) are consumed.
        assert_eq!(
            f.s.run_command("no_such_command", &Value::Null),
            RunResult::Unimplemented
        );
        assert_eq!(f.text(), "abc");
        // Bad args are reported, not panics.
        assert!(matches!(
            f.s.run_command("insert", &Value::Null),
            RunResult::Failed(_)
        ));
    }

    #[test]
    fn unimplemented_keymap_command_consumes_key() {
        let mut f = fx();
        assert_eq!(f.key("primary+shift+p"), KeyOutcome::Ran); // show_overlay (shell request)
        assert_eq!(f.s.take_shell_requests().len(), 1);
        assert_eq!(f.text(), "");
    }

    #[test]
    fn keys_text_and_chords() {
        let mut f = fx();
        f.typ("hello");
        assert_eq!(f.text(), "hello");
        f.key("primary+shift+d");
        assert_eq!(f.text(), "hello\nhello");
        assert_eq!(f.key("primary+k"), KeyOutcome::Pending);
        assert_eq!(f.key("primary+u"), KeyOutcome::Ran); // upper_case (no selection: no-op)
        f.key("primary+a");
        assert_eq!(f.key("primary+k"), KeyOutcome::Pending);
        f.key("primary+u");
        assert_eq!(f.text(), "HELLO\nHELLO");
        // A broken chord is consumed.
        assert_eq!(f.key("primary+k"), KeyOutcome::Pending);
        assert_eq!(f.key("x"), KeyOutcome::Consumed);
        assert_eq!(f.text(), "HELLO\nHELLO");
        // Undo through the keymap.
        f.key("primary+z");
        assert_eq!(f.text(), "hello\nhello");
    }

    #[test]
    fn auto_pairing_and_delete_left_right_macro() {
        let mut f = fx();
        f.typ("(");
        assert_eq!(f.text(), "()");
        f.typ("x");
        assert_eq!(f.text(), "(x)");
        f.typ(")");
        assert_eq!(f.text(), "(x)");
        assert_eq!(f.s.doc.view().selection().last().unwrap().b, 3);
        // Backspace between a pair removes both (run_macro_file).
        let mut g = fx();
        g.typ("[");
        assert_eq!(g.text(), "[]");
        g.key("backspace");
        assert_eq!(g.text(), "");
        // Quotes.
        let mut q = fx();
        q.typ("\"");
        assert_eq!(q.text(), "\"\"");
    }

    #[test]
    fn enter_between_braces_opens_a_block() {
        let mut f = fx();
        f.typ("{");
        f.key("enter");
        assert_eq!(f.text(), "{\n\t\n}");
    }

    #[test]
    fn tab_indents_multi_line_selection() {
        let mut f = fx_with(Some("a\nb\n"));
        f.key("primary+a");
        f.key("tab");
        assert_eq!(f.text(), "\ta\n\tb\n");
        let mut g = fx();
        g.key("tab");
        assert_eq!(g.text(), "\t");
    }

    #[test]
    fn right_panel_focus_context_key() {
        let f = fx_with(Some("x"));
        let ctx = DocContext::new(&f.s.doc, "");
        let q = |ctx: &DocContext<'_>, op, v: Value| ctx.query("right_panel_focus", op, &v, false);
        assert_eq!(q(&ctx, Operator::Equal, json!(false)), Some(true));
        let ctx = DocContext::new(&f.s.doc, "").with_right_panel_focus(true);
        assert_eq!(q(&ctx, Operator::Equal, json!(true)), Some(true));
        assert_eq!(q(&ctx, Operator::NotEqual, json!(true)), Some(false));
    }

    #[test]
    fn context_queries() {
        let mut f = fx_with(Some("foo(bar)\nbaz"));
        // Caret after "foo(" on line 1.
        f.s.run_command("move_to", &json!({"to": "bof"}));
        for _ in 0..4 {
            f.s.run_command("move", &json!({"by": "characters", "forward": true}));
        }
        let ctx = DocContext::new(&f.s.doc, "move");
        let q = |k: &str, op, v: Value, all| ctx.query(k, op, &v, all);
        assert_eq!(
            q(
                "preceding_text",
                Operator::RegexContains,
                json!("\\($"),
                true
            ),
            Some(true)
        );
        assert_eq!(
            q(
                "preceding_text",
                Operator::RegexMatch,
                json!("foo\\("),
                false
            ),
            Some(true)
        );
        assert_eq!(
            q(
                "following_text",
                Operator::RegexContains,
                json!("^bar"),
                true
            ),
            Some(true)
        );
        assert_eq!(
            q("selection_empty", Operator::Equal, json!(true), true),
            Some(true)
        );
        assert_eq!(
            q("num_selections", Operator::Equal, json!(1), false),
            Some(true)
        );
        assert_eq!(
            q("setting.auto_indent", Operator::Equal, json!(true), false),
            Some(true)
        );
        assert_eq!(
            q("setting.word_wrap", Operator::Equal, json!(true), false),
            Some(false)
        );
        assert_eq!(
            q("last_command", Operator::Equal, json!("move"), false),
            Some(true)
        );
        // Scope selectors are answered by the highlight worker (plain text
        // here, so `text` matches and `source` does not).
        assert_eq!(
            q("selector", Operator::Equal, json!("source"), false),
            Some(false)
        );
        assert_eq!(
            q("selector", Operator::Equal, json!("text"), false),
            Some(true)
        );
        drop(ctx);
        // Selection text and match_all across two selections.
        f.s.run_command("select_all", &Value::Null);
        let ctx = DocContext::new(&f.s.doc, "");
        assert_eq!(
            ctx.query("text", Operator::RegexContains, &json!("\\n"), false),
            Some(true)
        );
        assert_eq!(
            ctx.query("selection_empty", Operator::Equal, &json!(true), true),
            Some(false)
        );
        drop(ctx);
        f.s.run_command("single_selection", &Value::Null);
        f.s.run_command("move_to", &json!({"to": "bof"}));
        f.s.run_command("find_under_expand", &Value::Null);
        f.s.run_command("find_under_expand", &Value::Null);
        let ctx = DocContext::new(&f.s.doc, "");
        // Both selections non-empty: match_all on "empty" is false, any is false too.
        assert_eq!(
            ctx.query("selection_empty", Operator::Equal, &json!(false), true),
            Some(true)
        );
    }

    #[test]
    fn settings_are_mapped_and_toggle_writes_view_layer() {
        let mut f = fx();
        let vs = f.s.doc.settings().unwrap().clone();
        assert_eq!(f.s.doc.view().settings().tab_size, 4);
        assert!(!f.s.doc.view().settings().word_wrap);
        f.s.run_command("toggle_setting", &json!({"setting": "word_wrap"}));
        assert!(f.s.doc.view().settings().word_wrap);
        assert_eq!(vs.layer_of("word_wrap"), Some(Layer::View));
        assert!(vs.get_bool("word_wrap", false));
        f.s.run_command("toggle_setting", &json!({"setting": "word_wrap"}));
        assert!(!f.s.doc.view().settings().word_wrap);
        f.s.run_command("set_setting", &json!({"setting": "tab_size", "value": 2}));
        assert_eq!(f.s.doc.view().settings().tab_size, 2);
        assert_eq!(vs.get_u64("tab_size", 0), 2);
        // Keys hl-view does not model still land in the view layer.
        f.s.run_command("set_setting", &json!({"setting": "rulers", "value": [80]}));
        assert_eq!(vs.layer_of("rulers"), Some(Layer::View));
        // Bad value is rejected without writing.
        assert!(matches!(
            f.s.run_command("set_setting", &json!({"setting": "tab_size", "value": "x"})),
            RunResult::Failed(_)
        ));
        assert_eq!(f.s.doc.view().settings().tab_size, 2);
    }

    #[test]
    fn user_preferences_edit_applies_after_reload() {
        let mut f = fx();
        assert_eq!(f.s.font().size_pt, 13.0);
        assert!(f.s.font().family.is_none());
        f.user_prefs(
            r#"{ "tab_size": 8, "translate_tabs_to_spaces": true, "font_size": 17,
                 "font_face": "Menlo", "word_wrap": true, "wrap_width": 60, "highlight_line": false }"#,
        );
        assert!(f.s.reload_settings());
        let v = f.s.doc.view().settings().clone();
        assert_eq!(
            (
                v.tab_size,
                v.translate_tabs_to_spaces,
                v.word_wrap,
                v.wrap_width
            ),
            (8, true, true, 60)
        );
        assert_eq!(f.s.font().size_pt, 17.0);
        assert_eq!(f.s.font().family.as_deref(), Some("Menlo"));
        // Removing the file restores the defaults.
        std::fs::remove_file(f.s.dirs().user_preferences()).unwrap();
        f.s.reload_settings();
        assert_eq!(f.s.doc.view().settings().tab_size, 4);
        assert_eq!(f.s.font().size_pt, 13.0);
        // A view-local value survives reloads.
        f.s.run_command("set_setting", &json!({"setting": "tab_size", "value": 3}));
        f.user_prefs(r#"{"tab_size": 8}"#);
        f.s.reload_settings();
        assert_eq!(f.s.doc.view().settings().tab_size, 3);
    }

    #[test]
    fn syntax_settings_layer_and_color_scheme_fallback() {
        let t = tempfile::tempdir().unwrap();
        let data = t.path().join("data");
        std::fs::create_dir_all(data.join("Packages/User")).unwrap();
        std::fs::write(
            data.join("Packages/User/Rust.sublime-settings"),
            r#"{"tab_size": 3}"#,
        )
        .unwrap();
        std::fs::write(
            data.join("Packages/User/Preferences.sublime-settings"),
            r#"{"color_scheme": "Packages/Nope/x.sublime-color-scheme"}"#,
        )
        .unwrap();
        let p = t.path().join("a.rs");
        std::fs::write(&p, "fn main() {}\n").unwrap();
        let s = Session::new(DataDirs::at(data), Some(&p), false).unwrap();
        assert_eq!(s.doc.view().settings().tab_size, 3);
        assert_eq!(s.doc.scheme().name(), Some("Hyperlime Dark")); // fell back
    }

    #[test]
    fn font_zoom_commands() {
        let mut f = fx();
        f.s.run_command("increase_font_size", &Value::Null);
        assert_eq!(f.s.font().size_pt, 14.0);
        f.s.run_command("decrease_font_size", &Value::Null);
        f.s.run_command("decrease_font_size", &Value::Null);
        assert_eq!(f.s.font().size_pt, 12.0);
        f.s.run_command("reset_font_size", &Value::Null);
        assert_eq!(f.s.font().size_pt, 13.0);
    }

    #[test]
    fn the_default_macros_do_what_their_names_say() {
        let run = |text: &str, setup: &[(&str, Value)], file: &str| {
            let mut f = fx_with(Some(text));
            for (c, a) in setup {
                f.s.run_command(c, a);
            }
            // The path form a user's key binding uses (no `res://`).
            f.s.run_command(
                "run_macro_file",
                &json!({"file": format!("Packages/Default/{file}.sublime-macro")}),
            );
            assert!(f.s.take_messages().is_empty(), "{file} failed");
            f.text()
        };
        let down = ("move", json!({"by": "lines", "forward": true}));
        // Delete Line: the line of the caret goes, with its line break.
        assert_eq!(
            run(
                "one\ntwo\nthree\n",
                std::slice::from_ref(&down),
                "Delete Line"
            ),
            "one\nthree\n"
        );
        // Add Line / Add Line Before open a line and move there.
        assert_eq!(run("one\ntwo\n", &[], "Add Line"), "one\n\ntwo\n");
        assert_eq!(
            run("one\ntwo\n", std::slice::from_ref(&down), "Add Line Before"),
            "one\n\ntwo\n"
        );
        // Add Line in Braces opens a block between a pair of braces.
        let into = ("move", json!({"by": "characters", "forward": true}));
        assert_eq!(run("{}", &[into], "Add Line in Braces"), "{\n\t\n}");
        // Delete to EOL / BOL cut from the caret.
        let mid = ("move", json!({"by": "characters", "forward": true}));
        assert_eq!(
            run("abcd\n", &[mid.clone(), mid.clone()], "Delete to EOL"),
            "ab\n"
        );
        assert_eq!(
            run("abcd\n", &[mid.clone(), mid.clone()], "Delete to BOL"),
            "cd\n"
        );
        assert_eq!(
            run("abcd\n", &[mid.clone(), mid.clone()], "Delete to Hard EOL"),
            "ab\n"
        );
        assert_eq!(
            run("abcd\n", &[mid.clone(), mid], "Delete to Hard BOL"),
            "cd\n"
        );
    }

    #[test]
    fn a_missing_macro_says_so_in_the_status_bar() {
        let mut f = fx_with(Some("x"));
        f.s.run_command(
            "run_macro_file",
            &json!({"file": "Packages/Default/Nope.sublime-macro"}),
        );
        let m = f.s.take_messages();
        assert!(m.iter().any(|m| m.contains("Nope.sublime-macro")), "{m:?}");
    }

    #[test]
    fn macro_file_and_recording() {
        let mut f = fx_with(Some("()"));
        f.s.run_command("move_to", &json!({"to": "bof"}));
        f.s.run_command("move", &json!({"by": "characters", "forward": true}));
        let n =
            f.s.run_macro_file("res://Packages/Default/Delete Left Right.sublime-macro")
                .unwrap();
        assert_eq!(n, 2);
        assert_eq!(f.text(), "");
        assert!(
            f.s.run_macro_file("res://Packages/Default/Nope.sublime-macro")
                .is_err()
        );
        // Record, replay, save.
        f.s.run_command("toggle_record_macro", &Value::Null);
        f.s.run_command("insert", &json!({"characters": "ab"}));
        f.s.run_command("toggle_record_macro", &Value::Null);
        f.s.run_command("run_macro", &Value::Null);
        assert_eq!(f.text(), "abab");
        f.s.run_command("save_macro", &json!({"name": "mine"}));
        let saved = f.s.dirs().user().join("mine.sublime-macro");
        let m = Macro::parse(&std::fs::read_to_string(saved).unwrap()).unwrap();
        assert_eq!(m.steps[0].command, "insert");
    }

    #[test]
    fn new_file_on_a_fresh_window_adds_a_tab() {
        // Regression: at startup the only tab is a pristine untitled one;
        // new_file must still add a second tab instead of replacing it.
        let mut f = fx();
        assert_eq!(f.s.window().sheets().len(), 1);
        assert!(f.s.doc.is_pristine());
        let first = f.s.active_id();
        f.s.run_command("new_file", &Value::Null);
        assert_eq!(f.s.window().sheets().len(), 2);
        assert_ne!(f.s.active_id(), first);
        f.s.run_command("new_file", &Value::Null);
        assert_eq!(f.s.window().sheets().len(), 3);
    }

    #[test]
    fn new_file_and_open_file_use_tabs() {
        let mut f = fx_with(Some("hello"));
        assert_eq!(f.s.doc.name(), "f.txt");
        f.s.run_command("new_file", &Value::Null);
        assert_eq!(f.s.doc.name(), "untitled");
        assert_eq!(f.text(), "");
        assert_eq!(f.s.window().sheets().len(), 2);
        let p = f.t.path().join("f.txt");
        // Already open: its tab is focused, no new tab.
        f.s.run_command("open_file", &json!({"file": p.to_string_lossy()}));
        assert_eq!(f.text(), "hello");
        assert_eq!(f.s.window().sheets().len(), 2);
        // Last command is tracked per document.
        f.s.run_command("move_to", &json!({"to": "eof"}));
        assert_eq!(f.s.reg.last_command(f.s.active_id()).unwrap().0, "move_to");
    }

    #[test]
    fn edit_settings_opens_user_preferences() {
        let mut f = fx();
        f.s.edit_settings_here(
            None,
            Some("${packages}/User/Preferences.sublime-settings".into()),
            None,
        );
        assert_eq!(
            f.s.doc.path(),
            Some(f.s.dirs().user_preferences().as_path())
        );
        assert!(f.text().contains('{'));
        // Not written until saved.
        assert!(!f.s.dirs().user_preferences().exists());
        f.s.save();
        assert!(f.s.dirs().user_preferences().exists());
        assert!(!f.s.doc.syntax_name().is_empty());
    }

    #[test]
    fn preferences_open_defaults_left_and_user_file_right() {
        let mut f = fx();
        let base = || Some("${packages}/Default/Preferences.sublime-settings".to_string());
        let user = || Some("${packages}/User/Preferences.sublime-settings".to_string());
        f.s.edit_settings_here(base(), user(), None);
        // Two columns; the user's file is active in the right one.
        assert_eq!(f.s.window().groups.len(), 2);
        assert_eq!(f.s.window().active_group, 1);
        assert_eq!(
            f.s.doc.path(),
            Some(f.s.dirs().user_preferences().as_path())
        );
        // The defaults are a read-only scratch tab in the left column.
        let left = f.s.window().groups[0].active.expect("left tab");
        let d = f.s.document(left).unwrap();
        assert_eq!(d.name(), "Preferences.sublime-settings \u{2014} Default");
        assert!(d.is_read_only() && d.is_scratch());
        assert!(d.view().buffer().text().contains("\"color_scheme\""));
        assert_eq!(
            d.syntax_name(),
            f.s.doc.syntax_name(),
            "same syntax as the user file"
        );
        // Again: no second defaults tab, no third column.
        f.s.edit_settings_here(base(), user(), None);
        assert_eq!(f.s.window().groups.len(), 2);
        let tabs = f.s.window().groups[0].sheets.len();
        assert!(tabs <= 2, "one defaults tab, not one per call: {tabs}");
        let defaults =
            f.s.window()
                .all_docs()
                .into_iter()
                .filter(|&i| {
                    f.s.document(i)
                        .unwrap()
                        .name()
                        .ends_with("\u{2014} Default")
                })
                .count();
        assert_eq!(defaults, 1);
        // Without arguments: the same pair.
        let mut g = fx();
        g.s.edit_settings_here(None, None, None);
        assert_eq!(g.s.window().groups.len(), 2);
        assert_eq!(
            g.s.doc.path(),
            Some(g.s.dirs().user_preferences().as_path())
        );
        // Only a user file: it opens alone.
        let mut h = fx();
        h.s.edit_settings_here(
            None,
            Some("${packages}/User/Other.sublime-settings".into()),
            None,
        );
        assert_eq!(h.s.window().groups.len(), 1);
        // Only a base file (LSP settings): the user's file of that name, alone.
        let mut l = fx();
        l.s.edit_settings_here(
            Some("${packages}/LSP/LSP.sublime-settings".into()),
            None,
            Some("{\n\t$0\n}\n".into()),
        );
        assert_eq!(l.s.window().groups.len(), 1);
        assert_eq!(
            l.s.doc.path(),
            Some(
                l.s.dirs()
                    .packages()
                    .join("User")
                    .join("LSP.sublime-settings")
                    .as_path()
            )
        );
        assert_eq!(l.text(), "{\n\t\n}\n");
    }

    #[test]
    fn key_bindings_open_default_keymap_left_and_user_keymap_right() {
        let mut f = fx();
        f.s.edit_settings_here(
            Some("${packages}/Default/Default (${platform}).sublime-keymap".into()),
            Some("${packages}/User/Default (${platform}).sublime-keymap".into()),
            Some("[\n\t$0\n]\n".into()),
        );
        assert_eq!(f.s.window().groups.len(), 2);
        assert_eq!(f.s.window().all_docs().len(), 2, "no untitled tab left");
        let left = f.s.window().groups[0].active.expect("left tab");
        let d = f.s.document(left).unwrap();
        assert!(d.is_read_only(), "{}", d.name());
        assert!(d.view().buffer().text().contains("\"keys\""));
        let user = f.s.doc.path().unwrap().to_string_lossy().into_owned();
        assert!(user.contains("User") && !user.contains("${"), "{user}");
    }

    #[test]
    fn edit_settings_command_asks_for_a_new_window() {
        let mut f = fx();
        f.s.run_command("edit_settings", &json!({}));
        assert_eq!(
            f.s.take_app_requests(),
            [AppRequest::EditSettings {
                base_file: None,
                user_file: None,
                default: None
            }]
        );
        // This window is untouched.
        assert_eq!(f.s.window().groups.len(), 1);
    }

    #[test]
    fn paste_uses_clipboard_and_copy_fills_it() {
        let mut f = fx_with(Some("abc"));
        f.s.run_command("select_all", &Value::Null);
        f.s.run_command("copy", &Value::Null);
        f.s.run_command("move_to", &json!({"to": "eof"}));
        f.s.run_command("paste", &Value::Null);
        assert_eq!(f.text(), "abcabc");
    }

    #[test]
    fn redo_or_repeat_redoes_then_repeats() {
        let mut f = fx();
        f.s.run_command("insert", &json!({"characters": "a"}));
        f.s.run_command("undo", &Value::Null);
        assert_eq!(f.text(), "");
        // Something to redo: redo.
        f.s.run_command("redo_or_repeat", &Value::Null);
        assert_eq!(f.text(), "a");
        // Nothing to redo: repeat the last command.
        f.s.run_command("insert", &json!({"characters": "b"}));
        f.s.run_command("redo_or_repeat", &Value::Null);
        assert_eq!(f.text(), "abb");
    }

    #[test]
    fn toggle_overwrite_replaces_typed_over_text() {
        let mut f = fx();
        f.s.run_command("insert", &json!({"characters": "abc"}));
        f.s.run_command("move_to", &json!({"to": "bof"}));
        f.s.run_command("toggle_overwrite", &Value::Null);
        f.s.run_command("insert", &json!({"characters": "X"}));
        assert_eq!(f.text(), "Xbc");
        f.s.run_command("toggle_overwrite", &Value::Null);
        f.s.run_command("insert", &json!({"characters": "Y"}));
        assert_eq!(f.text(), "XYbc");
    }

    #[test]
    fn switch_file_opens_the_counterpart() {
        let mut f = fx();
        let dir = f.t.path().to_path_buf();
        let (c, h) = (dir.join("foo.cpp"), dir.join("foo.h"));
        std::fs::write(&c, "c\n").unwrap();
        std::fs::write(&h, "h\n").unwrap();
        f.s.open_files(&[c]);
        assert_eq!(f.s.doc.name(), "foo.cpp");
        let args = json!({"extensions": ["cpp", "c", "hpp", "h"]});
        f.s.run_command("switch_file", &args);
        assert_eq!(f.s.doc.name(), "foo.h");
        f.s.run_command("switch_file", &args);
        assert_eq!(f.s.doc.name(), "foo.cpp");
    }

    #[test]
    fn default_keymap_commands_are_all_registered() {
        // Every command the default keymap names is registered.
        let f = fx();
        let mut missing: Vec<String> =
            f.s.keymap()
                .bindings()
                .iter()
                .map(|b| b.command.clone())
                .filter(|c| !f.s.registry().contains(c))
                .collect();
        missing.sort();
        missing.dedup();
        assert!(missing.is_empty(), "unimplemented: {missing:?}");
    }

    // ---- window model through the session ----

    fn files3(f: &Fx) -> Vec<PathBuf> {
        ["a.txt", "b.txt", "c.txt"]
            .iter()
            .map(|n| {
                let p = f.t.path().join(n);
                std::fs::write(&p, format!("text of {n}\n")).unwrap();
                p
            })
            .collect()
    }

    #[test]
    fn multiple_files_open_in_tabs_and_reopen_focuses() {
        let mut f = fx();
        let ps = files3(&f);
        f.s.open_files(&ps);
        let titles: Vec<_> = f.s.sheet_infos().into_iter().map(|i| i.title).collect();
        assert_eq!(titles, ["a.txt", "b.txt", "c.txt"]); // pristine untitled replaced
        assert_eq!(f.s.doc.name(), "c.txt");
        f.s.open_files(&ps[..1]);
        assert_eq!(f.s.doc.name(), "a.txt");
        assert_eq!(f.s.window().sheets().len(), 3);
        f.s.run_command("next_view", &Value::Null);
        assert_eq!(f.s.doc.name(), "b.txt");
        f.s.run_command("prev_view", &Value::Null);
        f.s.run_command("prev_view", &Value::Null);
        assert_eq!(f.s.doc.name(), "c.txt");
        f.s.run_command("select_by_index", &json!({"index": 1}));
        assert_eq!(f.s.doc.name(), "b.txt");
    }

    #[test]
    fn ctrl_tab_cycles_the_tabs_left_to_right_and_wraps() {
        let mut f = fx();
        let ps = files3(&f);
        f.s.open_files(&ps);
        f.s.run_command("select_by_index", &json!({"index": 0}));
        let platform = f.s.platform();
        let press = |f: &mut Fx, k: &str| {
            let p = KeyPress::parse(k, platform).unwrap();
            f.s.handle_press(p);
            f.s.doc.name().to_string()
        };
        // Visit order a, b, c, a, ... whatever was used last.
        let forward: Vec<_> = (0..4).map(|_| press(&mut f, "ctrl+tab")).collect();
        assert_eq!(forward, ["b.txt", "c.txt", "a.txt", "b.txt"]);
        let back: Vec<_> = (0..4).map(|_| press(&mut f, "ctrl+shift+tab")).collect();
        assert_eq!(back, ["a.txt", "c.txt", "b.txt", "a.txt"]);
    }

    #[test]
    fn cli_args_files_and_folders() {
        let f = fx();
        let ps = files3(&f);
        let s = Session::with_args(
            DataDirs::at(f.t.path().join("d2")),
            &[ps[0].clone(), ps[1].clone(), f.t.path().to_path_buf()],
            &[],
            false,
        )
        .unwrap();
        assert_eq!(s.window().sheets().len(), 2);
        assert_eq!(s.window().folders.len(), 1);
    }

    #[test]
    fn close_tab_dirty_discarded_non_interactive_and_selects_neighbour() {
        let mut f = fx();
        let ps = files3(&f);
        f.s.open_files(&ps);
        f.s.run_command("insert", &json!({"characters": "x"}));
        let c = f.s.active_id();
        assert!(f.s.sheet_infos().iter().any(|i| i.dirty));
        f.s.run_command("close_tab", &json!({"id": c}));
        assert_eq!(f.s.window().sheets().len(), 2);
        assert_eq!(f.s.doc.name(), "b.txt");
        // Closing the middle of the remaining ones.
        f.s.run_command("close", &Value::Null);
        assert_eq!(f.s.doc.name(), "a.txt");
        f.s.run_command("close", &Value::Null);
        // Last tab closed: a fresh untitled one; closing that exits.
        assert_eq!(f.s.doc.name(), "untitled");
        assert!(!f.s.exit_requested());
        f.s.run_command("close", &Value::Null);
        assert!(f.s.exit_requested());
    }

    /// Follows a definition to the start of `path`.
    fn follow(f: &mut Fx, path: &Path) {
        f.s.open_location(&crate::symbol_index::Location {
            path: path.to_path_buf(),
            name: String::new(),
            row: 0,
            col: 0,
            kind: None,
            syntax: String::new(),
            doc: None,
        });
    }

    #[test]
    fn closing_a_followed_definition_goes_back_where_it_was_followed_from() {
        let mut f = fx();
        let ps = files3(&f); // a.txt, b.txt, c.txt
        let more: Vec<PathBuf> = ["d.txt", "e.txt"]
            .iter()
            .map(|n| {
                let p = ps[0].with_file_name(n);
                std::fs::write(&p, "text\n").unwrap();
                p
            })
            .collect();
        f.s.open_files(&ps);
        let id = |f: &Fx, p: &Path| f.s.doc_for_path(p).unwrap();
        let close = |f: &mut Fx| {
            f.s.run_command("close", &Value::Null);
            f.s.doc.name()
        };

        // a -> d -> c (already open) -> e, and all the way back.
        let a = id(&f, &ps[0]);
        f.s.activate(a);
        follow(&mut f, &more[0]);
        follow(&mut f, &ps[2]);
        follow(&mut f, &more[1]);
        assert_eq!(f.s.doc.name(), "e.txt");
        assert_eq!(close(&mut f), "c.txt");
        assert_eq!(close(&mut f), "d.txt");
        assert_eq!(close(&mut f), "a.txt");
        // Only a and b are left; nothing to go back to from a.
        assert_eq!(close(&mut f), "b.txt");

        // Within one file nothing is followed.
        f.s.open_files(&ps);
        let (a, b) = (id(&f, &ps[0]), id(&f, &ps[1]));
        f.s.activate(a);
        follow(&mut f, &more[0]);
        follow(&mut f, &more[0]);
        assert_eq!(close(&mut f), "a.txt");

        // Switching tabs in between forgets the way back: d closes to its
        // neighbour (b, on its right).
        f.s.open_files(&ps);
        f.s.activate(b);
        f.s.run_command("move_tab", &json!({"id": a, "index": 2}));
        f.s.activate(a);
        follow(&mut f, &more[0]);
        let d = f.s.active_id();
        f.s.run_command("move_tab", &json!({"id": d, "index": 0}));
        let neighbour = f.s.window().sheets()[1];
        assert_ne!(neighbour, a);
        f.s.run_command("select_tab", &json!({"id": b}));
        f.s.run_command("select_tab", &json!({"id": d}));
        close(&mut f);
        assert_eq!(f.s.active_id(), neighbour);

        // A tab on the trail that is gone is skipped.
        f.s.activate(a);
        follow(&mut f, &more[0]);
        let d = f.s.active_id();
        follow(&mut f, &more[1]);
        assert!(f.s.close_tab(d));
        assert_eq!(close(&mut f), "a.txt");

        // jump_back and jump_forward walk the trail too.
        follow(&mut f, &more[0]);
        follow(&mut f, &more[1]);
        f.s.run_command("jump_back", &Value::Null);
        f.s.run_command("jump_back", &Value::Null);
        assert_eq!(f.s.doc.name(), "a.txt");
        f.s.run_command("jump_forward", &Value::Null);
        assert_eq!(f.s.doc.name(), "d.txt");
        assert_eq!(close(&mut f), "a.txt");
    }

    #[test]
    fn move_tab_reorders() {
        let mut f = fx();
        let ps = files3(&f);
        f.s.open_files(&ps);
        let a = f.s.doc_for_path(&ps[0]).unwrap();
        f.s.run_command("move_tab", &json!({"id": a, "index": 2}));
        let titles: Vec<_> = f.s.sheet_infos().into_iter().map(|i| i.title).collect();
        assert_eq!(titles, ["b.txt", "c.txt", "a.txt"]);
    }

    #[test]
    fn transient_tab_is_reused_and_made_permanent_by_edit() {
        let mut f = fx();
        let ps = files3(&f);
        f.s.open_path(&ps[0]);
        f.s.run_command(
            "open_file",
            &json!({"file": ps[1].to_string_lossy(), "transient": true}),
        );
        assert_eq!(f.s.window().sheets().len(), 2);
        f.s.run_command(
            "open_file",
            &json!({"file": ps[2].to_string_lossy(), "transient": true}),
        );
        let titles: Vec<_> =
            f.s.sheet_infos()
                .into_iter()
                .map(|i| (i.title, i.transient))
                .collect();
        assert_eq!(titles, [("a.txt".into(), false), ("c.txt".into(), true)]);
        f.s.run_command("insert", &json!({"characters": "x"}));
        assert!(f.s.sheet_infos().iter().all(|i| !i.transient));
        // A new preview now opens a new tab.
        f.s.run_command(
            "open_file",
            &json!({"file": ps[1].to_string_lossy(), "transient": true}),
        );
        assert_eq!(f.s.window().sheets().len(), 3);
        // Opening it permanently (double click) keeps the tab, drops the flag.
        f.s.run_command("open_file", &json!({"file": ps[1].to_string_lossy()}));
        assert!(f.s.sheet_infos().iter().all(|i| !i.transient));
        assert_eq!(f.s.window().sheets().len(), 3);
    }

    #[test]
    fn find_commands_select_and_replace_in_one_undo_step() {
        let mut f = fx_with(Some("one two one two"));
        f.s.run_command("find_next", &json!({"pattern": "two"}));
        assert_eq!(f.s.doc.view().selection().last().unwrap().begin(), 4);
        f.s.run_command("find_next", &Value::Null); // reuses the pattern
        assert_eq!(f.s.doc.view().selection().last().unwrap().begin(), 12);
        f.s.run_command(
            "replace_all",
            &json!({"pattern": "one", "replacement": "1"}),
        );
        assert_eq!(f.text(), "1 two 1 two");
        f.s.run_command("undo", &Value::Null);
        assert_eq!(f.text(), "one two one two");
        assert!(f.s.take_messages().iter().any(|m| m.contains("Replaced 2")));
    }

    #[test]
    fn find_in_files_opens_results_tab() {
        let mut f = fx();
        let ps = files3(&f);
        f.s.add_folder(f.t.path());
        let _ = ps;
        f.s.run_command("find_in_files", &json!({"pattern": "text of", "where": ""}));
        for _ in 0..400 {
            if f.s.poll_background() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(f.s.doc.name(), "Find Results");
        assert!(f.text().contains("a.txt:"));
        assert!(f.text().contains("3 matches across 3 files"));
        // Scratch: closing never prompts, even when edited.
        f.s.run_command("insert", &json!({"characters": "x"}));
        assert!(!f.s.doc.needs_save_prompt());
    }

    #[test]
    fn find_in_files_applies_exclude_and_binary_patterns() {
        let mut f = fx();
        let _ = files3(&f);
        for n in ["skip.pyc", "pic.png", "CVS/x.txt"] {
            let p = f.t.path().join(n);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, "text of it\n").unwrap();
        }
        f.s.add_folder(f.t.path());
        f.s.run_command("find_in_files", &json!({"pattern": "text of", "where": ""}));
        for _ in 0..400 {
            if f.s.poll_background() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let text = f.text();
        assert!(text.contains("3 matches across 3 files"), "{text}");
        assert!(!text.contains("skip.pyc") && !text.contains("pic.png") && !text.contains("CVS"));
    }

    #[test]
    fn file_filter_reads_settings_defaults() {
        let f = fx();
        let ff = f.s.file_filter();
        assert!(ff.respect_gitignore);
        assert!(ff.folders.contains(&".git".to_string()));
        assert!(ff.files.contains(&"*.pyc".to_string()));
        assert!(ff.binary.contains(&"*.png".to_string()));
    }

    #[test]
    fn saving_reports_a_message() {
        let mut f = fx_with(Some("x"));
        f.s.run_command("insert", &json!({"characters": "y"}));
        f.s.run_command("save", &Value::Null);
        assert_eq!(f.s.take_messages(), ["Saved f.txt"]);
    }

    #[test]
    fn status_info_reports_position_and_format() {
        let mut f = fx_with(Some("a\tb\nsecond"));
        f.s.run_command("move_to", &json!({"to": "bof"}));
        f.s.run_command("move", &json!({"by": "characters", "forward": true}));
        f.s.run_command("move", &json!({"by": "characters", "forward": true}));
        let i = f.s.status_info();
        assert_eq!(i.position, "Line 1, Column 5"); // after a tab (4 columns)
        assert_eq!(i.indentation, "Tab Size: 4");
        assert_eq!(
            (i.line_endings.as_str(), i.encoding.as_str()),
            ("Unix", "UTF-8")
        );
        f.s.run_command("select_all", &Value::Null);
        assert_eq!(
            f.s.status_info().position,
            "2 lines, 10 characters selected"
        );
    }

    // ---- groups and windows ---------------------------------------------------

    fn two_files() -> Fx {
        let t = tempfile::tempdir().unwrap();
        let (a, b) = (t.path().join("a.txt"), t.path().join("b.txt"));
        std::fs::write(&a, "alpha\n").unwrap();
        std::fs::write(&b, "beta\n").unwrap();
        let s =
            Session::with_args(DataDirs::at(t.path().join("data")), &[a, b], &[], false).unwrap();
        Fx { t, s }
    }

    const COLS2: &str =
        r#"{"cols": [0.0, 0.5, 1.0], "rows": [0.0, 1.0], "cells": [[0,0,1,1],[1,0,2,1]]}"#;

    #[test]
    fn groups_keep_independent_selection_and_scroll() {
        let mut f = two_files();
        let ids = f.s.doc_ids();
        let (a, b) = (ids[0], ids[1]);
        f.s.run_command("set_layout", &serde_json::from_str(COLS2).unwrap());
        assert_eq!(f.s.window().groups.len(), 2);
        // b is focused in group 0; send it to group 1.
        f.s.run_command("move_to_group", &json!({"group": 1}));
        assert_eq!(f.s.active_id(), b);
        assert_eq!(f.s.group_active(0), Some(a));
        assert_eq!(f.s.group_active(1), Some(b));
        // Select in b, scroll b, then focus a: a is untouched and b's state stays.
        f.s.run_command("select_all", &Value::Null);
        f.s.scroll = (0.0, 40.0);
        f.s.run_command("focus_group", &json!({"group": 0}));
        assert_eq!(f.s.active_id(), a);
        assert_eq!(f.s.scroll, (0.0, 0.0));
        assert!(f.s.doc.view().selection().iter().all(|r| r.is_empty()));
        f.s.run_command("focus_group", &json!({"group": 1}));
        assert_eq!(f.s.scroll, (0.0, 40.0));
        assert_eq!(f.s.doc.view().selection().iter().next().unwrap().size(), 5);
        // Scrolling a group addresses its own offset.
        f.s.scroll_group(0, 0.0, -25.0);
        f.s.run_command("focus_group", &json!({"group": 0}));
        assert_eq!(f.s.scroll, (0.0, 25.0));
    }

    #[test]
    fn closing_groups_merges_tabs_and_empty_groups_fill_on_focus() {
        let mut f = two_files();
        f.s.run_command("set_layout", &serde_json::from_str(COLS2).unwrap());
        f.s.run_command("move_to_group", &json!({"group": 1}));
        let infos = |s: &Session, g| -> Vec<String> {
            s.group_sheet_infos(g)
                .into_iter()
                .map(|i| i.title)
                .collect()
        };
        assert_eq!(infos(&f.s, 0), ["a.txt"]);
        assert_eq!(infos(&f.s, 1), ["b.txt"]);
        // Closing the group's only tab leaves it empty and focuses group 0.
        f.s.run_command("close", &Value::Null);
        assert!(infos(&f.s, 1).is_empty());
        assert_eq!(f.s.window().active_group, 0);
        // Focusing the empty group opens an untitled tab there.
        f.s.run_command("focus_group", &json!({"group": 1}));
        assert_eq!(infos(&f.s, 1), ["untitled"]);
        // Going back to one group merges both into it.
        f.s.run_command(
            "set_layout",
            &json!({"cols": [0.0, 1.0], "rows": [0.0, 1.0], "cells": [[0,0,1,1]]}),
        );
        assert_eq!(f.s.window().groups.len(), 1);
        assert_eq!(infos(&f.s, 0), ["a.txt", "untitled"]);
        assert_eq!(f.s.doc.name(), "untitled", "the focused tab stays focused");
        // A group that does not exist is ignored.
        assert!(!f.s.focus_group(3));
        assert!(!f.s.move_to_group(3));
    }

    #[test]
    fn opening_a_file_that_is_open_in_another_group_focuses_it_there() {
        let mut f = two_files();
        f.s.run_command("set_layout", &serde_json::from_str(COLS2).unwrap());
        f.s.run_command("move_to_group", &json!({"group": 1}));
        let a = f.t.path().join("a.txt");
        assert_eq!(f.s.window().active_group, 1);
        f.s.open_path(&a);
        assert_eq!(f.s.window().active_group, 0);
        assert_eq!(f.s.doc.name(), "a.txt");
        assert_eq!(f.s.doc_ids().len(), 2, "a document lives in one group only");
    }

    #[test]
    fn windows_have_their_own_state_and_share_settings_and_clipboard() {
        let mut one = two_files();
        let mut two = one.s.new_window_session().unwrap();
        // Own documents, groups, folders.
        assert_eq!(one.s.doc_ids().len(), 2);
        assert_eq!(two.doc_ids().len(), 1);
        assert_eq!(two.doc.name(), "untitled");
        one.s
            .run_command("set_layout", &serde_json::from_str(COLS2).unwrap());
        assert_eq!(one.s.window().groups.len(), 2);
        assert_eq!(two.window().groups.len(), 1);
        one.s.add_folder(one.t.path());
        assert!(two.window().folders.is_empty());
        // Edits in one window do not touch the other.
        two.run_command("insert", &json!({"characters": "only here"}));
        assert_eq!(one.s.doc.view().buffer().text(), "beta\n");
        // The clipboard is shared.
        two.run_command("select_all", &Value::Null);
        two.run_command("copy", &Value::Null);
        assert_eq!(one.s.clipboard_get(), "only here");
        // So is the settings store: a user preference saved in one window is
        // seen by the other after the usual reload.
        one.s.save_preference("tab_size", &json!(7)).unwrap();
        two.reload_settings();
        assert_eq!(two.doc.settings().unwrap().get_f64("tab_size", 0.0), 7.0);
        // `exit` and `close_window` are per window: only exit quits all.
        one.s.run_command("close_window", &Value::Null);
        assert!(one.s.exit_requested() && !one.s.quit_requested());
        assert!(!two.exit_requested());
        two.run_command("exit", &Value::Null);
        assert!(two.exit_requested() && two.quit_requested());
        two.cancel_exit();
        assert!(!two.exit_requested());
    }

    #[test]
    fn new_window_and_close_window_lifecycle() {
        let mut f = two_files();
        f.s.run_command("new_window", &Value::Null);
        assert_eq!(f.s.take_app_requests(), [AppRequest::NewWindow]);
        // The app builds the window from the request; it is independent.
        let mut w2 = f.s.new_window_session().unwrap();
        w2.run_command("new_file", &Value::Null);
        w2.run_command("insert", &json!({"characters": "x"}));
        // new_file always adds a tab (commit 7), next to the starting untitled one.
        assert_eq!(w2.doc_ids().len(), 2, "new_file adds a tab");
        // Closing it asks nothing without dialogs and requests the close.
        w2.run_command("close_window", &Value::Null);
        assert!(w2.exit_requested());
        // The first window is unaffected and keeps working.
        assert!(!f.s.exit_requested());
        f.s.run_command("select_all", &Value::Null);
        assert_eq!(f.s.doc.view().selection().iter().next().unwrap().size(), 5);
    }

    #[test]
    fn a_document_can_move_to_another_window() {
        let mut one = two_files();
        let mut two = one.s.new_window_session().unwrap();
        let ids = one.s.doc_ids();
        one.s.activate(ids[0]);
        one.s.run_command("insert", &json!({"characters": "X"}));
        assert!(matches!(
            one.s.move_doc_to_group(ids[0], &mut two, None, None),
            Some(MoveOutcome::Moved(_))
        ));
        assert_eq!(one.s.doc_ids().len(), 1);
        assert_eq!(one.s.doc.name(), "b.txt");
        assert_eq!(two.doc_ids().len(), 1, "it replaced the pristine untitled");
        assert_eq!(two.doc.name(), "a.txt");
        assert!(two.doc.view().is_dirty(), "unsaved changes travel along");
        assert!(two.doc.view().buffer().text().starts_with("Xalpha"));
        assert!(
            one.s
                .move_doc_to_group(ids[0], &mut two, None, None)
                .is_none(),
            "no longer open here"
        );
    }

    fn names(s: &Session, g: usize) -> Vec<String> {
        s.window().groups[g]
            .sheets
            .iter()
            .map(|&id| s.doc_ref(id).unwrap().name().to_string())
            .collect()
    }

    #[test]
    fn a_moved_tab_lands_in_the_chosen_group_and_index_with_its_state() {
        let mut one = two_files();
        let mut two = one.s.new_window_session().unwrap();
        let c = one.t.path().join("c.txt");
        std::fs::write(&c, "gamma\n").unwrap();
        two.open_path(&c);
        two.run_command("new_file", &Value::Null);
        two.run_command("set_layout", &serde_json::from_str(COLS2).unwrap());
        assert_eq!(names(&two, 0), ["c.txt", "untitled"]);
        // Dirty a.txt, select something, scroll, then move it.
        let a = one.s.doc_ids()[0];
        one.s.activate(a);
        one.s.run_command("insert", &json!({"characters": "X"}));
        one.s.run_command("select_all", &Value::Null);
        one.s.scroll = (0.0, 42.0);
        let out = one.s.move_doc_to_group(a, &mut two, Some(0), Some(1));
        let Some(MoveOutcome::Moved(new_id)) = out else {
            panic!("{out:?}")
        };
        assert_eq!(names(&two, 0), ["c.txt", "a.txt", "untitled"]);
        assert_eq!(two.window().active_group, 0);
        assert_eq!(two.active_id(), new_id);
        assert_eq!(two.doc.name(), "a.txt");
        // Unsaved text, selection, scroll and undo history travelled.
        assert!(two.doc.view().is_dirty());
        assert_eq!(two.doc.view().buffer().text(), "Xalpha\n");
        assert_eq!(two.doc.view().selection().iter().next().unwrap().size(), 7);
        assert_eq!(two.scroll, (0.0, 42.0));
        two.run_command("undo", &Value::Null);
        assert_eq!(two.doc.view().buffer().text(), "alpha\n");
        // The source window lost the tab and shows its neighbour.
        assert_eq!(names(&one.s, 0), ["b.txt"]);
        assert_eq!(one.s.doc.name(), "b.txt");
        // Another one, appended to the other group (right of its selection).
        let b = one.s.doc_ids()[0];
        one.s.move_doc_to_group(b, &mut two, Some(1), None);
        assert_eq!(names(&two, 1), ["b.txt"]);
        assert_eq!(two.window().active_group, 1);
        // The source keeps a window with an untitled tab (the last-tab rule).
        assert_eq!(names(&one.s, 0), ["untitled"]);
        assert!(one.s.doc.is_pristine());
        // A group that does not exist falls back to the focused one.
        let mut three = two.new_window_session().unwrap();
        let x = two.doc_ids()[0];
        two.move_doc_to_group(x, &mut three, Some(9), Some(9));
        assert_eq!(three.doc_ids().len(), 1);
    }

    #[test]
    fn tearing_a_tab_off_fills_a_new_window_with_just_that_document() {
        let mut one = two_files();
        let a = one.s.doc_ids()[0];
        one.s.activate(a);
        one.s.run_command("insert", &json!({"characters": "X"}));
        let mut fresh = one.s.new_window_session().unwrap();
        assert!(fresh.doc.is_pristine());
        assert!(matches!(
            one.s.move_doc_to_group(a, &mut fresh, None, None),
            Some(MoveOutcome::Moved(_))
        ));
        assert_eq!(names(&fresh, 0), ["a.txt"], "the untitled tab was replaced");
        assert!(fresh.doc.view().is_dirty());
        assert_eq!(fresh.doc.view().buffer().text(), "Xalpha\n");
        assert_eq!(names(&one.s, 0), ["b.txt"]);
    }

    #[test]
    fn a_moved_preview_tab_becomes_permanent() {
        let mut one = two_files();
        let c = one.t.path().join("c.txt");
        std::fs::write(&c, "gamma\n").unwrap();
        one.s.open_transient(&c);
        let id = one.s.active_id();
        assert_eq!(one.s.window().transient, Some(id));
        let mut two = one.s.new_window_session().unwrap();
        let Some(MoveOutcome::Moved(n)) = one.s.move_doc_to_group(id, &mut two, None, None) else {
            panic!()
        };
        assert_eq!(one.s.window().transient, None);
        assert_eq!(two.window().transient, None);
        // A later preview in the new window does not replace it.
        two.open_transient(&one.t.path().join("b.txt"));
        assert!(two.window().contains(n));
        assert_eq!(two.doc_ids().len(), 2);
    }

    #[test]
    fn dropping_a_file_the_target_already_has_focuses_the_existing_tab() {
        let mut one = two_files();
        let mut two = one.s.new_window_session().unwrap();
        let a_path = one.t.path().join("a.txt");
        two.open_path(&a_path);
        two.run_command("new_file", &Value::Null);
        assert_ne!(two.doc.name(), "a.txt");
        let a = one.s.doc_ids()[0];
        // Clean: the dragged copy is dropped, the existing tab selected.
        assert_eq!(
            one.s.move_doc_to_group(a, &mut two, None, None),
            Some(MoveOutcome::Merged)
        );
        assert_eq!(two.doc.name(), "a.txt");
        assert_eq!(two.doc_ids().len(), 2, "no duplicate");
        assert_eq!(names(&one.s, 0), ["b.txt"]);
        // Dirty: nothing is lost, both stay, the target says so.
        let mut three = one.s.new_window_session().unwrap();
        three.open_path(&a_path);
        let mut four = one.s.new_window_session().unwrap();
        four.open_path(&a_path);
        three.run_command("insert", &json!({"characters": "Z"}));
        let id = three.active_id();
        assert_eq!(
            three.move_doc_to_group(id, &mut four, None, None),
            Some(MoveOutcome::KeptBoth)
        );
        assert_eq!(three.doc.view().buffer().text(), "Zalpha\n");
        assert_eq!(four.doc.view().buffer().text(), "alpha\n");
        assert!(
            four.take_messages()
                .iter()
                .any(|m| m.contains("already open"))
        );
    }
}
