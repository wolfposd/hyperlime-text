//! Line-oriented and snippet commands added for the default keymap:
//! `delete_line`, `insert_line_after`, `insert_line_before`, `sort_lines`.

use hl_text::Region;

use crate::View;
use crate::motion;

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
}
