//! Code folding: the set of folded regions, indentation-based fold
//! detection and the line mapping the renderer needs.
//!
//! # Model
//!
//! A fold hides the text of a [`Region`] `[a, b)` (a character range). The
//! text before `a` and after `b` stays visible, with a marker (`…`, see
//! [`MARKER_CHAR`]) standing in for the hidden text. Folds are kept sorted and
//! disjoint; overlapping folds merge.
//!
//! Folds map through edits ([`Folds::map`]) like any other position, with
//! Sublime's rule that **editing inside a fold unfolds it**: a change that
//! overlaps `[a, b)` (including an insertion strictly inside) removes the
//! fold. An insertion at `a` or before it shifts the fold; an insertion at
//! `b` or after it leaves it alone.
//!
//! # Detection
//!
//! Folding is indentation based (like Sublime's default): a line whose next
//! non-blank line is indented deeper starts a block that ends before the next
//! non-blank line indented at most as deep. The fold hides from the end of the
//! start line to the end of the block's last non-blank line, so a closing
//! bracket line (same indentation as the start) stays visible. See
//! [`foldable_at`].
//!
//! # Lines
//!
//! A [`FoldIndex`] answers line-level questions (which lines are hidden, the
//! visible-line index of a line and back) and a [`DisplayLine`] describes how
//! one *displayed* line is assembled from buffer text and markers (a fold
//! whose end lies on a later line joins that line's remaining text onto the
//! start line).

use hl_buffer::Buffer;
use hl_text::{Change, Point, Region};

/// The character drawn in place of folded text.
pub const MARKER_CHAR: char = '\u{2026}';

/// The character filling an inline gap (see [`Piece::Gap`]): a no-break
/// space, so the gap is blank and never wraps apart.
pub const GAP_CHAR: char = '\u{00A0}';

/// An inline gap: `cells` blank columns shown before the buffer position
/// `at` (an inline phantom's space). Gaps take no buffer text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Gap {
    /// The buffer position the gap sits at.
    pub at: Point,
    /// Its width in columns ([`GAP_CHAR`]s).
    pub cells: usize,
}

/// The set of folded regions of a view. See the [module docs](self).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Folds {
    regions: Vec<Region>,
}

impl Folds {
    /// No folds.
    pub fn new() -> Self {
        Self::default()
    }

    /// Fold `regions` (empty ones are ignored). Overlapping or touching
    /// regions, also with existing folds, merge into one.
    pub fn fold(&mut self, regions: impl IntoIterator<Item = Region>) {
        for r in regions {
            let (a, b) = (r.begin(), r.end());
            if a == b {
                continue;
            }
            let mut merged = Region::new(a, b);
            let mut out: Vec<Region> = Vec::with_capacity(self.regions.len() + 1);
            let mut placed = false;
            for &f in &self.regions {
                if f.end() < merged.begin() {
                    out.push(f);
                } else if f.begin() > merged.end() {
                    if !placed {
                        out.push(merged);
                        placed = true;
                    }
                    out.push(f);
                } else {
                    merged = Region::new(merged.begin().min(f.begin()), merged.end().max(f.end()));
                }
            }
            if !placed {
                out.push(merged);
            }
            self.regions = out;
        }
    }

    /// Remove every fold that touches one of `regions` (an empty region
    /// touches a fold when it lies in or at the edge of it). Returns the
    /// folds that were removed.
    pub fn unfold(&mut self, regions: &[Region]) -> Vec<Region> {
        let mut gone = Vec::new();
        self.regions.retain(|f| {
            let hit = regions
                .iter()
                .any(|r| r.begin() <= f.end() && r.end() >= f.begin());
            if hit {
                gone.push(*f);
            }
            !hit
        });
        gone
    }

    /// Remove all folds, returning them.
    pub fn unfold_all(&mut self) -> Vec<Region> {
        std::mem::take(&mut self.regions)
    }

    /// The folded regions, sorted.
    pub fn folded_regions(&self) -> &[Region] {
        &self.regions
    }

    /// True if there are no folds.
    pub fn is_empty(&self) -> bool {
        self.regions.is_empty()
    }

    /// True if `point` lies strictly inside a fold (so it is hidden). The
    /// edges are visible: `a` is drawn before the marker, `b` after it.
    pub fn is_folded(&self, point: Point) -> bool {
        self.fold_containing(point).is_some()
    }

    /// The fold with `point` strictly inside it.
    pub fn fold_containing(&self, point: Point) -> Option<Region> {
        let i = self.regions.partition_point(|f| f.end() <= point);
        self.regions
            .get(i)
            .copied()
            .filter(|f| f.begin() < point && point < f.end())
    }

    /// Map the folds through one edit (see the [module docs](self)). A fold
    /// the edit touches is removed.
    pub fn map(&mut self, c: &Change) {
        let (p, q) = (c.pos, c.pos + c.removed);
        let delta = c.delta();
        let shift = |x: Point| (x as isize + delta).max(0) as Point;
        self.regions.retain_mut(|f| {
            let (a, b) = (f.begin(), f.end());
            if q <= a {
                // Before the fold (an insertion at `a` too): shift.
                *f = Region::new(shift(a), shift(b));
                true
            } else {
                // After the fold (touching `b` is fine), else it is edited.
                p >= b
            }
        });
    }

    /// Map the folds through `changes` in order.
    pub fn map_all(&mut self, changes: &[Change]) {
        for c in changes {
            self.map(c);
        }
    }
}

// ---- detection ---------------------------------------------------------

/// Indentation width of `line` in columns (tabs to `tab` stops), `None` for
/// a blank line.
pub fn indent_of(buf: &Buffer, tab: usize, line: usize) -> Option<usize> {
    let tab = tab.max(1);
    let mut col = 0;
    for c in buf.substr(buf.line_region(line)).chars() {
        match c {
            ' ' => col += 1,
            '\t' => col += tab - col % tab,
            c if c.is_whitespace() => {}
            _ => return Some(col),
        }
    }
    None
}

/// The first non-blank line after `line`, with its indentation.
fn next_nonblank(buf: &Buffer, tab: usize, line: usize) -> Option<(usize, usize)> {
    (line + 1..buf.line_count()).find_map(|l| indent_of(buf, tab, l).map(|i| (l, i)))
}

/// True if `line` starts a foldable block (its next non-blank line is
/// indented deeper). Cheap: no block scan.
pub fn is_foldable_line(buf: &Buffer, tab: usize, line: usize) -> bool {
    let Some(ind) = indent_of(buf, tab, line) else {
        return false;
    };
    next_nonblank(buf, tab, line).is_some_and(|(_, i)| i > ind)
}

/// The fold of the block starting at `line`, or `None` if `line` does not
/// start one. The region runs from the end of `line` to the end of the
/// block's last non-blank line.
pub fn foldable_at(buf: &Buffer, tab: usize, line: usize) -> Option<Region> {
    let ind = indent_of(buf, tab, line)?;
    let (first, i) = next_nonblank(buf, tab, line)?;
    if i <= ind {
        return None;
    }
    let mut last = first;
    for l in first + 1..buf.line_count() {
        match indent_of(buf, tab, l) {
            None => {}
            Some(i) if i > ind => last = l,
            Some(_) => break,
        }
    }
    Some(Region::new(
        buf.line_region(line).b,
        buf.line_region(last).b,
    ))
}

/// The nearest block (starting above `line`) that contains `line`.
pub fn enclosing_foldable(buf: &Buffer, tab: usize, line: usize) -> Option<Region> {
    let at = buf.line_region(line).b;
    let ind = indent_of(buf, tab, line);
    (0..line).rev().find_map(|l| {
        let li = indent_of(buf, tab, l)?;
        if ind.is_some_and(|i| li >= i) {
            return None;
        }
        foldable_at(buf, tab, l).filter(|r| r.end() >= at)
    })
}

/// All blocks of nesting level `level` (1 = top-level blocks, 2 = blocks
/// directly inside those, ...).
pub fn regions_by_level(buf: &Buffer, tab: usize, level: usize) -> Vec<Region> {
    let mut out = Vec::new();
    // End lines of the foldable blocks enclosing the current line.
    let mut stack: Vec<usize> = Vec::new();
    for l in 0..buf.line_count() {
        while stack.last().is_some_and(|&e| e < l) {
            stack.pop();
        }
        if let Some(r) = foldable_at(buf, tab, l) {
            if stack.len() + 1 == level {
                out.push(r);
            }
            stack.push(buf.line_of(r.end()));
        }
    }
    out
}

// ---- lines ---------------------------------------------------------------

/// Which buffer lines are hidden by folds, with the mappings between buffer
/// lines and visible (displayed) lines. Built from the current folds with
/// [`FoldIndex::new`] (cheap: one entry per fold).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FoldIndex {
    /// Inclusive ranges of hidden lines, sorted and non-adjacent.
    hidden: Vec<(usize, usize)>,
}

impl FoldIndex {
    /// The hidden lines of `folds` in `buf`: every line after a fold's start
    /// line up to and including its end line. (The end line's remaining
    /// text, if any, shows on the start line.)
    pub fn new(buf: &Buffer, folds: &Folds) -> Self {
        let mut hidden: Vec<(usize, usize)> = Vec::new();
        for f in folds.folded_regions() {
            let (s, e) = (buf.line_of(f.begin()), buf.line_of(f.end()));
            if e <= s {
                continue;
            }
            match hidden.last_mut() {
                Some(last) if s < last.1 + 1 => last.1 = last.1.max(e),
                _ => hidden.push((s + 1, e)),
            }
        }
        Self { hidden }
    }

    /// True if no line is hidden.
    pub fn is_empty(&self) -> bool {
        self.hidden.is_empty()
    }

    fn interval_of(&self, line: usize) -> Option<(usize, usize)> {
        let i = self.hidden.partition_point(|&(_, e)| e < line);
        self.hidden.get(i).copied().filter(|&(s, _)| s <= line)
    }

    /// True if `line` is hidden (it is part of a displayed line that starts
    /// above it).
    pub fn is_hidden(&self, line: usize) -> bool {
        self.interval_of(line).is_some()
    }

    /// True if `line` is the last line of a hidden stretch (its remaining
    /// text, after a fold, shows on the start line).
    pub fn is_hidden_end(&self, line: usize) -> bool {
        self.interval_of(line).is_some_and(|(_, e)| e == line)
    }

    /// The first line of the displayed line `line` belongs to.
    pub fn display_start(&self, line: usize) -> usize {
        self.interval_of(line).map_or(line, |(s, _)| s - 1)
    }

    /// The last buffer line shown as part of the displayed line starting at
    /// (or containing) `line`.
    pub fn display_end(&self, line: usize) -> usize {
        let start = self.display_start(line);
        self.interval_of(start + 1)
            .filter(|&(s, _)| s == start + 1)
            .map_or(start, |(_, e)| e)
    }

    /// Number of visible (displayed) lines among `line_count` buffer lines.
    pub fn visible_count(&self, line_count: usize) -> usize {
        let hidden: usize = self
            .hidden
            .iter()
            .filter(|&&(s, _)| s < line_count)
            .map(|&(s, e)| e.min(line_count - 1) + 1 - s)
            .sum();
        line_count.saturating_sub(hidden).max(1)
    }

    /// Index of the displayed line holding buffer line `line` among the
    /// visible lines (0-based).
    pub fn visible_index(&self, line: usize) -> usize {
        let d = self.display_start(line);
        let hidden: usize = self
            .hidden
            .iter()
            .take_while(|&&(s, _)| s < d)
            .map(|&(s, e)| e + 1 - s)
            .sum();
        d - hidden
    }

    /// The buffer line starting the `v`-th visible line (the inverse of
    /// [`visible_index`](Self::visible_index)).
    pub fn line_at_visible(&self, v: usize) -> usize {
        let mut line = v;
        for &(s, e) in &self.hidden {
            if line >= s {
                line += e + 1 - s;
            } else {
                break;
            }
        }
        line
    }
}

/// One piece of a displayed line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Piece {
    /// Buffer text within one line (never contains a newline).
    Text(Region),
    /// A fold, drawn as one [`MARKER_CHAR`].
    Marker(Region),
    /// An inline gap, drawn as `cells` [`GAP_CHAR`]s. A caret at `at` is
    /// drawn before the gap (text typed there goes before it), the text at
    /// `at` after it.
    Gap(Gap),
}

impl Piece {
    /// Displayed columns the piece takes.
    pub fn width(&self) -> usize {
        match self {
            Piece::Text(r) => r.size(),
            Piece::Marker(_) => 1,
            Piece::Gap(g) => g.cells,
        }
    }
}

/// How one displayed line is assembled: buffer text interleaved with fold
/// markers. Displayed columns are char offsets in [`text`](Self::text).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DisplayLine {
    /// The buffer line the displayed line starts at.
    pub line: usize,
    /// The last buffer line contributing text.
    pub end_line: usize,
    /// The pieces, in order.
    pub pieces: Vec<Piece>,
}

impl DisplayLine {
    /// The displayed line starting at buffer line `line` (which must not be
    /// hidden; use [`FoldIndex::display_start`] first).
    pub fn new(buf: &Buffer, folds: &Folds, line: usize) -> Self {
        Self::with_gaps(buf, folds, &[], line)
    }

    /// [`new`](Self::new) with inline `gaps` (sorted by position) spliced
    /// in. Gaps hidden by a fold are left out.
    pub fn with_gaps(buf: &Buffer, folds: &Folds, gaps: &[Gap], line: usize) -> Self {
        let mut dl = Self::folds_only(buf, folds, line);
        if gaps.is_empty() {
            return dl;
        }
        let (start, end) = (buf.line_region(line).a, buf.line_region(dl.end_line).b);
        let lo = gaps.partition_point(|g| g.at < start);
        let mut pieces = Vec::with_capacity(dl.pieces.len() + 2);
        let mut gi = lo;
        for p in dl.pieces.drain(..) {
            let Piece::Text(r) = p else {
                pieces.push(p);
                continue;
            };
            let mut pos = r.begin();
            while let Some(g) = gaps.get(gi).filter(|g| g.at <= r.end() && g.at <= end) {
                if g.at < pos {
                    // Inside a fold (or before this piece): hidden.
                    gi += 1;
                    continue;
                }
                if g.at > pos {
                    pieces.push(Piece::Text(Region::new(pos, g.at)));
                    pos = g.at;
                }
                if g.cells > 0 {
                    pieces.push(Piece::Gap(*g));
                }
                gi += 1;
            }
            if pos < r.end() || r.is_empty() {
                pieces.push(Piece::Text(Region::new(pos, r.end())));
            }
        }
        dl.pieces = pieces;
        dl
    }

    fn folds_only(buf: &Buffer, folds: &Folds, line: usize) -> Self {
        let lr = buf.line_region(line);
        let fs = folds.folded_regions();
        let mut i = fs.partition_point(|f| f.begin() < lr.a);
        let mut pos = lr.a;
        let mut end_line = line;
        let mut pieces = Vec::new();
        loop {
            let end = buf.line_region(end_line).b;
            match fs.get(i) {
                Some(f) if f.begin() <= end => {
                    if f.begin() > pos {
                        pieces.push(Piece::Text(Region::new(pos, f.begin())));
                    }
                    pieces.push(Piece::Marker(*f));
                    pos = f.end();
                    end_line = end_line.max(buf.line_of(f.end()));
                    i += 1;
                }
                _ => {
                    let end = buf.line_region(end_line).b;
                    if pos < end || pieces.is_empty() {
                        pieces.push(Piece::Text(Region::new(pos.min(end), end)));
                    }
                    break;
                }
            }
        }
        Self {
            line,
            end_line,
            pieces,
        }
    }

    /// True if the line contains a fold marker.
    pub fn has_markers(&self) -> bool {
        self.pieces.iter().any(|p| matches!(p, Piece::Marker(_)))
    }

    /// True if the line is plain buffer text (no markers, no gaps).
    pub fn is_plain(&self) -> bool {
        self.pieces.iter().all(|p| matches!(p, Piece::Text(_)))
    }

    /// The displayed column of every gap, with the gap.
    pub fn gaps(&self) -> Vec<(usize, Gap)> {
        let mut off = 0;
        let mut out = Vec::new();
        for p in &self.pieces {
            if let Piece::Gap(g) = p {
                out.push((off, *g));
            }
            off += p.width();
        }
        out
    }

    /// The displayed text (markers as [`MARKER_CHAR`]).
    pub fn text(&self, buf: &Buffer) -> String {
        let mut s = String::new();
        for p in &self.pieces {
            match p {
                Piece::Text(r) => s.push_str(&buf.substr(*r)),
                Piece::Marker(_) => s.push(MARKER_CHAR),
                Piece::Gap(g) => s.extend(std::iter::repeat_n(GAP_CHAR, g.cells)),
            }
        }
        s
    }

    /// Length of the displayed text in chars.
    pub fn len(&self) -> usize {
        self.pieces.iter().map(Piece::width).sum()
    }

    /// True if the displayed text is empty.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Displayed column of the buffer position `pos`. The edges of a fold
    /// map before (`a`) and after (`b`) its marker; positions inside map to
    /// the marker's column.
    pub fn col_of(&self, pos: Point) -> usize {
        let mut off = 0;
        for p in &self.pieces {
            match p {
                Piece::Text(r) => {
                    if r.begin() <= pos && pos <= r.end() {
                        return off + pos - r.begin();
                    }
                    off += r.size();
                }
                Piece::Marker(f) => {
                    if pos <= f.begin() || pos < f.end() {
                        return off;
                    }
                    if pos == f.end() {
                        return off + 1;
                    }
                    off += 1;
                }
                // A position at the gap was answered by the text before it
                // (or here, when the gap starts the line): before the gap.
                Piece::Gap(g) => {
                    if pos <= g.at {
                        return off;
                    }
                    off += g.cells;
                }
            }
        }
        off
    }

    /// The buffer position of displayed column `col`; the marker's two
    /// edges map to the fold's start and end.
    pub fn pos_of(&self, col: usize) -> Point {
        let mut off = 0;
        let mut last = 0;
        for p in &self.pieces {
            match p {
                Piece::Text(r) => {
                    if col <= off + r.size() {
                        return r.begin() + col - off;
                    }
                    off += r.size();
                    last = r.end();
                }
                Piece::Marker(f) => {
                    if col <= off {
                        return f.begin();
                    }
                    if col == off + 1 {
                        return f.end();
                    }
                    off += 1;
                    last = f.end();
                }
                // Every column of a gap is its position.
                Piece::Gap(g) => {
                    if col <= off + g.cells {
                        return g.at;
                    }
                    off += g.cells;
                    last = g.at;
                }
            }
        }
        last
    }

    /// The displayed column and fold of every marker.
    pub fn markers(&self) -> Vec<(usize, Region)> {
        let mut off = 0;
        let mut out = Vec::new();
        for p in &self.pieces {
            match p {
                Piece::Text(r) => off += r.size(),
                Piece::Marker(f) => {
                    out.push((off, *f));
                    off += 1;
                }
                Piece::Gap(g) => off += g.cells,
            }
        }
        out
    }
}
