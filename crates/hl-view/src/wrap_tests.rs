//! Tests for soft-wrap motion, using the monospace fake layout.

use serde_json::{Value, json};

use crate::testing::{assert_view, view};
use crate::{CommandResult, MonospaceLayout, View, WrapLayout};

const TEXT: &str = "aaaa bbbb cccc dddd";

fn wrapped(s: &str) -> View {
    let mut v = view(s);
    v.settings_mut().word_wrap = true;
    v
}

fn run(v: &mut View, name: &str, args: Value) {
    let r = v.run_command_with_layout(name, &args, &mut MonospaceLayout::new(10));
    assert_eq!(r, CommandResult::Handled);
}

fn down(v: &mut View) {
    run(v, "move", json!({"by": "lines", "forward": true}));
}

fn up(v: &mut View) {
    run(v, "move", json!({"by": "lines", "forward": false}));
}

#[test]
fn monospace_layout_rows() {
    let mut l = MonospaceLayout::new(10);
    assert_eq!(l.row_starts(""), vec![0]);
    assert_eq!(l.row_starts("short"), vec![0]);
    assert_eq!(l.row_starts(TEXT), vec![0, 10]);
    assert_eq!(l.row_starts("abcdefghijklmnopqrstuvwxyz"), vec![0, 10, 20]);
    // Trailing blanks hang instead of wrapping.
    assert_eq!(l.row_starts("0123456789          "), vec![0]);
    assert_eq!(l.x_of(TEXT, 3), 3.0);
    assert_eq!(l.x_of(TEXT, 10), 0.0, "boundary belongs to the next row");
    assert_eq!(l.x_of(TEXT, 13), 3.0);
    assert_eq!(l.col_at_x(TEXT, 1, 2.2), 12);
    assert_eq!(l.col_at_x(TEXT, 0, 99.0), 10);
    assert_eq!(l.col_at_x("a\tb", 0, 1.9), 1, "tab spans cells 1..4");
    assert_eq!(l.col_at_x("a\tb", 0, 3.0), 2);
}

#[test]
fn down_and_up_move_by_visual_rows_keeping_x() {
    let mut v = wrapped("aa|aa bbbb cccc dddd\nxy");
    down(&mut v);
    assert_view(&v, "aaaa bbbb cc|cc dddd\nxy");
    down(&mut v);
    assert_view(&v, "aaaa bbbb cccc dddd\nxy|");
    up(&mut v);
    assert_view(&v, "aaaa bbbb cc|cc dddd\nxy");
    up(&mut v);
    assert_view(&v, "aa|aa bbbb cccc dddd\nxy");
    // First row of the buffer: go to the start; xpos is forgotten.
    up(&mut v);
    assert_view(&v, "|aaaa bbbb cccc dddd\nxy");
    down(&mut v);
    assert_view(&v, "aaaa bbbb |cccc dddd\nxy");
}

#[test]
fn last_row_goes_to_buffer_end() {
    let mut v = wrapped("aaaa bbbb cc|cc dddd");
    down(&mut v);
    assert_view(&v, "aaaa bbbb cccc dddd|");
}

#[test]
fn vertical_move_stays_before_wrap_boundary() {
    // x = 9 on the second row; the first row has only 9 chars + a hanging blank.
    let mut v = wrapped("aaaa bbbb cccc dddd|");
    up(&mut v);
    assert_view(&v, "aaaa bbbb| cccc dddd");
    down(&mut v);
    assert_view(&v, "aaaa bbbb cccc dddd|");
}

#[test]
fn long_word_rows() {
    let mut v = wrapped("abc|defghijklmnopqrstuvwxyz");
    down(&mut v);
    assert_view(&v, "abcdefghijklm|nopqrstuvwxyz");
    down(&mut v);
    assert_view(&v, "abcdefghijklmnopqrstuvw|xyz");
    up(&mut v);
    up(&mut v);
    assert_view(&v, "abc|defghijklmnopqrstuvwxyz");
}

#[test]
fn extending_across_rows() {
    let mut v = wrapped("aa|aa bbbb cccc dddd");
    run(
        &mut v,
        "move",
        json!({"by": "lines", "forward": true, "extend": true}),
    );
    assert_view(&v, "aa[aa bbbb cc|]cc dddd");
}

#[test]
fn pages_count_rows() {
    let mut v = wrapped(&format!("|{TEXT}\n{TEXT}\n{TEXT}"));
    v.settings_mut().viewport_lines = 3;
    run(&mut v, "move", json!({"by": "pages", "forward": true}));
    // Three rows down: line 0 row 1, line 1 row 0, line 1 row 1.
    let l1 = TEXT.len() + 1;
    assert_eq!(v.selection().last().unwrap().b, l1 + 10);
    run(&mut v, "move", json!({"by": "pages", "forward": false}));
    assert_eq!(v.selection().last().unwrap().b, 0);
}

#[test]
fn bol_and_eol_use_visual_rows() {
    let mut v = wrapped("aaaa bbbb cc|cc dddd");
    run(&mut v, "move_to", json!({"to": "bol"}));
    assert_view(&v, "aaaa bbbb |cccc dddd");
    // Already at the row start: on to the line's first non-blank.
    run(&mut v, "move_to", json!({"to": "bol"}));
    assert_view(&v, "|aaaa bbbb cccc dddd");

    let mut v = wrapped("aa|aa bbbb cccc dddd");
    run(&mut v, "move_to", json!({"to": "eol"}));
    assert_view(&v, "aaaa bbbb| cccc dddd");
    run(&mut v, "move_to", json!({"to": "eol"}));
    assert_view(&v, "aaaa bbbb cccc dddd|");

    let mut v = wrapped("aaaa bbbb cc|cc dddd");
    run(&mut v, "move_to", json!({"to": "eol"}));
    assert_view(&v, "aaaa bbbb cccc dddd|");
    run(&mut v, "move_to", json!({"to": "hardbol"}));
    assert_view(&v, "|aaaa bbbb cccc dddd");
    run(&mut v, "move_to", json!({"to": "eol", "extend": true}));
    assert_view(&v, "[aaaa bbbb|] cccc dddd");
}

#[test]
fn without_wrap_or_layout_motion_is_by_lines() {
    let mut v = view("aa|aa bbbb cccc dddd\nxy");
    // Layout supplied, wrap off.
    down(&mut v);
    assert_view(&v, "aaaa bbbb cccc dddd\nxy|");
    // Wrap on, no layout.
    let mut v = wrapped("aa|aa bbbb cccc dddd\nxy");
    v.run_command("move", &json!({"by": "lines", "forward": true}));
    assert_view(&v, "aaaa bbbb cccc dddd\nxy|");
    v.run_command("move_to", &json!({"to": "eol"}));
    assert_view(&v, "aaaa bbbb cccc dddd\nxy|");
}

#[test]
fn toggle_and_set_settings() {
    let mut v = view("a|");
    assert!(!v.settings().word_wrap);
    assert_eq!(
        v.run_command("toggle_setting", &json!({"setting": "word_wrap"})),
        CommandResult::Handled
    );
    assert!(v.settings().word_wrap);
    v.run_command("toggle_setting", &json!({"setting": "word_wrap"}));
    assert!(!v.settings().word_wrap);
    v.run_command("toggle_setting", &json!({"setting": "auto_indent"}));
    assert!(!v.settings().auto_indent);
    assert!(matches!(
        v.run_command("toggle_setting", &json!({"setting": "nope"})),
        CommandResult::Error(_)
    ));
    assert!(matches!(
        v.run_command("toggle_setting", &Value::Null),
        CommandResult::Error(_)
    ));
    v.run_command(
        "set_setting",
        &json!({"setting": "wrap_width", "value": 80}),
    );
    assert_eq!(v.settings().wrap_width, 80);
    v.run_command(
        "set_setting",
        &json!({"setting": "word_wrap", "value": true}),
    );
    assert!(v.settings().word_wrap);
    assert!(matches!(
        v.run_command("set_setting", &json!({"setting": "tab_size", "value": 0})),
        CommandResult::Error(_)
    ));
}

#[test]
fn toggling_wrap_forgets_xpos() {
    let mut v = view("aaaa|\nbbbbbbbb");
    v.run_command("move", &json!({"by": "lines", "forward": true}));
    assert!(v.selection().regions()[0].xpos.is_some());
    v.run_command("toggle_setting", &json!({"setting": "word_wrap"}));
    assert!(v.selection().regions()[0].xpos.is_none());
}
