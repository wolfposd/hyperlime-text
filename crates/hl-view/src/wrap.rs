//! Soft word wrap: the layout trait the app provides and the motion built on
//! it.
//!
//! `hl-view` has no pixel knowledge, so everything that depends on how lines
//! wrap goes through a [`WrapLayout`]. The GUI implements it with the real
//! text shaper; [`MonospaceLayout`] is a character-cell implementation for
//! tests and headless use. The layout is only consulted when
//! `ViewSettings::word_wrap` is on and the command was run with
//! [`View::run_command_with_layout`](crate::View::run_command_with_layout).
//!
//! # Rows and caret positions
//!
//! A buffer line is split into *rows*. A caret exactly on a row boundary
//! (which is both the end of one row and the start of the next) is displayed
//! at the start of the next row, so it *belongs* to the next row. Moves that
//! want to stay on a row therefore never target the position after the last
//! character of a non-last row; they stop one character short of it (just
//! before the trailing space of a word-wrapped row).

use hl_buffer::Buffer;
use hl_text::Point;

/// How buffer lines wrap into visual rows, and how wide things are.
///
/// Positions are character columns within a line (`0..=chars`). `x` values
/// are in whatever unit the layout likes (pixels, cells) as long as they are
/// consistent between `x_of` and `col_at_x`; they are remembered in the
/// selection's `xpos` while moving vertically.
pub trait WrapLayout {
    /// Char offsets at which each row of the line `text` starts. The first is
    /// always `0`; the list is strictly increasing and never contains the
    /// line's char count (an empty line has the single row `[0]`).
    fn row_starts(&mut self, text: &str) -> Vec<usize>;

    /// Horizontal position of column `col` of `text` within its row,
    /// including the row's continuation indent. A column on a row boundary
    /// is measured in the row that starts there.
    fn x_of(&mut self, text: &str, col: usize) -> f32;

    /// The column on row `row` of `text` whose x is nearest to `x`, within
    /// the row (`row_start..=row_end`). The caller keeps the result off the
    /// row end of non-last rows.
    fn col_at_x(&mut self, text: &str, row: usize, x: f32) -> usize;
}

/// A [`WrapLayout`] in character cells: every character is one cell wide
/// (tabs advance to the next multiple of `tab_size` from the row start) and
/// rows break after whitespace, or inside words wider than the row. No
/// continuation indent.
#[derive(Clone, Copy, Debug)]
pub struct MonospaceLayout {
    /// Row width in cells.
    pub columns: usize,
    /// Tab stop width in cells.
    pub tab_size: usize,
}

impl MonospaceLayout {
    /// A layout `columns` cells wide with the default tab size of 4.
    pub fn new(columns: usize) -> Self {
        Self {
            columns,
            tab_size: 4,
        }
    }

    /// Cell offsets of every char boundary of the row `chars[s..e]`.
    fn cells(&self, chars: &[char], s: usize, e: usize) -> Vec<usize> {
        let tab = self.tab_size.max(1);
        let mut x = 0;
        let mut out = vec![0];
        for &c in &chars[s..e] {
            x += if c == '\t' { tab - x % tab } else { 1 };
            out.push(x);
        }
        out
    }
}

impl WrapLayout for MonospaceLayout {
    fn row_starts(&mut self, text: &str) -> Vec<usize> {
        let chars: Vec<char> = text.chars().collect();
        let width = self.columns.max(1);
        let mut starts = vec![0];
        let mut s = 0;
        while s < chars.len() {
            // Extend the row while the non-blank chars fit (blanks hang).
            let cells = self.cells(&chars, s, chars.len());
            let Some(over) = (0..chars.len() - s)
                .find(|&i| !chars[s + i].is_whitespace() && cells[i + 1] > width)
            else {
                break;
            };
            let over = s + over;
            let brk = (s + 1..=over)
                .rev()
                .find(|&k| chars[k - 1].is_whitespace() && !chars[k].is_whitespace())
                .unwrap_or(over.max(s + 1));
            if brk >= chars.len() {
                break;
            }
            starts.push(brk);
            s = brk;
        }
        starts
    }

    fn x_of(&mut self, text: &str, col: usize) -> f32 {
        let starts = self.row_starts(text);
        let chars: Vec<char> = text.chars().collect();
        let col = col.min(chars.len());
        let row = row_index(&starts, col);
        let s = starts[row];
        self.cells(&chars, s, chars.len())[col - s] as f32
    }

    fn col_at_x(&mut self, text: &str, row: usize, x: f32) -> usize {
        let starts = self.row_starts(text);
        let chars: Vec<char> = text.chars().collect();
        let row = row.min(starts.len() - 1);
        let s = starts[row];
        let e = starts.get(row + 1).copied().unwrap_or(chars.len());
        let cells = self.cells(&chars, s, e);
        let mut best = 0;
        for (i, &cx) in cells.iter().enumerate() {
            if (cx as f32 - x).abs() < (cells[best] as f32 - x).abs() {
                best = i;
            }
        }
        s + best
    }
}

/// The row of `starts` a caret at column `col` belongs to.
pub(crate) fn row_index(starts: &[usize], col: usize) -> usize {
    starts.partition_point(|&s| s <= col).saturating_sub(1)
}

/// A line's text with its rows.
pub(crate) struct LineRows {
    pub(crate) start: Point,
    pub(crate) end: Point,
    pub(crate) text: String,
    pub(crate) starts: Vec<usize>,
}

impl LineRows {
    pub(crate) fn new(buf: &Buffer, line: usize, layout: &mut dyn WrapLayout) -> Self {
        let lr = buf.line_region(line);
        let text = buf.substr(lr);
        let starts = layout.row_starts(&text);
        Self {
            start: lr.a,
            end: lr.b,
            text,
            starts,
        }
    }

    /// Row of the caret at buffer position `p` (which must be on this line).
    pub(crate) fn row_of(&self, p: Point) -> usize {
        row_index(&self.starts, p - self.start)
    }

    /// Last caret position that still sits on `row` (the position before the
    /// final character for non-last rows, the line end for the last row).
    pub(crate) fn row_last(&self, row: usize) -> Point {
        match self.starts.get(row + 1) {
            Some(&next) => self.start + next - 1,
            None => self.end,
        }
    }
}

/// Move `n` visual rows up or down from `from`. Returns the new position, the
/// x kept for the next vertical move, and whether the caret was already on
/// the first/last row of the buffer (then the position is the buffer start or
/// end and the remembered x should be dropped).
pub(crate) fn move_rows(
    buf: &Buffer,
    layout: &mut dyn WrapLayout,
    folds: &crate::FoldIndex,
    from: Point,
    xpos: Option<f32>,
    forward: bool,
    n: usize,
) -> (Point, f32, bool) {
    let nlines = buf.line_count();
    let mut line = folds.display_start(buf.line_of(from));
    let mut cur = LineRows::new(buf, line, layout);
    let mut row = cur.row_of(from);
    let x = xpos.unwrap_or_else(|| layout.x_of(&cur.text, from - cur.start));
    for step in 0..n {
        if forward {
            if row + 1 < cur.starts.len() {
                row += 1;
            } else if folds.display_end(line) + 1 < nlines {
                line = folds.display_end(line) + 1;
                cur = LineRows::new(buf, line, layout);
                row = 0;
            } else if step == 0 {
                return (buf.len(), x, true);
            } else {
                break;
            }
        } else if row > 0 {
            row -= 1;
        } else if line > 0 {
            line = folds.display_start(line - 1);
            cur = LineRows::new(buf, line, layout);
            row = cur.starts.len() - 1;
        } else if step == 0 {
            return (0, x, true);
        } else {
            break;
        }
    }
    let col = layout.col_at_x(&cur.text, row, x);
    let p = (cur.start + col).clamp(cur.start + cur.starts[row], cur.row_last(row));
    (p, x, false)
}
