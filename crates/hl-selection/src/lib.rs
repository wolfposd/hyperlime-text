//! Multi-cursor selection sets for Hyperlime.
//!
//! A [`Selection`] is an ordered set of [`hl_text::Region`]s (carets and
//! selections of one view), mirroring `sublime.Selection`. It is kept
//! normalised at all times:
//!
//! - regions are sorted by `begin()`;
//! - any two regions are separated by at least one character: for
//!   neighbours `p`, `q`, `p.end() < q.begin()`.
//!
//! The second rule folds all merge semantics into one:
//!
//! - Adding a region that intersects existing ones merges them into one
//!   covering region.
//! - Two non-empty regions that merely touch (`[0,5]` and `[5,9]`) also merge.
//! - A cursor (empty region) on the boundary of, or inside, a non-empty
//!   region is absorbed by it. Duplicate cursors collapse to one.
//! - When [`Selection::add`] merges, the merged region takes the direction
//!   of the added (newest) region, so extending a reversed selection keeps it
//!   reversed. Exception: adding a cursor that is absorbed leaves the
//!   absorbing region unchanged (a cursor has no direction to impose).
//! - When regions merge during [`Selection::map_through`] there is no
//!   "newest" region, so the merged region takes the direction of the
//!   leftmost one. ([`Selection::from_regions`] uses `add`, so later regions
//!   count as newer.)
//! - [`Selection::subtract`] removes the overlapping part of each region,
//!   possibly splitting it in two; pieces keep the original direction. A
//!   cursor is removed only if strictly inside the subtracted region;
//!   subtracting an empty region is a no-op.
//!
//! Each region also carries an optional `xpos`, the desired visual column
//! used when moving the caret vertically. It is cleared whenever a region is
//! altered by `subtract`, merged, or moved by `map_through`.

#![warn(missing_docs)]

use hl_text::{Change, Region, map_region_through};

/// A region of a [`Selection`] together with its remembered horizontal
/// position.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SelRegion {
    /// The selected span or caret.
    pub region: Region,
    /// Desired visual column for vertical caret movement, if remembered.
    pub xpos: Option<f32>,
}

impl SelRegion {
    fn new(region: Region) -> Self {
        Self { region, xpos: None }
    }
}

/// An ordered, normalised set of non-overlapping regions. See the
/// [module docs](crate) for the merge rules.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Selection {
    regs: Vec<SelRegion>,
}

impl Selection {
    /// An empty selection (no cursors).
    pub fn new() -> Self {
        Self::default()
    }

    /// Build a selection by [`add`](Self::add)ing each region in order.
    pub fn from_regions(regions: impl IntoIterator<Item = Region>) -> Self {
        let mut s = Self::new();
        s.add_all(regions);
        s
    }

    /// Number of regions.
    pub fn len(&self) -> usize {
        self.regs.len()
    }

    /// True if there are no regions.
    pub fn is_empty(&self) -> bool {
        self.regs.is_empty()
    }

    /// Iterate over the regions in order.
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = Region> + ExactSizeIterator + '_ {
        self.regs.iter().map(|s| s.region)
    }

    /// The `i`th region.
    pub fn get(&self, i: usize) -> Option<Region> {
        self.regs.get(i).map(|s| s.region)
    }

    /// All regions with their xpos, as a sorted slice.
    pub fn regions(&self) -> &[SelRegion] {
        &self.regs
    }

    /// The first (lowest) region.
    pub fn first(&self) -> Option<Region> {
        self.regs.first().map(|s| s.region)
    }

    /// The last (highest) region.
    pub fn last(&self) -> Option<Region> {
        self.regs.last().map(|s| s.region)
    }

    /// The remembered xpos of region `i`, if any.
    pub fn xpos(&self, i: usize) -> Option<f32> {
        self.regs.get(i).and_then(|s| s.xpos)
    }

    /// Set the remembered xpos of region `i`. Out of range indices are ignored.
    pub fn set_xpos(&mut self, i: usize, xpos: Option<f32>) {
        if let Some(s) = self.regs.get_mut(i) {
            s.xpos = xpos;
        }
    }

    /// Remove all regions.
    pub fn clear(&mut self) {
        self.regs.clear();
    }

    /// Replace the whole selection with a single region.
    pub fn set_single(&mut self, r: Region) {
        self.regs.clear();
        self.regs.push(SelRegion::new(r));
    }

    /// Add a region, merging with any it intersects or touches.
    pub fn add(&mut self, r: Region) {
        self.add_with_xpos(r, None);
    }

    /// Like [`add`](Self::add), attaching `xpos` to the resulting region
    /// (unless an absorbed cursor leaves an existing region untouched).
    pub fn add_with_xpos(&mut self, r: Region, xpos: Option<f32>) {
        let (rb, re) = (r.begin(), r.end());
        // Regions are strictly increasing in both begin and end.
        let lo = self.regs.partition_point(|s| s.region.end() < rb);
        let hi = self.regs.partition_point(|s| s.region.begin() <= re);
        if lo >= hi {
            self.regs.insert(lo, SelRegion { region: r, xpos });
            return;
        }
        if r.is_empty() {
            // Absorbed by the existing region.
            return;
        }
        let begin = rb.min(self.regs[lo].region.begin());
        let end = re.max(self.regs[hi - 1].region.end());
        let region = if r.is_reversed() {
            Region::new(end, begin)
        } else {
            Region::new(begin, end)
        };
        let merged = SelRegion { region, xpos };
        self.regs.splice(lo..hi, [merged]);
    }

    /// Add every region in order.
    pub fn add_all(&mut self, regions: impl IntoIterator<Item = Region>) {
        for r in regions {
            self.add(r);
        }
    }

    /// Remove the part of every region that overlaps `r`. See the
    /// [module docs](crate).
    pub fn subtract(&mut self, r: Region) {
        let (rb, re) = (r.begin(), r.end());
        if rb == re {
            return;
        }
        let mut out = Vec::with_capacity(self.regs.len() + 1);
        for s in self.regs.drain(..) {
            let (b, e) = (s.region.begin(), s.region.end());
            if e <= rb || b >= re {
                // Disjoint, or only touching (a cursor on r's boundary stays).
                out.push(s);
                continue;
            }
            if b == e {
                continue; // cursor strictly inside r
            }
            let piece = |pb, pe| {
                let region = if s.region.is_reversed() {
                    Region::new(pe, pb)
                } else {
                    Region::new(pb, pe)
                };
                SelRegion::new(region)
            };
            if b < rb {
                out.push(piece(b, rb));
            }
            if e > re {
                out.push(piece(re, e));
            }
        }
        self.regs = out;
    }

    /// True if some region contains `r` entirely.
    pub fn contains(&self, r: Region) -> bool {
        let i = self.regs.partition_point(|s| s.region.end() < r.begin());
        self.regs
            .get(i)
            .is_some_and(|s| s.region.contains_region(&r))
    }

    /// True if any region is an empty cursor.
    pub fn has_empty_region(&self) -> bool {
        self.regs.iter().any(|s| s.region.is_empty())
    }

    /// True if any region is non-empty.
    pub fn has_non_empty_region(&self) -> bool {
        self.regs.iter().any(|s| !s.region.is_empty())
    }

    /// True if at least two regions are non-empty.
    pub fn has_multiple_non_empty_regions(&self) -> bool {
        self.regs
            .iter()
            .filter(|s| !s.region.is_empty())
            .nth(1)
            .is_some()
    }

    /// Map every region through `changes` (applied in order) and
    /// re-normalise, merging regions that now overlap or touch and dropping
    /// duplicate cursors. Regions whose position changed lose their xpos.
    pub fn map_through(&mut self, changes: &[Change]) {
        if changes.is_empty() {
            return;
        }
        let mut v: Vec<SelRegion> = self
            .regs
            .drain(..)
            .map(|s| {
                let region = map_region_through(s.region, changes);
                SelRegion {
                    region,
                    xpos: if region == s.region { s.xpos } else { None },
                }
            })
            .collect();
        v.sort_by_key(|s| (s.region.begin(), s.region.end()));
        let mut out: Vec<SelRegion> = Vec::with_capacity(v.len());
        for s in v {
            match out.last_mut() {
                Some(cur) if s.region.begin() <= cur.region.end() => {
                    let (b, e) = (cur.region.begin(), cur.region.end().max(s.region.end()));
                    // A cursor has no direction; let a real selection decide it.
                    let reversed = if cur.region.is_empty() {
                        s.region.is_reversed()
                    } else {
                        cur.region.is_reversed()
                    };
                    cur.region = if reversed {
                        Region::new(e, b)
                    } else {
                        Region::new(b, e)
                    };
                    cur.xpos = None;
                }
                _ => out.push(s),
            }
        }
        self.regs = out;
    }
}

impl<'a> IntoIterator for &'a Selection {
    type Item = Region;
    type IntoIter = std::iter::Map<std::slice::Iter<'a, SelRegion>, fn(&'a SelRegion) -> Region>;

    fn into_iter(self) -> Self::IntoIter {
        self.regs.iter().map(|s| s.region)
    }
}

impl FromIterator<Region> for Selection {
    fn from_iter<T: IntoIterator<Item = Region>>(iter: T) -> Self {
        Self::from_regions(iter)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use std::collections::BTreeSet;

    fn r(a: usize, b: usize) -> Region {
        Region::new(a, b)
    }

    fn v(s: &Selection) -> Vec<Region> {
        s.iter().collect()
    }

    #[test]
    fn disjoint_sorted() {
        let s = Selection::from_regions([r(10, 12), r(0, 3), r(5, 6)]);
        assert_eq!(v(&s), [r(0, 3), r(5, 6), r(10, 12)]);
        assert_eq!(s.len(), 3);
        assert_eq!(s.first(), Some(r(0, 3)));
        assert_eq!(s.last(), Some(r(10, 12)));
        assert_eq!(s.get(1), Some(r(5, 6)));
        assert_eq!(s.get(3), None);
    }

    #[test]
    fn overlap_merges() {
        let s = Selection::from_regions([r(0, 5), r(3, 9)]);
        assert_eq!(v(&s), [r(0, 9)]);
        let s = Selection::from_regions([r(0, 5), r(10, 15), r(4, 11)]);
        assert_eq!(v(&s), [r(0, 15)]);
    }

    #[test]
    fn touching_nonempty_merge() {
        assert_eq!(v(&Selection::from_regions([r(0, 5), r(5, 9)])), [r(0, 9)]);
        assert_eq!(v(&Selection::from_regions([r(5, 9), r(0, 5)])), [r(0, 9)]);
    }

    #[test]
    fn gap_of_one_does_not_merge() {
        assert_eq!(v(&Selection::from_regions([r(0, 5), r(6, 9)])).len(), 2);
    }

    #[test]
    fn cursor_absorbed() {
        // inside, on begin, on end; both orders
        for p in [3, 0, 5] {
            let s = Selection::from_regions([r(0, 5), Region::point(p)]);
            assert_eq!(v(&s), [r(0, 5)]);
            let s = Selection::from_regions([Region::point(p), r(0, 5)]);
            assert_eq!(v(&s), [r(0, 5)]);
        }
        let s = Selection::from_regions([r(0, 5), Region::point(6)]);
        assert_eq!(s.len(), 2);
    }

    #[test]
    fn duplicate_cursors_collapse() {
        let s = Selection::from_regions([Region::point(4), Region::point(4), Region::point(5)]);
        assert_eq!(v(&s), [Region::point(4), Region::point(5)]);
    }

    #[test]
    fn direction_of_newest() {
        let mut s = Selection::from_regions([r(5, 0)]);
        s.add(r(3, 9)); // forward newest
        assert_eq!(v(&s), [r(0, 9)]);
        let mut s = Selection::from_regions([r(0, 5)]);
        s.add(r(9, 3)); // reversed newest
        assert_eq!(v(&s), [r(9, 0)]);
        // extending a reversed selection keeps it reversed
        let mut s = Selection::from_regions([r(0, 5)]);
        s.add(r(8, 5));
        assert_eq!(v(&s), [r(8, 0)]);
        // absorbed cursor does not flip an existing region
        let mut s = Selection::from_regions([r(5, 0)]);
        s.add(Region::point(2));
        assert_eq!(v(&s), [r(5, 0)]);
    }

    #[test]
    fn subtract_split_and_remove() {
        let mut s = Selection::from_regions([r(0, 10)]);
        s.subtract(r(3, 5));
        assert_eq!(v(&s), [r(0, 3), r(5, 10)]);

        let mut s = Selection::from_regions([r(10, 0)]);
        s.subtract(r(3, 5));
        assert_eq!(v(&s), [r(3, 0), r(10, 5)]); // direction preserved

        let mut s = Selection::from_regions([r(2, 4), r(8, 9)]);
        s.subtract(r(0, 6));
        assert_eq!(v(&s), [r(8, 9)]);

        let mut s = Selection::from_regions([r(0, 10)]);
        s.subtract(r(0, 4));
        assert_eq!(v(&s), [r(4, 10)]);
        s.subtract(r(8, 20));
        assert_eq!(v(&s), [r(4, 8)]);
        s.subtract(r(4, 8));
        assert!(s.is_empty());
    }

    #[test]
    fn subtract_cursors() {
        let mut s = Selection::from_regions([Region::point(2), Region::point(5), Region::point(8)]);
        s.subtract(r(2, 8));
        // boundary cursors stay, strictly inside removed
        assert_eq!(v(&s), [Region::point(2), Region::point(8)]);
        s.subtract(Region::point(2)); // empty subtraction is a no-op
        assert_eq!(s.len(), 2);
    }

    #[test]
    fn subtract_touching_untouched() {
        let mut s = Selection::from_regions([r(0, 3), r(7, 9)]);
        s.subtract(r(3, 7));
        assert_eq!(v(&s), [r(0, 3), r(7, 9)]);
    }

    #[test]
    fn map_insert_before_inside_after() {
        let mut s = Selection::from_regions([r(10, 20), Region::point(30)]);
        s.map_through(&[Change::insert(5, 2)]);
        assert_eq!(v(&s), [r(12, 22), Region::point(32)]);

        let mut s = Selection::from_regions([r(10, 20), Region::point(30)]);
        s.map_through(&[Change::insert(15, 4)]);
        assert_eq!(v(&s), [r(10, 24), Region::point(34)]);

        let mut s = Selection::from_regions([r(10, 20), Region::point(30)]);
        s.map_through(&[Change::insert(40, 4)]);
        assert_eq!(v(&s), [r(10, 20), Region::point(30)]);
    }

    #[test]
    fn map_delete_before_inside_after() {
        let mut s = Selection::from_regions([r(10, 20), Region::point(30)]);
        s.map_through(&[Change::delete(0, 5)]);
        assert_eq!(v(&s), [r(5, 15), Region::point(25)]);

        let mut s = Selection::from_regions([r(10, 20), Region::point(30)]);
        s.map_through(&[Change::delete(12, 4)]);
        assert_eq!(v(&s), [r(10, 16), Region::point(26)]);

        let mut s = Selection::from_regions([r(10, 20), Region::point(30)]);
        s.map_through(&[Change::delete(25, 10)]);
        assert_eq!(v(&s), [r(10, 20), Region::point(25)]);
    }

    #[test]
    fn map_merges_and_dedups() {
        // Deleting between two regions makes them touch -> merge.
        let mut s = Selection::from_regions([r(0, 5), r(8, 12)]);
        s.map_through(&[Change::delete(5, 3)]);
        assert_eq!(v(&s), [r(0, 9)]);
        // Two cursors collapse onto the same point.
        let mut s = Selection::from_regions([Region::point(3), Region::point(6)]);
        s.map_through(&[Change::delete(2, 6)]);
        assert_eq!(v(&s), [Region::point(2)]);
        // Cursor swallowed by neighbouring region after deletion.
        let mut s = Selection::from_regions([r(0, 5), Region::point(7)]);
        s.map_through(&[Change::delete(5, 2)]);
        assert_eq!(v(&s), [r(0, 5)]);
        // A cursor landing on the start of a reversed region must not flip it.
        let mut s = Selection::from_regions([Region::point(2), r(9, 5)]);
        s.map_through(&[Change::delete(2, 3)]);
        assert_eq!(v(&s), [r(6, 2)]);
    }

    #[test]
    fn map_preserves_direction_and_xpos() {
        let mut s = Selection::from_regions([r(20, 10), Region::point(40)]);
        s.set_xpos(0, Some(3.0));
        s.set_xpos(1, Some(7.0));
        s.map_through(&[Change::insert(30, 1)]); // after region 0, before cursor
        assert_eq!(v(&s), [r(20, 10), Region::point(41)]);
        assert_eq!(s.xpos(0), Some(3.0));
        assert_eq!(s.xpos(1), None);
    }

    #[test]
    fn query_helpers() {
        let mut s = Selection::new();
        assert!(s.is_empty() && !s.has_empty_region() && !s.has_non_empty_region());
        s.add(Region::point(1));
        assert!(s.has_empty_region() && !s.has_non_empty_region());
        s.add(r(5, 8));
        assert!(s.has_non_empty_region() && !s.has_multiple_non_empty_regions());
        s.add(r(20, 30));
        assert!(s.has_multiple_non_empty_regions());
        assert!(s.contains(r(6, 7)) && s.contains(r(5, 8)) && s.contains(Region::point(8)));
        assert!(!s.contains(r(7, 9)) && !s.contains(Region::point(10)));
        s.set_single(r(1, 2));
        assert_eq!(v(&s), [r(1, 2)]);
        s.clear();
        assert!(s.is_empty());
    }

    #[test]
    fn xpos_on_add() {
        let mut s = Selection::new();
        s.add_with_xpos(Region::point(3), Some(1.5));
        assert_eq!(s.xpos(0), Some(1.5));
        s.set_xpos(9, Some(1.0)); // ignored
        assert_eq!(s.regions()[0].xpos, Some(1.5));
    }

    // ---- property tests ----

    /// Naive model: covered gaps (char i covers gap i..i+1) plus cursors.
    #[derive(Default, Debug)]
    struct Model {
        chars: BTreeSet<usize>,
        cursors: BTreeSet<usize>,
    }

    impl Model {
        fn normalise(&mut self) {
            let chars = &self.chars;
            self.cursors
                .retain(|&p| !(chars.contains(&p) || (p > 0 && chars.contains(&(p - 1)))));
        }
        fn add(&mut self, r: Region) {
            if r.is_empty() {
                self.cursors.insert(r.a);
            } else {
                self.chars.extend(r.begin()..r.end());
            }
            self.normalise();
        }
        fn subtract(&mut self, r: Region) {
            if r.is_empty() {
                return;
            }
            for c in r.begin()..r.end() {
                self.chars.remove(&c);
            }
            self.cursors.retain(|&p| !(r.begin() < p && p < r.end()));
        }
        /// Regions as sorted (begin, end) pairs.
        fn spans(&self) -> Vec<(usize, usize)> {
            let mut out: Vec<(usize, usize)> = Vec::new();
            for &c in &self.chars {
                match out.last_mut() {
                    Some(l) if l.1 == c => l.1 = c + 1,
                    _ => out.push((c, c + 1)),
                }
            }
            out.extend(self.cursors.iter().map(|&p| (p, p)));
            out.sort();
            out
        }
    }

    fn check(s: &Selection) {
        let regs: Vec<Region> = s.iter().collect();
        for w in regs.windows(2) {
            assert!(w[0].begin() <= w[1].begin(), "unsorted: {regs:?}");
            assert!(w[0].end() < w[1].begin(), "overlap/touch/dup: {regs:?}");
        }
    }

    fn spans(s: &Selection) -> Vec<(usize, usize)> {
        s.iter().map(|r| (r.begin(), r.end())).collect()
    }

    #[derive(Clone, Debug)]
    enum Op {
        Add(Region),
        Sub(Region),
        Map(Vec<Change>),
    }

    fn region() -> impl Strategy<Value = Region> {
        prop_oneof![
            (0usize..200).prop_map(Region::point),
            (0usize..200, 0usize..200).prop_map(|(a, b)| Region::new(a, b)),
            (0usize..200, 0usize..12, any::<bool>()).prop_map(|(a, n, rev)| {
                if rev {
                    Region::new(a + n, a)
                } else {
                    Region::new(a, a + n)
                }
            }),
        ]
    }

    fn change() -> impl Strategy<Value = Change> {
        (0usize..220, 0usize..10, 0usize..10).prop_map(|(p, d, i)| Change::replace(p, d, i))
    }

    fn op() -> impl Strategy<Value = Op> {
        prop_oneof![
            4 => region().prop_map(Op::Add),
            2 => region().prop_map(Op::Sub),
            1 => proptest::collection::vec(change(), 1..3).prop_map(Op::Map),
        ]
    }

    proptest! {
        #[test]
        fn matches_model(ops in proptest::collection::vec(op(), 0..40)) {
            let mut sel = Selection::new();
            let mut model = Model::default();
            for op in ops {
                match op {
                    Op::Add(r) => { sel.add(r); model.add(r); }
                    Op::Sub(r) => { sel.subtract(r); model.subtract(r); }
                    Op::Map(cs) => {
                        let mapped: Vec<Region> =
                            sel.iter().map(|r| map_region_through(r, &cs)).collect();
                        sel.map_through(&cs);
                        model = Model::default();
                        for r in mapped { model.add(r); }
                    }
                }
                check(&sel);
                prop_assert_eq!(spans(&sel), model.spans());
            }
        }

        #[test]
        fn from_regions_matches_model(rs in proptest::collection::vec(region(), 0..30)) {
            let sel = Selection::from_regions(rs.iter().copied());
            let mut model = Model::default();
            for r in rs { model.add(r); }
            check(&sel);
            prop_assert_eq!(spans(&sel), model.spans());
        }

        #[test]
        fn added_region_is_contained(rs in proptest::collection::vec(region(), 1..20)) {
            let mut sel = Selection::new();
            for r in rs {
                sel.add(r);
                prop_assert!(sel.contains(r));
            }
        }
    }
}
