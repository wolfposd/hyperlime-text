//! Soft word-wrap layout: where the visual rows of a buffer line start.
//!
//! The breaking algorithm here is pure: it works on the x offsets of the
//! character boundaries of the *unwrapped* shaped line (as measured by the
//! renderer, so it agrees with drawing) and a width. See
//! [`TextViewRenderer::wrap_rows`](crate::TextViewRenderer::wrap_rows).
//!
//! # Rules
//!
//! - A row may break after a run of whitespace (the whitespace "hangs" past
//!   the row's right edge and is never wrapped onto a row of its own), between
//!   CJK characters (except that closing punctuation never starts a row and
//!   opening punctuation never ends one), and after a hyphen between two
//!   alphanumerics.
//! - A word that does not fit even on an empty row is broken inside, at the
//!   last character that fits (always at least one character per row).
//! - Continuation rows are indented to the line's leading whitespace, unless
//!   that indentation would take half the width or more.
//! - Widths are measured on the unwrapped line, so a tab that ends up after a
//!   break keeps the width it had on the unwrapped line. Rows are drawn
//!   separately, where tab stops count from the start of the row; the
//!   difference is only visible for lines mixing tabs and breaks.

/// Visual rows of one buffer line.
#[derive(Clone, Debug, PartialEq)]
pub struct WrapRows {
    /// Char offsets (in the line) at which each row starts. Always begins
    /// with `0`, strictly increasing, and every entry is `< char count`
    /// (except for the single entry of an empty line).
    pub starts: Vec<usize>,
    /// Indentation of continuation rows in physical pixels.
    pub indent_px: f32,
}

impl WrapRows {
    /// A single, unwrapped row.
    pub fn single() -> Self {
        Self {
            starts: vec![0],
            indent_px: 0.0,
        }
    }

    /// Number of rows.
    pub fn len(&self) -> usize {
        self.starts.len()
    }

    /// Always false: there is at least one row.
    pub fn is_empty(&self) -> bool {
        false
    }

    /// The char range `start..end` of row `row` in a line of `n` chars.
    pub fn range(&self, row: usize, n: usize) -> (usize, usize) {
        let s = self.starts[row].min(n);
        let e = self.starts.get(row + 1).copied().unwrap_or(n).min(n);
        (s, e)
    }

    /// Index of the row a caret at char offset `col` is drawn on. A caret on
    /// a row boundary belongs to the row that starts there.
    pub fn row_of(&self, col: usize) -> usize {
        self.starts.partition_point(|&s| s <= col).saturating_sub(1)
    }
}

const NO_START: &str = "、。，．：；！？）］｝〉》」』】〕〗〙〛ー々”’)]}.,;:!?";
const NO_END: &str = "（［｛〈《「『【〔〖〘〚“‘([{";

fn is_cjk(c: char) -> bool {
    matches!(c as u32,
        0x2E80..=0x9FFF | 0xAC00..=0xD7AF | 0xF900..=0xFAFF | 0xFF00..=0xFFEF | 0x20000..=0x3FFFF)
}

/// Whether a row may start at char `k` (`0 < k < chars.len()`).
fn can_break_before(chars: &[char], k: usize) -> bool {
    let (prev, next) = (chars[k - 1], chars[k]);
    if next.is_whitespace() {
        return false;
    }
    if prev.is_whitespace() {
        return true;
    }
    if (is_cjk(prev) || is_cjk(next)) && !NO_START.contains(next) && !NO_END.contains(prev) {
        return true;
    }
    prev == '-' && next.is_alphanumeric() && k >= 2 && chars[k - 2].is_alphanumeric()
}

/// Indentation (in chars) a continuation row takes: the leading whitespace.
pub(crate) fn leading_ws_chars(chars: &[char]) -> usize {
    chars
        .iter()
        .take_while(|c| **c == ' ' || **c == '\t')
        .count()
}

/// Compute row starts for `chars` given boundary offsets `x` (`chars.len() +
/// 1` entries, non-decreasing) and the width available to a row. Continuation
/// rows have `width - indent` available. See the module docs for the rules.
pub fn break_rows(chars: &[char], x: &[f32], width: f32, indent: f32) -> Vec<usize> {
    let n = chars.len();
    debug_assert_eq!(x.len(), n + 1);
    let mut starts = vec![0];
    let mut s = 0;
    let eps = 0.01;
    let min_w = 1.0;
    loop {
        let avail = if s == 0 {
            width
        } else {
            (width - indent).max(min_w)
        };
        let limit = x[s] + avail.max(min_w) + eps;
        // First non-whitespace char whose right edge crosses the limit.
        // Whitespace hangs, so it never forces a break by itself.
        let Some(over) = (s..n).find(|&i| !chars[i].is_whitespace() && x[i + 1] > limit) else {
            break;
        };
        let brk = (s + 1..=over)
            .rev()
            .find(|&k| can_break_before(chars, k))
            .unwrap_or(over.max(s + 1));
        if brk >= n {
            break;
        }
        starts.push(brk);
        s = brk;
    }
    starts
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Monospace boundaries: `w` per char, tabs expanded to 4 cells.
    fn mono(text: &str, w: f32) -> (Vec<char>, Vec<f32>) {
        let chars: Vec<char> = text.chars().collect();
        let mut x = vec![0.0];
        let mut col = 0.0f32;
        for &c in &chars {
            col += if c == '\t' {
                4.0 * w
            } else if is_cjk(c) {
                2.0 * w
            } else {
                w
            };
            x.push(col);
        }
        (chars, x)
    }

    fn rows(text: &str, cols: usize) -> Vec<String> {
        let (chars, x) = mono(text, 10.0);
        let starts = break_rows(&chars, &x, cols as f32 * 10.0, 0.0);
        let mut out = Vec::new();
        for (i, &s) in starts.iter().enumerate() {
            let e = starts.get(i + 1).copied().unwrap_or(chars.len());
            out.push(chars[s..e].iter().collect());
        }
        out
    }

    #[test]
    fn short_lines_do_not_wrap() {
        assert_eq!(rows("", 10), vec![""]);
        assert_eq!(rows("hello", 5), vec!["hello"]);
        assert_eq!(rows("hello ", 5), vec!["hello "]);
        assert_eq!(rows("hello      ", 5), vec!["hello      "]);
    }

    #[test]
    fn breaks_after_spaces() {
        assert_eq!(
            rows("the quick brown fox", 10),
            vec!["the quick ", "brown fox"]
        );
        assert_eq!(rows("aaa bbb ccc", 7), vec!["aaa bbb ", "ccc"]);
        // Several spaces all hang on the first row.
        assert_eq!(rows("aaaa     bbbb", 6), vec!["aaaa     ", "bbbb"]);
    }

    #[test]
    fn long_words_break_inside() {
        assert_eq!(rows("abcdefghij", 4), vec!["abcd", "efgh", "ij"]);
        assert_eq!(rows("ab cdefghij", 4), vec!["ab ", "cdef", "ghij"]);
        // Width smaller than a char still makes progress.
        assert_eq!(rows("abc", 0), vec!["a", "b", "c"]);
    }

    #[test]
    fn hyphens_and_cjk() {
        assert_eq!(rows("well-known fact", 8), vec!["well-", "known ", "fact"]);
        // Each CJK char is two cells wide: 3 fit in 6 columns.
        assert_eq!(rows("你好世界你好", 6), vec!["你好世", "界你好"]);
        // Closing punctuation does not start a row.
        assert_eq!(rows("你好世。界", 6), vec!["你好", "世。界"]);
        // Mixed Latin and CJK.
        assert_eq!(rows("ab你好cd", 5), vec!["ab你", "好cd"]);
    }

    #[test]
    fn tabs_count_as_whitespace_with_width() {
        assert_eq!(rows("a\tb\tc", 6), vec!["a\tb\t", "c"]);
        // Leading tab-indented text.
        assert_eq!(rows("\tabc def", 8), vec!["\tabc ", "def"]);
    }

    #[test]
    fn continuation_indent_reduces_width() {
        let (chars, x) = mono("    aaa bbb ccc ddd", 10.0);
        // Width 10 cols. Without indent the second row holds "bbb ccc ".
        assert_eq!(break_rows(&chars, &x, 100.0, 0.0), vec![0, 8, 16]);
        // With a 4-column indent continuation rows hold 6 columns.
        assert_eq!(break_rows(&chars, &x, 100.0, 40.0), vec![0, 8, 12, 16]);
    }

    #[test]
    fn row_of_boundaries() {
        let w = WrapRows {
            starts: vec![0, 5, 9],
            indent_px: 0.0,
        };
        assert_eq!(w.row_of(0), 0);
        assert_eq!(w.row_of(4), 0);
        assert_eq!(w.row_of(5), 1);
        assert_eq!(w.row_of(100), 2);
        assert_eq!(w.range(1, 12), (5, 9));
        assert_eq!(w.range(2, 12), (9, 12));
    }
}
