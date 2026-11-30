//! Shared primitive text types for Hyperlime.
//!
//! All positions are **character offsets** (Unicode scalar values), matching the
//! Sublime Text plugin API, where a "point" is an index into the buffer's chars.
//! Byte offsets and UTF-16 offsets are conversions done at the edges
//! (rendering, LSP), never stored in these types.

#![warn(missing_docs)]

use std::fmt;

/// A position in a buffer, in characters from the start.
pub type Point = usize;

/// A span of text between an anchor `a` and a caret `b`.
///
/// `a` may be greater than `b` (a "reversed" region, e.g. a selection made
/// by dragging backwards). An empty region (`a == b`) is a plain cursor.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Region {
    /// The anchor: the end that stays put when extending a selection.
    pub a: Point,
    /// The caret: the end that moves.
    pub b: Point,
}

impl Region {
    /// A region from anchor `a` to caret `b`.
    pub const fn new(a: Point, b: Point) -> Self {
        Self { a, b }
    }

    /// An empty region (cursor) at `pt`.
    pub const fn point(pt: Point) -> Self {
        Self { a: pt, b: pt }
    }

    /// The smaller of `a` and `b`.
    pub fn begin(&self) -> Point {
        self.a.min(self.b)
    }

    /// The larger of `a` and `b`.
    pub fn end(&self) -> Point {
        self.a.max(self.b)
    }

    /// Number of characters covered.
    pub fn size(&self) -> usize {
        self.end() - self.begin()
    }

    /// True if `a == b`.
    pub fn is_empty(&self) -> bool {
        self.a == self.b
    }

    /// True if `a > b`.
    pub fn is_reversed(&self) -> bool {
        self.a > self.b
    }

    /// True if `pt` lies within `[begin, end]` (both ends inclusive, as in Sublime).
    pub fn contains(&self, pt: Point) -> bool {
        self.begin() <= pt && pt <= self.end()
    }

    /// True if `other` lies entirely within this region.
    pub fn contains_region(&self, other: &Region) -> bool {
        self.begin() <= other.begin() && other.end() <= self.end()
    }

    /// The smallest region covering both. Keeps this region's direction.
    pub fn cover(&self, other: &Region) -> Region {
        let begin = self.begin().min(other.begin());
        let end = self.end().max(other.end());
        if self.is_reversed() {
            Region::new(end, begin)
        } else {
            Region::new(begin, end)
        }
    }

    /// The overlapping part of two regions, or `None` if they share no
    /// interior characters. The result is never reversed.
    pub fn intersection(&self, other: &Region) -> Option<Region> {
        let begin = self.begin().max(other.begin());
        let end = self.end().min(other.end());
        (begin < end).then(|| Region::new(begin, end))
    }

    /// True if the regions share interior characters, or are identical.
    /// Regions that merely touch (`[0,5]` and `[5,9]`) do not intersect.
    pub fn intersects(&self, other: &Region) -> bool {
        (self.begin() == other.begin() && self.end() == other.end())
            || self.intersection(other).is_some()
    }

    /// Map both ends through a change. See [`Region::map`] for the bias rules.
    pub fn map(&self, change: &Change) -> Region {
        if self.is_empty() {
            return Region::point(change.map_point(self.a, Bias::After));
        }
        // Text inserted exactly at either edge of a non-empty region stays outside it.
        let (begin_bias, end_bias) = (Bias::After, Bias::Before);
        let begin = change.map_point(self.begin(), begin_bias);
        let end = change.map_point(self.end(), end_bias).max(begin);
        if self.is_reversed() {
            Region::new(end, begin)
        } else {
            Region::new(begin, end)
        }
    }
}

impl fmt::Debug for Region {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Region({}, {})", self.a, self.b)
    }
}

impl From<(Point, Point)> for Region {
    fn from((a, b): (Point, Point)) -> Self {
        Region::new(a, b)
    }
}

impl From<std::ops::Range<Point>> for Region {
    fn from(r: std::ops::Range<Point>) -> Self {
        Region::new(r.start, r.end)
    }
}

/// Which side a point sticks to when text is inserted exactly at it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bias {
    /// Stay before the inserted text.
    Before,
    /// Move to after the inserted text.
    After,
}

/// One primitive edit: at `pos`, `removed` chars were deleted and `inserted`
/// chars were inserted in their place. This is the unit that buffers report,
/// selections and regions are mapped through, and undo stores (with the text).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Change {
    /// Start of the edit, in the text *before* the change.
    pub pos: Point,
    /// Number of chars removed starting at `pos`.
    pub removed: usize,
    /// Number of chars inserted at `pos`.
    pub inserted: usize,
}

impl Change {
    /// A pure insertion of `len` chars at `pos`.
    pub const fn insert(pos: Point, len: usize) -> Self {
        Self {
            pos,
            removed: 0,
            inserted: len,
        }
    }

    /// A pure deletion of `len` chars at `pos`.
    pub const fn delete(pos: Point, len: usize) -> Self {
        Self {
            pos,
            removed: len,
            inserted: 0,
        }
    }

    /// A replacement of `removed` chars at `pos` with `inserted` chars.
    pub const fn replace(pos: Point, removed: usize, inserted: usize) -> Self {
        Self {
            pos,
            removed,
            inserted,
        }
    }

    /// The replaced span in the text before the change.
    pub fn old_range(&self) -> std::ops::Range<Point> {
        self.pos..self.pos + self.removed
    }

    /// The inserted span in the text after the change.
    pub fn new_range(&self) -> std::ops::Range<Point> {
        self.pos..self.pos + self.inserted
    }

    /// Length difference (new minus old).
    pub fn delta(&self) -> isize {
        self.inserted as isize - self.removed as isize
    }

    /// The change that undoes this one (as positions; text is the caller's job).
    pub fn inverse(&self) -> Change {
        Change {
            pos: self.pos,
            removed: self.inserted,
            inserted: self.removed,
        }
    }

    /// Map a point in the old text to the new text.
    ///
    /// - Points before `pos` are unchanged.
    /// - Points after the removed span shift by [`delta`](Self::delta).
    /// - Points strictly inside the removed span collapse to the start of the
    ///   inserted text ([`Bias::Before`]) or its end ([`Bias::After`]).
    /// - A point exactly at `pos` stays at `pos`, except that a pure insertion
    ///   with [`Bias::After`] pushes it past the inserted text.
    /// - A point exactly at the end of a non-empty removed span maps to the end
    ///   of the inserted text.
    pub fn map_point(&self, pt: Point, bias: Bias) -> Point {
        let old_end = self.pos + self.removed;
        let new_end = self.pos + self.inserted;
        if pt < self.pos {
            pt
        } else if pt == self.pos {
            if self.removed == 0 && bias == Bias::After {
                new_end
            } else {
                self.pos
            }
        } else if pt >= old_end {
            pt - self.removed + self.inserted
        } else {
            match bias {
                Bias::Before => self.pos,
                Bias::After => new_end,
            }
        }
    }
}

/// Map a point through a sequence of changes, applied in order.
pub fn map_point_through(pt: Point, changes: &[Change], bias: Bias) -> Point {
    changes.iter().fold(pt, |p, c| c.map_point(p, bias))
}

/// Map a region through a sequence of changes, applied in order.
pub fn map_region_through(r: Region, changes: &[Change]) -> Region {
    changes.iter().fold(r, |r, c| r.map(c))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn region_basics() {
        let r = Region::new(9, 3);
        assert_eq!((r.begin(), r.end(), r.size()), (3, 9, 6));
        assert!(r.is_reversed() && !r.is_empty());
        assert!(r.contains(3) && r.contains(9) && !r.contains(10));
        assert_eq!(r.cover(&Region::new(1, 2)), Region::new(9, 1));
        assert_eq!(
            Region::new(0, 5).intersection(&Region::new(3, 8)),
            Some(Region::new(3, 5))
        );
        assert!(!Region::new(0, 5).intersects(&Region::new(5, 9)));
        assert!(Region::point(4).intersects(&Region::point(4)));
    }

    #[test]
    fn map_insert() {
        let c = Change::insert(5, 3);
        assert_eq!(c.map_point(4, Bias::After), 4);
        assert_eq!(c.map_point(5, Bias::Before), 5);
        assert_eq!(c.map_point(5, Bias::After), 8);
        assert_eq!(c.map_point(6, Bias::Before), 9);
    }

    #[test]
    fn map_delete_and_replace() {
        let d = Change::delete(5, 3); // removes 5..8
        assert_eq!(d.map_point(5, Bias::After), 5);
        assert_eq!(d.map_point(6, Bias::After), 5);
        assert_eq!(d.map_point(8, Bias::Before), 5);
        assert_eq!(d.map_point(10, Bias::Before), 7);

        let r = Change::replace(5, 3, 1); // 5..8 -> 1 char
        assert_eq!(r.map_point(6, Bias::Before), 5);
        assert_eq!(r.map_point(6, Bias::After), 6);
        assert_eq!(r.map_point(8, Bias::Before), 6);
        assert_eq!(r.inverse(), Change::replace(5, 1, 3));
    }

    #[test]
    fn map_region_edges() {
        // Insertion at a cursor moves the cursor.
        assert_eq!(
            Region::point(5).map(&Change::insert(5, 2)),
            Region::point(7)
        );
        // Insertion at the edges of a selection doesn't grow it.
        let sel = Region::new(5, 10);
        assert_eq!(sel.map(&Change::insert(5, 2)), Region::new(7, 12));
        assert_eq!(sel.map(&Change::insert(10, 2)), Region::new(5, 10));
        // Direction is preserved.
        assert_eq!(
            Region::new(10, 5).map(&Change::insert(0, 1)),
            Region::new(11, 6)
        );
        // Deleting the whole selection collapses it.
        assert_eq!(sel.map(&Change::delete(4, 8)), Region::point(4));
    }
}
