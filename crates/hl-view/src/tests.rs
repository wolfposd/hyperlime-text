use std::time::Duration;

use proptest::prelude::*;
use serde_json::{Value, json};

use crate::testing::{assert_view, render, view, view_with_clock};
use crate::{CommandResult, View};

fn run(v: &mut View, cmd: &str, args: Value) -> CommandResult {
    v.run_command(cmd, &args)
}

fn type_str(v: &mut View, s: &str) {
    for c in s.chars() {
        run(v, "insert", json!({ "characters": c.to_string() }));
    }
}

fn mv(v: &mut View, by: &str, forward: bool, extend: bool) {
    run(
        v,
        "move",
        json!({"by": by, "forward": forward, "extend": extend}),
    );
}

fn mv_to(v: &mut View, to: &str, extend: bool) {
    run(v, "move_to", json!({"to": to, "extend": extend}));
}

// ---- DSL -----------------------------------------------------------------

#[test]
fn dsl_roundtrip() {
    for s in ["fo|o b[ar|]", "[|abc] d|", "|", "a\n|b\n[c|]"] {
        assert_eq!(render(&view(s)), s);
    }
}

#[test]
fn unknown_command_and_bad_args() {
    let mut v = view("|");
    assert_eq!(
        run(&mut v, "frobnicate", Value::Null),
        CommandResult::Unknown
    );
    assert!(matches!(
        run(&mut v, "insert", Value::Null),
        CommandResult::Error(_)
    ));
    assert!(matches!(
        run(&mut v, "move", json!({"by": "x"})),
        CommandResult::Error(_)
    ));
}

// ---- insert --------------------------------------------------------------

#[test]
fn insert_replaces_selection() {
    let mut v = view("fo[o b|]ar");
    run(&mut v, "insert", json!({"characters": "X"}));
    assert_view(&v, "foX|ar");
}

#[test]
fn insert_multi_cursor() {
    let mut v = view("a|b|c|");
    run(&mut v, "insert", json!({"characters": "xy"}));
    assert_view(&v, "axy|bxy|cxy|");
    let mut v = view("[a|]b[c|]");
    run(&mut v, "insert", json!({"characters": "-"}));
    assert_view(&v, "-|b-|");
}

#[test]
fn insert_normalizes_crlf() {
    let mut v = view("|");
    run(&mut v, "insert", json!({"characters": "a\r\nb"}));
    assert_view(&v, "a\nb|");
}

#[test]
fn auto_indent_newline() {
    let mut v = view("  \tfoo|");
    run(&mut v, "insert", json!({"characters": "\n"}));
    assert_view(&v, "  \tfoo\n  \t|");
    v.settings_mut().auto_indent = false;
    run(&mut v, "insert", json!({"characters": "\n"}));
    assert_view(&v, "  \tfoo\n  \t\n|");
}

#[test]
fn auto_indent_limited_to_caret_column() {
    let mut v = view("    f|oo");
    run(&mut v, "insert", json!({"characters": "\n"}));
    assert_view(&v, "    f\n    |oo");
    let mut v = view("  | foo");
    run(&mut v, "insert", json!({"characters": "\n"}));
    assert_view(&v, "  \n  | foo");
}

#[test]
fn auto_indent_multi_cursor() {
    let mut v = view("  a|\nb|");
    run(&mut v, "insert", json!({"characters": "\n"}));
    assert_view(&v, "  a\n  |\nb\n|");
}

#[test]
fn insert_tab_translates() {
    let mut v = view("ab|");
    v.settings_mut().translate_tabs_to_spaces = true;
    run(&mut v, "insert", json!({"characters": "\t"}));
    // A full tab_size (4 by default), whatever the column.
    assert_view(&v, "ab    |");
    run(&mut v, "insert", json!({"characters": "\t"}));
    assert_view(&v, "ab        |");
}

// ---- deletion ------------------------------------------------------------

#[test]
fn left_right_delete() {
    let mut v = view("ab|c");
    run(&mut v, "left_delete", Value::Null);
    assert_view(&v, "a|c");
    run(&mut v, "right_delete", Value::Null);
    assert_view(&v, "a|");
    run(&mut v, "right_delete", Value::Null);
    assert_view(&v, "a|");
    let mut v = view("|a");
    run(&mut v, "left_delete", Value::Null);
    assert_view(&v, "|a");
}

#[test]
fn delete_selection_and_multi() {
    let mut v = view("a[bc|]d");
    run(&mut v, "left_delete", Value::Null);
    assert_view(&v, "a|d");
    let mut v = view("a|b|c");
    run(&mut v, "left_delete", Value::Null);
    assert_view(&v, "|c");
    let mut v = view("a|b|c|d");
    run(&mut v, "right_delete", Value::Null);
    assert_view(&v, "a|");
}

#[test]
fn left_delete_joins_lines() {
    let mut v = view("a\n|b");
    run(&mut v, "left_delete", Value::Null);
    assert_view(&v, "a|b");
}

#[test]
fn left_delete_to_tab_stop() {
    let mut v = view("          |x");
    v.settings_mut().translate_tabs_to_spaces = true;
    run(&mut v, "left_delete", Value::Null);
    assert_view(&v, "        |x");
    run(&mut v, "left_delete", Value::Null);
    assert_view(&v, "    |x");
    // Not in leading whitespace: one char.
    let mut v = view("a   |");
    v.settings_mut().translate_tabs_to_spaces = true;
    run(&mut v, "left_delete", Value::Null);
    assert_view(&v, "a  |");
    // Without the setting: one char.
    let mut v = view("        |x");
    run(&mut v, "left_delete", Value::Null);
    assert_view(&v, "       |x");
}

#[test]
fn left_delete_tab_stop_multi_cursor_overlap() {
    let mut v = view("      |  |x");
    v.settings_mut().translate_tabs_to_spaces = true;
    run(&mut v, "left_delete", Value::Null);
    // Overlapping deletions are trimmed: the two carets remove 4 columns together.
    assert_view(&v, "    |x");
}

#[test]
fn delete_word_both_ways() {
    let mut v = view("foo bar| baz");
    run(&mut v, "delete_word", json!({"forward": false}));
    assert_view(&v, "foo | baz");
    let mut v = view("foo| bar baz");
    run(&mut v, "delete_word", json!({"forward": true}));
    assert_view(&v, "foo| baz");
    let mut v = view("a[b c|]d");
    run(&mut v, "delete_word", json!({"forward": true}));
    assert_view(&v, "a|d");
}

// ---- movement ------------------------------------------------------------

#[test]
fn move_characters() {
    let mut v = view("a|bc");
    mv(&mut v, "characters", true, false);
    assert_view(&v, "ab|c");
    mv(&mut v, "characters", false, false);
    mv(&mut v, "characters", false, false);
    mv(&mut v, "characters", false, false);
    assert_view(&v, "|abc");
    mv(&mut v, "characters", true, true);
    assert_view(&v, "[a|]bc");
    mv(&mut v, "characters", true, true);
    assert_view(&v, "[ab|]c");
}

#[test]
fn move_characters_collapses_selection() {
    let mut v = view("a[bc|]d");
    mv(&mut v, "characters", true, false);
    assert_view(&v, "abc|d");
    let mut v = view("a[bc|]d");
    mv(&mut v, "characters", false, false);
    assert_view(&v, "a|bcd");
    let mut v = view("a[|bc]d");
    mv(&mut v, "characters", true, false);
    assert_view(&v, "abc|d");
}

#[test]
fn move_extend_reverses() {
    let mut v = view("ab[c|]d");
    mv(&mut v, "characters", false, true);
    mv(&mut v, "characters", false, true);
    assert_view(&v, "a[|b]cd");
    mv(&mut v, "characters", false, true);
    assert_view(&v, "[|ab]cd");
}

#[test]
fn move_words() {
    let mut v = view("|foo bar.baz  qux");
    mv(&mut v, "words", true, false);
    assert_view(&v, "foo |bar.baz  qux");
    mv(&mut v, "words", true, false);
    assert_view(&v, "foo bar|.baz  qux");
    mv(&mut v, "words", true, false);
    assert_view(&v, "foo bar.|baz  qux");
    mv(&mut v, "words", true, false);
    assert_view(&v, "foo bar.baz  |qux");
    mv(&mut v, "words", true, false);
    assert_view(&v, "foo bar.baz  qux|");
    mv(&mut v, "words", false, false);
    assert_view(&v, "foo bar.baz  |qux");
    mv(&mut v, "words", false, false);
    assert_view(&v, "foo bar.|baz  qux");
}

#[test]
fn move_word_ends() {
    let mut v = view("|foo bar");
    mv(&mut v, "word_ends", true, false);
    assert_view(&v, "foo| bar");
    mv(&mut v, "word_ends", true, false);
    assert_view(&v, "foo bar|");
    mv(&mut v, "word_ends", true, true);
    assert_view(&v, "foo bar|");
}

#[test]
fn move_subwords() {
    let mut v = view("|fooBar_baz9 HTTPServer");
    let mut stops = Vec::new();
    for _ in 0..7 {
        mv(&mut v, "subword_ends", true, false);
        stops.push(v.selection().last().unwrap().b);
    }
    // foo | Bar | _baz | 9 | HTTP | Server
    assert_eq!(stops, [3, 6, 10, 11, 16, 22, 22]);
    let mut back = Vec::new();
    for _ in 0..6 {
        mv(&mut v, "subwords", false, false);
        back.push(v.selection().last().unwrap().b);
    }
    assert_eq!(back, [16, 12, 10, 7, 3, 0]);
    mv(&mut v, "subword_ends", true, true);
    assert_eq!(v.selection().last().map(|r| (r.a, r.b)), Some((0, 3)));
}

#[test]
fn delete_sub_words() {
    let mut v = view("fooBar|Baz");
    run(
        &mut v,
        "delete_word",
        json!({"forward": false, "sub_words": true}),
    );
    assert_view(&v, "foo|Baz");
    run(
        &mut v,
        "delete_word",
        json!({"forward": true, "sub_words": true}),
    );
    assert_view(&v, "foo|");
}

#[test]
fn overwrite_mode_replaces_the_next_character() {
    let mut v = view("|abc\nd");
    v.set_overwrite(true);
    run(&mut v, "insert", json!({"characters": "X"}));
    assert_view(&v, "X|bc\nd");
    run(&mut v, "move_to", json!({"to": "eol"}));
    run(&mut v, "insert", json!({"characters": "Y"}));
    assert_view(&v, "XbcY|\nd");
    v.set_overwrite(false);
    run(&mut v, "move_to", json!({"to": "bol"}));
    run(&mut v, "insert", json!({"characters": "Z"}));
    assert_view(&v, "Z|XbcY\nd");
}

#[test]
fn move_words_stop_at_newlines() {
    let mut v = view("foo|\nbar");
    mv(&mut v, "words", true, false);
    assert_view(&v, "foo\n|bar");
    mv(&mut v, "words", false, false);
    assert_view(&v, "foo|\nbar");
    let mut v = view("foo \n|bar");
    mv(&mut v, "words", false, false);
    assert_view(&v, "foo |\nbar");
}

#[test]
fn move_words_extend() {
    let mut v = view("|foo bar");
    mv(&mut v, "words", true, true);
    assert_view(&v, "[foo |]bar");
}

#[test]
fn move_lines_keeps_xpos() {
    let mut v = view("hello\nab\nhello|");
    mv(&mut v, "lines", false, false);
    assert_view(&v, "hello\nab|\nhello");
    mv(&mut v, "lines", false, false);
    assert_view(&v, "hello|\nab\nhello");
    mv(&mut v, "lines", true, false);
    mv(&mut v, "lines", true, false);
    assert_view(&v, "hello\nab\nhello|");
}

#[test]
fn move_lines_first_and_last_line() {
    let mut v = view("ab|c\ndef");
    mv(&mut v, "lines", false, false);
    assert_view(&v, "|abc\ndef");
    let mut v = view("abc\nd|ef");
    mv(&mut v, "lines", true, false);
    assert_view(&v, "abc\ndef|");
}

#[test]
fn move_lines_xpos_with_tabs() {
    // Column 8 (two tabs) on the first line; second line has 8 spaces.
    let mut v = view("\t\t|x\n        yz\nab");
    mv(&mut v, "lines", true, false);
    assert_view(&v, "\t\tx\n        |yz\nab");
    mv(&mut v, "lines", true, false);
    assert_view(&v, "\t\tx\n        yz\nab|");
    mv(&mut v, "lines", false, false);
    assert_view(&v, "\t\tx\n        |yz\nab");
    // Tab size matters.
    let mut v = view("a|bcdefgh\n\tx");
    v.settings_mut().tab_size = 2;
    mv(&mut v, "lines", true, false);
    assert_view(&v, "abcdefgh\n|\tx");
    // col 1 is in the middle of a 2-wide tab: nearest edge is the end (tie goes left).
}

#[test]
fn move_lines_extend() {
    let mut v = view("ab|c\ndef");
    mv(&mut v, "lines", true, true);
    assert_view(&v, "ab[c\nde|]f");
}

#[test]
fn move_pages() {
    let mut v = view("|a\nb\nc\nd\ne\nf");
    v.settings_mut().viewport_lines = 3;
    mv(&mut v, "pages", true, false);
    assert_view(&v, "a\nb\nc\n|d\ne\nf");
    mv(&mut v, "pages", true, false);
    assert_view(&v, "a\nb\nc\nd\ne\n|f");
    mv(&mut v, "pages", true, false);
    assert_view(&v, "a\nb\nc\nd\ne\nf|");
    mv(&mut v, "pages", false, false);
    assert_view(&v, "a\nb\nc|\nd\ne\nf");
}

#[test]
fn move_multi_cursor_merges() {
    let mut v = view("|a|bc");
    mv(&mut v, "characters", false, false);
    assert_view(&v, "|abc");
}

#[test]
fn move_to_smart_home() {
    let mut v = view("  fo|o");
    mv_to(&mut v, "bol", false);
    assert_view(&v, "  |foo");
    mv_to(&mut v, "bol", false);
    assert_view(&v, "|  foo");
    mv_to(&mut v, "bol", false);
    assert_view(&v, "  |foo");
    let mut v = view("   |");
    mv_to(&mut v, "bol", false);
    assert_view(&v, "|   ");
    mv_to(&mut v, "bol", false);
    assert_view(&v, "   |");
}

#[test]
fn move_to_others() {
    let mut v = view("a\n  fo|o\nb");
    mv_to(&mut v, "hardbol", false);
    assert_view(&v, "a\n|  foo\nb");
    mv_to(&mut v, "eol", false);
    assert_view(&v, "a\n  foo|\nb");
    mv_to(&mut v, "hardeol", true);
    assert_view(&v, "a\n  foo|\nb");
    mv_to(&mut v, "bof", false);
    assert_view(&v, "|a\n  foo\nb");
    mv_to(&mut v, "eof", true);
    assert_view(&v, "[a\n  foo\nb|]");
    let mut v = view("a|b");
    mv_to(&mut v, "bof", true);
    assert_view(&v, "[|a]b");
}

#[test]
fn move_to_extend() {
    let mut v = view("ab|cd");
    mv_to(&mut v, "bol", true);
    assert_view(&v, "[|ab]cd");
}

// ---- selection commands --------------------------------------------------

#[test]
fn select_all_and_single() {
    let mut v = view("a|b\nc|d");
    run(&mut v, "single_selection", Value::Null);
    assert_view(&v, "a|b\ncd");
    run(&mut v, "select_all", Value::Null);
    assert_view(&v, "[ab\ncd|]");
}

#[test]
fn split_into_lines() {
    let mut v = view("[ab\ncd\nef|]\ngh");
    run(&mut v, "split_selection_into_lines", Value::Null);
    assert_view(&v, "ab|\ncd|\nef|\ngh");
    let mut v = view("a[b\ncd\n|]ef");
    run(&mut v, "split_selection_into_lines", Value::Null);
    assert_view(&v, "ab|\ncd|\nef");
    let mut v = view("a[b\nc|]d");
    run(&mut v, "split_selection_into_lines", Value::Null);
    assert_view(&v, "ab|\nc|d");
    let mut v = view("a[b|]c");
    run(&mut v, "split_selection_into_lines", Value::Null);
    assert_view(&v, "a[b|]c");
}

#[test]
fn select_lines_adds_cursors() {
    let mut v = view("abcd\nab\nabcd|");
    run(&mut v, "select_lines", json!({"forward": false}));
    assert_view(&v, "abcd\nab|\nabcd|");
    run(&mut v, "select_lines", json!({"forward": false}));
    assert_view(&v, "abcd|\nab|\nabcd|");
    run(&mut v, "select_lines", json!({"forward": false}));
    assert_view(&v, "abcd|\nab|\nabcd|");
    let mut v = view("ab|cd\nx\nabcd");
    run(&mut v, "select_lines", json!({"forward": true}));
    run(&mut v, "select_lines", json!({"forward": true}));
    assert_view(&v, "ab|cd\nx|\nab|cd");
}

#[test]
fn expand_selection_line() {
    let mut v = view("a\nb|c\nd");
    run(&mut v, "expand_selection", json!({"to": "line"}));
    assert_view(&v, "a\n[bc\n|]d");
    run(&mut v, "expand_selection", json!({"to": "line"}));
    assert_view(&v, "a\n[bc\nd|]");
    run(&mut v, "expand_selection", json!({"to": "line"}));
    assert_view(&v, "a\n[bc\nd|]");
    let mut v = view("a[b\nc|]d\ne");
    run(&mut v, "expand_selection", json!({"to": "line"}));
    assert_view(&v, "[ab\ncd\n|]e");
}

#[test]
fn expand_selection_word() {
    let mut v = view("foo b|ar baz");
    run(&mut v, "expand_selection", json!({"to": "word"}));
    assert_view(&v, "foo [bar|] baz");
    let mut v = view("foo b[a|]r baz");
    run(&mut v, "expand_selection", json!({"to": "word"}));
    assert_view(&v, "foo [bar|] baz");
    let mut v = view("foo|  bar");
    run(&mut v, "expand_selection", json!({"to": "word"}));
    assert_view(&v, "[foo|]  bar");
    let mut v = view("a. |.b");
    run(&mut v, "expand_selection", json!({"to": "word"}));
    assert_view(&v, "a. |.b");
}

#[test]
fn find_under_expand_selects_word_then_next() {
    let mut v = view("foo bar foo|d foo");
    run(&mut v, "find_under_expand", Value::Null);
    assert_view(&v, "foo bar [food|] foo");
    // Single occurrence of the whole word: nothing more to add.
    run(&mut v, "find_under_expand", Value::Null);
    assert_view(&v, "foo bar [food|] foo");

    let mut v = view("fo|o bar food foo");
    run(&mut v, "find_under_expand", Value::Null);
    assert_view(&v, "[foo|] bar food foo");
    // Whole-word: skips "food".
    run(&mut v, "find_under_expand", Value::Null);
    assert_view(&v, "[foo|] bar food [foo|]");
    // Wraps (all selected after that).
    run(&mut v, "find_under_expand", Value::Null);
    assert_view(&v, "[foo|] bar food [foo|]");
}

#[test]
fn find_under_expand_substring_when_started_from_selection() {
    let mut v = view("[foo|] bar food foo");
    run(&mut v, "find_under_expand", Value::Null);
    assert_view(&v, "[foo|] bar [foo|]d foo");
    run(&mut v, "find_under_expand", Value::Null);
    assert_view(&v, "[foo|] bar [foo|]d [foo|]");
}

#[test]
fn find_under_expand_wraps_around() {
    let mut v = view("x foo y [foo|] z");
    run(&mut v, "find_under_expand", Value::Null);
    assert_view(&v, "x [foo|] y [foo|] z");
}

#[test]
fn find_under_expand_multi_cursor_words() {
    let mut v = view("ab| cd|");
    run(&mut v, "find_under_expand", Value::Null);
    assert_view(&v, "[ab|] [cd|]");
    let mut v = view(". |.");
    run(&mut v, "find_under_expand", Value::Null);
    assert_view(&v, ". |.");
}

#[test]
fn find_under_expand_reversed_and_unicode() {
    let mut v = view("é[|ab] é ab");
    run(&mut v, "find_under_expand", Value::Null);
    assert_view(&v, "é[|ab] é [|ab]");
}

// ---- undo/redo -----------------------------------------------------------

#[test]
fn typing_coalesces_and_undoes_by_word() {
    let mut v = view("|");
    type_str(&mut v, "hello world foo");
    assert_eq!(v.buffer().text(), "hello world foo");
    run(&mut v, "undo", Value::Null);
    assert_eq!(v.buffer().text(), "hello world");
    run(&mut v, "undo", Value::Null);
    assert_eq!(v.buffer().text(), "hello");
    run(&mut v, "undo", Value::Null);
    assert_view(&v, "|");
    run(&mut v, "redo", Value::Null);
    assert_view(&v, "hello|");
    run(&mut v, "redo", Value::Null);
    run(&mut v, "redo", Value::Null);
    assert_view(&v, "hello world foo|");
}

#[test]
fn typing_gap_breaks_coalescing() {
    let (mut v, clock) = view_with_clock("|");
    type_str(&mut v, "ab");
    clock.advance(Duration::from_secs(5));
    type_str(&mut v, "cd");
    run(&mut v, "undo", Value::Null);
    assert_view(&v, "ab|");
}

#[test]
fn cursor_move_breaks_coalescing() {
    let mut v = view("|");
    type_str(&mut v, "ab");
    mv(&mut v, "characters", false, false);
    mv(&mut v, "characters", true, false);
    type_str(&mut v, "cd");
    run(&mut v, "undo", Value::Null);
    assert_view(&v, "ab|");
}

#[test]
fn undo_restores_selection() {
    let mut v = view("a[bc|]d");
    run(&mut v, "insert", json!({"characters": "X"}));
    assert_view(&v, "aX|d");
    run(&mut v, "undo", Value::Null);
    assert_view(&v, "a[bc|]d");
    run(&mut v, "redo", Value::Null);
    assert_view(&v, "aX|d");
}

#[test]
fn undo_multi_cursor() {
    let mut v = view("a|b|c");
    run(&mut v, "insert", json!({"characters": "XY"}));
    assert_view(&v, "aXY|bXY|c");
    run(&mut v, "undo", Value::Null);
    assert_view(&v, "a|b|c");
    run(&mut v, "redo", Value::Null);
    assert_view(&v, "aXY|bXY|c");
}

#[test]
fn newline_ends_coalescing() {
    let mut v = view("|");
    type_str(&mut v, "ab");
    type_str(&mut v, "\n");
    type_str(&mut v, "cd");
    run(&mut v, "undo", Value::Null);
    assert_view(&v, "ab\n|");
}

#[test]
fn soft_undo_redo_selection_changes() {
    let mut v = view("abc|");
    mv(&mut v, "characters", false, false);
    mv(&mut v, "characters", false, false);
    assert_view(&v, "a|bc");
    run(&mut v, "soft_undo", Value::Null);
    assert_view(&v, "ab|c");
    run(&mut v, "soft_undo", Value::Null);
    assert_view(&v, "abc|");
    run(&mut v, "soft_redo", Value::Null);
    run(&mut v, "soft_redo", Value::Null);
    assert_view(&v, "a|bc");
}

#[test]
fn soft_undo_through_edits() {
    let mut v = view("|");
    type_str(&mut v, "ab");
    mv_to(&mut v, "bof", false);
    run(&mut v, "soft_undo", Value::Null);
    assert_view(&v, "ab|");
    run(&mut v, "soft_undo", Value::Null);
    assert_view(&v, "|");
    run(&mut v, "soft_redo", Value::Null);
    assert_view(&v, "ab|");
}

#[test]
fn undo_skips_selection_entries() {
    let mut v = view("|");
    type_str(&mut v, "ab");
    mv_to(&mut v, "bof", false);
    run(&mut v, "undo", Value::Null);
    assert_view(&v, "|");
}

#[test]
fn moving_after_undo_keeps_redo() {
    let mut v = view("|");
    type_str(&mut v, "ab");
    run(&mut v, "undo", Value::Null);
    mv(&mut v, "characters", true, false);
    run(&mut v, "redo", Value::Null);
    assert_view(&v, "ab|");
}

#[test]
fn undo_nothing_is_fine() {
    let mut v = view("a|");
    for c in ["undo", "redo", "soft_undo", "soft_redo"] {
        assert_eq!(run(&mut v, c, Value::Null), CommandResult::Handled);
    }
    assert_view(&v, "a|");
}

#[test]
fn dirty_tracking() {
    let mut v = view("a|");
    assert!(!v.is_dirty());
    type_str(&mut v, "b");
    assert!(v.is_dirty());
    v.mark_saved();
    assert!(!v.is_dirty());
    run(&mut v, "undo", Value::Null);
    assert!(v.is_dirty());
    run(&mut v, "redo", Value::Null);
    assert!(!v.is_dirty());
    mv(&mut v, "characters", false, false);
    assert!(!v.is_dirty());
}

#[test]
fn change_feed() {
    let mut v = view("a|");
    assert!(v.take_changes().is_empty());
    type_str(&mut v, "bc");
    assert_eq!(v.take_changes().len(), 2);
    assert!(v.take_changes().is_empty());
    let c = v.buffer().change_count();
    run(&mut v, "undo", Value::Null);
    assert!(!v.buffer().changes_since(c).is_empty());
    assert!(!v.take_changes().is_empty());
}

#[test]
fn caret_line() {
    let v = view("a\nb\nc|");
    assert_eq!(v.caret_line(), 2);
    let v = view("a|\nb\nc|\nd");
    assert_eq!(v.caret_line(), 2);
}

#[test]
fn set_selection_clamps() {
    let mut v = view("ab|");
    let mut sel = hl_selection::Selection::new();
    sel.set_single(hl_text::Region::new(1, 99));
    v.set_selection(sel);
    assert_view(&v, "a[b|]");
    v.set_selection(hl_selection::Selection::new());
    assert_view(&v, "|ab");
}

// ---- clipboard -----------------------------------------------------------

#[test]
fn copy_selection_and_multi() {
    let mut v = view("[ab|]c[de|]");
    assert_eq!(
        run(&mut v, "copy", Value::Null),
        CommandResult::Clipboard("ab\nde".into())
    );
    assert_view(&v, "[ab|]c[de|]");
    // Empty cursors are ignored when others are non-empty.
    let mut v = view("[ab|]c|d");
    assert_eq!(
        run(&mut v, "copy", Value::Null),
        CommandResult::Clipboard("ab".into())
    );
}

#[test]
fn copy_cut_whole_line_when_empty() {
    let mut v = view("a\nb|c\nd");
    assert_eq!(
        run(&mut v, "copy", Value::Null),
        CommandResult::Clipboard("bc\n".into())
    );
    assert_eq!(
        run(&mut v, "cut", Value::Null),
        CommandResult::Clipboard("bc\n".into())
    );
    assert_view(&v, "a\n|d");
    // Last line without newline.
    let mut v = view("a\nb|");
    assert_eq!(
        run(&mut v, "cut", Value::Null),
        CommandResult::Clipboard("b".into())
    );
    assert_view(&v, "a\n|");
}

#[test]
fn cut_selection_and_undo() {
    let mut v = view("a[bc|]d");
    assert_eq!(
        run(&mut v, "cut", Value::Null),
        CommandResult::Clipboard("bc".into())
    );
    assert_view(&v, "a|d");
    run(&mut v, "undo", Value::Null);
    assert_view(&v, "a[bc|]d");
}

#[test]
fn cut_multiple_lines_and_same_line_cursors() {
    let mut v = view("a|\nb|\nc");
    assert_eq!(
        run(&mut v, "cut", Value::Null),
        CommandResult::Clipboard("a\nb\n".into())
    );
    assert_view(&v, "|c");
    let mut v = view("a|b|c\nd");
    assert_eq!(
        run(&mut v, "copy", Value::Null),
        CommandResult::Clipboard("abc\n".into())
    );
    run(&mut v, "cut", Value::Null);
    assert_view(&v, "|d");
}

#[test]
fn paste_basic_and_replace() {
    let mut v = view("a[bc|]d");
    run(&mut v, "paste", json!({"text": "XY"}));
    assert_view(&v, "aXY|d");
    let mut v = view("|a|b");
    run(&mut v, "paste", json!({"text": "XY"}));
    assert_view(&v, "XY|aXY|b");
}

#[test]
fn paste_per_cursor_lines() {
    let mut v = view("|a|b|");
    run(&mut v, "paste", json!({"text": "1\n2\n3"}));
    assert_view(&v, "1|a2|b3|");
    // Line count mismatch: paste everything at each cursor.
    let mut v = view("|a|");
    run(&mut v, "paste", json!({"text": "1\n2\n3"}));
    assert_view(&v, "1\n2\n3|a1\n2\n3|");
    // Single cursor never splits.
    let mut v = view("|");
    run(&mut v, "paste", json!({"text": "x\ny"}));
    assert_view(&v, "x\ny|");
}

#[test]
fn paste_whole_line_goes_above() {
    let mut v = view("a\nb|c\nd");
    let clip = match run(&mut v, "copy", Value::Null) {
        CommandResult::Clipboard(t) => t,
        _ => panic!(),
    };
    mv_to(&mut v, "bof", false);
    run(&mut v, "paste", json!({"text": clip}));
    assert_view(&v, "bc\n|a\nbc\nd");
}

#[test]
fn paste_whole_line_keeps_column() {
    let mut v = view("one\ntw|o\nx");
    let clip = match run(&mut v, "copy", Value::Null) {
        CommandResult::Clipboard(t) => t,
        _ => panic!(),
    };
    run(&mut v, "paste", json!({"text": clip}));
    assert_view(&v, "one\ntwo\ntw|o\nx");
}

// ---- line commands -------------------------------------------------------

#[test]
fn indent_unindent() {
    let mut v = view("a|\nb");
    run(&mut v, "indent", Value::Null);
    assert_view(&v, "\ta|\nb");
    run(&mut v, "unindent", Value::Null);
    assert_view(&v, "a|\nb");
    run(&mut v, "unindent", Value::Null);
    assert_view(&v, "a|\nb");
}

#[test]
fn indent_multi_line_selection() {
    let mut v = view("[a\n\nb|]\nc");
    run(&mut v, "indent", Value::Null);
    assert_view(&v, "[\ta\n\n\tb|]\nc");
    run(&mut v, "unindent", Value::Null);
    assert_view(&v, "[a\n\nb|]\nc");
}

#[test]
fn indent_selection_ending_at_line_start_skips_last_line() {
    let mut v = view("[a\nb\n|]c");
    run(&mut v, "indent", Value::Null);
    assert_view(&v, "[\ta\n\tb\n|]c");
}

#[test]
fn indent_spaces_and_unindent_partial() {
    let mut v = view("a|");
    v.settings_mut().translate_tabs_to_spaces = true;
    v.settings_mut().tab_size = 2;
    run(&mut v, "indent", Value::Null);
    assert_view(&v, "  a|");
    let mut v = view("   a|");
    run(&mut v, "unindent", Value::Null);
    assert_view(&v, "a|");
    let mut v = view("  a|");
    v.settings_mut().tab_size = 4;
    run(&mut v, "unindent", Value::Null);
    assert_view(&v, "a|");
}

#[test]
fn indent_multi_cursor_same_line_once() {
    let mut v = view("a|b|\nc|");
    run(&mut v, "indent", Value::Null);
    assert_view(&v, "\ta|b|\n\tc|");
}

#[test]
fn duplicate_line_cursor() {
    let mut v = view("a\nb|c\nd");
    run(&mut v, "duplicate_line", Value::Null);
    assert_view(&v, "a\nbc\nb|c\nd");
    let mut v = view("a\nb|");
    run(&mut v, "duplicate_line", Value::Null);
    assert_view(&v, "a\nb\nb|");
    run(&mut v, "undo", Value::Null);
    assert_view(&v, "a\nb|");
}

#[test]
fn duplicate_line_selection() {
    let mut v = view("a[bc|]d");
    run(&mut v, "duplicate_line", Value::Null);
    assert_view(&v, "abc[bc|]d");
    let mut v = view("a[|bc]d");
    run(&mut v, "duplicate_line", Value::Null);
    assert_view(&v, "abc[|bc]d");
}

#[test]
fn duplicate_line_multi() {
    let mut v = view("a|\nb|\nc");
    run(&mut v, "duplicate_line", Value::Null);
    assert_view(&v, "a\na|\nb\nb|\nc");
}

#[test]
fn swap_lines() {
    let mut v = view("a\nb|\nc");
    run(&mut v, "swap_line_up", Value::Null);
    assert_view(&v, "b|\na\nc");
    run(&mut v, "swap_line_up", Value::Null);
    assert_view(&v, "b|\na\nc");
    run(&mut v, "swap_line_down", Value::Null);
    assert_view(&v, "a\nb|\nc");
    run(&mut v, "swap_line_down", Value::Null);
    assert_view(&v, "a\nc\nb|");
    run(&mut v, "swap_line_down", Value::Null);
    assert_view(&v, "a\nc\nb|");
}

#[test]
fn swap_lines_without_trailing_newline_and_selection() {
    let mut v = view("a\nb\nc[d|]");
    run(&mut v, "swap_line_up", Value::Null);
    assert_view(&v, "a\nc[d|]\nb");
    let mut v = view("a\n[b\nc|]\nd");
    run(&mut v, "swap_line_up", Value::Null);
    assert_view(&v, "[b\nc|]\na\nd");
    run(&mut v, "swap_line_down", Value::Null);
    assert_view(&v, "a\n[b\nc|]\nd");
    run(&mut v, "undo", Value::Null);
    assert_view(&v, "[b\nc|]\na\nd");
}

#[test]
fn swap_lines_selection_ending_at_line_start() {
    let mut v = view("a\n[b\n|]c");
    run(&mut v, "swap_line_up", Value::Null);
    assert_view(&v, "[b\n|]a\nc");
    let mut v = view("[a\n|]b\nc");
    run(&mut v, "swap_line_down", Value::Null);
    assert_view(&v, "b\n[a\n|]c");
}

#[test]
fn swap_lines_multi_cursor() {
    let mut v = view("a\nb|\nc\nd\ne|");
    run(&mut v, "swap_line_up", Value::Null);
    assert_view(&v, "b|\na\nc\ne|\nd");
}

#[test]
fn join_lines_basic() {
    let mut v = view("a|\n   b\nc");
    run(&mut v, "join_lines", Value::Null);
    assert_view(&v, "a| b\nc");
    let mut v = view("[a\nb\nc|]\nd");
    run(&mut v, "join_lines", Value::Null);
    assert_view(&v, "[a b c|]\nd");
    let mut v = view("a\nb|");
    run(&mut v, "join_lines", Value::Null);
    assert_view(&v, "a\nb|");
    let mut v = view("a|\n\nb");
    run(&mut v, "join_lines", Value::Null);
    assert_view(&v, "a|\nb");
    let mut v = view("|\na");
    run(&mut v, "join_lines", Value::Null);
    assert_view(&v, "|a");
    run(&mut v, "undo", Value::Null);
    assert_view(&v, "|\na");
}

#[test]
fn join_lines_multi_cursor() {
    let mut v = view("a|\nb\nc|\nd");
    run(&mut v, "join_lines", Value::Null);
    assert_view(&v, "a| b\nc| d");
}

#[test]
fn case_commands() {
    let mut v = view("a[bc|]d e|f");
    run(&mut v, "upper_case", Value::Null);
    assert_view(&v, "a[BC|]d e|f");
    run(&mut v, "lower_case", Value::Null);
    assert_view(&v, "a[bc|]d e|f");
    let mut v = view("[|ab]");
    run(&mut v, "upper_case", Value::Null);
    assert_view(&v, "[|AB]");
    let mut v = view("[straße|]");
    run(&mut v, "upper_case", Value::Null);
    assert_view(&v, "[STRASSE|]");
    run(&mut v, "undo", Value::Null);
    assert_view(&v, "[straße|]");
}

// ---- properties -------------------------------------------------------------

#[derive(Clone, Debug)]
enum Op {
    Cmd(&'static str, Value),
    Insert(String),
    Paste(String),
    SetTab(bool),
}

fn op_strategy() -> impl Strategy<Value = Op> {
    let text = prop::sample::select(vec![
        "a", "b ", "\n", "\t", "foo", "é", "  x", "\r\n", "Foo_bar", ".", "()",
    ]);
    let by = prop::sample::select(vec!["characters", "words", "word_ends", "lines", "pages"]);
    let to = prop::sample::select(vec!["bol", "eol", "bof", "eof", "hardbol", "hardeol"]);
    let plain_cmds = prop::sample::select(vec![
        "left_delete",
        "right_delete",
        "select_all",
        "single_selection",
        "split_selection_into_lines",
        "find_under_expand",
        "undo",
        "redo",
        "soft_undo",
        "soft_redo",
        "copy",
        "cut",
        "indent",
        "unindent",
        "duplicate_line",
        "swap_line_up",
        "swap_line_down",
        "join_lines",
        "upper_case",
        "lower_case",
    ]);
    prop_oneof![
        text.clone().prop_map(|t| Op::Insert(t.to_string())),
        text.prop_map(|t| Op::Paste(t.to_string())),
        plain_cmds.prop_map(|c| Op::Cmd(c, Value::Null)),
        (by, any::<bool>(), any::<bool>())
            .prop_map(|(b, f, e)| Op::Cmd("move", json!({"by": b, "forward": f, "extend": e}))),
        (to, any::<bool>()).prop_map(|(t, e)| Op::Cmd("move_to", json!({"to": t, "extend": e}))),
        any::<bool>().prop_map(|f| Op::Cmd("delete_word", json!({"forward": f}))),
        any::<bool>().prop_map(|f| Op::Cmd("select_lines", json!({"forward": f}))),
        prop::sample::select(vec!["line", "word"])
            .prop_map(|t| Op::Cmd("expand_selection", json!({"to": t}))),
        any::<bool>().prop_map(Op::SetTab),
    ]
}

fn check_invariants(v: &View) {
    let len = v.buffer().len();
    let regs: Vec<_> = v.selection().iter().collect();
    assert!(!regs.is_empty());
    let mut prev_end = None;
    for r in &regs {
        assert!(
            r.a <= len && r.b <= len,
            "selection out of bounds: {r:?} len {len}"
        );
        if let Some(p) = prev_end {
            assert!(p < r.begin(), "regions not separated");
        }
        prev_end = Some(r.end());
    }
    assert!(!v.buffer().text().contains('\r'));
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(200))]

    #[test]
    fn random_commands_are_safe_and_undoable(
        init in "[a-c \\n\\t]{0,20}",
        carets in prop::collection::vec(0usize..25, 0..4),
        ops in prop::collection::vec(op_strategy(), 0..40),
    ) {
        let (mut v, clock) = view_with_clock("");
        let text = hl_buffer::normalize_newlines(&init).into_owned();
        let mut v2 = View::with_text(&text);
        v2.set_clock(Box::new(clock.clone()));
        std::mem::swap(&mut v, &mut v2);
        let mut sel = hl_selection::Selection::new();
        for c in carets {
            sel.add(hl_text::Region::point(c.min(v.buffer().len())));
        }
        if !sel.is_empty() {
            v.set_selection(sel);
        }
        let original = v.buffer().text();
        for (i, op) in ops.iter().enumerate() {
            if i % 7 == 0 {
                clock.advance(Duration::from_secs(2));
            }
            match op {
                Op::Cmd(c, a) => {
                    let _ = v.run_command(c, a);
                }
                Op::Insert(t) => {
                    let _ = v.run_command("insert", &json!({"characters": t}));
                }
                Op::Paste(t) => {
                    let _ = v.run_command("paste", &json!({"text": t}));
                }
                Op::SetTab(b) => v.settings_mut().translate_tabs_to_spaces = *b,
            }
            check_invariants(&v);
        }
        let mut guard = 0;
        while v.history().can_undo() {
            v.run_command("undo", &Value::Null);
            check_invariants(&v);
            guard += 1;
            prop_assert!(guard < 10_000);
        }
        prop_assert_eq!(v.buffer().text(), original);
    }
}

// ---- line commands & snippets ---------------------------------------------

#[test]
fn delete_line_middle_keeps_column() {
    let mut v = view("one\nt|wo\nthree");
    run(&mut v, "delete_line", Value::Null);
    assert_view(&v, "one\nt|hree");
    // Undoable as one step.
    run(&mut v, "undo", Value::Null);
    assert_eq!(v.buffer().text(), "one\ntwo\nthree");
}

#[test]
fn delete_line_last_line_takes_preceding_break() {
    let mut v = view("one\ntw|o");
    run(&mut v, "delete_line", Value::Null);
    assert_view(&v, "on|e");
    let mut v = view("|only");
    run(&mut v, "delete_line", Value::Null);
    assert_view(&v, "|");
}

#[test]
fn delete_line_multi_cursor_and_selection() {
    let mut v = view("a|\nb\nc|\nd");
    run(&mut v, "delete_line", Value::Null);
    assert_view(&v, "b|\nd|");
    let mut v = view("a\n[b\nc|]\nd");
    run(&mut v, "delete_line", Value::Null);
    assert_eq!(v.buffer().text(), "a\nd");
    // Two cursors on one line delete it once.
    let mut v = view("a|b|c\nd");
    run(&mut v, "delete_line", Value::Null);
    assert_eq!(v.buffer().text(), "d");
}

#[test]
fn insert_line_after_and_before() {
    let mut v = view("  fo|o\nbar");
    run(&mut v, "insert_line_after", Value::Null);
    assert_view(&v, "  foo\n  |\nbar");
    let mut v = view("  fo|o\nbar");
    run(&mut v, "insert_line_before", Value::Null);
    assert_view(&v, "  |\n  foo\nbar");
    // First line, no indentation, with auto_indent off.
    let mut v = view("a|\nb");
    v.settings_mut().auto_indent = false;
    run(&mut v, "insert_line_before", Value::Null);
    assert_view(&v, "|\na\nb");
    // Multi-cursor on distinct lines; one new line per line.
    let mut v = view("a|\nb|\nc");
    run(&mut v, "insert_line_after", Value::Null);
    assert_view(&v, "a\n|\nb\n|\nc");
}

#[test]
fn find_under_expand_skip_replaces_last() {
    let mut v = view("foo bar foo baz foo");
    run(&mut v, "move_to", json!({"to": "bof"}));
    run(&mut v, "find_under_expand", Value::Null);
    run(&mut v, "find_under_expand", Value::Null);
    assert_view(&v, "[foo|] bar [foo|] baz foo");
    run(&mut v, "find_under_expand_skip", Value::Null);
    assert_view(&v, "[foo|] bar foo baz [foo|]");
}

#[test]
fn sort_lines_variants() {
    let mut v = view("[b\nA\nc|]\nz");
    run(&mut v, "sort_lines", json!({"case_sensitive": false}));
    assert_eq!(v.buffer().text(), "A\nb\nc\nz");
    let mut v = view("b\nA\nc|");
    run(&mut v, "sort_lines", json!({"case_sensitive": true}));
    assert_eq!(v.buffer().text(), "A\nb\nc");
    let mut v = view("[a\nb|]");
    run(&mut v, "sort_lines", json!({"reverse": true}));
    assert_eq!(v.buffer().text(), "b\na");
}

#[test]
fn insert_snippet_caret_selection_and_indent() {
    let mut v = view("x|y");
    run(&mut v, "insert_snippet", json!({"contents": "($0)"}));
    assert_view(&v, "x(|)y");
    let mut v = view("[ab|]");
    run(
        &mut v,
        "insert_snippet",
        json!({"contents": "(${0:$SELECTION})"}),
    );
    // The default text (the selection) is inserted and the caret sits before it.
    assert_eq!(v.buffer().text(), "(ab)");
    assert_view(&v, "(|ab)");
    // Brace body: new lines pick up the line's indentation.
    let mut v = view("  fn() {|}");
    run(&mut v, "insert_snippet", json!({"contents": "\n\t$0\n"}));
    assert_eq!(v.buffer().text(), "  fn() {\n  \t\n  }");
    assert_view(&v, "  fn() {\n  \t|\n  }");
    // Multi-cursor, tabs translate.
    let mut v = view("|a|");
    v.settings_mut().translate_tabs_to_spaces = true;
    v.settings_mut().tab_size = 2;
    run(&mut v, "insert_snippet", json!({"contents": "[\t$0]"}));
    assert_view(&v, "[  |]a[  |]");
    assert!(matches!(
        run(&mut v, "insert_snippet", Value::Null),
        CommandResult::Error(_)
    ));
}

#[test]
fn command_names_are_all_known() {
    for name in crate::COMMAND_NAMES {
        let mut v = view("a|b");
        assert_ne!(
            v.run_command(name, &Value::Null),
            CommandResult::Unknown,
            "{name}"
        );
    }
    let mut v = view("a|b");
    assert_eq!(
        v.run_command("not_a_command", &Value::Null),
        CommandResult::Unknown
    );
}

#[test]
fn apply_replacements_is_one_undo_step() {
    let mut v = View::with_text("a b a");
    v.apply_replacements(
        "replace_all",
        vec![
            (hl_text::Region::new(0, 1), "xx".into()),
            (hl_text::Region::new(4, 5), "yy".into()),
        ],
        true,
    );
    assert_eq!(v.buffer().text(), "xx b yy");
    let sel: Vec<_> = v.selection().iter().map(|r| (r.begin(), r.end())).collect();
    assert_eq!(sel, [(0, 2), (5, 7)]);
    v.run_command("undo", &serde_json::Value::Null);
    assert_eq!(v.buffer().text(), "a b a");
}

#[test]
fn append_adds_at_the_end_as_one_undo_step() {
    let mut v = view("a|b\ncd|");
    run(&mut v, "append", json!({"characters": "x\r\ny"}));
    assert_view(&v, "a|b\ncdx\ny|");
    run(&mut v, "undo", Value::Null);
    assert_eq!(v.buffer().text(), "ab\ncd");
    assert!(matches!(
        run(&mut v, "append", Value::Null),
        CommandResult::Error(_)
    ));
}

#[test]
fn title_and_swap_case() {
    let mut v = view("[hello wORLD|] x");
    v.run_command("title_case", &json!({}));
    assert_view(&v, "[Hello World|] x");
    v.run_command("swap_case", &json!({}));
    assert_view(&v, "[hELLO wORLD|] x");
    v.run_command("undo", &json!({}));
    assert_view(&v, "[Hello World|] x");
}

#[test]
fn permute_lines_operations() {
    let mut v = view("[b\na\nb\nc|]\nrest");
    v.run_command("permute_lines", &json!({"operation": "reverse"}));
    assert_eq!(v.buffer().text(), "c\nb\na\nb\nrest");
    v.run_command("permute_lines", &json!({"operation": "unique"}));
    assert_eq!(v.buffer().text(), "c\nb\na\nrest");
    v.run_command("permute_lines", &json!({"operation": "shuffle"}));
    let mut lines: Vec<String> = v
        .buffer()
        .text()
        .lines()
        .take(3)
        .map(str::to_owned)
        .collect();
    lines.sort();
    assert_eq!(lines, ["a", "b", "c"]);
    assert!(v.buffer().text().ends_with("\nrest"));
    assert!(matches!(
        v.run_command("permute_lines", &json!({"operation": "nope"})),
        CommandResult::Error(_)
    ));
    // sort_lines still works through the shared helper.
    let mut v = view("[b\nA\nc|]");
    v.run_command("sort_lines", &json!({}));
    assert_eq!(v.buffer().text(), "A\nb\nc");
}

#[test]
fn permute_selection_operations() {
    let mut v = view("[c|] [a|] [B|] [a|]");
    v.run_command("permute_selection", &json!({"operation": "sort"}));
    assert_view(&v, "[a|] [a|] [B|] [c|]");
    v.run_command(
        "permute_selection",
        &json!({"operation": "case_sensitive_sort"}),
    );
    assert_view(&v, "[B|] [a|] [a|] [c|]");
    v.run_command("permute_selection", &json!({"operation": "reverse"}));
    assert_view(&v, "[c|] [a|] [a|] [B|]");
    v.run_command("permute_selection", &json!({"operation": "unique"}));
    assert_eq!(v.buffer().text(), "c a  B");
}

#[test]
fn trim_trailing_white_space_all_and_not_on_caret() {
    let mut v = view("a  \nb\t \nc |");
    v.run_command("trim_trailing_white_space", &json!({"not_on_caret": true}));
    assert_view(&v, "a\nb\nc |");
    v.run_command("trim_trailing_white_space", &json!({}));
    assert_view(&v, "a\nb\nc|");
    v.run_command("undo", &json!({}));
    assert_eq!(v.buffer().text(), "a\nb\nc ");
}

#[test]
fn wrap_lines_reflows_paragraphs() {
    let mut v = view("  one two three four five six\n  seven|\n\nnext para stays");
    v.run_command("wrap_lines", &json!({"width": 14}));
    assert_eq!(
        v.buffer().text(),
        "  one two\n  three four\n  five six\n  seven\n\nnext para stays"
    );
    v.run_command("undo", &json!({}));
    assert_eq!(
        v.buffer().text(),
        "  one two three four five six\n  seven\n\nnext para stays"
    );

    // A selection over two paragraphs; comment prefixes are kept.
    let mut v = view("[// aa bb cc dd\n\n# x y|]");
    v.settings_mut().line_comment = Some("// ".into());
    v.run_command("wrap_lines", &json!({"width": 8}));
    assert_eq!(v.buffer().text(), "// aa bb\n// cc dd\n\n# x y");

    // An over-long word gets its own line; tabs count to the tab stop.
    let mut v = view("\tabcdefghij k|");
    v.run_command("wrap_lines", &json!({"width": 6}));
    assert_eq!(v.buffer().text(), "\tabcdefghij\n\tk");
}

#[test]
fn close_tag_closes_the_open_tags_one_by_one() {
    let mut v = view("<div><p>one</p>\n<ul><li>two|");
    run(&mut v, "close_tag", json!({}));
    assert_view(&v, "<div><p>one</p>\n<ul><li>two</li>|");
    run(&mut v, "close_tag", json!({}));
    run(&mut v, "close_tag", json!({}));
    assert_view(&v, "<div><p>one</p>\n<ul><li>two</li></ul></div>|");
    // Nothing is open any more: no change.
    run(&mut v, "close_tag", json!({}));
    assert_view(&v, "<div><p>one</p>\n<ul><li>two</li></ul></div>|");
}

#[test]
fn close_tag_with_insert_slash_completes_a_typed_angle_bracket() {
    let mut v = view("<div><span>x<|");
    run(&mut v, "close_tag", json!({"insert_slash": true}));
    assert_view(&v, "<div><span>x</span>|");
}

#[test]
fn close_tag_leaves_a_caret_without_an_open_tag_alone() {
    let mut v = view("<a>x|</a> y|");
    run(&mut v, "close_tag", json!({}));
    assert_view(&v, "<a>x</a>|</a> y|");
}
