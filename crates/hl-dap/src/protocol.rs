//! Debug Adapter Protocol messages (the subset a debugger front end needs),
//! written from the public specification
//! (<https://microsoft.github.io/debug-adapter-protocol/specification>).
//!
//! Every message is a [`ProtocolMessage`]: a request, a response or an
//! event, told apart by its `type` field. Bodies the client reads are typed
//! here ([`StackFrame`], [`Variable`], ...); everything else stays a JSON
//! [`Value`], so adapters may send fields this crate does not know.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// One message on the wire.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum ProtocolMessage {
    /// A request (client to adapter, or a reverse request).
    Request(Request),
    /// The answer to a request.
    Response(Response),
    /// Something happened in the adapter or the debuggee.
    Event(Event),
}

/// A request: `command` with its `arguments`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Request {
    /// Sequence number of the message (unique per sender).
    pub seq: i64,
    /// The command (`initialize`, `launch`, `runInTerminal`, ...).
    pub command: String,
    /// Its arguments.
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub arguments: Value,
}

/// The answer to request `request_seq` (the one snake_case field of the
/// protocol).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Response {
    /// Sequence number of the message.
    pub seq: i64,
    /// The `seq` of the request answered.
    pub request_seq: i64,
    /// Whether the request succeeded.
    pub success: bool,
    /// The command of the request answered.
    pub command: String,
    /// The error text (`cancelled`, `notStopped`, or a readable message).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// The result.
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub body: Value,
}

impl Response {
    /// The error the adapter reported: `body.error.format` when present
    /// (with `{name}` placeholders filled from `variables`), else `message`.
    pub fn error_text(&self) -> String {
        if let Some(err) = self.body.get("error")
            && let Some(format) = err.get("format").and_then(Value::as_str)
        {
            let mut text = format.to_owned();
            if let Some(vars) = err.get("variables").and_then(Value::as_object) {
                for (k, v) in vars {
                    let v = v.as_str().map_or_else(|| v.to_string(), str::to_owned);
                    text = text.replace(&format!("{{{k}}}"), &v);
                }
            }
            return text;
        }
        self.message
            .clone()
            .unwrap_or_else(|| format!("{} failed", self.command))
    }
}

/// An event: `event` with its `body`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    /// Sequence number of the message.
    pub seq: i64,
    /// The event (`initialized`, `stopped`, `output`, ...).
    pub event: String,
    /// Its body.
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub body: Value,
}

impl Event {
    /// The body as `T`, if it has that shape.
    pub fn body_as<T: for<'de> Deserialize<'de>>(&self) -> Option<T> {
        serde_json::from_value(self.body.clone()).ok()
    }
}

/// The adapter's `initialize` answer: the capabilities the client looks at.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Capabilities {
    /// The adapter wants `configurationDone` after the breakpoints.
    pub supports_configuration_done_request: bool,
    /// The adapter supports `terminate` (a graceful stop of the debuggee).
    pub supports_terminate_request: bool,
    /// Breakpoints may carry a `condition`.
    pub supports_conditional_breakpoints: bool,
    /// Breakpoints may carry a `hitCondition`.
    pub supports_hit_conditional_breakpoints: bool,
    /// Breakpoints may carry a `logMessage`.
    pub supports_log_points: bool,
    /// The exception filters `setExceptionBreakpoints` accepts.
    pub exception_breakpoint_filters: Vec<Value>,
    /// Everything else the adapter announced.
    #[serde(flatten)]
    pub other: Map<String, Value>,
}

/// A source file (`path`) or a source the adapter serves (`sourceReference`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Source {
    /// Short name shown to the user.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The file's path.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Non-zero when the content comes from the adapter (`source` request).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_reference: Option<i64>,
}

/// A breakpoint the client asks for (`setBreakpoints`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceBreakpoint {
    /// 1-based line.
    pub line: i64,
    /// Optional 1-based column.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub column: Option<i64>,
    /// Break only when this expression is true.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub condition: Option<String>,
    /// Break only after this many hits (adapter-defined syntax).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hit_condition: Option<String>,
    /// Log this message instead of stopping.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_message: Option<String>,
}

/// A breakpoint as the adapter set it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Breakpoint {
    /// The adapter's id, for later `breakpoint` events.
    pub id: Option<i64>,
    /// The adapter could set it.
    pub verified: bool,
    /// Why it is not verified, or other information.
    pub message: Option<String>,
    /// Where it really is.
    pub source: Option<Source>,
    /// Its actual 1-based line.
    pub line: Option<i64>,
}

/// One frame of a call stack.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct StackFrame {
    /// Id for `scopes` and `evaluate`.
    pub id: i64,
    /// The function name.
    pub name: String,
    /// The source, if any.
    pub source: Option<Source>,
    /// 1-based line (0 when there is no source).
    pub line: i64,
    /// 1-based column.
    pub column: i64,
}

impl StackFrame {
    /// The frame's file path, if it has one.
    pub fn path(&self) -> Option<&str> {
        self.source.as_ref()?.path.as_deref()
    }
}

/// A group of variables of a frame (`Locals`, `Globals`, ...).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Scope {
    /// The scope's name.
    pub name: String,
    /// Reference for the `variables` request.
    pub variables_reference: i64,
    /// Fetching the variables is costly.
    pub expensive: bool,
}

/// A variable (or a child of a structured one).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Variable {
    /// The variable's name.
    pub name: String,
    /// Its value as text.
    pub value: String,
    /// Its type, when the adapter reports types.
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    pub type_name: Option<String>,
    /// Non-zero when it has children (`variables` request).
    pub variables_reference: i64,
}

/// A thread of the debuggee.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Thread {
    /// The thread's id.
    pub id: i64,
    /// Its name.
    pub name: String,
}

/// The body of a `stopped` event.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct StoppedEventBody {
    /// `step`, `breakpoint`, `exception`, `pause`, `entry`, ...
    pub reason: String,
    /// Readable text for the reason.
    pub description: Option<String>,
    /// The thread that stopped.
    pub thread_id: Option<i64>,
    /// Every thread stopped.
    pub all_threads_stopped: Option<bool>,
    /// Extra text (an exception's message).
    pub text: Option<String>,
}

/// The body of an `output` event.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OutputEventBody {
    /// `console`, `stdout`, `stderr`, `telemetry`, ...
    pub category: Option<String>,
    /// The text (with its own line breaks).
    pub output: String,
}

/// Builds a request message.
pub fn request(seq: i64, command: &str, arguments: Value) -> ProtocolMessage {
    ProtocolMessage::Request(Request {
        seq,
        command: command.to_owned(),
        arguments,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn messages_round_trip_by_type() {
        let req = request(1, "initialize", json!({"adapterID": "x"}));
        let v = serde_json::to_value(&req).unwrap();
        assert_eq!(v["type"], "request");
        assert_eq!(v["command"], "initialize");
        assert_eq!(serde_json::from_value::<ProtocolMessage>(v).unwrap(), req);

        let resp: ProtocolMessage = serde_json::from_value(json!({
            "seq": 2, "type": "response", "request_seq": 1, "success": true,
            "command": "initialize", "body": {"supportsConfigurationDoneRequest": true,
            "supportsStepBack": false}
        }))
        .unwrap();
        let ProtocolMessage::Response(r) = resp else {
            panic!("not a response")
        };
        let caps: Capabilities = serde_json::from_value(r.body).unwrap();
        assert!(caps.supports_configuration_done_request);
        assert!(!caps.supports_terminate_request);
        assert_eq!(caps.other["supportsStepBack"], false);

        let ev: ProtocolMessage = serde_json::from_value(json!({
            "seq": 3, "type": "event", "event": "stopped",
            "body": {"reason": "breakpoint", "threadId": 7}
        }))
        .unwrap();
        let ProtocolMessage::Event(e) = ev else {
            panic!("not an event")
        };
        let body: StoppedEventBody = e.body_as().unwrap();
        assert_eq!(body.reason, "breakpoint");
        assert_eq!(body.thread_id, Some(7));
    }

    #[test]
    fn typed_bodies_tolerate_missing_and_extra_fields() {
        let f: StackFrame = serde_json::from_value(json!({
            "id": 1, "name": "main", "line": 3, "column": 1,
            "source": {"path": "/a.py", "name": "a.py"}, "moduleId": 4
        }))
        .unwrap();
        assert_eq!(f.path(), Some("/a.py"));
        let v: Variable =
            serde_json::from_value(json!({"name": "x", "value": "1", "type": "int"})).unwrap();
        assert_eq!(v.type_name.as_deref(), Some("int"));
        assert_eq!(v.variables_reference, 0);
        let bp = serde_json::to_value(SourceBreakpoint {
            line: 4,
            condition: Some("x > 1".into()),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(bp, json!({"line": 4, "condition": "x > 1"}));
    }

    #[test]
    fn error_text_fills_the_format() {
        let r = Response {
            seq: 1,
            request_seq: 1,
            success: false,
            command: "launch".into(),
            message: Some("short".into()),
            body: json!({"error": {"id": 1, "format": "No file {path}", "variables": {"path": "/x"}}}),
        };
        assert_eq!(r.error_text(), "No file /x");
        let r = Response {
            body: Value::Null,
            ..r
        };
        assert_eq!(r.error_text(), "short");
    }
}
