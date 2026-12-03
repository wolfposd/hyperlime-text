//! Tests of the window's spell checking (with the fake provider).

use std::time::{Duration, Instant};

use hl_text::Region;
use serde_json::{Value, json};

use super::SPELL_KEY;
use crate::paths::DataDirs;
use crate::session::Session;
use crate::spell::tests::{FAKE_PROVIDER, have_python};

/// A Python file with a typo in a comment and the same word as code.
const SRC: &str = "# this is teh comment\nteh = 1\n# a fine text\n";

fn fx(extra: &str) -> (tempfile::TempDir, Session) {
    let t = tempfile::tempdir().unwrap();
    let file = t.path().join("a.py");
    std::fs::write(&file, SRC).unwrap();
    let dirs = DataDirs::at(t.path().join("data"));
    std::fs::create_dir_all(dirs.user()).unwrap();
    let prefs = json!({
        "spell_check": true,
        "spell_check_provider": ["python3", "-c", FAKE_PROVIDER],
    });
    let mut prefs = prefs.as_object().unwrap().clone();
    if let Ok(Value::Object(more)) = serde_json::from_str::<Value>(extra) {
        prefs.extend(more);
    }
    std::fs::write(dirs.user_preferences(), Value::Object(prefs).to_string()).unwrap();
    let mut s = Session::with_args(dirs, &[file], &[], false).unwrap();
    s.sync_settings();
    (t, s)
}

/// Updates the marks until `cond` holds (answers arrive asynchronously).
fn marks_until(s: &mut Session, mut cond: impl FnMut(&[Region]) -> bool) -> Vec<Region> {
    let end = Instant::now() + Duration::from_secs(30);
    loop {
        let n = s.doc.view().buffer().line_count();
        s.update_spelling(0..n);
        let marks = s.doc.plugin_regions_mapped(SPELL_KEY);
        if cond(&marks) || Instant::now() >= end {
            return marks;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn misspellings_in_prose_are_marked_and_fixed() {
    if !have_python() {
        return;
    }
    let (_t, mut s) = fx("{}");
    // Only the comment's "teh" (10..13), not the variable `teh`.
    let marks = marks_until(&mut s, |m| !m.is_empty());
    assert_eq!(marks, [Region::new(10, 13)]);
    let pr = s.doc.plugin_region(SPELL_KEY).unwrap();
    assert!(pr.scope.contains("region.redish"));

    // next_misspelling selects it.
    s.run_command("move_to", &json!({"to": "eof"}));
    s.run_command("next_misspelling", &Value::Null);
    let sel = s.doc.view().selection().last().unwrap();
    assert_eq!((sel.begin(), sel.end()), (10, 13));

    // Suggestions come back as a shell request; choosing one replaces it.
    s.run_command("spell_suggestions", &Value::Null);
    let reqs = s.take_shell_requests();
    let (_, args) = reqs.iter().find(|(n, _)| n == "show_suggestions").unwrap();
    assert_eq!(args["suggestions"], json!(["the", "tea"]));
    assert_eq!(
        (args["a"].clone(), args["b"].clone()),
        (json!(10), json!(13))
    );
    s.run_command("spell_replace", &json!({"a": 10, "b": 13, "text": "the"}));
    assert!(
        s.doc
            .view()
            .buffer()
            .text()
            .starts_with("# this is the comment\n")
    );
    let marks = marks_until(&mut s, <[Region]>::is_empty);
    assert!(marks.is_empty());

    // add_word saves it to the User Preferences and stops marking it.
    s.run_command("move_to", &json!({"to": "eof"}));
    s.run_command("insert", &json!({"characters": "# wrld\n"}));
    let marks = marks_until(&mut s, |m| !m.is_empty());
    assert_eq!(marks.len(), 1);
    s.run_command("add_word", &json!({"word": "wrld"}));
    let prefs = std::fs::read_to_string(s.dirs().user_preferences()).unwrap();
    assert!(prefs.contains("wrld"), "{prefs}");
    let marks = marks_until(&mut s, <[Region]>::is_empty);
    assert!(marks.is_empty());

    // ignore_word: a view setting.
    s.run_command("insert", &json!({"characters": "# zzyzx\n"}));
    assert_eq!(marks_until(&mut s, |m| !m.is_empty()).len(), 1);
    s.run_command("ignore_word", &json!({"word": "zzyzx"}));
    assert!(marks_until(&mut s, <[Region]>::is_empty).is_empty());

    // Turning spell_check off clears the marks.
    s.run_command("insert", &json!({"characters": "# qwrt\n"}));
    assert_eq!(marks_until(&mut s, |m| !m.is_empty()).len(), 1);
    s.run_command(
        "set_setting",
        &json!({"setting": "spell_check", "value": false}),
    );
    assert!(s.update_spelling(0..10));
    assert!(s.doc.plugin_region(SPELL_KEY).is_none());
}

#[test]
fn without_a_provider_spell_check_says_so() {
    let (_t, mut s) = fx(r#"{"spell_check_provider": []}"#);
    s.take_messages();
    assert!(!s.update_spelling(0..3));
    assert!(
        s.take_messages()
            .iter()
            .any(|m| m.contains("spell_check_provider"))
    );
    // Only once.
    s.update_spelling(0..3);
    assert!(s.take_messages().is_empty());
}

/// The captions of `entries` (`-` for separators).
fn captions(entries: &[crate::menu_model::Entry]) -> Vec<String> {
    entries
        .iter()
        .map(|e| {
            if e.separator {
                "-".into()
            } else {
                e.caption.clone()
            }
        })
        .collect()
}

#[test]
fn context_menu_on_a_misspelled_word_starts_with_suggestions() {
    if !have_python() {
        return;
    }
    let (_t, mut s) = fx("{}");
    assert_eq!(
        marks_until(&mut s, |m| !m.is_empty()),
        [Region::new(10, 13)]
    );
    let plain = captions(&s.context_menu_entries());
    // The caret stays at 0: the clicked position decides.
    for point in [10, 11, 13] {
        let entries = s.context_menu_entries_at(Some(point));
        let c = captions(&entries);
        assert_eq!(
            c[..5],
            ["the", "tea", "Add to Dictionary", "Ignore", "-"],
            "{c:?}"
        );
        assert_eq!(c[5..], plain[..]);
        assert_eq!(entries[0].command.as_deref(), Some("spell_replace"));
        assert_eq!(entries[0].args, json!({"a": 10, "b": 13, "text": "the"}));
        assert_eq!(entries[2].command.as_deref(), Some("add_word"));
        assert_eq!(entries[2].args, json!({"word": "teh"}));
        assert_eq!(entries[3].command.as_deref(), Some("ignore_word"));
    }
    // Elsewhere (including the code `teh`, which is not marked) the menu
    // is unchanged.
    for point in [Some(5), Some(23), None] {
        assert_eq!(captions(&s.context_menu_entries_at(point)), plain);
    }

    // Choosing a suggestion replaces the word through spell_replace.
    let e = s.context_menu_entries_at(Some(11)).remove(0);
    s.run_command(e.command.as_deref().unwrap(), &e.args);
    assert!(
        s.doc
            .view()
            .buffer()
            .text()
            .starts_with("# this is the comment\n")
    );
    assert!(marks_until(&mut s, <[Region]>::is_empty).is_empty());

    // A word without suggestions: a disabled row, then Add / Ignore, which
    // go through add_word / ignore_word.
    s.run_command("move_to", &json!({"to": "eof"}));
    s.run_command("insert", &json!({"characters": "# zzyzx\n"}));
    let marks = marks_until(&mut s, |m| !m.is_empty());
    assert_eq!(marks.len(), 1);
    let r = marks[0];
    let entries = s.context_menu_entries_at(Some(r.begin() + 1));
    assert_eq!(
        captions(&entries)[..4],
        ["No Suggestions", "Add to Dictionary", "Ignore", "-"]
    );
    assert!(!entries[0].enabled && entries[0].command.is_none());
    let ignore = &entries[2];
    s.run_command(ignore.command.as_deref().unwrap(), &ignore.args);
    assert!(marks_until(&mut s, <[Region]>::is_empty).is_empty());
    assert_eq!(captions(&s.context_menu_entries_at(Some(r.begin()))), plain);
}
