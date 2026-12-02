//! Line-oriented and snippet commands added for the default keymap:
//! `delete_line`, `insert_line_after`, `insert_line_before`, `sort_lines`.

use hl_text::Region;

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

    /// Reorders the full lines covered by each non-empty selection with
    /// `f` (`sort_lines`, `permute_lines`); with only empty selections the
    /// whole buffer is used. The new lines end up selected.
    pub(crate) fn cmd_reorder_lines(&mut self, name: &str, mut f: impl FnMut(&mut Vec<String>)) {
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
                f(&mut lines);
                (span, lines.join("\n"))
            })
            .collect();
        self.edit(name, specs, |ap, _| {
            ap.starts
                .iter()
                .zip(&ap.lens)
                .map(|(&s, &n)| (Region::new(s, s + n), None))
                .collect()
        });
    }

    /// `permute_lines {operation}`: `reverse`, `unique` (keeps the first of
    /// equal lines) or `shuffle` the selected lines.
    pub(crate) fn cmd_permute_lines(&mut self, op: &str) -> CommandResult {
        match op {
            "reverse" => self.cmd_reorder_lines("permute_lines", |l| l.reverse()),
            "unique" => self.cmd_reorder_lines("permute_lines", |l| {
                let mut seen = std::collections::HashSet::new();
                l.retain(|x| seen.insert(x.clone()));
            }),
            "shuffle" => self.cmd_reorder_lines("permute_lines", |l| crate::transform::shuffle(l)),
            _ => {
                return CommandResult::Error(format!("permute_lines: unknown operation {op:?}"));
            }
        }
        CommandResult::Handled
    }

    /// `permute_selection {operation}`: reorders the *texts* of the
    /// non-empty selections among themselves: `sort`,
    /// `case_sensitive_sort` (alias `sort_case_sensitive`), `reverse`,
    /// `unique` (repeated texts become empty) or `shuffle`.
    pub(crate) fn cmd_permute_selection(&mut self, op: &str) -> CommandResult {
        let regs: Vec<Region> = self
            .regions()
            .into_iter()
            .filter(|r| !r.is_empty())
            .collect();
        let mut texts: Vec<String> = regs.iter().map(|r| self.buffer.substr(*r)).collect();
        match op {
            "sort" => texts.sort_by_key(|s| s.to_lowercase()),
            "case_sensitive_sort" | "sort_case_sensitive" => texts.sort(),
            "reverse" => texts.reverse(),
            "unique" => {
                let mut seen = std::collections::HashSet::new();
                for t in &mut texts {
                    if !seen.insert(t.clone()) {
                        t.clear();
                    }
                }
            }
            "shuffle" => crate::transform::shuffle(&mut texts),
            _ => {
                return CommandResult::Error(format!(
                    "permute_selection: unknown operation {op:?}"
                ));
            }
        }
        if regs.len() < 2 && op != "unique" {
            return CommandResult::Handled;
        }
        let specs: Vec<(Region, String)> = regs.iter().copied().zip(texts).collect();
        self.edit("permute_selection", specs, |ap, _| {
            ap.starts
                .iter()
                .zip(&ap.lens)
                .map(|(&s, &n)| (Region::new(s, s + n), None))
                .collect()
        });
        CommandResult::Handled
    }

    /// `trim_trailing_white_space`: removes spaces and tabs at the end of
    /// every line (with `not_on_caret`, not on lines holding a caret, so
    /// typing is not disturbed). Selections map through the edit.
    pub(crate) fn cmd_trim_trailing_white_space(&mut self, not_on_caret: bool) {
        let caret_lines: std::collections::HashSet<usize> = if not_on_caret {
            self.regions()
                .iter()
                .map(|r| self.buffer.line_of(r.b))
                .collect()
        } else {
            Default::default()
        };
        let specs = self.trailing_white_space(&caret_lines);
        if specs.is_empty() {
            return;
        }
        let before = self.regions();
        let change_specs: Vec<(Region, String)> =
            specs.iter().map(|r| (*r, String::new())).collect();
        self.edit("trim_trailing_white_space", change_specs, |_, _| {
            // Map each selection through the deletions.
            before
                .iter()
                .map(|r| {
                    let map = |p: usize| {
                        p - specs
                            .iter()
                            .map(|d| d.end().min(p).saturating_sub(d.begin()))
                            .sum::<usize>()
                    };
                    (Region::new(map(r.a), map(r.b)), None)
                })
                .collect()
        });
    }

    /// The trailing space/tab runs of every line not in `skip`.
    pub(crate) fn trailing_white_space(
        &self,
        skip: &std::collections::HashSet<usize>,
    ) -> Vec<Region> {
        let mut out = Vec::new();
        for l in 0..self.buffer.line_count() {
            if skip.contains(&l) {
                continue;
            }
            let lr = self.buffer.line_region(l);
            let text = self.buffer.substr(lr);
            let kept = text.trim_end_matches([' ', '\t']).chars().count();
            let len = text.chars().count();
            if kept < len {
                out.push(Region::new(lr.a + kept, lr.b));
            }
        }
        out
    }
}
