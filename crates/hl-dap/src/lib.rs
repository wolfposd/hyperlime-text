//! A Debug Adapter Protocol client, written from the public specification
//! (<https://microsoft.github.io/debug-adapter-protocol/specification>).
//!
//! * [`protocol`]: the messages and the bodies a front end reads;
//! * [`framing`]: the `Content-Length` wire format;
//! * [`DapClient`]: a connection to an adapter process (stdio) or server
//!   (TCP), with request sequencing, queued events and timeouts;
//! * [`DebugSession`]: the standard conversation (initialize, launch or
//!   attach, breakpoints, configuration done, stops with stack, scopes and
//!   variables, stepping, termination) as a non-blocking state machine.
//!
//! The editor integration lives in the app (`session/debug.rs`); this crate
//! knows nothing about documents or windows.

pub mod client;
pub mod framing;
pub mod protocol;
pub mod session;

pub use client::{AdapterSpec, DEFAULT_TIMEOUT, DapClient, DapError, Incoming, Wake};
pub use protocol::{
    Breakpoint, Capabilities, Event, ProtocolMessage, Request, Response, Scope, Source,
    SourceBreakpoint, StackFrame, StoppedEventBody, Thread, Variable,
};
pub use session::{DebugSession, DebugState, LaunchConfig, RequestKind, SessionEvent};
