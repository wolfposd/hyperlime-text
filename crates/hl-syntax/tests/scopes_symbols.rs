use hl_buffer::Buffer;
use hl_syntax::{
    ColorScheme, Highlighter, SymbolKind, SymbolList, Syntaxes, matches_selector, score_selector,
};

const RUST: &str = r#"use std::fmt;

/// Doc.
pub struct Point {
    x: i32,
}

impl Point {
    pub fn new(x: i32) -> Point {
        let s = "hello";
        // a comment
        Point { x }
    }
}

enum Color { Red }

trait Shape {
    fn area(&self) -> f64;
}

fn main() {
    let p = Point::new(1);
    println!("{}", p.x);
}
"#;

fn setup(text: &str) -> (Syntaxes, Highlighter, Buffer) {
    let syntaxes = Syntaxes::with_defaults();
    let rust = syntaxes.by_name("Rust").unwrap();
    let h = Highlighter::new(&syntaxes, rust, &ColorScheme::default_dark());
    (syntaxes, h, Buffer::from_str(text))
}

fn point_of(text: &str, needle: &str, nth_char: usize) -> usize {
    let byte = text.find(needle).unwrap();
    text[..byte].chars().count() + nth_char
}

#[test]
fn scope_at_points() {
    let (_, h, buf) = setup(RUST);
    let s = h.scope_at(&buf, point_of(RUST, "\"hello\"", 2)).unwrap();
    assert!(s.starts_with("source.rust "), "{s}");
    assert!(s.ends_with(' '));
    assert!(s.contains("string.quoted.double"), "{s}");
    assert!(matches_selector(&s, "source.rust string"));
    let c = h.scope_at(&buf, point_of(RUST, "a comment", 3)).unwrap();
    assert!(matches_selector(&c, "comment.line"), "{c}");
    assert!(!matches_selector(&c, "string"));
    let k = h.scope_at(&buf, point_of(RUST, "pub fn new", 0)).unwrap();
    assert!(matches_selector(&k, "storage.modifier"), "{k}");
    let f = h.scope_at(&buf, point_of(RUST, "new(x", 1)).unwrap();
    assert!(matches_selector(&f, "entity.name.function"), "{f}");
    // End of buffer is valid, beyond is not.
    let n = RUST.chars().count();
    assert!(h.scope_at(&buf, n).is_some());
    assert!(h.scope_at(&buf, n + 5).is_none());
    // Point 0.
    assert!(h.scope_at(&buf, 0).unwrap().starts_with("source.rust"));
}

#[test]
fn scope_at_uses_checkpoints_and_matches_full_parse() {
    let mut text = String::new();
    for i in 0..300 {
        text.push_str(&format!("fn f{i}() {{ let s = \"x{i}\"; }}\n"));
    }
    text.push_str("/* open\nstill comment\n*/ fn z() {}\n");
    let (_, mut h, buf) = setup(&text);
    let probe = point_of(&text, "still comment", 3);
    let cold = h.scope_at(&buf, probe).unwrap();
    assert!(matches_selector(&cold, "comment.block"), "{cold}");
    // Warm the checkpoints; the answer must not change.
    h.highlight_lines(&buf, 0..buf.line_count());
    assert_eq!(h.scope_at(&buf, probe).unwrap(), cold);
    let mid = point_of(&text, "\"x200\"", 2);
    assert!(
        h.scope_at(&buf, mid)
            .unwrap()
            .contains("string.quoted.double")
    );
}

#[test]
fn scope_ranges_tile_the_line() {
    let (_, h, buf) = setup(RUST);
    let line = 9; // `        let s = "hello";`
    let ranges = h.scope_ranges_for_line(&buf, line);
    let text = "        let s = \"hello\";";
    assert_eq!(ranges.first().unwrap().0.start, 0);
    assert_eq!(ranges.last().unwrap().0.end, text.chars().count());
    for w in ranges.windows(2) {
        assert_eq!(w[0].0.end, w[1].0.start);
        assert_ne!(w[0].1, w[1].1);
    }
    let q = text.find('"').unwrap() + 2;
    let hit = ranges.iter().find(|(r, _)| r.contains(&q)).unwrap();
    assert!(hit.1.contains("string.quoted"), "{}", hit.1);
    // Empty line: nothing.
    assert!(h.scope_ranges_for_line(&buf, 1).is_empty());
    // Out of range lines are clamped (the last line is empty).
    assert!(h.scope_ranges_for_line(&buf, 9999).is_empty());
}

#[test]
fn metadata_bundled_and_fallbacks() {
    let syn = Syntaxes::with_defaults();
    let m = syn.metadata_for_scope("source.rust");
    let lc = m.line_comment().expect("rust line comment");
    assert!(lc.start.starts_with("//"), "{lc:?}");
    let bc = m.block_comment().expect("rust block comment");
    assert_eq!(bc.end.as_deref().map(str::trim), Some("*/"));
    let py = syn.metadata_for_scope("source.python");
    assert_eq!(py.line_comment().unwrap().start.trim(), "#");
    assert!(py.increase_indent_pattern.is_some());
    // Empty registry still has fallbacks.
    let e = Syntaxes::empty().metadata_for_scope("source.rust");
    assert_eq!(e.line_comment().unwrap().start.trim(), "//");
    // Unknown scope: nothing.
    let u = syn.metadata_for_scope("source.nope");
    assert!(u.line_comment().is_none(), "{u:?}");
}

#[test]
fn add_tmpreferences_overrides() {
    let mut syn = Syntaxes::with_defaults();
    let plist = r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict><key>scope</key><string>source.rust</string>
<key>settings</key><dict><key>shellVariables</key><array>
<dict><key>name</key><string>TM_COMMENT_START</string><key>value</key><string>//! </string></dict>
</array></dict></dict></plist>"#;
    syn.add_tmpreferences(plist).unwrap();
    assert_eq!(
        syn.metadata_for_scope("source.rust")
            .line_comment()
            .unwrap()
            .start,
        "//! "
    );
    assert!(syn.add_tmpreferences("garbage").is_err());
}

#[test]
fn symbols_of_rust() {
    let (syn, h, buf) = setup(RUST);
    let md = syn.metadata_for_scope("source.rust");
    let syms = h.symbols(&buf, &md);
    let names: Vec<&str> = syms.iter().map(|s| s.name.as_str()).collect();
    for want in ["Point", "new", "Color", "Shape", "area", "main"] {
        assert!(names.contains(&want), "{want} in {names:?}");
    }
    assert!(!names.contains(&"println"), "{names:?}");
    let new = syms.iter().find(|s| s.name == "new").unwrap();
    assert_eq!(new.kind, Some(SymbolKind::Function));
    let chars: String = RUST
        .chars()
        .skip(new.region.start)
        .take(new.region.len())
        .collect();
    assert_eq!(chars, "new");
    assert!(new.scope.contains("entity.name.function"));
    assert!(
        syms.windows(2)
            .all(|w| w[0].region.start < w[1].region.start)
    );
    let st = syms.iter().find(|s| s.name == "Point").unwrap();
    assert_eq!(st.kind, Some(SymbolKind::Struct));
    let idx = h.indexed_symbols(&buf, &md);
    assert!(idx.iter().any(|s| s.name == "main"));
    let _ = SymbolList::Local;
}

#[test]
fn symbol_transformation_and_custom_rules() {
    let (mut syn, h, buf) = setup(RUST);
    let plist = r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict><key>scope</key><string>source.rust entity.name.function</string>
<key>settings</key><dict><key>showInSymbolList</key><integer>1</integer>
<key>symbolTransformation</key><string>s/^(.+)$/fn $1/;</string></dict></dict></plist>"#;
    syn.add_tmpreferences(plist).unwrap();
    let md = syn.metadata_for_scope("source.rust");
    let names: Vec<String> = h.symbols(&buf, &md).into_iter().map(|s| s.name).collect();
    assert!(names.contains(&"fn main".to_string()), "{names:?}");
    assert!(names.contains(&"Point".to_string()), "{names:?}");

    // Hiding rule beats the generic show rule when more specific.
    let hide = r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict><key>scope</key><string>source.rust entity.name.function.rust</string>
<key>settings</key><dict><key>showInSymbolList</key><integer>0</integer></dict></dict></plist>"#;
    syn.add_tmpreferences(hide).unwrap();
    let md = syn.metadata_for_scope("source.rust");
    let names: Vec<String> = h.symbols(&buf, &md).into_iter().map(|s| s.name).collect();
    assert!(!names.iter().any(|n| n.contains("main")), "{names:?}");
    assert!(names.contains(&"Point".to_string()));
}

#[test]
fn selector_scoring_public() {
    let s = "source.rust meta.function.rust ";
    assert!(score_selector(s, "meta.function") > score_selector(s, "source"));
    assert_eq!(score_selector(s, "text"), 0);
}

#[test]
#[ignore = "perf: run with --release -- --ignored --nocapture"]
fn perf_symbols_50k_lines() {
    let mut text = String::new();
    for i in 0..10_000 {
        text.push_str(&format!(
            "pub struct S{i} {{\n    x: i32,\n}}\nimpl S{i} {{\n    pub fn f{i}(&self) -> i32 {{\n        self.x + {i}\n    }}\n}}\n\n"
        ));
    }
    text.push_str("fn main() {}\n");
    let (syn, h, buf) = setup(&text);
    let md = syn.metadata_for_scope("source.rust");
    let t = std::time::Instant::now();
    let syms = h.symbols(&buf, &md);
    println!(
        "{} lines, {} symbols in {:?}",
        buf.line_count(),
        syms.len(),
        t.elapsed()
    );
    assert!(syms.len() >= 30_000);
}
