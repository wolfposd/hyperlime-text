use serde_json::{Value, json};

use crate::testing::{assert_view, view};
use crate::{CommandResult, View};

fn snip(v: &mut View, contents: &str) {
    assert_eq!(
        v.run_command("insert_snippet", &json!({ "contents": contents })),
        CommandResult::Handled
    );
}

fn typ(v: &mut View, s: &str) {
    for c in s.chars() {
        v.run_command("insert", &json!({ "characters": c.to_string() }));
    }
}

fn cmd(v: &mut View, name: &str) {
    v.run_command(name, &Value::Null);
}

#[test]
fn fields_navigate_and_end_at_dollar_zero() {
    let mut v = view("|");
    snip(&mut v, "fn ${1:name}($2) {\n\t$0\n}");
    assert_view(&v, "fn [name|]() {\n\t\n}");
    assert!(v.has_next_field() && !v.has_prev_field());
    typ(&mut v, "main");
    assert_view(&v, "fn main|() {\n\t\n}");
    cmd(&mut v, "next_field");
    assert_view(&v, "fn main(|) {\n\t\n}");
    assert!(v.has_prev_field());
    cmd(&mut v, "prev_field");
    assert_view(&v, "fn [main|]() {\n\t\n}");
    // prev on the first field stays put.
    cmd(&mut v, "prev_field");
    assert_view(&v, "fn [main|]() {\n\t\n}");
    cmd(&mut v, "next_field");
    cmd(&mut v, "next_field");
    assert_view(&v, "fn main() {\n\t|\n}");
    assert!(!v.has_next_field());
    // No session: next_field is a no-op.
    cmd(&mut v, "next_field");
    assert_view(&v, "fn main() {\n\t|\n}");
}

#[test]
fn last_field_exits_to_end_without_dollar_zero() {
    let mut v = view("|");
    snip(&mut v, "a${1:x}b");
    cmd(&mut v, "next_field");
    assert_view(&v, "axb|");
    assert!(!v.has_next_field());
}

#[test]
fn snippet_without_fields_places_caret_at_dollar_zero() {
    let mut v = view("x|y");
    snip(&mut v, "($0)");
    assert_view(&v, "x(|)y");
    assert!(!v.has_next_field());
    let mut v = view("[ab|]");
    snip(&mut v, "(${0:$SELECTION})");
    assert_view(&v, "(|ab)");
}

#[test]
fn mirrors_follow_typing() {
    let mut v = view("|");
    snip(&mut v, "let $1 = ${1:x}; // $1");
    // Placeholder and both mirrors are selected.
    assert_view(&v, "let [x|] = [x|]; // [x|]");
    typ(&mut v, "abc");
    assert_eq!(v.buffer().text(), "let abc = abc; // abc");
    assert_view(&v, "let abc| = abc|; // abc|");
    cmd(&mut v, "left_delete");
    assert_eq!(v.buffer().text(), "let ab = ab; // ab");
}

#[test]
fn transformed_mirror_updates_from_placeholder() {
    let mut v = view("|");
    snip(&mut v, "${1:Foo} ${1/(.*)/\\U$1/} end");
    assert_view(&v, "[Foo|] FOO end");
    typ(&mut v, "bar");
    assert_eq!(v.buffer().text(), "bar BAR end");
    cmd(&mut v, "left_delete");
    assert_eq!(v.buffer().text(), "ba BA end");
}

#[test]
fn mirror_edit_is_one_undo_step() {
    let mut v = view("|");
    snip(&mut v, "${1:x}-$1");
    typ(&mut v, "q");
    assert_eq!(v.buffer().text(), "q-q");
    cmd(&mut v, "undo");
    // Undo reverts the typing together with the mirror update.
    assert_eq!(v.buffer().text(), "x-x");
    assert!(!v.has_next_field(), "undo ends the session");
    cmd(&mut v, "undo");
    assert_eq!(v.buffer().text(), "");
}

#[test]
fn replacing_a_default_removes_nested_fields() {
    let mut v = view("|");
    snip(&mut v, "${1:foo ${2:bar}}|${3:z}");
    assert_view(&v, "[foo bar|]|z");
    typ(&mut v, "k");
    cmd(&mut v, "next_field");
    // Field 2 is gone: next goes straight to field 3.
    assert_view(&v, "k|[z|]");
}

#[test]
fn editing_a_nested_field_keeps_the_outer_one() {
    let mut v = view("|");
    snip(&mut v, "${1:foo ${2:bar}}!");
    cmd(&mut v, "next_field");
    assert_view(&v, "foo [bar|]!");
    typ(&mut v, "baz");
    cmd(&mut v, "prev_field");
    assert_view(&v, "[foo baz|]!");
}

#[test]
fn adjacent_fields_stay_separate() {
    let mut v = view("|");
    snip(&mut v, "${1:a}${2:b}");
    typ(&mut v, "xyz");
    cmd(&mut v, "next_field");
    assert_view(&v, "xyz[b|]");
}

#[test]
fn leaving_the_field_ends_the_session() {
    let mut v = view("|");
    snip(&mut v, "[${1:a}]");
    assert!(v.has_next_field());
    v.run_command("move", &json!({"by": "characters", "forward": true}));
    // Caret moved to the end of the field: still inside.
    assert!(v.has_next_field());
    v.run_command("move", &json!({"by": "characters", "forward": true}));
    assert!(!v.has_next_field());
    // clear_fields ends it explicitly.
    let mut v = view("|");
    snip(&mut v, "${1:a} ${2:b}");
    cmd(&mut v, "clear_fields");
    assert!(!v.has_next_field());
    assert_view(&v, "[a|] b");
}

#[test]
fn multi_cursor_expansion() {
    let mut v = view("|a\n|b");
    snip(&mut v, "<${1:t}>$0</$1>");
    assert_view(&v, "<[t|]></[t|]>a\n<[t|]></[t|]>b");
    typ(&mut v, "p");
    assert_eq!(v.buffer().text(), "<p></p>a\n<p></p>b");
    cmd(&mut v, "next_field");
    assert_view(&v, "<p>|</p>a\n<p>|</p>b");
}

#[test]
fn multi_cursor_indentation() {
    let mut v = view("  |\n  |");
    snip(&mut v, "if ${1:c} {\n\t$0\n}");
    assert_eq!(
        v.buffer().text(),
        "  if c {\n  \t\n  }\n  if c {\n  \t\n  }"
    );
}

#[test]
fn name_argument_uses_resolver() {
    let mut v = view("|");
    assert!(matches!(
        v.run_command("insert_snippet", &json!({"name": "x"})),
        CommandResult::Error(_)
    ));
    v.set_snippet_resolver(Some(Box::new(|n| {
        (n == "Packages/T/a.sublime-snippet").then(|| "a${1:b}".to_string())
    })));
    assert_eq!(
        v.run_command(
            "insert_snippet",
            &json!({"name": "Packages/T/a.sublime-snippet"})
        ),
        CommandResult::Handled
    );
    assert_view(&v, "a[b|]");
    assert!(matches!(
        v.run_command("insert_snippet", &json!({"contents": "${1:"})),
        CommandResult::Error(_)
    ));
}

#[test]
fn file_variables() {
    let mut v = view("|");
    v.set_file_path(Some("/tmp/dir/main.rs".into()));
    snip(&mut v, "$TM_FILENAME ${TM_FILEPATH} $TM_LINE_NUMBER");
    assert_eq!(v.buffer().text(), "main.rs /tmp/dir/main.rs 1");
}

#[test]
fn commit_completion_text_and_snippet() {
    let mut v = view("let he|");
    assert_eq!(v.completion_prefix(), "he");
    v.run_command(
        "commit_completion",
        &json!({"prefix": "he", "text": "hello"}),
    );
    assert_view(&v, "let hello|");
    cmd(&mut v, "undo");
    assert_view(&v, "let he|");

    let mut v = view("x fn|");
    v.run_command(
        "commit_completion",
        &json!({"prefix": "fn", "snippet": "fn ${1:name}() {}"}),
    );
    assert_view(&v, "x fn [name|]() {}");
    typ(&mut v, "go");
    cmd(&mut v, "next_field");
    assert_eq!(v.buffer().text(), "x fn go() {}");
    assert!(matches!(
        v.run_command("commit_completion", &Value::Null),
        CommandResult::Error(_)
    ));
}
