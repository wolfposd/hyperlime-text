//! The editor side of the plugin-host protocol (`docs/plugin-protocol.md`):
//! newline-delimited JSON messages over a pair of byte streams, with requests
//! in both directions.
//!
//! [`Peer`] owns the writing half and a reader thread for the other. Its
//! [`call`](Peer::call) blocks until the response arrives but keeps serving
//! the other side's requests meanwhile (a plugin command calling back into
//! the editor), and gives up after a timeout. Outside calls, the owner drains
//! traffic with [`poll`](Peer::poll); the reader thread runs a `wake`
//! callback for every message so an event loop knows to do that.
//! [`HostProcess`] spawns a child process and wires its stdio into a `Peer`.

mod message;
mod process;

use std::collections::{HashSet, VecDeque};
use std::io::{self, BufRead, Write};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

pub use message::{Message, ParseError};
pub use process::HostProcess;

/// Callback the reader thread runs after queueing each message.
pub type Wake = Arc<dyn Fn() + Send + Sync>;

/// Traffic from the peer that the owner has to handle.
#[derive(Debug, Clone, PartialEq)]
pub enum Incoming {
    /// A request; answer it with [`Peer::respond`].
    Request {
        id: u64,
        method: String,
        params: Value,
    },
    /// A notification (no answer).
    Notification { method: String, params: Value },
    /// The stream ended or broke; nothing more will arrive.
    Closed,
}

/// Why a [`Peer::call`] produced no result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallError {
    /// No response in time. A late one is dropped.
    Timeout,
    /// The peer is gone.
    Closed,
    /// The peer answered with an error.
    Remote(String),
    /// Writing the request failed.
    Io(String),
}

impl std::fmt::Display for CallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CallError::Timeout => write!(f, "timed out"),
            CallError::Closed => write!(f, "plugin host is not running"),
            CallError::Remote(e) => write!(f, "{e}"),
            CallError::Io(e) => write!(f, "write failed: {e}"),
        }
    }
}

impl std::error::Error for CallError {}

/// What the reader thread sends: a message, or the end of the stream.
enum Event {
    Msg(Message),
    /// A line that isn't a protocol message (logged by the owner).
    Garbage(String),
    Eof,
}

/// One end of a protocol connection.
pub struct Peer {
    writer: Box<dyn Write + Send>,
    rx: Receiver<Event>,
    next_id: u64,
    /// Ids of our requests that timed out; their late responses are dropped.
    abandoned: HashSet<u64>,
    /// Traffic that arrived during a [`call`](Self::call), for the next poll.
    backlog: VecDeque<Incoming>,
    /// Lines that didn't parse, for the next poll's caller to log.
    garbage: Vec<String>,
    closed: bool,
}

impl std::fmt::Debug for Peer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Peer")
            .field("next_id", &self.next_id)
            .field("closed", &self.closed)
            .finish_non_exhaustive()
    }
}

impl Peer {
    /// Connects over `reader` (the peer's output) and `writer` (its input).
    /// Spawns a thread that reads `reader` until it ends, calling `wake`
    /// after every line.
    pub fn new(
        reader: impl BufRead + Send + 'static,
        writer: impl Write + Send + 'static,
        wake: Wake,
    ) -> Peer {
        let (tx, rx) = mpsc::channel();
        thread::Builder::new()
            .name("hl-ipc-reader".into())
            .spawn(move || {
                for line in reader.lines() {
                    let Ok(line) = line else { break };
                    if line.trim().is_empty() {
                        continue;
                    }
                    let ev = match Message::parse(&line) {
                        Ok(m) => Event::Msg(m),
                        Err(_) => Event::Garbage(line),
                    };
                    if tx.send(ev).is_err() {
                        return;
                    }
                    wake();
                }
                let _ = tx.send(Event::Eof);
                wake();
            })
            .expect("spawn ipc reader thread");
        Peer {
            writer: Box::new(writer),
            rx,
            next_id: 1,
            abandoned: HashSet::new(),
            backlog: VecDeque::new(),
            garbage: Vec::new(),
            closed: false,
        }
    }

    /// True once the peer's stream has ended (or a write failed).
    pub fn is_closed(&self) -> bool {
        self.closed
    }

    fn send(&mut self, m: &Message) -> io::Result<()> {
        if self.closed {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "closed"));
        }
        let mut line = m.to_line();
        line.push('\n');
        let r = self
            .writer
            .write_all(line.as_bytes())
            .and_then(|()| self.writer.flush());
        if r.is_err() {
            self.closed = true;
        }
        r
    }

    /// Sends a notification.
    pub fn notify(&mut self, method: &str, params: Value) -> io::Result<()> {
        self.send(&Message::Notification {
            method: method.into(),
            params,
        })
    }

    /// Answers the peer's request `id`.
    pub fn respond(&mut self, id: u64, result: Result<Value, String>) -> io::Result<()> {
        self.send(&Message::Response { id, result })
    }

    /// Sends a request and waits up to `timeout` for its response. Requests
    /// the peer makes meanwhile, and those a restricted call put off, go to
    /// `serve` and are answered right away; notifications are kept for the next [`poll`](Self::poll).
    pub fn call(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
        serve: &mut dyn FnMut(&str, Value) -> Result<Value, String>,
    ) -> Result<Value, CallError> {
        self.call_inner(method, params, timeout, serve, false)
    }

    /// Like [`call`](Self::call), but only the peer's requests made while
    /// handling this one go to `serve`. Requests the peer marks as
    /// independent (`"_hl_top": true` in their params: sent from a timer or
    /// another thread) wait for the next [`poll`](Self::poll) or `call`, so a
    /// restricted `serve` (a query that only sees one view) never answers
    /// them.
    pub fn call_nested_only(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
        serve: &mut dyn FnMut(&str, Value) -> Result<Value, String>,
    ) -> Result<Value, CallError> {
        self.call_inner(method, params, timeout, serve, true)
    }

    fn call_inner(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
        serve: &mut dyn FnMut(&str, Value) -> Result<Value, String>,
        defer_independent: bool,
    ) -> Result<Value, CallError> {
        if self.closed {
            return Err(CallError::Closed);
        }
        if !defer_independent {
            self.serve_put_off(serve)?;
        }
        let id = self.next_id;
        self.next_id += 1;
        self.send(&Message::Request {
            id,
            method: method.into(),
            params,
        })
        .map_err(|e| match e.kind() {
            io::ErrorKind::BrokenPipe => CallError::Closed,
            _ => CallError::Io(e.to_string()),
        })?;
        let mut deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let ev = match self.rx.recv_timeout(left) {
                Ok(ev) => ev,
                Err(RecvTimeoutError::Timeout) => {
                    self.abandoned.insert(id);
                    return Err(CallError::Timeout);
                }
                Err(RecvTimeoutError::Disconnected) => {
                    self.closed = true;
                    return Err(CallError::Closed);
                }
            };
            match ev {
                Event::Msg(Message::Response { id: rid, result }) if rid == id => {
                    return result.map_err(CallError::Remote);
                }
                Event::Msg(Message::Response { id: rid, .. }) => {
                    self.abandoned.remove(&rid);
                }
                Event::Msg(Message::Request {
                    id: rid,
                    method,
                    params,
                }) if defer_independent
                    && params.get("_hl_top").and_then(Value::as_bool) == Some(true) =>
                {
                    self.backlog.push_back(Incoming::Request {
                        id: rid,
                        method,
                        params,
                    });
                }
                Event::Msg(Message::Request {
                    id: rid,
                    method,
                    params,
                }) => {
                    // The time the editor spends answering the peer (a dialog
                    // waiting for a person, say) is not the peer's own time.
                    let served = Instant::now();
                    let r = serve(&method, params);
                    deadline += served.elapsed();
                    if self.respond(rid, r).is_err() {
                        return Err(CallError::Closed);
                    }
                }
                Event::Msg(Message::Notification { method, params }) => {
                    self.backlog
                        .push_back(Incoming::Notification { method, params });
                }
                Event::Garbage(l) => self.garbage.push(l),
                Event::Eof => {
                    self.closed = true;
                    self.backlog.push_back(Incoming::Closed);
                    return Err(CallError::Closed);
                }
            }
        }
    }

    /// Answers the requests an earlier [`call_nested_only`](Self::call_nested_only)
    /// left for later. The peer may be unable to get to the next call before
    /// it has those answers, and would run into its timeout.
    fn serve_put_off(
        &mut self,
        serve: &mut dyn FnMut(&str, Value) -> Result<Value, String>,
    ) -> Result<(), CallError> {
        for inc in std::mem::take(&mut self.backlog) {
            match inc {
                Incoming::Request { id, method, params } => {
                    let r = serve(&method, params);
                    if self.respond(id, r).is_err() {
                        return Err(CallError::Closed);
                    }
                }
                other => self.backlog.push_back(other),
            }
        }
        Ok(())
    }

    /// Everything that arrived since the last poll, without blocking. The
    /// caller answers each [`Incoming::Request`] with [`respond`](Self::respond).
    /// Late responses to timed-out calls are dropped.
    pub fn poll(&mut self) -> Vec<Incoming> {
        let mut out: Vec<Incoming> = self.backlog.drain(..).collect();
        while let Ok(ev) = self.rx.try_recv() {
            out.extend(self.incoming(ev));
        }
        out
    }

    /// Like [`poll`](Self::poll), but waits up to `timeout` for traffic when
    /// there is none yet.
    pub fn wait(&mut self, timeout: Duration) -> Vec<Incoming> {
        let mut out = self.poll();
        if out.is_empty() && !self.closed {
            match self.rx.recv_timeout(timeout) {
                Ok(ev) => {
                    out.extend(self.incoming(ev));
                    out.extend(self.poll());
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => self.closed = true,
            }
        }
        out
    }

    /// What the owner has to handle of `ev`, if anything.
    fn incoming(&mut self, ev: Event) -> Option<Incoming> {
        match ev {
            Event::Msg(Message::Request { id, method, params }) => {
                Some(Incoming::Request { id, method, params })
            }
            Event::Msg(Message::Notification { method, params }) => {
                Some(Incoming::Notification { method, params })
            }
            Event::Msg(Message::Response { id, .. }) => {
                self.abandoned.remove(&id);
                None
            }
            Event::Garbage(l) => {
                self.garbage.push(l);
                None
            }
            Event::Eof => {
                self.closed = true;
                Some(Incoming::Closed)
            }
        }
    }

    /// Lines from the peer that weren't protocol messages, since the last
    /// call.
    pub fn take_garbage(&mut self) -> Vec<String> {
        std::mem::take(&mut self.garbage)
    }
}

#[cfg(test)]
mod tests;
