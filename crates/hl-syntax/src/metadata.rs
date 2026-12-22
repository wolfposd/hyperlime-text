//! Syntax metadata (`.tmPreferences`): comment tokens, indentation rules and
//! symbol-list settings.
//!
//! # Model
//!
//! Each preference file has a `scope` selector and a `settings` dictionary.
//! [`Syntaxes::metadata_for_scope`](crate::Syntaxes::metadata_for_scope)
//! scores every file's selector against a scope (a syntax's base scope such
//! as `source.rust`, or a whole scope stack) and merges the matching files
//! *per key*: for every setting the file with the best selector score wins,
//! later-registered files win ties. `shellVariables` are merged per variable
//! name. The comment tokens are derived from the merged variables.
//!
//! Symbol settings (`showInSymbolList`, `showInIndexedSymbolList`,
//! `symbolTransformation`, `symbolIndexTransformation`) are different: their
//! selector names the *symbol's own scope* (e.g. `entity.name.function`), so
//! they cannot be resolved by a single base scope. A [`Metadata`] therefore
//! carries every symbol rule ([`Metadata::symbol_rules`]); they are resolved
//! per scope stack by the symbol scanner ([`crate::Highlighter::symbols`]).
//!
//! # Sources, lowest priority first
//!
//! 1. Built-in fallbacks (this module): comment tokens and simple indent
//!    rules for common languages (Rust, C family, Java, C#, Go, JS/TS, Python,
//!    Ruby, shell, YAML, TOML, SQL, Lua, HTML/XML, CSS, Markdown, ...), and
//!    generic symbol rules (`entity.name.function|type|class|...`). They apply
//!    only to keys the other sources leave undefined.
//! 2. The metadata bundled with syntect's default syntaxes (comment tokens and
//!    indentation patterns; it has no symbol settings).
//! 3. Files added with [`Syntaxes::add_tmpreferences`](crate::Syntaxes::add_tmpreferences),
//!    later calls winning.

use std::collections::BTreeMap;
use std::sync::Arc;

use fancy_regex::Regex;

use crate::error::{Error, Result};
use crate::selector::Selector;

/// One comment style of a language.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommentToken {
    /// `TM_COMMENT_START[_n]`.
    pub start: String,
    /// `TM_COMMENT_END[_n]`; `None` for line comments.
    pub end: Option<String>,
    /// `TM_COMMENT_DISABLE_INDENT[_n]`: put the marker at column 0 instead of
    /// at the indentation.
    pub disable_indent: bool,
}

/// Which symbol list a query is about.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SymbolList {
    /// The current file (`showInSymbolList`).
    Local,
    /// The project-wide index (`showInIndexedSymbolList`).
    Indexed,
    /// References in the project-wide index (`showInIndexedReferenceList`,
    /// e.g. function calls), for Goto Reference.
    References,
}

/// A compiled `symbolTransformation`: `s/regex/replacement/flags;...`
///
/// Substitutions are applied in order. The delimiter is the character after
/// `s` (usually `/`; `\<delim>` escapes it). Flags: `g` (all matches), `i`
/// (case-insensitive). The replacement understands `$1`, `${1}`, `\1`
/// (capture groups; `$0` is the whole match) and `\\`. Entries that do not
/// parse are skipped.
#[derive(Clone, Debug, Default)]
pub struct Transform {
    steps: Vec<Step>,
}

#[derive(Clone, Debug)]
struct Step {
    re: Regex,
    rep: String,
    global: bool,
}

impl Transform {
    /// Parses a transformation string.
    pub fn parse(text: &str) -> Transform {
        let mut steps = Vec::new();
        let chars: Vec<char> = text.chars().collect();
        let mut i = 0;
        while i < chars.len() {
            while i < chars.len() && (chars[i].is_whitespace() || chars[i] == ';') {
                i += 1;
            }
            if i >= chars.len() {
                break;
            }
            if chars[i] != 's' || i + 1 >= chars.len() {
                // Garbage: skip to the next `;`.
                while i < chars.len() && chars[i] != ';' {
                    i += 1;
                }
                continue;
            }
            let delim = chars[i + 1];
            i += 2;
            let mut parts: Vec<String> = Vec::new();
            let mut cur = String::new();
            while i < chars.len() && parts.len() < 2 {
                let c = chars[i];
                if c == '\\' && i + 1 < chars.len() {
                    if chars[i + 1] == delim {
                        cur.push(delim);
                    } else {
                        cur.push('\\');
                        cur.push(chars[i + 1]);
                    }
                    i += 2;
                    continue;
                }
                if c == delim {
                    parts.push(std::mem::take(&mut cur));
                } else {
                    cur.push(c);
                }
                i += 1;
            }
            let mut flags = String::new();
            while i < chars.len() && chars[i] != ';' && !chars[i].is_whitespace() {
                flags.push(chars[i]);
                i += 1;
            }
            if parts.len() < 2 {
                continue;
            }
            let pattern = if flags.contains('i') {
                format!("(?i){}", parts[0])
            } else {
                parts[0].clone()
            };
            if let Ok(re) = Regex::new(&pattern) {
                steps.push(Step {
                    re,
                    rep: parts[1].clone(),
                    global: flags.contains('g'),
                });
            }
        }
        Transform { steps }
    }

    /// Applies the substitutions to `text`.
    pub fn apply(&self, text: &str) -> String {
        let mut cur = text.to_owned();
        for s in &self.steps {
            cur = s.apply(&cur);
        }
        cur
    }

    /// True if no substitution parsed.
    pub fn is_empty(&self) -> bool {
        self.steps.is_empty()
    }
}

impl Step {
    fn apply(&self, text: &str) -> String {
        let mut out = String::with_capacity(text.len());
        let mut pos = 0;
        let mut search = 0;
        while search <= text.len() {
            let Ok(Some(caps)) = self.re.captures_from_pos(text, search) else {
                break;
            };
            let Some(m) = caps.get(0) else { break };
            out.push_str(&text[pos..m.start()]);
            expand(&self.rep, &caps, &mut out);
            pos = m.end();
            if !self.global {
                break;
            }
            search = if m.end() == m.start() {
                // Step past an empty match.
                let next = text[m.end()..].chars().next().map_or(1, char::len_utf8);
                out.push_str(&text[m.end()..(m.end() + next).min(text.len())]);
                pos = (m.end() + next).min(text.len());
                m.end() + next
            } else {
                m.end()
            };
        }
        out.push_str(&text[pos.min(text.len())..]);
        out
    }
}

fn expand(rep: &str, caps: &fancy_regex::Captures<'_>, out: &mut String) {
    let b: Vec<char> = rep.chars().collect();
    let mut i = 0;
    let group = |n: usize, out: &mut String| {
        if let Some(m) = caps.get(n) {
            out.push_str(m.as_str());
        }
    };
    while i < b.len() {
        match b[i] {
            '\\' if i + 1 < b.len() => {
                if let Some(d) = b[i + 1].to_digit(10) {
                    group(d as usize, out);
                } else {
                    out.push(b[i + 1]);
                }
                i += 2;
            }
            '$' if i + 1 < b.len() && b[i + 1].is_ascii_digit() => {
                group(b[i + 1].to_digit(10).unwrap_or(0) as usize, out);
                i += 2;
            }
            '$' if i + 2 < b.len() && b[i + 1] == '{' => {
                let mut j = i + 2;
                let mut n = String::new();
                while j < b.len() && b[j].is_ascii_digit() {
                    n.push(b[j]);
                    j += 1;
                }
                if j < b.len() && b[j] == '}' && !n.is_empty() {
                    group(n.parse().unwrap_or(0), out);
                    i = j + 1;
                } else {
                    out.push('$');
                    i += 1;
                }
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
}

/// Symbol-list settings attached to a selector naming the symbol's scope.
#[derive(Clone, Debug)]
pub struct SymbolRule {
    /// The selector text.
    pub selector_text: String,
    pub(crate) selector: Selector,
    pub(crate) order: usize,
    /// `showInSymbolList`.
    pub show: Option<bool>,
    /// `showInIndexedSymbolList`.
    pub show_indexed: Option<bool>,
    /// `showInIndexedReferenceList`.
    pub show_references: Option<bool>,
    /// `symbolTransformation`.
    pub transform: Option<Transform>,
    /// `symbolIndexTransformation`.
    pub transform_indexed: Option<Transform>,
}

/// How the outline (`hl_syntax::Highlighter::outline`) nests symbols,
/// forced by the Hyperlime-only `outlineNesting` setting. Without it the
/// nesting is chosen automatically.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutlineNesting {
    /// By the containing `meta.class`/`meta.function`-style scope frames.
    Scope,
    /// By indentation (nearest preceding symbol with a smaller indent).
    Indentation,
    /// By heading level (`#` count), for Markdown-like headings.
    Heading,
}

impl OutlineNesting {
    fn parse(s: &str) -> Option<OutlineNesting> {
        match s {
            "scope" => Some(OutlineNesting::Scope),
            "indentation" => Some(OutlineNesting::Indentation),
            "heading" => Some(OutlineNesting::Heading),
            _ => None,
        }
    }
}

/// Settings of one preference file.
#[derive(Clone, Debug, Default)]
pub(crate) struct PrefSet {
    pub selector: Option<Selector>,
    pub vars: BTreeMap<String, String>,
    pub increase_indent: Option<String>,
    pub decrease_indent: Option<String>,
    pub bracket_indent_next_line: Option<String>,
    pub disable_indent_next_line: Option<String>,
    pub unindented_line: Option<String>,
    pub indent_parens: Option<bool>,
    pub outline_nesting: Option<OutlineNesting>,
    pub symbol: Option<Arc<SymbolRule>>,
}

fn flag(v: &serde_json::Value) -> Option<bool> {
    match v {
        serde_json::Value::Bool(b) => Some(*b),
        serde_json::Value::Number(n) => n.as_f64().map(|f| f != 0.0),
        serde_json::Value::String(s) => Some(!matches!(s.as_str(), "0" | "" | "false" | "no")),
        _ => None,
    }
}

impl PrefSet {
    /// Parses the text of a `.tmPreferences` plist.
    pub(crate) fn from_plist(text: &str, order: usize) -> Result<PrefSet> {
        let v = hl_resources::format::parse_plist(text)?;
        let obj = v
            .as_object()
            .ok_or_else(|| Error::Syntax("tmPreferences: not a dictionary".into()))?;
        let scope = obj.get("scope").and_then(|s| s.as_str()).unwrap_or("");
        let settings = obj
            .get("settings")
            .and_then(|s| s.as_object())
            .ok_or_else(|| Error::Syntax("tmPreferences: no settings".into()))?;
        let mut p = PrefSet {
            selector: Some(Selector::parse(scope)),
            ..PrefSet::default()
        };
        let string = |k: &str| settings.get(k).and_then(|v| v.as_str()).map(str::to_owned);
        p.increase_indent = string("increaseIndentPattern");
        p.decrease_indent = string("decreaseIndentPattern");
        p.bracket_indent_next_line = string("bracketIndentNextLinePattern");
        p.disable_indent_next_line = string("disableIndentNextLinePattern");
        p.unindented_line = string("unIndentedLinePattern");
        p.indent_parens = settings.get("indentParens").and_then(flag);
        p.outline_nesting = string("outlineNesting").and_then(|s| OutlineNesting::parse(&s));
        match settings.get("shellVariables") {
            Some(serde_json::Value::Array(a)) => {
                for e in a {
                    let name = e.get("name").and_then(|n| n.as_str());
                    let value = e.get("value").and_then(|n| n.as_str());
                    if let (Some(n), Some(v)) = (name, value) {
                        p.vars.insert(n.to_owned(), v.to_owned());
                    }
                }
            }
            Some(serde_json::Value::Object(o)) => {
                for (k, v) in o {
                    if let Some(s) = v.as_str() {
                        p.vars.insert(k.clone(), s.to_owned());
                    }
                }
            }
            _ => {}
        }
        let show = settings.get("showInSymbolList").and_then(flag);
        let show_indexed = settings.get("showInIndexedSymbolList").and_then(flag);
        let show_references = settings.get("showInIndexedReferenceList").and_then(flag);
        let tr = string("symbolTransformation").map(|s| Transform::parse(&s));
        let tr_idx = string("symbolIndexTransformation").map(|s| Transform::parse(&s));
        if show.is_some()
            || show_indexed.is_some()
            || show_references.is_some()
            || tr.is_some()
            || tr_idx.is_some()
        {
            p.symbol = Some(Arc::new(SymbolRule {
                selector_text: scope.to_owned(),
                selector: Selector::parse(scope),
                order,
                show,
                show_indexed,
                show_references,
                transform: tr,
                transform_indexed: tr_idx,
            }));
        }
        Ok(p)
    }
}

/// Merged metadata for a scope. See the [module docs](self).
#[derive(Clone, Debug, Default)]
pub struct Metadata {
    /// Comment styles, in `TM_COMMENT_START`, `_2`, `_3`... order.
    pub comments: Vec<CommentToken>,
    /// All merged `shellVariables`.
    pub shell_variables: BTreeMap<String, String>,
    /// `increaseIndentPattern` (regex source).
    pub increase_indent_pattern: Option<String>,
    /// `decreaseIndentPattern`.
    pub decrease_indent_pattern: Option<String>,
    /// `bracketIndentNextLinePattern`.
    pub bracket_indent_next_line_pattern: Option<String>,
    /// `disableIndentNextLinePattern`.
    pub disable_indent_next_line_pattern: Option<String>,
    /// `unIndentedLinePattern`.
    pub unindented_line_pattern: Option<String>,
    /// `indentParens`.
    pub indent_parens: Option<bool>,
    /// Hyperlime's `outlineNesting` (`None` = automatic).
    pub outline_nesting: Option<OutlineNesting>,
    /// All symbol rules (resolved per symbol scope, not per base scope).
    pub symbol_rules: Vec<Arc<SymbolRule>>,
}

impl Metadata {
    /// The first line-comment token (no end marker), e.g. `// `.
    pub fn line_comment(&self) -> Option<&CommentToken> {
        self.comments.iter().find(|c| c.end.is_none())
    }

    /// The first block-comment token (with an end marker).
    pub fn block_comment(&self) -> Option<&CommentToken> {
        self.comments.iter().find(|c| c.end.is_some())
    }

    /// Resolves the symbol rules for a scope stack (outermost first):
    /// `(shown, transformation)` for `list`. Per key, the matching rule with
    /// the best score wins; later rules win ties.
    pub fn resolve_symbol(&self, stack: &[&str], list: SymbolList) -> (bool, Option<&Transform>) {
        let mut show: Option<(u32, usize, bool)> = None;
        let mut tr: Option<(u32, usize, &Transform)> = None;
        for r in &self.symbol_rules {
            let score = r.selector.score_stack(stack);
            if score == 0 {
                continue;
            }
            let key = (score, r.order);
            let (s, t) = match list {
                SymbolList::Local => (r.show, r.transform.as_ref()),
                SymbolList::Indexed => (r.show_indexed, r.transform_indexed.as_ref()),
                // References are indexed by their plain name.
                SymbolList::References => (r.show_references, None),
            };
            if let Some(s) = s
                && show.is_none_or(|(sc, o, _)| key > (sc, o))
            {
                show = Some((score, r.order, s));
            }
            if let Some(t) = t
                && tr.is_none_or(|(sc, o, _)| key > (sc, o))
            {
                tr = Some((score, r.order, t));
            }
        }
        (show.is_some_and(|s| s.2), tr.map(|t| t.2))
    }
}

fn comments_from(vars: &BTreeMap<String, String>) -> Vec<CommentToken> {
    let mut out = Vec::new();
    for n in 1..=9 {
        let sfx = if n == 1 {
            String::new()
        } else {
            format!("_{n}")
        };
        let Some(start) = vars.get(&format!("TM_COMMENT_START{sfx}")) else {
            continue;
        };
        let end = vars.get(&format!("TM_COMMENT_END{sfx}")).cloned();
        let disable = vars
            .get(&format!("TM_COMMENT_DISABLE_INDENT{sfx}"))
            .is_some_and(|v| matches!(v.to_ascii_lowercase().as_str(), "yes" | "1" | "true"));
        out.push(CommentToken {
            start: start.clone(),
            end: end.filter(|e| !e.is_empty()),
            disable_indent: disable,
        });
    }
    out
}

/// Merges `prefs` for `scope` (see the module docs). `prefs` is in priority
/// order, lowest first.
pub(crate) fn merge(prefs: &[PrefSet], scope: &str) -> Metadata {
    let mut hits: Vec<(u32, usize, &PrefSet)> = prefs
        .iter()
        .enumerate()
        .filter_map(|(i, p)| {
            let s = p.selector.as_ref()?.score(scope);
            (s > 0).then_some((s, i, p))
        })
        .collect();
    hits.sort_by_key(|h| (h.0, h.1));
    let mut m = Metadata::default();
    for (_, _, p) in hits {
        for (k, v) in &p.vars {
            m.shell_variables.insert(k.clone(), v.clone());
        }
        macro_rules! over {
            ($f:ident, $t:ident) => {
                if p.$f.is_some() {
                    m.$t = p.$f.clone();
                }
            };
        }
        over!(increase_indent, increase_indent_pattern);
        over!(decrease_indent, decrease_indent_pattern);
        over!(bracket_indent_next_line, bracket_indent_next_line_pattern);
        over!(disable_indent_next_line, disable_indent_next_line_pattern);
        over!(unindented_line, unindented_line_pattern);
        over!(indent_parens, indent_parens);
        over!(outline_nesting, outline_nesting);
    }
    m.comments = comments_from(&m.shell_variables);
    m.symbol_rules = prefs.iter().filter_map(|p| p.symbol.clone()).collect();
    m
}

// ------------------------------------------------------------ fallbacks

fn vars(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

const C_INCREASE: &str = r"^.*\{[^}\x22\x27]*$|^.*\([^)\x22\x27]*$";
const C_DECREASE: &str = r"^\s*(\s*/\*.*\*/\s*)*[\}\)\]]";

/// Built-in fallback preferences (lowest priority).
pub(crate) fn fallbacks() -> Vec<PrefSet> {
    let mut out: Vec<PrefSet> = Vec::new();
    let line = |sel: &str, start: &str| PrefSet {
        selector: Some(Selector::parse(sel)),
        vars: vars(&[("TM_COMMENT_START", start)]),
        ..PrefSet::default()
    };
    let both = |sel: &str, ls: &str, bs: &str, be: &str| PrefSet {
        selector: Some(Selector::parse(sel)),
        vars: vars(&[
            ("TM_COMMENT_START", ls),
            ("TM_COMMENT_START_2", bs),
            ("TM_COMMENT_END_2", be),
        ]),
        ..PrefSet::default()
    };
    for (sel, ls) in [
        ("source.python", "# "),
        ("source.ruby", "# "),
        ("source.shell", "# "),
        ("source.yaml", "# "),
        ("source.toml", "# "),
        ("source.perl", "# "),
        ("source.makefile", "# "),
        ("source.dockerfile", "# "),
        ("source.sql", "-- "),
        ("source.lua", "-- "),
        ("source.haskell", "-- "),
        ("source.ini", "; "),
        ("source.diff", "# "),
        ("text.plain", ""),
    ] {
        if !ls.is_empty() {
            out.push(line(sel, ls));
        }
    }
    for sel in [
        "source.rust",
        "source.c",
        "source.c++",
        "source.objc",
        "source.java",
        "source.cs",
        "source.go",
        "source.js",
        "source.ts",
        "source.tsx",
        "source.jsx",
        "source.swift",
        "source.kotlin",
        "source.scala",
        "source.php",
        "source.dart",
        "source.json",
    ] {
        out.push(both(sel, "// ", "/*", "*/"));
    }
    out.push(PrefSet {
        selector: Some(Selector::parse("source.css, source.scss, source.less")),
        vars: vars(&[("TM_COMMENT_START", "/*"), ("TM_COMMENT_END", "*/")]),
        ..PrefSet::default()
    });
    for sel in ["text.html", "text.xml", "text.html.markdown"] {
        out.push(PrefSet {
            selector: Some(Selector::parse(sel)),
            vars: vars(&[("TM_COMMENT_START", "<!-- "), ("TM_COMMENT_END", " -->")]),
            ..PrefSet::default()
        });
    }
    // Indentation.
    for sel in [
        "source.rust",
        "source.c",
        "source.c++",
        "source.java",
        "source.cs",
        "source.go",
        "source.js",
        "source.ts",
        "source.css",
        "source.php",
        "source.swift",
        "source.kotlin",
    ] {
        out.push(PrefSet {
            selector: Some(Selector::parse(sel)),
            increase_indent: Some(C_INCREASE.into()),
            decrease_indent: Some(C_DECREASE.into()),
            ..PrefSet::default()
        });
    }
    out.push(PrefSet {
        selector: Some(Selector::parse("source.python")),
        increase_indent: Some(
            r"^\s*(class|def|elif|else|except|finally|for|if|try|while|with|async)\b.*:\s*(#.*)?$"
                .into(),
        ),
        ..PrefSet::default()
    });
    // Symbols. Definitions only, never calls.
    let defs = "entity.name.function, entity.name.type, entity.name.class, entity.name.struct, \
                entity.name.enum, entity.name.trait, entity.name.interface, entity.name.module, \
                entity.name.namespace, entity.name.impl, entity.name.union, entity.name.section";
    let sel = format!("({defs}) - meta.function-call - meta.path");
    let order = out.len();
    out.push(PrefSet {
        selector: Some(Selector::parse(&sel)),
        symbol: Some(Arc::new(SymbolRule {
            selector_text: sel.clone(),
            selector: Selector::parse(&sel),
            order,
            show: Some(true),
            show_indexed: Some(true),
            show_references: None,
            transform: None,
            transform_indexed: None,
        })),
        ..PrefSet::default()
    });
    // References (Goto Reference): calls. Sublime's rule comes from its
    // Default package, which is not redistributed; package rules for the
    // same scopes come later and win.
    let refs = "variable.function";
    let order = out.len();
    out.push(PrefSet {
        selector: Some(Selector::parse(refs)),
        symbol: Some(Arc::new(SymbolRule {
            selector_text: refs.to_owned(),
            selector: Selector::parse(refs),
            order,
            show: None,
            show_indexed: None,
            show_references: Some(true),
            transform: None,
            transform_indexed: None,
        })),
        ..PrefSet::default()
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transform_basic() {
        let t = Transform::parse(r"s/\s+/ /g; s/^(\w+) (\w+)$/$2 \1/");
        assert_eq!(t.apply("a   b"), "b a");
        assert_eq!(t.apply("foo   bar"), "bar foo");
        let t = Transform::parse(r"s/^pub\s+//");
        assert_eq!(t.apply("pub fn"), "fn");
        let t = Transform::parse(r"s/a/b/gi;");
        assert_eq!(t.apply("AaA"), "bbb");
        let t = Transform::parse(r"s|a/b|X|");
        assert_eq!(t.apply("a/b!"), "X!");
        let t = Transform::parse(r"s/\//-/g");
        assert_eq!(t.apply("a/b/c"), "a-b-c");
        let t = Transform::parse(r"s/x*/-/g");
        assert_eq!(t.apply("ab"), "-a-b-");
        assert!(Transform::parse("junk; s/(/x/").is_empty());
        let t = Transform::parse(r"s/(\w+)/${1}_$1/");
        assert_eq!(t.apply("ab cd"), "ab_ab cd");
    }

    #[test]
    fn plist_parse() {
        let text = r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>name</key><string>Comments</string>
<key>scope</key><string>source.foo</string>
<key>settings</key><dict>
 <key>shellVariables</key><array>
  <dict><key>name</key><string>TM_COMMENT_START</string><key>value</key><string>// </string></dict>
  <dict><key>name</key><string>TM_COMMENT_START_2</string><key>value</key><string>/*</string></dict>
  <dict><key>name</key><string>TM_COMMENT_END_2</string><key>value</key><string>*/</string></dict>
  <dict><key>name</key><string>TM_COMMENT_DISABLE_INDENT</string><key>value</key><string>yes</string></dict>
 </array>
 <key>increaseIndentPattern</key><string>x$</string>
 <key>showInSymbolList</key><integer>1</integer>
 <key>symbolTransformation</key><string>s/a/b/g;</string>
</dict></dict></plist>"#;
        let p = PrefSet::from_plist(text, 0).unwrap();
        let m = merge(&[p], "source.foo");
        assert_eq!(m.comments.len(), 2);
        assert!(m.comments[0].disable_indent && m.comments[0].end.is_none());
        assert_eq!(m.block_comment().unwrap().end.as_deref(), Some("*/"));
        assert_eq!(m.increase_indent_pattern.as_deref(), Some("x$"));
        assert_eq!(m.symbol_rules.len(), 1);
        let (show, tr) = m.resolve_symbol(&["source.foo"], SymbolList::Local);
        assert!(show);
        assert_eq!(tr.unwrap().apply("aa"), "bb");
        assert!(PrefSet::from_plist("<nope", 0).is_err());
    }

    #[test]
    fn merge_best_score_wins_per_key() {
        let mk = |sel: &str, pairs: &[(&str, &str)]| PrefSet {
            selector: Some(Selector::parse(sel)),
            vars: vars(pairs),
            ..PrefSet::default()
        };
        let prefs = vec![
            mk("source", &[("TM_COMMENT_START", "# "), ("A", "1")]),
            mk("source.x", &[("TM_COMMENT_START", "// ")]),
            mk("source.y", &[("TM_COMMENT_START", "!! ")]),
        ];
        let m = merge(&prefs, "source.x");
        assert_eq!(m.comments[0].start, "// ");
        assert_eq!(m.shell_variables["A"], "1");
        // Equal score: later wins.
        let prefs = vec![mk("source.x", &[("K", "1")]), mk("source.x", &[("K", "2")])];
        assert_eq!(merge(&prefs, "source.x").shell_variables["K"], "2");
    }
}
