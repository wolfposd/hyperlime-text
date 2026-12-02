//! Parser and checker for Sublime Text *syntax test files*.
//!
//! A syntax test file is an ordinary source file whose comments assert the
//! scope of the source line above them:
//!
//! ```text
//! // SYNTAX TEST "Packages/Rust/Rust.sublime-syntax"
//! let answer = 42;
//! //  ^^^^^^ storage.type.rust
//! //         ^^ keyword.operator
//! ```
//!
//! * The first line is the header (see [`parse_header`]).
//! * An assertion line starts with the comment token, then either carets
//!   (`^`) that mark columns of the most recent non-assertion line above,
//!   or `<-` that marks the column of the comment token itself. Both are
//!   followed by a scope selector.
//! * `@` lines are symbol assertions. They are recognised but not checked.
//!
//! This module is pure: it does no I/O and runs no syntax engine. The caller
//! supplies the scope at each position to [`check`].

use std::ops::Range;

use crate::selector::matches_selector;

/// Text that introduces a syntax test header, after the comment token.
const HEADER_MARKER: &str = "SYNTAX TEST";

/// The parsed first line of a syntax test file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Header {
    /// The comment token: the text before `SYNTAX TEST`, trimmed (for example
    /// `//`, `#`, `<!--`).
    pub comment_start: String,
    /// The text after the closing quote of the syntax path, trimmed (for
    /// example `-->`). Empty when the header has no comment end.
    pub comment_end: String,
    /// The quoted `.sublime-syntax` path, for example
    /// `Packages/Rust/Rust.sublime-syntax`.
    pub syntax_path: String,
    /// Bare option words between `SYNTAX TEST` and the quoted path, for
    /// example `partial-symbols` or `reindent`.
    pub options: Vec<String>,
}

/// Parses the header line of a syntax test file.
///
/// Returns `None` when the line does not contain `SYNTAX TEST` with a quoted
/// path after it, or when there is no comment token before it.
pub fn parse_header(first_line: &str) -> Option<Header> {
    let line = first_line.trim_end_matches('\r');
    let at = line.find(HEADER_MARKER)?;
    let comment_start = line[..at].trim();
    if comment_start.is_empty() {
        return None;
    }
    let after = &line[at + HEADER_MARKER.len()..];
    let open = after.find('"')?;
    let options = after[..open]
        .split_whitespace()
        .map(str::to_owned)
        .collect();
    let quoted = &after[open + 1..];
    let close = quoted.find('"')?;
    Some(Header {
        comment_start: comment_start.to_owned(),
        comment_end: quoted[close + 1..].trim().to_owned(),
        syntax_path: quoted[..close].to_owned(),
        options,
    })
}

/// The kind of an assertion line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssertionKind {
    /// A scope assertion: `^` carets or `<-`. Checked by [`check`].
    Scope,
    /// A symbol assertion starting with `@`. Parsed but not checked.
    Symbol,
}

/// One assertion, attached to the source line it tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Assertion {
    /// The 0-based line index of the assertion line.
    pub line: usize,
    /// The 0-based line index of the most recent non-assertion line above
    /// the assertion, which is the line being tested.
    pub tested_line: usize,
    /// The character columns asserted on `tested_line`. Columns may equal the
    /// tested line's length, which denotes the position after its last
    /// character (the newline).
    pub columns: Range<usize>,
    /// The scope selector, with the comment end removed and trimmed.
    pub selector: String,
    /// Whether this is a scope or a symbol assertion.
    pub kind: AssertionKind,
}

/// A scope assertion that did not match at one column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    /// The 0-based line index of the assertion line.
    pub assertion_line: usize,
    /// The 0-based line index of the tested line.
    pub tested_line: usize,
    /// The character column that failed.
    pub column: usize,
    /// The selector that was expected to match.
    pub selector: String,
    /// The scope string actually found at that position.
    pub actual: String,
}

/// Returns `true` if `line` is an assertion line (scope or symbol) for
/// `header`.
pub fn is_assertion_line(line: &str, header: &Header) -> bool {
    classify(line, header).is_some()
}

/// Parses every assertion in `text`.
///
/// Lines are split on `\n` and a trailing `\r` is stripped. Assertion lines
/// with no preceding non-assertion line are dropped, because they test
/// nothing.
pub fn parse_assertions(text: &str, header: &Header) -> Vec<Assertion> {
    let mut out = Vec::new();
    let mut last_tested = None;
    for (index, raw) in text.split('\n').enumerate() {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        match classify(line, header) {
            Some(marker) => {
                if let Some(tested_line) = last_tested {
                    out.push(Assertion {
                        line: index,
                        tested_line,
                        columns: marker.columns,
                        selector: marker.selector,
                        kind: marker.kind,
                    });
                }
            }
            None => last_tested = Some(index),
        }
    }
    out
}

/// Checks scope assertions against the scopes of the source.
///
/// `scope_at(line, column)` returns the space-separated scope string at that
/// 0-based line and character column. Each asserted column that does not
/// match its selector produces one [`Failure`]. [`AssertionKind::Symbol`]
/// assertions are skipped and `scope_at` is not called for them.
pub fn check(
    assertions: &[Assertion],
    mut scope_at: impl FnMut(usize, usize) -> String,
) -> Vec<Failure> {
    let mut failures = Vec::new();
    for assertion in assertions {
        if assertion.kind != AssertionKind::Scope {
            continue;
        }
        for column in assertion.columns.clone() {
            let actual = scope_at(assertion.tested_line, column);
            if !matches_selector(&actual, &assertion.selector) {
                failures.push(Failure {
                    assertion_line: assertion.line,
                    tested_line: assertion.tested_line,
                    column,
                    selector: assertion.selector.clone(),
                    actual,
                });
            }
        }
    }
    failures
}

/// The result of running one syntax test file with [`run`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    /// The header's syntax path.
    pub syntax_path: String,
    /// Number of asserted columns that were checked.
    pub checked: usize,
    /// The failing columns.
    pub failures: Vec<Failure>,
}

/// Runs the syntax test file `text` against `syntaxes`: finds the syntax
/// named in the header by its packages path, parses the whole file and
/// checks every scope assertion. Errors are a missing header or syntax.
pub fn run(syntaxes: &crate::Syntaxes, text: &str) -> Result<Outcome, String> {
    let first = text.lines().next().unwrap_or("");
    let header = parse_header(first).ok_or("no SYNTAX TEST header")?;
    let id = syntaxes
        .by_path(&header.syntax_path)
        .ok_or_else(|| format!("syntax not found: {}", header.syntax_path))?;
    let assertions = parse_assertions(text, &header);
    let lines = crate::highlighter::scope_stacks_for_text(syntaxes, id, text);
    let checked = assertions
        .iter()
        .filter(|a| a.kind == AssertionKind::Scope)
        .map(|a| a.columns.len())
        .sum();
    let failures = check(&assertions, |mut line, mut col| {
        // Columns count through the text: past the end of a line they
        // continue on the next one.
        while let Some(l) = lines.get(line) {
            let len = l.char_len();
            if col < len || line + 1 == lines.len() {
                return l.scope_at_char(col);
            }
            col -= len;
            line += 1;
        }
        String::new()
    });
    Ok(Outcome {
        syntax_path: header.syntax_path,
        checked,
        failures,
    })
}

/// The parts of an assertion line found by [`classify`].
struct Marker {
    kind: AssertionKind,
    columns: Range<usize>,
    selector: String,
}

/// Classifies `line` as an assertion line, or returns `None` for a source line.
fn classify(line: &str, header: &Header) -> Option<Marker> {
    if header.comment_start.is_empty() {
        return None;
    }
    let indented = line.trim_start();
    let after_start = indented.strip_prefix(header.comment_start.as_str())?;
    let body = after_start.trim_start();
    let body_col = char_col(line, body);

    if let Some(rest) = body.strip_prefix("<-") {
        let token_col = char_col(line, indented);
        return Some(Marker {
            kind: AssertionKind::Scope,
            columns: token_col..token_col + 1,
            selector: clean_selector(rest, &header.comment_end),
        });
    }

    let (kind, marker) = match body.chars().next()? {
        '^' => (AssertionKind::Scope, '^'),
        '@' => (AssertionKind::Symbol, '@'),
        _ => return None,
    };
    // `^` and `@` are ASCII, so the run length in chars is also its byte length.
    let run = body.chars().take_while(|&c| c == marker).count();
    Some(Marker {
        kind,
        columns: body_col..body_col + run,
        selector: clean_selector(&body[run..], &header.comment_end),
    })
}

/// The character column at which `suffix` starts within `line`.
///
/// `suffix` must be a suffix of `line`.
fn char_col(line: &str, suffix: &str) -> usize {
    line.chars().count() - suffix.chars().count()
}

/// Cuts `rest` at the comment end (anything after it, such as a line
/// continuation, is not part of the selector), and trims.
fn clean_selector(rest: &str, comment_end: &str) -> String {
    let text = match rest.find(comment_end) {
        Some(at) if !comment_end.is_empty() => &rest[..at],
        _ => rest,
    };
    text.trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    const RUST: &str = "// SYNTAX TEST \"Packages/Rust/Rust.sublime-syntax\"";

    fn header(line: &str) -> Header {
        parse_header(line).expect("valid header")
    }

    #[test]
    fn parses_plain_header() {
        let h = header(RUST);
        assert_eq!(h.comment_start, "//");
        assert_eq!(h.comment_end, "");
        assert_eq!(h.syntax_path, "Packages/Rust/Rust.sublime-syntax");
        assert!(h.options.is_empty());
    }

    #[test]
    fn parses_header_with_options() {
        let h =
            header("# SYNTAX TEST reindent-unchanged \"Packages/Python/Python.sublime-syntax\"");
        assert_eq!(h.comment_start, "#");
        assert_eq!(h.options, vec!["reindent-unchanged"]);
        assert_eq!(h.syntax_path, "Packages/Python/Python.sublime-syntax");
    }

    #[test]
    fn parses_header_with_comment_end() {
        let h = header("<!-- SYNTAX TEST \"Packages/HTML/HTML.sublime-syntax\" -->");
        assert_eq!(h.comment_start, "<!--");
        assert_eq!(h.comment_end, "-->");
        assert_eq!(h.syntax_path, "Packages/HTML/HTML.sublime-syntax");
    }

    #[test]
    fn rejects_non_header() {
        assert_eq!(parse_header("fn main() {}"), None);
        assert_eq!(parse_header("// hello"), None);
        assert_eq!(parse_header("// SYNTAX TEST no-path"), None);
    }

    #[test]
    fn carets_with_leading_indentation() {
        let h = header(RUST);
        let text = format!("{RUST}\n    let x = 1;\n    //   ^^^ storage.type\n");
        let a = parse_assertions(&text, &h);
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].line, 2);
        assert_eq!(a[0].tested_line, 1);
        assert_eq!(a[0].columns, 9..12);
        assert_eq!(a[0].selector, "storage.type");
        assert_eq!(a[0].kind, AssertionKind::Scope);
    }

    #[test]
    fn multiple_carets_form_one_run() {
        let h = header(RUST);
        let text = format!("{RUST}\nlet answer = 42;\n// ^^^^^^ variable\n");
        let a = parse_assertions(&text, &h);
        assert_eq!(a[0].columns, 3..9);
        assert_eq!(a[0].selector, "variable");
    }

    #[test]
    fn less_than_dash_asserts_comment_column() {
        let h = header(RUST);
        let text = format!("{RUST}\nfn f() {{}}\n  // <- source.rust\n");
        let a = parse_assertions(&text, &h);
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].columns, 2..3);
        assert_eq!(a[0].selector, "source.rust");
        assert_eq!(a[0].tested_line, 1);
    }

    #[test]
    fn several_assertions_share_one_tested_line() {
        let h = header(RUST);
        let text = format!("{RUST}\nlet x = 1;\n// ^^^ storage.type\n//     ^ keyword.operator\n");
        let a = parse_assertions(&text, &h);
        assert_eq!(a.len(), 2);
        assert!(a.iter().all(|x| x.tested_line == 1));
        assert_eq!(a[0].selector, "storage.type");
        assert_eq!(a[1].selector, "keyword.operator");
    }

    #[test]
    fn assertion_after_assertion_targets_earlier_tested_line() {
        let h = header(RUST);
        let text = format!("{RUST}\nlet x = 1;\n// ^ a\n// ^ b\n");
        let a = parse_assertions(&text, &h);
        assert_eq!(a.len(), 2);
        assert_eq!(a[1].line, 3);
        assert_eq!(a[1].tested_line, 1);
    }

    #[test]
    fn comment_end_is_stripped_from_selector() {
        let h = header("<!-- SYNTAX TEST \"Packages/HTML/HTML.sublime-syntax\" -->");
        let text = "<!-- SYNTAX TEST \"Packages/HTML/HTML.sublime-syntax\" -->\n<div>\n<!-- ^^^ tag.html -->\n";
        let a = parse_assertions(text, &h);
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].columns, 5..8);
        assert_eq!(a[0].selector, "tag.html");
    }

    #[test]
    fn columns_count_chars_not_bytes() {
        let h = header(RUST);
        // "é" is two bytes but one char: the `=` is at char column 3 and
        // the `x` at char column 4.
        let text = format!("{RUST}\n\u{e9}\u{e9}\u{e9}=x\n//  ^ variable\n");
        let a = parse_assertions(&text, &h);
        assert_eq!(a[0].columns, 4..5);
    }

    #[test]
    fn symbol_assertions_are_not_checked() {
        let h = header("# SYNTAX TEST \"Packages/Python/Python.sublime-syntax\"");
        let text = "# SYNTAX TEST \"Packages/Python/Python.sublime-syntax\"\ndef foo():\n# @@@ definition\n";
        let a = parse_assertions(text, &h);
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].kind, AssertionKind::Symbol);
        assert_eq!(a[0].tested_line, 1);
        assert_eq!(a[0].selector, "definition");
        // scope_at must never be called for a symbol assertion.
        let failures = check(&a, |_, _| panic!("symbol assertion was checked"));
        assert!(failures.is_empty());
        assert!(is_assertion_line("# @@@ definition", &h));
    }

    #[test]
    fn normal_comment_line_is_a_tested_line() {
        let h = header(RUST);
        let text = format!("{RUST}\n// hello\n//    ^^^^^ comment\n");
        let a = parse_assertions(&text, &h);
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].tested_line, 1);
        assert_eq!(a[0].columns, 6..11);
        assert!(!is_assertion_line("// hello", &h));
    }

    #[test]
    fn check_reports_failing_columns_only() {
        let h = header(RUST);
        let text = format!("{RUST}\nfoo bar baz\n// ^^^ source.a\n");
        let a = parse_assertions(&text, &h);
        let failures = check(&a, |line, col| {
            assert_eq!(line, 1);
            if col == 4 {
                "string.quoted".to_owned()
            } else {
                "source.a".to_owned()
            }
        });
        assert_eq!(
            failures,
            vec![Failure {
                assertion_line: 2,
                tested_line: 1,
                column: 4,
                selector: "source.a".to_owned(),
                actual: "string.quoted".to_owned(),
            }]
        );
    }

    #[test]
    fn check_passes_when_all_columns_match() {
        let h = header(RUST);
        let text = format!("{RUST}\nfoo\n// ^^ source.a\n");
        let a = parse_assertions(&text, &h);
        assert!(check(&a, |_, _| "source.a meta".to_owned()).is_empty());
    }

    #[test]
    fn assertion_without_tested_line_is_dropped() {
        let h = header(RUST);
        assert!(parse_assertions("// ^ source\n", &h).is_empty());
    }

    #[test]
    fn crlf_line_endings_are_stripped() {
        let h = header(RUST);
        let text = format!("{RUST}\r\nlet x\r\n// ^ source\r\n");
        let a = parse_assertions(&text, &h);
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].selector, "source");
    }
}
