use std::path::Path;

use hl_syntax::{ColorScheme, Highlighter, Syntaxes};

#[test]
fn lookup_by_path_first_line_name_scope() {
    let s = Syntaxes::with_defaults();
    let rust = s
        .for_path(Path::new("src/main.rs"))
        .expect("rust by extension");
    assert_eq!(s.name(rust), "Rust");
    assert_eq!(s.scope(rust), "source.rust");
    assert_eq!(s.by_name("Rust"), Some(rust));
    assert_eq!(s.by_scope("source.rust"), Some(rust));
    assert!(s.file_extensions(rust).iter().any(|e| e == "rs"));
    assert_eq!(s.for_path(Path::new("A.RS")), Some(rust));

    let mk = s
        .for_path(Path::new("/x/Makefile"))
        .expect("Makefile by name");
    assert!(s.name(mk).contains("Make"));

    let py = s
        .for_first_line("#!/usr/bin/env python3\n")
        .expect("python shebang");
    assert_eq!(s.name(py), "Python");
    assert!(s.for_first_line("<?xml version=\"1.0\"?>").is_some());
    assert_eq!(s.for_first_line("just some text"), None);

    assert_eq!(s.for_path(Path::new("file.unknownext")), None);
    assert_eq!(s.by_name("No Such Syntax"), None);
    assert_eq!(s.by_scope("not a scope!!"), None);

    let plain = s.plain_text();
    assert_eq!(s.name(plain), "Plain Text");
    assert!(s.ids().any(|i| i == rust));
}

const FOO: &str = "%YAML 1.2\n---\nname: Foo Lang\nfile_extensions: [foo]\nscope: source.foo\ncontexts:\n  main:\n    - match: '\\bbar\\b'\n      scope: keyword.control.foo\n";

#[test]
fn add_syntax_extends_registry() {
    let mut s = Syntaxes::with_defaults();
    let rust = s.by_name("Rust").unwrap();
    let id = s
        .add_sublime_syntax(FOO, "Packages/Foo/Foo.sublime-syntax")
        .unwrap();
    assert_eq!(s.name(id), "Foo Lang");
    assert_eq!(s.for_path(Path::new("a.foo")), Some(id));
    assert_eq!(s.by_scope("source.foo"), Some(id));
    // Existing ids stay valid.
    assert_eq!(s.name(rust), "Rust");

    // Adding while a highlighter shares the current set must also work.
    let scheme = ColorScheme::default_dark();
    let hl = Highlighter::new(&s, id, &scheme);
    let id2 = s
        .add_sublime_syntax(
            &FOO.replace("Foo Lang", "Baz").replace("[foo]", "[baz]"),
            "Baz.sublime-syntax",
        )
        .unwrap();
    assert_eq!(s.name(id2), "Baz");
    assert_eq!(s.name(id), "Foo Lang");
    assert_eq!(s.for_path(Path::new("a.foo")), Some(id));
    assert_eq!(s.for_path(Path::new("a.baz")), Some(id2));
    drop(hl);
}

#[test]
fn name_falls_back_to_path_hint_and_bad_yaml_errors() {
    let mut s = Syntaxes::empty();
    let yaml = "%YAML 1.2\n---\nfile_extensions: [qq]\nscope: source.qq\ncontexts:\n  main: []\n";
    let id = s
        .add_sublime_syntax(yaml, "Packages/QQ/Quux.sublime-syntax")
        .unwrap();
    assert_eq!(s.name(id), "Quux");
    assert!(
        s.add_sublime_syntax("{{{ not yaml", "x.sublime-syntax")
            .is_err()
    );
    // A failed add leaves the registry usable.
    assert_eq!(s.for_path(Path::new("a.qq")), Some(id));
}

#[test]
fn path_hidden_and_by_path() {
    let s = Syntaxes::with_defaults();
    let rust = s.by_name("Rust").unwrap();
    assert_eq!(s.path(rust), "Packages/Rust/Rust.sublime-syntax");
    assert!(!s.hidden(rust));
    assert_eq!(s.by_path("Packages/Rust/Rust.sublime-syntax"), Some(rust));
    assert_eq!(s.by_path("Rust.sublime-syntax"), Some(rust));
    assert_eq!(s.by_path("nope/Nope.sublime-syntax"), None);
    let plain = s.plain_text();
    assert_eq!(s.name(plain), "Plain Text");
    // The bundled plain text syntax has no path in the dump.
    assert!(s.path(plain).is_empty() || s.path(plain).ends_with(".sublime-syntax"));

    // Added syntaxes report their path hint and are found by it.
    let mut s2 = s.clone();
    let id = s2
        .add_sublime_syntax(FOO, "Packages/Foo Lang/Foo Lang.sublime-syntax")
        .unwrap();
    assert_eq!(s2.name(id), "Foo Lang");
    assert_eq!(s2.path(id), "Packages/Foo Lang/Foo Lang.sublime-syntax");
    assert_eq!(
        s2.by_path("Packages/Foo Lang/Foo Lang.sublime-syntax"),
        Some(id)
    );
    assert_eq!(s2.by_path("Foo Lang.sublime-syntax"), Some(id));
    assert!(!s2.hidden(id));
    // A clone that cannot extend in place still sees the extra.
    let shared = s2.clone();
    let mut s3 = shared.clone();
    let id2 = s3
        .add_sublime_syntax(FOO, "Packages/Other/Other.sublime-syntax")
        .unwrap();
    assert_eq!(s3.path(id2), "Packages/Other/Other.sublime-syntax");
    assert_eq!(s3.path(id), "Packages/Foo Lang/Foo Lang.sublime-syntax");
    assert_eq!(
        s2.by_path("Packages/Foo Lang/Foo Lang.sublime-syntax"),
        Some(id)
    );
}

#[test]
fn batch_add_skips_broken_definitions() {
    let mut s = Syntaxes::empty();
    let ok = "%YAML 1.2\n---\nname: Log Out\nscope: output.log\ncontexts:\n  main:\n    - match: x\n      scope: keyword.x\n";
    let errors = s.add_sublime_syntaxes(&[
        (
            ok.to_owned(),
            "Packages/P/Syntaxes/ServerLog.sublime-syntax".to_owned(),
        ),
        (
            "not: [valid".to_owned(),
            "Packages/P/Broken.sublime-syntax".to_owned(),
        ),
    ]);
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].0, "Packages/P/Broken.sublime-syntax");
    let id = s
        .by_path("Packages/P/Syntaxes/ServerLog.sublime-syntax")
        .expect("by path");
    assert_eq!(s.scope(id), "output.log");
    assert_eq!(s.by_scope("output.log"), Some(id));
}
