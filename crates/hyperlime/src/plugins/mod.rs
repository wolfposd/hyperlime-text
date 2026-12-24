//! Python plugins: the editor side of the plugin host protocol
//! (`docs/plugin-protocol.md`).
//!
//! [`PluginHost`] runs the host process (`plugin_host/host.py`, embedded in
//! the binary and written to the cache directory), routes commands nothing
//! native handles to it, tells it about editor events ([`watch`]) and serves
//! its API calls ([`api`]) against a [`Workspace`]: the open windows.
//!
//! Handles: a window's id is its [`Session::key`]; a view's id combines the
//! window key and the [`DocId`] (`key << 32 | doc`). Both are unique for the
//! process lifetime. A tab moved to another window gets a new view id.

pub mod api;
mod export_html;
mod files;
pub mod geom;
pub mod watch;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use hl_ipc::{CallError, HostProcess, Incoming, Wake};
use serde_json::{Value, json};

use crate::app_event;
use crate::paths::DataDirs;
use crate::session::Session;
use crate::window::DocId;

/// The open windows, as the plugin API sees them.
pub trait Workspace {
    /// Window keys, most recently focused first.
    fn window_keys(&self) -> Vec<u64>;
    /// The session of window `key`.
    fn session(&mut self, key: u64) -> Option<&mut Session>;
    /// The session of window `key`, read-only.
    fn session_ref(&self, key: u64) -> Option<&Session>;
    /// Runs a command in window `key` (with shell handling where the
    /// implementation has one).
    fn run_command(&mut self, key: u64, name: &str, args: &Value);
    /// Brings window `key` up to date after plugins changed it outside its
    /// own input handling.
    fn touched(&mut self, key: u64) {
        if let Some(s) = self.session(key) {
            s.after_external_edits();
        }
    }
    /// The window UI of window `key` (panels, overlays). `None` where the
    /// implementation only has sessions (see [`SessionWs`]).
    fn shell(&mut self, _key: u64) -> Option<&mut crate::shell::Shell> {
        None
    }
}

/// A one-window workspace over a single session. Used while the session
/// itself calls into the host (command hooks, `on_pre_save`): nested
/// commands then run at session level and the host is not re-entered.
pub struct SessionWs<'a>(pub &'a mut Session);

impl Workspace for SessionWs<'_> {
    fn window_keys(&self) -> Vec<u64> {
        vec![self.0.key()]
    }
    fn session(&mut self, key: u64) -> Option<&mut Session> {
        (key == self.0.key()).then_some(self.0)
    }
    fn session_ref(&self, key: u64) -> Option<&Session> {
        if key == self.0.key() {
            Some(&*self.0)
        } else {
            None
        }
    }
    fn run_command(&mut self, _key: u64, name: &str, args: &Value) {
        self.0.run_command(name, args);
    }
}

/// The app's handle on the running host, shared with every session.
pub type HostRef = std::rc::Rc<std::cell::RefCell<PluginHost>>;

/// A view handle for document `doc` of window `key`.
pub fn view_id(key: u64, doc: DocId) -> u64 {
    (key << 32) | (doc & 0xffff_ffff)
}

/// The window key and document of a view handle.
pub fn split_view_id(id: u64) -> (u64, DocId) {
    (id >> 32, id & 0xffff_ffff)
}

/// Every view handle of `s`, in tab order (HTML sheets are not views).
/// `window.views`: the text sheets of the window. The transient (preview)
/// tab is left out unless `include_transient`, as in Sublime's
/// `Window.views(include_transient=False)`.
pub fn window_view_ids(s: &Session, include_transient: bool) -> Vec<u64> {
    let transient = s.window().transient.filter(|_| !include_transient);
    s.doc_ids()
        .into_iter()
        .filter(|&d| s.is_text_sheet(d) && Some(d) != transient)
        .map(|d| view_id(s.key(), d))
        .collect()
}

/// `sublime` popup flags for `view.show_popup` (values from
/// `plugin_host/sublime.py`, per the public docs).
pub const POPUP_COOPERATE_WITH_AUTO_COMPLETE: u32 = 2;
pub const POPUP_HIDE_ON_MOUSE_MOVE: u32 = 4;
pub const POPUP_HIDE_ON_MOUSE_MOVE_AWAY: u32 = 8;
pub const POPUP_KEEP_ON_SELECTION_MODIFIED: u32 = 16;
pub const POPUP_HIDE_ON_CHARACTER_EVENT: u32 = 32;

/// `sublime.HOVER_*` zones for the `on_hover` event.
pub const HOVER_TEXT: u8 = 1;
pub const HOVER_GUTTER: u8 = 2;
pub const HOVER_MARGIN: u8 = 3;

/// How long the mouse must rest over the text before `on_hover` fires.
pub const HOVER_DELAY: Duration = Duration::from_millis(300);

/// How long the editor waits for the host.
pub const RUN_TIMEOUT: Duration = Duration::from_secs(5);
/// Waits on the typing path (`on_query_context`, `on_text_command`).
pub const FAST_TIMEOUT: Duration = Duration::from_millis(200);
const INIT_TIMEOUT: Duration = Duration::from_secs(30);

/// Plugin command names by kind, as the host last reported them.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct PluginCommands {
    pub text: BTreeSet<String>,
    pub window: BTreeSet<String>,
    pub application: BTreeSet<String>,
}

impl PluginCommands {
    fn from_params(p: &Value) -> Self {
        let set = |k: &str| -> BTreeSet<String> {
            p.get(k)
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default()
        };
        PluginCommands {
            text: set("text"),
            window: set("window"),
            application: set("application"),
        }
    }

    /// The kind of plugin command `name`, if there is one.
    pub fn kind_of(&self, name: &str) -> Option<&'static str> {
        if self.text.contains(name) {
            Some("text")
        } else if self.window.contains(name) {
            Some("window")
        } else if self.application.contains(name) {
            Some("application")
        } else {
            None
        }
    }
}

/// Editor-side state the API needs between calls.
#[derive(Debug, Default)]
pub struct ApiState {
    /// The text commands currently running, the innermost last.
    edits: Vec<OpenEdit>,
    next_token: u64,
    /// Windows whose documents plugins touched (need
    /// [`Session::after_external_edits`]).
    pub touched: BTreeSet<u64>,
    /// `load_settings` handles kept alive (see [`api`]).
    named: api::NamedCache,
    /// The index of the host whose request is being served: it owns the
    /// side panels and outline providers the request creates.
    pub host: usize,
}

/// A running text command that may edit `view` with `token`.
#[derive(Debug, Clone, Copy)]
struct OpenEdit {
    token: u64,
    view: u64,
    /// Started by the host itself (`command.begin`): the editor serves the
    /// host until it says `command.end`.
    by_host: bool,
    /// It opened the view's undo group, so it also closes it.
    own_group: bool,
}

impl ApiState {
    fn new_token(&mut self) -> u64 {
        self.next_token += 1;
        self.next_token
    }

    /// Accepts edits of `view` until [`close_edit`](Self::close_edit).
    fn open_edit(&mut self, view: u64, by_host: bool, own_group: bool) -> u64 {
        let token = self.new_token();
        self.edits.push(OpenEdit {
            token,
            view,
            by_host,
            own_group,
        });
        token
    }

    fn close_edit(&mut self, token: u64) -> Option<OpenEdit> {
        let i = self.edits.iter().position(|e| e.token == token)?;
        Some(self.edits.remove(i))
    }

    /// Makes `(token, view)` the only running text command.
    #[cfg(test)]
    fn set_edit(&mut self, edit: Option<(u64, u64)>) {
        self.edits = edit
            .map(|(token, view)| OpenEdit {
                token,
                view,
                by_host: false,
                own_group: false,
            })
            .into_iter()
            .collect();
    }

    fn may_edit(&self, token: u64, view: u64) -> bool {
        self.edits
            .iter()
            .any(|e| e.token == token && e.view == view)
    }
}

/// The kind of a command input handler (`TextInputHandler` / `ListInputHandler`
/// / `BackInputHandler`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputHandlerKind {
    Text,
    List,
    /// Pops back to the previous argument of the chain.
    Back,
}

/// A plugin command's `input()` handler, as the host described it (the
/// `input` field of a `command.query` answer). The handler object stays alive
/// in the host under `id`, driven by [`PluginHost::input_call_doc`].
#[derive(Debug, Clone, PartialEq)]
pub struct InputHandlerInfo {
    /// The host-side id of the live handler object.
    pub id: u64,
    /// The arg key: the handler's `name()`.
    pub name: String,
    pub kind: InputHandlerKind,
    pub placeholder: String,
    pub initial_text: String,
    /// Initial selection ranges in the initial text, as `(a, b)`.
    pub initial_selection: Vec<(usize, usize)>,
    /// The command's `input_description()`: the palette's initial breadcrumb.
    pub description: String,
}

impl InputHandlerInfo {
    /// Parses the `input` field of a `command.query` answer; `None` when the
    /// command has no input handler for the queried args.
    pub fn from_value(v: &Value) -> Option<InputHandlerInfo> {
        let id = v.get("id")?.as_u64()?;
        let name = v.get("name")?.as_str()?.to_owned();
        let kind = match v.get("type").and_then(Value::as_str) {
            Some("list") => InputHandlerKind::List,
            Some("back") => InputHandlerKind::Back,
            _ => InputHandlerKind::Text,
        };
        let initial_selection = v
            .get("initial_selection")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|e| {
                        let pair = e.as_array()?;
                        Some((
                            pair.first()?.as_u64()? as usize,
                            pair.get(1)?.as_u64()? as usize,
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default();
        Some(InputHandlerInfo {
            id,
            name,
            kind,
            placeholder: v
                .get("placeholder")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
            initial_text: v
                .get("initial_text")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
            initial_selection,
            description: v
                .get("command_description")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
        })
    }
}

/// What the host's `on_text_command` / `on_window_command` listeners decided
/// for a command about to run.
#[derive(Debug, Clone, PartialEq)]
pub enum CommandRewrite {
    /// No listener answered (or the host is down/slow): run as-is.
    Unchanged,
    /// Run this command instead (same scope as the original).
    Replace(String, Value),
    /// Run nothing.
    Cancel,
}

/// Which packages a host process runs, by the Python they ask for in their
/// `.python-version` file (see `sublime_plugin.configure_host`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// Everything: the editor has a single Python.
    All,
    /// Packages for Python 3.8 and older, and those without a version.
    Legacy,
    /// Packages that ask for Python 3.9 or newer.
    Modern,
}

impl Role {
    fn name(self) -> &'static str {
        match self {
            Role::All => "all",
            Role::Legacy => "legacy",
            Role::Modern => "modern",
        }
    }
}

/// The host index in the high bits of the ids a host hands out (callback
/// tokens, input handler ids): `sublime.HOST_ID_SHIFT`.
const HOST_ID_SHIFT: u32 = 40;

/// Which host handed out `id` (its index in [`PluginHost`]'s hosts).
fn host_of_id(id: u64) -> usize {
    (id >> HOST_ID_SHIFT) as usize
}

/// One plugin host process and what the editor knows about it.
struct Proc {
    role: Role,
    interpreter: String,
    proc: Option<HostProcess>,
    commands: PluginCommands,
    /// Base names of the `on_*` handlers any of its listeners implements, as
    /// the host last reported them (see `commands.changed` /
    /// `plugins.load_all`).
    hooks: BTreeSet<String>,
    /// When the host died; it is restarted once, a second later.
    died: Option<Instant>,
    restarted: bool,
}

impl Proc {
    fn new(role: Role, interpreter: String) -> Proc {
        Proc {
            role,
            interpreter,
            proc: None,
            commands: PluginCommands::default(),
            hooks: BTreeSet::new(),
            died: None,
            restarted: false,
        }
    }

    fn is_up(&mut self) -> bool {
        self.proc.as_mut().is_some_and(HostProcess::is_running)
    }
}

/// The plugin hosts, if any are running, plus what the editor knows about
/// them. With one Python there is one host (it runs every package); with a
/// second, newer one there are two: packages whose `.python-version` asks
/// for 3.9 or newer run on the newer one, all others on the first. Commands
/// go to the host that owns them, events go to all, answers of the hosts are
/// merged.
pub struct PluginHost {
    procs: Vec<Proc>,
    /// The commands of all hosts together.
    commands: PluginCommands,
    /// The hooks of all hosts together.
    hooks: BTreeSet<String>,
    pub api: ApiState,
    watch: watch::Watcher,
    dirs: DataDirs,
    wake: Wake,
    /// Packages that ask for a newer Python than the one running them (set
    /// while there is no newer one).
    newer_wanted: Vec<String>,
}

impl std::fmt::Debug for PluginHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PluginHost")
            .field("hosts", &self.procs.len())
            .field("commands", &self.commands)
            .finish_non_exhaustive()
    }
}

/// The Python interpreter: `python_interpreter` from the preferences, else
/// `$HL_PYTHON`, else the Python 3.8 "Install Python" downloaded
/// (`installed`, see [`crate::python_install::installed`]), else the Python
/// that ships with the app, else `python3`.
pub fn interpreter(setting: Option<&str>, installed: Option<PathBuf>) -> String {
    setting
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| std::env::var("HL_PYTHON").ok().filter(|s| !s.is_empty()))
        .or_else(|| installed.map(|p| p.to_string_lossy().into_owned()))
        .or_else(|| {
            let exe = std::env::current_exe().ok()?;
            bundled_interpreter(&exe).map(|p| p.to_string_lossy().into_owned())
        })
        .unwrap_or_else(|| "python3".to_owned())
}

/// The interpreter for packages that ask for Python 3.9 or newer, if there
/// is one: `python_interpreter_modern` from the preferences, else
/// `$HL_PYTHON_MODERN`, else the Python 3.15 "Install Python" downloaded.
/// An interpreter set by hand for everything (`explicit_legacy`:
/// `python_interpreter` or `$HL_PYTHON`) keeps running everything unless the
/// newer one is set by hand too.
pub fn modern_interpreter(
    setting: Option<&str>,
    env: Option<String>,
    explicit_legacy: bool,
    installed: Option<PathBuf>,
) -> Option<String> {
    setting
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or(env.filter(|s| !s.is_empty()))
        .or_else(|| {
            installed
                .filter(|_| !explicit_legacy)
                .map(|p| p.to_string_lossy().into_owned())
        })
}

/// The interpreters the plugin hosts run on: the one for older packages
/// and, if there is one, the one for newer packages. `setting` and
/// `modern_setting` are `python_interpreter` and `python_interpreter_modern`
/// from the preferences; `local` is the data folder's `Local`, where
/// "Install Python" puts its Pythons.
pub fn choose_interpreters(
    setting: &str,
    modern_setting: &str,
    local: &Path,
) -> (String, Option<String>) {
    use crate::python_install::{Version, installed};
    let env = |k: &str| std::env::var(k).ok().filter(|s| !s.is_empty());
    let explicit = !setting.is_empty() || env("HL_PYTHON").is_some();
    (
        interpreter(Some(setting), installed(local, Version::V3_8)),
        modern_interpreter(
            Some(modern_setting),
            env("HL_PYTHON_MODERN"),
            explicit,
            installed(local, Version::V3_15),
        ),
    )
}

/// The Python 3.8 that packages are built next to, if there is one: in a
/// macOS app bundle (`Contents/MacOS/hyperlime` -> `Contents/Resources/python`)
/// or beside the executable (`python/`, for portable builds).
fn bundled_interpreter(exe: &Path) -> Option<PathBuf> {
    let dir = exe.parent()?;
    let bin = Path::new("python").join("bin").join("python3.8");
    [dir.join("../Resources").join(&bin), dir.join(&bin)]
        .into_iter()
        .find(|p| p.is_file())
}

impl PluginHost {
    /// A host that isn't running yet, running every package on `interpreter`;
    /// [`start`](Self::start) launches it.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn new(dirs: DataDirs, interpreter: String, wake: Wake) -> PluginHost {
        PluginHost::with_modern(dirs, interpreter, None, wake)
    }

    /// Like [`new`](Self::new), with a second interpreter for the packages
    /// that ask for Python 3.9 or newer (`interpreter` then runs the others).
    pub fn with_modern(
        dirs: DataDirs,
        interpreter: String,
        modern: Option<String>,
        wake: Wake,
    ) -> PluginHost {
        PluginHost {
            procs: Self::procs_for(interpreter, modern),
            commands: PluginCommands::default(),
            hooks: BTreeSet::new(),
            api: ApiState::default(),
            watch: watch::Watcher::default(),
            dirs,
            wake,
            newer_wanted: Vec::new(),
        }
    }

    fn procs_for(legacy: String, modern: Option<String>) -> Vec<Proc> {
        match modern {
            None => vec![Proc::new(Role::All, legacy)],
            Some(m) => vec![Proc::new(Role::Legacy, legacy), Proc::new(Role::Modern, m)],
        }
    }

    /// True while every host process is up.
    pub fn is_running(&mut self) -> bool {
        self.procs.iter_mut().all(Proc::is_up)
    }

    /// The plugin commands the hosts reported.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn commands(&self) -> &PluginCommands {
        &self.commands
    }

    /// The packages that ask for a newer Python than the one running them,
    /// as the last package load reported them. Empty once a newer Python
    /// runs them.
    pub fn wants_newer_python(&self) -> &[String] {
        &self.newer_wanted
    }

    /// True when a second host runs the packages that ask for a newer Python.
    pub fn has_modern(&self) -> bool {
        self.procs.iter().any(|p| p.role == Role::Modern)
    }

    /// The commands and hooks of all hosts together again.
    fn merge(&mut self) {
        let mut commands = PluginCommands::default();
        let mut hooks = BTreeSet::new();
        for p in &self.procs {
            commands.text.extend(p.commands.text.iter().cloned());
            commands.window.extend(p.commands.window.iter().cloned());
            commands
                .application
                .extend(p.commands.application.iter().cloned());
            hooks.extend(p.hooks.iter().cloned());
        }
        self.commands = commands;
        self.hooks = hooks;
    }

    /// The host that owns plugin command `name`, and its kind.
    fn locate(&self, name: &str) -> Option<(usize, &'static str)> {
        self.procs
            .iter()
            .enumerate()
            .find_map(|(i, p)| Some((i, p.commands.kind_of(name)?)))
    }

    /// Takes what a package load told about host `i`: its hooks and, for a
    /// host that runs everything, the packages that wanted a newer Python.
    fn apply_load_result(&mut self, i: usize, r: &Value) {
        let Some(p) = self.procs.get_mut(i) else {
            return;
        };
        p.hooks = hooks_of(r);
        if p.role == Role::All
            && let Some(list) = r.get("wants_newer").and_then(Value::as_array)
        {
            self.newer_wanted = list
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect();
        }
        self.merge();
    }

    /// Writes the host's Python files, spawns the hosts, initialises them
    /// and loads every plugin. Errors are logged; the editor works without
    /// plugins.
    pub fn start(&mut self, ws: &mut dyn Workspace) {
        for i in 0..self.procs.len() {
            self.start_one(ws, i);
        }
        self.merge();
    }

    fn start_one(&mut self, ws: &mut dyn Workspace, i: usize) {
        if let Err(e) = self.try_start(ws, i) {
            app_event::log(&format!("plugin host: {e}"));
            self.procs[i].proc = None;
        }
    }

    fn try_start(&mut self, ws: &mut dyn Workspace, i: usize) -> Result<(), String> {
        let dir = files::install(&self.dirs.cache().join("plugin_host"))
            .map_err(|e| format!("installing host files: {e}"))?;
        let interpreter = self.procs[i].interpreter.clone();
        let mut cmd = Command::new(&interpreter);
        cmd.arg("-u").arg(dir.join("host.py")).current_dir(&dir);
        let log: Arc<dyn Fn(&str) + Send + Sync> = Arc::new(|l: &str| {
            // The console shows plugin output as it is (like Sublime's).
            crate::console::push(l);
            app_event::log_target(&format!("plugin: {l}"));
        });
        let proc = HostProcess::spawn(cmd, self.wake.clone(), log)
            .map_err(|e| format!("starting {interpreter}: {e}"))?;
        app_event::log(&format!(
            "plugin host {i} ({}) started (pid {}, {interpreter})",
            self.procs[i].role.name(),
            proc.pid()
        ));
        self.procs[i].proc = Some(proc);
        self.call_on(ws, i, "host.init", self.init_params(i), INIT_TIMEOUT)
            .map_err(|e| format!("host.init: {e}"))?;
        let r = self
            .call_on(ws, i, "plugins.load_all", json!({}), INIT_TIMEOUT)
            .map_err(|e| format!("plugins.load_all: {e}"))?;
        log_load_result(&r);
        self.apply_load_result(i, &r);
        self.watch.reset(ws);
        Ok(())
    }

    fn init_params(&self, i: usize) -> Value {
        json!({
            "packages_path": self.dirs.packages(),
            "installed_packages_path": self.dirs.installed(),
            "cache_path": self.dirs.cache(),
            "user_dir": self.dirs.user(),
            "executable_path": std::env::current_exe()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default(),
            "platform": platform_name(),
            "arch": arch_name(),
            "version": 4200,
            "channel": "stable",
            "host_index": i,
            "python_role": self.procs[i].role.name(),
        })
    }

    /// Sends a request to host `i` and serves its API calls until it
    /// answers.
    fn call_on(
        &mut self,
        ws: &mut dyn Workspace,
        i: usize,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, CallError> {
        let Some(Proc {
            proc,
            commands,
            hooks,
            ..
        }) = self.procs.get_mut(i)
        else {
            return Err(CallError::Closed);
        };
        let Some(proc) = proc.as_mut() else {
            return Err(CallError::Closed);
        };
        self.api.host = i;
        let api = &mut self.api;
        let r = proc.peer.call(method, params, timeout, &mut |m, p| {
            api::serve(ws, api, m, p)
        });
        if let Err(e) = &r {
            app_event::log(&format!("plugin host {method}: {e}"));
        }
        // Notifications that arrived meanwhile (commands.changed, log).
        for inc in proc.peer.poll() {
            handle_incoming(ws, api, commands, hooks, &mut proc.peer, inc);
        }
        if timeout >= RUN_TIMEOUT && matches!(r, Err(CallError::Timeout)) {
            // It had its time already.
            api::end_host_edits(ws, api);
        }
        finish_host_commands(ws, api, commands, hooks, &mut proc.peer);
        self.merge();
        r
    }

    /// Sends a notification to every host (no answer). Ignored while they
    /// are down.
    pub fn notify(&mut self, method: &str, params: Value) {
        for p in &mut self.procs {
            if let Some(h) = p.proc.as_mut() {
                let _ = h.peer.notify(method, params.clone());
            }
        }
    }

    /// Sends a notification to host `i`.
    fn notify_on(&mut self, i: usize, method: &str, params: Value) {
        if let Some(h) = self.procs.get_mut(i).and_then(|p| p.proc.as_mut()) {
            let _ = h.peer.notify(method, params);
        }
    }

    /// Serves whatever the hosts sent outside calls (async API calls,
    /// command list updates), and restarts a dead host once. Call when the
    /// reader thread woke the event loop and from time to time.
    pub fn poll(&mut self, ws: &mut dyn Workspace) {
        self.flush_callbacks(ws);
        let mut restart = Vec::new();
        for (i, p) in self.procs.iter_mut().enumerate() {
            let Proc {
                proc,
                commands,
                hooks,
                died,
                restarted,
                ..
            } = p;
            if let Some(h) = proc.as_mut() {
                for inc in h.peer.poll() {
                    self.api.host = i;
                    handle_incoming(ws, &mut self.api, commands, hooks, &mut h.peer, inc);
                }
                finish_host_commands(ws, &mut self.api, commands, hooks, &mut h.peer);
                for g in h.peer.take_garbage() {
                    app_event::log(&format!("plugin host (stdout): {g}"));
                }
                if h.peer.is_closed() || !h.is_running() {
                    app_event::log(&format!("plugin host {i} exited"));
                    *proc = None;
                    *commands = PluginCommands::default();
                    hooks.clear();
                    *died = Some(Instant::now());
                    // The new host knows none of the old one's panels.
                    for key in ws.window_keys() {
                        if let Some(sh) = ws.shell(key) {
                            sh.drop_plugin_panels(i);
                        }
                    }
                }
            } else if let Some(t) = *died
                && !*restarted
                && t.elapsed() >= Duration::from_secs(1)
            {
                *restarted = true;
                *died = None;
                restart.push(i);
            }
        }
        for i in restart {
            self.start_one(ws, i);
        }
        self.merge();
    }

    /// Runs plugin command `name` if a host has one by that name. `key` /
    /// `doc` say which window and view it runs in. The hosts'
    /// `on_text_command` / `on_window_command` listeners may rewrite or
    /// cancel it first, and `on_post_*_command` is told afterwards. Returns
    /// false if it isn't a plugin command (the caller logs it as
    /// unimplemented).
    pub fn run_command(
        &mut self,
        ws: &mut dyn Workspace,
        key: u64,
        doc: Option<DocId>,
        name: &str,
        args: &Value,
    ) -> bool {
        let Some((mut host, kind)) = self.locate(name) else {
            return false;
        };
        let mut kind = kind.to_owned();
        let mut name = name.to_owned();
        let mut args = args.clone();
        match self.before_command(ws, &kind, key, doc, &name, &args) {
            CommandRewrite::Unchanged => {}
            CommandRewrite::Replace(n, a) => {
                if let Some((h, k)) = self.locate(&n) {
                    host = h;
                    kind = k.to_owned();
                    name = n;
                    args = a;
                } else {
                    // Rewritten to a command we don't host: run it natively.
                    ws.run_command(key, &n, &a);
                    self.post_command(&kind, key, doc, &n, &a);
                    return true;
                }
            }
            CommandRewrite::Cancel => return true,
        }
        let view = doc.map(|d| view_id(key, d)).unwrap_or(0);
        let mut params = json!({
            "kind": kind,
            "name": name,
            "args": args,
            "window_id": key,
            "view_id": view,
        });
        let token = (kind == "text").then(|| self.api.open_edit(view, false, true));
        if let Some(t) = token {
            params["edit_token"] = json!(t);
            if let Some(d) = doc
                && let Some(doc) = ws.session(key).and_then(|s| s.document_mut(d))
            {
                doc.view_mut().begin_edit(&name);
            }
        }
        let r = self.call_on(ws, host, "command.run", params, RUN_TIMEOUT);
        if let Some(t) = token {
            self.api.close_edit(t);
            if let Some(d) = doc
                && let Some(doc) = ws.session(key).and_then(|s| s.document_mut(d))
            {
                doc.view_mut().end_edit();
            }
            self.api.touched.insert(key);
        }
        if let Err(e) = r {
            app_event::log(&format!("plugin command {name}: {e}"));
        }
        self.post_command(&kind, key, doc, &name, &args);
        true
    }

    /// True if some listener implements the `on_*` handler `name` (as the
    /// hosts reported in `plugins.load_all` / `commands.changed`).
    pub fn has_hook(&self, name: &str) -> bool {
        self.hooks.contains(name)
    }

    /// `event.on_text_command` / `event.on_window_command` for a command
    /// about to run (`kind` is `"text"` or `"window"`), with the fast
    /// timeout, asked of each host with such a listener until one rewrites
    /// or cancels the command. The hosts' API calls meanwhile are served
    /// through `ws`; where that has no window UI (a hook asked from within the
    /// session), what plugins ask for on their own, from a timer or another
    /// thread, waits for the next [`poll`](Self::poll).
    pub fn before_command(
        &mut self,
        ws: &mut dyn Workspace,
        kind: &str,
        key: u64,
        doc: Option<DocId>,
        name: &str,
        args: &Value,
    ) -> CommandRewrite {
        let (event, method) = match kind {
            "text" => ("on_text_command", "event.on_text_command"),
            "window" => ("on_window_command", "event.on_window_command"),
            _ => return CommandRewrite::Unchanged,
        };
        let view = doc.map(|d| view_id(key, d)).unwrap_or(0);
        let params = json!({
            "view_id": view,
            "window_id": key,
            "name": name,
            "args": args,
        });
        let restricted = ws.shell(key).is_none();
        for (i, p) in self.procs.iter_mut().enumerate() {
            if !p.hooks.contains(event) {
                continue;
            }
            let Some(proc) = p.proc.as_mut() else {
                continue;
            };
            self.api.host = i;
            let api = &mut self.api;
            let serve = &mut |m: &str, p| api::serve(ws, api, m, p);
            let r = if restricted {
                proc.peer
                    .call_nested_only(method, params.clone(), FAST_TIMEOUT, serve)
            } else {
                proc.peer.call(method, params.clone(), FAST_TIMEOUT, serve)
            };
            finish_host_commands(ws, api, &mut p.commands, &mut p.hooks, &mut proc.peer);
            match r {
                Ok(Value::Array(a)) if a.len() == 2 => match a[0].as_str() {
                    Some("") => return CommandRewrite::Cancel,
                    Some(n) => return CommandRewrite::Replace(n.to_owned(), a[1].clone()),
                    None => {}
                },
                Ok(_) => {}
                Err(e) => app_event::log(&format!("{event} {name}: {e}")),
            }
        }
        CommandRewrite::Unchanged
    }

    /// Tells the hosts a command ran (`on_post_text_command` /
    /// `on_post_window_command`, fire-and-forget).
    pub fn post_command(
        &mut self,
        kind: &str,
        key: u64,
        doc: Option<DocId>,
        name: &str,
        args: &Value,
    ) {
        let event = match kind {
            "text" => "on_post_text_command",
            "window" => "on_post_window_command",
            _ => return,
        };
        if !self.has_hook(event) {
            return;
        }
        let mut p = json!({
            "name": event,
            "window_id": key,
            "command": name,
            "args": args,
        });
        if kind == "text" {
            p["view_id"] = json!(doc.map(|d| view_id(key, d)).unwrap_or(0));
        }
        self.notify("event", p);
    }

    /// `command.query` for a plugin command, from a place that only has the
    /// document (palette / menus): the host's API calls meanwhile get
    /// read-only access to that view (like `on_query_context`). `what` is
    /// one of the query names or a list of them.
    #[allow(clippy::too_many_arguments)]
    pub fn query_command_doc(
        &mut self,
        doc: &crate::document::Document,
        view: u64,
        kind: &str,
        key: u64,
        name: &str,
        args: &Value,
        what: &Value,
    ) -> Option<Value> {
        self.query_command_with(view, kind, key, name, args, what, &mut |_api, m, p| {
            api::serve_doc(doc, view, m, p)
        })
    }

    /// Like [`query_command_doc`](Self::query_command_doc), from a place
    /// that has the whole session: the host's API calls may also read that
    /// window (folders, project, views) and settings files, create output
    /// panels and write settings (LSP's inlay-hint command does that from
    /// `is_enabled`).
    #[allow(clippy::too_many_arguments)]
    pub fn query_command_session(
        &mut self,
        ses: &mut crate::session::Session,
        view: u64,
        kind: &str,
        name: &str,
        args: &Value,
        what: &Value,
    ) -> Option<Value> {
        self.query_command_with(view, kind, ses.key(), name, args, what, &mut |api, m, p| {
            api::serve_session(ses, api, view, m, p)
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn query_command_with(
        &mut self,
        view: u64,
        kind: &str,
        key: u64,
        name: &str,
        args: &Value,
        what: &Value,
        serve: &mut dyn FnMut(&mut ApiState, &str, Value) -> api::R,
    ) -> Option<Value> {
        let (host, _) = self.locate(name)?;
        let proc = self.procs[host].proc.as_mut()?;
        let api = &mut self.api;
        let params = json!({
            "kind": kind,
            "name": name,
            "args": args,
            "window_id": key,
            "view_id": view,
            "what": what,
        });
        match proc
            .peer
            .call_nested_only("command.query", params, FAST_TIMEOUT, &mut |m, p| {
                serve(api, m, p)
            }) {
            Ok(v) => Some(v),
            Err(e) => {
                app_event::log(&format!("command.query {name}: {e}"));
                None
            }
        }
    }

    /// `command.query` with `what: "input"` for a plugin command, from a
    /// place that only has the document (the palette): the command's
    /// `input(args)` runs in the host and, when it returns a handler, the
    /// answer is its descriptor (see [`InputHandlerInfo`]). `None` when the
    /// command has no input handler, the host is down or slow.
    pub fn query_input_doc(
        &mut self,
        doc: &crate::document::Document,
        view: u64,
        kind: &str,
        key: u64,
        name: &str,
        args: &Value,
    ) -> Option<InputHandlerInfo> {
        let r = self.query_command_doc(doc, view, kind, key, name, args, &json!("input"))?;
        InputHandlerInfo::from_value(&r)
    }

    /// `input.call {id, method, arg}`: drives a live input handler in the
    /// host that made it (its index is in the id's high bits): list_items /
    /// preview / validate / confirm / next / cancel / drop / ...; see
    /// `docs/plugin-protocol.md`. `fast` uses the [`FAST_TIMEOUT`] (for
    /// `preview` / `validate` on the typing path), else [`RUN_TIMEOUT`].
    /// While it waits, the host's API calls get read-only access to `doc`
    /// (like `on_query_context`). `None` on error/timeout.
    pub fn input_call_doc(
        &mut self,
        doc: &crate::document::Document,
        view: u64,
        id: u64,
        method: &str,
        arg: &Value,
        fast: bool,
    ) -> Option<Value> {
        let proc = self.procs.get_mut(host_of_id(id))?.proc.as_mut()?;
        let params = json!({"id": id, "method": method, "arg": arg});
        let timeout = if fast { FAST_TIMEOUT } else { RUN_TIMEOUT };
        match proc
            .peer
            .call_nested_only("input.call", params, timeout, &mut |m, p| {
                api::serve_doc(doc, view, m, p)
            }) {
            Ok(v) => Some(v),
            Err(e) => {
                app_event::log(&format!("input.call {method}: {e}"));
                None
            }
        }
    }

    /// `event.on_pre_save` for document `doc_id` of window `key`, as a
    /// request with [`RUN_TIMEOUT`] to every host with such a listener: the
    /// host runs `on_pre_save` (and waits for `on_pre_save_async`) and may
    /// edit the buffer through the `edit_token` issued here — the edit is
    /// what gets saved. Skipped entirely when no listener implements
    /// `on_pre_save`.
    pub fn pre_save_doc(&mut self, key: u64, doc_id: DocId, doc: &mut crate::document::Document) {
        if !self.has_hook("on_pre_save") {
            return;
        }
        let view = view_id(key, doc_id);
        let token = self.api.open_edit(view, false, true);
        let params = json!({
            "view_id": view,
            "window_id": key,
            "edit_token": token,
        });
        doc.view_mut().begin_edit("on_pre_save");
        for p in &mut self.procs {
            if !p.hooks.contains("on_pre_save") {
                continue;
            }
            let Some(proc) = p.proc.as_mut() else {
                continue;
            };
            let api = &mut self.api;
            let r = proc.peer.call_nested_only(
                "event.on_pre_save",
                params.clone(),
                RUN_TIMEOUT,
                &mut |m, p| api::serve_doc_mut(doc, view, api, m, p),
            );
            if let Err(e) = r {
                app_event::log(&format!("on_pre_save: {e}"));
            }
        }
        self.api.close_edit(token);
        doc.view_mut().end_edit();
        self.api.touched.insert(key);
    }

    /// `on_query_context`: asks plugins about keymap context `key` for view
    /// `view` (`doc`), the hosts one after the other until one knows it.
    /// `None` if no plugin knows the key, the hosts are down or slow
    /// ([`FAST_TIMEOUT`]). Plugins may only read the view meanwhile.
    #[allow(clippy::too_many_arguments)]
    pub fn query_context(
        &mut self,
        view: u64,
        doc: &crate::document::Document,
        key: &str,
        op: hl_keymap::Operator,
        operand: &Value,
        match_all: bool,
    ) -> Option<bool> {
        let op = match op {
            hl_keymap::Operator::Equal => 0,
            hl_keymap::Operator::NotEqual => 1,
            hl_keymap::Operator::RegexMatch => 2,
            hl_keymap::Operator::NotRegexMatch => 3,
            hl_keymap::Operator::RegexContains => 4,
            hl_keymap::Operator::NotRegexContains => 5,
        };
        let params = json!({
            "view_id": view,
            "key": key,
            "operator": op,
            "operand": operand,
            "match_all": match_all,
        });
        for p in &mut self.procs {
            let Some(proc) = p.proc.as_mut() else {
                continue;
            };
            let r = proc.peer.call_nested_only(
                "event.query_context",
                params.clone(),
                FAST_TIMEOUT,
                &mut |m, p| api::serve_doc(doc, view, m, p),
            );
            match r {
                Ok(Value::Bool(b)) => return Some(b),
                Ok(_) => {}
                Err(e) => app_event::log(&format!("on_query_context {key}: {e}")),
            }
        }
        None
    }

    /// `on_query_completions`: asks the plugins `q`, with the
    /// [`FAST_TIMEOUT`], and merges the answers of all hosts. The
    /// `CompletionList`s a plugin fills later arrive as `completions.update`
    /// (see [`Session::plugin_completions_arrived`]); a host that did not
    /// answer in time counts as one of those.
    pub fn query_completions(
        &mut self,
        ws: &mut dyn Workspace,
        q: &crate::session::CompletionQuestion,
    ) -> PluginCompletions {
        let params = json!({
            "view_id": q.view,
            "prefix": q.prefix,
            "locations": q.locations,
            "query_id": q.id,
        });
        let mut all = PluginCompletions::default();
        for i in 0..self.procs.len() {
            let p = &self.procs[i];
            if p.proc.is_none() || !p.hooks.contains("on_query_completions") {
                continue;
            }
            match self.call_on(
                ws,
                i,
                "event.query_completions",
                params.clone(),
                FAST_TIMEOUT,
            ) {
                Ok(v) => {
                    let c = PluginCompletions::from_value(&v);
                    all.items.extend(c.items);
                    all.flags |= c.flags;
                    all.pending += c.pending;
                }
                Err(_) => all.pending += 1,
            }
        }
        all
    }

    /// Asks the plugins what the windows' completion popups wait for.
    fn answer_completions(&mut self, ws: &mut dyn Workspace) {
        for key in ws.window_keys() {
            let Some(q) = ws.session(key).and_then(Session::take_completion_question) else {
                continue;
            };
            let c = self.query_completions(ws, &q);
            // Nothing yet, but a list is on its way: keep what is shown.
            if c.items.is_empty() && c.pending > 0 {
                continue;
            }
            if let Some(s) = ws.session(key)
                && s.plugin_completions_arrived(q.id, c.items, c.flags)
            {
                ws.touched(key);
            }
        }
    }

    /// Sends the windows' queued panel callbacks (quick panel / input panel
    /// results) to the host that registered each (its index is in the
    /// token's high bits) as `callback` notifications. Called from the event
    /// loop, never while serving a request.
    fn flush_callbacks(&mut self, ws: &mut dyn Workspace) {
        if self.procs.iter().all(|p| p.proc.is_none()) {
            return;
        }
        for key in ws.window_keys() {
            let Some(sh) = ws.shell(key) else { continue };
            for (token, args) in sh.take_plugin_callbacks() {
                self.notify_on(
                    host_of_id(token),
                    "callback",
                    json!({ "token": token, "args": args }),
                );
            }
        }
    }

    /// After input: brings touched windows up to date and tells the hosts
    /// what changed since last time (see [`watch`]).
    pub fn after_input(&mut self, ws: &mut dyn Workspace) {
        self.flush_callbacks(ws);
        for key in std::mem::take(&mut self.api.touched) {
            ws.touched(key);
        }
        if self.procs.iter().all(|p| p.proc.is_none()) {
            return;
        }
        let mut reload = Vec::new();
        for ev in self.watch.diff(ws) {
            if ev["name"] == "on_post_save"
                && let Some(p) = ev["view_id"]
                    .as_u64()
                    .and_then(|id| saved_plugin(ws, id, &self.dirs))
            {
                reload.push(p);
            }
            self.notify("event", ev);
        }
        for p in reload {
            self.reload(ws, &p);
        }
        // After the events: a language server is told about the typed letter
        // before it is asked what may follow.
        self.answer_completions(ws);
    }

    /// Stops the hosts and starts them again on `legacy` (and `modern`, for
    /// the packages that ask for a newer Python), after "Install Python".
    /// True when all of them are up.
    pub fn reconfigure(
        &mut self,
        ws: &mut dyn Workspace,
        legacy: String,
        modern: Option<String>,
    ) -> bool {
        self.shutdown();
        self.procs = Self::procs_for(legacy, modern);
        self.newer_wanted.clear();
        self.merge();
        self.start(ws);
        self.is_running()
    }

    /// Asks the hosts to stop (plugin_unloaded) and kills them after a grace
    /// period.
    pub fn shutdown(&mut self) {
        let mut hosts: Vec<HostProcess> = self
            .procs
            .iter_mut()
            .filter_map(|p| p.proc.take())
            .collect();
        for h in &mut hosts {
            let _ = h.peer.notify("host.shutdown", json!({}));
        }
        for h in &mut hosts {
            h.shutdown(Duration::from_secs(1));
        }
    }

    /// Loads packages that appeared in `Packages` / `Installed Packages`
    /// (and unloads vanished ones) without restarting the hosts. False when
    /// no host is running or a call failed.
    pub fn reconcile(&mut self, ws: &mut dyn Workspace) -> bool {
        let (mut any, mut all) = (false, true);
        for i in 0..self.procs.len() {
            if self.procs[i].proc.is_none() {
                continue;
            }
            match self.call_on(ws, i, "plugins.reconcile", json!({}), INIT_TIMEOUT) {
                Ok(r) => {
                    log_load_result(&r);
                    self.apply_load_result(i, &r);
                    any = true;
                }
                Err(e) => {
                    app_event::log(&format!("plugins.reconcile: {e}"));
                    all = false;
                }
            }
        }
        any && all
    }

    /// Reloads one plugin file after it was saved (the host that runs its
    /// package does; the others ignore it).
    pub fn reload(&mut self, ws: &mut dyn Workspace, path: &Path) {
        for i in 0..self.procs.len() {
            if let Ok(r) =
                self.call_on(ws, i, "plugins.reload", json!({"path": path}), INIT_TIMEOUT)
            {
                log_load_result(&r);
                self.apply_load_result(i, &r);
            }
        }
    }
}

/// The path of view `id` if it is a plugin file (`.py` under `Packages`).
fn saved_plugin(ws: &dyn Workspace, id: u64, dirs: &DataDirs) -> Option<PathBuf> {
    let (k, d) = split_view_id(id);
    let path = ws.session_ref(k)?.document(d)?.path()?.to_path_buf();
    let pk = dirs.packages();
    let under =
        path.starts_with(&pk) || pk.canonicalize().ok().is_some_and(|c| path.starts_with(c));
    (under && path.extension().is_some_and(|e| e == "py")).then_some(path)
}

/// The keymap's fallback for unknown context keys: asks the host (see
/// [`PluginHost::query_context`]). Answers `None` while the host is busy
/// (a key lookup during a plugin call) or gone.
pub fn context_hook(
    host: &std::rc::Rc<std::cell::RefCell<PluginHost>>,
) -> crate::session::ContextHook {
    let weak = std::rc::Rc::downgrade(host);
    std::rc::Rc::new(move |view, doc, key, op, operand, all| {
        let h = weak.upgrade()?;
        let mut h = h.try_borrow_mut().ok()?;
        h.query_context(view, doc, key, op, operand, all)
    })
}

/// `sublime` auto-complete list flags (`CompletionList.flags`, the second
/// item of an `(items, flags)` answer), per the public docs.
pub const INHIBIT_WORD_COMPLETIONS: u32 = 8;
pub const INHIBIT_EXPLICIT_COMPLETIONS: u32 = 16;
pub const INHIBIT_REORDER: u32 = 128;
/// `sublime.COMPLETION_FLAG_KEEP_PREFIX` (per item).
pub const COMPLETION_FLAG_KEEP_PREFIX: u32 = 1;

/// What plugins answered to `on_query_completions` (or sent later as
/// `completions.update`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PluginCompletions {
    /// The items, in the plugins' order.
    pub items: Vec<hl_snippets::CompletionItem>,
    /// The lists' flags, OR-ed (`INHIBIT_*`).
    pub flags: u32,
    /// `CompletionList`s still being filled (each sends one update).
    pub pending: usize,
}

impl PluginCompletions {
    /// Parses an `event.query_completions` result or a `completions.update`
    /// payload: `{"items": [...], "flags": n, "pending"?: n}`.
    pub fn from_value(v: &Value) -> Self {
        let items = v
            .get("items")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(completion_item).collect())
            .unwrap_or_default();
        PluginCompletions {
            items,
            flags: v.get("flags").and_then(Value::as_u64).unwrap_or(0) as u32,
            pending: v.get("pending").and_then(Value::as_u64).unwrap_or(0) as usize,
        }
    }
}

/// One `{trigger, annotation, completion, format, kind, details, flags}`
/// item (see `docs/plugin-protocol.md`).
fn completion_item(v: &Value) -> Option<hl_snippets::CompletionItem> {
    use hl_snippets::Insert;
    let trigger = v.get("trigger")?.as_str()?.to_owned();
    let text = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_owned();
    let completion = v
        .get("completion")
        .and_then(Value::as_str)
        .filter(|c| !c.is_empty())
        .map_or_else(|| trigger.clone(), str::to_owned);
    let insert = match v.get("format").and_then(Value::as_u64).unwrap_or(0) {
        1 => Insert::Snippet(completion),
        2 => Insert::Command(completion),
        _ => Insert::Text(completion),
    };
    let kind = v.get("kind").and_then(Value::as_array).and_then(|k| {
        let id = k.first()?.as_u64()? as usize;
        let at = |i: usize| k.get(i).and_then(Value::as_str).unwrap_or("");
        (id != 0 || !at(1).is_empty()).then(|| hl_snippets::Kind::from_id(id, at(1), at(2)))
    });
    let flags = v.get("flags").and_then(Value::as_u64).unwrap_or(0) as u32;
    Some(hl_snippets::CompletionItem {
        trigger,
        annotation: text("annotation"),
        kind,
        details: text("details"),
        insert,
        keep_prefix: flags & COMPLETION_FLAG_KEEP_PREFIX != 0,
    })
}

fn handle_incoming(
    ws: &mut dyn Workspace,
    api: &mut ApiState,
    commands: &mut PluginCommands,
    hooks: &mut BTreeSet<String>,
    peer: &mut hl_ipc::Peer,
    inc: Incoming,
) {
    match inc {
        Incoming::Request { id, method, params } => {
            let r = api::serve(ws, api, &method, params);
            let _ = peer.respond(id, r);
        }
        Incoming::Notification { method, params } => match method.as_str() {
            "commands.changed" => {
                *commands = PluginCommands::from_params(&params);
                *hooks = hooks_of(&params);
            }
            "completions.update" => {
                let id = params.get("query_id").and_then(Value::as_u64).unwrap_or(0);
                let c = PluginCompletions::from_value(&params);
                for key in ws.window_keys() {
                    if let Some(s) = ws.session(key)
                        && s.plugin_completions_arrived(id, c.items.clone(), c.flags)
                    {
                        api.touched.insert(key);
                    }
                }
            }
            "log" => {
                let m = params.get("message").and_then(Value::as_str).unwrap_or("");
                app_event::log(&format!("plugin: {m}"));
            }
            other => app_event::log(&format!("plugin host: unknown notification {other}")),
        },
        Incoming::Closed => {}
    }
}

/// Serves the host until the text commands it runs by itself
/// (`command.begin`) are done, so that nothing else, such as typing, gets
/// into their edits. Gives up after [`RUN_TIMEOUT`], like `command.run`.
fn finish_host_commands(
    ws: &mut dyn Workspace,
    api: &mut ApiState,
    commands: &mut PluginCommands,
    hooks: &mut BTreeSet<String>,
    peer: &mut hl_ipc::Peer,
) {
    let mut deadline = Instant::now() + RUN_TIMEOUT;
    while api.edits.iter().any(|e| e.by_host) {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() || peer.is_closed() {
            app_event::log("a text command a plugin started did not finish");
            api::end_host_edits(ws, api);
            return;
        }
        let incoming = peer.wait(left);
        // Serving the host (a dialog, say) is not the command's own time.
        let served = Instant::now();
        for inc in incoming {
            handle_incoming(ws, api, commands, hooks, peer, inc);
        }
        deadline += served.elapsed();
    }
}

/// The `hooks` array of a `commands.changed` / `plugins.load_all` payload.
fn hooks_of(v: &Value) -> BTreeSet<String> {
    v.get("hooks")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn log_load_result(r: &Value) {
    if let Some(errs) = r.get("errors").and_then(Value::as_array) {
        for e in errs {
            app_event::log(&format!("plugin load error: {}", e.as_str().unwrap_or("")));
        }
    }
    if let Some(l) = r.get("loaded").and_then(Value::as_array) {
        app_event::log(&format!("plugins loaded: {}", l.len()));
    }
}

/// Sublime's platform name.
pub fn platform_name() -> &'static str {
    if cfg!(target_os = "macos") {
        "osx"
    } else if cfg!(windows) {
        "windows"
    } else {
        "linux"
    }
}

/// Sublime's architecture name.
pub fn arch_name() -> &'static str {
    if cfg!(target_arch = "aarch64") {
        "arm64"
    } else if cfg!(target_arch = "x86") {
        "x32"
    } else {
        "x64"
    }
}

#[cfg(test)]
mod tests;
