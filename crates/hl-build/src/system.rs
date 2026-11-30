//! The `.sublime-build` data model and its parser.
//!
//! A build system is a JSON-with-comments object (parsed with
//! [`hl_resources::format::parse_json`]). Every documented key becomes a
//! typed field; any other key is kept verbatim in [`BuildSystem::extra`].
//! `variants` are stored raw and merged on top of the base system with
//! [`BuildSystem::variant`].

use crate::expand::BuildContext;
use crate::{Error, Result};
use serde_json::{Map, Value};

/// One `.sublime-build` file, or one base+variant merge of it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BuildSystem {
    /// `"name"` — display name of the build system.
    pub name: Option<String>,
    /// `"cmd"` — the command as an argument array; `$variables` are expanded
    /// when the build runs.
    pub cmd: Option<Vec<String>>,
    /// `"shell_cmd"` — a command line run through the system shell; takes
    /// precedence over `cmd` when both are present.
    pub shell_cmd: Option<String>,
    /// `"working_dir"` — directory the command runs in.
    pub working_dir: Option<String>,
    /// `"file_regex"` — result regex extracting file/line/column/message from
    /// build output; see [`crate::parse_errors`].
    pub file_regex: Option<String>,
    /// `"line_regex"` — applied to output lines after a file-only `file_regex`
    /// match.
    pub line_regex: Option<String>,
    /// `"selector"` — scope selector the current file's syntax must match for
    /// this build system to apply; see [`crate::select_build_system`].
    pub selector: Option<String>,
    /// `"file_patterns"` — globs the current file must match (file name or
    /// path) for this build system to apply.
    pub file_patterns: Vec<String>,
    /// `"env"` — extra environment variables for the child process, merged
    /// over the inherited environment. Non-string JSON values are stringified.
    pub env: Vec<(String, String)>,
    /// `"path"` — prepended to the inherited `PATH` of the child process.
    pub path: Option<String>,
    /// `"shell"` — when true, `cmd` is joined and run through the system
    /// shell instead of being spawned directly.
    pub shell: Option<bool>,
    /// `"encoding"` — declared output encoding. The runner always decodes
    /// output as UTF-8 (lossy); the key is kept for compatibility.
    pub encoding: Option<String>,
    /// `"quiet"` — UI hint: do not steal focus for the output panel.
    pub quiet: Option<bool>,
    /// `"word_wrap"` — UI hint: wrap the output panel.
    pub word_wrap: Option<bool>,
    /// `"syntax"` — syntax definition used to highlight the output panel.
    pub syntax: Option<String>,
    /// `"keyfiles"` — the build system applies when one of these files
    /// (matched as globs against names) exists in the current file's folder
    /// hierarchy.
    pub keyfiles: Vec<String>,
    /// `"cancel"` — raw value; the semantics are app-defined.
    pub cancel: Option<Value>,
    /// `"target"` — name of the command target that runs this build.
    pub target: Option<String>,
    /// `"variants"` — named override sets merged on top of this system.
    pub variants: Vec<BuildVariant>,
    /// Every key that is not one of the documented ones, verbatim.
    pub extra: Map<String, Value>,
}

/// A named override set inside `"variants"`.
#[derive(Clone, Debug, PartialEq)]
pub struct BuildVariant {
    /// `"name"` of the variant.
    pub name: String,
    /// All other keys of the variant object; merged over the base system.
    pub overrides: Map<String, Value>,
}

impl BuildSystem {
    /// Parses `.sublime-build` text: JSON plus `//` and `/* */` comments and
    /// trailing commas.
    pub fn parse(text: &str) -> Result<BuildSystem> {
        let value = hl_resources::format::parse_json(text).map_err(Error::Parse)?;
        BuildSystem::from_value(&value)
    }

    /// Builds a build system from an already-parsed JSON value. The value must
    /// be an object; unknown keys land in [`BuildSystem::extra`].
    pub fn from_value(value: &Value) -> Result<BuildSystem> {
        let obj = value
            .as_object()
            .ok_or_else(|| Error::Invalid("a build system must be a JSON object".to_owned()))?;
        let mut bs = BuildSystem::default();
        for (key, val) in obj {
            match key.as_str() {
                "name" => bs.name = Some(string(val, "name")?),
                "cmd" => bs.cmd = Some(string_array(val, "cmd")?),
                "shell_cmd" => bs.shell_cmd = Some(string(val, "shell_cmd")?),
                "working_dir" => bs.working_dir = Some(string(val, "working_dir")?),
                "file_regex" => bs.file_regex = Some(string(val, "file_regex")?),
                "line_regex" => bs.line_regex = Some(string(val, "line_regex")?),
                "selector" => bs.selector = Some(string(val, "selector")?),
                "file_patterns" => bs.file_patterns = string_array(val, "file_patterns")?,
                "env" => bs.env = env_pairs(val)?,
                "path" => bs.path = Some(string(val, "path")?),
                "shell" => bs.shell = Some(boolean(val, "shell")?),
                "encoding" => bs.encoding = Some(string(val, "encoding")?),
                "quiet" => bs.quiet = Some(boolean(val, "quiet")?),
                "word_wrap" => bs.word_wrap = Some(boolean(val, "word_wrap")?),
                "syntax" => bs.syntax = Some(string(val, "syntax")?),
                "keyfiles" => bs.keyfiles = string_array(val, "keyfiles")?,
                "cancel" => bs.cancel = Some(val.clone()),
                "target" => bs.target = Some(string(val, "target")?),
                "variants" => bs.variants = variants(val)?,
                _ => {
                    bs.extra.insert(key.clone(), val.clone());
                }
            }
        }
        Ok(bs)
    }

    /// Serializes back to a JSON value; the inverse of [`BuildSystem::from_value`].
    pub fn to_value(&self) -> Value {
        fn strings(items: &[String]) -> Value {
            Value::Array(items.iter().cloned().map(Value::String).collect())
        }
        fn opt_string(slot: &Option<String>, key: &str, obj: &mut Map<String, Value>) {
            if let Some(v) = slot {
                obj.insert(key.to_owned(), Value::String(v.clone()));
            }
        }
        let mut obj = Map::new();
        opt_string(&self.name, "name", &mut obj);
        if let Some(v) = &self.cmd {
            obj.insert("cmd".to_owned(), strings(v));
        }
        opt_string(&self.shell_cmd, "shell_cmd", &mut obj);
        opt_string(&self.working_dir, "working_dir", &mut obj);
        opt_string(&self.file_regex, "file_regex", &mut obj);
        opt_string(&self.line_regex, "line_regex", &mut obj);
        opt_string(&self.selector, "selector", &mut obj);
        if !self.file_patterns.is_empty() {
            obj.insert("file_patterns".to_owned(), strings(&self.file_patterns));
        }
        if !self.env.is_empty() {
            obj.insert(
                "env".to_owned(),
                Value::Object(
                    self.env
                        .iter()
                        .cloned()
                        .map(|(k, v)| (k, Value::String(v)))
                        .collect(),
                ),
            );
        }
        opt_string(&self.path, "path", &mut obj);
        if let Some(v) = &self.shell {
            obj.insert("shell".to_owned(), Value::Bool(*v));
        }
        opt_string(&self.encoding, "encoding", &mut obj);
        if let Some(v) = &self.quiet {
            obj.insert("quiet".to_owned(), Value::Bool(*v));
        }
        if let Some(v) = &self.word_wrap {
            obj.insert("word_wrap".to_owned(), Value::Bool(*v));
        }
        opt_string(&self.syntax, "syntax", &mut obj);
        if !self.keyfiles.is_empty() {
            obj.insert("keyfiles".to_owned(), strings(&self.keyfiles));
        }
        if let Some(v) = &self.cancel {
            obj.insert("cancel".to_owned(), v.clone());
        }
        opt_string(&self.target, "target", &mut obj);
        if !self.variants.is_empty() {
            obj.insert(
                "variants".to_owned(),
                Value::Array(
                    self.variants
                        .iter()
                        .map(|v| {
                            let mut o = v.overrides.clone();
                            o.insert("name".to_owned(), Value::String(v.name.clone()));
                            Value::Object(o)
                        })
                        .collect(),
                ),
            );
        }
        for (k, v) in &self.extra {
            obj.insert(k.clone(), v.clone());
        }
        Value::Object(obj)
    }

    /// Names of all variants, in file order.
    pub fn variant_names(&self) -> Vec<&str> {
        self.variants.iter().map(|v| v.name.as_str()).collect()
    }

    /// The base system with the named variant's overrides merged on top.
    /// The merge is shallow: each variant key replaces the base key, so a
    /// variant overrides the base `cmd` by setting `"cmd"` itself. Returns
    /// `None` when no variant has that name.
    pub fn variant(&self, name: &str) -> Option<BuildSystem> {
        let variant = self.variants.iter().find(|v| v.name == name)?;
        let mut merged = self.to_value();
        let obj = merged.as_object_mut()?;
        for (k, v) in &variant.overrides {
            obj.insert(k.clone(), v.clone());
        }
        BuildSystem::from_value(&merged).ok()
    }

    /// A copy with all `$variables` expanded in `cmd`, `shell_cmd`,
    /// `working_dir`, `env` values and `path`. Patterns (`file_regex`,
    /// `line_regex`, `file_patterns`, `keyfiles`, `selector`) are left
    /// untouched.
    pub fn expanded(&self, ctx: &BuildContext) -> BuildSystem {
        let mut out = self.clone();
        if let Some(cmd) = &self.cmd {
            out.cmd = Some(cmd.iter().map(|c| ctx.expand(c)).collect());
        }
        if let Some(s) = &self.shell_cmd {
            out.shell_cmd = Some(ctx.expand(s));
        }
        if let Some(w) = &self.working_dir {
            out.working_dir = Some(ctx.expand(w));
        }
        if let Some(p) = &self.path {
            out.path = Some(ctx.expand(p));
        }
        out.env = self
            .env
            .iter()
            .map(|(k, v)| (k.clone(), ctx.expand(v)))
            .collect();
        out
    }
}

/// Extracts a required string field.
fn string(val: &Value, key: &str) -> Result<String> {
    val.as_str()
        .map(str::to_owned)
        .ok_or_else(|| Error::Invalid(format!("{key} must be a string")))
}

/// Extracts a required boolean field.
fn boolean(val: &Value, key: &str) -> Result<bool> {
    val.as_bool()
        .ok_or_else(|| Error::Invalid(format!("{key} must be a boolean")))
}

/// Extracts a required array-of-strings field.
fn string_array(val: &Value, key: &str) -> Result<Vec<String>> {
    let arr = val
        .as_array()
        .ok_or_else(|| Error::Invalid(format!("{key} must be an array of strings")))?;
    arr.iter()
        .map(|v| {
            v.as_str()
                .map(str::to_owned)
                .ok_or_else(|| Error::Invalid(format!("{key} must be an array of strings")))
        })
        .collect()
}

/// Extracts the `env` object. Values must be strings; other scalars are
/// stringified so sloppy files still load.
fn env_pairs(val: &Value) -> Result<Vec<(String, String)>> {
    let obj = val
        .as_object()
        .ok_or_else(|| Error::Invalid("env must be an object".to_owned()))?;
    Ok(obj
        .iter()
        .map(|(k, v)| {
            let s = match v.as_str() {
                Some(s) => s.to_owned(),
                None => v.to_string(),
            };
            (k.clone(), s)
        })
        .collect())
}

/// Extracts the `variants` array.
fn variants(val: &Value) -> Result<Vec<BuildVariant>> {
    let arr = val
        .as_array()
        .ok_or_else(|| Error::Invalid("variants must be an array".to_owned()))?;
    arr.iter()
        .map(|v| {
            let obj = v
                .as_object()
                .ok_or_else(|| Error::Invalid("each variant must be an object".to_owned()))?;
            let name = obj
                .get("name")
                .and_then(Value::as_str)
                .ok_or_else(|| Error::Invalid("each variant needs a string \"name\"".to_owned()))?
                .to_owned();
            let overrides = obj
                .iter()
                .filter(|(k, _)| k.as_str() != "name")
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            Ok(BuildVariant { name, overrides })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const FULL: &str = r#"
    {
        // a comment, plus a trailing comma below
        "name": "Full",
        "cmd": ["make", "all", "$file"],
        "shell_cmd": "make all",
        "working_dir": "$folder",
        "file_regex": "^(.+):(\\d+):(\\d+): (.*)$",
        "line_regex": "^(\\d+):(\\d+) (.*)$",
        "selector": "source.example",
        "file_patterns": ["*.ex", "examples/*.ex"],
        "env": { "FOO": "bar", "NUM": 42 },
        "path": "/opt/bin:$PATH",
        "shell": true,
        "encoding": "utf-8",
        "quiet": true,
        "word_wrap": false,
        "syntax": "Packages/Build Output.sublime-syntax",
        "keyfiles": ["Makefile"],
        "cancel": { "kill": true },
        "target": "exec",
        "variants": [
            { "name": "Clean", "cmd": ["make", "clean"] },
            { "name": "Verbose", "shell_cmd": "make V=1", "quiet": false },
        ],
        "some_future_key": { "nested": [1, 2, 3] },
    }
    "#;

    #[test]
    fn parses_all_documented_keys() {
        let bs = BuildSystem::parse(FULL).unwrap();
        assert_eq!(bs.name.as_deref(), Some("Full"));
        assert_eq!(
            bs.cmd.as_deref(),
            Some(&["make".to_owned(), "all".to_owned(), "$file".to_owned()][..])
        );
        assert_eq!(bs.shell_cmd.as_deref(), Some("make all"));
        assert_eq!(bs.working_dir.as_deref(), Some("$folder"));
        assert_eq!(bs.file_regex.as_deref(), Some("^(.+):(\\d+):(\\d+): (.*)$"));
        assert_eq!(bs.line_regex.as_deref(), Some("^(\\d+):(\\d+) (.*)$"));
        assert_eq!(bs.selector.as_deref(), Some("source.example"));
        assert_eq!(bs.file_patterns, vec!["*.ex", "examples/*.ex"]);
        assert_eq!(
            bs.env,
            vec![
                ("FOO".to_owned(), "bar".to_owned()),
                ("NUM".to_owned(), "42".to_owned())
            ]
        );
        assert_eq!(bs.path.as_deref(), Some("/opt/bin:$PATH"));
        assert_eq!(bs.shell, Some(true));
        assert_eq!(bs.encoding.as_deref(), Some("utf-8"));
        assert_eq!(bs.quiet, Some(true));
        assert_eq!(bs.word_wrap, Some(false));
        assert_eq!(
            bs.syntax.as_deref(),
            Some("Packages/Build Output.sublime-syntax")
        );
        assert_eq!(bs.keyfiles, vec!["Makefile"]);
        assert_eq!(bs.cancel, Some(json!({ "kill": true })));
        assert_eq!(bs.target.as_deref(), Some("exec"));
        assert_eq!(bs.variant_names(), vec!["Clean", "Verbose"]);
    }

    #[test]
    fn keeps_unknown_keys_in_extra() {
        let bs = BuildSystem::parse(FULL).unwrap();
        assert_eq!(
            bs.extra.get("some_future_key"),
            Some(&json!({ "nested": [1, 2, 3] }))
        );
        assert_eq!(bs.extra.len(), 1);
    }

    #[test]
    fn variants_inherit_base_and_override_keys() {
        let bs = BuildSystem::parse(FULL).unwrap();
        let clean = bs.variant("Clean").unwrap();
        assert_eq!(
            clean.cmd.as_deref(),
            Some(&["make".to_owned(), "clean".to_owned()][..])
        );
        // Inherited from the base:
        assert_eq!(clean.selector.as_deref(), Some("source.example"));
        assert_eq!(clean.file_regex, bs.file_regex);
        assert_eq!(clean.env, bs.env);

        let verbose = bs.variant("Verbose").unwrap();
        assert_eq!(verbose.shell_cmd.as_deref(), Some("make V=1"));
        assert_eq!(verbose.quiet, Some(false));
        // Base cmd is still there (shallow merge), but shell_cmd wins at run time.
        assert_eq!(verbose.cmd, bs.cmd);

        assert!(bs.variant("Nope").is_none());
    }

    #[test]
    fn value_roundtrip() {
        let bs = BuildSystem::parse(FULL).unwrap();
        let again = BuildSystem::from_value(&bs.to_value()).unwrap();
        assert_eq!(bs, again);
    }

    #[test]
    fn rejects_bad_shapes() {
        assert!(matches!(
            BuildSystem::parse("{ not json"),
            Err(Error::Parse(_))
        ));
        assert!(matches!(
            BuildSystem::parse("[1, 2]"),
            Err(Error::Invalid(_))
        ));
        assert!(matches!(
            BuildSystem::parse(r#"{ "cmd": "make" }"#),
            Err(Error::Invalid(_))
        ));
        assert!(matches!(
            BuildSystem::parse(r#"{ "cmd": ["make", 3] }"#),
            Err(Error::Invalid(_))
        ));
        assert!(matches!(
            BuildSystem::parse(r#"{ "shell": "yes" }"#),
            Err(Error::Invalid(_))
        ));
        assert!(matches!(
            BuildSystem::parse(r#"{ "variants": [{ "cmd": [] }] }"#),
            Err(Error::Invalid(_))
        ));
        assert!(matches!(
            BuildSystem::parse(r#"{ "env": [1] }"#),
            Err(Error::Invalid(_))
        ));
    }

    #[test]
    fn minimal_system_is_valid() {
        let bs = BuildSystem::parse("{}").unwrap();
        assert_eq!(bs, BuildSystem::default());
    }

    #[test]
    fn expanded_expands_command_fields_only() {
        let bs = BuildSystem::parse(FULL).unwrap();
        let ctx = BuildContext {
            folder: Some("/home/u/proj".into()),
            file: Some("/home/u/proj/src/main.ex".into()),
            ..Default::default()
        };
        let ex = bs.expanded(&ctx);
        assert_eq!(
            ex.cmd.as_deref(),
            Some(
                &[
                    "make".to_owned(),
                    "all".to_owned(),
                    "/home/u/proj/src/main.ex".to_owned()
                ][..]
            )
        );
        assert_eq!(ex.working_dir.as_deref(), Some("/home/u/proj"));
        // Patterns are not expanded:
        assert_eq!(ex.file_regex, bs.file_regex);
        assert_eq!(ex.file_patterns, bs.file_patterns);
        assert_eq!(ex.keyfiles, bs.keyfiles);
        assert_eq!(ex.selector, bs.selector);
    }
}
