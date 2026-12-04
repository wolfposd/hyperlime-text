//! Tests of the symbol index.

use std::path::{Path, PathBuf};
use std::time::Duration;

use super::*;

const WAIT: Duration = Duration::from_secs(120);

const LIB_RS: &str = "pub struct Point { x: i32 }\n\
                      \n\
                      pub fn origin() -> Point {\n\
                      \x20   make(0)\n\
                      }\n\
                      \n\
                      fn make(x: i32) -> Point { Point { x } }\n";

fn entry(name: &str, row: usize, col: usize) -> Entry {
    Entry {
        name: name.into(),
        row,
        col,
        kind: None,
    }
}

#[test]
fn lookup_tables_follow_files() {
    let mut d = IndexData::default();
    let a = PathBuf::from("/p/a.rs");
    let b = PathBuf::from("/p/b.rs");
    d.set_file(
        a.clone(),
        FileIndex {
            symbols: vec![entry("foo", 1, 3), entry("bar", 5, 0)],
            references: vec![entry("bar", 2, 4)],
            ..FileIndex::default()
        },
    );
    d.set_file(
        b.clone(),
        FileIndex {
            symbols: vec![entry("foo", 0, 0)],
            ..FileIndex::default()
        },
    );
    let paths = |v: Vec<Location>| v.into_iter().map(|l| (l.path, l.row)).collect::<Vec<_>>();
    assert_eq!(
        paths(d.lookup("foo", Which::Definitions)),
        vec![(a.clone(), 1), (b.clone(), 0)]
    );
    assert_eq!(
        paths(d.lookup("bar", Which::References)),
        vec![(a.clone(), 2)]
    );
    assert!(d.lookup("bar", Which::Definitions).len() == 1);
    // Replacing a file drops its old names.
    d.set_file(a.clone(), FileIndex::default());
    assert_eq!(
        paths(d.lookup("foo", Which::Definitions)),
        vec![(b.clone(), 0)]
    );
    assert!(d.lookup("bar", Which::References).is_empty());
    d.remove_file(&b);
    assert!(d.lookup("foo", Which::Definitions).is_empty());
    assert_eq!(d.file_count(), 1);
    assert!(d.defs.is_empty() && d.refs.is_empty());
}

#[test]
fn indexing_a_rust_file() {
    let t = tempfile::tempdir().unwrap();
    let p = t.path().join("lib.rs");
    std::fs::write(&p, LIB_RS).unwrap();
    let syn = Syntaxes::with_defaults();
    let fi = index_file(&syn, &p, 7, 42);
    assert_eq!((fi.mtime, fi.size, fi.syntax.as_str()), (7, 42, "Rust"));
    let defs: Vec<(&str, usize, usize, Option<&str>)> = fi
        .symbols
        .iter()
        .map(|e| (e.name.as_str(), e.row, e.col, e.kind.as_deref()))
        .collect();
    assert!(defs.contains(&("Point", 0, 11, Some("struct"))), "{defs:?}");
    assert!(
        defs.contains(&("origin", 2, 7, Some("function"))),
        "{defs:?}"
    );
    assert!(defs.contains(&("make", 6, 3, Some("function"))), "{defs:?}");
    // The call to make() is a reference; definitions are not.
    let refs: Vec<(&str, usize, usize)> = fi
        .references
        .iter()
        .map(|e| (e.name.as_str(), e.row, e.col))
        .collect();
    assert!(refs.contains(&("make", 3, 4)), "{refs:?}");
    assert!(!refs.iter().any(|r| r.0 == "origin"), "{refs:?}");

    // No syntax (or not text): an empty entry that still remembers the stamp.
    let other = t.path().join("notes.unknownext");
    std::fs::write(&other, "fn nope() {}\n").unwrap();
    let fi = index_file(&syn, &other, 1, 2);
    assert!(fi.symbols.is_empty() && fi.syntax.is_empty() && fi.size == 2);
}

#[test]
fn cache_file_names_are_stable_per_folder_set() {
    let dir = Path::new("/cache");
    let a = cache_file_for(dir, &[PathBuf::from("/x"), PathBuf::from("/y")]);
    let b = cache_file_for(dir, &[PathBuf::from("/y"), PathBuf::from("/x")]);
    let c = cache_file_for(dir, &[PathBuf::from("/x")]);
    assert_eq!(a, b, "order does not matter");
    assert_ne!(a, c);
    assert!(a.starts_with("/cache/Symbol Index"));
    assert_eq!(a.extension().unwrap(), "json");
}

fn project(files: &[(&str, &str)]) -> (tempfile::TempDir, PathBuf) {
    let t = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(t.path()).unwrap().join("proj");
    for (name, text) in files {
        let p = root.join(name);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }
    (t, root)
}

fn config(root: &Path, cache: Option<PathBuf>) -> Config {
    Config {
        roots: vec![root.to_path_buf()],
        filters: vec![FileFilter::default()],
        cache_file: cache,
    }
}

fn names(v: &[Location]) -> Vec<(String, usize)> {
    v.iter()
        .map(|l| {
            (
                l.path.file_name().unwrap().to_string_lossy().into_owned(),
                l.row,
            )
        })
        .collect()
}

#[test]
fn the_worker_indexes_updates_and_forgets_files() {
    let (_t, root) = project(&[
        ("src/lib.rs", LIB_RS),
        ("src/other.rs", "fn origin() {}\n"),
        ("debug.log", "fn origin() {}\n"),
        ("target/skip.rs", "fn origin() {}\n"),
    ]);
    std::fs::write(root.join(".gitignore"), "target/\n").unwrap();
    let mut filter = FileFilter::default();
    filter.binary.push("*.log".into());
    let mut ix = SymbolIndex::new(Syntaxes::with_defaults(), None);
    ix.configure(Config {
        filters: vec![filter],
        ..config(&root, None)
    });
    assert!(ix.wait_idle(WAIT));
    // .gitignore and index_exclude_patterns are honoured.
    assert_eq!(
        names(&ix.lookup("origin", Which::Definitions)),
        vec![("lib.rs".into(), 2), ("other.rs".into(), 0)]
    );
    assert_eq!(
        names(&ix.lookup("make", Which::References)),
        vec![("lib.rs".into(), 3)]
    );
    assert_eq!(
        ix.file_count(),
        2,
        "lib.rs and other.rs (hidden files are skipped)"
    );

    // A save re-indexes the file.
    let other = root.join("src/other.rs");
    std::fs::write(&other, "\n\nfn renamed() {}\n").unwrap();
    ix.saved(&other);
    assert!(ix.wait_idle(WAIT));
    assert_eq!(
        names(&ix.lookup("origin", Which::Definitions)),
        vec![("lib.rs".into(), 2)]
    );
    assert_eq!(
        names(&ix.lookup("renamed", Which::Definitions)),
        vec![("other.rs".into(), 2)]
    );
    // A deleted file is dropped by the next scan (here: a rebuild).
    std::fs::remove_file(&other).unwrap();
    ix.rebuild();
    assert!(ix.wait_idle(WAIT));
    assert!(ix.lookup("renamed", Which::Definitions).is_empty());
    assert_eq!(ix.all_symbols().len(), 3, "{:?}", ix.all_symbols());
    // Configuring the same thing again does nothing.
    let before = ix.sent;
    ix.configure(Config {
        filters: vec![{
            let mut f = FileFilter::default();
            f.binary.push("*.log".into());
            f
        }],
        ..config(&root, None)
    });
    assert_eq!(ix.sent, before);
}

#[test]
fn the_cache_survives_a_restart_and_is_reused() {
    let (t, root) = project(&[("lib.rs", LIB_RS)]);
    let cache = cache_file_for(&t.path().join("Cache"), std::slice::from_ref(&root));
    {
        let mut ix = SymbolIndex::new(Syntaxes::with_defaults(), None);
        ix.configure(config(&root, Some(cache.clone())));
        assert!(ix.wait_idle(WAIT));
        assert!(!ix.lookup("origin", Which::Definitions).is_empty());
    }
    assert!(cache.is_file(), "written when idle");
    // Prove the next start reuses the cached entry instead of re-reading
    // the (unchanged) file: give it a name the file does not contain.
    let mut c: CacheFile = serde_json::from_slice(&std::fs::read(&cache).unwrap()).unwrap();
    assert_eq!(c.files.len(), 1);
    c.files[0].1.symbols.push(entry("only_in_cache", 9, 9));
    std::fs::write(&cache, serde_json::to_vec(&c).unwrap()).unwrap();
    let mut ix = SymbolIndex::new(Syntaxes::with_defaults(), None);
    ix.configure(config(&root, Some(cache.clone())));
    assert!(ix.wait_idle(WAIT));
    assert_eq!(ix.lookup("only_in_cache", Which::Definitions).len(), 1);
    // A changed file is re-read despite the cache.
    std::fs::write(root.join("lib.rs"), "fn fresh() {}\n").unwrap();
    ix.saved(&root.join("lib.rs"));
    assert!(ix.wait_idle(WAIT));
    assert!(ix.lookup("only_in_cache", Which::Definitions).is_empty());
    assert_eq!(ix.lookup("fresh", Which::Definitions).len(), 1);
    // Without index_cache nothing is written.
    let (t2, root2) = project(&[("a.rs", "fn a() {}\n")]);
    let cache2 = cache_file_for(&t2.path().join("Cache"), std::slice::from_ref(&root2));
    let mut ix = SymbolIndex::new(Syntaxes::with_defaults(), None);
    ix.configure(config(&root2, None));
    assert!(ix.wait_idle(WAIT));
    drop(ix);
    std::thread::sleep(Duration::from_millis(50));
    assert!(!cache2.exists());
}

#[test]
fn indexing_reports_progress_and_wakes_the_window() {
    let files: Vec<(String, String)> = (0..200)
        .map(|i| (format!("f{i}.rs"), format!("fn f{i}() {{}}\n")))
        .collect();
    let refs: Vec<(&str, &str)> = files
        .iter()
        .map(|(a, b)| (a.as_str(), b.as_str()))
        .collect();
    let (_t, root) = project(&refs);
    let wakes = Arc::new(AtomicU64::new(0));
    let w = wakes.clone();
    let mut ix = SymbolIndex::new(
        Syntaxes::with_defaults(),
        Some(Arc::new(move || {
            w.fetch_add(1, Ordering::SeqCst);
        })),
    );
    ix.configure(config(&root, None));
    assert!(ix.wait_idle(WAIT));
    assert_eq!(ix.file_count(), 200);
    // Woken when indexing started and when it ended (and maybe between).
    assert!(wakes.load(Ordering::SeqCst) >= 2);
    assert_eq!(ix.progress(), None, "nothing left to index");
    // A rescan that finds nothing changed reports nothing.
    let before = wakes.load(Ordering::SeqCst);
    ix.rebuild();
    assert!(ix.wait_idle(WAIT));
    let after_rebuild = wakes.load(Ordering::SeqCst);
    assert!(after_rebuild > before, "a rebuild re-indexes everything");
    let mut cfg = config(&root, None);
    cfg.filters[0].files.push("never-matches-*".into());
    ix.configure(cfg);
    assert!(ix.wait_idle(WAIT));
    assert_eq!(
        wakes.load(Ordering::SeqCst),
        after_rebuild,
        "unchanged files: no progress"
    );
}

/// Polls `cond` for up to 20 s (file events arrive asynchronously).
fn eventually(mut cond: impl FnMut() -> bool) -> bool {
    let end = std::time::Instant::now() + Duration::from_secs(20);
    while std::time::Instant::now() < end {
        if cond() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

#[test]
fn changes_made_outside_the_editor_are_picked_up_by_watching() {
    let (_t, root) = project(&[("src/lib.rs", LIB_RS), (".gitignore", "target/\n")]);
    let mut ix = SymbolIndex::new(Syntaxes::with_defaults(), None);
    ix.configure(config(&root, None));
    assert!(ix.wait_idle(WAIT));
    let defs = |ix: &SymbolIndex, n: &str| ix.lookup(n, Which::Definitions).len();
    assert_eq!(defs(&ix, "origin"), 1);
    // An edit by another program (no save in the editor).
    std::fs::write(root.join("src/lib.rs"), "fn edited_outside() {}\n").unwrap();
    assert!(
        eventually(|| defs(&ix, "edited_outside") == 1),
        "edit picked up"
    );
    assert_eq!(defs(&ix, "origin"), 0);
    // A new file in a scanned folder.
    std::fs::write(root.join("src/new.rs"), "fn brand_new() {}\n").unwrap();
    assert!(
        eventually(|| defs(&ix, "brand_new") == 1),
        "new file picked up"
    );
    // A new folder with a file (a rescan).
    std::fs::create_dir_all(root.join("more/deep")).unwrap();
    std::fs::write(root.join("more/deep/x.rs"), "fn deep_one() {}\n").unwrap();
    assert!(
        eventually(|| defs(&ix, "deep_one") == 1),
        "new folder picked up"
    );
    // Ignored places stay out.
    std::fs::create_dir_all(root.join("target")).unwrap();
    std::fs::write(root.join("target/gen.rs"), "fn generated() {}\n").unwrap();
    std::fs::write(root.join("src/.hidden.rs"), "fn hidden_one() {}\n").unwrap();
    // A deleted file and a deleted folder are forgotten.
    std::fs::remove_file(root.join("src/new.rs")).unwrap();
    std::fs::remove_dir_all(root.join("more")).unwrap();
    assert!(eventually(
        || defs(&ix, "brand_new") == 0 && defs(&ix, "deep_one") == 0
    ));
    // (By now the ignored files' events were handled too.)
    std::thread::sleep(CHANGE_DEBOUNCE * 3);
    assert_eq!(defs(&ix, "generated"), 0);
    assert_eq!(defs(&ix, "hidden_one"), 0);
}

#[test]
fn single_paths_follow_the_scan_filter() {
    let (_t, root) = project(&[(".gitignore", "target/\n*.tmp\n"), ("a.rs", "")]);
    let f = FileFilter::default();
    assert!(f.lists(&root, &root.join("a.rs")));
    assert!(f.lists(&root, &root.join("src/deep/b.rs")));
    assert!(
        !f.lists(&root, &root.join("target/x.rs")),
        "gitignored folder"
    );
    assert!(!f.lists(&root, &root.join("c.tmp")), "gitignored file");
    assert!(
        !f.lists(&root, &root.join(".git/HEAD")),
        "hidden / excluded folder"
    );
    assert!(!f.lists(&root, &root.join("src/.env")), "hidden file");
    assert!(!f.lists(&root, &root.join("logo.png")), "binary pattern");
    assert!(!f.lists(&root, Path::new("/elsewhere/a.rs")));
}

#[cfg(unix)]
#[test]
fn a_cache_inside_the_watched_folder_does_not_feed_itself() {
    // The data folder opened as a project: the cache is written into a
    // watched folder. Its own writes must not be indexed and must not
    // trigger new writes (that loop kept a CPU core 20-30% busy at idle).
    let (t, root) = project(&[("src/lib.rs", LIB_RS)]);
    // Reached through a symlink, as `/tmp/...` is on macOS (`/tmp` ->
    // `/private/tmp`): the watcher reports the real path.
    let alias = t.path().join("alias");
    std::os::unix::fs::symlink(&root, &alias).unwrap();
    let cache = cache_file_for(&alias.join("Cache"), std::slice::from_ref(&root));
    let mut ix = SymbolIndex::new(Syntaxes::with_defaults(), None);
    ix.configure(config(&root, Some(cache.clone())));
    assert!(ix.wait_idle(WAIT));
    assert!(eventually(|| cache.exists()), "cache written");
    // Let the watcher's events for that write arrive and be handled.
    std::thread::sleep(CHANGE_DEBOUNCE * 5);
    let stamp = || std::fs::metadata(&cache).unwrap().modified().unwrap();
    let before = stamp();
    std::thread::sleep(CHANGE_DEBOUNCE * 10);
    assert_eq!(stamp(), before, "the cache is not rewritten at idle");
    assert_eq!(ix.file_count(), 1, "only src/lib.rs, not the cache");
    // Real edits next to it still count.
    std::fs::write(root.join("src/lib.rs"), "fn still_seen() {}\n").unwrap();
    assert!(eventually(|| ix
        .lookup("still_seen", Which::Definitions)
        .len()
        == 1));
}
