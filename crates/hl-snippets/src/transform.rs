//! Regex transformations: `${1/regex/format/flags}`.
//!
//! The regex engine is `fancy-regex` (Perl-style syntax with look-around and
//! back-references). Flags: `g` replaces every match (default: first match
//! only), `i` ignores case, `m` makes `^`/`$` match at line breaks, `s` lets
//! `.` match a line break, `x` enables extended (verbose) syntax.
//!
//! # Format strings
//!
//! The format follows Boost's "perl" format syntax, which is what Sublime
//! documents:
//!
//! - `$n` / `${n}` insert capture group `n` (`$0` / `$&` the whole match;
//!   unmatched groups insert nothing)
//! - `(?n:then:else)` inserts `then` if group `n` took part in the match,
//!   `else` otherwise (`:else` may be omitted; conditionals nest)
//! - `\u` / `\l` change the case of the next character, `\U` / `\L` of all
//!   following text until `\E`
//! - `\n`, `\t` insert a line break / tab; `\x` for any other `x` inserts `x`
//!   (so `\$`, `\(`, `\)`, `\:`, `\\` and `\/` give those characters)
//!
//! A string without any match is returned unchanged.

use fancy_regex::Regex;

/// A compiled regex plus format, applied to a field's text for mirrors and
/// variables.
#[derive(Clone, Debug)]
pub struct Transform {
    regex: Regex,
    global: bool,
    format: Vec<Fmt>,
}

#[derive(Clone, Debug)]
enum Fmt {
    Text(String),
    Group(usize),
    Cond {
        group: usize,
        then: Vec<Fmt>,
        otherwise: Vec<Fmt>,
    },
    Case(CaseOp),
}

#[derive(Clone, Copy, Debug)]
enum CaseOp {
    UpperNext,
    LowerNext,
    UpperAll,
    LowerAll,
    End,
}

impl Transform {
    /// Compile `pattern` with the `flags` letters and parse `format`.
    pub fn new(pattern: &str, format: &str, flags: &str) -> Result<Transform, String> {
        let mut prefix = String::new();
        let mut global = false;
        for f in flags.chars() {
            match f {
                'g' => global = true,
                'i' | 'm' | 's' | 'x' => {
                    if !prefix.contains(f) {
                        prefix.push(f);
                    }
                }
                other => return Err(format!("unknown transform flag {other:?}")),
            }
        }
        let full = if prefix.is_empty() {
            pattern.to_string()
        } else {
            format!("(?{prefix}){pattern}")
        };
        let regex = Regex::new(&full).map_err(|e| format!("bad regex {pattern:?}: {e}"))?;
        let chars: Vec<char> = format.chars().collect();
        let mut i = 0;
        let format = parse_format(&chars, &mut i, false);
        Ok(Transform {
            regex,
            global,
            format,
        })
    }

    /// Apply the transformation to `input`.
    pub fn apply(&self, input: &str) -> String {
        let mut out = String::new();
        let mut last = 0;
        for caps in self.regex.captures_iter(input) {
            let Ok(caps) = caps else { break };
            let Some(m) = caps.get(0) else { continue };
            out.push_str(&input[last..m.start()]);
            let mut case = CaseState::default();
            expand(&self.format, &caps, &mut case, &mut out);
            last = m.end();
            if !self.global {
                break;
            }
        }
        out.push_str(&input[last..]);
        out
    }
}

#[derive(Default)]
struct CaseState {
    next: Option<bool>,
    all: Option<bool>,
}

impl CaseState {
    fn push(&mut self, out: &mut String, text: &str) {
        for c in text.chars() {
            let upper = self.next.take().or(self.all);
            match upper {
                Some(true) => out.extend(c.to_uppercase()),
                Some(false) => out.extend(c.to_lowercase()),
                None => out.push(c),
            }
        }
    }
}

fn expand(fmt: &[Fmt], caps: &fancy_regex::Captures<'_>, case: &mut CaseState, out: &mut String) {
    for f in fmt {
        match f {
            Fmt::Text(t) => case.push(out, t),
            Fmt::Group(n) => {
                if let Some(m) = caps.get(*n) {
                    case.push(out, m.as_str());
                }
            }
            Fmt::Cond {
                group,
                then,
                otherwise,
            } => {
                let branch = if caps.get(*group).is_some() {
                    then
                } else {
                    otherwise
                };
                expand(branch, caps, case, out);
            }
            Fmt::Case(op) => match op {
                CaseOp::UpperNext => case.next = Some(true),
                CaseOp::LowerNext => case.next = Some(false),
                CaseOp::UpperAll => case.all = Some(true),
                CaseOp::LowerAll => case.all = Some(false),
                CaseOp::End => {
                    case.all = None;
                    case.next = None;
                }
            },
        }
    }
}

fn push_text(out: &mut Vec<Fmt>, c: char) {
    if let Some(Fmt::Text(t)) = out.last_mut() {
        t.push(c);
    } else {
        out.push(Fmt::Text(c.to_string()));
    }
}

/// Parse until the end, or (when `in_cond`) until an unescaped `:` or `)`,
/// which is left unconsumed.
fn parse_format(c: &[char], i: &mut usize, in_cond: bool) -> Vec<Fmt> {
    let mut out = Vec::new();
    while *i < c.len() {
        match c[*i] {
            ':' | ')' if in_cond => break,
            '\\' if *i + 1 < c.len() => {
                let n = c[*i + 1];
                *i += 2;
                match n {
                    'u' => out.push(Fmt::Case(CaseOp::UpperNext)),
                    'l' => out.push(Fmt::Case(CaseOp::LowerNext)),
                    'U' => out.push(Fmt::Case(CaseOp::UpperAll)),
                    'L' => out.push(Fmt::Case(CaseOp::LowerAll)),
                    'E' => out.push(Fmt::Case(CaseOp::End)),
                    'n' => push_text(&mut out, '\n'),
                    't' => push_text(&mut out, '\t'),
                    other => push_text(&mut out, other),
                }
            }
            '$' => {
                let j = *i + 1;
                if c.get(j) == Some(&'&') {
                    out.push(Fmt::Group(0));
                    *i = j + 1;
                } else if c.get(j) == Some(&'{')
                    && let Some((n, end)) = read_number(c, j + 1)
                    && c.get(end) == Some(&'}')
                {
                    out.push(Fmt::Group(n));
                    *i = end + 1;
                } else if let Some((n, end)) = read_number(c, j) {
                    out.push(Fmt::Group(n));
                    *i = end;
                } else {
                    push_text(&mut out, '$');
                    *i += 1;
                }
            }
            '(' if c.get(*i + 1) == Some(&'?')
                && let Some((n, end)) = read_number(c, *i + 2)
                && c.get(end) == Some(&':') =>
            {
                *i = end + 1;
                let then = parse_format(c, i, true);
                let mut otherwise = Vec::new();
                if c.get(*i) == Some(&':') {
                    *i += 1;
                    otherwise = parse_format(c, i, true);
                }
                if c.get(*i) == Some(&')') {
                    *i += 1;
                }
                out.push(Fmt::Cond {
                    group: n,
                    then,
                    otherwise,
                });
            }
            ch => {
                push_text(&mut out, ch);
                *i += 1;
            }
        }
    }
    out
}

fn read_number(c: &[char], start: usize) -> Option<(usize, usize)> {
    let mut j = start;
    let mut n = 0usize;
    while let Some(d) = c.get(j).and_then(|ch| ch.to_digit(10)) {
        n = n.saturating_mul(10).saturating_add(d as usize);
        j += 1;
    }
    (j > start).then_some((n, j))
}

#[cfg(test)]
mod tests {
    use super::Transform;

    fn t(p: &str, f: &str, fl: &str, input: &str) -> String {
        Transform::new(p, f, fl).unwrap().apply(input)
    }

    #[test]
    fn basic_and_global() {
        assert_eq!(t("o", "0", "", "foo"), "f0o");
        assert_eq!(t("o", "0", "g", "foo"), "f00");
        assert_eq!(t("x", "y", "g", "foo"), "foo");
        assert_eq!(t("(\\w+) (\\w+)", "$2 ${1}!", "", "ab cd"), "cd ab!");
        assert_eq!(t("a", "b", "gi", "AaA"), "bbb");
    }

    #[test]
    fn conditionals() {
        assert_eq!(t("(a)|b", "(?1:A:B)", "g", "abab"), "ABAB");
        assert_eq!(t("(a)?b", "(?1:yes)", "", "b"), "");
        assert_eq!(t("(-)?x", "(?1:neg:(?2:q:pos))", "", "x"), "pos");
    }

    #[test]
    fn case_ops() {
        assert_eq!(t("(\\w)(\\w*)", "\\u$1$2", "g", "foo bar"), "Foo Bar");
        assert_eq!(t("(.*)", "\\U$1\\E!", "", "abc"), "ABC!");
        assert_eq!(t("(.*)", "\\L$1", "", "ABC"), "abc");
    }

    #[test]
    fn escapes_in_format() {
        assert_eq!(t("a", "\\$\\n\\t\\\\", "", "a"), "$\n\t\\");
        assert!(Transform::new("(", "", "").is_err());
        assert!(Transform::new("a", "", "z").is_err());
    }
}
