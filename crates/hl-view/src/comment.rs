//! `toggle_comment {"block": bool}`: line and block commenting driven by the
//! comment tokens in [`ViewSettings`](crate::ViewSettings) (filled from
//! syntax metadata by the app).
//!
//! Line mode uses the `line_comment` token. A line counts as commented when
//! its text after the leading whitespace starts with the token. If every
//! non-blank touched line is commented, all of them are uncommented;
//! otherwise every non-blank touched line gets the token inserted at the
//! minimum indentation (in chars) of the non-blank touched lines — blank
//! lines are never commented. Empty selections act on their caret line.
//! When no line token is set, line mode falls back to wrapping the touched
//! lines in the block tokens.
//!
//! Block mode wraps each selection (or its line, when the selection is
//! empty) in the `block_comment` tokens, or unwraps when every target is
//! already wrapped.
//!
//! Everything is one undo transaction per command.

use hl_text::{Bias, Region};

use crate::motion;
use crate::{CommandResult, View};

impl View {
    /// `toggle_comment {"block": bool}` (default `block: false`). Does
    /// nothing (but still succeeds) when no comment tokens are configured.
    pub(crate) fn cmd_toggle_comment(&mut self, block: bool) -> CommandResult {
        if block {
            self.toggle_block_comment();
        } else if let Some(token) = self.settings.line_comment.clone() {
            self.toggle_line_comment(&token);
        } else if self.settings.block_comment.is_some() {
            // No line token: fall back to block-commenting the touched lines.
            let regs = self.regions();
            let lines = self.lines_of(&regs);
            if let (Some(&first), Some(&last)) = (lines.first(), lines.last()) {
                let span = Region::new(
                    self.buffer.line_region(first).a,
                    self.buffer.line_region(last).b,
                );
                self.toggle_block_span(span);
            }
        }
        CommandResult::Handled
    }

    /// Line-mode toggle with `token` (see the module docs for the rules).
    fn toggle_line_comment(&mut self, token: &str) {
        let regs = self.regions();
        let tok_len = token.chars().count();
        let lines = self.lines_of(&regs);
        // Per line: (line, region, blank, commented, indent in chars).
        let info: Vec<(usize, Region, bool, bool, usize)> = lines
            .iter()
            .map(|&l| {
                let lr = self.buffer.line_region(l);
                let text = self.buffer.substr(lr);
                let blank = text.trim().is_empty();
                let ie = motion::indent_end(&self.buffer, l);
                let commented = self.buffer.substr(Region::new(ie, lr.b)).starts_with(token);
                (l, lr, blank, commented, ie - lr.a)
            })
            .collect();
        let non_blank: Vec<&(usize, Region, bool, bool, usize)> =
            info.iter().filter(|i| !i.2).collect();
        if non_blank.is_empty() {
            return;
        }
        let specs: Vec<(Region, String)> = if non_blank.iter().all(|i| i.3) {
            // Uncomment every line that carries the token.
            non_blank
                .iter()
                .filter(|i| i.3)
                .map(|i| {
                    let ie = i.1.a + i.4;
                    (Region::new(ie, ie + tok_len), String::new())
                })
                .collect()
        } else {
            // Comment at the minimum indentation of the non-blank lines.
            let min_indent = non_blank.iter().map(|i| i.4).min().unwrap_or(0);
            non_blank
                .iter()
                .map(|i| (Region::point(i.1.a + min_indent), token.to_string()))
                .collect()
        };
        if specs.is_empty() {
            return;
        }
        self.edit("toggle_comment", specs, |ap, _| {
            Self::map_regions(&regs, &ap.changes, Bias::After)
        });
    }

    /// Block-mode toggle: wrap/unwrap each selection (or its line when the
    /// selection is empty). Unwraps only when every target is wrapped.
    fn toggle_block_comment(&mut self) {
        let Some((open, close)) = self.settings.block_comment.clone() else {
            return;
        };
        let regs = self.regions();
        let targets: Vec<Region> = regs
            .iter()
            .map(|r| {
                if r.is_empty() {
                    self.buffer.line_region(self.buffer.line_of(r.a))
                } else {
                    *r
                }
            })
            .collect();
        let wrapped = |r: Region| self.block_wrapped(r, &open, &close);
        let specs: Vec<(Region, String)> =
            if !targets.is_empty() && targets.iter().all(|&r| wrapped(r)) {
                targets
                    .iter()
                    .map(|&r| (r, self.block_unwrap(r, &open, &close)))
                    .collect()
            } else {
                targets
                    .iter()
                    .map(|&r| (r, format!("{}{}{}", open, self.buffer.substr(r), close)))
                    .collect()
            };
        if specs.is_empty() {
            return;
        }
        self.edit("toggle_comment", specs, |ap, _| {
            Self::map_regions(&regs, &ap.changes, Bias::After)
        });
    }

    /// Toggle the block tokens around a single span (line-mode fallback).
    fn toggle_block_span(&mut self, span: Region) {
        let Some((open, close)) = self.settings.block_comment.clone() else {
            return;
        };
        let new = if self.block_wrapped(span, &open, &close) {
            self.block_unwrap(span, &open, &close)
        } else {
            format!("{}{}{}", open, self.buffer.substr(span), close)
        };
        let regs = self.regions();
        self.edit("toggle_comment", vec![(span, new)], |ap, _| {
            Self::map_regions(&regs, &ap.changes, Bias::After)
        });
    }

    /// True if `r`'s text starts with `open` and ends with `close`.
    fn block_wrapped(&self, r: Region, open: &str, close: &str) -> bool {
        let t = self.buffer.substr(r);
        t.chars().count() >= open.chars().count() + close.chars().count()
            && t.starts_with(open)
            && t.ends_with(close)
    }

    /// The text of `r` with the surrounding block tokens removed.
    fn block_unwrap(&self, r: Region, open: &str, close: &str) -> String {
        let t = self.buffer.substr(r);
        let ol = open.chars().count();
        let cl = close.chars().count();
        t.chars()
            .skip(ol)
            .take(t.chars().count() - ol - cl)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use crate::testing::{assert_view, view};
    use crate::{CommandResult, View};

    fn run(v: &mut View, cmd: &str, args: Value) -> CommandResult {
        v.run_command(cmd, &args)
    }

    fn line_view(s: &str) -> View {
        let mut v = view(s);
        v.settings_mut().line_comment = Some("// ".into());
        v
    }

    fn block_view(s: &str) -> View {
        let mut v = view(s);
        v.settings_mut().block_comment = Some(("/*".into(), "*/".into()));
        v
    }

    #[test]
    fn comment_and_uncomment_caret_line() {
        let mut v = line_view("fo|o bar");
        run(&mut v, "toggle_comment", Value::Null);
        assert_view(&v, "// fo|o bar");
        run(&mut v, "toggle_comment", Value::Null);
        assert_view(&v, "fo|o bar");
    }

    #[test]
    fn comment_at_min_indentation() {
        let mut v = line_view("[    foo\n  b|ar]");
        run(&mut v, "toggle_comment", Value::Null);
        assert_eq!(v.buffer().text(), "  //   foo\n  // bar");
        run(&mut v, "toggle_comment", Value::Null);
        assert_eq!(v.buffer().text(), "    foo\n  bar");
    }

    #[test]
    fn mixed_lines_comment_all() {
        let mut v = line_view("[// a\nb|]");
        run(&mut v, "toggle_comment", Value::Null);
        assert_eq!(v.buffer().text(), "// // a\n// b");
    }

    #[test]
    fn all_commented_uncomments_all() {
        let mut v = line_view("[// a\n  // b|]");
        run(&mut v, "toggle_comment", Value::Null);
        assert_eq!(v.buffer().text(), "a\n  b");
    }

    #[test]
    fn blank_lines_are_skipped() {
        let mut v = line_view("[a\n\nb|]");
        run(&mut v, "toggle_comment", Value::Null);
        assert_eq!(v.buffer().text(), "// a\n\n// b");
        // All-blank selection: nothing to do, no undo entry.
        let mut v = line_view("[\n|]");
        let before = v.history().transaction_count();
        run(&mut v, "toggle_comment", Value::Null);
        assert_eq!(v.buffer().text(), "\n");
        assert_eq!(v.history().transaction_count(), before);
    }

    #[test]
    fn multi_cursor_one_undo_step() {
        let mut v = line_view("a|\nb|");
        run(&mut v, "toggle_comment", Value::Null);
        assert_view(&v, "// a|\n// b|");
        run(&mut v, "undo", Value::Null);
        assert_view(&v, "a|\nb|");
    }

    #[test]
    fn selection_spanning_lines_maps_through() {
        let mut v = line_view("[ab\ncd|]");
        run(&mut v, "toggle_comment", Value::Null);
        assert_view(&v, "[// ab\n// cd|]");
    }

    #[test]
    fn line_mode_falls_back_to_block() {
        let mut v = block_view("fo|o");
        run(&mut v, "toggle_comment", Value::Null);
        assert_eq!(v.buffer().text(), "/*foo*/");
        run(&mut v, "toggle_comment", Value::Null);
        assert_eq!(v.buffer().text(), "foo");
        // Over several lines the whole span is wrapped once.
        let mut v = block_view("[ab\ncd|]");
        run(&mut v, "toggle_comment", Value::Null);
        assert_eq!(v.buffer().text(), "/*ab\ncd*/");
    }

    #[test]
    fn no_tokens_is_a_noop() {
        let mut v = view("fo|o");
        assert_eq!(
            run(&mut v, "toggle_comment", Value::Null),
            CommandResult::Handled
        );
        assert_eq!(v.buffer().text(), "foo");
        assert_eq!(v.history().transaction_count(), 0);
    }

    #[test]
    fn block_wraps_and_unwraps_selection() {
        let mut v = block_view("[fo|o] bar");
        run(&mut v, "toggle_comment", json!({"block": true}));
        assert_view(&v, "[/*foo*/|] bar");
        run(&mut v, "toggle_comment", json!({"block": true}));
        assert_view(&v, "[foo|] bar");
    }

    #[test]
    fn block_empty_selection_wraps_line() {
        let mut v = block_view("a\nfo|o\nb");
        run(&mut v, "toggle_comment", json!({"block": true}));
        assert_eq!(v.buffer().text(), "a\n/*foo*/\nb");
        run(&mut v, "undo", Value::Null);
        assert_view(&v, "a\nfo|o\nb");
    }

    #[test]
    fn block_multi_cursor_one_undo_step() {
        let mut v = block_view("[a|] x [b|]");
        run(&mut v, "toggle_comment", json!({"block": true}));
        assert_eq!(v.buffer().text(), "/*a*/ x /*b*/");
        run(&mut v, "undo", Value::Null);
        assert_view(&v, "[a|] x [b|]");
        run(&mut v, "toggle_comment", json!({"block": true}));
        assert_eq!(v.buffer().text(), "/*a*/ x /*b*/");
        run(&mut v, "toggle_comment", json!({"block": true}));
        assert_view(&v, "[a|] x [b|]");
    }

    #[test]
    fn block_partial_wrap_wraps_all() {
        let mut v = block_view("[/*a*/|] [b|]");
        run(&mut v, "toggle_comment", json!({"block": true}));
        assert_eq!(v.buffer().text(), "/*/*a*/*/ /*b*/");
    }
}
