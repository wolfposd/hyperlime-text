//! `.sublime-macro` files and macro recording helpers.

use hl_resources::format::parse_json;
use serde_json::{Map, Value, json};

/// One recorded command invocation.
#[derive(Debug, Clone, PartialEq)]
pub struct MacroStep {
    /// Command name.
    pub command: String,
    /// Arguments (an object, or null when absent).
    pub args: Value,
}

/// A sequence of text commands.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Macro {
    /// The steps, in order.
    pub steps: Vec<MacroStep>,
}

/// Macro parse or playback failure.
#[derive(Debug, Clone, PartialEq)]
pub enum MacroError {
    /// The file is not valid JSON or not a list of `{command, args}`.
    Parse(String),
    /// Playback needs an active view.
    NoView,
    /// A step names no text command.
    Unknown {
        /// Step index.
        index: usize,
        /// Command name.
        name: String,
    },
    /// A step's command reported an error.
    Failed {
        /// Step index.
        index: usize,
        /// The command's message.
        message: String,
    },
}

impl std::fmt::Display for MacroError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MacroError::Parse(m) => write!(f, "macro parse error: {m}"),
            MacroError::NoView => f.write_str("no active view to run the macro on"),
            MacroError::Unknown { index, name } => {
                write!(f, "step {index}: unknown text command {name:?}")
            }
            MacroError::Failed { index, message } => write!(f, "step {index}: {message}"),
        }
    }
}

impl std::error::Error for MacroError {}

impl Macro {
    /// Parses a `.sublime-macro` file: a JSON array of `{"command", "args"?}`.
    pub fn parse(text: &str) -> Result<Macro, MacroError> {
        let v = parse_json(text).map_err(|e| MacroError::Parse(e.to_string()))?;
        let Value::Array(items) = v else {
            return Err(MacroError::Parse("macro must be an array".into()));
        };
        let mut steps = Vec::with_capacity(items.len());
        for (i, item) in items.into_iter().enumerate() {
            let command = item
                .get("command")
                .and_then(Value::as_str)
                .ok_or_else(|| MacroError::Parse(format!("step {i}: missing \"command\"")))?
                .to_owned();
            let args = item.get("args").cloned().unwrap_or(Value::Null);
            steps.push(MacroStep { command, args });
        }
        Ok(Macro { steps })
    }

    /// Serialises as pretty `.sublime-macro` JSON. Null args are omitted.
    pub fn to_json_string(&self) -> String {
        let arr: Vec<Value> = self
            .steps
            .iter()
            .map(|s| {
                let mut m = Map::new();
                m.insert("command".into(), json!(s.command));
                if !s.args.is_null() {
                    m.insert("args".into(), s.args.clone());
                }
                Value::Object(m)
            })
            .collect();
        serde_json::to_string_pretty(&Value::Array(arr)).unwrap_or_else(|_| "[]".into())
    }
}

/// Appends a step, merging a single-character `insert` into a preceding
/// `insert` (so typed text is stored as one command).
pub(crate) fn push_coalescing(steps: &mut Vec<MacroStep>, name: &str, args: &Value) {
    fn only_characters(a: &Value) -> Option<&str> {
        let o = a.as_object()?;
        if o.len() != 1 {
            return None;
        }
        o.get("characters")?.as_str()
    }
    if name == "insert"
        && let Some(new) = only_characters(args)
        && new.chars().count() == 1
        && let Some(last) = steps.last_mut()
        && last.command == "insert"
        && let Some(prev) = only_characters(&last.args)
    {
        let merged = format!("{prev}{new}");
        last.args = json!({ "characters": merged });
        return;
    }
    steps.push(MacroStep {
        command: name.to_owned(),
        args: args.clone(),
    });
}
