use super::*;
use proptest::prelude::*;

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

fn cur(p: usize) -> Vec<Region> {
    vec![Region::point(p)]
}

fn apply(text: &mut Vec<char>, e: &Edit) {
    let n = e.removed.chars().count();
    assert_eq!(
        text[e.pos..e.pos + n].iter().collect::<String>(),
        e.removed,
        "edit removed text must match buffer"
    );
    text.splice(e.pos..e.pos + n, e.inserted.chars());
}

fn apply_step(text: &mut Vec<char>, s: &UndoStep) -> Vec<Region> {
    for e in &s.edits {
        apply(text, e);
    }
    s.selection.clone()
}

/// Test helper: a buffer that records into a history.
struct Doc {
    text: Vec<char>,
    h: UndoHistory,
    sel: Vec<Region>,
    now: u64,
}

impl Doc {
    fn new() -> Self {
        Self {
            text: vec![],
            h: UndoHistory::new(),
            sel: cur(0),
            now: 0,
        }
    }
    fn s(&self) -> String {
        self.text.iter().collect()
    }
    fn at(&mut self, now: u64) -> &mut Self {
        self.now = now;
        self
    }
    fn edit(&mut self, cmd: &str, pos: usize, removed: usize, ins: &str, caret: usize) {
        let rem: String = self.text[pos..pos + removed].iter().collect();
        let e = Edit::new(pos, rem, ins);
        apply(&mut self.text, &e);
        self.h.begin(cmd, self.sel.clone(), ms(self.now));
        self.h.record(e);
        self.sel = cur(caret);
        self.h.commit(self.sel.clone());
        self.now += 10;
    }
    /// Type text one char at a time at the end.
    fn type_str(&mut self, s: &str) {
        for c in s.chars() {
            let p = self.text.len();
            self.edit("insert", p, 0, &c.to_string(), p + 1);
        }
    }
    fn backspace(&mut self) {
        let p = self.text.len();
        self.edit("left_delete", p - 1, 1, "", p - 1);
    }
    fn undo(&mut self) -> bool {
        match self.h.undo() {
            Some(s) => {
                self.sel = apply_step(&mut self.text, &s);
                true
            }
            None => false,
        }
    }
    fn redo(&mut self) -> bool {
        match self.h.redo() {
            Some(s) => {
                self.sel = apply_step(&mut self.text, &s);
                true
            }
            None => false,
        }
    }
    fn undo_all(&mut self) {
        while self.undo() {}
    }
}

#[test]
fn edit_change_and_inverse() {
    let e = Edit::new(3, "héllo", "x");
    assert_eq!(e.change(), Change::replace(3, 5, 1));
    assert_eq!(e.inverse(), Edit::new(3, "x", "héllo"));
    assert_eq!(e.inverse().inverse(), e);
}

#[test]
fn basic_undo_redo_and_selections() {
    let mut h = UndoHistory::new();
    h.begin("cut", cur(5), ms(0));
    h.record(Edit::new(2, "abc", ""));
    h.record(Edit::new(0, "", "Z"));
    h.commit(cur(1));
    let u = h.undo().unwrap();
    assert_eq!(
        u.edits,
        vec![Edit::new(0, "Z", ""), Edit::new(2, "", "abc")]
    );
    assert_eq!(u.selection, cur(5));
    assert!(h.undo().is_none());
    let r = h.redo().unwrap();
    assert_eq!(
        r.edits,
        vec![Edit::new(2, "abc", ""), Edit::new(0, "", "Z")]
    );
    assert_eq!(r.selection, cur(1));
    assert!(h.redo().is_none());
}

#[test]
fn empty_transaction_discarded() {
    let mut h = UndoHistory::new();
    h.begin("noop", cur(0), ms(0));
    h.commit(cur(0));
    h.begin("noop", cur(0), ms(0));
    h.record(Edit::new(0, "", ""));
    h.commit(cur(0));
    assert!(!h.can_undo());
    assert!(!h.is_dirty());
    assert!(!h.in_transaction());
}

#[test]
fn abort_and_begin_replaces() {
    let mut h = UndoHistory::new();
    h.begin("a", cur(0), ms(0));
    h.record(Edit::new(0, "", "x"));
    h.abort();
    assert!(!h.in_transaction());
    h.begin("a", cur(0), ms(0));
    h.record(Edit::new(0, "", "x"));
    h.begin("b", cur(0), ms(0));
    h.record(Edit::new(0, "", "y"));
    h.commit(cur(1));
    assert_eq!(h.transaction_count(), 1);
    assert_eq!(h.undo().unwrap().edits, vec![Edit::new(0, "y", "")]);
}

#[test]
fn redo_branch_discarded() {
    let mut d = Doc::new();
    d.edit("a", 0, 0, "x", 1);
    d.edit("b", 1, 0, "y", 2);
    d.undo();
    assert!(d.h.can_redo());
    d.edit("c", 1, 0, "z", 2);
    assert!(!d.h.can_redo());
    assert_eq!(d.s(), "xz");
    d.undo_all();
    assert_eq!(d.s(), "");
}

#[test]
fn coalesce_typing_word_by_word() {
    let mut d = Doc::new();
    d.type_str("hello world foo");
    assert_eq!(d.h.transaction_count(), 3);
    d.undo();
    assert_eq!(d.s(), "hello world");
    d.undo();
    assert_eq!(d.s(), "hello");
    d.undo();
    assert_eq!(d.s(), "");
    assert_eq!(d.sel, cur(0));
    d.redo();
    assert_eq!(d.s(), "hello");
    assert_eq!(d.sel, cur(5));
}

#[test]
fn coalesced_insert_is_single_edit() {
    let mut d = Doc::new();
    d.type_str("abc");
    let u = d.h.undo().unwrap();
    assert_eq!(u.edits, vec![Edit::new(0, "abc", "")]);
}

#[test]
fn newline_is_a_boundary() {
    let mut d = Doc::new();
    d.type_str("ab");
    d.edit("insert", 2, 0, "\n", 3);
    d.type_str("cd");
    // "ab" | "\n" | "cd"
    assert_eq!(d.h.transaction_count(), 3);
    d.undo();
    assert_eq!(d.s(), "ab\n");
    d.undo();
    assert_eq!(d.s(), "ab");
}

#[test]
fn non_contiguous_insert_does_not_merge() {
    let mut d = Doc::new();
    d.type_str("abc");
    d.edit("insert", 0, 0, "x", 1);
    assert_eq!(d.h.transaction_count(), 2);
}

#[test]
fn different_command_does_not_merge() {
    let mut d = Doc::new();
    d.type_str("abc");
    d.edit("paste", 3, 0, "d", 4);
    d.edit("paste", 4, 0, "e", 5);
    assert_eq!(d.h.transaction_count(), 3); // paste is not coalescable
}

#[test]
fn left_delete_coalesces_and_class_boundary() {
    let mut d = Doc::new();
    d.edit("paste", 0, 0, "foo bar", 7);
    for _ in 0..3 {
        d.backspace(); // "bar"
    }
    assert_eq!(d.h.transaction_count(), 2);
    d.backspace(); // the space: word -> whitespace, new step
    assert_eq!(d.h.transaction_count(), 3);
    d.backspace(); // 'o' after space: ws -> word, same step
    d.backspace();
    d.backspace();
    assert_eq!(d.s(), "");
    assert_eq!(d.h.transaction_count(), 3);
    d.undo();
    assert_eq!(d.s(), "foo ");
    d.undo();
    assert_eq!(d.s(), "foo bar");
}

#[test]
fn left_delete_merge_content() {
    let mut d = Doc::new();
    d.edit("paste", 0, 0, "abcd", 4);
    d.backspace();
    d.backspace();
    let u = d.h.undo().unwrap();
    assert_eq!(u.edits, vec![Edit::new(2, "", "cd")]);
}

#[test]
fn right_delete_coalesces() {
    let mut d = Doc::new();
    d.edit("paste", 0, 0, "abcd", 4);
    d.sel = cur(1);
    for _ in 0..3 {
        d.edit("right_delete", 1, 1, "", 1);
    }
    assert_eq!(d.s(), "a");
    assert_eq!(d.h.transaction_count(), 2);
    let u = d.h.undo().unwrap();
    assert_eq!(u.edits, vec![Edit::new(1, "", "bcd")]);
}

#[test]
fn delete_then_insert_do_not_merge() {
    let mut d = Doc::new();
    d.type_str("abc");
    d.backspace();
    assert_eq!(d.h.transaction_count(), 2);
}

#[test]
fn time_gap_breaks_coalescing() {
    let mut d = Doc::new();
    d.at(0).type_str("ab"); // times 0, 10
    d.at(10 + 1000).type_str("c"); // gap exactly 1000: merges
    assert_eq!(d.h.transaction_count(), 1);
    d.at(d.now + 1001).type_str("d");
    assert_eq!(d.h.transaction_count(), 2);
    d.h.config_mut().coalesce_gap = ms(5);
    d.at(d.now + 6).type_str("e");
    assert_eq!(d.h.transaction_count(), 3);
}

#[test]
fn explicit_break() {
    let mut d = Doc::new();
    d.type_str("ab");
    d.h.break_coalescing();
    d.type_str("cd");
    assert_eq!(d.h.transaction_count(), 2);
}

#[test]
fn undo_redo_break_coalescing() {
    let mut d = Doc::new();
    d.type_str("ab");
    d.edit("paste", 2, 0, "X", 3);
    d.undo();
    d.redo();
    d.type_str("c");
    assert_eq!(d.h.transaction_count(), 3);
    d.undo();
    d.type_str("zz");
    d.undo();
    assert_eq!(d.s(), "abX");
}

#[test]
fn custom_coalescable_set() {
    let mut d = Doc::new();
    d.h.config_mut().coalescable.clear();
    d.type_str("abc");
    assert_eq!(d.h.transaction_count(), 3);
    let mut d = Doc::new();
    d.h.config_mut().coalescable.insert("insert_text".into());
    d.edit("insert_text", 0, 0, "a", 1);
    d.edit("insert_text", 1, 0, "b", 2);
    assert_eq!(d.h.transaction_count(), 1);
}

#[test]
fn multi_cursor_typing_coalesces() {
    let mut text: Vec<char> = "a\nb".chars().collect();
    let mut h = UndoHistory::new();
    let mut sel = vec![Region::point(1), Region::point(3)];
    // Type "x" at both carets; apply from the end so positions stay valid.
    for (i, c) in ["x", "y"].iter().enumerate() {
        h.begin("insert", sel.clone(), ms(i as u64));
        let (p1, p2) = (sel[0].a, sel[1].a);
        for p in [p2, p1] {
            let e = Edit::new(p, "", *c);
            apply(&mut text, &e);
            h.record(e);
        }
        sel = vec![Region::point(p1 + 1), Region::point(p2 + 2)];
        h.commit(sel.clone());
    }
    assert_eq!(text.iter().collect::<String>(), "axy\nbxy");
    assert_eq!(h.transaction_count(), 1);
    let u = h.undo().unwrap();
    apply_step(&mut text, &u);
    assert_eq!(text.iter().collect::<String>(), "a\nb");
    assert_eq!(u.selection, vec![Region::point(1), Region::point(3)]);
}

#[test]
fn soft_undo_walks_selection_entries() {
    let mut d = Doc::new();
    d.edit("insert", 0, 0, "abc", 3);
    d.h.record_selection_change(cur(3), cur(1));
    d.h.record_selection_change(cur(1), cur(2));
    let s = d.h.soft_undo().unwrap();
    assert!(s.edits.is_empty());
    assert_eq!(s.selection, cur(1));
    let s = d.h.soft_undo().unwrap();
    assert_eq!(s.selection, cur(3));
    let s = d.h.soft_undo().unwrap();
    assert_eq!(s.edits, vec![Edit::new(0, "abc", "")]);
    assert_eq!(s.selection, cur(0));
    assert!(d.h.soft_undo().is_none());
    let s = d.h.soft_redo().unwrap();
    assert_eq!(s.edits, vec![Edit::new(0, "", "abc")]);
    assert_eq!(d.h.soft_redo().unwrap().selection, cur(1));
    assert_eq!(d.h.soft_redo().unwrap().selection, cur(2));
    assert!(d.h.soft_redo().is_none());
}

#[test]
fn plain_undo_skips_selection_entries() {
    let mut d = Doc::new();
    d.edit("insert", 0, 0, "abc", 3);
    d.h.record_selection_change(cur(3), cur(1));
    d.sel = cur(1);
    d.edit("paste", 1, 0, "Q", 2);
    d.h.record_selection_change(cur(2), cur(0));
    let u = d.h.undo().unwrap();
    assert_eq!(u.edits, vec![Edit::new(1, "Q", "")]);
    assert_eq!(u.selection, cur(1));
    let u = d.h.undo().unwrap();
    assert_eq!(u.edits, vec![Edit::new(0, "abc", "")]);
    assert!(d.h.undo().is_none());
    // Plain redo also skips them.
    assert_eq!(d.h.redo().unwrap().edits, vec![Edit::new(0, "", "abc")]);
    assert_eq!(d.h.redo().unwrap().edits, vec![Edit::new(1, "", "Q")]);
    assert!(d.h.redo().is_none());
}

#[test]
fn selection_change_noop_ignored_and_breaks_coalescing() {
    let mut d = Doc::new();
    d.type_str("ab");
    d.h.undo();
    d.h.redo();
    d.h.record_selection_change(cur(2), cur(2));
    assert!(!d.h.can_soft_redo());
    d.h.record_selection_change(cur(2), cur(0));
    d.type_str("c"); // pos 2 != caret but regardless: entry before is a selection
    assert_eq!(d.h.transaction_count(), 2);
}

#[test]
fn selection_change_discards_redo() {
    let mut d = Doc::new();
    d.edit("a", 0, 0, "x", 1);
    d.undo();
    d.h.record_selection_change(cur(0), cur(5));
    assert!(!d.h.can_redo());
    assert!(!d.h.is_dirty()); // saved at 0 edits, still reachable
}

#[test]
fn selection_entries_capped() {
    let mut h = UndoHistory::new();
    h.config_mut().max_selection_entries = 3;
    for i in 0..10 {
        h.record_selection_change(cur(i), cur(i + 1));
    }
    let mut n = 0;
    let mut last = None;
    while let Some(s) = h.soft_undo() {
        n += 1;
        last = Some(s.selection);
    }
    assert_eq!(n, 3);
    assert_eq!(last, Some(cur(7))); // oldest kept entry began at 7
}

#[test]
fn selection_cap_counts_only_consecutive_runs() {
    let mut d = Doc::new();
    d.h.config_mut().max_selection_entries = 2;
    for _ in 0..3 {
        d.edit("paste", 0, 0, "x", 1);
        d.h.record_selection_change(cur(1), cur(0));
        d.h.record_selection_change(cur(0), cur(1));
    }
    let mut n = 0;
    while d.h.soft_undo().is_some() {
        n += 1;
    }
    assert_eq!(n, 9);
}

#[test]
fn dirty_basic() {
    let mut d = Doc::new();
    assert!(!d.h.is_dirty());
    d.edit("a", 0, 0, "x", 1);
    assert!(d.h.is_dirty());
    d.h.mark_saved();
    assert!(!d.h.is_dirty());
    d.edit("a", 1, 0, "y", 2);
    assert!(d.h.is_dirty());
    d.undo();
    assert!(!d.h.is_dirty());
    d.undo();
    assert!(d.h.is_dirty());
    d.redo();
    assert!(!d.h.is_dirty());
}

#[test]
fn dirty_selection_changes_ignored() {
    let mut d = Doc::new();
    d.edit("a", 0, 0, "x", 1);
    d.h.mark_saved();
    d.h.record_selection_change(cur(1), cur(0));
    assert!(!d.h.is_dirty());
    d.h.soft_undo();
    assert!(!d.h.is_dirty());
}

#[test]
fn dirty_saved_in_discarded_branch_never_clean() {
    let mut d = Doc::new();
    d.edit("a", 0, 0, "x", 1);
    d.edit("b", 1, 0, "y", 2);
    d.h.mark_saved();
    d.undo();
    d.undo();
    d.edit("c", 0, 0, "z", 1); // discards saved branch
    assert!(d.h.is_dirty());
    d.undo();
    assert!(
        d.h.is_dirty(),
        "text equals original but not the saved state"
    );
    d.redo();
    assert!(d.h.is_dirty());
    d.h.mark_saved();
    assert!(!d.h.is_dirty());
}

#[test]
fn dirty_saved_at_undone_point_survives_new_edit_if_prefix() {
    let mut d = Doc::new();
    d.edit("a", 0, 0, "x", 1);
    d.edit("b", 1, 0, "y", 2);
    d.undo();
    d.h.mark_saved(); // saved at 1 edit
    d.edit("c", 1, 0, "z", 2); // truncates redo only
    assert!(d.h.is_dirty());
    d.undo();
    assert!(!d.h.is_dirty());
}

#[test]
fn typing_after_save_does_not_merge() {
    let mut d = Doc::new();
    d.type_str("ab");
    d.h.mark_saved();
    d.type_str("c");
    assert!(d.h.is_dirty());
    d.undo();
    assert_eq!(d.s(), "ab");
    assert!(!d.h.is_dirty());
}

#[test]
fn memory_cap_drops_oldest() {
    let mut d = Doc::new();
    d.h.config_mut().max_transactions = Some(2);
    d.edit("a", 0, 0, "1", 1);
    d.edit("b", 1, 0, "2", 2);
    d.edit("c", 2, 0, "3", 3);
    d.edit("d", 3, 0, "4", 4);
    assert_eq!(d.h.transaction_count(), 2);
    d.undo_all();
    assert_eq!(d.s(), "12");
}

#[test]
fn a_cap_of_zero_keeps_nothing() {
    let mut d = Doc::new();
    d.edit("a", 0, 0, "1", 1);
    d.h.set_max_transactions(Some(0));
    assert_eq!(d.h.transaction_count(), 0);
    for i in 0..1000 {
        d.edit("b", i + 1, 0, "2", i + 2);
    }
    assert_eq!(d.h.transaction_count(), 0);
    assert!(!d.h.can_undo());
    assert_eq!(d.s().len(), 1001);
}

#[test]
fn memory_cap_dirty_tracking() {
    let mut d = Doc::new();
    d.h.config_mut().max_transactions = Some(2);
    d.edit("a", 0, 0, "1", 1);
    d.h.mark_saved();
    d.edit("b", 1, 0, "2", 2);
    assert!(d.h.is_dirty());
    d.edit("c", 2, 0, "3", 3); // drops "a"; saved state still reachable? yes: after "a"
    assert_eq!(d.h.transaction_count(), 2);
    d.undo();
    d.undo();
    assert_eq!(d.s(), "1");
    assert!(!d.h.is_dirty());
    // Saved state lost once it falls off the front.
    d.edit("x", 1, 0, "9", 2);
    d.edit("y", 2, 0, "8", 3);
    d.edit("z", 3, 0, "7", 4);
    d.undo_all();
    assert!(d.h.is_dirty());
}

#[test]
fn clear_resets() {
    let mut d = Doc::new();
    d.type_str("abc");
    d.h.clear();
    assert!(!d.h.can_undo() && !d.h.is_dirty() && !d.h.can_soft_undo());
}

// ---------------------------------------------------------------- proptests

#[derive(Clone, Debug)]
enum Op {
    Tx(u8, Vec<(usize, usize, String)>, bool),
    Undo,
    Redo,
    SoftUndo,
    SoftRedo,
    SelChange(usize),
    Save,
    Break,
}

fn op_strategy() -> impl Strategy<Value = Op> {
    let edit = (any::<usize>(), 0usize..4, "[ab _\n]{0,3}");
    prop_oneof![
        6 => (0u8..4, prop::collection::vec(edit, 1..3), any::<bool>())
            .prop_map(|(c, e, w)| Op::Tx(c, e, w)),
        3 => Just(Op::Undo),
        2 => Just(Op::Redo),
        1 => Just(Op::SoftUndo),
        1 => Just(Op::SoftRedo),
        2 => (0usize..50).prop_map(Op::SelChange),
        1 => Just(Op::Save),
        1 => Just(Op::Break),
    ]
}

const CMDS: [&str; 4] = ["insert", "left_delete", "right_delete", "other"];

/// Independent model entry (used when coalescing is off, so entries map 1:1).
struct M {
    edit: bool,
    t_before: Vec<char>,
    s_before: Vec<Region>,
    t_after: Vec<char>,
    s_after: Vec<Region>,
}

fn run(ops: Vec<Op>, coalesce: bool) {
    let mut h = UndoHistory::new();
    if !coalesce {
        h.config_mut().coalescable.clear();
    }
    let mut text: Vec<char> = "start".chars().collect();
    let original = text.clone();
    let mut head = text.clone();
    let mut sel = cur(0);
    let mut model: Vec<M> = Vec::new();
    let mut mc = 0usize;
    let mut now = 0u64;
    let mut saved_text = text.clone();
    let mut seen: Vec<Vec<char>> = vec![text.clone()];

    for op in ops {
        now += 100;
        match op {
            Op::Tx(c, edits, with_sel) => {
                let t_before = text.clone();
                let s_before = sel.clone();
                h.begin(CMDS[c as usize], s_before.clone(), ms(now));
                let mut real = false;
                for (p, n, s) in edits {
                    let pos = p % (text.len() + 1);
                    let n = n.min(text.len() - pos);
                    real |= n > 0 || !s.is_empty();
                    let e = Edit::new(pos, text[pos..pos + n].iter().collect::<String>(), s);
                    apply(&mut text, &e);
                    h.record(e);
                }
                if with_sel && real {
                    sel = cur(text.len() / 2);
                }
                h.commit(sel.clone());
                if real {
                    model.truncate(mc);
                    model.push(M {
                        edit: true,
                        t_before,
                        s_before,
                        t_after: text.clone(),
                        s_after: sel.clone(),
                    });
                    mc += 1;
                    head = text.clone();
                    if !seen.contains(&text) {
                        seen.push(text.clone());
                    }
                }
            }
            Op::SelChange(p) => {
                let new = cur(p);
                h.record_selection_change(sel.clone(), new.clone());
                if sel != new {
                    model.truncate(mc);
                    model.push(M {
                        edit: false,
                        t_before: text.clone(),
                        s_before: sel.clone(),
                        t_after: text.clone(),
                        s_after: new.clone(),
                    });
                    mc += 1;
                    sel = new;
                    head = text.clone();
                }
            }
            Op::Break => h.break_coalescing(),
            Op::Save => {
                h.mark_saved();
                saved_text = text.clone();
            }
            Op::Undo | Op::SoftUndo => {
                let idx = if matches!(op, Op::Undo) {
                    model[..mc].iter().rposition(|m| m.edit)
                } else {
                    mc.checked_sub(1)
                };
                let step = if matches!(op, Op::Undo) {
                    h.undo()
                } else {
                    h.soft_undo()
                };
                if !coalesce {
                    assert_eq!(step.is_some(), idx.is_some());
                }
                if let Some(step) = step {
                    sel = apply_step(&mut text, &step);
                    if !coalesce {
                        let m = &model[idx.unwrap()];
                        assert_eq!(text, m.t_before);
                        assert_eq!(sel, m.s_before);
                        mc = idx.unwrap();
                    }
                    assert!(seen.contains(&text));
                }
            }
            Op::Redo | Op::SoftRedo => {
                let idx = if matches!(op, Op::Redo) {
                    model[mc..].iter().position(|m| m.edit).map(|i| i + mc)
                } else {
                    (mc < model.len()).then_some(mc)
                };
                let step = if matches!(op, Op::Redo) {
                    h.redo()
                } else {
                    h.soft_redo()
                };
                if !coalesce {
                    assert_eq!(step.is_some(), idx.is_some());
                }
                if let Some(step) = step {
                    sel = apply_step(&mut text, &step);
                    if !coalesce {
                        let m = &model[idx.unwrap()];
                        assert_eq!(text, m.t_after);
                        assert_eq!(sel, m.s_after);
                        mc = idx.unwrap() + 1;
                    }
                    assert!(seen.contains(&text));
                }
            }
        }
        if !h.is_dirty() {
            assert_eq!(text, saved_text, "clean implies text equals saved text");
        }
    }
    h.break_coalescing();
    while let Some(s) = h.undo() {
        apply_step(&mut text, &s);
        assert!(seen.contains(&text));
    }
    assert_eq!(text, original);
    while let Some(s) = h.redo() {
        apply_step(&mut text, &s);
    }
    assert_eq!(text, head);
}

proptest! {
    #[test]
    fn model_without_coalescing(ops in prop::collection::vec(op_strategy(), 0..60)) {
        run(ops, false);
    }

    #[test]
    fn invariants_with_coalescing(ops in prop::collection::vec(op_strategy(), 0..60)) {
        run(ops, true);
    }
}

#[test]
fn clear_makes_the_state_saved_and_mark_unsaved_undoes_that() {
    let mut d = Doc::new();
    d.edit("a", 0, 0, "x", 1);
    assert!(d.h.is_dirty());
    d.h.clear();
    assert!(!d.h.is_dirty(), "clear: the current state counts as saved");
    assert!(!d.h.can_undo());
    d.edit("a", 1, 0, "y", 2);
    d.h.clear();
    d.h.mark_unsaved();
    assert!(d.h.is_dirty());
    assert!(!d.h.can_undo());
    d.h.mark_saved();
    assert!(!d.h.is_dirty());
}
