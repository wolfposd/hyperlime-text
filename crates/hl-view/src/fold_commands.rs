//! Fold commands and the `View` API around [`Folds`](crate::Folds).

use hl_text::{Point, Region};
use serde_json::Value;

use crate::folds::{self, DisplayLine, FoldIndex, Gap};
use crate::{CommandResult, View};

impl View {
    /// The folded regions.
    pub fn folds(&self) -> &crate::Folds {
        &self.folds
    }

    /// The folded regions, mapped through any edits since the last sync.
    pub fn folded_regions(&mut self) -> Vec<Region> {
        self.sync_folds();
        self.folds.folded_regions().to_vec()
    }

    /// True if `region` is hidden by a fold (a fold covers it entirely).
    pub fn is_folded_region(&mut self, region: Region) -> bool {
        self.sync_folds();
        self.folds
            .folded_regions()
            .iter()
            .any(|f| f.begin() <= region.begin() && region.end() <= f.end())
    }

    /// The hidden-line index of the current folds.
    pub fn fold_index(&self) -> FoldIndex {
        FoldIndex::new(&self.buffer, &self.folds)
    }

    /// The displayed line starting at buffer line `line` (not hidden).
    pub fn display_line(&self, line: usize) -> DisplayLine {
        DisplayLine::with_gaps(&self.buffer, &self.folds, &self.inline_gaps, line)
    }

    /// Sets the inline gaps (blank space for inline phantoms) shown by
    /// [`display_line`](Self::display_line). The view does not map them
    /// through edits: the app recomputes them from its (mapped) phantoms
    /// before each layout. Gaps past the end of the buffer are dropped.
    pub fn set_inline_gaps(&mut self, mut gaps: Vec<Gap>) {
        let len = self.buffer.len();
        gaps.retain(|g| g.at <= len && g.cells > 0);
        gaps.sort();
        self.inline_gaps = gaps;
    }

    /// The inline gaps (see [`set_inline_gaps`](Self::set_inline_gaps)).
    pub fn inline_gaps(&self) -> &[Gap] {
        &self.inline_gaps
    }

    /// True when displayed lines may differ from buffer lines (folds or
    /// inline gaps), so columns must go through
    /// [`display_line`](Self::display_line).
    pub fn has_display_pieces(&self) -> bool {
        !self.folds.is_empty() || !self.inline_gaps.is_empty()
    }

    /// The block `line` starts, if it is foldable (see [`folds`]).
    pub fn foldable_at(&self, line: usize) -> Option<Region> {
        folds::foldable_at(&self.buffer, self.tab(), line)
    }

    /// True if `line` starts a foldable block.
    pub fn is_foldable_line(&self, line: usize) -> bool {
        folds::is_foldable_line(&self.buffer, self.tab(), line)
    }

    /// Fold `regions` (carets inside them move to the fold start).
    pub fn fold_regions(&mut self, regions: Vec<Region>) {
        self.sync_folds();
        self.folds.fold(regions);
        self.relocate_selection();
    }

    /// Unfold the folds touching `regions`; returns them.
    pub fn unfold_regions(&mut self, regions: &[Region]) -> Vec<Region> {
        self.sync_folds();
        self.folds.unfold(regions)
    }

    /// Map the folds through buffer edits made since the last sync.
    pub(crate) fn sync_folds(&mut self) {
        let count = self.buffer.change_count();
        if count != self.folds_seen {
            let changes = self.buffer.changes_since(self.folds_seen).to_vec();
            self.folds.map_all(&changes);
            self.folds_seen = count;
        }
    }

    /// Unfold every fold with a selection end strictly inside it.
    pub(crate) fn unfold_selection_hits(&mut self) {
        if self.folds.is_empty() {
            return;
        }
        let hit: Vec<Region> = self
            .selection
            .iter()
            .flat_map(|r| [r.a, r.b])
            .filter_map(|p| self.folds.fold_containing(p))
            .collect();
        if !hit.is_empty() {
            self.folds.unfold(&hit);
        }
    }

    /// Move selection ends inside a fold to the fold's start.
    fn relocate_selection(&mut self) {
        if self.folds.is_empty() {
            return;
        }
        let items: Vec<_> = self
            .selection
            .regions()
            .iter()
            .map(|s| {
                let fix = |p: Point| self.folds.fold_containing(p).map_or(p, |f| f.begin());
                (Region::new(fix(s.region.a), fix(s.region.b)), s.xpos)
            })
            .collect();
        self.set_regions(items);
    }

    /// Move `p` out of a fold: forward to its end, backward to its start.
    pub(crate) fn out_of_fold(&self, p: Point, forward: bool) -> Point {
        self.folds
            .fold_containing(p)
            .map_or(p, |f| if forward { f.end() } else { f.begin() })
    }

    /// The fold to create for a caret on `line`.
    fn fold_for_line(&self, line: usize) -> Option<Region> {
        let tab = self.tab();
        folds::foldable_at(&self.buffer, tab, line)
            .or_else(|| folds::enclosing_foldable(&self.buffer, tab, line))
    }

    pub(crate) fn cmd_fold(&mut self) {
        let mut out = Vec::new();
        for r in self.selection.iter() {
            if r.is_empty() {
                let line = self.buffer.line_of(r.b);
                let line = self.fold_index().display_start(line);
                out.extend(self.fold_for_line(line));
            } else {
                out.push(Region::new(r.begin(), r.end()));
            }
        }
        self.folds.fold(out);
        self.relocate_selection();
    }

    /// Unfold the folds on the displayed lines the selection touches.
    pub(crate) fn cmd_unfold(&mut self) {
        let idx = self.fold_index();
        let spans: Vec<Region> = self
            .selection
            .iter()
            .map(|r| {
                let a = idx.display_start(self.buffer.line_of(r.begin()));
                let b = idx.display_end(self.buffer.line_of(r.end()));
                Region::new(self.buffer.line_region(a).a, self.buffer.line_region(b).b)
            })
            .collect();
        self.folds.unfold(&spans);
    }

    pub(crate) fn cmd_fold_by_level(&mut self, level: usize) {
        self.folds.unfold_all();
        let regs = folds::regions_by_level(&self.buffer, self.tab(), level);
        self.folds.fold(regs);
        self.relocate_selection();
    }

    pub(crate) fn cmd_toggle_fold(&mut self, line: Option<usize>) {
        let line = line
            .map(|l| l.min(self.buffer.line_count() - 1))
            .unwrap_or_else(|| self.caret_line());
        let idx = self.fold_index();
        let start = idx.display_start(line);
        let lr = self.buffer.line_region(start);
        let end = self.buffer.line_region(idx.display_end(start));
        if self.folds.unfold(&[Region::new(lr.a, end.b)]).is_empty() {
            let regs: Vec<Region> = self.fold_for_line(start).into_iter().collect();
            self.folds.fold(regs);
            self.relocate_selection();
        }
    }

    /// Dispatch the fold commands; `None` if `name` is not one.
    pub(crate) fn fold_command(&mut self, name: &str, args: &Value) -> Option<CommandResult> {
        match name {
            "fold" => self.cmd_fold(),
            "unfold" => self.cmd_unfold(),
            "unfold_all" => {
                self.folds.unfold_all();
            }
            "fold_by_level" => match args.get("level").and_then(Value::as_u64) {
                Some(l) if l >= 1 => self.cmd_fold_by_level(l as usize),
                _ => {
                    return Some(CommandResult::Error(
                        "fold_by_level needs \"level\" >= 1".into(),
                    ));
                }
            },
            "toggle_fold" => {
                let line = args.get("line").and_then(Value::as_u64).map(|l| l as usize);
                self.cmd_toggle_fold(line);
            }
            _ => return None,
        }
        Some(CommandResult::Handled)
    }
}
