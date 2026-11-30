//! Snippet body syntax: parsing and expansion.
//!
//! Supported (TextMate / Sublime flavour):
//!
//! - `$1`, `${1}`, `${1:default}` tab stops; defaults may nest other tab stops
//!   and variables (`${1:foo ${2:bar}}`)
//! - the same number twice: the occurrence with a default (else the first) is
//!   the *placeholder*, the others are *mirrors* of its text
//! - `$0` / `${0}`: where the caret ends (`${0:text}` inserts `text` with the
//!   caret before it)
//! - `${1|a,b,c|}` choices: the first choice is the default
//! - variables `$NAME`, `${NAME}`, `${NAME:default}` (the default is used when
//!   the variable is unset or empty); see [`SnippetContext`]. Unknown names
//!   expand to nothing
//! - transformations `${1/regex/format/flags}` and `${NAME/regex/format/flags}`
//!   (see [`Transform`])
//! - escapes `\$`, `\}` and `\\`; any other backslash is literal

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::ops::Range;

use crate::transform::Transform;

/// A snippet body that failed to parse.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParseError {
    /// Char offset in the snippet source.
    pub offset: usize,
    /// What went wrong.
    pub message: String,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "snippet error at {}: {}", self.offset, self.message)
    }
}

impl std::error::Error for ParseError {}

#[derive(Clone, Debug)]
enum Node {
    Text(String),
    Tab { number: u32, kind: Kind },
    Var { name: String, kind: Kind },
}

#[derive(Clone, Debug)]
enum Kind {
    Plain,
    Default(Vec<Node>),
    Transform(Transform),
}

/// A parsed snippet body.
#[derive(Clone, Debug)]
pub struct Snippet {
    nodes: Vec<Node>,
}

/// Information about the insertion point, used for variables and layout.
#[derive(Clone, Debug, Default)]
pub struct SnippetContext {
    /// Selected text (`$SELECTION`, `$TM_SELECTED_TEXT`).
    pub selection: String,
    /// `$TM_FILENAME`.
    pub filename: Option<String>,
    /// `$TM_FILEPATH`.
    pub filepath: Option<String>,
    /// `$TM_LINE_INDEX`: 0-based column of the insertion point.
    pub line_index: usize,
    /// `$TM_LINE_NUMBER`: 1-based line number.
    pub line_number: usize,
    /// `$TM_CURRENT_LINE`.
    pub current_line: String,
    /// `$TM_CURRENT_WORD`.
    pub current_word: String,
    /// `$TM_SOFT_TABS` (`YES` when true, else `NO`).
    pub soft_tabs: bool,
    /// `$TM_TAB_SIZE`.
    pub tab_size: usize,
    /// Indentation of the insertion line; added after every line break in the
    /// expansion.
    pub indent: String,
    /// Convert tab characters of the snippet to `tab_size` spaces.
    pub translate_tabs_to_spaces: bool,
    /// Additional variables.
    pub extra: BTreeMap<String, String>,
}

/// A mirror of a field: a second place showing the field's text.
#[derive(Clone, Debug)]
pub struct Mirror {
    /// Char range in [`Expansion::text`].
    pub range: Range<usize>,
    /// Transformation applied to the placeholder's text, if any.
    pub transform: Option<Transform>,
}

/// One numbered field of an expansion.
#[derive(Clone, Debug)]
pub struct Field {
    /// The field number (always at least 1).
    pub number: u32,
    /// Char range of the placeholder. `None` if every occurrence is a
    /// transformed mirror (nothing to edit).
    pub primary: Option<Range<usize>>,
    /// Other occurrences, in document order.
    pub mirrors: Vec<Mirror>,
}

/// The result of expanding a snippet: plain text plus where its fields are.
#[derive(Clone, Debug)]
pub struct Expansion {
    /// The text to insert (indentation and tabs already applied).
    pub text: String,
    /// Numbered fields in ascending order.
    pub fields: Vec<Field>,
    /// Char offset of `$0` (the end of the text if absent).
    pub end: usize,
}

impl Snippet {
    /// Parse a snippet body.
    pub fn parse(src: &str) -> Result<Snippet, ParseError> {
        let mut p = Parser {
            c: src.chars().collect(),
            i: 0,
        };
        let nodes = p.nodes(false)?;
        Ok(Snippet { nodes })
    }

    /// Expand the snippet for `ctx`.
    pub fn expand(&self, ctx: &SnippetContext) -> Expansion {
        let mut primaries: HashMap<u32, &Node> = HashMap::new();
        let mut first_plain: HashMap<u32, &Node> = HashMap::new();
        collect(&self.nodes, &mut primaries, &mut first_plain);
        for (n, node) in first_plain {
            primaries.entry(n).or_insert(node);
        }
        let mut r = Renderer {
            ctx,
            primaries,
            out: String::new(),
            len: 0,
            fields: BTreeMap::new(),
            end: None,
        };
        r.render(&self.nodes);
        let len = r.len;
        Expansion {
            text: r.out,
            fields: r.fields.into_values().collect(),
            end: r.end.unwrap_or(len),
        }
    }
}

/// Pick the placeholder for each number: the first occurrence with a default,
/// else the first plain occurrence. Transformed occurrences never qualify.
fn collect<'a>(
    nodes: &'a [Node],
    defaults: &mut HashMap<u32, &'a Node>,
    plain: &mut HashMap<u32, &'a Node>,
) {
    for node in nodes {
        match node {
            Node::Tab { number, kind } if *number != 0 => match kind {
                Kind::Default(children) => {
                    defaults.entry(*number).or_insert(node);
                    collect(children, defaults, plain);
                }
                Kind::Plain => {
                    plain.entry(*number).or_insert(node);
                }
                Kind::Transform(_) => {}
            },
            Node::Tab {
                kind: Kind::Default(children),
                ..
            }
            | Node::Var {
                kind: Kind::Default(children),
                ..
            } => collect(children, defaults, plain),
            _ => {}
        }
    }
}

struct Renderer<'a> {
    ctx: &'a SnippetContext,
    primaries: HashMap<u32, &'a Node>,
    out: String,
    len: usize,
    fields: BTreeMap<u32, Field>,
    end: Option<usize>,
}

const MAX_DEPTH: usize = 8;

impl<'a> Renderer<'a> {
    fn conv(&self, s: &str) -> String {
        let mut out = String::with_capacity(s.len());
        for c in s.chars() {
            match c {
                '\n' => {
                    out.push('\n');
                    out.push_str(&self.ctx.indent);
                }
                '\t' if self.ctx.translate_tabs_to_spaces => {
                    for _ in 0..self.ctx.tab_size.max(1) {
                        out.push(' ');
                    }
                }
                c => out.push(c),
            }
        }
        out
    }

    fn push(&mut self, s: &str) {
        let s = self.conv(s);
        self.len += s.chars().count();
        self.out.push_str(&s);
    }

    fn var_value(&self, name: &str) -> Option<String> {
        let c = self.ctx;
        let v = match name {
            "SELECTION" | "TM_SELECTED_TEXT" => c.selection.clone(),
            "TM_FILENAME" => c.filename.clone()?,
            "TM_FILEPATH" => c.filepath.clone()?,
            "TM_LINE_INDEX" => c.line_index.to_string(),
            "TM_LINE_NUMBER" => c.line_number.to_string(),
            "TM_CURRENT_LINE" => c.current_line.clone(),
            "TM_CURRENT_WORD" => c.current_word.clone(),
            "TM_SOFT_TABS" => if c.soft_tabs { "YES" } else { "NO" }.to_string(),
            "TM_TAB_SIZE" => c.tab_size.to_string(),
            other => c.extra.get(other)?.clone(),
        };
        Some(v)
    }

    /// Text of nodes without recording fields (used for mirror contents).
    fn plain(&self, nodes: &[Node], depth: usize) -> String {
        let mut out = String::new();
        if depth > MAX_DEPTH {
            return out;
        }
        for node in nodes {
            match node {
                Node::Text(t) => out.push_str(&self.conv(t)),
                Node::Var { name, kind } => {
                    let v = self.var_value(name).unwrap_or_default();
                    match kind {
                        Kind::Plain => out.push_str(&self.conv(&v)),
                        Kind::Transform(t) => out.push_str(&self.conv(&t.apply(&v))),
                        Kind::Default(d) => {
                            if v.is_empty() {
                                out.push_str(&self.plain(d, depth + 1));
                            } else {
                                out.push_str(&self.conv(&v));
                            }
                        }
                    }
                }
                Node::Tab { number, kind } => {
                    let own = match kind {
                        Kind::Default(d) => Some(self.plain(d, depth + 1)),
                        _ => None,
                    };
                    let value = self.value_of(*number, depth + 1);
                    match kind {
                        Kind::Transform(t) => out.push_str(&self.conv(&t.apply(&value))),
                        _ if *number == 0 => out.push_str(&own.unwrap_or_default()),
                        _ => out.push_str(&value),
                    }
                }
            }
        }
        out
    }

    /// The text of field `number`'s placeholder.
    fn value_of(&self, number: u32, depth: usize) -> String {
        match self.primaries.get(&number) {
            Some(Node::Tab {
                kind: Kind::Default(d),
                ..
            }) => self.plain(d, depth),
            _ => String::new(),
        }
    }

    fn render(&mut self, nodes: &'a [Node]) {
        for node in nodes {
            match node {
                Node::Text(t) => self.push(t),
                Node::Var { name, kind } => {
                    let v = self.var_value(name).unwrap_or_default();
                    match kind {
                        Kind::Plain => self.push(&v),
                        Kind::Transform(t) => {
                            let s = t.apply(&v);
                            self.push(&s);
                        }
                        Kind::Default(d) => {
                            if v.is_empty() {
                                self.render(d);
                            } else {
                                self.push(&v);
                            }
                        }
                    }
                }
                Node::Tab { number, kind } => self.render_tab(node, *number, kind),
            }
        }
    }

    fn render_tab(&mut self, node: &'a Node, number: u32, kind: &'a Kind) {
        if number == 0 {
            if self.end.is_none() {
                self.end = Some(self.len);
            }
            if let Kind::Default(d) = kind {
                self.render(d);
            }
            return;
        }
        let start = self.len;
        let is_primary = self
            .primaries
            .get(&number)
            .is_some_and(|p| std::ptr::eq(*p, node));
        self.fields.entry(number).or_insert_with(|| Field {
            number,
            primary: None,
            mirrors: Vec::new(),
        });
        if is_primary {
            if let Kind::Default(d) = kind {
                self.render(d);
            }
            let range = start..self.len;
            if let Some(f) = self.fields.get_mut(&number) {
                f.primary = Some(range);
            }
        } else {
            let value = self.value_of(number, 0);
            let (text, transform) = match kind {
                Kind::Transform(t) => (t.apply(&value), Some(t.clone())),
                _ => (value, None),
            };
            // `value` is already converted; avoid converting twice.
            self.len += text.chars().count();
            self.out.push_str(&text);
            if let Some(f) = self.fields.get_mut(&number) {
                f.mirrors.push(Mirror {
                    range: start..self.len,
                    transform,
                });
            }
        }
    }
}

struct Parser {
    c: Vec<char>,
    i: usize,
}

impl Parser {
    fn err<T>(&self, message: &str) -> Result<T, ParseError> {
        Err(ParseError {
            offset: self.i,
            message: message.to_string(),
        })
    }

    fn peek(&self) -> Option<char> {
        self.c.get(self.i).copied()
    }

    fn nodes(&mut self, in_brace: bool) -> Result<Vec<Node>, ParseError> {
        let mut out = Vec::new();
        let mut text = String::new();
        while let Some(ch) = self.peek() {
            match ch {
                '}' if in_brace => break,
                '\\' => match self.c.get(self.i + 1) {
                    Some(&n @ ('$' | '}' | '\\')) => {
                        text.push(n);
                        self.i += 2;
                    }
                    _ => {
                        text.push('\\');
                        self.i += 1;
                    }
                },
                '$' => {
                    let start = self.i;
                    if let Some(node) = self.dollar()? {
                        if !text.is_empty() {
                            out.push(Node::Text(std::mem::take(&mut text)));
                        }
                        out.push(node);
                    } else {
                        self.i = start + 1;
                        text.push('$');
                    }
                }
                c => {
                    text.push(c);
                    self.i += 1;
                }
            }
        }
        if !text.is_empty() {
            out.push(Node::Text(text));
        }
        Ok(out)
    }

    fn digits(&mut self) -> Option<u32> {
        let start = self.i;
        let mut n: u32 = 0;
        while let Some(d) = self.peek().and_then(|c| c.to_digit(10)) {
            n = n.saturating_mul(10).saturating_add(d);
            self.i += 1;
        }
        (self.i > start).then_some(n)
    }

    fn ident(&mut self) -> Option<String> {
        let start = self.i;
        if !self
            .peek()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        {
            return None;
        }
        while self
            .peek()
            .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            self.i += 1;
        }
        Some(self.c[start..self.i].iter().collect())
    }

    /// At `$`. `None` means a literal dollar sign.
    fn dollar(&mut self) -> Result<Option<Node>, ParseError> {
        self.i += 1;
        if let Some(number) = self.digits() {
            return Ok(Some(Node::Tab {
                number,
                kind: Kind::Plain,
            }));
        }
        if let Some(name) = self.ident() {
            return Ok(Some(Node::Var {
                name,
                kind: Kind::Plain,
            }));
        }
        if self.peek() != Some('{') {
            return Ok(None);
        }
        self.i += 1;
        let number = self.digits();
        let name = if number.is_none() {
            match self.ident() {
                Some(n) => Some(n),
                None => return self.err("expected a number or name after \"${\""),
            }
        } else {
            None
        };
        let kind = match self.peek() {
            Some('}') => Kind::Plain,
            Some(':') => {
                self.i += 1;
                Kind::Default(self.nodes(true)?)
            }
            Some('/') => {
                self.i += 1;
                Kind::Transform(self.transform()?)
            }
            Some('|') if number.is_some() => {
                self.i += 1;
                let mut choice = String::new();
                let mut first = None;
                loop {
                    match self.peek() {
                        None => return self.err("unterminated choice"),
                        Some('\\') if self.c.get(self.i + 1).is_some() => {
                            choice.push(self.c[self.i + 1]);
                            self.i += 2;
                        }
                        Some(',') | Some('|') => {
                            let end = self.peek() == Some('|');
                            first.get_or_insert_with(|| std::mem::take(&mut choice));
                            choice.clear();
                            self.i += 1;
                            if end {
                                break;
                            }
                        }
                        Some(c) => {
                            choice.push(c);
                            self.i += 1;
                        }
                    }
                }
                Kind::Default(vec![Node::Text(first.unwrap_or_default())])
            }
            _ => return self.err("expected \":\", \"/\" or \"}\""),
        };
        if self.peek() != Some('}') {
            return self.err("missing closing \"}\"");
        }
        self.i += 1;
        Ok(Some(match (number, name) {
            (Some(number), _) => Node::Tab { number, kind },
            (None, Some(name)) => Node::Var { name, kind },
            _ => unreachable!("number or name is set"),
        }))
    }

    /// After the opening `/`: `regex/format/flags`, up to (not including) `}`.
    fn transform(&mut self) -> Result<Transform, ParseError> {
        let mut regex = String::new();
        loop {
            match self.peek() {
                None => return self.err("unterminated transformation"),
                Some('\\') if self.c.get(self.i + 1).is_some() => {
                    let n = self.c[self.i + 1];
                    if n != '/' {
                        regex.push('\\');
                    }
                    regex.push(n);
                    self.i += 2;
                }
                Some('/') => {
                    self.i += 1;
                    break;
                }
                Some(c) => {
                    regex.push(c);
                    self.i += 1;
                }
            }
        }
        let mut format = String::new();
        loop {
            match self.peek() {
                None => return self.err("unterminated transformation"),
                Some('\\') if self.c.get(self.i + 1).is_some() => {
                    format.push('\\');
                    format.push(self.c[self.i + 1]);
                    self.i += 2;
                }
                Some('/') => {
                    self.i += 1;
                    break;
                }
                Some(c) => {
                    format.push(c);
                    self.i += 1;
                }
            }
        }
        let mut flags = String::new();
        while let Some(c) = self.peek() {
            if c == '}' {
                break;
            }
            flags.push(c);
            self.i += 1;
        }
        Transform::new(&regex, &format, &flags).map_err(|message| ParseError {
            offset: self.i,
            message,
        })
    }
}

#[cfg(test)]
#[allow(clippy::type_complexity, clippy::single_range_in_vec_init)]
mod tests {
    use super::*;

    fn ex(src: &str) -> Expansion {
        Snippet::parse(src)
            .unwrap()
            .expand(&SnippetContext::default())
    }

    fn ex_ctx(src: &str, ctx: &SnippetContext) -> Expansion {
        Snippet::parse(src).unwrap().expand(ctx)
    }

    fn ranges(e: &Expansion) -> Vec<(u32, Option<Range<usize>>, Vec<Range<usize>>)> {
        e.fields
            .iter()
            .map(|f| {
                (
                    f.number,
                    f.primary.clone(),
                    f.mirrors.iter().map(|m| m.range.clone()).collect(),
                )
            })
            .collect()
    }

    #[test]
    fn plain_and_default_fields() {
        let e = ex("fn ${1:name}($2) {\n\t$0\n}");
        assert_eq!(e.text, "fn name() {\n\t\n}");
        assert_eq!(
            ranges(&e),
            vec![(1, Some(3..7), vec![]), (2, Some(8..8), vec![])]
        );
        assert_eq!(e.end, 13);
    }

    #[test]
    fn nesting() {
        let e = ex("${1:foo ${2:bar}!}$0");
        assert_eq!(e.text, "foo bar!");
        assert_eq!(
            ranges(&e),
            vec![(1, Some(0..8), vec![]), (2, Some(4..7), vec![])]
        );
        assert_eq!(e.end, 8);
    }

    #[test]
    fn mirrors() {
        let e = ex("$1 and ${1:x} and ${1}");
        assert_eq!(e.text, "x and x and x");
        assert_eq!(ranges(&e), vec![(1, Some(6..7), vec![0..1, 12..13])]);
        // First plain occurrence is the placeholder when no default exists.
        let e = ex("$1-$1");
        assert_eq!(ranges(&e), vec![(1, Some(0..0), vec![1..1])]);
    }

    #[test]
    fn nested_mirror_uses_expanded_text() {
        let e = ex("${1:a${2:b}c} $1");
        assert_eq!(e.text, "abc abc");
    }

    #[test]
    fn transforms() {
        let e = ex("${1:hello world} ${1/(\\w+) (\\w+)/$2 $1/}");
        assert_eq!(e.text, "hello world world hello");
        let f = &e.fields[0];
        assert!(f.mirrors[0].transform.is_some());
        let e = ex("${1:ab}${1/./x/g}");
        assert_eq!(e.text, "abxx");
        // Escaped slash in the regex and format.
        let e = ex("${1:a/b}${1/\\//\\//g}");
        assert_eq!(e.text, "a/ba/b");
    }

    #[test]
    fn only_transform_has_no_primary() {
        let e = ex("${1/a/b/}");
        assert_eq!(ranges(&e), vec![(1, None, vec![0..0])]);
    }

    #[test]
    fn escapes() {
        assert_eq!(
            ex("\\$1 \\} \\\\ \\n $ $$ ${1:a\\}b}").text,
            "$1 } \\ \\n $ $$ a}b"
        );
        assert_eq!(ex("cost: $").text, "cost: $");
    }

    #[test]
    fn variables() {
        let ctx = SnippetContext {
            selection: "sel".into(),
            filename: Some("a.rs".into()),
            filepath: Some("/p/a.rs".into()),
            line_index: 4,
            line_number: 7,
            current_line: "  foo".into(),
            current_word: "foo".into(),
            soft_tabs: true,
            tab_size: 2,
            ..Default::default()
        };
        let e = ex_ctx(
            "$SELECTION|${TM_SELECTED_TEXT}|$TM_FILENAME|$TM_FILEPATH|$TM_LINE_INDEX|\
             $TM_LINE_NUMBER|$TM_CURRENT_LINE|$TM_CURRENT_WORD|$TM_SOFT_TABS|$TM_TAB_SIZE",
            &ctx,
        );
        assert_eq!(e.text, "sel|sel|a.rs|/p/a.rs|4|7|  foo|foo|YES|2");
        // Defaults only apply for unset / empty variables.
        let e = ex("${TM_FILENAME:untitled}-${SELECTION:none}-$NOPE.");
        assert_eq!(e.text, "untitled-none-.");
        let e = ex_ctx("${TM_FILENAME/\\.rs$/_test.rs/}", &ctx);
        assert_eq!(e.text, "a_test.rs");
        // Default containing a field.
        let e = ex("${SELECTION:${1:dflt}}");
        assert_eq!(e.text, "dflt");
        assert_eq!(ranges(&e), vec![(1, Some(0..4), vec![])]);
    }

    #[test]
    fn dollar_zero_with_default() {
        let ctx = SnippetContext {
            selection: "ab".into(),
            ..Default::default()
        };
        let e = ex_ctx("(${0:$SELECTION})", &ctx);
        assert_eq!(e.text, "(ab)");
        assert_eq!(e.end, 1);
    }

    #[test]
    fn indentation_and_tabs() {
        let ctx = SnippetContext {
            indent: "  ".into(),
            tab_size: 2,
            translate_tabs_to_spaces: true,
            ..Default::default()
        };
        let e = ex_ctx("{\n\t${1:x}\n}$0", &ctx);
        assert_eq!(e.text, "{\n    x\n  }");
        assert_eq!(ranges(&e), vec![(1, Some(6..7), vec![])]);
        assert_eq!(e.end, 11);
        // Multi-line selection is indented too.
        let ctx = SnippetContext {
            selection: "a\nb".into(),
            indent: "\t".into(),
            ..Default::default()
        };
        assert_eq!(ex_ctx("$SELECTION", &ctx).text, "a\n\tb");
    }

    #[test]
    fn choice_takes_first() {
        assert_eq!(ex("${1|one,two|}").text, "one");
    }

    #[test]
    fn errors() {
        assert!(Snippet::parse("${1:abc").is_err());
        assert!(Snippet::parse("${1/(/x/}").is_err());
        assert!(Snippet::parse("${").is_err());
        assert!(Snippet::parse("${1/a/b").is_err());
    }

    #[test]
    fn self_referencing_does_not_hang() {
        let e = ex("${1:a$1}");
        assert!(e.text.starts_with('a'));
    }
}
