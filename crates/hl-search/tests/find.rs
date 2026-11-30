use hl_buffer::Buffer;
use hl_search::find::*;
use hl_search::{Engine, FindOptions, Haystack, Pattern, TextCache};
use hl_text::Region;
use std::sync::atomic::AtomicBool;

fn b(s: &str) -> Buffer {
    Buffer::from_str(s)
}
fn lit() -> FindOptions {
    FindOptions::default()
}
fn rx() -> FindOptions {
    FindOptions {
        regex: true,
        case_sensitive: true,
        ..Default::default()
    }
}
fn r(a: usize, c: usize) -> Region {
    Region::new(a, c)
}
fn apply(s: &str, edits: &[Edit]) -> String {
    let mut buf = b(s);
    for e in edits.iter().rev() {
        buf.replace(e.region, &e.text);
    }
    buf.text()
}

#[test]
fn case_sensitivity() {
    let buf = b("Foo foo FOO");
    assert_eq!(find_all(&buf, "foo", &lit(), None).len(), 3);
    let cs = FindOptions {
        case_sensitive: true,
        ..lit()
    };
    assert_eq!(find_all(&buf, "foo", &cs, None), vec![r(4, 7)]);
}

#[test]
fn whole_word() {
    let o = FindOptions {
        whole_word: true,
        ..lit()
    };
    let buf = b("foo foobar barfoo foo_bar (foo) foo.");
    assert_eq!(
        find_all(&buf, "foo", &o, None),
        vec![r(0, 3), r(27, 30), r(32, 35)]
    );
}

#[test]
fn literal_is_escaped() {
    let buf = b("a.c abc a+b");
    assert_eq!(find_all(&buf, "a.c", &lit(), None), vec![r(0, 3)]);
    assert_eq!(find_all(&buf, "a+b", &lit(), None), vec![r(8, 11)]);
    assert_eq!(find_all(&buf, "a.c", &rx(), None).len(), 2);
}

#[test]
fn invalid_pattern_finds_nothing() {
    assert!(find_all(&b("abc"), "(", &rx(), None).is_empty());
    assert!(find_all(&b("abc"), "", &lit(), None).is_empty());
    assert!(Pattern::new("(", &rx()).is_err());
}

#[test]
fn forward_wrap_and_reverse() {
    let buf = b("ab ab ab");
    let o = lit();
    assert_eq!(find_next(&buf, "ab", 0, &o, false), Some(r(0, 2)));
    assert_eq!(find_next(&buf, "ab", 1, &o, false), Some(r(3, 5)));
    assert_eq!(find_next(&buf, "ab", 7, &o, false), Some(r(0, 2)));
    let nowrap = FindOptions {
        wrap: false,
        ..lit()
    };
    assert_eq!(find_next(&buf, "ab", 7, &nowrap, false), None);
    assert_eq!(find_next(&buf, "ab", 8, &o, true), Some(r(6, 8)));
    assert_eq!(find_next(&buf, "ab", 5, &o, true), Some(r(3, 5)));
    assert_eq!(find_next(&buf, "ab", 1, &o, true), Some(r(6, 8)));
    assert_eq!(find_next(&buf, "ab", 1, &nowrap, true), None);
}

#[test]
fn reverse_far_away() {
    let mut s = String::from("needle\n");
    s.push_str(&"x".repeat(100_000));
    let buf = b(&s);
    let end = buf.len();
    assert_eq!(find_next(&buf, "needle", end, &lit(), true), Some(r(0, 6)));
}

#[test]
fn in_selection() {
    let buf = b("ab ab ab ab");
    let sel = [r(3, 8)];
    assert_eq!(
        find_all(&buf, "ab", &lit(), Some(&sel)),
        vec![r(3, 5), r(6, 8)]
    );
    let sel2 = [r(3, 7)];
    assert_eq!(find_all(&buf, "ab", &lit(), Some(&sel2)), vec![r(3, 5)]);
    assert_eq!(
        find_next_within(&buf, "ab", 0, &lit(), false, &sel),
        Some(r(3, 5))
    );
    assert_eq!(
        find_next_within(&buf, "ab", 8, &lit(), false, &sel),
        Some(r(3, 5))
    );
    assert_eq!(
        find_next_within(&buf, "ab", 8, &lit(), true, &sel),
        Some(r(6, 8))
    );
}

#[test]
fn multibyte_offsets() {
    let mut s = String::new();
    for _ in 0..500 {
        s.push_str("héllo wörld 日本語 😀 ");
    }
    s.push_str("TARGET");
    let buf = b(&s);
    let n = buf.len();
    assert_eq!(find_all(&buf, "TARGET", &lit(), None), vec![r(n - 6, n)]);
    let all = find_all(&buf, "日本語", &lit(), None);
    assert_eq!(all.len(), 500);
    for m in &all {
        assert_eq!(buf.substr(*m), "日本語");
    }
    let hay = Haystack::from_buffer(&buf);
    for c in (0..=n).step_by(37) {
        assert_eq!(hay.byte_to_char(hay.char_to_byte(c)), c);
    }
    // Case-insensitive non-ASCII.
    assert_eq!(find_all(&b("ÉCOLE école"), "école", &lit(), None).len(), 2);
}

#[test]
fn regex_groups_and_syntaxes() {
    let buf = b("john smith");
    let o = rx();
    let e = replace_all(&buf, r"(\w+) (\w+)", "$2, $1", &o, None);
    assert_eq!(apply("john smith", &e), "smith, john");
    let e = replace_all(&buf, r"(\w+) (\w+)", r"\2, \1", &o, None);
    assert_eq!(apply("john smith", &e), "smith, john");
    let e = replace_all(&buf, r"(?P<a>\w+) (?P<b>\w+)", "${b}-${a}", &o, None);
    assert_eq!(apply("john smith", &e), "smith-john");
    let e = replace_all(&buf, r"(\w+) (\w+)", r"$1\n\t$2 $$ \\", &o, None);
    assert_eq!(apply("john smith", &e), "john\n\tsmith $ \\");
    let e = replace_all(&buf, r"john", "[$&|$0]", &o, None);
    assert_eq!(apply("john smith", &e), "[john|john] smith");
}

#[test]
fn case_escapes() {
    let o = rx();
    let run = |pat: &str, rep: &str, s: &str| apply(s, &replace_all(&b(s), pat, rep, &o, None));
    assert_eq!(run(r"(\w+)", r"\u$1", "foo bar"), "Foo Bar");
    assert_eq!(run(r"(\w+)", r"\U$1", "foo bar"), "FOO BAR");
    assert_eq!(run(r"(\w+) (\w+)", r"\U$1\E $2", "foo bar"), "FOO bar");
    assert_eq!(run(r"(\w+)", r"\L$1", "FOO BAR"), "foo bar");
    assert_eq!(run(r"(\w+)", r"\l$1", "FOO"), "fOO");
    assert_eq!(run(r"(\w+)", r"\u\L$1", "fOO"), "Foo");
    assert_eq!(run(r"(\w+)", r"x\Uy$1", "ab"), "xYAB");
}

#[test]
fn literal_replacement_is_verbatim() {
    let buf = b("a.b");
    let e = replace_all(&buf, ".", r"$1\n\U", &lit(), None);
    assert_eq!(apply("a.b", &e), r"a$1\n\Ub");
}

#[test]
fn preserve_case_exact() {
    let o = FindOptions {
        preserve_case: true,
        ..lit()
    };
    let s = "foo Foo FOO fOo";
    let e = replace_all(&b(s), "foo", "bar", &o, None);
    // mixed case leaves the replacement text as written
    assert_eq!(apply(s, &e), "bar Bar BAR bar");
}

#[test]
fn replace_one_wraps() {
    let buf = b("x a x");
    let e = replace_one(&buf, "x", "yy", &lit(), 3).unwrap();
    assert_eq!(
        e,
        Edit {
            region: r(4, 5),
            text: "yy".into()
        }
    );
    let e = replace_one(&buf, "x", "yy", &lit(), 5).unwrap();
    assert_eq!(e.region, r(0, 1));
}

#[test]
fn replace_within_selection() {
    let buf = b("ab ab ab");
    let e = replace_all(&buf, "ab", "X", &lit(), Some(&[r(3, 8)]));
    assert_eq!(apply("ab ab ab", &e), "ab X X");
}

#[test]
fn engine_fallback() {
    let o = rx();
    assert_eq!(Pattern::new(r"a+b", &o).unwrap().engine(), Engine::Fast);
    assert_eq!(
        Pattern::new(r"(?<=x)a", &o).unwrap().engine(),
        Engine::Fancy
    );
    assert_eq!(Pattern::new(r"(\w)\1", &o).unwrap().engine(), Engine::Fancy);
    let buf = b("xa ya aa bb");
    assert_eq!(find_all(&buf, r"(?<=x)a", &o, None), vec![r(1, 2)]);
    assert_eq!(find_all(&buf, r"(\w)\1", &o, None), vec![r(6, 8), r(9, 11)]);
    assert_eq!(find_all(&buf, r"a(?= )", &o, None).len(), 3);
    let e = replace_all(&buf, r"(\w)\1", "<$1>", &o, None);
    assert_eq!(apply("xa ya aa bb", &e), "xa ya <a> <b>");
}

#[test]
fn regex_line_anchors_and_empty_matches() {
    let buf = b("a\nb\nc");
    let e = replace_all(&buf, "^", "> ", &rx(), None);
    assert_eq!(apply("a\nb\nc", &e), "> a\n> b\n> c");
    let e = replace_all(&buf, "$", ";", &rx(), None);
    assert_eq!(apply("a\nb\nc", &e), "a;\nb;\nc;");
}

#[test]
fn multibyte_replace() {
    let s = "日本 x 日本 x";
    let e = replace_all(&b(s), "x", "é", &lit(), None);
    assert_eq!(apply(s, &e), "日本 é 日本 é");
}

#[test]
fn limits_and_cancel() {
    let buf = b(&"a ".repeat(1000));
    let hay = Haystack::from_buffer(&buf);
    let pat = Pattern::new("a", &lit()).unwrap();
    let res = find_all_in(
        &hay,
        &pat,
        None,
        &FindLimits {
            max_matches: 10,
            cancel: None,
        },
    );
    assert_eq!(res.matches.len(), 10);
    assert!(res.truncated);
    let flag = AtomicBool::new(true);
    let res = find_all_in(
        &hay,
        &pat,
        None,
        &FindLimits {
            max_matches: usize::MAX,
            cancel: Some(&flag),
        },
    );
    assert!(res.cancelled);
    assert!(res.matches.is_empty());
}

#[test]
fn text_cache_refreshes() {
    let mut buf = b("abc");
    let mut cache = TextCache::new();
    assert_eq!(cache.get(&buf).as_str(), "abc");
    buf.insert(3, "d");
    assert_eq!(cache.get(&buf).as_str(), "abcd");
}
