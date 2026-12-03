//! A connection to a debug adapter: a child process on stdio, or a TCP
//! socket (an adapter running as a server, started by us or already
//! listening).
//!
//! The client numbers and sends requests and never blocks the caller on
//! the adapter: a reader thread parses the incoming messages and queues
//! them; [`DapClient::try_next`] hands them out one at a time, together with
//! [`Incoming::Timeout`] for requests that got no answer in time. A `wake`
//! callback runs after every queued message, so an event loop knows to poll.

use std::collections::{HashMap, VecDeque};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::framing::{read_message, write_message};
use crate::protocol::{Event, ProtocolMessage, Request, Response};

/// Callback the reader threads run after queueing each message.
pub type Wake = Arc<dyn Fn() + Send + Sync>;

/// How long requests wait for their response unless told otherwise.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);

/// How long [`DapClient::spawn`] keeps trying to reach a TCP adapter.
const CONNECT_PATIENCE: Duration = Duration::from_secs(10);

/// How to start or reach a debug adapter (the `debug_adapters` setting).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AdapterSpec {
    /// The program and its arguments; empty when the adapter is already
    /// running (then `connect` must be set).
    pub command: Vec<String>,
    /// The adapter's working directory.
    pub cwd: Option<PathBuf>,
    /// Extra environment variables for the adapter.
    pub env: Vec<(String, String)>,
    /// Talk TCP to `(host, port)` instead of the process's stdio.
    pub connect: Option<(String, u16)>,
}

impl AdapterSpec {
    /// Reads `{"command": [..] | "cmd", "cwd"?, "env"?: {..}, "connect"?:
    /// {"host"?, "port"} | "port"?}`.
    pub fn from_json(v: &Value) -> Result<AdapterSpec, String> {
        let command: Vec<String> = match v.get("command") {
            Some(Value::String(s)) => vec![s.clone()],
            Some(Value::Array(a)) => a
                .iter()
                .map(|x| {
                    x.as_str()
                        .map(str::to_owned)
                        .ok_or("\"command\" must list strings")
                })
                .collect::<Result<_, _>>()?,
            None | Some(Value::Null) => Vec::new(),
            Some(_) => return Err("\"command\" must be a list of strings".into()),
        };
        let cwd = v.get("cwd").and_then(Value::as_str).map(PathBuf::from);
        let env = v
            .get("env")
            .and_then(Value::as_object)
            .map(|m| {
                m.iter()
                    .map(|(k, v)| {
                        let v = v.as_str().map_or_else(|| v.to_string(), str::to_owned);
                        (k.clone(), v)
                    })
                    .collect()
            })
            .unwrap_or_default();
        let port_of = |p: Option<&Value>| -> Result<Option<u16>, String> {
            match p {
                None | Some(Value::Null) => Ok(None),
                Some(p) => p
                    .as_u64()
                    .and_then(|p| u16::try_from(p).ok())
                    .map(Some)
                    .ok_or_else(|| format!("bad port {p}")),
            }
        };
        let connect = match v.get("connect") {
            Some(c @ Value::Object(_)) => {
                let host = c
                    .get("host")
                    .and_then(Value::as_str)
                    .unwrap_or("127.0.0.1")
                    .to_owned();
                let port = port_of(c.get("port"))?.ok_or("\"connect\" needs a \"port\"")?;
                Some((host, port))
            }
            _ => port_of(v.get("port"))?.map(|p| ("127.0.0.1".to_owned(), p)),
        };
        if command.is_empty() && connect.is_none() {
            return Err("an adapter needs a \"command\" or a \"connect\" port".into());
        }
        Ok(AdapterSpec {
            command,
            cwd,
            env,
            connect,
        })
    }
}

/// Traffic from the adapter, in arrival order.
#[derive(Debug, Clone, PartialEq)]
pub enum Incoming {
    /// The answer to one of our requests.
    Response(Response),
    /// An event.
    Event(Event),
    /// A reverse request (`runInTerminal`, `startDebugging`); answer it
    /// with [`DapClient::respond`].
    Request(Request),
    /// A line the adapter process wrote to stderr (or to stdout, for an
    /// adapter reached over TCP).
    Stderr(String),
    /// Request `seq` got no answer in time; a late answer is dropped.
    Timeout {
        /// The request's sequence number.
        seq: i64,
        /// Its command.
        command: String,
    },
    /// Something that was not a protocol message.
    Garbage(String),
    /// The connection ended; nothing more will arrive.
    Closed,
}

/// Why a blocking request produced no response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DapError {
    /// No answer in time.
    Timeout,
    /// The connection is gone.
    Closed,
    /// Writing failed.
    Io(String),
}

impl std::fmt::Display for DapError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DapError::Timeout => write!(f, "the debug adapter did not answer in time"),
            DapError::Closed => write!(f, "the debug adapter is not running"),
            DapError::Io(e) => write!(f, "cannot write to the debug adapter: {e}"),
        }
    }
}

impl std::error::Error for DapError {}

/// A request waiting for its response.
#[derive(Debug)]
struct Pending {
    command: String,
    deadline: Option<Instant>,
}

/// A connection to one debug adapter. Dropping it kills a spawned adapter.
pub struct DapClient {
    writer: Box<dyn Write + Send>,
    rx: Receiver<Incoming>,
    next_seq: i64,
    pending: HashMap<i64, Pending>,
    /// Sequence numbers that timed out (their late answers are dropped).
    abandoned: Vec<i64>,
    backlog: VecDeque<Incoming>,
    child: Option<Child>,
    closed: bool,
    /// [`Incoming::Closed`] was handed out.
    closed_reported: bool,
}

impl std::fmt::Debug for DapClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DapClient")
            .field("next_seq", &self.next_seq)
            .field("pending", &self.pending.len())
            .field("pid", &self.child.as_ref().map(Child::id))
            .field("closed", &self.closed)
            .finish_non_exhaustive()
    }
}

/// Reads messages from `reader` until it ends, queueing them on `tx`.
fn spawn_reader(reader: impl BufRead + Send + 'static, tx: Sender<Incoming>, wake: Wake) {
    let _ = thread::Builder::new()
        .name("hl-dap-reader".into())
        .spawn(move || {
            let mut reader = reader;
            loop {
                let item = match read_message(&mut reader) {
                    Ok(Some(v)) => match serde_json::from_value::<ProtocolMessage>(v.clone()) {
                        Ok(ProtocolMessage::Response(r)) => Incoming::Response(r),
                        Ok(ProtocolMessage::Event(e)) => Incoming::Event(e),
                        Ok(ProtocolMessage::Request(r)) => Incoming::Request(r),
                        Err(_) => Incoming::Garbage(v.to_string()),
                    },
                    Ok(None) => break,
                    Err(e) => {
                        let _ = tx.send(Incoming::Garbage(e.to_string()));
                        break;
                    }
                };
                if tx.send(item).is_err() {
                    return;
                }
                wake();
            }
            let _ = tx.send(Incoming::Closed);
            wake();
        });
}

/// Forwards the lines of `stream` as [`Incoming::Stderr`].
fn spawn_lines(stream: impl Read + Send + 'static, tx: Sender<Incoming>, wake: Wake) {
    let _ = thread::Builder::new()
        .name("hl-dap-stderr".into())
        .spawn(move || {
            for line in BufReader::new(stream).lines() {
                let Ok(line) = line else { break };
                if tx.send(Incoming::Stderr(line)).is_err() {
                    return;
                }
                wake();
            }
        });
}

impl DapClient {
    /// A client over an existing pair of streams (`reader`: the adapter's
    /// output, `writer`: its input).
    pub fn from_streams(
        reader: impl BufRead + Send + 'static,
        writer: impl Write + Send + 'static,
        wake: Wake,
    ) -> DapClient {
        let (tx, rx) = mpsc::channel();
        spawn_reader(reader, tx, wake);
        DapClient::with_channel(Box::new(writer), rx, None)
    }

    fn with_channel(
        writer: Box<dyn Write + Send>,
        rx: Receiver<Incoming>,
        child: Option<Child>,
    ) -> DapClient {
        DapClient {
            writer,
            rx,
            next_seq: 1,
            pending: HashMap::new(),
            abandoned: Vec::new(),
            backlog: VecDeque::new(),
            child,
            closed: false,
            closed_reported: false,
        }
    }

    /// Starts (and/or connects to) the adapter `spec` describes.
    pub fn spawn(spec: &AdapterSpec, wake: Wake) -> io::Result<DapClient> {
        let (tx, rx) = mpsc::channel();
        let mut child = match spec.command.split_first() {
            Some((program, args)) => {
                let mut cmd = Command::new(program);
                cmd.args(args);
                if let Some(cwd) = &spec.cwd {
                    cmd.current_dir(cwd);
                }
                cmd.envs(spec.env.iter().map(|(k, v)| (k, v)));
                if spec.connect.is_some() {
                    cmd.stdin(Stdio::null());
                } else {
                    cmd.stdin(Stdio::piped());
                }
                cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
                let mut child = cmd
                    .spawn()
                    .map_err(|e| io::Error::new(e.kind(), format!("cannot run {program}: {e}")))?;
                if let Some(err) = child.stderr.take() {
                    spawn_lines(err, tx.clone(), wake.clone());
                }
                Some(child)
            }
            None => None,
        };
        let writer: Box<dyn Write + Send> = match &spec.connect {
            Some((host, port)) => {
                if let Some(out) = child.as_mut().and_then(|c| c.stdout.take()) {
                    spawn_lines(out, tx.clone(), wake.clone());
                }
                let stream = match connect_with_retries(host, *port, child.as_mut()) {
                    Ok(s) => s,
                    Err(e) => {
                        if let Some(c) = &mut child {
                            let _ = c.kill();
                            let _ = c.wait();
                        }
                        return Err(e);
                    }
                };
                spawn_reader(BufReader::new(stream.try_clone()?), tx, wake);
                Box::new(stream)
            }
            None => {
                let c = child
                    .as_mut()
                    .expect("from_json requires a command or a port");
                let (Some(stdin), Some(stdout)) = (c.stdin.take(), c.stdout.take()) else {
                    let _ = c.kill();
                    return Err(io::Error::other("adapter stdio not piped"));
                };
                spawn_reader(BufReader::new(stdout), tx, wake);
                Box::new(stdin)
            }
        };
        Ok(DapClient::with_channel(writer, rx, child))
    }

    /// The adapter process's id, if we started one.
    pub fn pid(&self) -> Option<u32> {
        self.child.as_ref().map(Child::id)
    }

    /// True once the connection ended or a write failed.
    pub fn is_closed(&self) -> bool {
        self.closed
    }

    fn write(&mut self, msg: &ProtocolMessage) -> io::Result<()> {
        if self.closed {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "closed"));
        }
        let v = serde_json::to_value(msg).map_err(io::Error::other)?;
        let r = write_message(&mut self.writer, &v);
        if r.is_err() {
            self.closed = true;
        }
        r
    }

    /// Sends request `command` and returns its sequence number. Without an
    /// answer within [`DEFAULT_TIMEOUT`], an [`Incoming::Timeout`] is
    /// reported (see [`send_request_with`](Self::send_request_with) for
    /// another limit).
    pub fn send_request(&mut self, command: &str, arguments: Value) -> io::Result<i64> {
        self.send_request_with(command, arguments, Some(DEFAULT_TIMEOUT))
    }

    /// Like [`send_request`](Self::send_request) with an explicit limit
    /// (`None`: wait forever).
    pub fn send_request_with(
        &mut self,
        command: &str,
        arguments: Value,
        timeout: Option<Duration>,
    ) -> io::Result<i64> {
        let seq = self.next_seq;
        self.next_seq += 1;
        self.write(&crate::protocol::request(seq, command, arguments))?;
        self.pending.insert(
            seq,
            Pending {
                command: command.to_owned(),
                deadline: timeout.map(|t| Instant::now() + t),
            },
        );
        Ok(seq)
    }

    /// Answers the adapter's reverse request `req`.
    pub fn respond(
        &mut self,
        req: &Request,
        success: bool,
        message: Option<String>,
        body: Value,
    ) -> io::Result<()> {
        let seq = self.next_seq;
        self.next_seq += 1;
        self.write(&ProtocolMessage::Response(Response {
            seq,
            request_seq: req.seq,
            success,
            command: req.command.clone(),
            message,
            body,
        }))
    }

    /// The commands still waiting for an answer, by sequence number.
    pub fn pending(&self) -> Vec<(i64, String)> {
        let mut v: Vec<(i64, String)> = self
            .pending
            .iter()
            .map(|(s, p)| (*s, p.command.clone()))
            .collect();
        v.sort();
        v
    }

    /// Bookkeeping for one item from the reader: drops late answers and
    /// marks answered requests. `None` when the item is swallowed.
    fn accept(&mut self, item: Incoming) -> Option<Incoming> {
        match &item {
            Incoming::Response(r) => {
                if let Some(i) = self.abandoned.iter().position(|s| *s == r.request_seq) {
                    self.abandoned.swap_remove(i);
                    return None;
                }
                self.pending.remove(&r.request_seq);
            }
            Incoming::Closed => {
                self.closed = true;
                if self.closed_reported {
                    return None;
                }
                self.closed_reported = true;
            }
            _ => {}
        }
        Some(item)
    }

    /// The first pending request past its deadline, reported (once) as a
    /// timeout.
    fn expired(&mut self) -> Option<Incoming> {
        let now = Instant::now();
        let seq = self
            .pending
            .iter()
            .filter(|(_, p)| p.deadline.is_some_and(|d| d <= now))
            .map(|(s, _)| *s)
            .min()?;
        let p = self.pending.remove(&seq)?;
        self.abandoned.push(seq);
        Some(Incoming::Timeout {
            seq,
            command: p.command,
        })
    }

    /// The next item, without waiting.
    pub fn try_next(&mut self) -> Option<Incoming> {
        if let Some(i) = self.backlog.pop_front() {
            return Some(i);
        }
        loop {
            match self.rx.try_recv() {
                Ok(item) => {
                    if let Some(i) = self.accept(item) {
                        return Some(i);
                    }
                }
                Err(TryRecvError::Empty) => return self.expired(),
                Err(TryRecvError::Disconnected) => {
                    return self.accept(Incoming::Closed).or_else(|| self.expired());
                }
            }
        }
    }

    /// The next item, waiting up to `wait` for one.
    pub fn next_timeout(&mut self, wait: Duration) -> Option<Incoming> {
        let end = Instant::now() + wait;
        loop {
            if let Some(i) = self.try_next() {
                return Some(i);
            }
            let now = Instant::now();
            if now >= end || self.closed_reported {
                return None;
            }
            let mut slice = end - now;
            if let Some(d) = self.pending.values().filter_map(|p| p.deadline).min() {
                slice = slice.min(d.saturating_duration_since(now) + Duration::from_millis(1));
            }
            match self.rx.recv_timeout(slice) {
                Ok(item) => {
                    if let Some(i) = self.accept(item) {
                        return Some(i);
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    return self.accept(Incoming::Closed);
                }
            }
        }
    }

    /// Sends `command` and waits up to `timeout` for its answer. Everything
    /// else that arrives meanwhile is kept for [`try_next`](Self::try_next).
    pub fn request_blocking(
        &mut self,
        command: &str,
        arguments: Value,
        timeout: Duration,
    ) -> Result<Response, DapError> {
        let seq = self
            .send_request_with(command, arguments, None)
            .map_err(|e| DapError::Io(e.to_string()))?;
        let end = Instant::now() + timeout;
        let mut held = Vec::new();
        let result = loop {
            let now = Instant::now();
            if now >= end {
                self.pending.remove(&seq);
                self.abandoned.push(seq);
                break Err(DapError::Timeout);
            }
            match self.rx.recv_timeout(end - now) {
                Ok(item) => match self.accept(item) {
                    Some(Incoming::Response(r)) if r.request_seq == seq => break Ok(r),
                    Some(Incoming::Closed) => {
                        held.push(Incoming::Closed);
                        break Err(DapError::Closed);
                    }
                    Some(other) => held.push(other),
                    None => {}
                },
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    if let Some(c) = self.accept(Incoming::Closed) {
                        held.push(c);
                    }
                    break Err(DapError::Closed);
                }
            }
        };
        self.backlog.extend(held);
        result
    }

    /// True while the adapter process we started is alive (always true for
    /// a TCP adapter we did not start, until the connection closes).
    pub fn is_running(&mut self) -> bool {
        match &mut self.child {
            Some(c) => matches!(c.try_wait(), Ok(None)),
            None => !self.closed,
        }
    }

    /// Waits up to `grace` for a spawned adapter to exit, then kills it.
    pub fn shutdown(&mut self, grace: Duration) {
        let Some(child) = &mut self.child else {
            return;
        };
        let end = Instant::now() + grace;
        while Instant::now() < end {
            if !matches!(child.try_wait(), Ok(None)) {
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        let _ = child.kill();
        let _ = child.wait();
    }
}

impl Drop for DapClient {
    fn drop(&mut self) {
        if let Some(c) = &mut self.child
            && matches!(c.try_wait(), Ok(None))
        {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

/// Connects to `host:port`, retrying while the adapter starts up (and
/// giving up early when `child` exits).
fn connect_with_retries(
    host: &str,
    port: u16,
    mut child: Option<&mut Child>,
) -> io::Result<TcpStream> {
    let end = Instant::now() + CONNECT_PATIENCE;
    loop {
        match TcpStream::connect((host, port)) {
            Ok(s) => {
                let _ = s.set_nodelay(true);
                return Ok(s);
            }
            Err(e) => {
                if let Some(c) = child.as_deref_mut()
                    && !matches!(c.try_wait(), Ok(None))
                {
                    return Err(io::Error::new(
                        e.kind(),
                        format!(
                            "the adapter exited before accepting a connection on {host}:{port}"
                        ),
                    ));
                }
                if Instant::now() >= end {
                    return Err(io::Error::new(
                        e.kind(),
                        format!("cannot connect to {host}:{port}: {e}"),
                    ));
                }
                thread::sleep(Duration::from_millis(100));
            }
        }
    }
}
