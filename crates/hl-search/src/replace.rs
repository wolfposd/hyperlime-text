//! Replacement templates.
//!
//! In **literal** mode the replacement text is inserted verbatim.
//!
//! In **regex** mode the following are recognised (Boost/Perl format
//! conventions, as Sublime accepts them):
//!
//! | Syntax | Meaning |
//! |---|---|
//! | `$1`, `${1}`, `\1` | capture group (`$` takes up to two digits if that many groups exist; `\` takes one digit) |
//! | `$0`, `$&`, `\0` | the whole match |
//! | `${name}` | named group (`(?P<name>..)` / `(?<name>..)`) |
//! | `$$` | a literal `$` |
//! | `\n`, `\t`, `\r` | newline, tab, carriage return |
//! | `\\`, `\$` and any other `\c` | the char `c` itself |
//! | `\u`, `\l` | upper/lower-case the next character only |
//! | `\U`, `\L` | upper/lower-case everything up to `\E` or the end |
//! | `\E` | end `\U`/`\L` |
//!
//! `\u` combines with `\L` as in Perl (`\u\L$1` capitalises). A group that
//! did not participate expands to nothing.
//!
//! With [`FindOptions::preserve_case`](crate::FindOptions::preserve_case) the
//! expanded text is adapted to the matched text: ALL-CAPS (two or more cased
//! letters) upper-cases it, all-lowercase lower-cases it, and "Title"
//! (first letter upper, rest lower) capitalises its first letter. Anything
//! else is left alone.

use crate::pattern::Caps;
use hl_text::Region;

/// One replacement: the region to replace and the new text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edit {
    /// Region of the buffer to replace (never reversed).
    pub region: Region,
    /// Replacement text.
    pub text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CaseOp {
    NextUpper,
    NextLower,
    Upper,
    Lower,
    End,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Piece {
    Lit(String),
    Group(usize),
    Case(CaseOp),
}

/// A parsed replacement string.
#[derive(Clone, Debug)]
pub struct Replacement {
    pieces: Vec<Piece>,
}

impl Replacement {
    /// A verbatim replacement.
    pub fn literal(s: &str) -> Self {
        Replacement {
            pieces: vec![Piece::Lit(s.to_string())],
        }
    }

    /// Parse a regex-mode replacement. `group_count` and `group_index` come
    /// from the [`Pattern`](crate::Pattern); unknown names expand to nothing.
    pub fn parse(s: &str, group_count: usize, group_index: impl Fn(&str) -> Option<usize>) -> Self {
        let cs: Vec<char> = s.chars().collect();
        let mut pieces = Vec::new();
        let mut lit = String::new();
        let mut i = 0;
        macro_rules! flush {
            () => {
                if !lit.is_empty() {
                    pieces.push(Piece::Lit(std::mem::take(&mut lit)));
                }
            };
        }
        while i < cs.len() {
            let c = cs[i];
            i += 1;
            match c {
                '\\' => {
                    let Some(&n) = cs.get(i) else {
                        lit.push('\\');
                        break;
                    };
                    i += 1;
                    match n {
                        '0'..='9' => {
                            flush!();
                            pieces.push(Piece::Group(n as usize - '0' as usize));
                        }
                        'n' => lit.push('\n'),
                        't' => lit.push('\t'),
                        'r' => lit.push('\r'),
                        'u' | 'l' | 'U' | 'L' | 'E' => {
                            flush!();
                            pieces.push(Piece::Case(match n {
                                'u' => CaseOp::NextUpper,
                                'l' => CaseOp::NextLower,
                                'U' => CaseOp::Upper,
                                'L' => CaseOp::Lower,
                                _ => CaseOp::End,
                            }));
                        }
                        other => lit.push(other),
                    }
                }
                '$' => match cs.get(i).copied() {
                    Some('$') => {
                        lit.push('$');
                        i += 1;
                    }
                    Some('&') => {
                        flush!();
                        pieces.push(Piece::Group(0));
                        i += 1;
                    }
                    Some('{') => {
                        if let Some(rel) = cs[i + 1..].iter().position(|&c| c == '}') {
                            let name: String = cs[i + 1..i + 1 + rel].iter().collect();
                            i += rel + 2;
                            flush!();
                            let idx = name.parse().ok().or_else(|| group_index(&name));
                            // Unknown groups map past the end: expands to nothing.
                            pieces.push(Piece::Group(idx.unwrap_or(usize::MAX)));
                        } else {
                            lit.push('$');
                        }
                    }
                    Some(d) if d.is_ascii_digit() => {
                        let mut n = d as usize - '0' as usize;
                        i += 1;
                        if let Some(d2) = cs.get(i).and_then(|c| c.to_digit(10)) {
                            let two = n * 10 + d2 as usize;
                            if two <= group_count {
                                n = two;
                                i += 1;
                            }
                        }
                        flush!();
                        pieces.push(Piece::Group(n));
                    }
                    _ => lit.push('$'),
                },
                c => lit.push(c),
            }
        }
        flush!();
        Replacement { pieces }
    }

    /// True if expansion needs capture groups or case state, i.e. is not a
    /// plain constant.
    pub(crate) fn uses_captures(&self) -> bool {
        self.pieces.iter().any(|p| !matches!(p, Piece::Lit(_)))
    }

    /// Expand against `text` (the searched text) and `caps` (byte spans).
    pub(crate) fn expand(&self, text: &str, caps: Option<&Caps>, out: &mut String) {
        let mut st = CaseState::default();
        for p in &self.pieces {
            match p {
                Piece::Lit(s) => st.push(out, s),
                Piece::Group(i) => {
                    if let Some(Some((a, b))) = caps.and_then(|c| c.get(*i)) {
                        st.push(out, &text[*a..*b]);
                    }
                }
                Piece::Case(op) => match op {
                    CaseOp::NextUpper => st.once = Some(true),
                    CaseOp::NextLower => st.once = Some(false),
                    CaseOp::Upper => st.run = Some(true),
                    CaseOp::Lower => st.run = Some(false),
                    CaseOp::End => {
                        st.run = None;
                        st.once = None;
                    }
                },
            }
        }
    }
}

#[derive(Default)]
struct CaseState {
    run: Option<bool>,
    once: Option<bool>,
}

impl CaseState {
    fn push(&mut self, out: &mut String, s: &str) {
        for c in s.chars() {
            match self.once.take().or(self.run) {
                Some(true) => out.extend(c.to_uppercase()),
                Some(false) => out.extend(c.to_lowercase()),
                None => out.push(c),
            }
        }
    }
}

/// Adapt `replacement` to the capitalisation of `matched` (see module docs).
pub fn preserve_case(matched: &str, replacement: &str) -> String {
    let cased: Vec<char> = matched
        .chars()
        .filter(|c| c.is_uppercase() || c.is_lowercase())
        .collect();
    let Some(&first) = cased.first() else {
        return replacement.to_string();
    };
    let uppers = cased.iter().filter(|c| c.is_uppercase()).count();
    if uppers == cased.len() && cased.len() >= 2 {
        replacement.to_uppercase()
    } else if uppers == 0 {
        replacement.to_lowercase()
    } else if first.is_uppercase() && uppers == 1 {
        let mut it = replacement.chars();
        match it.next() {
            Some(c) => c.to_uppercase().chain(it).collect(),
            None => String::new(),
        }
    } else {
        replacement.to_string()
    }
}
