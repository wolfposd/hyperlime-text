//! Bindings, `.sublime-keymap` parsing and loading, reverse lookup.

use crate::context::{ContextCondition, ContextQuery, Operator};
use crate::key::{Key, KeyPress};
use hl_resources::{PackageSet, Platform, format};
use serde_json::Value;
use std::collections::HashSet;
use std::fmt;

/// One key binding.
#[derive(Clone, Debug, PartialEq)]
pub struct Binding {
    /// The key sequence (one entry for a plain binding, several for a chord).
    pub keys: Vec<KeyPress>,
    /// Command name.
    pub command: String,
    /// Command arguments; `Value::Null` when the binding has none.
    pub args: Value,
    /// Conditions that must all hold. Empty means always.
    pub context: Vec<ContextCondition>,
    /// Virtual path of the keymap file this came from, if known.
    pub source: Option<String>,
}

impl Binding {
    /// Whether every context condition holds in `ctx`.
    pub fn context_passes(&self, ctx: &dyn ContextQuery) -> bool {
        self.context.iter().all(|c| c.eval(ctx))
    }
}

/// A problem found while loading a keymap. Loading is lenient: a bad entry is
/// skipped and reported, the rest still loads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeymapError {
    /// Resource (or caller-supplied) name of the file.
    pub source: String,
    /// Index of the offending entry in the file's array, when the problem is
    /// in one entry rather than the whole file.
    pub entry: Option<usize>,
    /// Description, including character positions for key-string errors.
    pub message: String,
}

impl fmt::Display for KeymapError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.entry {
            Some(i) => write!(f, "{} entry {i}: {}", self.source, self.message),
            None => write!(f, "{}: {}", self.source, self.message),
        }
    }
}

impl std::error::Error for KeymapError {}

/// An ordered list of bindings; later bindings take priority.
#[derive(Clone, Debug)]
pub struct Keymap {
    platform: Platform,
    bindings: Vec<Binding>,
    errors: Vec<KeymapError>,
}

fn args_equal(a: &Value, b: &Value) -> bool {
    let empty = |v: &Value| v.is_null() || v.as_object().is_some_and(|m| m.is_empty());
    (empty(a) && empty(b)) || a == b
}

/// The `Hyperlime` package's keymap that loads after every other package
/// and before `User` (see [`Keymap::load`]).
pub const LATE_KEYMAP: &str = "Default (late).sublime-keymap";

impl Keymap {
    /// An empty keymap for `platform` (which resolves `primary`).
    pub fn new(platform: Platform) -> Keymap {
        Keymap {
            platform,
            bindings: Vec::new(),
            errors: Vec::new(),
        }
    }

    /// Hyperlime's built-in default keymap for `platform`: the embedded
    /// `Default (<Platform>).sublime-keymap` of this crate.
    pub fn hyperlime_default(platform: Platform) -> Keymap {
        let (name, text) = match platform {
            Platform::Osx => (
                "hl-keymap:Default (OSX).sublime-keymap",
                include_str!("../assets/Default (OSX).sublime-keymap"),
            ),
            Platform::Linux => (
                "hl-keymap:Default (Linux).sublime-keymap",
                include_str!("../assets/Default (Linux).sublime-keymap"),
            ),
            Platform::Windows => (
                "hl-keymap:Default (Windows).sublime-keymap",
                include_str!("../assets/Default (Windows).sublime-keymap"),
            ),
        };
        let mut km = Keymap::new(platform);
        // The embedded files are covered by tests; a failure here would be a
        // build-time bug, reported through `errors()`.
        if let Err(e) = km.extend_from_str(text, name) {
            km.errors.push(e);
        }
        km
    }

    /// Loads keymaps from a package set in Sublime's order: for each package
    /// (in package order, `User` last) `Default.sublime-keymap` and then
    /// `Default (<Platform>).sublime-keymap` at the package root. Later
    /// bindings win. Files that fail to load are reported in
    /// [`Keymap::errors`].
    ///
    /// One more file sits between the other packages and `User`:
    /// [`LATE_KEYMAP`] of the `Hyperlime` package, for the few keys the
    /// editor owns whatever a package binds them to (the zoom keys), which a
    /// user keymap can still override.
    pub fn load(set: &PackageSet, platform: Platform) -> Keymap {
        let existing: HashSet<String> =
            set.find_resources("*.sublime-keymap").into_iter().collect();
        let mut km = Keymap::new(platform);
        let names = [
            "Default.sublime-keymap".to_owned(),
            format!("Default ({}).sublime-keymap", platform.name()),
        ];
        let mut late_done = false;
        let load = |km: &mut Keymap, res: String| {
            if !existing.contains(&res) {
                return;
            }
            let loaded = set.load_resource(&res).map_err(|e| KeymapError {
                source: res.clone(),
                entry: None,
                message: e.to_string(),
            });
            if let Err(e) = loaded.and_then(|text| km.extend_from_str(&text, &res)) {
                km.errors.push(e);
            }
        };
        for pkg in set.package_names() {
            if pkg == "User" && !late_done {
                late_done = true;
                load(&mut km, format!("Packages/Hyperlime/{LATE_KEYMAP}"));
            }
            for name in &names {
                load(&mut km, format!("Packages/{pkg}/{name}"));
            }
        }
        if !late_done {
            load(&mut km, format!("Packages/Hyperlime/{LATE_KEYMAP}"));
        }
        km
    }

    /// Parses `.sublime-keymap` text and appends its bindings (they take
    /// priority over existing ones). Returns how many entries loaded; bad
    /// entries are skipped and recorded in [`Keymap::errors`]. A file that is
    /// not valid JSON or not an array is an `Err`.
    pub fn extend_from_str(&mut self, text: &str, source: &str) -> Result<usize, KeymapError> {
        let whole = |message: String| KeymapError {
            source: source.to_owned(),
            entry: None,
            message,
        };
        let value = format::parse_json(text).map_err(|e| whole(e.to_string()))?;
        let Value::Array(entries) = value else {
            return Err(whole("a keymap must be a JSON array".into()));
        };
        let mut loaded = 0;
        for (i, entry) in entries.iter().enumerate() {
            match parse_binding(entry, self.platform, source) {
                Ok(b) => {
                    self.bindings.push(b);
                    loaded += 1;
                }
                Err(message) => self.errors.push(KeymapError {
                    source: source.to_owned(),
                    entry: Some(i),
                    message,
                }),
            }
        }
        Ok(loaded)
    }

    /// Appends one binding (highest priority so far).
    pub fn push(&mut self, binding: Binding) {
        self.bindings.push(binding);
    }

    /// Appends all bindings of `other` (taking priority over `self`) and its
    /// errors.
    pub fn extend(&mut self, other: Keymap) {
        self.bindings.extend(other.bindings);
        self.errors.extend(other.errors);
    }

    /// The platform used to resolve `primary`.
    pub fn platform(&self) -> Platform {
        self.platform
    }

    /// Bindings in priority order, lowest first.
    pub fn bindings(&self) -> &[Binding] {
        &self.bindings
    }

    /// Problems met while loading.
    pub fn errors(&self) -> &[KeymapError] {
        &self.errors
    }

    /// Every key sequence bound to `command` with `args`, highest priority
    /// first, without duplicates. `Null` and `{}` args are equivalent.
    /// Bindings with a `<character>` placeholder are skipped. The result does
    /// not consider contexts or whether a later binding shadows the key.
    pub fn bindings_for(&self, command: &str, args: &Value) -> Vec<Vec<KeyPress>> {
        let mut out: Vec<Vec<KeyPress>> = Vec::new();
        for b in self.bindings.iter().rev() {
            if b.command == command
                && args_equal(&b.args, args)
                && !b.keys.iter().any(|k| k.key == Key::AnyChar)
                && !out.contains(&b.keys)
            {
                out.push(b.keys.clone());
            }
        }
        out
    }
}

/// Parses one keymap entry.
fn parse_binding(entry: &Value, platform: Platform, source: &str) -> Result<Binding, String> {
    let obj = entry.as_object().ok_or("entry must be an object")?;
    let keys_v = obj.get("keys").ok_or("missing `keys`")?;
    let key_list = keys_v
        .as_array()
        .ok_or("`keys` must be an array of strings")?;
    if key_list.is_empty() {
        return Err("`keys` is empty".into());
    }
    let mut keys = Vec::new();
    for (i, k) in key_list.iter().enumerate() {
        let s = k
            .as_str()
            .ok_or_else(|| format!("keys[{i}] is not a string"))?;
        keys.push(KeyPress::parse(s, platform).map_err(|e| format!("keys[{i}] {s:?}: {e}"))?);
    }
    let command = obj
        .get("command")
        .and_then(Value::as_str)
        .ok_or("missing or non-string `command`")?
        .to_owned();
    let args = obj.get("args").cloned().unwrap_or(Value::Null);
    let mut context = Vec::new();
    if let Some(ctx) = obj.get("context") {
        let list = ctx.as_array().ok_or("`context` must be an array")?;
        for (i, c) in list.iter().enumerate() {
            let c = c
                .as_object()
                .ok_or_else(|| format!("context[{i}] must be an object"))?;
            let key = c
                .get("key")
                .and_then(Value::as_str)
                .ok_or_else(|| format!("context[{i}] needs a string `key`"))?
                .to_owned();
            let operator = match c.get("operator") {
                None => Operator::Equal,
                Some(Value::String(s)) => Operator::parse(s)
                    .ok_or_else(|| format!("context[{i}] unknown operator {s:?}"))?,
                Some(_) => return Err(format!("context[{i}] `operator` must be a string")),
            };
            let match_all = match c.get("match_all") {
                None => false,
                Some(Value::Bool(b)) => *b,
                Some(_) => return Err(format!("context[{i}] `match_all` must be a boolean")),
            };
            context.push(ContextCondition {
                key,
                operator,
                operand: c.get("operand").cloned().unwrap_or(Value::Bool(true)),
                match_all,
            });
        }
    }
    Ok(Binding {
        keys,
        command,
        args,
        context,
        source: Some(source.to_owned()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Matcher;
    use crate::context::NoContext;
    use hl_resources::PackageRoots;
    use serde_json::json;
    use std::fs;

    const L: Platform = Platform::Linux;

    fn kp(s: &str) -> KeyPress {
        KeyPress::parse(s, L).unwrap()
    }

    fn km(text: &str) -> Keymap {
        let mut k = Keymap::new(L);
        k.extend_from_str(text, "test").unwrap();
        k
    }

    #[test]
    fn parses_entries_with_comments_and_defaults() {
        let k = km(r#"[
            // comment
            { "keys": ["ctrl+k", "ctrl+u"], "command": "upper_case", },
            { "keys": ["primary+d"], "command": "find_under_expand",
              "context": [ { "key": "selection_empty" },
                           { "key": "preceding_text", "operator": "regex_contains",
                             "operand": "x$", "match_all": true } ] },
        ]"#);
        assert!(k.errors().is_empty());
        let b = &k.bindings()[0];
        assert_eq!(b.keys, vec![kp("ctrl+k"), kp("ctrl+u")]);
        assert_eq!(b.args, Value::Null);
        let c = &k.bindings()[1].context;
        assert_eq!(c[0].operator, Operator::Equal);
        assert_eq!(c[0].operand, json!(true));
        assert!(!c[0].match_all);
        assert_eq!(c[1].operator, Operator::RegexContains);
        assert!(c[1].match_all);
        assert_eq!(k.bindings()[1].keys, vec![kp("ctrl+d")]);
        assert_eq!(k.bindings()[1].source.as_deref(), Some("test"));
    }

    #[test]
    fn bad_entries_are_reported_not_fatal() {
        let mut k = Keymap::new(L);
        let n = k
            .extend_from_str(
                r#"[ {"keys":["ctrl+x"],"command":"cut"},
                     {"keys":["ctrl+bogus"],"command":"a"},
                     {"keys":[],"command":"a"},
                     {"keys":["a"]},
                     {"keys":["a"],"command":"x","context":[{"key":"k","operator":"nope"}]},
                     42 ]"#,
                "f",
            )
            .unwrap();
        assert_eq!(n, 1);
        assert_eq!(k.errors().len(), 5);
        assert_eq!(k.errors()[0].entry, Some(1));
        assert!(
            k.errors()[0].message.contains("character 5"),
            "{}",
            k.errors()[0]
        );
        assert!(k.extend_from_str("{}", "f").is_err());
        assert!(k.extend_from_str("[ {", "f").is_err());
    }

    #[test]
    fn load_order_and_overrides() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let write = |pkg: &str, name: &str, body: &str| {
            let d = p.join(pkg);
            fs::create_dir_all(&d).unwrap();
            fs::write(d.join(name), body).unwrap();
        };
        write(
            "Default",
            "Default.sublime-keymap",
            r#"[{"keys":["ctrl+s"],"command":"save"},{"keys":["ctrl+q"],"command":"exit"}]"#,
        );
        write(
            "Default",
            "Default (Linux).sublime-keymap",
            r#"[{"keys":["ctrl+s"],"command":"save_linux"}]"#,
        );
        write(
            "Default",
            "Default (Windows).sublime-keymap",
            r#"[{"keys":["ctrl+s"],"command":"save_windows"}]"#,
        );
        write(
            "Default",
            "Other.sublime-keymap",
            r#"[{"keys":["f1"],"command":"ignored"}]"#,
        );
        write(
            "Zed",
            "Default.sublime-keymap",
            r#"[{"keys":["ctrl+s"],"command":"zed"}]"#,
        );
        write(
            "Alpha",
            "Default.sublime-keymap",
            r#"[{"keys":["ctrl+q"],"command":"alpha"}]"#,
        );
        write(
            "User",
            "Default.sublime-keymap",
            r#"[{"keys":["ctrl+s"],"command":"user"}]"#,
        );
        write("Bad", "Default.sublime-keymap", "not json");
        let set = PackageSet::scan(&PackageRoots {
            packages: Some(p.to_owned()),
            ..Default::default()
        })
        .unwrap();
        let k = Keymap::load(&set, L);
        let cmds: Vec<&str> = k.bindings().iter().map(|b| b.command.as_str()).collect();
        // Default (generic, then platform), then Alpha, Bad (none), Zed, User.
        assert_eq!(cmds, ["save", "exit", "save_linux", "alpha", "zed", "user"]);
        assert_eq!(k.errors().len(), 1);
        let mut m = Matcher::new();
        let r = m.feed(&k, kp("ctrl+s"), &NoContext);
        assert_eq!(
            r,
            crate::Match::Command {
                command: "user".into(),
                args: Value::Null
            }
        );
        let r = m.feed(&k, kp("ctrl+q"), &NoContext);
        assert_eq!(
            r,
            crate::Match::Command {
                command: "alpha".into(),
                args: Value::Null
            }
        );
        let kw = Keymap::load(&set, Platform::Windows);
        assert!(kw.bindings().iter().any(|b| b.command == "save_windows"));
        assert!(!kw.bindings().iter().any(|b| b.command == "save_linux"));
    }

    #[test]
    fn the_late_keymap_beats_packages_and_yields_to_user() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let write = |pkg: &str, name: &str, body: &str| {
            let d = p.join(pkg);
            fs::create_dir_all(&d).unwrap();
            fs::write(d.join(name), body).unwrap();
        };
        write(
            "Zed",
            "Default.sublime-keymap",
            r#"[{"keys":["ctrl+="],"command":"zed_zoom"},{"keys":["ctrl+9"],"command":"zed_nine"}]"#,
        );
        write(
            "Hyperlime",
            LATE_KEYMAP,
            r#"[{"keys":["ctrl+="],"command":"zoom"},{"keys":["ctrl+8"],"command":"eight"}]"#,
        );
        write(
            "User",
            "Default.sublime-keymap",
            r#"[{"keys":["ctrl+8"],"command":"user_eight"}]"#,
        );
        let set = PackageSet::scan(&PackageRoots {
            packages: Some(p.to_owned()),
            ..Default::default()
        })
        .unwrap();
        let k = Keymap::load(&set, L);
        let run = |key: &str| match Matcher::new().feed(&k, kp(key), &NoContext) {
            crate::Match::Command { command, .. } => command,
            other => panic!("{other:?}"),
        };
        assert_eq!(run("ctrl+="), "zoom", "after the package that binds it");
        assert_eq!(run("ctrl+9"), "zed_nine", "other package keys stay");
        assert_eq!(run("ctrl+8"), "user_eight", "User wins over it");
    }

    #[test]
    fn extend_gives_priority_to_later_keymap() {
        let mut base = Keymap::hyperlime_default(L);
        let mut user = Keymap::new(L);
        user.extend_from_str(r#"[{"keys":["ctrl+s"],"command":"my_save"}]"#, "user")
            .unwrap();
        base.extend(user);
        let mut m = Matcher::new();
        match m.feed(&base, kp("ctrl+s"), &NoContext) {
            crate::Match::Command { command, .. } => assert_eq!(command, "my_save"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn reverse_lookup() {
        let k = km(r#"[
            {"keys":["ctrl+y"],"command":"redo"},
            {"keys":["ctrl+shift+z"],"command":"redo"},
            {"keys":["ctrl+shift+z"],"command":"redo","args":{}},
            {"keys":["ctrl+k","ctrl+u"],"command":"upper_case"},
            {"keys":["f2"],"command":"x","args":{"a":1}},
            {"keys":["<character>"],"command":"x","args":{"a":1}}
        ]"#);
        assert_eq!(
            k.bindings_for("redo", &Value::Null),
            vec![vec![kp("ctrl+shift+z")], vec![kp("ctrl+y")]]
        );
        assert_eq!(
            k.bindings_for("upper_case", &json!({})),
            vec![vec![kp("ctrl+k"), kp("ctrl+u")]]
        );
        assert_eq!(k.bindings_for("x", &json!({"a": 1})), vec![vec![kp("f2")]]);
        assert!(k.bindings_for("x", &json!({"a": 2})).is_empty());
        assert!(k.bindings_for("nope", &Value::Null).is_empty());
    }

    #[test]
    fn default_keymaps_parse_and_have_core_bindings() {
        for p in [Platform::Osx, Platform::Linux, Platform::Windows] {
            let k = Keymap::hyperlime_default(p);
            assert!(k.errors().is_empty(), "{p:?}: {:?}", k.errors());
            assert!(k.bindings().len() > 150, "{p:?}: {}", k.bindings().len());
            let primary = if p == Platform::Osx { "super" } else { "ctrl" };
            let has = |cmd: &str, args: Value, keys: &[&str]| {
                let want: Vec<KeyPress> = keys
                    .iter()
                    .map(|s| KeyPress::parse(s, p).unwrap())
                    .collect();
                assert!(
                    k.bindings_for(cmd, &args).contains(&want),
                    "{p:?}: {cmd} {args} {keys:?} missing"
                );
            };
            has("save", Value::Null, &[&format!("{primary}+s")]);
            has("select_all", Value::Null, &[&format!("{primary}+a")]);
            has("undo", Value::Null, &[&format!("{primary}+z")]);
            has("find_under_expand", Value::Null, &[&format!("{primary}+d")]);
            has(
                "toggle_comment",
                json!({"block": false}),
                &[&format!("{primary}+/")],
            );
            has(
                "upper_case",
                Value::Null,
                &[&format!("{primary}+k"), &format!("{primary}+u")],
            );
            has(
                "show_overlay",
                json!({"overlay": "goto", "show_files": true}),
                &[&format!("{primary}+p")],
            );
            has(
                "show_overlay",
                json!({"overlay": "command_palette"}),
                &[&format!("{primary}+shift+p")],
            );
            has(
                "show_panel",
                json!({"panel": "find", "reverse": false}),
                &[&format!("{primary}+f")],
            );
            has(
                "move",
                json!({"by": "characters", "forward": false}),
                &["left"],
            );
            has(
                "move_to",
                json!({"to": "eof"}),
                &if p == Platform::Osx {
                    vec!["super+down".to_owned()]
                } else {
                    vec!["ctrl+end".to_owned()]
                }
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            );
            has(
                "toggle_setting",
                json!({"setting": "word_wrap"}),
                &[if p == Platform::Osx {
                    "super+alt+w"
                } else {
                    "alt+shift+w"
                }],
            );
            has("new_file", Value::Null, &[&format!("{primary}+n")]);
            has(
                "toggle_side_bar",
                Value::Null,
                &[&format!("{primary}+k"), &format!("{primary}+b")],
            );
            has("focus_group", json!({"group": 0}), &["ctrl+1"]);
            has("goto_definition", Value::Null, &["f12"]);
        }
    }

    #[test]
    fn default_keymap_context_bindings_work() {
        let k = Keymap::hyperlime_default(L);
        let mut ctx = crate::StandardContext::cursor("foo", ")");
        ctx.settings
            .insert("auto_match_enabled".into(), json!(true));
        let mut m = Matcher::new();
        // Typing ")" before an existing ")" overtypes it.
        match m.feed(&k, kp(")"), &ctx) {
            crate::Match::Command { command, args } => {
                assert_eq!(command, "move");
                assert_eq!(args["forward"], json!(true));
            }
            other => panic!("{other:?}"),
        }
        // Typing "(" at end of line auto-pairs.
        let mut ctx = crate::StandardContext::cursor("foo", "");
        ctx.settings
            .insert("auto_match_enabled".into(), json!(true));
        match m.feed(&k, kp("("), &ctx) {
            crate::Match::Command { command, args } => {
                assert_eq!(command, "insert_snippet");
                assert_eq!(args["contents"], json!("($0)"));
            }
            other => panic!("{other:?}"),
        }
        // ...but not when the setting is off.
        ctx.settings
            .insert("auto_match_enabled".into(), json!(false));
        assert_eq!(m.feed(&k, kp("("), &ctx), crate::Match::NoMatch);
        // Tab with a multi-line selection indents; otherwise inserts a tab.
        let mut ctx = crate::StandardContext::new();
        match m.feed(&k, kp("tab"), &ctx) {
            crate::Match::Command { command, .. } => assert_eq!(command, "insert"),
            other => panic!("{other:?}"),
        }
        ctx.selections[0].empty = false;
        ctx.selections[0].text = "a\nb".into();
        match m.feed(&k, kp("tab"), &ctx) {
            crate::Match::Command { command, .. } => assert_eq!(command, "indent"),
            other => panic!("{other:?}"),
        }
    }
}
