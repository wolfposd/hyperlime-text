//! The three message shapes and their one-line JSON encoding.

use serde_json::{Map, Value, json};

/// One protocol message.
#[derive(Debug, Clone, PartialEq)]
pub enum Message {
    /// `{"id", "method", "params"}`
    Request {
        id: u64,
        method: String,
        params: Value,
    },
    /// `{"id", "result"}` or `{"id", "error"}`
    Response {
        id: u64,
        result: Result<Value, String>,
    },
    /// `{"method", "params"}`
    Notification { method: String, params: Value },
}

/// A line that isn't a valid message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError(pub String);

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "bad message: {}", self.0)
    }
}

impl std::error::Error for ParseError {}

impl Message {
    /// Parses one line.
    pub fn parse(line: &str) -> Result<Message, ParseError> {
        let v: Value = serde_json::from_str(line).map_err(|e| ParseError(e.to_string()))?;
        let Value::Object(mut o) = v else {
            return Err(ParseError("not an object".into()));
        };
        let id = match o.get("id") {
            None | Some(Value::Null) => None,
            Some(v) => Some(
                v.as_u64()
                    .ok_or_else(|| ParseError("id is not a non-negative integer".into()))?,
            ),
        };
        let params = o.remove("params").unwrap_or(Value::Null);
        match (o.remove("method"), id) {
            (Some(Value::String(method)), Some(id)) => Ok(Message::Request { id, method, params }),
            (Some(Value::String(method)), None) => Ok(Message::Notification { method, params }),
            (Some(_), _) => Err(ParseError("method is not a string".into())),
            (None, Some(id)) => {
                let result = match (o.remove("error"), o.remove("result")) {
                    (Some(e), _) if !e.is_null() => Err(match e {
                        Value::String(s) => s,
                        other => other.to_string(),
                    }),
                    (_, r) => Ok(r.unwrap_or(Value::Null)),
                };
                Ok(Message::Response { id, result })
            }
            (None, None) => Err(ParseError("neither method nor id".into())),
        }
    }

    /// Encodes as one line of JSON (no trailing newline). serde_json escapes
    /// control characters, so the line never contains `\n`.
    pub fn to_line(&self) -> String {
        let v = match self {
            Message::Request { id, method, params } => {
                json!({"id": id, "method": method, "params": params})
            }
            Message::Response { id, result } => {
                let mut o = Map::new();
                o.insert("id".into(), json!(id));
                match result {
                    Ok(v) => o.insert("result".into(), v.clone()),
                    Err(e) => o.insert("error".into(), json!(e)),
                };
                Value::Object(o)
            }
            Message::Notification { method, params } => {
                json!({"method": method, "params": params})
            }
        };
        v.to_string()
    }
}
