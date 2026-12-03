//! The built-in debugger: breakpoints in the gutter, a debugging session
//! through [`hl_dap`], the `Debug` output panel and the current-line mark.
//!
//! # Breakpoints
//!
//! A document's breakpoints are editor-owned region sets (empty regions at
//! the start of their lines), so they follow edits like bookmarks do:
//! `breakpoints` (a dot in the gutter) and `breakpoints_conditional` (a
//! ring, with the condition as the region's annotation). The session also
//! keeps every file's breakpoints by path (`Debugger::saved`): closed
//! files keep theirs and get them back when they open again, and a debug
//! session gets all of them. `toggle_breakpoint` (F9) and
//! `debug_clear_breakpoints` change them; a running session is told on
//! every change and when a file is saved.
//!
//! # Sessions
//!
//! `debug_start` picks one of the `debugger_configurations` (project data,
//! then settings; a quick panel when there are several), expands `${file}`,
//! `${folder}`, `${project_path}` & co. like build systems do, finds its
//! adapter in `debug_adapters` and starts a [`DebugSession`]. Its events
//! come in through [`Session::poll_background`] (the adapter's reader
//! thread wakes the event loop): output goes to the `debug` output panel; a
//! stop opens the top frame's file, marks the line (`debug_line`, an arrow
//! in the gutter) and prints the call stack and the top frame's variables;
//! the end of the session clears it all. The stepping commands
//! (`debug_continue`, `debug_step_over`, ...) and the keymap context keys
//! `debugger_active` / `debugger_stopped` follow the session's state.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use hl_dap::{
    AdapterSpec, DebugSession, DebugState, LaunchConfig, SessionEvent, SourceBreakpoint,
    StackFrame, Variable,
};
use hl_text::Region;
use serde_json::{Map, Value, json};

use super::Session;
use crate::document::Document;
use crate::frame::region_flags as rf;
use crate::window::DocId;

/// Region key of the plain breakpoints.
pub const BREAKPOINTS_KEY: &str = "breakpoints";
/// Region key of the conditional breakpoints (annotated with the condition).
pub const CONDITIONAL_KEY: &str = "breakpoints_conditional";
/// Region key of the line the debuggee is stopped at.
pub const CURRENT_LINE_KEY: &str = "debug_line";
/// The status bar key of the debugger's state.
pub const DEBUG_STATUS_KEY: &str = "!hl-debug";
/// The output panel's name (`output.debug`).
pub const PANEL: &str = "debug";
/// Call stack lines in the panel: `  #0 name (path:line)`; double-clicking
/// one (or F4) opens it.
const FRAME_REGEX: &str = r"^\s*#\d+ .* \((.+):(\d+)\)$";
/// Variables printed per scope.
const MAX_VARIABLES: usize = 100;
/// Longest value printed in the panel.
const MAX_VALUE: usize = 200;

/// The adapters known without any setting.
fn default_adapters() -> Map<String, Value> {
    let python = if cfg!(windows) { "python" } else { "python3" };
    let mut m = Map::new();
    m.insert(
        "python".into(),
        json!({ "command": [python, "-m", "debugpy.adapter"] }),
    );
    m.insert("lldb".into(), json!({ "command": ["lldb-dap"] }));
    m
}

/// One breakpoint of a file: its 0-based line and an optional condition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bp {
    /// 0-based line.
    pub line: usize,
    /// Break only when this expression holds.
    pub condition: Option<String>,
}

/// What the session knows about debugging.
#[derive(Debug, Default)]
pub struct Debugger {
    session: Option<DebugSession>,
    /// Every file's breakpoints by path (as the document names it, which is
    /// also how the adapter sees it); open documents are the truth for their
    /// files and are copied here on every change.
    saved: BTreeMap<PathBuf, Vec<Bp>>,
    /// The `debug` panel's document.
    panel: Option<DocId>,
    /// The document showing the current-line mark.
    marked: Option<DocId>,
    /// The call stack of the last stop.
    frames: Vec<StackFrame>,
    /// The frame whose scopes / variables are shown.
    frame: Option<i64>,
    /// Scope names by variables reference, for the shown frame.
    scopes: Vec<(String, i64)>,
    /// A variables reference to show in a quick panel when it arrives,
    /// with its title.
    want: Option<(i64, String)>,
    /// Variables of references already fetched (for the quick panels).
    variables: HashMap<i64, Vec<Variable>>,
}

impl Debugger {
    /// `"starting"`, `"running"`, `"stopped"`, or `None` without a session.
    pub fn state_name(&self) -> Option<&'static str> {
        Some(match self.session.as_ref()?.state() {
            DebugState::Starting => "starting",
            DebugState::Running => "running",
            DebugState::Stopped { .. } => "stopped",
            DebugState::Terminated => return None,
        })
    }

    /// The breakpoints by file (open documents' as of their last change).
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn saved(&self) -> &BTreeMap<PathBuf, Vec<Bp>> {
        &self.saved
    }
}

/// Escapes text for a minihtml annotation.
fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

/// The breakpoints of `doc`, by line (one per line, the conditional one
/// winning).
pub fn doc_breakpoints(doc: &mut Document) -> Vec<Bp> {
    let mut out: BTreeMap<usize, Option<String>> = BTreeMap::new();
    let plain = doc.plugin_regions_mapped(BREAKPOINTS_KEY);
    let cond = doc.plugin_regions_mapped(CONDITIONAL_KEY);
    let texts: Vec<String> = doc
        .plugin_region(CONDITIONAL_KEY)
        .map(|r| r.annotations.clone())
        .unwrap_or_default();
    let buf = doc.view().buffer();
    for r in plain {
        out.entry(buf.line_of(r.a.min(buf.len()))).or_insert(None);
    }
    for (i, r) in cond.iter().enumerate() {
        let c = texts.get(i).map(|t| unescape(t)).filter(|c| !c.is_empty());
        out.insert(buf.line_of(r.a.min(buf.len())), c);
    }
    out.into_iter()
        .map(|(line, condition)| Bp { line, condition })
        .collect()
}

/// Replaces the breakpoints of `doc` (lines past the end are dropped).
pub fn set_doc_breakpoints(doc: &mut Document, bps: &[Bp]) {
    let buf = doc.view().buffer();
    let lines = buf.line_count();
    let mut plain = Vec::new();
    let mut cond = Vec::new();
    let mut texts = Vec::new();
    for b in bps.iter().filter(|b| b.line < lines) {
        let pt = buf.line_region(b.line).a;
        match &b.condition {
            Some(c) => {
                cond.push(Region::point(pt));
                texts.push(escape(c));
            }
            None => plain.push(Region::point(pt)),
        }
    }
    let flags = rf::DRAW_NO_FILL | rf::DRAW_NO_OUTLINE | rf::PERSISTENT | rf::HIDE_ON_MINIMAP;
    let scope = "region.redish hl.debug.breakpoint";
    if plain.is_empty() {
        doc.erase_plugin_regions(BREAKPOINTS_KEY);
    } else {
        doc.add_plugin_regions(
            BREAKPOINTS_KEY.into(),
            plain,
            scope.into(),
            "dot".into(),
            flags,
            Vec::new(),
            String::new(),
            None,
            None,
        );
    }
    if cond.is_empty() {
        doc.erase_plugin_regions(CONDITIONAL_KEY);
    } else {
        doc.add_plugin_regions(
            CONDITIONAL_KEY.into(),
            cond,
            scope.into(),
            "circle".into(),
            flags,
            texts,
            String::new(),
            None,
            None,
        );
    }
}

fn to_source(bps: &[Bp]) -> Vec<SourceBreakpoint> {
    bps.iter()
        .map(|b| SourceBreakpoint {
            line: b.line as i64 + 1,
            condition: b.condition.clone(),
            ..Default::default()
        })
        .collect()
}

/// Expands `${variables}` in every string of `v`.
fn expand_value(v: &Value, ctx: &hl_build::BuildContext) -> Value {
    match v {
        Value::String(s) => Value::String(ctx.expand(s)),
        Value::Array(a) => Value::Array(a.iter().map(|x| expand_value(x, ctx)).collect()),
        Value::Object(o) => Value::Object(
            o.iter()
                .map(|(k, x)| (k.clone(), expand_value(x, ctx)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// `value` cut to [`MAX_VALUE`] characters on one line.
fn short(value: &str) -> String {
    let one: String = value.replace('\n', "\\n");
    if one.chars().count() > MAX_VALUE {
        let mut s: String = one.chars().take(MAX_VALUE).collect();
        s.push('\u{2026}');
        s
    } else {
        one
    }
}

fn frame_line(i: usize, f: &StackFrame) -> String {
    match f.path() {
        Some(p) => format!("  #{i} {} ({p}:{})", f.name, f.line),
        None => format!("  #{i} {}", f.name),
    }
}

impl Session {
    /// The debugger's state (tests, status).
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn debugger(&self) -> &Debugger {
        &self.debug
    }

    /// Carries out a debugger command. False if `name` is none of them.
    pub(super) fn debug_command(&mut self, name: &str, args: &Value) -> bool {
        match name {
            "toggle_breakpoint" => self.toggle_breakpoint(args),
            "debug_clear_breakpoints" => self.clear_breakpoints(),
            "debug_start" => self.debug_start(args),
            "debug_stop" => {
                if let Some(s) = &mut self.debug.session {
                    s.stop();
                    self.poll_debug();
                } else {
                    self.messages.push("Not debugging".into());
                }
            }
            "debug_continue" | "debug_step_over" | "debug_step_into" | "debug_step_out"
            | "debug_pause" => {
                let Some(s) = &mut self.debug.session else {
                    self.messages.push("Not debugging".into());
                    return true;
                };
                let r = match name {
                    "debug_continue" => s.continue_(),
                    "debug_step_over" => s.step_over(),
                    "debug_step_into" => s.step_into(),
                    "debug_step_out" => s.step_out(),
                    _ => s.pause(),
                };
                match r {
                    Ok(()) => {
                        if name != "debug_pause" {
                            self.clear_current_line();
                        }
                    }
                    Err(e) => self.messages.push(e),
                }
            }
            "debug_show_stack" => self.show_stack(),
            "debug_select_frame" => {
                let i = args.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                self.select_frame(i);
            }
            "debug_show_variables" => self.show_variables(args),
            "debug_copy_value" => {
                if let Some(v) = args.get("value").and_then(Value::as_str) {
                    self.remember_clip(v);
                    self.clip.set(v.to_owned());
                    self.messages.push("Copied the value".into());
                }
            }
            _ => return false,
        }
        self.sync_debug_ctx();
        true
    }

    /// Mirrors the session state into the command context (menus, palette).
    pub(super) fn sync_debug_ctx(&mut self) {
        let state = self.debug.state_name();
        self.win.debug_active = state.is_some();
        self.win.debug_stopped = state == Some("stopped");
        self.win.debug_running = state == Some("running");
    }

    // ---- breakpoints --------------------------------------------------------

    /// `toggle_breakpoint {"condition"?}`: adds breakpoints on the carets'
    /// lines, or removes them when every caret line has one. With a
    /// `condition` the lines get (or change to) that conditional breakpoint;
    /// an empty condition makes them plain.
    fn toggle_breakpoint(&mut self, args: &Value) {
        let lines: Vec<usize> = {
            let buf = self.doc.view().buffer();
            let mut l: Vec<usize> = self
                .doc
                .view()
                .selection()
                .iter()
                .map(|r| buf.line_of(r.b))
                .collect();
            l.dedup();
            l
        };
        let mut bps = doc_breakpoints(&mut self.doc);
        match args.get("condition").and_then(Value::as_str) {
            Some(c) => {
                let condition = (!c.trim().is_empty()).then(|| c.trim().to_owned());
                bps.retain(|b| !lines.contains(&b.line));
                for &line in &lines {
                    bps.push(Bp {
                        line,
                        condition: condition.clone(),
                    });
                }
                bps.sort_by_key(|b| b.line);
            }
            None => {
                if lines.iter().all(|l| bps.iter().any(|b| b.line == *l)) {
                    bps.retain(|b| !lines.contains(&b.line));
                } else {
                    for &line in &lines {
                        if !bps.iter().any(|b| b.line == line) {
                            bps.push(Bp {
                                line,
                                condition: None,
                            });
                        }
                    }
                    bps.sort_by_key(|b| b.line);
                }
            }
        }
        set_doc_breakpoints(&mut self.doc, &bps);
        let id = self.active_id;
        self.breakpoints_changed(id);
    }

    /// `debug_clear_breakpoints`: every breakpoint of every file.
    fn clear_breakpoints(&mut self) {
        for id in self.window.all_docs() {
            if let Some(doc) = self.doc_mut(id) {
                set_doc_breakpoints(doc, &[]);
            }
        }
        let paths: Vec<PathBuf> = self.debug.saved.keys().cloned().collect();
        self.debug.saved.clear();
        if let Some(s) = &mut self.debug.session {
            for p in paths {
                s.set_breakpoints(&p, Vec::new());
            }
        }
    }

    /// The saved map's key for `path`: an entry naming the same file, else
    /// `path` itself.
    fn saved_key(&self, path: &Path) -> PathBuf {
        if self.debug.saved.contains_key(path) {
            return path.to_path_buf();
        }
        let want = super::canon(path);
        self.debug
            .saved
            .keys()
            .find(|k| super::canon(k) == want)
            .cloned()
            .unwrap_or_else(|| path.to_path_buf())
    }

    /// Copies document `id`'s breakpoints into the saved map and tells a
    /// running session.
    fn breakpoints_changed(&mut self, id: DocId) {
        let Some(path) = self
            .doc_ref(id)
            .and_then(Document::path)
            .map(Path::to_path_buf)
        else {
            return;
        };
        let path = self.saved_key(&path);
        let Some(doc) = self.doc_mut(id) else { return };
        let bps = doc_breakpoints(doc);
        if let Some(s) = &mut self.debug.session {
            s.set_breakpoints(&path, to_source(&bps));
        }
        if bps.is_empty() {
            self.debug.saved.remove(&path);
        } else {
            self.debug.saved.insert(path, bps);
        }
    }

    /// Re-reads every open document's breakpoints (they moved with edits).
    fn sync_breakpoints(&mut self) {
        for id in self.window.all_docs() {
            let has = self
                .doc_ref(id)
                .is_some_and(|d| d.path().is_some() && self.debug_regions(d));
            let known = self
                .doc_ref(id)
                .and_then(Document::path)
                .is_some_and(|p| self.debug.saved.contains_key(&self.saved_key(p)));
            if has || known {
                self.breakpoints_changed(id);
            }
        }
    }

    fn debug_regions(&self, d: &Document) -> bool {
        d.plugin_region(BREAKPOINTS_KEY).is_some() || d.plugin_region(CONDITIONAL_KEY).is_some()
    }

    /// A file was opened in document `id`: gives it its saved breakpoints.
    pub(super) fn restore_breakpoints(&mut self, id: DocId) {
        let Some(path) = self
            .doc_ref(id)
            .and_then(Document::path)
            .map(Path::to_path_buf)
        else {
            return;
        };
        let key = self.saved_key(&path);
        let Some(bps) = self.debug.saved.get(&key).cloned() else {
            return;
        };
        if let Some(doc) = self.doc_mut(id) {
            set_doc_breakpoints(doc, &bps);
        }
    }

    /// Document `id` is about to close: keeps its breakpoints by path.
    pub(super) fn remember_breakpoints(&mut self, id: DocId) {
        if self.doc_ref(id).is_some_and(|d| self.debug_regions(d)) {
            self.breakpoints_changed(id);
        }
    }

    /// Document `id` was saved: a running session gets its breakpoints'
    /// current lines.
    pub(super) fn debug_saved(&mut self, id: DocId) {
        if self.debug.session.is_some() {
            self.breakpoints_changed(id);
        }
    }

    // ---- sessions -----------------------------------------------------------

    /// The configurations: project data first, then the settings.
    pub fn debug_configurations(&self) -> Vec<Value> {
        let mut out: Vec<Value> = self
            .project_data()
            .get("debugger_configurations")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if let Some(Value::Array(a)) = self
            .store
            .view_settings(None)
            .get("debugger_configurations")
        {
            out.extend(a);
        }
        out.retain(Value::is_object);
        if out.is_empty()
            && self
                .doc
                .path()
                .is_some_and(|p| p.extension().is_some_and(|e| e == "py"))
        {
            out.push(json!({
                "name": "Python: Current File",
                "type": "python",
                "request": "launch",
                "program": "${file}",
                "console": "internalConsole",
            }));
        }
        out
    }

    /// The adapter named `kind`: `debug_adapters` over the defaults.
    fn adapter_spec(
        &self,
        kind: &str,
        ctx: &hl_build::BuildContext,
    ) -> Result<AdapterSpec, String> {
        let mut adapters = default_adapters();
        if let Some(Value::Object(m)) = self.store.view_settings(None).get("debug_adapters") {
            adapters.extend(m);
        }
        let Some(spec) = adapters.get(kind) else {
            return Err(format!(
                "No debug adapter \"{kind}\": add it to the \"debug_adapters\" setting"
            ));
        };
        AdapterSpec::from_json(&expand_value(spec, ctx))
            .map_err(|e| format!("Debug adapter \"{kind}\": {e}"))
    }

    /// `debug_start {"name"? | "index"?}`: starts the named configuration;
    /// without one, the only configuration or a quick panel of them.
    fn debug_start(&mut self, args: &Value) {
        if self.debug.state_name().is_some() {
            self.messages
                .push("Already debugging (Debug ▸ Stop ends the session)".into());
            return;
        }
        let configs = self.debug_configurations();
        if configs.is_empty() {
            self.messages.push(
                "No debugger configurations: add \"debugger_configurations\" to the project".into(),
            );
            return;
        }
        let name = |c: &Value| {
            c.get("name")
                .and_then(Value::as_str)
                .unwrap_or("(unnamed)")
                .to_owned()
        };
        let chosen = if let Some(n) = args.get("name").and_then(Value::as_str) {
            configs.iter().find(|c| name(c) == n).cloned()
        } else if let Some(i) = args.get("index").and_then(Value::as_u64) {
            configs.get(i as usize).cloned()
        } else if configs.len() == 1 {
            configs.first().cloned()
        } else {
            let items: Vec<Value> = configs
                .iter()
                .enumerate()
                .map(|(i, c)| {
                    let detail = format!(
                        "{} · {}",
                        c.get("type").and_then(Value::as_str).unwrap_or("?"),
                        c.get("request").and_then(Value::as_str).unwrap_or("launch")
                    );
                    json!({"label": name(c), "detail": detail,
                           "command": "debug_start", "args": {"index": i}})
                })
                .collect();
            self.shell_requests.push((
                "show_choices".into(),
                json!({"title": "Start debugging", "items": items}),
            ));
            return;
        };
        let Some(raw) = chosen else {
            self.messages.push("No such debugger configuration".into());
            return;
        };
        let ctx = self.build_context();
        let expanded = expand_value(&raw, &ctx);
        let config = match LaunchConfig::from_json(&expanded) {
            Ok(c) => c,
            Err(e) => {
                self.messages.push(format!("Debugger configuration: {e}"));
                return;
            }
        };
        let spec = match self.adapter_spec(&config.adapter, &ctx) {
            Ok(s) => s,
            Err(e) => {
                self.messages.push(e);
                return;
            }
        };
        let save_all = self
            .doc
            .settings()
            .is_none_or(|s| s.get_bool("save_all_on_build", true));
        if save_all {
            self.save_all();
        }
        self.sync_breakpoints();
        let breakpoints: BTreeMap<PathBuf, Vec<SourceBreakpoint>> = self
            .debug
            .saved
            .iter()
            .map(|(p, b)| (p.clone(), to_source(b)))
            .collect();
        let panel = self.debug_panel();
        let what = if spec.command.is_empty() {
            spec.connect
                .as_ref()
                .map(|(h, p)| format!("{h}:{p}"))
                .unwrap_or_default()
        } else {
            spec.command.join(" ")
        };
        self.append_panel_line(panel, &format!("[Starting {} with {what}]", config.name));
        let wake: hl_dap::Wake = match self.wake.clone() {
            Some(w) => Arc::new(move || w()),
            None => Arc::new(|| {}),
        };
        let name = config.name.clone();
        match DebugSession::start(&spec, config, breakpoints, wake) {
            Ok(s) => {
                self.debug.session = Some(s);
                self.messages.push(format!("Debugging {name}"));
            }
            Err(e) => {
                self.append_panel_line(panel, &format!("[Cannot start the adapter: {e}]"));
                self.messages
                    .push(format!("Cannot start the debug adapter: {e}"));
            }
        }
        self.shell_requests
            .push(("show_panel".into(), json!({ "panel": "output.debug" })));
    }

    /// The `debug` output panel, cleared for a new session.
    fn debug_panel(&mut self) -> DocId {
        let id = self.create_output_panel(PANEL, false);
        self.debug.panel = Some(id);
        self.reset_exec_panel(id, FRAME_REGEX, "", "");
        id
    }

    fn panel_text(&mut self, text: &str) {
        let Some(id) = self.debug.panel else { return };
        for line in text.trim_end_matches('\n').split('\n') {
            self.append_panel_line(id, line.strip_suffix('\r').unwrap_or(line));
        }
    }

    /// Handles the session's events. True if anything happened.
    pub(super) fn poll_debug(&mut self) -> bool {
        let Some(s) = &mut self.debug.session else {
            return false;
        };
        let events = s.poll();
        if events.is_empty() {
            return false;
        }
        for e in events {
            self.on_debug_event(e);
        }
        self.sync_debug_ctx();
        true
    }

    fn on_debug_event(&mut self, e: SessionEvent) {
        match e {
            SessionEvent::Output { category, text } => {
                if category == "adapter" {
                    self.panel_text(&format!("[adapter] {text}"));
                } else {
                    self.panel_text(&text);
                }
            }
            SessionEvent::Running => self.clear_current_line(),
            SessionEvent::Stopped {
                thread_id,
                reason,
                description,
                frames,
            } => {
                let why = match &description {
                    Some(d) if !d.is_empty() => format!("{reason}: {d}"),
                    _ => reason.clone(),
                };
                self.panel_text(&format!("\n-- Paused ({why}), thread {thread_id} --"));
                self.panel_text("Call stack:");
                for (i, f) in frames.iter().enumerate() {
                    self.panel_text(&frame_line(i, f));
                }
                self.debug.frames = frames;
                self.debug.frame = self.debug.frames.first().map(|f| f.id);
                self.debug.scopes.clear();
                self.debug.variables.clear();
                self.show_frame(0);
                self.messages.push(format!("Paused ({why})"));
            }
            SessionEvent::Scopes { frame_id, scopes } => {
                if self.debug.frame == Some(frame_id) {
                    self.debug.scopes = scopes
                        .into_iter()
                        .map(|s| (s.name, s.variables_reference))
                        .collect();
                }
            }
            SessionEvent::Variables {
                reference,
                variables,
            } => {
                if let Some((name, _)) = self
                    .debug
                    .scopes
                    .iter()
                    .find(|(_, r)| *r == reference)
                    .cloned()
                    && !self.debug.variables.contains_key(&reference)
                {
                    self.panel_text(&format!("{name}:"));
                    for v in variables.iter().take(MAX_VARIABLES) {
                        let ty = v
                            .type_name
                            .as_deref()
                            .filter(|t| !t.is_empty())
                            .map(|t| format!(" ({t})"))
                            .unwrap_or_default();
                        self.panel_text(&format!("  {} = {}{ty}", v.name, short(&v.value)));
                    }
                    if variables.len() > MAX_VARIABLES {
                        self.panel_text(&format!("  … {} more", variables.len() - MAX_VARIABLES));
                    }
                }
                self.debug.variables.insert(reference, variables);
                if let Some((want, title)) = self.debug.want.clone()
                    && want == reference
                {
                    self.debug.want = None;
                    self.variables_panel(reference, &title);
                }
            }
            SessionEvent::Breakpoints { path, breakpoints } => {
                for b in breakpoints.iter().filter(|b| !b.verified) {
                    let line = b.line.map(|l| format!(":{l}")).unwrap_or_default();
                    let why = b.message.as_deref().unwrap_or("not verified");
                    self.panel_text(&format!("[Breakpoint {}{line}: {why}]", path.display()));
                }
            }
            SessionEvent::Error(m) => {
                self.panel_text(&format!("[Error: {m}]"));
                self.messages.push(m);
            }
            SessionEvent::Terminated { exit_code } => {
                let tail = match exit_code {
                    Some(c) => format!("[Debugging ended, exit code {c}]"),
                    None => "[Debugging ended]".to_owned(),
                };
                self.panel_text(&tail);
                self.messages.push(tail);
                self.clear_current_line();
                self.debug.session = None;
                self.debug.frames.clear();
                self.debug.scopes.clear();
                self.debug.variables.clear();
                self.debug.frame = None;
                self.debug.want = None;
            }
        }
    }

    /// Opens frame `i` of the last stop and marks its line.
    fn show_frame(&mut self, i: usize) {
        self.clear_current_line();
        let Some(f) = self.debug.frames.get(i).cloned() else {
            return;
        };
        let Some(path) = f.path().map(PathBuf::from) else {
            return;
        };
        if !path.is_file() {
            self.messages
                .push(format!("Cannot open {}", path.display()));
            return;
        }
        let id = match self.open_path_result(&path, false) {
            Ok(id) => id,
            Err(e) => {
                self.messages
                    .push(format!("Cannot open {}: {e}", path.display()));
                return;
            }
        };
        let row = (f.line.max(1) - 1) as usize;
        let col = (f.column.max(1) - 1) as usize;
        self.goto_row_col(row, col);
        let buf = self.doc.view().buffer();
        if row < buf.line_count() {
            let line = buf.line_region(row);
            self.doc.add_plugin_regions(
                CURRENT_LINE_KEY.into(),
                vec![line],
                "region.yellowish hl.debug.current_line".into(),
                "arrow".into(),
                rf::DRAW_NO_OUTLINE | rf::DRAW_EMPTY | rf::PERSISTENT,
                Vec::new(),
                String::new(),
                None,
                None,
            );
            self.debug.marked = Some(id);
        }
    }

    fn clear_current_line(&mut self) {
        if let Some(id) = self.debug.marked.take()
            && let Some(doc) = self.doc_mut(id)
        {
            doc.erase_plugin_regions(CURRENT_LINE_KEY);
        }
    }

    /// `debug_show_stack`: a quick panel of the frames of the last stop.
    fn show_stack(&mut self) {
        if self.debug.frames.is_empty() {
            self.messages.push("The debuggee is not paused".into());
            return;
        }
        let items: Vec<Value> = self
            .debug
            .frames
            .iter()
            .enumerate()
            .map(|(i, f)| {
                let detail = match f.path() {
                    Some(p) => format!("{}:{}", self.display_path(Path::new(p), None), f.line),
                    None => String::new(),
                };
                json!({"label": f.name, "detail": detail,
                       "command": "debug_select_frame", "args": {"index": i}})
            })
            .collect();
        self.shell_requests.push((
            "show_choices".into(),
            json!({"title": "Call stack", "items": items}),
        ));
    }

    /// `debug_select_frame {"index"}`: opens the frame and shows its
    /// variables in the panel.
    fn select_frame(&mut self, i: usize) {
        let Some(f) = self.debug.frames.get(i).cloned() else {
            return;
        };
        self.show_frame(i);
        self.debug.frame = Some(f.id);
        self.debug.scopes.clear();
        self.debug.variables.clear();
        self.panel_text(&format!("-- Frame {}", frame_line(i, &f).trim_start()));
        if let Some(s) = &mut self.debug.session {
            s.select_frame(f.id);
        }
    }

    /// `debug_show_variables {"reference"?, "title"?}`: a quick panel of the
    /// variables behind `reference` (structured ones expand on choice);
    /// without one, of the shown frame's scopes.
    fn show_variables(&mut self, args: &Value) {
        if self.debug.session.is_none() || self.debug.frames.is_empty() {
            self.messages.push("The debuggee is not paused".into());
            return;
        }
        let title = args
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("Variables")
            .to_owned();
        let Some(reference) = args.get("reference").and_then(Value::as_i64) else {
            let items: Vec<Value> = self
                .debug
                .scopes
                .iter()
                .map(|(name, r)| {
                    json!({"label": name, "command": "debug_show_variables",
                           "args": {"reference": r, "title": name}})
                })
                .collect();
            if items.is_empty() {
                self.messages.push("No variables yet".into());
                return;
            }
            self.shell_requests.push((
                "show_choices".into(),
                json!({"title": "Scopes", "items": items}),
            ));
            return;
        };
        if self.debug.variables.contains_key(&reference) {
            self.variables_panel(reference, &title);
        } else {
            self.debug.want = Some((reference, title));
            if let Some(s) = &mut self.debug.session {
                s.request_variables(reference);
            }
        }
    }

    fn variables_panel(&mut self, reference: i64, title: &str) {
        let Some(vars) = self.debug.variables.get(&reference) else {
            return;
        };
        let items: Vec<Value> = vars
            .iter()
            .map(|v| {
                let label = format!("{} = {}", v.name, short(&v.value));
                let detail = v.type_name.clone().unwrap_or_default();
                if v.variables_reference > 0 {
                    json!({"label": label, "detail": detail, "command": "debug_show_variables",
                           "args": {"reference": v.variables_reference,
                                    "title": format!("{title} › {}", v.name)}})
                } else {
                    json!({"label": label, "detail": detail, "command": "debug_copy_value",
                           "args": {"value": v.value}})
                }
            })
            .collect();
        self.shell_requests.push((
            "show_choices".into(),
            json!({"title": title, "items": items}),
        ));
    }

    /// The status bar text of the debugger, if a session runs.
    pub(super) fn debug_status(&self) -> Option<String> {
        let s = self.debug.session.as_ref()?;
        let name = &s.config().name;
        Some(match s.state() {
            DebugState::Starting => format!("Debug: starting {name}"),
            DebugState::Running => format!("Debug: running {name}"),
            DebugState::Stopped { reason, .. } => format!("Debug: paused ({reason})"),
            DebugState::Terminated => return None,
        })
    }

    /// The breakpoints of every file, by path (open files' current lines).
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn all_breakpoints(&mut self) -> BTreeMap<PathBuf, Vec<Bp>> {
        self.sync_breakpoints();
        self.debug.saved.clone()
    }
}

#[cfg(test)]
#[path = "debug_tests.rs"]
mod tests;
