//! Undo/redo history for a single buffer.
//!
//! This crate is a pure data structure over [`hl_text`] types: the caller
//! applies edits to its own buffer and reports them here; on undo/redo the
//! history hands back the edits to apply and the selection to restore.
//!
//! # Recording
//!
//! Edits are grouped into [`Transaction`]s, one per user command:
//!
//! ```
//! use std::time::Duration;
//! use hl_text::Region;
//! use hl_undo::{Edit, UndoHistory};
//!
//! let mut h = UndoHistory::new();
//! let t = Duration::ZERO;
//! h.begin("insert", vec![Region::point(0)], t);
//! h.record(Edit::new(0, "", "a"));
//! h.commit(vec![Region::point(1)]);
//! let step = h.undo().unwrap();
//! assert_eq!(step.edits, vec![Edit::new(0, "a", "")]);
//! assert_eq!(step.selection, vec![Region::point(0)]);
//! ```
//!
//! Timestamps are plain [`Duration`]s since an arbitrary epoch chosen by the
//! caller (monotonic), which keeps the crate deterministic and testable.
//!
//! # Coalescing
//!
//! A committed transaction is merged into the previous one when all hold:
//!
//! - nothing broke coalescing since: no [`UndoHistory::break_coalescing`],
//!   undo/redo, [`UndoHistory::mark_saved`], selection-only entry, or earlier
//!   transaction that inserted a newline;
//! - both have the same command name and it is in the coalescable set
//!   (default `insert`, `left_delete`, `right_delete`);
//! - the new transaction started no more than the configured gap after the
//!   previous one started (default 1s; the previous one's time is updated on
//!   merge);
//! - the new transaction is shaped for its command (`insert`: only pure
//!   insertions, containing no newline; deletes: only pure deletions);
//! - it is contiguous. With a single edit on each side: `insert` continues at
//!   the end of the previous inserted text, `left_delete` ends where the
//!   previous deletion began, `right_delete` begins at the same position.
//!   With several edits (multiple cursors) on each side, the edit counts must
//!   match and the new `sel_before` must equal the previous `sel_after`
//!   (non-empty);
//! - no word-to-whitespace class change: if the previous text (in typing /
//!   deletion order) ends in a word char (alphanumeric or `_`) and the new
//!   text starts with whitespace, a new undo step starts. So typing
//!   `hello world foo` undoes as `hello`, ` world`, ` foo`.

#![warn(missing_docs)]

use std::collections::HashSet;
use std::time::Duration;

use hl_text::{Change, Point, Region};

/// One primitive edit with the actual text, so it can be inverted.
///
/// At char offset `pos`, `removed` was deleted and `inserted` put in its place.
/// `pos` is relative to the text after any earlier edits in the transaction.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct Edit {
    /// Start of the edit, in chars.
    pub pos: Point,
    /// Text that was removed.
    pub removed: String,
    /// Text that was inserted.
    pub inserted: String,
}

impl Edit {
    /// Construct an edit.
    pub fn new(pos: Point, removed: impl Into<String>, inserted: impl Into<String>) -> Self {
        Self {
            pos,
            removed: removed.into(),
            inserted: inserted.into(),
        }
    }

    /// This edit as a length-only [`Change`] (lengths in chars).
    pub fn change(&self) -> Change {
        Change::replace(
            self.pos,
            self.removed.chars().count(),
            self.inserted.chars().count(),
        )
    }

    /// The edit that undoes this one.
    pub fn inverse(&self) -> Edit {
        Edit {
            pos: self.pos,
            removed: self.inserted.clone(),
            inserted: self.removed.clone(),
        }
    }

    fn is_noop(&self) -> bool {
        self.removed.is_empty() && self.inserted.is_empty()
    }

    fn is_pure_insert(&self) -> bool {
        self.removed.is_empty() && !self.inserted.is_empty()
    }

    fn is_pure_delete(&self) -> bool {
        self.inserted.is_empty() && !self.removed.is_empty()
    }
}

/// A group of edits made by one command, undone and redone as a unit.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Transaction {
    /// Name of the command that produced it (e.g. `insert`).
    pub command: String,
    /// Edits in application order; each position is relative to the text after
    /// the previous edits.
    pub edits: Vec<Edit>,
    /// Selection before the command ran (restored by undo).
    pub sel_before: Vec<Region>,
    /// Selection after the command ran (restored by redo).
    pub sel_after: Vec<Region>,
}

/// What the caller must do for an undo or redo.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct UndoStep {
    /// Edits to apply, in the order given. Empty for a selection-only step.
    pub edits: Vec<Edit>,
    /// The selection to set afterwards.
    pub selection: Vec<Region>,
}

/// Tunable behaviour of an [`UndoHistory`].
#[derive(Clone, Debug)]
pub struct Config {
    /// Command names whose consecutive transactions may merge.
    pub coalescable: HashSet<String>,
    /// Longest pause between merged transactions.
    pub coalesce_gap: Duration,
    /// Maximum number of edit transactions kept (oldest dropped); `None` for
    /// unlimited, `Some(0)` to keep none (no undo at all).
    pub max_transactions: Option<usize>,
    /// Maximum number of consecutive selection-only entries kept.
    pub max_selection_entries: usize,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            coalescable: ["insert", "left_delete", "right_delete"]
                .into_iter()
                .map(String::from)
                .collect(),
            coalesce_gap: Duration::from_secs(1),
            max_transactions: None,
            max_selection_entries: 100,
        }
    }
}

#[derive(Clone, Debug)]
enum Entry {
    Edit {
        tx: Transaction,
        time: Duration,
    },
    Selection {
        before: Vec<Region>,
        after: Vec<Region>,
    },
}

#[derive(Debug)]
struct Pending {
    tx: Transaction,
    time: Duration,
}

/// Linear undo/redo history with coalescing, soft undo and dirty tracking.
#[derive(Debug)]
pub struct UndoHistory {
    config: Config,
    entries: Vec<Entry>,
    /// Number of entries currently applied (`entries[..cursor]`).
    cursor: usize,
    /// Number of edit transactions in `entries[..cursor]`.
    applied_edits: usize,
    /// `applied_edits` value at the last save; `None` if unreachable.
    saved: Option<usize>,
    broken: bool,
    pending: Option<Pending>,
}

impl Default for UndoHistory {
    fn default() -> Self {
        Self::new()
    }
}

impl UndoHistory {
    /// An empty, clean history with the default [`Config`].
    pub fn new() -> Self {
        Self::with_config(Config::default())
    }

    /// An empty, clean history with a custom configuration.
    pub fn with_config(config: Config) -> Self {
        Self {
            config,
            entries: Vec::new(),
            cursor: 0,
            applied_edits: 0,
            saved: Some(0),
            broken: false,
            pending: None,
        }
    }

    /// Sets [`Config::max_transactions`] and drops what is over it now.
    pub fn set_max_transactions(&mut self, max: Option<usize>) {
        self.config.max_transactions = max;
        self.enforce_cap();
    }

    /// The current configuration.
    pub fn config(&self) -> &Config {
        &self.config
    }

    /// Mutable access to the configuration. Caps apply from the next commit.
    pub fn config_mut(&mut self) -> &mut Config {
        &mut self.config
    }

    /// Start a transaction for `command` at time `now`. Any transaction that
    /// was begun but not committed is discarded.
    pub fn begin(&mut self, command: &str, sel_before: Vec<Region>, now: Duration) {
        self.pending = Some(Pending {
            tx: Transaction {
                command: command.to_string(),
                edits: Vec::new(),
                sel_before,
                sel_after: Vec::new(),
            },
            time: now,
        });
    }

    /// Record an edit into the open transaction. Edits that change nothing are
    /// ignored. Ignored too (debug-asserts) if no transaction is open.
    pub fn record(&mut self, edit: Edit) {
        debug_assert!(self.pending.is_some(), "record() without begin()");
        if let Some(p) = &mut self.pending
            && !edit.is_noop()
        {
            p.tx.edits.push(edit);
        }
    }

    /// True while a transaction is open.
    pub fn in_transaction(&self) -> bool {
        self.pending.is_some()
    }

    /// Discard the open transaction (the caller is expected to have undone its
    /// edits itself).
    pub fn abort(&mut self) {
        self.pending = None;
    }

    /// Finish the open transaction with the resulting selection. A transaction
    /// without edits is discarded. Discards the redo branch, and may merge into
    /// the previous transaction (see the crate docs).
    pub fn commit(&mut self, sel_after: Vec<Region>) {
        let Some(Pending { mut tx, time }) = self.pending.take() else {
            return;
        };
        if tx.edits.is_empty() {
            return;
        }
        tx.sel_after = sel_after;
        self.push(tx, time);
    }

    /// Push a complete transaction in one call (equivalent to begin / record /
    /// commit). Transactions without edits are discarded.
    pub fn push(&mut self, tx: Transaction, now: Duration) {
        let mut tx = tx;
        tx.edits.retain(|e| !e.is_noop());
        if tx.edits.is_empty() {
            return;
        }
        self.truncate_redo();
        let has_newline = tx.edits.iter().any(|e| e.inserted.contains('\n'));
        if !self.broken
            && self.cursor == self.entries.len()
            && let Some(Entry::Edit { tx: last, time }) = self.entries.last_mut()
            && can_merge(&self.config, last, *time, &tx, now)
        {
            merge(last, tx);
            *time = now;
            self.broken = has_newline;
            return;
        }
        self.entries.push(Entry::Edit { tx, time: now });
        self.cursor += 1;
        self.applied_edits += 1;
        self.broken = has_newline;
        self.enforce_cap();
    }

    /// Stop the next transaction from merging into the previous one.
    pub fn break_coalescing(&mut self) {
        self.broken = true;
    }

    /// Record a selection-only change as its own entry (for soft undo). No-ops
    /// (`before == after`) are ignored. Breaks coalescing.
    pub fn record_selection_change(&mut self, before: Vec<Region>, after: Vec<Region>) {
        if before == after {
            return;
        }
        self.truncate_redo();
        self.broken = true;
        self.entries.push(Entry::Selection { before, after });
        self.cursor += 1;
        let run = self
            .entries
            .iter()
            .rev()
            .take_while(|e| matches!(e, Entry::Selection { .. }))
            .count();
        if run > self.config.max_selection_entries.max(1) {
            let idx = self.entries.len() - run;
            self.entries.remove(idx);
            self.cursor -= 1;
        }
    }

    /// True if [`undo`](Self::undo) would do something.
    pub fn can_undo(&self) -> bool {
        self.entries[..self.cursor]
            .iter()
            .any(|e| matches!(e, Entry::Edit { .. }))
    }

    /// True if [`redo`](Self::redo) would do something.
    pub fn can_redo(&self) -> bool {
        self.entries[self.cursor..]
            .iter()
            .any(|e| matches!(e, Entry::Edit { .. }))
    }

    /// True if [`soft_undo`](Self::soft_undo) would do something.
    pub fn can_soft_undo(&self) -> bool {
        self.cursor > 0
    }

    /// True if [`soft_redo`](Self::soft_redo) would do something.
    pub fn can_soft_redo(&self) -> bool {
        self.cursor < self.entries.len()
    }

    /// Undo the latest edit transaction, skipping selection-only entries.
    /// Returns the inverse edits to apply (already in application order) and
    /// the selection to restore.
    pub fn undo(&mut self) -> Option<UndoStep> {
        let idx = self.entries[..self.cursor]
            .iter()
            .rposition(|e| matches!(e, Entry::Edit { .. }))?;
        Some(self.step_back(idx))
    }

    /// Redo the next edit transaction, skipping selection-only entries.
    pub fn redo(&mut self) -> Option<UndoStep> {
        let idx = self.cursor
            + self.entries[self.cursor..]
                .iter()
                .position(|e| matches!(e, Entry::Edit { .. }))?;
        Some(self.step_forward(idx))
    }

    /// Undo one entry, whether an edit transaction or a selection change.
    pub fn soft_undo(&mut self) -> Option<UndoStep> {
        let idx = self.cursor.checked_sub(1)?;
        Some(self.step_back(idx))
    }

    /// Redo one entry, whether an edit transaction or a selection change.
    pub fn soft_redo(&mut self) -> Option<UndoStep> {
        (self.cursor < self.entries.len()).then(|| self.step_forward(self.cursor))
    }

    /// Declare the current state as saved. Also breaks coalescing so that later
    /// typing never merges into saved history.
    pub fn mark_saved(&mut self) {
        self.saved = Some(self.applied_edits);
        self.broken = true;
    }

    /// Declare that no state counts as saved: the buffer stays dirty until the
    /// next [`mark_saved`](Self::mark_saved).
    pub fn mark_unsaved(&mut self) {
        self.saved = None;
    }

    /// True if the current state differs from the last saved one. Once the
    /// saved state is lost (discarded redo branch or dropped by the memory
    /// cap) this stays true until the next [`mark_saved`](Self::mark_saved).
    pub fn is_dirty(&self) -> bool {
        self.saved != Some(self.applied_edits)
    }

    /// Number of edit transactions stored (applied or redoable).
    pub fn transaction_count(&self) -> usize {
        self.entries
            .iter()
            .filter(|e| matches!(e, Entry::Edit { .. }))
            .count()
    }

    /// Forget all history. The current state becomes the saved one.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.cursor = 0;
        self.applied_edits = 0;
        self.saved = Some(0);
        self.broken = false;
        self.pending = None;
    }

    fn step_back(&mut self, idx: usize) -> UndoStep {
        self.cursor = idx;
        self.broken = true;
        match &self.entries[idx] {
            Entry::Edit { tx, .. } => {
                self.applied_edits -= 1;
                UndoStep {
                    edits: tx.edits.iter().rev().map(Edit::inverse).collect(),
                    selection: tx.sel_before.clone(),
                }
            }
            Entry::Selection { before, .. } => UndoStep {
                edits: Vec::new(),
                selection: before.clone(),
            },
        }
    }

    fn step_forward(&mut self, idx: usize) -> UndoStep {
        self.cursor = idx + 1;
        self.broken = true;
        match &self.entries[idx] {
            Entry::Edit { tx, .. } => {
                self.applied_edits += 1;
                UndoStep {
                    edits: tx.edits.clone(),
                    selection: tx.sel_after.clone(),
                }
            }
            Entry::Selection { after, .. } => UndoStep {
                edits: Vec::new(),
                selection: after.clone(),
            },
        }
    }

    fn truncate_redo(&mut self) {
        if self.cursor < self.entries.len() {
            self.entries.truncate(self.cursor);
            if self.saved.is_some_and(|s| s > self.applied_edits) {
                self.saved = None;
            }
        }
    }

    fn enforce_cap(&mut self) {
        let Some(max) = self.config.max_transactions else {
            return;
        };
        while self.transaction_count() > max {
            // Drop the oldest edit and any selection entries before it.
            let upto = self
                .entries
                .iter()
                .position(|e| matches!(e, Entry::Edit { .. }))
                .map_or(0, |i| i + 1);
            self.entries.drain(..upto);
            self.cursor = self.cursor.saturating_sub(upto);
            self.applied_edits = self.applied_edits.saturating_sub(1);
            self.saved = match self.saved {
                Some(s) if s > 0 => Some(s - 1),
                _ => None,
            };
        }
    }
}

#[derive(PartialEq, Clone, Copy)]
enum Class {
    Word,
    Space,
    Other,
}

fn class(c: char) -> Class {
    if c.is_alphanumeric() || c == '_' {
        Class::Word
    } else if c.is_whitespace() {
        Class::Space
    } else {
        Class::Other
    }
}

fn can_merge(
    cfg: &Config,
    last: &Transaction,
    last_time: Duration,
    new: &Transaction,
    now: Duration,
) -> bool {
    if last.command != new.command || !cfg.coalescable.contains(&new.command) {
        return false;
    }
    if now.saturating_sub(last_time) > cfg.coalesce_gap {
        return false;
    }
    let (Some(le), Some(ne)) = (last.edits.last(), new.edits.first()) else {
        return false;
    };
    // Contiguity, class boundary, and shape, per command.
    // `prev_c` / `next_c`: chars adjacent across the join, in typing order.
    let (shaped, contiguous, prev_c, next_c) = match new.command.as_str() {
        "left_delete" => (
            new.edits.iter().all(Edit::is_pure_delete)
                && last.edits.iter().all(Edit::is_pure_delete),
            ne.pos + ne.removed.chars().count() == last.edits[0].pos,
            last.edits[0].removed.chars().next(),
            new.edits.last().and_then(|e| e.removed.chars().last()),
        ),
        "right_delete" => (
            new.edits.iter().all(Edit::is_pure_delete)
                && last.edits.iter().all(Edit::is_pure_delete),
            ne.pos == le.pos,
            le.removed.chars().last(),
            ne.removed.chars().next(),
        ),
        _ => (
            new.edits.iter().all(Edit::is_pure_insert)
                && !new.edits.iter().any(|e| e.inserted.contains('\n')),
            ne.pos == le.pos + le.inserted.chars().count(),
            le.inserted.chars().last(),
            ne.inserted.chars().next(),
        ),
    };
    if !shaped {
        return false;
    }
    let contiguous = if last.edits.len() == 1 && new.edits.len() == 1 {
        contiguous
    } else {
        last.edits.len() == new.edits.len()
            && !last.sel_after.is_empty()
            && last.sel_after == new.sel_before
    };
    if !contiguous {
        return false;
    }
    !matches!(
        (prev_c.map(class), next_c.map(class)),
        (Some(Class::Word), Some(Class::Space))
    )
}

fn merge(last: &mut Transaction, new: Transaction) {
    last.sel_after = new.sel_after;
    if last.edits.len() == 1 && new.edits.len() == 1 {
        let n = &new.edits[0];
        let l = &mut last.edits[0];
        match last.command.as_str() {
            "left_delete" => {
                l.pos = n.pos;
                l.removed = format!("{}{}", n.removed, l.removed);
            }
            "right_delete" => l.removed.push_str(&n.removed),
            _ => l.inserted.push_str(&n.inserted),
        }
    } else {
        last.edits.extend(new.edits);
    }
}

#[cfg(test)]
mod tests;
