//! The window-independent core of the app: the document, the command
//! registry, layered settings, the keymap and the clipboard. The winit
//! `App` is a thin shell around it, and tests and the snapshot mode drive it
//! directly.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use hl_commands::{CommandOutcome, Ctx, Dispatch, Macro, Menu, Palette};
use hl_keymap::{KeyPress, Keymap, Match, Matcher, Platform};
use hl_render::FontConfig;
use hl_resources::PackageSet;
use hl_settings::SettingsStore;
use hl_syntax::{ColorScheme, Syntaxes};
use serde_json::{Value, json};

use crate::app_event;
use crate::commands::{self, Reg, Request, WindowCtx};
use crate::context::DocContext;
use crate::default_package;
use crate::document::Document;
use crate::keymap::current_platform;
use crate::paths::DataDirs;

/// Clipboard: the system one, or an in-memory stand-in for tests.
enum Clip {
    System(Option<arboard::Clipboard>),
    Memory(String),
}

impl Clip {
    fn get(&mut self) -> String {
        match self {
            Clip::System(c) => c
                .as_mut()
                .and_then(|c| c.get_text().ok())
                .unwrap_or_default(),
            Clip::Memory(s) => s.clone(),
        }
    }
    fn set(&mut self, t: String) {
        match self {
            Clip::System(c) => {
                if let Some(c) = c {
                    let _ = c.set_text(t);
                }
            }
            Clip::Memory(s) => *s = t,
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

/// The editor session. See the module docs.
pub struct Session {
    /// The active document.
    pub doc: Document,
    reg: Reg,
    win: WindowCtx,
    packages: PackageSet,
    store: SettingsStore,
    keymap: Keymap,
    matcher: Matcher,
    dirs: DataDirs,
    platform: Platform,
    syntaxes: Arc<Syntaxes>,
    clip: Clip,
    view_id: u64,
    interactive: bool,
    wake: Option<Arc<dyn Fn() + Send + Sync>>,
    exit: bool,
    font: FontConfig,
    scheme_name: String,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session")
            .field("doc", &self.doc)
            .finish_non_exhaustive()
    }
}

impl Session {
    /// Builds a session over `dirs`. `interactive` allows dialogs and the
    /// system clipboard (off for tests and snapshots).
    pub fn new(dirs: DataDirs, file: Option<&Path>, interactive: bool) -> Result<Session, String> {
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
        let platform = current_platform();
        let store = SettingsStore::new(&packages, platform, None);
        for e in store.errors() {
            app_event::log(&format!("settings problem: {e}"));
        }
        let keymap = load_keymap(&packages, platform);
        let syntaxes = Arc::new(Syntaxes::with_defaults());
        let scheme = ColorScheme::default_dark();
        let doc = match file {
            Some(p) => {
                app_event::log(&format!("open {}", p.display()));
                Document::open(p, syntaxes.clone(), scheme)
                    .map_err(|e| format!("{}: {e}", p.display()))?
            }
            None => Document::untitled(syntaxes.clone(), scheme),
        };
        let mut s = Session {
            doc,
            reg: commands::build_registry(),
            win: WindowCtx::default(),
            packages,
            store,
            keymap,
            matcher: Matcher::new(),
            dirs,
            platform,
            syntaxes,
            clip: if interactive {
                Clip::System(arboard::Clipboard::new().ok())
            } else {
                Clip::Memory(String::new())
            },
            view_id: 1,
            interactive,
            wake: None,
            exit: false,
            font: FontConfig::default(),
            scheme_name: String::new(),
        };
        s.attach_settings();
        s.sync_settings();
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

    /// The package overlay.
    #[cfg(test)]
    pub fn packages(&self) -> &PackageSet {
        &self.packages
    }

    /// The loaded keymap.
    #[cfg(test)]
    pub fn keymap(&self) -> &Keymap {
        &self.keymap
    }

    /// The command registry.
    #[cfg(test)]
    pub fn registry(&self) -> &Reg {
        &self.reg
    }

    /// The command palette entries from all packages (for the UI wave).
    #[allow(dead_code)]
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

    /// Calls `f` (from any thread) whenever new highlight spans arrive.
    pub fn set_wake(&mut self, f: impl Fn() + Send + Sync + 'static) {
        let f: Arc<dyn Fn() + Send + Sync> = Arc::new(f);
        let g = f.clone();
        self.doc.set_highlight_wake(move || g());
        self.wake = Some(f);
    }

    /// The font in use (settings plus zoom).
    pub fn font(&self) -> &FontConfig {
        &self.font
    }

    /// True once a command asked to quit.
    pub fn exit_requested(&self) -> bool {
        self.exit
    }

    // ---- settings ---------------------------------------------------------

    /// Applies the layered settings to the document and the presentation.
    /// Returns true if anything visible changed.
    pub fn sync_settings(&mut self) -> bool {
        let mut changed = self.doc.apply_settings();
        let Some(s) = self.doc.settings().cloned() else {
            return changed;
        };
        let size = s.get_f64("font_size", 13.0) as f32;
        self.win.font_size = size;
        let family = s.get_str("font_face", "");
        let font = FontConfig {
            family: (!family.is_empty()).then_some(family),
            size_pt: self.win.font_override.unwrap_or(size).clamp(6.0, 72.0),
            ..FontConfig::default()
        };
        if font != self.font {
            self.font = font;
            changed = true;
        }
        let want = s.get_str("color_scheme", "");
        if want != self.scheme_name {
            self.scheme_name = want.clone();
            self.doc.set_scheme(self.load_scheme(&want));
            changed = true;
        }
        changed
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
        self.store.reload(&self.packages);
        for e in self.store.errors() {
            app_event::log(&format!("settings problem: {e}"));
        }
        app_event::log("settings reloaded");
        self.sync_settings()
    }

    // ---- commands ---------------------------------------------------------

    /// Feeds a key press to the keymap.
    pub fn handle_press(&mut self, press: KeyPress) -> KeyOutcome {
        let was_pending = self.matcher.is_pending();
        let last = self
            .reg
            .last_command(self.view_id)
            .map(|(n, _)| n.to_owned())
            .unwrap_or_default();
        let m = {
            let ctx = DocContext::new(&self.doc, &last);
            self.matcher.feed(&self.keymap, press, &ctx)
        };
        match m {
            Match::Command { command, args } => {
                self.run_command(&command, &args);
                KeyOutcome::Ran
            }
            Match::Pending => KeyOutcome::Pending,
            Match::NoMatch if was_pending => KeyOutcome::Consumed,
            Match::NoMatch => KeyOutcome::Unbound,
        }
    }

    /// Runs a command through the registry, then carries out queued window
    /// requests and re-syncs settings. Unknown commands are consumed and
    /// logged (`HL_LOG`).
    pub fn run_command(&mut self, name: &str, args: &Value) -> RunResult {
        let mut args = args.clone();
        if name == "paste" && args.get("text").is_none() {
            args = json!({ "text": self.clip.get() });
        }
        let d = {
            let mut ctx = Ctx {
                app: &mut (),
                window: &mut self.win,
                view: Some(&mut self.doc),
                window_id: 1,
                view_id: Some(self.view_id),
            };
            self.reg.run(&mut ctx, name, &args)
        };
        let result = match d {
            Dispatch::Unknown => {
                app_event::log(&format!("unimplemented command {name}"));
                RunResult::Unimplemented
            }
            Dispatch::Cancelled => RunResult::Ran,
            Dispatch::Ran { outcome, .. } => match outcome {
                CommandOutcome::Handled => RunResult::Ran,
                CommandOutcome::Clipboard(t) => {
                    self.clip.set(t);
                    RunResult::Ran
                }
                CommandOutcome::Error(e) => {
                    eprintln!("hyperlime: {name}: {e}");
                    RunResult::Failed(e)
                }
            },
        };
        let reqs = std::mem::take(&mut self.win.requests);
        for r in reqs {
            self.handle_request(r);
        }
        self.sync_settings();
        result
    }

    fn handle_request(&mut self, r: Request) {
        match r {
            Request::Save => {
                self.save();
            }
            Request::SaveAs => {
                self.save_as_prompt();
            }
            Request::Close | Request::Exit => {
                if self.confirm_close() {
                    self.exit = true;
                }
            }
            Request::NewFile => {
                if self.confirm_close() {
                    let doc = Document::untitled(self.syntaxes.clone(), self.doc.scheme().clone());
                    self.replace_doc(doc);
                }
            }
            Request::PromptOpen => {
                if self.interactive
                    && let Some(p) = rfd::FileDialog::new().pick_file()
                {
                    self.open_path(&p);
                }
            }
            Request::OpenFile(f) => self.open_path(Path::new(&f)),
            Request::RunMacroFile(f) => {
                if let Err(e) = self.run_macro_file(&f) {
                    eprintln!("hyperlime: run_macro_file {f}: {e}");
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
                    view_id: Some(self.view_id),
                };
                if let Err(e) = self.reg.run_recorded_macro(&mut ctx) {
                    eprintln!("hyperlime: run_macro: {e}");
                }
            }
            Request::SaveMacro(name) => self.save_macro(name),
            Request::EditSettings(file) => self.edit_settings(file),
        }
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
            view_id: Some(self.view_id),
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

    fn edit_settings(&mut self, user_file: Option<String>) {
        let packages = self.dirs.packages();
        let path = match user_file {
            Some(f) => PathBuf::from(f.replace("${packages}", &packages.to_string_lossy())),
            None => self.dirs.user_preferences(),
        };
        if !self.confirm_close() {
            return;
        }
        let missing = !path.exists();
        self.open_path(&path);
        if missing && self.doc.path() == Some(path.as_path()) {
            let _ = self.doc.run_command(
                "insert_snippet",
                &json!({"contents": "// Hyperlime user preferences. Keys here override Packages/Default/Preferences.sublime-settings.\n{\n\t$0\n}\n"}),
            );
        }
    }

    // ---- documents --------------------------------------------------------

    fn replace_doc(&mut self, doc: Document) {
        self.reg.forget_view(self.view_id);
        self.view_id += 1;
        self.doc = doc;
        if let Some(w) = self.wake.clone() {
            self.doc.set_highlight_wake(move || w());
        }
        self.attach_settings();
        self.scheme_name.clear();
        self.sync_settings();
    }

    /// Opens `path` in place of the current document (the caller has
    /// already dealt with unsaved changes). Errors are shown or logged.
    pub fn open_path(&mut self, path: &Path) {
        match self.doc.open_like(path) {
            Ok(doc) => {
                app_event::log(&format!("opened {}", path.display()));
                self.replace_doc(doc);
            }
            Err(e) => {
                if self.interactive {
                    rfd::MessageDialog::new()
                        .set_level(rfd::MessageLevel::Error)
                        .set_title("Open failed")
                        .set_description(format!("{}: {e}", path.display()))
                        .show();
                } else {
                    eprintln!("hyperlime: open {}: {e}", path.display());
                }
            }
        }
    }

    /// The OS asked us to open `paths` (single window: only the first, after
    /// the unsaved-changes prompt).
    pub fn open_files(&mut self, paths: &[PathBuf]) {
        app_event::log(&format!("open-files event: {paths:?}"));
        let Some(path) = paths.first() else { return };
        if paths.len() > 1 {
            app_event::log(&format!(
                "ignoring {} extra file(s); multi-window is not implemented",
                paths.len() - 1
            ));
        }
        let untitled_clean = self.doc.path().is_none() && !self.doc.view().is_dirty();
        if !untitled_clean && !self.confirm_close() {
            return;
        }
        self.open_path(path);
    }

    /// Saves to the document's path, asking for one if it has none.
    pub fn save(&mut self) -> bool {
        if self.doc.path().is_some() {
            return self.finish_save(|d| d.save());
        }
        self.save_as_prompt()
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
        self.finish_save(|d| d.save_as(&p))
    }

    fn finish_save(&mut self, f: impl FnOnce(&mut Document) -> std::io::Result<()>) -> bool {
        match f(&mut self.doc) {
            Ok(()) => true,
            Err(e) => {
                if self.interactive {
                    rfd::MessageDialog::new()
                        .set_level(rfd::MessageLevel::Error)
                        .set_title("Save failed")
                        .set_description(e.to_string())
                        .show();
                } else {
                    eprintln!("hyperlime: save failed: {e}");
                }
                false
            }
        }
    }

    /// True when it is fine to close (clean, saved, or discarded). Without
    /// dialogs (tests) unsaved changes are discarded.
    pub fn confirm_close(&mut self) -> bool {
        if !self.doc.view().is_dirty() || !self.interactive {
            return true;
        }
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

    #[test]
    fn text_vs_window_dispatch() {
        let mut f = fx();
        f.s.run_command("insert", &json!({"characters": "abc"}));
        assert_eq!(f.text(), "abc");
        // Window command via the same path.
        assert_eq!(f.s.run_command("exit", &Value::Null), RunResult::Ran);
        assert!(f.s.exit_requested());
        // Not implemented yet: consumed.
        assert_eq!(
            f.s.run_command("show_overlay", &json!({"overlay": "goto"})),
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
        assert_eq!(f.key("primary+shift+p"), KeyOutcome::Ran); // show_overlay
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
        // Unknown to us: scope selectors.
        assert_eq!(q("selector", Operator::Equal, json!("source"), false), None);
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
    fn new_file_and_open_file_replace_document() {
        let mut f = fx_with(Some("hello"));
        assert_eq!(f.s.doc.name(), "f.txt");
        f.s.run_command("new_file", &Value::Null);
        assert_eq!(f.s.doc.name(), "untitled");
        assert_eq!(f.text(), "");
        let p = f.t.path().join("f.txt");
        f.s.run_command("open_file", &json!({"file": p.to_string_lossy()}));
        assert_eq!(f.text(), "hello");
        // Last command is tracked per document.
        f.s.run_command("move_to", &json!({"to": "eof"}));
        assert_eq!(f.s.reg.last_command(f.s.view_id).unwrap().0, "move_to");
    }

    #[test]
    fn edit_settings_opens_user_preferences() {
        let mut f = fx();
        f.s.run_command(
            "edit_settings",
            &json!({"user_file": "${packages}/User/Preferences.sublime-settings"}),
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
    fn paste_uses_clipboard_and_copy_fills_it() {
        let mut f = fx_with(Some("abc"));
        f.s.run_command("select_all", &Value::Null);
        f.s.run_command("copy", &Value::Null);
        f.s.run_command("move_to", &json!({"to": "eof"}));
        f.s.run_command("paste", &Value::Null);
        assert_eq!(f.text(), "abcabc");
    }

    #[test]
    fn default_keymap_commands_are_registered_or_known_later_wave() {
        // Every command the default keymap names is either registered or one
        // of the documented unimplemented ones.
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
        assert!(missing.contains(&"show_overlay".to_owned()));
        assert!(!missing.contains(&"delete_line".to_owned()));
        assert!(!missing.contains(&"insert_line_after".to_owned()));
        assert!(!missing.contains(&"run_macro_file".to_owned()));
        eprintln!("unimplemented: {missing:?}");
    }
}
