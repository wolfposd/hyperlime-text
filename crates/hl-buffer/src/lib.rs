//! Rope-backed text buffer for Hyperlime.
//!
//! The buffer is addressed in **character offsets** ([`hl_text::Point`]) and
//! always stores `\n` as its only line break; other line endings are
//! normalised on the way in (see [`Buffer::insert`] and the [`io`] module).
//! Every edit is recorded as an [`hl_text::Change`] so that positions recorded
//! earlier can be mapped forward with [`Buffer::transform_point`].

#![warn(missing_docs)]

pub mod io;

use std::borrow::Cow;
use std::sync::Arc;

use hl_text::{Bias, Change, Point, Region, map_point_through, map_region_through};
use ropey::Rope;

/// Convert `\r\n` and lone `\r` to `\n`. Borrows when there is nothing to do.
pub fn normalize_newlines(s: &str) -> Cow<'_, str> {
    if !s.as_bytes().contains(&b'\r') {
        return Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            out.push('\n');
        } else {
            out.push(c);
        }
    }
    Cow::Owned(out)
}

/// Read-only line access to some text; what a background consumer such as
/// the syntax highlighter needs. Implemented by [`Buffer`] and
/// [`BufferSnapshot`].
pub trait LineSource {
    /// Number of lines (`count('\n') + 1`).
    fn line_count(&self) -> usize;
    /// Zero-based line containing `pt` (clamped to the text).
    fn line_of(&self, pt: Point) -> usize;
    /// Line `line` (clamped) including its trailing newline, if any.
    fn full_line_region(&self, line: usize) -> Region;
    /// The text covered by `region` (clamped, direction ignored).
    fn substr(&self, region: Region) -> String;
}

fn rope_full_line_region(rope: &Rope, line: usize) -> Region {
    let lines = rope.len_lines();
    let line = line.min(lines - 1);
    let start = rope.line_to_char(line);
    let end = if line + 1 < lines {
        rope.line_to_char(line + 1)
    } else {
        rope.len_chars()
    };
    Region::new(start, end)
}

fn rope_substr(rope: &Rope, r: Region) -> String {
    let len = rope.len_chars();
    rope.slice(r.begin().min(len)..r.end().min(len)).to_string()
}

/// An immutable, cheap-to-take copy of a [`Buffer`]'s text (the rope is
/// shared copy-on-write, so [`Buffer::snapshot`] is O(1)). It is `Send` and
/// `Sync`, so it can be handed to a worker thread while the buffer keeps
/// changing. [`version`](Self::version) is the buffer's
/// [`change_count`](Buffer::change_count) when the snapshot was taken.
#[derive(Clone, Debug, Default)]
pub struct BufferSnapshot {
    rope: Rope,
    version: u64,
}

impl BufferSnapshot {
    /// The buffer's change count at snapshot time.
    pub fn version(&self) -> u64 {
        self.version
    }

    /// Length in chars.
    pub fn len(&self) -> usize {
        self.rope.len_chars()
    }

    /// True if the snapshot holds no text.
    pub fn is_empty(&self) -> bool {
        self.rope.len_chars() == 0
    }

    /// The whole text as a `String`.
    pub fn text(&self) -> String {
        self.rope.to_string()
    }

    /// Applies `change` (inserting `text`) to the snapshot, as the buffer
    /// did; the version goes up by one. Used to replay a buffer's log.
    pub fn apply(&mut self, change: Change, text: &str) {
        let len = self.rope.len_chars();
        let a = change.pos.min(len);
        let b = (change.pos + change.removed).min(len);
        if b > a {
            self.rope.remove(a..b);
        }
        if !text.is_empty() {
            self.rope.insert(a, text);
        }
        self.version += 1;
    }

    /// The text of `a..b` (clamped).
    pub fn substr_range(&self, a: Point, b: Point) -> String {
        rope_substr(&self.rope, Region::new(a, b))
    }

    /// `(row, column in chars, column in UTF-16 units, column in UTF-8
    /// bytes)` of `pt` (clamped).
    pub fn position(&self, pt: Point) -> (usize, usize, usize, usize) {
        let pt = pt.min(self.rope.len_chars());
        let row = self.rope.char_to_line(pt);
        let start = self.rope.line_to_char(row);
        let head = self.rope.slice(start..pt);
        (
            row,
            pt - start,
            head.chars().map(char::len_utf16).sum(),
            head.len_bytes(),
        )
    }

    /// Line `line` (clamped) without its trailing newline.
    pub fn line_region(&self, line: usize) -> Region {
        let full = rope_full_line_region(&self.rope, line);
        if full.b > full.a && self.rope.char(full.b - 1) == '\n' {
            Region::new(full.a, full.b - 1)
        } else {
            full
        }
    }
}

impl LineSource for BufferSnapshot {
    fn line_count(&self) -> usize {
        self.rope.len_lines()
    }
    fn line_of(&self, pt: Point) -> usize {
        self.rope.char_to_line(pt.min(self.rope.len_chars()))
    }
    fn full_line_region(&self, line: usize) -> Region {
        rope_full_line_region(&self.rope, line)
    }
    fn substr(&self, region: Region) -> String {
        rope_substr(&self.rope, region)
    }
}

impl LineSource for Buffer {
    fn line_count(&self) -> usize {
        Buffer::line_count(self)
    }
    fn line_of(&self, pt: Point) -> usize {
        Buffer::line_of(self, pt)
    }
    fn full_line_region(&self, line: usize) -> Region {
        Buffer::full_line_region(self, line)
    }
    fn substr(&self, region: Region) -> String {
        Buffer::substr(self, region)
    }
}

/// A text buffer: a rope of chars plus a log of the edits applied to it.
#[derive(Clone, Debug, Default)]
pub struct Buffer {
    rope: Rope,
    log: Vec<Change>,
    /// The text each logged change inserted (parallel to `log`).
    inserted: Vec<Arc<str>>,
}

impl Buffer {
    /// An empty buffer.
    pub fn new() -> Self {
        Self::default()
    }

    /// A buffer holding `text`, with `\r\n` / `\r` normalised to `\n`.
    /// The change log starts empty.
    #[allow(clippy::should_implement_trait)] // infallible; mirrors `Rope::from_str`
    pub fn from_str(text: &str) -> Self {
        let text = normalize_newlines(text);
        Self {
            rope: Rope::from_str(&text),
            log: Vec::new(),
            inserted: Vec::new(),
        }
    }

    /// Length in chars.
    pub fn len(&self) -> usize {
        self.rope.len_chars()
    }

    /// True if the buffer holds no text.
    pub fn is_empty(&self) -> bool {
        self.rope.len_chars() == 0
    }

    /// The whole text as a `String`.
    pub fn text(&self) -> String {
        self.rope.to_string()
    }

    /// The text covered by `region` (clamped to the buffer, direction ignored).
    pub fn substr(&self, region: Region) -> String {
        rope_substr(&self.rope, region)
    }

    /// An O(1) immutable copy of the current text, for reading on another
    /// thread. Later edits do not affect it.
    pub fn snapshot(&self) -> BufferSnapshot {
        BufferSnapshot {
            rope: self.rope.clone(),
            version: self.change_count(),
        }
    }

    /// The char at `pt`, or `None` if `pt >= len()`.
    pub fn char_at(&self, pt: Point) -> Option<char> {
        self.rope.get_char(pt)
    }

    /// Iterate the whole text as `&str` chunks without allocating.
    pub fn chunks(&self) -> impl Iterator<Item = &str> {
        self.rope.chunks()
    }

    /// Iterate the text of `region` (clamped) as `&str` chunks without allocating.
    pub fn chunks_in(&self, region: Region) -> impl Iterator<Item = &str> {
        let (a, b) = self.clamp_region(region);
        self.rope.slice(a..b).chunks()
    }

    fn clamp_region(&self, r: Region) -> (usize, usize) {
        let len = self.len();
        (r.begin().min(len), r.end().min(len))
    }

    // ---- editing ----

    /// Insert `text` at `pos` (clamped). `\r\n` and `\r` in `text` become `\n`,
    /// and the returned change counts the chars actually stored.
    pub fn insert(&mut self, pos: Point, text: &str) -> Change {
        self.replace(Region::point(pos), text)
    }

    /// Remove the text in `region` (clamped, direction ignored).
    pub fn erase(&mut self, region: Region) -> Change {
        self.replace(region, "")
    }

    /// Replace `region` (clamped) with `text`. A replacement that removes and
    /// inserts nothing is a no-op: it returns an empty change and is not logged.
    pub fn replace(&mut self, region: Region, text: &str) -> Change {
        let (a, b) = self.clamp_region(region);
        let text = normalize_newlines(text);
        let inserted = text.chars().count();
        let change = Change::replace(a, b - a, inserted);
        if change.removed == 0 && change.inserted == 0 {
            return change;
        }
        if b > a {
            self.rope.remove(a..b);
        }
        if inserted > 0 {
            self.rope.insert(a, &text);
        }
        self.log.push(change);
        self.inserted.push(Arc::from(text.as_ref()));
        change
    }

    // ---- change tracking ----

    /// Number of non-noop edits applied so far.
    pub fn change_count(&self) -> u64 {
        self.log.len() as u64
    }

    /// The edits made after the buffer was at `count` (empty if `count` is
    /// current or in the future).
    pub fn changes_since(&self, count: u64) -> &[Change] {
        let start = usize::try_from(count)
            .unwrap_or(usize::MAX)
            .min(self.log.len());
        &self.log[start..]
    }

    /// The texts inserted by [`changes_since(count)`](Self::changes_since),
    /// one per change.
    pub fn inserted_since(&self, count: u64) -> &[Arc<str>] {
        let start = usize::try_from(count)
            .unwrap_or(usize::MAX)
            .min(self.inserted.len());
        &self.inserted[start..]
    }

    /// Map a point recorded at `from_count` to the current text.
    pub fn transform_point(&self, pt: Point, from_count: u64, bias: Bias) -> Point {
        map_point_through(pt, self.changes_since(from_count), bias)
    }

    /// Map a region recorded at `from_count` to the current text.
    pub fn transform_region(&self, region: Region, from_count: u64) -> Region {
        map_region_through(region, self.changes_since(from_count))
    }

    // ---- lines ----

    /// Number of lines; an empty buffer and a trailing `\n` each leave a final
    /// empty line, so this is `count('\n') + 1`.
    pub fn line_count(&self) -> usize {
        self.rope.len_lines()
    }

    /// Zero-based line containing `pt` (clamped to the buffer).
    pub fn line_of(&self, pt: Point) -> usize {
        self.rope.char_to_line(pt.min(self.len()))
    }

    /// Line `line` (clamped to the last line) without its trailing newline.
    pub fn line_region(&self, line: usize) -> Region {
        let full = self.full_line_region(line);
        let end = full.b;
        if end > full.a && self.rope.char(end - 1) == '\n' {
            Region::new(full.a, end - 1)
        } else {
            full
        }
    }

    /// Line `line` (clamped to the last line) including its trailing newline, if any.
    pub fn full_line_region(&self, line: usize) -> Region {
        rope_full_line_region(&self.rope, line)
    }

    /// `(row, col)` of `pt` (clamped), with `col` in chars.
    pub fn rowcol(&self, pt: Point) -> (usize, usize) {
        let pt = pt.min(self.len());
        let row = self.rope.char_to_line(pt);
        (row, pt - self.rope.line_to_char(row))
    }

    /// The point at `(row, col)`. `row` clamps to the last line and `col`
    /// clamps to the end of that line (before its newline).
    pub fn text_point(&self, row: usize, col: usize) -> Point {
        let line = self.line_region(row);
        line.a + col.min(line.size())
    }
}

impl From<&str> for Buffer {
    fn from(s: &str) -> Self {
        Buffer::from_str(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_is_frozen_and_matches() {
        let mut b = Buffer::from_str("ab\ncde\n");
        let s = b.snapshot();
        assert_eq!(s.version(), 0);
        b.insert(0, "zz\n");
        b.erase(Region::new(4, 6));
        assert_eq!(s.text(), "ab\ncde\n");
        assert_eq!(s.line_count(), 3);
        assert_eq!(s.line_region(1), Region::new(3, 6));
        assert_eq!(LineSource::full_line_region(&s, 1), Region::new(3, 7));
        assert_eq!(LineSource::substr(&s, Region::new(3, 7)), "cde\n");
        assert_eq!(LineSource::line_of(&s, 4), 1);
        let s2 = b.snapshot();
        assert_eq!(s2.version(), 2);
        assert_eq!(s2.text(), b.text());
        for l in 0..s2.line_count() {
            assert_eq!(LineSource::full_line_region(&s2, l), b.full_line_region(l));
        }
    }

    #[test]
    fn empty_buffer() {
        let b = Buffer::new();
        assert!(b.is_empty());
        assert_eq!(b.len(), 0);
        assert_eq!(b.line_count(), 1);
        assert_eq!(b.line_region(0), Region::point(0));
        assert_eq!(b.rowcol(5), (0, 0));
        assert_eq!(b.text_point(3, 3), 0);
        assert_eq!(b.char_at(0), None);
        assert_eq!(b.text(), "");
    }

    #[test]
    fn multibyte_offsets_are_chars() {
        let b = Buffer::from_str("é😀漢\nx");
        assert_eq!(b.len(), 5);
        assert_eq!(b.char_at(1), Some('😀'));
        assert_eq!(b.char_at(2), Some('漢'));
        assert_eq!(b.substr(Region::new(1, 3)), "😀漢");
        assert_eq!(b.rowcol(4), (1, 0));
        assert_eq!(b.rowcol(2), (0, 2));
        assert_eq!(b.text_point(0, 99), 3);
    }

    #[test]
    fn substr_clamps_and_ignores_direction() {
        let b = Buffer::from_str("hello");
        assert_eq!(b.substr(Region::new(4, 1)), "ell");
        assert_eq!(b.substr(Region::new(3, 100)), "lo");
        assert_eq!(b.substr(Region::new(50, 100)), "");
    }

    #[test]
    fn chunks_cover_text() {
        let b = Buffer::from_str(&"ab\n".repeat(5000));
        let s: String = b.chunks().collect();
        assert_eq!(s, b.text());
        let s: String = b.chunks_in(Region::new(10, 2)).collect();
        assert_eq!(s, b.substr(Region::new(2, 10)));
    }

    #[test]
    fn insert_erase_replace() {
        let mut b = Buffer::from_str("héllo");
        assert_eq!(b.insert(1, "XY"), Change::insert(1, 2));
        assert_eq!(b.text(), "hXYéllo");
        assert_eq!(b.erase(Region::new(4, 1)), Change::delete(1, 3));
        assert_eq!(b.text(), "hllo");
        assert_eq!(b.replace(Region::new(1, 3), "😀"), Change::replace(1, 2, 1));
        assert_eq!(b.text(), "h😀o");
        assert_eq!(b.change_count(), 3);
    }

    #[test]
    fn out_of_range_clamps() {
        let mut b = Buffer::from_str("abc");
        assert_eq!(b.insert(100, "d"), Change::insert(3, 1));
        assert_eq!(b.erase(Region::new(2, 100)), Change::delete(2, 2));
        assert_eq!(b.text(), "ab");
        assert_eq!(b.erase(Region::new(10, 20)), Change::delete(2, 0));
        assert_eq!(b.change_count(), 2);
    }

    #[test]
    fn noops_are_not_logged() {
        let mut b = Buffer::from_str("abc");
        b.insert(1, "");
        b.erase(Region::point(2));
        b.replace(Region::point(0), "");
        assert_eq!(b.change_count(), 0);
        assert!(b.changes_since(0).is_empty());
    }

    #[test]
    fn inserted_crlf_is_normalised() {
        let mut b = Buffer::new();
        let c = b.insert(0, "a\r\nb\rc");
        assert_eq!(c, Change::insert(0, 5));
        assert_eq!(b.text(), "a\nb\nc");
        assert_eq!(b.line_count(), 3);
    }

    #[test]
    fn from_str_normalises() {
        assert_eq!(Buffer::from_str("a\r\nb\rc\nd").text(), "a\nb\nc\nd");
        assert_eq!(Buffer::from_str("\r").text(), "\n");
        assert_eq!(Buffer::from_str("a\r\r\nb").text(), "a\n\nb");
    }

    #[test]
    fn only_lf_is_a_line_break() {
        let b = Buffer::from_str("a\u{2028}b\u{85}c\u{b}d\u{c}e");
        assert_eq!(b.line_count(), 1);
        let b = Buffer::from_str("a\nb");
        assert_eq!(b.line_count(), 2);
    }

    #[test]
    fn change_log_and_transform() {
        let mut b = Buffer::from_str("0123456789");
        let c0 = b.change_count();
        b.insert(5, "abc"); // marker at 5
        let c1 = b.change_count();
        b.erase(Region::new(0, 2));
        assert_eq!(b.changes_since(c0).len(), 2);
        assert_eq!(b.changes_since(c1).len(), 1);
        assert!(b.changes_since(99).is_empty());
        assert_eq!(b.transform_point(5, c0, Bias::Before), 3);
        assert_eq!(b.transform_point(5, c0, Bias::After), 6);
        assert_eq!(b.transform_point(8, c1, Bias::After), 6);
        assert_eq!(b.transform_region(Region::new(3, 7), c0), Region::new(1, 8));
    }

    #[test]
    fn lines_last_without_newline() {
        let b = Buffer::from_str("ab\ncde");
        assert_eq!(b.line_count(), 2);
        assert_eq!(b.line_region(0), Region::new(0, 2));
        assert_eq!(b.full_line_region(0), Region::new(0, 3));
        assert_eq!(b.line_region(1), Region::new(3, 6));
        assert_eq!(b.full_line_region(1), Region::new(3, 6));
        assert_eq!(b.line_region(9), Region::new(3, 6));
        assert_eq!(b.line_of(2), 0);
        assert_eq!(b.line_of(3), 1);
        assert_eq!(b.line_of(999), 1);
    }

    #[test]
    fn lines_trailing_newline_and_blank_lines() {
        let b = Buffer::from_str("a\n\nb\n");
        assert_eq!(b.line_count(), 4);
        assert_eq!(b.line_region(1), Region::new(2, 2));
        assert_eq!(b.full_line_region(1), Region::new(2, 3));
        assert_eq!(b.line_region(3), Region::new(5, 5));
        assert_eq!(b.rowcol(5), (3, 0));
        assert_eq!(b.text_point(3, 0), 5);
        assert_eq!(b.text_point(1, 4), 2);
        assert_eq!(b.text_point(0, 1), 1);
        assert_eq!(b.text_point(0, 5), 1);
    }
}

#[cfg(test)]
mod replay_tests {
    use super::*;

    #[test]
    fn snapshot_replays_the_log_with_inserted_texts() {
        let mut b = Buffer::from_str("ab\ncd");
        let mut snap = b.snapshot();
        let from = b.change_count();
        b.replace(Region::new(1, 1), "X\u{1F600}");
        b.replace(Region::new(4, 6), "");
        let changes = b.changes_since(from).to_vec();
        let texts = b.inserted_since(from).to_vec();
        assert_eq!(texts.len(), 2);
        assert_eq!(&*texts[0], "X\u{1F600}");
        assert_eq!(snap.position(3), (1, 0, 0, 0));
        for (c, t) in changes.iter().zip(&texts) {
            snap.apply(*c, t);
        }
        assert_eq!(snap.text(), b.text());
        assert_eq!(snap.position(3), (0, 3, 4, 6));
    }
}
