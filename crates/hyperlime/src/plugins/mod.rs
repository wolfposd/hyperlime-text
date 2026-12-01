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
mod files;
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
use crate::shell::Shell;
use crate::window::DocId;

/// The open windows, as the plugin API sees them.
pub trait Workspace {
    /// Window keys, most recently focused first.
    fn window_keys(&self) -> Vec<u64>;
    /// The window with `key`.
    fn shell(&mut self, key: u64) -> Option<&mut Shell>;
    /// The window with `key`, read-only.
    fn shell_ref(&self, key: u64) -> Option<&Shell>;
}

/// A view handle for document `doc` of window `key`.
pub fn view_id(key: u64, doc: DocId) -> u64 {
    (key << 32) | (doc & 0xffff_ffff)
}

/// The window key and document of a view handle.
pub fn split_view_id(id: u64) -> (u64, DocId) {
    (id >> 32, id & 0xffff_ffff)
}

/// Every view handle of `s`, in tab order.
pub fn view_ids(s: &Session) -> Vec<u64> {
    s.doc_ids()
        .into_iter()
        .map(|d| view_id(s.key(), d))
        .collect()
}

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
    /// The text command currently running: `(edit token, view id)`.
    pub edit: Option<(u64, u64)>,
    next_token: u64,
    /// Windows whose documents plugins touched (need
    /// [`Session::after_external_edits`]).
    pub touched: BTreeSet<u64>,
    /// `view.set_status` values by view and key (shown in the status bar).
    pub statuses: std::collections::HashMap<u64, std::collections::BTreeMap<String, String>>,
    /// `view.add_regions` by view and key, with the change count they refer
    /// to (mapped forward lazily).
    pub regions: std::collections::HashMap<
        u64,
        std::collections::HashMap<String, (Vec<hl_text::Region>, u64)>,
    >,
    /// `load_settings` handles kept alive (see [`api`]).
    named: api::NamedCache,
}

impl ApiState {
    fn new_token(&mut self) -> u64 {
        self.next_token += 1;
        self.next_token
    }
}

/// The running plugin host, if any, plus what the editor knows about it.
pub struct PluginHost {
    proc: Option<HostProcess>,
    commands: PluginCommands,
    pub api: ApiState,
    watch: watch::Watcher,
    dirs: DataDirs,
    interpreter: String,
    wake: Wake,
    /// When the host died; it is restarted once, a second later.
    died: Option<Instant>,
    restarted: bool,
}

impl std::fmt::Debug for PluginHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PluginHost")
            .field("proc", &self.proc)
            .field("commands", &self.commands)
            .finish_non_exhaustive()
    }
}

/// The Python interpreter: `python_interpreter` from the preferences, else
/// `$HL_PYTHON`, else `python3`.
pub fn interpreter(setting: Option<&str>) -> String {
    setting
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| std::env::var("HL_PYTHON").ok().filter(|s| !s.is_empty()))
        .unwrap_or_else(|| "python3".to_owned())
}

impl PluginHost {
    /// A host that isn't running yet; [`start`](Self::start) launches it.
    pub fn new(dirs: DataDirs, interpreter: String, wake: Wake) -> PluginHost {
        PluginHost {
            proc: None,
            commands: PluginCommands::default(),
            api: ApiState::default(),
            watch: watch::Watcher::default(),
            dirs,
            interpreter,
            wake,
            died: None,
            restarted: false,
        }
    }

    /// True while the host process is up.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn is_running(&mut self) -> bool {
        self.proc.as_mut().is_some_and(HostProcess::is_running)
    }

    /// The plugin commands the host reported.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn commands(&self) -> &PluginCommands {
        &self.commands
    }

    /// Writes the host's Python files, spawns it, initialises it and loads
    /// every plugin. Errors are logged; the editor works without plugins.
    pub fn start(&mut self, ws: &mut dyn Workspace) {
        if let Err(e) = self.try_start(ws) {
            app_event::log(&format!("plugin host: {e}"));
            self.proc = None;
        }
    }

    fn try_start(&mut self, ws: &mut dyn Workspace) -> Result<(), String> {
        let dir = files::install(&self.dirs.cache().join("plugin_host"))
            .map_err(|e| format!("installing host files: {e}"))?;
        let mut cmd = Command::new(&self.interpreter);
        cmd.arg("-u").arg(dir.join("host.py")).current_dir(&dir);
        let log: Arc<dyn Fn(&str) + Send + Sync> =
            Arc::new(|l: &str| app_event::log(&format!("plugin: {l}")));
        let proc = HostProcess::spawn(cmd, self.wake.clone(), log)
            .map_err(|e| format!("starting {}: {e}", self.interpreter))?;
        app_event::log(&format!("plugin host started (pid {})", proc.pid()));
        self.proc = Some(proc);
        self.call(ws, "host.init", self.init_params(), INIT_TIMEOUT)
            .map_err(|e| format!("host.init: {e}"))?;
        let r = self
            .call(ws, "plugins.load_all", json!({}), INIT_TIMEOUT)
            .map_err(|e| format!("plugins.load_all: {e}"))?;
        log_load_result(&r);
        self.watch.reset(ws);
        Ok(())
    }

    fn init_params(&self) -> Value {
        json!({
            "packages_path": self.dirs.packages(),
            "installed_packages_path": self.dirs.installed(),
            "cache_path": self.dirs.cache(),
            "user_dir": self.dirs.user(),
            "platform": platform_name(),
            "arch": arch_name(),
            "version": 4200,
            "channel": "stable",
        })
    }

    /// Sends a request and serves the host's API calls until it answers.
    pub fn call(
        &mut self,
        ws: &mut dyn Workspace,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, CallError> {
        let Some(proc) = self.proc.as_mut() else {
            return Err(CallError::Closed);
        };
        let api = &mut self.api;
        let commands = &mut self.commands;
        let r = proc.peer.call(method, params, timeout, &mut |m, p| {
            api::serve(ws, api, m, p)
        });
        if let Err(e) = &r {
            app_event::log(&format!("plugin host {method}: {e}"));
        }
        // Notifications that arrived meanwhile (commands.changed, log).
        for inc in proc.peer.poll() {
            handle_incoming(ws, api, commands, &mut proc.peer, inc);
        }
        r
    }

    /// Sends a notification (no answer). Ignored while the host is down.
    pub fn notify(&mut self, method: &str, params: Value) {
        if let Some(p) = self.proc.as_mut() {
            let _ = p.peer.notify(method, params);
        }
    }

    /// Serves whatever the host sent outside calls (async API calls,
    /// command list updates), and restarts a dead host once. Call when the
    /// reader thread woke the event loop and from time to time.
    pub fn poll(&mut self, ws: &mut dyn Workspace) {
        if let Some(proc) = self.proc.as_mut() {
            for inc in proc.peer.poll() {
                handle_incoming(ws, &mut self.api, &mut self.commands, &mut proc.peer, inc);
            }
            for g in proc.peer.take_garbage() {
                app_event::log(&format!("plugin host (stdout): {g}"));
            }
            if proc.peer.is_closed() || !proc.is_running() {
                app_event::log("plugin host exited");
                self.proc = None;
                self.commands = PluginCommands::default();
                self.died = Some(Instant::now());
            }
        } else if let Some(t) = self.died
            && !self.restarted
            && t.elapsed() >= Duration::from_secs(1)
        {
            self.restarted = true;
            self.died = None;
            self.start(ws);
        }
    }

    /// Runs plugin command `name` if the host has one by that name. `key` /
    /// `doc` say which window and view it runs in. Returns false if it isn't
    /// a plugin command (the caller logs it as unimplemented).
    pub fn run_command(
        &mut self,
        ws: &mut dyn Workspace,
        key: u64,
        doc: Option<DocId>,
        name: &str,
        args: &Value,
    ) -> bool {
        let Some(kind) = self.commands.kind_of(name) else {
            return false;
        };
        let view = doc.map(|d| view_id(key, d)).unwrap_or(0);
        let mut params = json!({
            "kind": kind,
            "name": name,
            "args": args,
            "window_id": key,
            "view_id": view,
        });
        let token = (kind == "text").then(|| self.api.new_token());
        if let Some(t) = token {
            params["edit_token"] = json!(t);
            self.api.edit = Some((t, view));
            if let Some(d) = doc
                && let Some(doc) = ws.shell(key).and_then(|s| s.session.document_mut(d))
            {
                doc.view_mut().begin_edit(name);
            }
        }
        let r = self.call(ws, "command.run", params, RUN_TIMEOUT);
        if token.is_some() {
            self.api.edit = None;
            if let Some(d) = doc
                && let Some(doc) = ws.shell(key).and_then(|s| s.session.document_mut(d))
            {
                doc.view_mut().end_edit();
            }
            self.api.touched.insert(key);
        }
        if let Err(e) = r {
            app_event::log(&format!("plugin command {name}: {e}"));
        }
        true
    }

    /// `on_query_context`: asks plugins about keymap context `key` for view
    /// `view` (`doc`). `None` if no plugin knows the key, the host is down or
    /// slow ([`FAST_TIMEOUT`]). Plugins may only read the view meanwhile.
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
        let proc = self.proc.as_mut()?;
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
        let r = proc
            .peer
            .call("event.query_context", params, FAST_TIMEOUT, &mut |m, p| {
                api::serve_doc(doc, view, m, p)
            });
        match r {
            Ok(Value::Bool(b)) => Some(b),
            Ok(_) => None,
            Err(e) => {
                app_event::log(&format!("on_query_context {key}: {e}"));
                None
            }
        }
    }

    /// After input: brings touched windows up to date and tells the host
    /// what changed since last time (see [`watch`]).
    pub fn after_input(&mut self, ws: &mut dyn Workspace) {
        for key in std::mem::take(&mut self.api.touched) {
            if let Some(s) = ws.shell(key) {
                s.session.after_external_edits();
                s.plugin_changed();
            }
        }
        if self.proc.is_none() {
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
    }

    /// Asks the host to stop (plugin_unloaded) and kills it after a grace
    /// period.
    pub fn shutdown(&mut self) {
        if let Some(mut p) = self.proc.take() {
            let _ = p.peer.notify("host.shutdown", json!({}));
            p.shutdown(Duration::from_secs(1));
        }
    }

    /// Reloads one plugin file after it was saved.
    pub fn reload(&mut self, ws: &mut dyn Workspace, path: &Path) {
        if let Ok(r) = self.call(ws, "plugins.reload", json!({"path": path}), INIT_TIMEOUT) {
            log_load_result(&r);
        }
    }
}

/// The path of view `id` if it is a plugin file (`.py` under `Packages`).
fn saved_plugin(ws: &dyn Workspace, id: u64, dirs: &DataDirs) -> Option<PathBuf> {
    let (k, d) = split_view_id(id);
    let path = ws.shell_ref(k)?.session.document(d)?.path()?.to_path_buf();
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

fn handle_incoming(
    ws: &mut dyn Workspace,
    api: &mut ApiState,
    commands: &mut PluginCommands,
    peer: &mut hl_ipc::Peer,
    inc: Incoming,
) {
    match inc {
        Incoming::Request { id, method, params } => {
            let r = api::serve(ws, api, &method, params);
            let _ = peer.respond(id, r);
        }
        Incoming::Notification { method, params } => match method.as_str() {
            "commands.changed" => *commands = PluginCommands::from_params(&params),
            "log" => {
                let m = params.get("message").and_then(Value::as_str).unwrap_or("");
                app_event::log(&format!("plugin: {m}"));
            }
            other => app_event::log(&format!("plugin host: unknown notification {other}")),
        },
        Incoming::Closed => {}
    }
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
