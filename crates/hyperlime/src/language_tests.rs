//! End-to-end tests of the language features through the [`Session`]
//! (keymap, commands, highlight worker queries).

use super::*;
use crate::paths::DataDirs;
use hl_keymap::{ContextQuery, Operator};

struct Fx {
    // Held so the directory outlives the session.
    _t: tempfile::TempDir,
    s: Session,
}

fn fx(name: &str, text: &str) -> Fx {
    let t = tempfile::tempdir().unwrap();
    let p = t.path().join(name);
    std::fs::write(&p, text).unwrap();
    let s = Session::new(DataDirs::at(t.path().join("data")), Some(&p), false).unwrap();
    Fx { _t: t, s }
}

impl Fx {
    fn key(&mut self, k: &str) -> KeyOutcome {
        let p = KeyPress::parse(k, self.s.platform).unwrap();
        self.s.handle_press(p)
    }
    fn typ(&mut self, text: &str) {
        for c in text.chars() {
            let name = match c {
                '\n' => "enter".to_owned(),
                '\t' => "tab".to_owned(),
                c => c.to_string(),
            };
            if self.key(&name) == KeyOutcome::Unbound {
                self.s
                    .run_command("insert", &json!({"characters": c.to_string()}));
            }
        }
    }
    fn text(&self) -> String {
        self.s.doc.view().buffer().text()
    }
    fn run(&mut self, name: &str, args: Value) {
        self.s.run_command(name, &args);
    }
    fn end(&mut self) {
        self.run("move_to", json!({"to": "eof"}));
    }
    fn popup_triggers(&self) -> Vec<String> {
        self.s
            .popup()
            .map(|p| p.items.iter().map(|c| c.item.trigger.clone()).collect())
            .unwrap_or_default()
    }
}

#[test]
fn toggle_comment_uses_syntax_metadata() {
    let mut f = fx("a.rs", "fn a() {}\nfn b() {}\nfn c() {}\n");
    f.run("select_all", Value::Null);
    f.run("toggle_comment", json!({"block": false}));
    assert_eq!(f.text(), "// fn a() {}\n// fn b() {}\n// fn c() {}\n");
    f.run("toggle_comment", json!({"block": false}));
    assert_eq!(f.text(), "fn a() {}\nfn b() {}\nfn c() {}\n");
    f.run("toggle_comment", json!({"block": true}));
    assert!(f.text().starts_with("/*") && f.text().trim_end().ends_with("*/"));

    let mut f = fx("a.py", "x = 1\ny = 2\n");
    f.run("select_all", Value::Null);
    f.run("toggle_comment", json!({"block": false}));
    assert_eq!(f.text(), "# x = 1\n# y = 2\n");
}

#[test]
fn comment_binding_is_in_the_keymap() {
    let f = fx("a.rs", "x\n");
    let b =
        f.s.keymap()
            .bindings_for("toggle_comment", &json!({"block": false}));
    assert!(!b.is_empty());
}

#[test]
fn indent_rules_on_enter_and_closing_brace() {
    let mut f = fx("a.py", "if x:");
    f.end();
    f.key("enter");
    assert_eq!(f.text(), "if x:\n\t");

    let mut f = fx("a.rs", "fn main() {");
    f.end();
    f.key("enter");
    assert_eq!(f.text(), "fn main() {\n\t");
    f.typ("x");
    f.key("enter");
    f.typ("}");
    assert_eq!(f.text(), "fn main() {\n\tx\n}");
}

#[test]
fn markdown_enter_does_not_indent() {
    // Markdown clears HTML's indent rules with empty patterns; those used to
    // match every line (Enter indented, the next key dedented again).
    let mut f = fx("a.txt", "");
    f.run("set_file_type", json!({"syntax": "Markdown"}));
    assert_eq!(f.s.status_info().syntax, "Markdown");
    f.typ("text");
    f.key("enter");
    assert_eq!(f.text(), "text\n");
    f.typ("more");
    f.key("enter");
    f.typ("}");
    assert_eq!(f.text(), "text\nmore\n}");

    let mut f = fx("a.md", "# Title");
    f.end();
    f.key("enter");
    assert_eq!(f.text(), "# Title\n");
}

#[test]
fn selector_context_asks_the_worker() {
    let mut f = fx("a.rs", "let s = \"abc\"; // note\n");
    let q = |f: &Fx, key: &str, sel: &str, op| {
        let ctx = DocContext::new(&f.s.doc, "");
        ctx.query(key, op, &json!(sel), false)
    };
    f.run("move_to", json!({"to": "bof"}));
    for _ in 0..10 {
        f.run("move", json!({"by": "characters", "forward": true}));
    }
    // Caret on the `b` inside the string.
    assert_eq!(q(&f, "selector", "string", Operator::Equal), Some(true));
    assert_eq!(q(&f, "selector", "comment", Operator::Equal), Some(false));
    assert_eq!(q(&f, "selector", "comment", Operator::NotEqual), Some(true));
    f.run("move_to", json!({"to": "eol"}));
    assert_eq!(q(&f, "selector", "comment", Operator::Equal), Some(true));
    f.run("move_to", json!({"to": "bof"}));
    assert_eq!(
        q(&f, "eol_selector", "comment", Operator::Equal),
        Some(true)
    );
}

#[test]
fn closing_quote_inside_unterminated_string_is_not_paired() {
    // Without the selector binding the pair rule would insert `""`.
    let mut f = fx("a.rs", "let s = \"abc ");
    f.end();
    f.typ("\"");
    assert_eq!(f.text(), "let s = \"abc \"");
    // Outside a string the pair is still inserted.
    let mut f = fx("a.rs", "let s = ");
    f.end();
    f.typ("\"");
    assert_eq!(f.text(), "let s = \"\"");
}

#[test]
fn bracket_pair_outlines() {
    let mut f = fx("a.rs", "fn f(a) {}\n");
    f.run("move_to", json!({"to": "bof"}));
    for _ in 0..5 {
        f.run("move", json!({"by": "characters", "forward": true}));
    }
    // Caret after `(`.
    assert_eq!(f.s.doc.bracket_positions(), vec![4, 6]);
    let mut rows = vec![hl_render::FrameLine::plain(0, "fn f(a) {}")];
    f.s.doc.outline_rows(&mut rows);
    assert_eq!(rows[0].outlines, vec![(4, 5), (6, 7)]);
    // A selection draws none.
    f.run("select_all", Value::Null);
    assert!(f.s.doc.bracket_positions().is_empty());
}

#[test]
fn tab_trigger_expands_and_tab_walks_the_fields() {
    let mut f = fx("a.rs", "");
    f.typ("fn");
    // `fn` is also a completion prefix: no popup because the word equals
    // the snippet trigger only; Tab must expand it regardless.
    f.s.hide_popup();
    assert!(f.s.doc.tab_trigger().is_some());
    f.key("tab");
    assert_eq!(f.text(), "fn name(args) -> () {\n\t\n}");
    assert!(f.s.doc.view().has_next_field());
    // Field 1 (name) is selected; typing replaces it.
    f.typ("go");
    f.s.hide_popup();
    f.key("tab");
    f.typ("x");
    f.s.hide_popup();
    assert_eq!(f.text(), "fn go(x) -> () {\n\t\n}");
    f.key("shift+tab");
    assert!(f.s.doc.view().has_prev_field() || f.s.doc.view().has_next_field());
    f.key("escape");
    assert!(!f.s.doc.view().has_next_field());
    // No trigger: Tab inserts a tab.
    let mut g = fx("a.rs", "zzz");
    g.end();
    g.key("tab");
    assert_eq!(g.text(), "zzz\t");
    // The trigger is scoped: Python has no `fn`.
    let mut h = fx("a.py", "fn");
    h.end();
    h.key("tab");
    assert_eq!(h.text(), "fn\t");
}

#[test]
fn completion_popup_flow() {
    let mut f = fx("a.txt", "hello_world helper\n");
    f.end();
    // Plain text is not code: auto_complete_selector keeps typing quiet
    // (Ctrl+Space still works), as in Sublime.
    f.typ("he");
    assert!(f.s.popup().is_none(), "no popup while typing prose");
    f.s.run_command("auto_complete", &serde_json::Value::Null);
    assert!(
        f.s.popup().is_some(),
        "explicit auto_complete works anywhere"
    );
    f.s.run_command("hide_auto_complete", &serde_json::Value::Null);
    f.s.run_command("left_delete", &serde_json::Value::Null);
    f.s.run_command("left_delete", &serde_json::Value::Null);
    // An empty selector: everywhere.
    f.s.run_command(
        "set_setting",
        &serde_json::json!({"setting": "auto_complete_selector", "value": ""}),
    );
    f.typ("h");
    assert!(f.s.popup().is_none(), "needs two chars");
    f.typ("e");
    let t = f.popup_triggers();
    assert!(t.contains(&"hello_world".to_string()) && t.contains(&"helper".to_string()));
    let ctx = DocContext::new(&f.s.doc, "").with_popup(f.s.popup().is_some());
    assert_eq!(
        ctx.query(
            "auto_complete_visible",
            Operator::Equal,
            &json!(true),
            false
        ),
        Some(true)
    );
    // Typing on narrows; backspace widens; Escape hides.
    f.typ("lp");
    assert_eq!(f.popup_triggers(), ["helper"]);
    f.key("backspace");
    f.key("backspace");
    assert!(f.s.popup().is_some());
    f.key("escape");
    assert!(f.s.popup().is_none());
    // Down then Tab commits the second candidate.
    f.run("auto_complete", Value::Null);
    let second = f.popup_triggers()[1].clone();
    f.s.popup_move(1);
    f.key("tab");
    assert!(f.s.popup().is_none());
    assert_eq!(f.text(), format!("hello_world helper\n{second}"));
    // Enter commits too (and inserts no newline).
    f.run("insert", json!({"characters": " "}));
    f.typ("hel");
    assert!(f.s.popup().is_some());
    f.key("enter");
    assert!(!f.text().ends_with('\n'));
    // Moving the caret hides the popup; Ctrl+Space shows it again.
    f.typ(" he");
    f.run("move", json!({"by": "characters", "forward": false}));
    assert!(f.s.popup().is_none());
    f.run("auto_complete", Value::Null);
    assert!(f.s.popup().is_some());
}

/// `cart.` opens the popup through a trigger char; the first letter of the
/// member narrows it instead of closing it for being a short prefix.
#[test]
fn a_popup_opened_by_a_trigger_stays_while_typing() {
    let mut f = fx("a.rs", "alpha apple zulu\n");
    f.s.doc.settings().unwrap().set(
        "auto_complete_triggers",
        json!([{"characters": ".", "selector": "source"}]),
    );
    f.end();
    f.typ("x.");
    assert!(f.s.popup().is_some(), "the trigger opens it");
    f.typ("a");
    let t = f.popup_triggers();
    assert!(t.contains(&"alpha".to_string()), "{t:?}");
    assert!(!t.contains(&"zulu".to_string()), "{t:?}");
    f.typ("p");
    assert!(f.popup_triggers().contains(&"apple".to_string()));
    f.key("backspace");
    assert!(f.s.popup().is_some());
    f.key("backspace");
    assert!(f.s.popup().is_none(), "the word is gone");
    // Without a trigger, one letter is still too short.
    f.typ(" a");
    assert!(f.s.popup().is_none());
}

#[test]
fn auto_complete_setting_off_disables_the_popup() {
    let mut f = fx("a.txt", "hello world\n");
    f.s.doc
        .settings()
        .unwrap()
        .set("auto_complete", json!(false));
    f.end();
    f.typ("he");
    assert!(f.s.popup().is_none());
    f.run("auto_complete", Value::Null);
    assert!(f.s.popup().is_some(), "explicit request still works");
}

#[test]
fn snippets_appear_in_the_popup_by_scope() {
    let mut f = fx("a.rs", "");
    f.typ("im");
    assert!(f.popup_triggers().contains(&"impl".to_string()));
    f.key("tab");
    assert!(f.text().starts_with("impl "), "{}", f.text());
    assert!(f.s.doc.view().has_next_field());
    let mut p = fx("a.py", "");
    p.typ("cl");
    assert!(p.popup_triggers().contains(&"class".to_string()));
    assert!(!p.popup_triggers().contains(&"impl".to_string()));
}

#[test]
fn symbols_and_goto_definition() {
    let src = "fn alpha() {}\n\nfn beta() {\n    alpha();\n}\n";
    let mut f = fx("a.rs", src);
    let names: Vec<String> = f.s.doc.symbols().into_iter().map(|s| s.name).collect();
    assert_eq!(names, ["alpha", "beta"]);
    // Caret on the call.
    f.run("move_to", json!({"to": "bof"}));
    for _ in 0..3 {
        f.run("move", json!({"by": "lines", "forward": true}));
    }
    for _ in 0..6 {
        f.run("move", json!({"by": "characters", "forward": true}));
    }
    assert_eq!(f.s.doc.word_at_caret(), "alpha");
    f.run("goto_definition", Value::Null);
    let r = f.s.doc.view().selection().last().unwrap();
    assert_eq!((r.begin(), r.end()), (3, 8));
    // Unknown word: a message.
    f.run("move_to", json!({"to": "eof"}));
    f.run("goto_definition", Value::Null);
    assert_eq!(f.s.take_messages(), ["Definition not found"]);
}

#[test]
fn goto_definition_searches_other_open_documents() {
    let mut f = fx("a.rs", "fn user() { helper(); }\n");
    let dir = f._t.path().to_path_buf();
    std::fs::write(dir.join("b.rs"), "fn pad() {}\nfn helper() {}\n").unwrap();
    f.s.open_path(&dir.join("b.rs"));
    // Back to the first tab with the caret on `helper`.
    let first = f.s.doc_for_path(&dir.join("a.rs")).unwrap();
    f.s.activate(first);
    f.run("move_to", json!({"to": "bof"}));
    for _ in 0..13 {
        f.run("move", json!({"by": "characters", "forward": true}));
    }
    assert_eq!(f.s.doc.word_at_caret(), "helper");
    f.run("goto_definition", Value::Null);
    assert!(f.s.doc.path().unwrap().ends_with("b.rs"));
    let r = f.s.doc.view().selection().last().unwrap();
    assert_eq!(f.s.doc.view().buffer().substr(r), "helper");
}

#[test]
fn auto_complete_selector_keeps_comments_quiet() {
    let mut f = fx("a.rs", "fn hello_world() {}\n// \n");
    // In a comment: no popup while typing.
    f.s.run_command("move_to", &serde_json::json!({"to": "bof"}));
    f.s.run_command("move", &serde_json::json!({"by": "lines", "forward": true}));
    f.s.run_command("move_to", &serde_json::json!({"to": "eol"}));
    f.typ("he");
    assert!(f.s.popup().is_none(), "comment");
    // In code: the popup opens.
    f.end();
    f.typ("he");
    assert!(
        f.popup_triggers().contains(&"hello_world".to_string()),
        "code"
    );
}
