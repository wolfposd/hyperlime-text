//! Text geometry helpers: columns, words, indentation.

use hl_buffer::Buffer;
use hl_text::{Point, Region};

/// The character class of a char for word motion and `classify`-style
/// queries: word chars are neither whitespace nor in `seps`
/// (`word_separators`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Class {
    /// A word character (not whitespace, not a separator).
    Word,
    /// A separator (`word_separators`) character: punctuation.
    Sep,
    /// Whitespace other than the newline.
    Space,
    /// The newline.
    Newline,
}

/// The class of `c` under the separator set `seps`.
pub fn class_of(c: char, seps: &str) -> Class {
    if c == '\n' {
        Class::Newline
    } else if c.is_whitespace() {
        Class::Space
    } else if seps.contains(c) {
        Class::Sep
    } else {
        Class::Word
    }
}

fn class_at(buf: &Buffer, seps: &str, p: Point) -> Option<Class> {
    buf.char_at(p).map(|c| class_of(c, seps))
}

/// True if the char at `p` is a word char under `seps`.
pub fn is_word_at(buf: &Buffer, seps: &str, p: Point) -> bool {
    class_at(buf, seps, p) == Some(Class::Word)
}

/// Visual column of `pt` with tabs expanded to `tab` stops.
pub fn visual_col(buf: &Buffer, tab: usize, pt: Point) -> usize {
    let tab = tab.max(1);
    let (row, _) = buf.rowcol(pt);
    let start = buf.line_region(row).a;
    let mut col = 0;
    for c in buf.substr(Region::new(start, pt.min(buf.len()))).chars() {
        col += if c == '\t' { tab - col % tab } else { 1 };
    }
    col
}

/// The point on `line` nearest to visual column `target` (not past the line end).
pub(crate) fn point_at_col(buf: &Buffer, tab: usize, line: usize, target: f32) -> Point {
    let tab = tab.max(1);
    let lr = buf.line_region(line);
    let mut col = 0usize;
    let mut pt = lr.a;
    for c in buf.substr(lr).chars() {
        let next = if c == '\t' {
            col + tab - col % tab
        } else {
            col + 1
        };
        if (next as f32) <= target {
            col = next;
            pt += 1;
            continue;
        }
        if c == '\t' && (target - col as f32) * 2.0 > (next - col) as f32 {
            pt += 1;
        }
        break;
    }
    pt
}

/// The first non-blank point of `line` (end of line if it is all blank).
pub(crate) fn indent_end(buf: &Buffer, line: usize) -> Point {
    let lr = buf.line_region(line);
    let n = buf
        .substr(lr)
        .chars()
        .take_while(|c| *c == ' ' || *c == '\t')
        .count();
    lr.a + n
}

pub(crate) fn leading_ws(buf: &Buffer, line: usize) -> String {
    let lr = buf.line_region(line);
    buf.substr(lr)
        .chars()
        .take_while(|c| *c == ' ' || *c == '\t')
        .collect()
}

/// Next word start (`words`, forward).
pub(crate) fn words_forward(buf: &Buffer, seps: &str, mut p: Point) -> Point {
    let len = buf.len();
    let Some(c) = class_at(buf, seps, p) else {
        return len;
    };
    match c {
        Class::Newline => return p + 1,
        Class::Space => {}
        c => {
            while class_at(buf, seps, p) == Some(c) {
                p += 1;
            }
        }
    }
    while class_at(buf, seps, p) == Some(Class::Space) {
        p += 1;
    }
    p
}

/// Previous word start (`words`/`word_ends`, backward).
pub(crate) fn words_backward(buf: &Buffer, seps: &str, mut p: Point) -> Point {
    if p == 0 {
        return 0;
    }
    if class_at(buf, seps, p - 1) == Some(Class::Newline) {
        return p - 1;
    }
    while p > 0 && class_at(buf, seps, p - 1) == Some(Class::Space) {
        p -= 1;
    }
    if p == 0 || class_at(buf, seps, p - 1) == Some(Class::Newline) {
        return p;
    }
    let c = class_at(buf, seps, p - 1);
    while p > 0 && class_at(buf, seps, p - 1) == c {
        p -= 1;
    }
    p
}

/// Next word end (`word_ends`, forward).
pub(crate) fn word_end_forward(buf: &Buffer, seps: &str, mut p: Point) -> Point {
    if class_at(buf, seps, p) == Some(Class::Newline) {
        return p + 1;
    }
    while class_at(buf, seps, p) == Some(Class::Space) {
        p += 1;
    }
    let Some(c) = class_at(buf, seps, p) else {
        return p;
    };
    if c == Class::Newline {
        return p;
    }
    while class_at(buf, seps, p) == Some(c) {
        p += 1;
    }
    p
}

/// The word (run of word chars) touching `p`, if any: the word containing
/// `p`, or the one just before it at a boundary.
pub fn word_at(buf: &Buffer, seps: &str, p: Point) -> Option<Region> {
    let len = buf.len();
    let right = p < len && is_word_at(buf, seps, p);
    let left = p > 0 && is_word_at(buf, seps, p - 1);
    if !right && !left {
        return None;
    }
    let mut s = p;
    while s > 0 && is_word_at(buf, seps, s - 1) {
        s -= 1;
    }
    let mut e = p;
    while e < len && is_word_at(buf, seps, e) {
        e += 1;
    }
    Some(Region::new(s, e))
}
