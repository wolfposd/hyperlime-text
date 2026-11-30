//! Scope selectors, as described in the public selector documentation.
//!
//! # Syntax
//!
//! * `a.b` matches a scope element when its dot-separated atoms start with
//!   `a`, `b` (prefix match on whole atoms: `string` matches `string.quoted`
//!   but `str` does not). An atom `*` matches any atom.
//! * Elements separated by spaces are *descendants*: `source string` needs
//!   a `source...` element somewhere before (outer to) a `string...` element.
//! * `-` excludes: `a - b` matches `a` unless `b` matches (anywhere in the
//!   scope stack).
//! * `&` is *and*, `|` is *or*, `,` is a union (alternatives); `( ... )`
//!   groups.
//! * A leading `^` on an element anchors it to the first scope of the stack,
//!   a trailing `$` to the last one.
//!
//! Precedence, loosest to tightest: `,`, `|`, `&`, `-`, descendant.
//! `a b - c d` is `(a b) - (c d)`. An empty selector matches everything.
//! A selector that fails to parse (unbalanced parentheses, ...) matches
//! nothing.
//!
//! # Scoring
//!
//! A match has three measures: `depth` (index of the deepest stack element
//! the match reaches, plus one), `atoms` (total atoms in the matched
//! elements) and `parts` (number of matched elements). The score is
//! `min(depth,255) << 16 | min(atoms,255) << 8 | min(parts,255)`, so
//! deeper matches always beat shallower ones, then longer (more specific)
//! atom prefixes win, then more elements. A selector without a positive
//! part (empty, or only exclusions) scores `1`. Alternatives (`,` and `|`)
//! score the best branch; `&` the weaker branch; `a - b` scores `a`.
//! Score `0` means no match. Matching an element against the stack is
//! greedy from the innermost element outwards, which yields the highest
//! score a descendant chain can reach.

use std::fmt;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Comp {
    atoms: Vec<String>,
    anchor_start: bool,
    anchor_end: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Item {
    Comp(Comp),
    Group(Box<Node>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Node {
    /// `,` alternatives.
    Union(Vec<Node>),
    /// `|`.
    Or(Vec<Node>),
    /// `&`.
    And(Vec<Node>),
    /// `a - b - c`: `lhs` minus each of `rhs`. `lhs` may be empty.
    Diff(Vec<Item>, Vec<Vec<Item>>),
}

/// A parsed selector, reusable for many matches.
#[derive(Clone, PartialEq, Eq)]
pub struct Selector {
    /// `None` if the text did not parse.
    root: Option<Node>,
}

impl fmt::Debug for Selector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Selector({})",
            if self.root.is_some() { "ok" } else { "invalid" }
        )
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct M {
    last: usize,
    atoms: u32,
    parts: u32,
}

impl M {
    fn score(self) -> u32 {
        if self.parts == 0 {
            return 1;
        }
        let d = (self.last as u32 + 1).min(255);
        (d << 16) | (self.atoms.min(255) << 8) | self.parts.min(255)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Tok {
    Open,
    Close,
    Comma,
    Pipe,
    Amp,
    Minus,
    Word(String),
}

fn tokenize(s: &str) -> Vec<Tok> {
    let mut out = Vec::new();
    let mut word = String::new();
    let flush = |word: &mut String, out: &mut Vec<Tok>| {
        if !word.is_empty() {
            out.push(Tok::Word(std::mem::take(word)));
        }
    };
    for c in s.chars() {
        let op = match c {
            '(' => Some(Tok::Open),
            ')' => Some(Tok::Close),
            ',' => Some(Tok::Comma),
            '|' => Some(Tok::Pipe),
            '&' => Some(Tok::Amp),
            // `-` is an operator only where a word could not start with it.
            '-' if word.is_empty() => Some(Tok::Minus),
            _ => None,
        };
        match op {
            Some(t) => {
                flush(&mut word, &mut out);
                out.push(t);
            }
            None if c.is_whitespace() => flush(&mut word, &mut out),
            None => word.push(c),
        }
    }
    flush(&mut word, &mut out);
    out
}

struct Parser {
    toks: Vec<Tok>,
    pos: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.pos)
    }

    fn union(&mut self) -> Option<Node> {
        let mut v = vec![self.or()?];
        while self.peek() == Some(&Tok::Comma) {
            self.pos += 1;
            v.push(self.or()?);
        }
        Some(if v.len() == 1 {
            v.pop()?
        } else {
            Node::Union(v)
        })
    }

    fn or(&mut self) -> Option<Node> {
        let mut v = vec![self.and()?];
        while self.peek() == Some(&Tok::Pipe) {
            self.pos += 1;
            v.push(self.and()?);
        }
        Some(if v.len() == 1 { v.pop()? } else { Node::Or(v) })
    }

    fn and(&mut self) -> Option<Node> {
        let mut v = vec![self.diff()?];
        while self.peek() == Some(&Tok::Amp) {
            self.pos += 1;
            v.push(self.diff()?);
        }
        Some(if v.len() == 1 { v.pop()? } else { Node::And(v) })
    }

    fn diff(&mut self) -> Option<Node> {
        let lhs = self.path()?;
        let mut rhs = Vec::new();
        while self.peek() == Some(&Tok::Minus) {
            self.pos += 1;
            rhs.push(self.path()?);
        }
        Some(Node::Diff(lhs, rhs))
    }

    fn path(&mut self) -> Option<Vec<Item>> {
        let mut items = Vec::new();
        loop {
            match self.peek() {
                Some(Tok::Word(w)) => {
                    items.push(Item::Comp(comp(w)));
                    self.pos += 1;
                }
                Some(Tok::Open) => {
                    self.pos += 1;
                    let inner = self.union()?;
                    if self.peek() != Some(&Tok::Close) {
                        return None;
                    }
                    self.pos += 1;
                    items.push(Item::Group(Box::new(inner)));
                }
                _ => return Some(items),
            }
        }
    }
}

fn comp(w: &str) -> Comp {
    let anchor_start = w.starts_with('^');
    let anchor_end = w.len() > 1 && w.ends_with('$');
    let core = w.strip_prefix('^').unwrap_or(w);
    let core = if anchor_end {
        &core[..core.len() - 1]
    } else {
        core
    };
    Comp {
        atoms: core
            .split('.')
            .filter(|a| !a.is_empty())
            .map(str::to_owned)
            .collect(),
        anchor_start,
        anchor_end,
    }
}

fn comp_matches(c: &Comp, element: &str) -> bool {
    let mut e = element.split('.');
    c.atoms
        .iter()
        .all(|a| matches!(e.next(), Some(x) if a == "*" || a == x))
}

impl Selector {
    /// Parses `text`; never fails (an invalid selector matches nothing).
    pub fn parse(text: &str) -> Selector {
        let mut p = Parser {
            toks: tokenize(text),
            pos: 0,
        };
        let root = p.union().filter(|_| p.pos == p.toks.len());
        Selector { root }
    }

    /// Score against a scope stack (outermost first); `0` = no match.
    pub fn score_stack(&self, stack: &[&str]) -> u32 {
        match &self.root {
            Some(n) => eval(n, stack, 0, stack.len()).map_or(0, M::score),
            None => 0,
        }
    }

    /// Score against a space-separated scope name; see [`score_selector`].
    pub fn score(&self, scope: &str) -> u32 {
        let stack: Vec<&str> = scope.split_whitespace().collect();
        self.score_stack(&stack)
    }
}

/// Matches `items` against `stack[lo..hi]`, chain-wise from the end.
fn eval_path(items: &[Item], stack: &[&str], lo: usize, hi: usize) -> Option<M> {
    if items.is_empty() {
        return Some(M {
            last: 0,
            atoms: 0,
            parts: 0,
        });
    }
    let mut hi = hi;
    let mut total = M {
        last: 0,
        atoms: 0,
        parts: 0,
    };
    let mut first = true;
    for item in items.iter().rev() {
        let mut found = None;
        for k in (lo..hi).rev() {
            let m = match item {
                Item::Comp(c) => {
                    let ok = comp_matches(c, stack[k])
                        && (!c.anchor_start || k == 0)
                        && (!c.anchor_end || k + 1 == stack.len());
                    ok.then_some(M {
                        last: k,
                        atoms: c.atoms.len() as u32,
                        parts: 1,
                    })
                }
                Item::Group(g) => eval(g, stack, lo, k + 1).filter(|m| m.last == k),
            };
            if let Some(m) = m {
                found = Some(m);
                break;
            }
        }
        let m = found?;
        if first {
            total.last = m.last;
            first = false;
        }
        total.atoms += m.atoms;
        total.parts += m.parts;
        hi = m.last;
    }
    Some(total)
}

fn eval(node: &Node, stack: &[&str], lo: usize, hi: usize) -> Option<M> {
    match node {
        Node::Union(v) | Node::Or(v) => v
            .iter()
            .filter_map(|n| eval(n, stack, lo, hi))
            .max_by_key(|m| m.score()),
        Node::And(v) => {
            let mut best: Option<M> = None;
            for n in v {
                let m = eval(n, stack, lo, hi)?;
                best = Some(match best {
                    Some(b) if b.score() <= m.score() => b,
                    _ => m,
                });
            }
            best
        }
        Node::Diff(lhs, rhs) => {
            let m = if lhs.is_empty() {
                M {
                    last: 0,
                    atoms: 0,
                    parts: 0,
                }
            } else {
                eval_path(lhs, stack, lo, hi)?
            };
            let excluded = rhs
                .iter()
                .any(|r| !r.is_empty() && eval_path(r, stack, lo, hi).is_some());
            (!excluded).then_some(m)
        }
    }
}

/// Scores `selector` against the space-separated scope name `scope`
/// (e.g. `"source.rust meta.function.rust string.quoted.double.rust "`).
/// Returns `0` for no match; higher is more specific. Exact rules are in the
/// [module documentation](self).
pub fn score_selector(scope: &str, selector: &str) -> u32 {
    Selector::parse(selector).score(scope)
}

/// True if `selector` matches `scope` (`score_selector(..) > 0`).
pub fn matches_selector(scope: &str, selector: &str) -> bool {
    score_selector(scope, selector) > 0
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: &str = "source.rust meta.function.rust string.quoted.double.rust ";

    #[test]
    fn match_table() {
        let cases: &[(&str, &str, bool)] = &[
            (S, "source", true),
            (S, "source.rust", true),
            (S, "source.rus", false),
            (S, "source.rust.extra", false),
            (S, "string", true),
            (S, "string.quoted", true),
            (S, "string.double", false),
            (S, "source string", true),
            (S, "string source", false),
            (S, "source meta string", true),
            (S, "meta source", false),
            (S, "source.rust string.quoted.double.rust", true),
            (S, "comment", false),
            (S, "comment, string", true),
            (S, "comment, keyword", false),
            (S, "string - comment", true),
            (S, "string - string.quoted", false),
            (S, "string - meta.function", false),
            (S, "source - comment - keyword", true),
            (S, "source - comment - string", false),
            (S, "- comment", true),
            (S, "- string", false),
            (S, "", true),
            (S, "string | comment", true),
            (S, "comment | keyword", false),
            (S, "string & meta", true),
            (S, "string & comment", false),
            (S, "(comment | string) & source", true),
            (S, "source (meta | comment) string", true),
            (S, "source (comment | keyword) string", false),
            (S, "(source meta) string", true),
            (S, "(meta source) string", false),
            (S, "^source", true),
            (S, "^meta", false),
            (S, "double.rust$", false),
            (S, "string.quoted.double.rust$", true),
            (S, "string$", true),
            (S, "meta$", false),
            (S, "source.*", true),
            (S, "*.rust", true),
            (S, "string.*.double", true),
            (S, "meta.function-call", false),
            ("source.x meta.function-call.x ", "meta.function-call", true),
            (
                "source.x meta.function-call.x ",
                "meta.function - meta.function-call",
                false,
            ),
            ("", "source", false),
            ("", "", true),
            ("", "- comment", true),
            (S, "(", false),
            (S, "source)", false),
            (S, "source -", true),
            (S, "a b - c d, source", true),
            (
                "text.html source.js string.quoted ",
                "text.html - text.html source",
                false,
            ),
            ("text.html meta.tag ", "text.html - text.html source", true),
            ("  source.rust\tstring ", "source string", true),
        ];
        for &(scope, sel, want) in cases {
            assert_eq!(
                matches_selector(scope, sel),
                want,
                "scope {scope:?} selector {sel:?}"
            );
        }
    }

    #[test]
    fn scores_are_ordered() {
        let deep = score_selector(S, "string");
        let shallow = score_selector(S, "source");
        assert!(deep > shallow, "deeper element wins");
        let long = score_selector(S, "string.quoted.double");
        let short = score_selector(S, "string");
        assert!(long > short, "longer prefix wins");
        let two = score_selector(S, "meta string");
        assert!(two > short, "more elements win at equal depth");
        assert!(
            score_selector(S, "string, source") == deep,
            "union takes the best"
        );
        assert_eq!(score_selector(S, "string | source"), deep);
        assert_eq!(score_selector(S, "string & source"), shallow);
        assert_eq!(score_selector(S, "string - comment"), deep);
        assert_eq!(score_selector(S, "nope"), 0);
        assert_eq!(score_selector(S, ""), 1);
        assert_eq!(score_selector(S, "- comment"), 1);
        assert_eq!(score_selector(S, "- string"), 0);
    }

    #[test]
    fn exact_scores() {
        // depth 3 (index 2 + 1), atoms 3, parts 1.
        assert_eq!(
            score_selector(S, "string.quoted.double"),
            (3 << 16) | (3 << 8) | 1
        );
        assert_eq!(score_selector(S, "source.rust"), (1 << 16) | (2 << 8) | 1);
        assert_eq!(score_selector(S, "source string"), (3 << 16) | (2 << 8) | 2);
    }

    #[test]
    fn parsed_selector_reuse() {
        let sel = Selector::parse("meta.function - comment");
        assert!(sel.score(S) > 0);
        assert_eq!(sel.score("source.rust comment.line "), 0);
        assert!(sel.score_stack(&["source.rust", "meta.function.rust"]) > 0);
    }
}
