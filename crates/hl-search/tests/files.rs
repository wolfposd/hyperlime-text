use hl_search::FindOptions;
use hl_search::files::*;
use hl_search::filter::{Special, WhereFilter};
use std::fs;
use std::path::Path;
use std::sync::atomic::Ordering;

fn write(root: &Path, rel: &str, content: impl AsRef<[u8]>) {
    let p = root.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, content).unwrap();
}

fn req(root: &Path, pat: &str) -> FilesRequest {
    FilesRequest::new(pat, FindOptions::default(), vec![root.to_path_buf()])
}

fn names(res: &[FileResult], root: &Path) -> Vec<String> {
    res.iter()
        .map(|r| {
            r.path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/")
        })
        .collect()
}

#[test]
fn where_parsing() {
    let f =
        WhereFilter::parse("*.rs, -*.min.js, -target/, <open files>, -<open folders>, src/gen/*.c");
    assert!(f.allows_file(Path::new("/p/a.rs"), Path::new("/p")));
    assert!(!f.allows_file(Path::new("/p/a.min.js"), Path::new("/p")));
    assert!(!f.allows_file(Path::new("/p/a.txt"), Path::new("/p")));
    assert!(!f.allows_file(Path::new("/p/target/x.rs"), Path::new("/p")));
    assert!(f.allows_file(Path::new("/p/src/gen/x.c"), Path::new("/p")));
    assert!(!f.allows_file(Path::new("/p/src/other/x.c"), Path::new("/p")));
    assert!(f.excludes_dir(Path::new("/p/target"), Path::new("/p")));
    assert!(!f.excludes_dir(Path::new("/p/src"), Path::new("/p")));
    assert_eq!(
        f.specials,
        vec![(Special::OpenFiles, false), (Special::OpenFolders, true)]
    );
    let only_exclude = WhereFilter::parse("-*.log");
    assert!(only_exclude.allows_file(Path::new("/x/a.rs"), Path::new("/x")));
    assert!(!only_exclude.allows_file(Path::new("/x/a.log"), Path::new("/x")));
    assert!(WhereFilter::parse("").is_empty());
    let abs = WhereFilter::parse("-/p/vendor");
    assert!(!abs.allows_file(Path::new("/p/vendor/a.rs"), Path::new("/p")));
    assert!(abs.allows_file(Path::new("/p/src/a.rs"), Path::new("/p")));
}

#[test]
fn finds_matches_with_columns() {
    let d = tempfile::tempdir().unwrap();
    write(d.path(), "a.txt", "one\nhéllo TARGET x\nthree\n");
    write(d.path(), "sub/b.txt", "nothing\n");
    let (res, sum) = search_files_collect(&req(d.path(), "target")).unwrap();
    assert_eq!(names(&res, d.path()), vec!["a.txt"]);
    let m = &res[0].matches[0];
    assert_eq!((m.line, m.col_start, m.col_end), (2, 6, 12));
    assert_eq!(m.line_text, "héllo TARGET x");
    assert_eq!(sum.files_searched, 2);
    assert_eq!(sum.matches, 1);
    assert_eq!(sum.files_with_matches, 1);
}

#[test]
fn crlf_and_regions() {
    let d = tempfile::tempdir().unwrap();
    write(d.path(), "a.txt", "x\r\ny foo\r\n");
    let (res, _) = search_files_collect(&req(d.path(), "foo")).unwrap();
    let m = &res[0].matches[0];
    assert_eq!(m.line, 2);
    assert_eq!(m.line_text, "y foo");
    assert_eq!((m.region.a, m.region.b), (4, 7));
}

#[test]
fn respects_gitignore_and_hidden() {
    let d = tempfile::tempdir().unwrap();
    write(d.path(), ".gitignore", "ignored/\n*.log\n");
    write(d.path(), "ignored/a.txt", "needle");
    write(d.path(), "x.log", "needle");
    write(d.path(), "keep.txt", "needle");
    write(d.path(), ".hidden.txt", "needle");
    let (res, _) = search_files_collect(&req(d.path(), "needle")).unwrap();
    assert_eq!(names(&res, d.path()), vec!["keep.txt"]);
    let mut r = req(d.path(), "needle");
    r.respect_gitignore = false;
    r.include_hidden = true;
    let (res, _) = search_files_collect(&r).unwrap();
    assert_eq!(
        names(&res, d.path()),
        [".hidden.txt", "ignored/a.txt", "keep.txt", "x.log"]
            .map(String::from)
            .to_vec()
    );
}

#[test]
fn skips_binary() {
    let d = tempfile::tempdir().unwrap();
    write(d.path(), "bin.dat", b"needle\0\0\0".as_slice());
    write(d.path(), "t.txt", "needle");
    let (res, sum) = search_files_collect(&req(d.path(), "needle")).unwrap();
    assert_eq!(names(&res, d.path()), vec!["t.txt"]);
    assert_eq!(sum.files_skipped_binary, 1);
    let mut r = req(d.path(), "needle");
    r.search_binary = true;
    let (res, _) = search_files_collect(&r).unwrap();
    assert_eq!(res.len(), 2);
}

#[test]
fn where_filter_in_walk() {
    let d = tempfile::tempdir().unwrap();
    write(d.path(), "a.rs", "needle");
    write(d.path(), "a.min.js", "needle");
    write(d.path(), "b.js", "needle");
    write(d.path(), "target/x.rs", "needle");
    let mut r = req(d.path(), "needle");
    r.filter = WhereFilter::parse("*.rs, *.js, -*.min.js, -target/");
    let (res, _) = search_files_collect(&r).unwrap();
    assert_eq!(names(&res, d.path()), vec!["a.rs", "b.js"]);
}

#[test]
fn where_relative_to_root() {
    // Root lives under a directory named `target`.
    let d = tempfile::tempdir().unwrap();
    let root = d.path().join("target/proj");
    write(&root, "a.rs", "needle");
    write(&root, "src/b.rs", "needle");
    write(&root, "target/c.rs", "needle");
    write(&root, "sub/target/d.rs", "needle");
    let mut r = req(&root, "needle");
    r.filter = WhereFilter::parse("-target/");
    let (res, _) = search_files_collect(&r).unwrap();
    assert_eq!(names(&res, &root), vec!["a.rs", "src/b.rs"]);

    // Absolute-path include still works.
    let abs = format!("{}/src/", root.display());
    r.filter = WhereFilter::parse(&abs);
    let (res, _) = search_files_collect(&r).unwrap();
    assert_eq!(names(&res, &root), vec!["src/b.rs"]);
    let abs = format!("-{}/sub", root.display());
    r.filter = WhereFilter::parse(&abs);
    let (res, _) = search_files_collect(&r).unwrap();
    assert_eq!(res.len(), 3);
}

#[test]
fn context_lines() {
    let d = tempfile::tempdir().unwrap();
    let text: String = (1..=12).map(|i| format!("line{i}\n")).collect();
    write(d.path(), "a.txt", &text);
    let mut r = req(d.path(), "line3|line5|line11");
    r.options.regex = true;
    r.before_context = 1;
    r.after_context = 2;
    let (res, sum) = search_files_collect(&r).unwrap();
    let m = &res[0].matches[0];
    assert_eq!(m.before.iter().map(|c| c.line).collect::<Vec<_>>(), vec![2]);
    assert_eq!(
        m.after.iter().map(|c| c.line).collect::<Vec<_>>(),
        vec![4, 5]
    );
    let last = &res[0].matches[2];
    assert_eq!(
        last.after.iter().map(|c| c.line).collect::<Vec<_>>(),
        vec![12]
    );
    assert_eq!(last.line, 11);

    let out = format_find_results(&r.pattern, &r.options, sum.files_searched, &res);
    let path = res[0].path.display();
    let expected = format!(
        "Searching 1 file for \"line3|line5|line11\" (regex)\n\n{path}:\n   2   line2\n   3:  line3\n   4   line4\n   5:  line5\n   6   line6\n   7   line7\n ..\n  10   line10\n  11:  line11\n  12   line12\n\n3 matches across 1 file\n"
    );
    assert_eq!(out, expected);
}

#[test]
fn format_plural_and_empty() {
    let o = FindOptions {
        case_sensitive: true,
        whole_word: true,
        ..Default::default()
    };
    assert_eq!(
        format_find_results("x", &o, 0, &[]),
        "Searching 0 files for \"x\" (case sensitive, whole word)\n\n0 matches across 0 files\n"
    );
}

#[test]
fn multiline_regex_in_files() {
    let d = tempfile::tempdir().unwrap();
    write(d.path(), "a.txt", "foo\nbar\nbaz\n");
    let mut r = req(d.path(), r"foo\nbar");
    r.options.regex = true;
    let (res, _) = search_files_collect(&r).unwrap();
    let m = &res[0].matches[0];
    assert_eq!((m.line, m.col_start, m.col_end), (1, 0, 3));
}

#[test]
fn cancellation() {
    let d = tempfile::tempdir().unwrap();
    for i in 0..50 {
        write(d.path(), &format!("f{i}.txt"), "needle");
    }
    let r = req(d.path(), "needle");
    r.cancel.store(true, Ordering::Relaxed);
    let (res, sum) = search_files_collect(&r).unwrap();
    assert!(res.is_empty());
    assert!(sum.cancelled);

    // Cancel from the sink after the first result.
    let r = req(d.path(), "needle");
    let cancel = r.cancel.clone();
    let count = std::sync::atomic::AtomicUsize::new(0);
    let mut r1 = r.clone();
    r1.threads = 1;
    let sum = search_files(&r1, &|_| {
        count.fetch_add(1, Ordering::Relaxed);
        cancel.store(true, Ordering::Relaxed);
    })
    .unwrap();
    assert_eq!(count.load(Ordering::Relaxed), 1);
    assert!(sum.cancelled);
}

#[test]
fn replace_in_files_edits() {
    let d = tempfile::tempdir().unwrap();
    write(d.path(), "a.txt", "foo bar foo");
    write(d.path(), "b.txt", "none");
    let mut r = req(d.path(), r"(f)oo");
    r.options.regex = true;
    let out = replace_in_files(&r, "$1-x").unwrap();
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].edits.len(), 2);
    assert_eq!(out[0].edits[0].text, "f-x");
    assert_eq!(
        (out[0].edits[1].region.a, out[0].edits[1].region.b),
        (8, 11)
    );
}

#[test]
fn invalid_pattern_errors() {
    let d = tempfile::tempdir().unwrap();
    let mut r = req(d.path(), "(");
    r.options.regex = true;
    assert!(search_files_collect(&r).is_err());
}

#[test]
fn single_file_root() {
    let d = tempfile::tempdir().unwrap();
    write(d.path(), "a.txt", "needle");
    let r = FilesRequest::new(
        "needle",
        FindOptions::default(),
        vec![d.path().join("a.txt")],
    );
    let (res, _) = search_files_collect(&r).unwrap();
    assert_eq!(res.len(), 1);
}
