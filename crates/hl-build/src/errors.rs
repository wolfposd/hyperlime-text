//! Parsing build output into navigable errors.
//!
//! [`parse_errors`] applies Sublime's result-regex rules to output lines:
//!
//! * Each line is tried against `file_regex`. When it matches and yields a
//!   file, an error entry starts. Capture groups are read by name
//!   (`file`/`line`/`column`/`message`, `col` also accepted for the column) and
//!   fall back to the positional groups 1–4.
//! * If the match has a line number, the entry is complete immediately; its
//!   message is the `message` group, or the text after the match, or the whole
//!   line.
//! * If the match has only a file (a "file-only match"), the following lines
//!   are tried against `line_regex` (groups `line`/`column`/`message`,
//!   positional 1–3); the first line that matches completes the entry. Lines
//!   that match neither regex are plain output. A pending entry is flushed
//!   unchanged at the next file match or at the end.
//!
//! Relative file paths are resolved against `working_dir` when given.
//! [`ErrorCursor`] walks the resulting list with wrap-around, Sublime's
//! next/previous-error style.

use crate::{Error, Result};
use regex::{Captures, Regex};
use std::path::{Path, PathBuf};

/// One parsed error location.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuildError {
    /// The file the error refers to; relative paths are resolved against the
    /// working directory passed to [`parse_errors`].
    pub file: PathBuf,
    /// 1-based line number, when the regexes captured one.
    pub line: Option<usize>,
    /// 1-based column, when the regexes captured one.
    pub column: Option<usize>,
    /// The message text (the `message` group, the text after the match, or
    /// the whole line).
    pub message: String,
}

/// Parses `output_lines` with `file_regex` (required) and `line_regex`
/// (optional) into a list of errors. `working_dir` resolves relative file
/// paths. Returns an error when either regex fails to compile.
pub fn parse_errors(
    output_lines: &[String],
    file_regex: &str,
    line_regex: Option<&str>,
    working_dir: Option<&Path>,
) -> Result<Vec<BuildError>> {
    Ok(
        parse_errors_with_lines(output_lines, file_regex, line_regex, working_dir)?
            .into_iter()
            .map(|(_, e)| e)
            .collect(),
    )
}

/// Like [`parse_errors`], but pairs every error with the 0-based index of the
/// output line its `file_regex` matched, so a UI can make that line clickable.
pub fn parse_errors_with_lines(
    output_lines: &[String],
    file_regex: &str,
    line_regex: Option<&str>,
    working_dir: Option<&Path>,
) -> Result<Vec<(usize, BuildError)>> {
    let file_re = Regex::new(file_regex).map_err(Error::Regex)?;
    let line_re = match line_regex {
        Some(pattern) => Some(Regex::new(pattern).map_err(Error::Regex)?),
        None => None,
    };

    let mut errors: Vec<(usize, BuildError)> = Vec::new();
    let mut pending: Option<(usize, BuildError)> = None;
    for (index, raw) in output_lines.iter().enumerate() {
        let line = raw.as_str();
        if let Some(caps) = file_re.captures(line) {
            if let Some(file) = group(&caps, &["file"], 1) {
                if let Some(p) = pending.take() {
                    errors.push(p);
                }
                let err = BuildError {
                    file: resolve_path(file, working_dir),
                    line: group(&caps, &["line"], 2).and_then(parse_num),
                    column: group(&caps, &["column", "col"], 3).and_then(parse_num),
                    message: group(&caps, &["message"], 4)
                        .map(str::to_owned)
                        .or_else(|| remainder(line, &caps))
                        .unwrap_or_else(|| line.trim().to_owned()),
                };
                if err.line.is_some() {
                    errors.push((index, err));
                } else {
                    pending = Some((index, err));
                }
                continue;
            }
        }
        if let Some((_, p)) = pending.as_mut() {
            if let Some(line_re) = &line_re {
                if let Some(caps) = line_re.captures(line) {
                    p.line = group(&caps, &["line"], 1).and_then(parse_num).or(p.line);
                    p.column = group(&caps, &["column", "col"], 2)
                        .and_then(parse_num)
                        .or(p.column);
                    if let Some(m) = group(&caps, &["message"], 3) {
                        p.message = m.to_owned();
                    } else if let Some(r) = remainder(line, &caps) {
                        p.message = r;
                    }
                    errors.push(pending.take().expect("pending was just borrowed"));
                }
            }
        }
    }
    if let Some(p) = pending.take() {
        errors.push(p);
    }
    Ok(errors)
}

/// Reads a capture group by any of its names, falling back to the positional
/// group.
fn group<'c>(caps: &'c Captures, names: &[&str], positional: usize) -> Option<&'c str> {
    names
        .iter()
        .find_map(|n| caps.name(n))
        .or_else(|| caps.get(positional))
        .map(|m| m.as_str())
}

/// Parses a 1-based line/column number.
fn parse_num(s: &str) -> Option<usize> {
    s.trim().parse().ok()
}

/// The text on `line` after the whole regex match, when non-empty.
fn remainder(line: &str, caps: &Captures) -> Option<String> {
    let end = caps.get(0).map(|m| m.end())?;
    let rest = line[end..].trim();
    if rest.is_empty() {
        None
    } else {
        Some(rest.to_owned())
    }
}

/// Resolves a captured file path against the working directory.
fn resolve_path(file: &str, working_dir: Option<&Path>) -> PathBuf {
    let path = Path::new(file);
    if path.is_absolute() {
        path.to_path_buf()
    } else if let Some(dir) = working_dir {
        dir.join(path)
    } else {
        path.to_path_buf()
    }
}

/// A wrap-around cursor over a parsed error list, for next/previous error
/// navigation.
#[derive(Clone, Debug)]
pub struct ErrorCursor<'a> {
    errors: &'a [BuildError],
    pos: Option<usize>,
}

impl<'a> ErrorCursor<'a> {
    /// A cursor over `errors`; `current` is `None` until the first
    /// [`ErrorCursor::next_error`] or [`ErrorCursor::prev_error`].
    pub fn new(errors: &'a [BuildError]) -> Self {
        ErrorCursor { errors, pos: None }
    }

    /// The error under the cursor, if any has been reached yet.
    pub fn current(&self) -> Option<&'a BuildError> {
        self.pos
            .filter(|_| !self.errors.is_empty())
            .map(|p| &self.errors[p])
    }

    /// Moves to the next error (wrapping around) and returns it.
    pub fn next_error(&mut self) -> Option<&'a BuildError> {
        if self.errors.is_empty() {
            return None;
        }
        self.pos = Some(match self.pos {
            None => 0,
            Some(p) => (p + 1) % self.errors.len(),
        });
        self.current()
    }

    /// Moves to the previous error (wrapping around) and returns it.
    pub fn prev_error(&mut self) -> Option<&'a BuildError> {
        if self.errors.is_empty() {
            return None;
        }
        self.pos = Some(match self.pos {
            None => self.errors.len() - 1,
            Some(p) => (p + self.errors.len() - 1) % self.errors.len(),
        });
        self.current()
    }

    /// Number of errors under the cursor.
    pub fn len(&self) -> usize {
        self.errors.len()
    }

    /// Whether the error list is empty.
    pub fn is_empty(&self) -> bool {
        self.errors.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(text: &str) -> Vec<String> {
        text.lines().map(str::to_owned).collect()
    }

    #[test]
    fn rustc_style_with_named_groups() {
        // The shape of the Rust build's file_regex.
        let re = r"^\s*-->\s*(?P<file>.+):(?P<line>\d+):(?P<column>\d+)";
        let out = lines(
            "error[E0308]: mismatched types\n  --> src/main.rs:3:14\n   |\n   = note: expected `i32`",
        );
        let errors = parse_errors(&out, re, None, Some(Path::new("/proj"))).unwrap();
        assert_eq!(errors.len(), 1);
        assert_eq!(
            errors[0],
            BuildError {
                file: PathBuf::from("/proj/src/main.rs"),
                line: Some(3),
                column: Some(14),
                message: "--> src/main.rs:3:14".to_owned(),
            }
        );
    }

    #[test]
    fn gcc_style_with_positional_groups() {
        let re = r"^(.+):(\d+):(\d+): (.*)$";
        let out = lines("src/main.c:12:5: error: expected ';' before '}' token");
        let errors = parse_errors(&out, re, None, Some(Path::new("/build"))).unwrap();
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].file, PathBuf::from("/build/src/main.c"));
        assert_eq!(errors[0].line, Some(12));
        assert_eq!(errors[0].column, Some(5));
        assert_eq!(errors[0].message, "error: expected ';' before '}' token");
    }

    #[test]
    fn python_traceback_with_named_message() {
        let re = r#"^[ ]*File "(?P<file>[^"]+)", line (?P<line>\d+)(?:, in (?P<message>.+))?$"#;
        let out = lines(
            "Traceback (most recent call last):\n  File \"/x/main.py\", line 3, in <module>\nNameError: name 'x' is not defined",
        );
        let errors = parse_errors(&out, re, None, None).unwrap();
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].file, PathBuf::from("/x/main.py"));
        assert_eq!(errors[0].line, Some(3));
        assert_eq!(errors[0].column, None);
        assert_eq!(errors[0].message, "<module>");
    }

    #[test]
    fn line_regex_completes_a_file_only_match() {
        let file_re = r"^In file (?P<file>.+)$";
        let line_re = r"^(?P<line>\d+):(?P<column>\d+) (?P<message>.*)$";
        let out = lines("In file foo.c\nsome noise line\n5:3 something bad happened\nafter");
        let errors = parse_errors(&out, file_re, Some(line_re), Some(Path::new("/w"))).unwrap();
        assert_eq!(errors.len(), 1);
        assert_eq!(
            errors[0],
            BuildError {
                file: PathBuf::from("/w/foo.c"),
                line: Some(5),
                column: Some(3),
                message: "something bad happened".to_owned(),
            }
        );
    }

    #[test]
    fn pending_file_only_match_flushes_at_next_match_or_end() {
        let file_re = r"^(?P<file>[a-z]+\.c)$";
        let out = lines("foo.c\nbar.c");
        let errors = parse_errors(&out, file_re, None, None).unwrap();
        assert_eq!(errors.len(), 2);
        assert_eq!(errors[0].file, PathBuf::from("foo.c"));
        assert_eq!(errors[0].line, None);
        assert_eq!(errors[1].file, PathBuf::from("bar.c"));

        // Without a following match the pending entry is still emitted:
        let errors = parse_errors(&lines("foo.c"), file_re, None, None).unwrap();
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].line, None);
    }

    #[test]
    fn relative_paths_resolve_against_working_dir() {
        let re = r"^(.+):(\d+): (.*)$";
        let out = lines("a/b.c:1: boom");
        let with_dir = parse_errors(&out, re, None, Some(Path::new("/work"))).unwrap();
        assert_eq!(with_dir[0].file, PathBuf::from("/work/a/b.c"));
        let without_dir = parse_errors(&out, re, None, None).unwrap();
        assert_eq!(without_dir[0].file, PathBuf::from("a/b.c"));
        // Absolute paths are untouched:
        let out = lines("/abs/x.c:2: boom");
        let errors = parse_errors(&out, re, None, Some(Path::new("/work"))).unwrap();
        assert_eq!(errors[0].file, PathBuf::from("/abs/x.c"));
    }

    #[test]
    fn message_falls_back_to_text_after_match() {
        // No message group: the remainder of the line after the match is used.
        let re = r"^(.+):(\d+):(\d+):";
        let out = lines("main.c:7:2: warning: unused variable");
        let errors = parse_errors(&out, re, None, None).unwrap();
        assert_eq!(errors[0].message, "warning: unused variable");
    }

    #[test]
    fn invalid_regex_is_an_error() {
        assert!(matches!(
            parse_errors(&lines("x"), "([", None, None),
            Err(Error::Regex(_))
        ));
        assert!(matches!(
            parse_errors(&lines("x"), "(.*)", Some("(["), None),
            Err(Error::Regex(_))
        ));
    }

    #[test]
    fn multiple_errors_in_order() {
        let re = r"^(.+):(\d+):(\d+): (.*)$";
        let out = lines("a.c:1:1: first\nb.c:2:2: second\nnoise\nc.c:3:3: third");
        let errors = parse_errors(&out, re, None, None).unwrap();
        let files: Vec<_> = errors.iter().map(|e| e.file.clone()).collect();
        assert_eq!(
            files,
            vec![
                PathBuf::from("a.c"),
                PathBuf::from("b.c"),
                PathBuf::from("c.c")
            ]
        );
        assert_eq!(errors[1].message, "second");
    }

    #[test]
    fn cursor_walks_with_wraparound() {
        let re = r"^(.+):(\d+): (.*)$";
        let errors = parse_errors(&lines("a:1: x\nb:2: y\nc:3: z"), re, None, None).unwrap();
        let mut cur = ErrorCursor::new(&errors);
        assert_eq!(cur.len(), 3);
        assert!(!cur.is_empty());
        assert!(cur.current().is_none());
        assert_eq!(cur.next_error().unwrap().file, PathBuf::from("a"));
        assert_eq!(cur.next_error().unwrap().file, PathBuf::from("b"));
        assert_eq!(cur.current().unwrap().file, PathBuf::from("b"));
        assert_eq!(cur.prev_error().unwrap().file, PathBuf::from("a"));
        assert_eq!(cur.next_error().unwrap().file, PathBuf::from("b"));
        // Wrap forward past the end:
        assert_eq!(cur.next_error().unwrap().file, PathBuf::from("c"));
        assert_eq!(cur.next_error().unwrap().file, PathBuf::from("a"));
        // Wrap backward before the start:
        assert_eq!(cur.prev_error().unwrap().file, PathBuf::from("c"));

        let empty: Vec<BuildError> = Vec::new();
        let mut cur = ErrorCursor::new(&empty);
        assert!(cur.is_empty());
        assert!(cur.next_error().is_none());
        assert!(cur.prev_error().is_none());
        assert!(cur.current().is_none());
    }
}
