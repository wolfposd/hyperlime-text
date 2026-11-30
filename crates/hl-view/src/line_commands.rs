//! Line-oriented and snippet commands added for the default keymap:
//! `delete_line`, `insert_line_after`, `insert_line_before`, `sort_lines`
//! and `insert_snippet`.

use hl_text::{Point, Region};
use serde_json::Value;

use crate::motion;
use crate::{CommandResult, View};

impl View {
    /// `delete_line`: removes every line touched by a selection, including
    /// its line break. On the last line (which has no break of its own) the
    /// break before it goes instead. The caret lands on the line that moved
    /// up, at the same column where possible.
    pub(crate) fn cmd_delete_line(&mut self) {
        let regs = self.regions();
        let lines = self.lines_of(&regs);
        let count = self.buffer.line_count();
        // Merge consecutive lines into blocks first..=last.
        let mut blocks: Vec<(usize, usize)> = Vec::new();
        for l in lines {
            match blocks.last_mut() {
                Some(b) if b.1 + 1 == l => b.1 = l,
                _ => blocks.push((l, l)),
            }
        }
        let cols: Vec<usize> = blocks
            .iter()
            .map(|&(f, l)| {
                regs.iter()
                    .find(|r| (f..=l).contains(&self.buffer.line_of(r.begin())))
                    .map_or(0, |r| {
                        r.begin() - self.buffer.line_region(self.buffer.line_of(r.begin())).a
                    })
            })
            .collect();
        let specs: Vec<(Region, String)> = blocks
            .iter()
            .map(|&(f, l)| {
                let a = self.buffer.line_region(f).a;
                let b = self.buffer.full_line_region(l).b;
                if l + 1 == count && f > 0 {
                    // No trailing break: take the preceding one.
                    (Region::new(a - 1, b), String::new())
                } else {
                    (Region::new(a, b), String::new())
                }
            })
            .collect();
        self.edit("delete_line", specs, |ap, _| {
            ap.starts
                .iter()
                .map(|&s| (Region::point(s), None))
                .collect()
        });
        // `s` is the start of the line that moved up (or the end of the
        // previous line when the last line went): restore the column there.
        let items: Vec<_> = self
            .regions()
            .into_iter()
            .zip(&cols)
            .map(|(r, &col)| {
                let lr = self.buffer.line_region(self.buffer.line_of(r.a));
                (Region::point((lr.a + col).min(lr.b)), None)
            })
            .collect();
        self.set_regions(items);
    }

    /// `insert_line_after` / `insert_line_before`: opens a new line below or
    /// above every selected line (once per line) and puts the caret on it.
    /// The new line copies the indentation when `auto_indent` is on.
    pub(crate) fn cmd_insert_line(&mut self, after: bool) {
        let regs = self.regions();
        let lines = self.lines_of(&regs);
        let indent_on = self.settings.auto_indent;
        let specs: Vec<(Region, String)> = lines
            .iter()
            .map(|&l| {
                let lr = self.buffer.line_region(l);
                let ws = if indent_on {
                    motion::leading_ws(&self.buffer, l)
                } else {
                    String::new()
                };
                if after {
                    (Region::point(lr.b), format!("\n{ws}"))
                } else {
                    (Region::point(lr.a), format!("{ws}\n"))
                }
            })
            .collect();
        self.edit(
            if after {
                "insert_line_after"
            } else {
                "insert_line_before"
            },
            specs,
            |ap, _| {
                (0..ap.starts.len())
                    .map(|i| {
                        let p = if after {
                            ap.starts[i] + ap.lens[i]
                        } else {
                            // Before the line break that was inserted.
                            ap.starts[i] + ap.lens[i] - 1
                        };
                        (Region::point(p), None)
                    })
                    .collect()
            },
        );
    }

    /// `sort_lines {case_sensitive, reverse}`: sorts the lines of each
    /// non-empty selection; with only empty selections the whole buffer is
    /// sorted.
    pub(crate) fn cmd_sort_lines(&mut self, case_sensitive: bool, reverse: bool) {
        let mut regs: Vec<Region> = self
            .regions()
            .into_iter()
            .filter(|r| !r.is_empty())
            .collect();
        if regs.is_empty() {
            regs.push(Region::new(0, self.buffer.len()));
        }
        let specs: Vec<(Region, String)> = regs
            .iter()
            .map(|r| {
                let l1 = self.buffer.line_of(r.begin());
                let mut l2 = self.buffer.line_of(r.end());
                if l2 > l1 && self.buffer.line_region(l2).a == r.end() {
                    l2 -= 1;
                }
                let span =
                    Region::new(self.buffer.line_region(l1).a, self.buffer.line_region(l2).b);
                let mut lines: Vec<String> = (l1..=l2)
                    .map(|l| self.buffer.substr(self.buffer.line_region(l)))
                    .collect();
                if case_sensitive {
                    lines.sort();
                } else {
                    lines.sort_by_key(|s| s.to_lowercase());
                }
                if reverse {
                    lines.reverse();
                }
                (span, lines.join("\n"))
            })
            .collect();
        self.edit("sort_lines", specs, |ap, _| {
            ap.starts
                .iter()
                .zip(&ap.lens)
                .map(|(&s, &n)| (Region::new(s, s + n), None))
                .collect()
        });
    }

    /// `insert_snippet {contents}`: a minimal snippet engine. Supports
    /// `$SELECTION`, `$N`, `${N}`, `${N:default}` (defaults may nest
    /// `$SELECTION`) and `\$` escapes. Placeholders other than `$0` insert
    /// their default text; the caret ends at `$0` (or the end of the
    /// snippet). Tab-stop navigation is not implemented. Line breaks in the
    /// snippet pick up the indentation of the line it is inserted on, and
    /// tabs follow `translate_tabs_to_spaces`.
    pub(crate) fn cmd_insert_snippet(&mut self, args: &Value) -> CommandResult {
        let Some(contents) = args.get("contents").and_then(Value::as_str) else {
            return CommandResult::Error("insert_snippet needs \"contents\"".into());
        };
        let regs = self.regions();
        let tab = self.tab();
        let spaces = self.settings.translate_tabs_to_spaces;
        let mut carets: Vec<usize> = Vec::new();
        let specs: Vec<(Region, String)> = regs
            .iter()
            .map(|r| {
                let selected = self.buffer.substr(*r);
                let (text, caret) = expand_snippet(contents, &selected);
                let line = self.buffer.line_of(r.begin());
                let ws = motion::leading_ws(&self.buffer, line);
                let mut out = String::new();
                let mut caret_out = None;
                for (i, c) in text.chars().enumerate() {
                    if caret == Some(i) {
                        caret_out = Some(out.chars().count());
                    }
                    match c {
                        '\n' => {
                            out.push('\n');
                            out.push_str(&ws);
                        }
                        '\t' if spaces => out.push_str(&" ".repeat(tab)),
                        c => out.push(c),
                    }
                }
                carets.push(caret_out.unwrap_or_else(|| out.chars().count()));
                (*r, out)
            })
            .collect();
        self.edit("insert_snippet", specs, |ap, _| {
            ap.starts
                .iter()
                .zip(&carets)
                .map(|(&s, &c): (&Point, &usize)| (Region::point(s + c), None))
                .collect()
        });
        CommandResult::Handled
    }
}

/// Expands snippet `src`; returns the text and the char index of `$0`.
fn expand_snippet(src: &str, selection: &str) -> (String, Option<usize>) {
    let chars: Vec<char> = src.chars().collect();
    let mut out = String::new();
    let mut caret = None;
    let mut i = 0;
    expand_into(&chars, &mut i, selection, &mut out, &mut caret, false);
    (out, caret)
}

fn expand_into(
    chars: &[char],
    i: &mut usize,
    selection: &str,
    out: &mut String,
    caret: &mut Option<usize>,
    in_field: bool,
) {
    while *i < chars.len() {
        let c = chars[*i];
        match c {
            '}' if in_field => return,
            '\\' if matches!(chars.get(*i + 1), Some('$' | '\\' | '}')) => {
                out.push(chars[*i + 1]);
                *i += 2;
            }
            '$' => {
                *i += 1;
                match chars.get(*i) {
                    Some('{') => {
                        *i += 1;
                        let start = *i;
                        while chars
                            .get(*i)
                            .is_some_and(|c| c.is_alphanumeric() || *c == '_')
                        {
                            *i += 1;
                        }
                        let name: String = chars[start..*i].iter().collect();
                        let mut default = String::new();
                        let mut inner_caret = None;
                        if chars.get(*i) == Some(&':') {
                            *i += 1;
                            expand_into(chars, i, selection, &mut default, &mut inner_caret, true);
                        }
                        if chars.get(*i) == Some(&'}') {
                            *i += 1;
                        }
                        place_field(&name, &default, selection, out, caret);
                    }
                    Some(c) if c.is_alphanumeric() || *c == '_' => {
                        let start = *i;
                        while chars
                            .get(*i)
                            .is_some_and(|c| c.is_alphanumeric() || *c == '_')
                        {
                            *i += 1;
                        }
                        let name: String = chars[start..*i].iter().collect();
                        place_field(&name, "", selection, out, caret);
                    }
                    _ => out.push('$'),
                }
            }
            c => {
                out.push(c);
                *i += 1;
            }
        }
    }
}

fn place_field(
    name: &str,
    default: &str,
    selection: &str,
    out: &mut String,
    caret: &mut Option<usize>,
) {
    if name == "SELECTION" {
        out.push_str(selection);
    } else if name == "0" {
        if caret.is_none() {
            *caret = Some(out.chars().count());
        }
        out.push_str(default);
    } else {
        out.push_str(default);
    }
}

#[cfg(test)]
mod tests {
    use super::expand_snippet;

    #[test]
    fn snippet_expansion() {
        assert_eq!(expand_snippet("($0)", ""), ("()".into(), Some(1)));
        assert_eq!(
            expand_snippet("(${0:$SELECTION})", "ab"),
            ("(ab)".into(), Some(1))
        );
        assert_eq!(
            expand_snippet("fn ${1:name}($2) {\n\t$0\n}", ""),
            ("fn name() {\n\t\n}".into(), Some(13))
        );
        assert_eq!(expand_snippet("\\$x $", ""), ("$x $".into(), None));
        assert_eq!(expand_snippet("a$SELECTION", "Z"), ("aZ".into(), None));
    }
}
