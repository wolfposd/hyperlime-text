use hl_text::{Change, Region};
use serde_json::{Value, json};

use crate::folds::{DisplayLine, FoldIndex, Folds, foldable_at, regions_by_level};
use crate::testing::view;
use crate::{MonospaceLayout, View};

const CODE: &str = "fn a() {\n    x;\n    y;\n}\nfn b() {\n    if z {\n        w;\n    }\n}\n";

fn run(v: &mut View, name: &str, args: Value) {
    v.run_command(name, &args);
}

fn caret_line(v: &View) -> usize {
    v.buffer().line_of(v.selection().first().unwrap().b)
}

#[test]
fn model_fold_merge_unfold() {
    let mut f = Folds::new();
    f.fold([Region::new(5, 10), Region::new(8, 12), Region::new(20, 25)]);
    assert_eq!(
        f.folded_regions(),
        &[Region::new(5, 12), Region::new(20, 25)]
    );
    assert!(f.is_folded(6) && !f.is_folded(5) && !f.is_folded(12));
    let gone = f.unfold(&[Region::point(22)]);
    assert_eq!(gone, vec![Region::new(20, 25)]);
    assert_eq!(f.unfold_all().len(), 1);
    assert!(f.is_empty());
}

#[test]
fn model_maps_through_edits() {
    let mut f = Folds::new();
    f.fold([Region::new(10, 20)]);
    f.map(&Change::insert(2, 3));
    assert_eq!(f.folded_regions(), &[Region::new(13, 23)]);
    f.map(&Change::insert(13, 1)); // at the start: shifts
    assert_eq!(f.folded_regions(), &[Region::new(14, 24)]);
    f.map(&Change::insert(24, 5)); // at the end: untouched
    assert_eq!(f.folded_regions(), &[Region::new(14, 24)]);
    f.map(&Change::delete(0, 4));
    assert_eq!(f.folded_regions(), &[Region::new(10, 20)]);
    f.map(&Change::insert(15, 1)); // inside: unfolds
    assert!(f.is_empty());
    f.fold([Region::new(10, 20)]);
    f.map(&Change::delete(18, 4)); // overlaps the end
    assert!(f.is_empty());
}

#[test]
fn detection_is_indentation_based() {
    let v = view(CODE);
    let b = v.buffer();
    let r = foldable_at(b, 4, 0).unwrap();
    // From the end of line 0 to the end of line 2; the closing brace stays.
    assert_eq!(b.substr(r), "\n    x;\n    y;");
    assert!(foldable_at(b, 4, 1).is_none());
    assert!(foldable_at(b, 4, 3).is_none());
    let r5 = foldable_at(b, 4, 5).unwrap();
    assert_eq!(b.line_of(r5.end()), 6);
    assert!(v.is_foldable_line(4) && !v.is_foldable_line(6));
    // Blank lines inside a block belong to it, trailing ones do not.
    let v = view("a\n  b\n\n  c\n\nd\n");
    let r = foldable_at(v.buffer(), 4, 0).unwrap();
    assert_eq!(v.buffer().line_of(r.end()), 3);
}

#[test]
fn levels() {
    let v = view(CODE);
    assert_eq!(regions_by_level(v.buffer(), 4, 1).len(), 2);
    let l2 = regions_by_level(v.buffer(), 4, 2);
    assert_eq!(l2.len(), 1);
    assert_eq!(v.buffer().line_of(l2[0].begin()), 5);
    assert!(regions_by_level(v.buffer(), 4, 3).is_empty());
}

#[test]
fn fold_command_selection_and_caret_line() {
    let mut v = view(CODE);
    run(&mut v, "fold", Value::Null);
    assert_eq!(v.folds().folded_regions().len(), 1);
    let idx = v.fold_index();
    assert!(idx.is_hidden(1) && idx.is_hidden(2) && !idx.is_hidden(3));
    // Caret on a non-foldable inner line folds the enclosing block.
    let mut v = view("fn a() {\n    x|;\n}\n");
    run(&mut v, "fold", Value::Null);
    assert_eq!(v.folds().folded_regions().len(), 1);
    // The caret was inside: it moves to the fold start.
    assert_eq!(v.selection().first().unwrap(), Region::point(8));
    // A non-empty selection folds exactly it.
    let mut v = view("ab[cde|]f");
    run(&mut v, "fold", Value::Null);
    assert_eq!(v.folds().folded_regions(), &[Region::new(2, 5)]);
}

#[test]
fn unfold_all_and_by_level() {
    let mut v = view(CODE);
    run(&mut v, "fold_by_level", json!({"level": 1}));
    assert_eq!(v.folds().folded_regions().len(), 2);
    run(&mut v, "fold_by_level", json!({"level": 2}));
    assert_eq!(v.folds().folded_regions().len(), 1);
    run(&mut v, "unfold_all", Value::Null);
    assert!(v.folds().is_empty());
    run(&mut v, "fold_by_level", json!({"level": 1}));
    run(&mut v, "move_to", json!({"to": "bof"}));
    run(&mut v, "unfold", Value::Null);
    assert_eq!(v.folds().folded_regions().len(), 1);
    assert!(matches!(
        v.run_command("fold_by_level", &json!({})),
        crate::CommandResult::Error(_)
    ));
}

#[test]
fn toggle_fold_by_line() {
    let mut v = view(CODE);
    run(&mut v, "toggle_fold", json!({"line": 4}));
    assert_eq!(v.folds().folded_regions().len(), 1);
    run(&mut v, "toggle_fold", json!({"line": 4}));
    assert!(v.folds().is_empty());
}

#[test]
fn vertical_motion_treats_a_fold_as_one_line() {
    let mut v = view("fn a() {\n    x;\n}\nz\n");
    run(&mut v, "fold", Value::Null);
    assert_eq!(v.folds().folded_regions().len(), 1);
    run(&mut v, "move", json!({"by": "lines", "forward": true}));
    assert_eq!(caret_line(&v), 2);
    run(&mut v, "move", json!({"by": "lines", "forward": false}));
    assert_eq!(caret_line(&v), 0);
    // End of a folded line is the end of the whole displayed line.
    run(&mut v, "move_to", json!({"to": "hardeol"}));
    assert_eq!(v.selection().first().unwrap().b, 8 + 7);
}

#[test]
fn horizontal_motion_jumps_over_a_fold() {
    let mut v = view("ab[cd|]ef");
    run(&mut v, "fold", Value::Null);
    run(&mut v, "move_to", json!({"to": "bof"}));
    run(&mut v, "move", json!({"by": "characters", "forward": true}));
    run(&mut v, "move", json!({"by": "characters", "forward": true}));
    assert_eq!(v.selection().first().unwrap().b, 2);
    run(&mut v, "move", json!({"by": "characters", "forward": true}));
    assert_eq!(v.selection().first().unwrap().b, 4, "jumps over the fold");
    assert_eq!(v.folds().folded_regions().len(), 1);
    run(
        &mut v,
        "move",
        json!({"by": "characters", "forward": false}),
    );
    assert_eq!(v.selection().first().unwrap().b, 2);
}

#[test]
fn motion_with_wrap_layout_skips_folds() {
    let mut v = view("fn a() {\n    x;\n}\nz\n");
    v.settings_mut().word_wrap = true;
    run(&mut v, "fold", Value::Null);
    let mut layout = MonospaceLayout::new(40);
    v.run_command_with_layout(
        "move",
        &json!({"by": "lines", "forward": true}),
        &mut layout,
    );
    assert_eq!(caret_line(&v), 2);
}

#[test]
fn selection_inside_fold_unfolds() {
    let mut v = view("ab[cd|]ef");
    run(&mut v, "fold", Value::Null);
    let mut sel = hl_selection::Selection::new();
    sel.set_single(Region::point(3));
    v.set_selection(sel);
    assert!(v.folds().is_empty());
}

#[test]
fn edits_shift_or_unfold() {
    let mut v = view("one\n  two\n  three\nfour");
    run(&mut v, "fold", Value::Null);
    assert_eq!(v.folds().folded_regions().len(), 1);
    // Typing at the fold start (caret before the marker) shifts it.
    run(&mut v, "move_to", json!({"to": "bof"}));
    run(&mut v, "insert", json!({"characters": "X"}));
    assert_eq!(v.folds().folded_regions().len(), 1);
    assert_eq!(v.folds().folded_regions()[0].begin(), 4);
    // Typing after the fold keeps it.
    run(&mut v, "move_to", json!({"to": "eof"}));
    run(&mut v, "insert", json!({"characters": "!"}));
    assert_eq!(v.folds().folded_regions().len(), 1);
    // Editing inside it unfolds.
    run(&mut v, "move_to", json!({"to": "bof"}));
    run(&mut v, "move", json!({"by": "lines", "forward": true}));
    assert!(v.folds().folded_regions().len() == 1);
    v.apply_replacements("t", vec![(Region::new(6, 7), "Z".into())], false);
    assert!(v.folds().is_empty());
}

#[test]
fn display_line_maps_columns() {
    let v = view("abcdef\nxy");
    let mut f = Folds::new();
    f.fold([Region::new(2, 4)]);
    let d = DisplayLine::new(v.buffer(), &f, 0);
    assert_eq!(d.text(v.buffer()), "ab\u{2026}ef");
    assert_eq!(d.col_of(2), 2);
    assert_eq!(d.col_of(3), 2);
    assert_eq!(d.col_of(4), 3);
    assert_eq!(d.col_of(6), 5);
    assert_eq!(d.pos_of(2), 2);
    assert_eq!(d.pos_of(3), 4);
    assert_eq!(d.pos_of(5), 6);
    assert_eq!(d.markers(), vec![(2, Region::new(2, 4))]);
    // A multi-line fold joins the end line's tail onto the start line.
    let v = view("ab\ncd\nef");
    let mut f = Folds::new();
    f.fold([Region::new(2, 7)]);
    let d = DisplayLine::new(v.buffer(), &f, 0);
    assert_eq!(d.text(v.buffer()), "ab\u{2026}f");
    assert_eq!(d.end_line, 2);
    let idx = FoldIndex::new(v.buffer(), &f);
    assert!(idx.is_hidden(1) && idx.is_hidden(2) && !idx.is_hidden(0));
    assert_eq!(idx.visible_count(3), 1);
}

#[test]
fn fold_index_visible_mapping() {
    let v = view("0\n1\n2\n3\n4\n5\n6\n");
    let b = v.buffer();
    let mut f = Folds::new();
    f.fold([
        Region::new(b.line_region(1).b, b.line_region(3).b),
        Region::new(b.line_region(4).b, b.line_region(5).b),
    ]);
    let idx = FoldIndex::new(b, &f);
    // Lines 2, 3 and 5 are hidden.
    assert_eq!(idx.visible_count(8), 5);
    let shown: Vec<usize> = (0..5).map(|v| idx.line_at_visible(v)).collect();
    assert_eq!(shown, vec![0, 1, 4, 6, 7]);
    assert_eq!(idx.visible_index(6), 3);
    assert_eq!(idx.visible_index(3), 1, "hidden line maps to its start");
    assert_eq!(idx.display_end(1), 3);
    assert_eq!(idx.display_start(5), 4);
}

#[test]
fn display_line_with_inline_gaps() {
    let gap = |at: usize, cells: usize| crate::folds::Gap { at, cells };
    let mut v = view("abcd\nxy");
    v.set_inline_gaps(vec![gap(2, 3), gap(0, 1)]);
    let d = v.display_line(0);
    let g = crate::GAP_CHAR;
    assert_eq!(d.text(v.buffer()), format!("{g}ab{g}{g}{g}cd"));
    assert!(!d.is_plain() && !d.has_markers());
    // A caret at a gap is drawn before it; the text at the gap after it.
    assert_eq!(d.col_of(0), 0);
    assert_eq!(d.col_of(1), 2);
    assert_eq!(d.col_of(2), 3);
    assert_eq!(d.col_of(3), 7);
    assert_eq!(d.col_of(4), 8);
    // Every column of a gap maps to its position.
    for c in 3..=6 {
        assert_eq!(d.pos_of(c), 2, "col {c}");
    }
    assert_eq!(d.pos_of(7), 3);
    assert_eq!(d.pos_of(8), 4);
    assert_eq!(d.gaps(), vec![(0, gap(0, 1)), (3, gap(2, 3))]);
    assert_eq!(d.len(), 8);
    // Line 1 has no gaps.
    assert!(v.display_line(1).is_plain());

    // A gap inside a fold is hidden; one at the fold's start shows before
    // the marker; one at the end of the line shows at the end.
    let mut v = view("abcdef");
    v.set_inline_gaps(vec![gap(1, 1), gap(3, 2), gap(6, 1)]);
    v.fold_regions(vec![hl_text::Region::new(1, 4)]);
    let d = v.display_line(0);
    let m = crate::MARKER_CHAR;
    assert_eq!(d.text(v.buffer()), format!("a{g}{m}ef{g}"));
    assert_eq!(d.col_of(4), 3);
    assert_eq!(d.col_of(6), 5);
    assert!(v.has_display_pieces());
}
