//! One debugging session: the standard DAP conversation on top of a
//! [`DapClient`], independent of any UI.
//!
//! [`DebugSession::start`] sends `initialize`; its answer is followed by
//! `launch` (or `attach`) with the configuration. When the adapter reports
//! `initialized`, the breakpoints go out (`setBreakpoints` per file,
//! `setExceptionBreakpoints`) and `configurationDone` ends the configuration.
//! A `stopped` event fetches the stopped thread's stack (`stackTrace`), the
//! top frame's `scopes` and their `variables`; a `terminated` event (or the
//! adapter going away) ends the session.
//!
//! The owner calls [`DebugSession::poll`] when the client's `wake` fires and
//! gets [`SessionEvent`]s back; the stepping commands and the breakpoint
//! updates never block.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::client::{AdapterSpec, DapClient, Incoming, Wake};
use crate::protocol::{
    Breakpoint, Capabilities, Event, OutputEventBody, Request, Response, Scope, Source,
    SourceBreakpoint, StackFrame, StoppedEventBody, Thread, Variable,
};

/// How many frames a `stackTrace` asks for.
const STACK_LEVELS: i64 = 64;

/// `launch` or `attach`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestKind {
    /// Start the debuggee.
    Launch,
    /// Attach to a running debuggee.
    Attach,
}

impl RequestKind {
    /// The DAP command name.
    pub fn command(self) -> &'static str {
        match self {
            RequestKind::Launch => "launch",
            RequestKind::Attach => "attach",
        }
    }
}

/// One entry of `debugger_configurations`: `name`, `type` (the adapter),
/// `request` and whatever else the adapter takes (`program`, `args`, `cwd`,
/// `env`, ...), passed through unchanged as the `launch` / `attach`
/// arguments.
#[derive(Debug, Clone, PartialEq)]
pub struct LaunchConfig {
    /// The name shown in the picker.
    pub name: String,
    /// The adapter (a key of `debug_adapters`).
    pub adapter: String,
    /// `launch` or `attach`.
    pub request: RequestKind,
    /// The whole configuration object.
    pub arguments: Map<String, Value>,
}

impl LaunchConfig {
    /// Reads one configuration object.
    pub fn from_json(v: &Value) -> Result<LaunchConfig, String> {
        let obj = v
            .as_object()
            .ok_or("a debugger configuration must be an object")?;
        let adapter = obj
            .get("type")
            .and_then(Value::as_str)
            .ok_or("a debugger configuration needs a \"type\"")?
            .to_owned();
        let request = match obj.get("request").and_then(Value::as_str) {
            None | Some("launch") => RequestKind::Launch,
            Some("attach") => RequestKind::Attach,
            Some(other) => return Err(format!("unknown request \"{other}\"")),
        };
        let name = obj.get("name").and_then(Value::as_str).map_or_else(
            || format!("{adapter}: {}", request.command()),
            str::to_owned,
        );
        Ok(LaunchConfig {
            name,
            adapter,
            request,
            arguments: obj.clone(),
        })
    }
}

/// Where the debuggee is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DebugState {
    /// `initialize` / `launch` / configuration in progress.
    Starting,
    /// The debuggee runs.
    Running,
    /// The debuggee is stopped.
    Stopped {
        /// The thread that stopped.
        thread_id: i64,
        /// `breakpoint`, `step`, `pause`, `exception`, `entry`, ...
        reason: String,
    },
    /// The session ended.
    Terminated,
}

/// What happened, for the UI.
#[derive(Debug, Clone, PartialEq)]
pub enum SessionEvent {
    /// Output of the debuggee or the adapter (`category`: `stdout`,
    /// `stderr`, `console`, `adapter` for the adapter process's own log).
    Output {
        /// The output category.
        category: String,
        /// The text, with its line breaks.
        text: String,
    },
    /// The debuggee runs again.
    Running,
    /// The debuggee stopped; `frames` is the stopped thread's stack, top
    /// first (empty when the adapter sent none).
    Stopped {
        /// The thread that stopped.
        thread_id: i64,
        /// Why.
        reason: String,
        /// Readable reason, or an exception's text.
        description: Option<String>,
        /// The call stack.
        frames: Vec<StackFrame>,
    },
    /// The scopes of frame `frame_id` (their variables follow).
    Scopes {
        /// The frame.
        frame_id: i64,
        /// Its scopes.
        scopes: Vec<Scope>,
    },
    /// The variables behind `reference` (a scope or a structured value).
    Variables {
        /// The reference asked for.
        reference: i64,
        /// The variables.
        variables: Vec<Variable>,
    },
    /// The adapter's verdict on the breakpoints of `path`.
    Breakpoints {
        /// The file.
        path: PathBuf,
        /// One per requested breakpoint, in order.
        breakpoints: Vec<Breakpoint>,
    },
    /// A request failed or the adapter misbehaved.
    Error(String),
    /// The session ended.
    Terminated {
        /// The debuggee's exit code, if the adapter reported one.
        exit_code: Option<i64>,
    },
}

/// Why a request was sent (what to do with its answer).
#[derive(Debug, Clone)]
enum Purpose {
    Initialize,
    Launch,
    SetBreakpoints(PathBuf),
    SetExceptionBreakpoints,
    ConfigurationDone,
    /// `threads`, then pause the first thread or fetch the stack of the
    /// stop that came without a thread id.
    Threads {
        pause: bool,
        stopped: Option<StoppedEventBody>,
    },
    StackTrace {
        thread_id: i64,
        stopped: StoppedEventBody,
    },
    Scopes(i64),
    Variables(i64),
    Resume,
    Pause,
    Terminate,
    Disconnect,
}

/// A debugging session. Dropping it kills the adapter it started.
#[derive(Debug)]
pub struct DebugSession {
    client: DapClient,
    config: LaunchConfig,
    caps: Capabilities,
    state: DebugState,
    pending: HashMap<i64, Purpose>,
    breakpoints: BTreeMap<PathBuf, Vec<SourceBreakpoint>>,
    /// `initialized` arrived and the breakpoints went out.
    configured: bool,
    /// The last thread that stopped (or the first one known).
    thread_id: Option<i64>,
    threads: Vec<Thread>,
    frames: Vec<StackFrame>,
    exit_code: Option<i64>,
    /// `stop` was asked for (a second `stop` kills the adapter).
    stopping: bool,
    /// `disconnect` went out.
    disconnect_sent: bool,
    out: Vec<SessionEvent>,
}

impl DebugSession {
    /// Starts the adapter `spec` and sends `initialize`; `breakpoints` (by
    /// file) go out once the adapter is ready for them.
    pub fn start(
        spec: &AdapterSpec,
        config: LaunchConfig,
        breakpoints: BTreeMap<PathBuf, Vec<SourceBreakpoint>>,
        wake: Wake,
    ) -> Result<DebugSession, String> {
        let client = DapClient::spawn(spec, wake).map_err(|e| e.to_string())?;
        DebugSession::with_client(client, config, breakpoints)
    }

    /// Like [`start`](Self::start) over an existing connection.
    pub fn with_client(
        client: DapClient,
        config: LaunchConfig,
        breakpoints: BTreeMap<PathBuf, Vec<SourceBreakpoint>>,
    ) -> Result<DebugSession, String> {
        let mut s = DebugSession {
            client,
            config,
            caps: Capabilities::default(),
            state: DebugState::Starting,
            pending: HashMap::new(),
            breakpoints,
            configured: false,
            thread_id: None,
            threads: Vec::new(),
            frames: Vec::new(),
            exit_code: None,
            stopping: false,
            disconnect_sent: false,
            out: Vec::new(),
        };
        let args = json!({
            "clientID": "hyperlime",
            "clientName": "Hyperlime",
            "adapterID": s.config.adapter,
            "locale": "en",
            "pathFormat": "path",
            "linesStartAt1": true,
            "columnsStartAt1": true,
            "supportsVariableType": true,
            "supportsVariablePaging": false,
            "supportsRunInTerminalRequest": false,
            "supportsProgressReporting": false,
        });
        s.send(
            Purpose::Initialize,
            "initialize",
            args,
            Some(Duration::from_secs(15)),
        )?;
        Ok(s)
    }

    /// The configuration being debugged.
    pub fn config(&self) -> &LaunchConfig {
        &self.config
    }

    /// The adapter's capabilities (default until `initialize` answered).
    pub fn capabilities(&self) -> &Capabilities {
        &self.caps
    }

    /// Where the debuggee is.
    pub fn state(&self) -> &DebugState {
        &self.state
    }

    /// True once the session ended.
    pub fn is_terminated(&self) -> bool {
        self.state == DebugState::Terminated
    }

    /// The stack of the last stop (empty while running).
    pub fn frames(&self) -> &[StackFrame] {
        &self.frames
    }

    /// The threads the adapter reported so far.
    pub fn threads(&self) -> &[Thread] {
        &self.threads
    }

    /// The breakpoints by file, as last set.
    pub fn breakpoints(&self) -> &BTreeMap<PathBuf, Vec<SourceBreakpoint>> {
        &self.breakpoints
    }

    /// The adapter process's id, if it was started here.
    pub fn adapter_pid(&self) -> Option<u32> {
        self.client.pid()
    }

    fn send(
        &mut self,
        purpose: Purpose,
        command: &str,
        args: Value,
        timeout: Option<Duration>,
    ) -> Result<i64, String> {
        match self.client.send_request_with(command, args, timeout) {
            Ok(seq) => {
                self.pending.insert(seq, purpose);
                Ok(seq)
            }
            Err(e) => Err(format!("cannot send {command}: {e}")),
        }
    }

    /// [`send`](Self::send) with the default timeout, reporting a failure as
    /// an event.
    fn request(&mut self, purpose: Purpose, command: &str, args: Value) {
        if let Err(e) = self.send(purpose, command, args, Some(crate::client::DEFAULT_TIMEOUT)) {
            self.out.push(SessionEvent::Error(e));
        }
    }

    /// Handles everything that arrived and returns what the UI should know.
    pub fn poll(&mut self) -> Vec<SessionEvent> {
        while let Some(item) = self.client.try_next() {
            self.handle(item);
        }
        std::mem::take(&mut self.out)
    }

    /// Like [`poll`](Self::poll), but waits up to `wait` for the first item
    /// (tests and scripts).
    pub fn poll_wait(&mut self, wait: Duration) -> Vec<SessionEvent> {
        if self.out.is_empty()
            && let Some(item) = self.client.next_timeout(wait)
        {
            self.handle(item);
        }
        self.poll()
    }

    fn handle(&mut self, item: Incoming) {
        match item {
            Incoming::Response(r) => self.on_response(r),
            Incoming::Event(e) => self.on_event(e),
            Incoming::Request(r) => self.on_reverse_request(&r),
            Incoming::Stderr(line) => self.out.push(SessionEvent::Output {
                category: "adapter".into(),
                text: format!("{line}\n"),
            }),
            Incoming::Garbage(text) => self.out.push(SessionEvent::Output {
                category: "adapter".into(),
                text: format!("[unreadable message from the adapter: {text}]\n"),
            }),
            Incoming::Timeout { seq, command } => {
                let purpose = self.pending.remove(&seq);
                self.out.push(SessionEvent::Error(format!(
                    "The debug adapter did not answer \"{command}\""
                )));
                if matches!(
                    purpose,
                    Some(Purpose::Initialize | Purpose::Terminate | Purpose::Disconnect)
                ) {
                    self.finish();
                }
            }
            Incoming::Closed => self.finish(),
        }
    }

    fn on_reverse_request(&mut self, r: &Request) {
        let msg = format!("Hyperlime does not support \"{}\"", r.command);
        let _ = self.client.respond(r, false, Some(msg), Value::Null);
    }

    fn on_response(&mut self, r: Response) {
        let Some(purpose) = self.pending.remove(&r.request_seq) else {
            return;
        };
        if !r.success {
            let text = r.error_text();
            match purpose {
                Purpose::Initialize | Purpose::Launch => {
                    self.out
                        .push(SessionEvent::Error(format!("{} failed: {text}", r.command)));
                    self.shut_down();
                }
                // Stopping an adapter that is already going away.
                Purpose::Terminate => {
                    if !self.disconnect_sent {
                        self.shut_down();
                    }
                }
                Purpose::Disconnect => self.finish(),
                _ => self
                    .out
                    .push(SessionEvent::Error(format!("{}: {text}", r.command))),
            }
            return;
        }
        match purpose {
            Purpose::Initialize => {
                self.caps = serde_json::from_value(r.body).unwrap_or_default();
                let command = self.config.request.command();
                let args = Value::Object(self.config.arguments.clone());
                // `launch` may be answered only after the configuration is
                // done (debugpy), so it gets no deadline.
                if let Err(e) = self.send(Purpose::Launch, command, args, None) {
                    self.out.push(SessionEvent::Error(e));
                    self.finish();
                }
            }
            Purpose::Launch | Purpose::ConfigurationDone => {
                if self.state == DebugState::Starting && self.configured {
                    self.state = DebugState::Running;
                    self.out.push(SessionEvent::Running);
                }
            }
            Purpose::SetBreakpoints(path) => {
                let breakpoints: Vec<Breakpoint> = r
                    .body
                    .get("breakpoints")
                    .cloned()
                    .and_then(|v| serde_json::from_value(v).ok())
                    .unwrap_or_default();
                self.out
                    .push(SessionEvent::Breakpoints { path, breakpoints });
            }
            Purpose::SetExceptionBreakpoints | Purpose::Resume | Purpose::Pause => {}
            Purpose::Threads { pause, stopped } => {
                self.threads = r
                    .body
                    .get("threads")
                    .cloned()
                    .and_then(|v| serde_json::from_value(v).ok())
                    .unwrap_or_default();
                let Some(first) = self.threads.first().map(|t| t.id) else {
                    return;
                };
                self.thread_id.get_or_insert(first);
                if pause {
                    self.request(Purpose::Pause, "pause", json!({ "threadId": first }));
                }
                if let Some(stopped) = stopped {
                    if let DebugState::Stopped { thread_id, .. } = &mut self.state {
                        *thread_id = first;
                    }
                    self.fetch_stack(first, stopped);
                }
            }
            Purpose::StackTrace { thread_id, stopped } => {
                self.frames = r
                    .body
                    .get("stackFrames")
                    .cloned()
                    .and_then(|v| serde_json::from_value(v).ok())
                    .unwrap_or_default();
                // A stop that is already over (continued meanwhile).
                if !matches!(&self.state, DebugState::Stopped { thread_id: t, .. } if *t == thread_id)
                {
                    return;
                }
                let description = stopped.text.clone().or(stopped.description.clone());
                self.out.push(SessionEvent::Stopped {
                    thread_id,
                    reason: stopped.reason,
                    description,
                    frames: self.frames.clone(),
                });
                if let Some(top) = self.frames.first().map(|f| f.id) {
                    self.select_frame(top);
                }
            }
            Purpose::Scopes(frame_id) => {
                let scopes: Vec<Scope> = r
                    .body
                    .get("scopes")
                    .cloned()
                    .and_then(|v| serde_json::from_value(v).ok())
                    .unwrap_or_default();
                for s in &scopes {
                    if !s.expensive && s.variables_reference > 0 {
                        self.request_variables(s.variables_reference);
                    }
                }
                self.out.push(SessionEvent::Scopes { frame_id, scopes });
            }
            Purpose::Variables(reference) => {
                let variables: Vec<Variable> = r
                    .body
                    .get("variables")
                    .cloned()
                    .and_then(|v| serde_json::from_value(v).ok())
                    .unwrap_or_default();
                self.out.push(SessionEvent::Variables {
                    reference,
                    variables,
                });
            }
            Purpose::Terminate => {}
            Purpose::Disconnect => self.finish(),
        }
    }

    fn on_event(&mut self, e: Event) {
        match e.event.as_str() {
            "initialized" => self.configure(),
            "stopped" => {
                let body: StoppedEventBody = e.body_as().unwrap_or_default();
                let thread = body.thread_id.or(self.thread_id);
                self.frames.clear();
                self.state = DebugState::Stopped {
                    thread_id: thread.unwrap_or(0),
                    reason: body.reason.clone(),
                };
                match thread {
                    Some(t) => {
                        self.thread_id = Some(t);
                        self.fetch_stack(t, body);
                    }
                    None => self.request(
                        Purpose::Threads {
                            pause: false,
                            stopped: Some(body),
                        },
                        "threads",
                        Value::Null,
                    ),
                }
            }
            "continued" => self.set_running(),
            "exited" => {
                self.exit_code = e.body.get("exitCode").and_then(Value::as_i64);
            }
            "terminated" => {
                if !self.disconnect_sent {
                    self.shut_down();
                }
            }
            "output" => {
                let body: OutputEventBody = e.body_as().unwrap_or_default();
                let category = body.category.unwrap_or_else(|| "console".into());
                if category != "telemetry" && !body.output.is_empty() {
                    self.out.push(SessionEvent::Output {
                        category,
                        text: body.output,
                    });
                }
            }
            "thread" => {
                let id = e.body.get("threadId").and_then(Value::as_i64);
                let reason = e.body.get("reason").and_then(Value::as_str);
                match (id, reason) {
                    (Some(id), Some("started")) => {
                        if !self.threads.iter().any(|t| t.id == id) {
                            self.threads.push(Thread {
                                id,
                                name: String::new(),
                            });
                        }
                        self.thread_id.get_or_insert(id);
                    }
                    (Some(id), Some("exited")) => {
                        self.threads.retain(|t| t.id != id);
                        if self.thread_id == Some(id) {
                            self.thread_id = self.threads.first().map(|t| t.id);
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    /// `initialized`: breakpoints, exception breakpoints, `configurationDone`.
    fn configure(&mut self) {
        self.configured = true;
        let files: Vec<PathBuf> = self.breakpoints.keys().cloned().collect();
        for path in files {
            self.send_breakpoints(&path);
        }
        if !self.caps.exception_breakpoint_filters.is_empty() {
            self.request(
                Purpose::SetExceptionBreakpoints,
                "setExceptionBreakpoints",
                json!({ "filters": [] }),
            );
        }
        if self.caps.supports_configuration_done_request {
            self.request(Purpose::ConfigurationDone, "configurationDone", Value::Null);
        } else if self.state == DebugState::Starting {
            self.state = DebugState::Running;
            self.out.push(SessionEvent::Running);
        }
    }

    fn send_breakpoints(&mut self, path: &Path) {
        let caps = &self.caps;
        let bps: Vec<SourceBreakpoint> = self
            .breakpoints
            .get(path)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .map(|mut b| {
                if !caps.supports_conditional_breakpoints {
                    b.condition = None;
                }
                if !caps.supports_hit_conditional_breakpoints {
                    b.hit_condition = None;
                }
                if !caps.supports_log_points {
                    b.log_message = None;
                }
                b
            })
            .collect();
        let lines: Vec<i64> = bps.iter().map(|b| b.line).collect();
        let source = Source {
            name: path.file_name().map(|n| n.to_string_lossy().into_owned()),
            path: Some(path.to_string_lossy().into_owned()),
            source_reference: None,
        };
        self.request(
            Purpose::SetBreakpoints(path.to_path_buf()),
            "setBreakpoints",
            json!({
                "source": source,
                "breakpoints": bps,
                "lines": lines,
                "sourceModified": false,
            }),
        );
    }

    fn fetch_stack(&mut self, thread_id: i64, stopped: StoppedEventBody) {
        self.request(
            Purpose::StackTrace { thread_id, stopped },
            "stackTrace",
            json!({"threadId": thread_id, "startFrame": 0, "levels": STACK_LEVELS}),
        );
    }

    fn set_running(&mut self) {
        if matches!(
            self.state,
            DebugState::Stopped { .. } | DebugState::Starting
        ) {
            self.state = DebugState::Running;
            self.frames.clear();
            self.out.push(SessionEvent::Running);
        }
    }

    /// Replaces the breakpoints of `path` (an empty list clears them) and
    /// sends them if the adapter is configured.
    pub fn set_breakpoints(&mut self, path: &Path, breakpoints: Vec<SourceBreakpoint>) {
        if self.breakpoints.get(path) == Some(&breakpoints) {
            return;
        }
        self.breakpoints.insert(path.to_path_buf(), breakpoints);
        if self.configured && !self.is_terminated() {
            self.send_breakpoints(path);
        }
    }

    fn resume(&mut self, command: &str) -> Result<(), String> {
        let DebugState::Stopped { thread_id, .. } = self.state else {
            return Err("The debuggee is not stopped".into());
        };
        self.request(Purpose::Resume, command, json!({ "threadId": thread_id }));
        self.set_running();
        Ok(())
    }

    /// `continue`.
    pub fn continue_(&mut self) -> Result<(), String> {
        self.resume("continue")
    }

    /// `next` (step over).
    pub fn step_over(&mut self) -> Result<(), String> {
        self.resume("next")
    }

    /// `stepIn`.
    pub fn step_into(&mut self) -> Result<(), String> {
        self.resume("stepIn")
    }

    /// `stepOut`.
    pub fn step_out(&mut self) -> Result<(), String> {
        self.resume("stepOut")
    }

    /// `pause` (the last known thread, else the first one `threads` lists).
    pub fn pause(&mut self) -> Result<(), String> {
        if self.state != DebugState::Running {
            return Err("The debuggee is not running".into());
        }
        match self.thread_id {
            Some(t) => self.request(Purpose::Pause, "pause", json!({ "threadId": t })),
            None => self.request(
                Purpose::Threads {
                    pause: true,
                    stopped: None,
                },
                "threads",
                Value::Null,
            ),
        }
        Ok(())
    }

    /// Asks for the scopes of `frame_id` (and then their variables).
    pub fn select_frame(&mut self, frame_id: i64) {
        self.request(
            Purpose::Scopes(frame_id),
            "scopes",
            json!({ "frameId": frame_id }),
        );
    }

    /// Asks for the variables behind `reference`.
    pub fn request_variables(&mut self, reference: i64) {
        self.request(
            Purpose::Variables(reference),
            "variables",
            json!({ "variablesReference": reference }),
        );
    }

    /// Ends the session: `terminate` when the adapter supports it (a
    /// launched debuggee may clean up), else `disconnect`. Asked again while
    /// the adapter has not finished, the adapter is killed.
    pub fn stop(&mut self) {
        if self.is_terminated() {
            return;
        }
        if self.stopping {
            self.client.shutdown(Duration::ZERO);
            self.finish();
            return;
        }
        self.stopping = true;
        if self.state == DebugState::Starting && !self.configured {
            self.shut_down();
            return;
        }
        if self.caps.supports_terminate_request && self.config.request == RequestKind::Launch {
            self.request(Purpose::Terminate, "terminate", json!({"restart": false}));
        } else {
            self.shut_down();
        }
    }

    /// `disconnect`, terminating a launched debuggee.
    fn shut_down(&mut self) {
        self.stopping = true;
        self.disconnect_sent = true;
        let terminate = self.config.request == RequestKind::Launch;
        let sent = self.send(
            Purpose::Disconnect,
            "disconnect",
            json!({"restart": false, "terminateDebuggee": terminate}),
            Some(Duration::from_secs(3)),
        );
        if sent.is_err() {
            self.finish();
        }
    }

    fn finish(&mut self) {
        if self.is_terminated() {
            return;
        }
        self.state = DebugState::Terminated;
        self.frames.clear();
        self.out.push(SessionEvent::Terminated {
            exit_code: self.exit_code,
        });
        self.client.shutdown(Duration::from_millis(300));
    }
}
