//! `transpose`: swap the two characters around each caret, or rotate the
//! texts of the selections.
//!
//! - With only empty selections, each caret swaps the character before it
//!   with the character at it (caret ends up after both); at the buffer end
//!   the last two characters are swapped instead. At the buffer start, or
//!   when either character is a newline, that caret is left alone.
//! - With two or more non-empty selections, their texts are rotated: every
//!   selection receives the next selection's text (the last receives the
//!   first's) and stays selected. Empty cursors are kept as they are.
//! - A single non-empty selection is left alone.
//!
//! One undo transaction per command.

use hl_text::{Bias, Region, map_point_through};

use crate::View;
use crate::commands::{Item, directed};

impl View {
    /// `transpose` (no arguments).
    pub(crate) fn cmd_transpose(&mut self) {
        let regs = self.regions();
        let len = self.buffer.len();
        let non_empty: Vec<Region> = regs.iter().copied().filter(|r| !r.is_empty()).collect();
        if non_empty.len() >= 2 {
            self.transpose_selections(&non_empty);
            return;
        }
        self.transpose_chars(&regs, len);
    }

    /// Rotate the texts of `sels` (two or more, ascending and disjoint).
    fn transpose_selections(&mut self, sels: &[Region]) {
        let texts: Vec<String> = sels.iter().map(|r| self.buffer.substr(*r)).collect();
        let n = sels.len();
        let specs: Vec<(Region, String)> = sels
            .iter()
            .enumerate()
            .map(|(i, r)| (*r, texts[(i + 1) % n].clone()))
            .collect();
        let empties: Vec<Region> = self
            .regions()
            .into_iter()
            .filter(|r| r.is_empty())
            .collect();
        self.edit("transpose", specs, |ap, _| {
            let mut out: Vec<Item> = (0..n)
                .map(|i| {
                    let b = ap.starts[i];
                    let e = b + ap.lens[i];
                    if sels[i].is_reversed() {
                        (Region::new(e, b), None)
                    } else {
                        (Region::new(b, e), None)
                    }
                })
                .collect();
            out.extend(empties.iter().map(|r| {
                (
                    Region::point(map_point_through(r.a, &ap.changes, Bias::After)),
                    None,
                )
            }));
            out
        });
    }

    /// Swap the two characters around each empty caret in `regs`.
    fn transpose_chars(&mut self, regs: &[Region], len: usize) {
        let mut specs: Vec<(Region, String)> = Vec::new();
        // Per region: the index of its swap spec, if any.
        let mut spec_of: Vec<Option<usize>> = Vec::with_capacity(regs.len());
        let mut prev_end = 0;
        for r in regs {
            if !r.is_empty() {
                spec_of.push(None);
                continue;
            }
            let p = r.a;
            let swap = if p > 0 && p < len && p > prev_end {
                match (self.buffer.char_at(p - 1), self.buffer.char_at(p)) {
                    (Some(c1), Some(c2)) if c1 != '\n' && c2 != '\n' => {
                        Some((Region::new(p - 1, p + 1), format!("{c2}{c1}")))
                    }
                    _ => None,
                }
            } else if p == len && p >= 2 && p - 1 > prev_end {
                match (self.buffer.char_at(p - 2), self.buffer.char_at(p - 1)) {
                    (Some(c1), Some(c2)) if c1 != '\n' && c2 != '\n' => {
                        Some((Region::new(p - 2, p), format!("{c2}{c1}")))
                    }
                    _ => None,
                }
            } else {
                None
            };
            if let Some((reg, text)) = swap {
                prev_end = reg.end();
                spec_of.push(Some(specs.len()));
                specs.push((reg, text));
            } else {
                spec_of.push(None);
            }
        }
        if specs.is_empty() {
            return;
        }
        self.edit("transpose", specs, |ap, _| {
            regs.iter()
                .zip(&spec_of)
                .map(|(r, t)| match t {
                    // Both swaps replace two chars with two, so the caret is
                    // at the end of the replacement.
                    Some(i) => (Region::point(ap.starts[*i] + ap.lens[*i]), None),
                    None => {
                        if r.is_empty() {
                            (
                                Region::point(map_point_through(r.a, &ap.changes, Bias::After)),
                                None,
                            )
                        } else {
                            let b = map_point_through(r.begin(), &ap.changes, Bias::Before);
                            let e = map_point_through(r.end(), &ap.changes, Bias::After).max(b);
                            (directed(*r, b, e), None)
                        }
                    }
                })
                .collect()
        });
    }
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use crate::testing::{assert_view, view};
    use crate::{CommandResult, View};

    fn run(v: &mut View, cmd: &str, args: Value) -> CommandResult {
        v.run_command(cmd, &args)
    }

    #[test]
    fn transpose_chars_around_caret() {
        let mut v = view("a|bc");
        run(&mut v, "transpose", Value::Null);
        assert_view(&v, "ba|c");
    }

    #[test]
    fn transpose_at_buffer_end_swaps_last_two() {
        let mut v = view("ab|");
        run(&mut v, "transpose", Value::Null);
        assert_view(&v, "ba|");
        // One char only: nothing to swap.
        let mut v = view("a|");
        run(&mut v, "transpose", Value::Null);
        assert_view(&v, "a|");
    }

    #[test]
    fn transpose_at_buffer_start_is_noop() {
        let mut v = view("|ab");
        assert_eq!(
            run(&mut v, "transpose", Value::Null),
            CommandResult::Handled
        );
        assert_view(&v, "|ab");
        assert_eq!(v.history().transaction_count(), 0);
    }

    #[test]
    fn transpose_does_not_cross_newline() {
        let mut v = view("ab\n|cd");
        run(&mut v, "transpose", Value::Null);
        assert_view(&v, "ab\n|cd");
        let mut v = view("ab|\ncd");
        run(&mut v, "transpose", Value::Null);
        assert_view(&v, "ab|\ncd");
    }

    #[test]
    fn transpose_multi_cursor_one_undo_step() {
        let mut v = view("ab| cd|");
        run(&mut v, "transpose", Value::Null);
        assert_view(&v, "a b|dc|");
        run(&mut v, "undo", Value::Null);
        assert_view(&v, "ab| cd|");
    }

    #[test]
    fn transpose_adjacent_carets_do_not_overlap() {
        // Carets at 1 and 2: only the first swap fits; both carets land on
        // the same point and merge.
        let mut v = view("a|b|c");
        run(&mut v, "transpose", Value::Null);
        assert_view(&v, "ba|c");
    }

    #[test]
    fn transpose_two_selections_swaps_them() {
        let mut v = view("[ab|] [cd|]");
        run(&mut v, "transpose", Value::Null);
        assert_view(&v, "[cd|] [ab|]");
        run(&mut v, "undo", Value::Null);
        assert_view(&v, "[ab|] [cd|]");
    }

    #[test]
    fn transpose_three_selections_rotates() {
        let mut v = view("[a|] [b|] [c|]");
        run(&mut v, "transpose", Value::Null);
        assert_view(&v, "[b|] [c|] [a|]");
    }

    #[test]
    fn transpose_reversed_selection_keeps_direction() {
        let mut v = view("[|ab] [cd|]");
        run(&mut v, "transpose", Value::Null);
        assert_eq!(v.buffer().text(), "cd ab");
        assert_view(&v, "[|cd] [ab|]");
    }

    #[test]
    fn transpose_single_selection_and_caret() {
        // One non-empty selection is left alone; empty carets still swap.
        let mut v = view("[ab|] c|d");
        run(&mut v, "transpose", Value::Null);
        assert_view(&v, "[ab|] dc|");
    }

    #[test]
    fn transpose_multiline_selections() {
        let mut v = view("[a\nb|] x [c\nd|]");
        run(&mut v, "transpose", Value::Null);
        assert_eq!(v.buffer().text(), "c\nd x a\nb");
        assert_view(&v, "[c\nd|] x [a\nb|]");
    }
}
