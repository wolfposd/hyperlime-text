//! Tests of the spell check interface (with a fake Python provider).

use std::time::{Duration, Instant};

use super::*;

/// A stand-in provider: knows a few words, suggests "the" for "teh".
pub(crate) const FAKE_PROVIDER: &str = r#"
import json, sys
known = {"hello", "world", "the", "this", "is", "a", "text", "comment", "fine"}
for line in sys.stdin:
    m = json.loads(line)
    method, params, mid = m.get("method"), m.get("params") or {}, m.get("id")
    if method == "initialize":
        known.update(params.get("added_words", []))
        res = {"name": "fake", "languages": ["en"], "dictionaries": params.get("dictionaries")}
    elif method == "check":
        res = {"misspelled": [w for w in params["words"] if w.lower() not in known]}
    elif method == "suggest":
        res = {"suggestions": ["the", "tea"][: params.get("max", 5)] if params["word"] == "teh" else []}
    elif method == "add_word":
        known.add(params["word"].lower())
        continue
    else:
        res = None
    if mid is not None:
        print(json.dumps({"id": mid, "result": res}), flush=True)
"#;

pub(crate) fn have_python() -> bool {
    std::process::Command::new("python3")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

pub(crate) fn fake_command() -> Vec<String> {
    vec!["python3".into(), "-c".into(), FAKE_PROVIDER.into()]
}

#[test]
fn words_to_check() {
    let w = |s: &str| words_in(s).into_iter().map(|(_, w)| w).collect::<Vec<_>>();
    assert_eq!(
        w("Hello, wrld! don't stop"),
        ["Hello", "wrld", "don't", "stop"]
    );
    // Code-like and short words are skipped.
    assert_eq!(w("fooBar x var_name v2 HTTP ok"), ["ok"]);
    assert_eq!(words_in("  teh"), vec![(2, "teh".to_owned())]);
    assert_eq!(w("it's 'quoted'"), ["it's", "quoted"]);
}

#[test]
fn the_provider_checks_suggests_and_learns_words() {
    if !have_python() {
        eprintln!("python3 not found; skipping");
        return;
    }
    let mut sc = SpellChecker::start(
        &fake_command(),
        vec!["/d/en.dic".into()],
        vec!["hyperlime".into()],
        None,
    )
    .expect("provider starts");
    sc.prefetch(["hello".to_owned(), "teh".to_owned(), "hyperlime".to_owned()]);
    let end = Instant::now() + Duration::from_secs(20);
    while sc.verdict("teh").is_none() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(sc.verdict("teh"), Some(false));
    assert_eq!(sc.verdict("hello"), Some(true));
    assert_eq!(
        sc.verdict("hyperlime"),
        Some(true),
        "added words go to initialize"
    );
    assert_eq!(sc.provider_name().as_deref(), Some("fake"));
    assert_eq!(sc.suggest("teh", 1, Duration::from_secs(10)), ["the"]);
    assert!(sc.suggest("zzz", 5, Duration::from_secs(10)).is_empty());
    let v = sc.version();
    sc.add_word("teh");
    assert_eq!(sc.verdict("teh"), Some(true));
    assert!(sc.version() > v);
    // A missing program is an error, not a panic.
    assert!(SpellChecker::start(&["no-such-provider-xyz".into()], vec![], vec![], None).is_err());
    assert!(SpellChecker::start(&[], vec![], vec![], None).is_err());
}
