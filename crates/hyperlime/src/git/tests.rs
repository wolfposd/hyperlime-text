//! Tests of the git module (they run the real `git`, skipped without it).

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use super::*;

fn have_git() -> bool {
    Command::new("git")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

fn git(root: &Path, args: &[&str]) {
    let ok = Command::new("git")
        .arg("-C")
        .arg(root)
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .unwrap()
        .status
        .success();
    assert!(ok, "git {args:?}");
}

/// A repository with a.txt and sub/b.txt committed and .gitignore.
fn repo() -> (tempfile::TempDir, PathBuf) {
    let t = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(t.path()).unwrap().join("r");
    std::fs::create_dir_all(root.join("sub")).unwrap();
    git(&root, &["init", "-q", "-b", "main"]);
    std::fs::write(root.join("a.txt"), "one\ntwo\nthree\n").unwrap();
    std::fs::write(root.join("sub/b.txt"), "b\n").unwrap();
    std::fs::write(root.join(".gitignore"), "build/\n*.log\n").unwrap();
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-q", "-m", "init"]);
    (t, root)
}

#[test]
fn status_branch_and_collapsed_directories() {
    if !have_git() {
        eprintln!("git not found; skipping");
        return;
    }
    let (_t, root) = repo();
    assert_eq!(find_repo(&root.join("sub/b.txt")), Some(root.clone()));
    assert_eq!(git_dir(&root), Some(root.join(".git")));
    std::fs::write(root.join("a.txt"), "one\nTWO\nthree\n").unwrap();
    std::fs::write(root.join("new.txt"), "n\n").unwrap();
    std::fs::create_dir_all(root.join("build/deep")).unwrap();
    std::fs::write(root.join("build/deep/out.o"), "x").unwrap();
    std::fs::write(root.join("x.log"), "x").unwrap();
    std::fs::create_dir_all(root.join("fresh")).unwrap();
    std::fs::write(root.join("fresh/f.txt"), "f").unwrap();
    std::fs::write(root.join("staged.txt"), "s").unwrap();
    git(&root, &["add", "staged.txt"]);
    std::fs::remove_file(root.join("sub/b.txt")).unwrap();
    let st = read_state("git", &root).expect("a repository");
    assert_eq!(st.branch.as_deref(), Some("main"));
    let s = |p: &str| st.status_of(&root.join(p));
    assert_eq!(s("a.txt"), Some(FileStatus::Modified));
    assert_eq!(s("new.txt"), Some(FileStatus::Untracked));
    assert_eq!(s("staged.txt"), Some(FileStatus::Added));
    assert_eq!(s("sub/b.txt"), Some(FileStatus::Deleted));
    assert_eq!(s("x.log"), Some(FileStatus::Ignored));
    // Collapsed folders give their state to everything below.
    assert_eq!(s("build/deep/out.o"), Some(FileStatus::Ignored));
    assert_eq!(s("fresh/f.txt"), Some(FileStatus::Untracked));
    assert_eq!(s(".gitignore"), None, "unchanged");
    assert!(st.folder_has_changes(&root.join("sub")));
    assert!(!st.folder_has_changes(&root.join("build")));
    // Not a repository / no git binary.
    let plain = tempfile::tempdir().unwrap();
    assert!(read_state("git", plain.path()).is_none());
    assert!(read_state("no-such-git-binary", &root).is_none());
}

#[test]
fn base_text_from_the_index_or_head() {
    if !have_git() {
        return;
    }
    let (_t, root) = repo();
    let a = root.join("a.txt");
    std::fs::write(&a, "staged\n").unwrap();
    git(&root, &["add", "a.txt"]);
    std::fs::write(&a, "working\n").unwrap();
    assert_eq!(
        base_text("git", &root, &a, DiffTarget::Index).as_deref(),
        Some("staged\n")
    );
    assert_eq!(
        base_text("git", &root, &a, DiffTarget::Head).as_deref(),
        Some("one\ntwo\nthree\n")
    );
    assert_eq!(
        base_text("git", &root, &root.join("nope.txt"), DiffTarget::Index),
        None
    );
    assert_eq!(DiffTarget::from_setting("HEAD"), DiffTarget::Head);
    assert_eq!(DiffTarget::from_setting("index"), DiffTarget::Index);
}

#[test]
fn detached_head_shows_the_short_commit() {
    let out = b"# branch.oid 0123456789abcdef\0# branch.head (detached)\0";
    let st = parse_status(out, Path::new("/r"));
    assert_eq!(st.branch.as_deref(), Some("0123456"));
    // Renames carry the original path as an extra field.
    let out = b"2 R. N... 100644 100644 100644 a b R100 new.txt\0old.txt\0? u.txt\0";
    let st = parse_status(out, Path::new("/r"));
    assert_eq!(
        st.files.get(Path::new("/r/new.txt")),
        Some(&FileStatus::Renamed)
    );
    assert_eq!(
        st.files.get(Path::new("/r/u.txt")),
        Some(&FileStatus::Untracked)
    );
    assert!(!st.files.contains_key(Path::new("/r/old.txt")));
}

#[test]
fn line_marks() {
    let d = Duration::from_secs(1);
    let base = "a\nb\nc\nd\n";
    assert!(diff_marks(base, base, d).is_empty());
    assert_eq!(
        diff_marks(base, "a\nB\nc\nd\n", d),
        vec![(1, DiffMark::Modified)]
    );
    assert_eq!(
        diff_marks(base, "a\nb\nnew\nnew2\nc\nd\n", d),
        vec![(2, DiffMark::Added), (3, DiffMark::Added)]
    );
    assert_eq!(
        diff_marks(base, "a\nd\n", d),
        vec![(1, DiffMark::DeletedAbove)]
    );
    assert_eq!(
        diff_marks(base, "a\nb\n", d),
        vec![(1, DiffMark::DeletedBelow)]
    );
}

#[test]
fn blame_porcelain_parses_and_formats_in_columns() {
    let c1 = "a".repeat(40);
    let zero = "0".repeat(40);
    let out = format!(
        "{c1} 1 1 2\nauthor Ada Lovelace\nauthor-mail <a@a>\nauthor-time 1700000000\n\
         author-tz +0100\nsummary first\nfilename f.txt\n\tone\n\
         {c1} 2 2\nauthor Ada Lovelace\nauthor-time 1700000000\nauthor-tz -1200\n\
         filename f.txt\n\ttwo words\n\
         {zero} 3 3 1\nauthor Not Committed Yet\nauthor-time 0\nauthor-tz +0000\n\
         filename f.txt\n\t\n"
    );
    let lines = parse_blame(&out);
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0].commit, c1);
    assert_eq!(lines[0].author, "Ada Lovelace");
    // 2023-11-14 22:13:20 UTC, in the author's zone.
    assert_eq!(lines[0].date, "2023-11-14");
    assert_eq!(lines[1].date, "2023-11-14");
    assert_eq!(lines[1].text, "two words");
    assert_eq!(lines[2].date, "1970-01-01");
    assert_eq!(lines[2].text, "");
    let text = format_blame(&lines);
    let rows: Vec<&str> = text.lines().collect();
    assert_eq!(rows[0], "aaaaaaaa  Ada Lovelace       2023-11-14  one");
    assert_eq!(rows[2], "00000000  Not Committed Yet  1970-01-01  ");
    // Fixed columns: the text starts at the same place on every line.
    let at = rows[0].find("one").unwrap();
    assert_eq!(rows[1].find("two").unwrap(), at);
    assert_eq!(blame_line_commit(rows[0]), Some("aaaaaaaa"));
    assert_eq!(blame_line_commit(rows[2]), None, "not committed");
    assert_eq!(blame_line_commit("diff --git"), None);
    assert_eq!(ymd(1_700_000_000 + 2 * 3600), "2023-11-15");
    assert_eq!(ymd(951_782_400), "2000-02-29");
    assert_eq!(ymd(-86_400), "1969-12-31");
    assert_eq!(tz_seconds("+0530"), 5 * 3600 + 30 * 60);
    assert_eq!(tz_seconds("-0800"), -8 * 3600);
}

#[test]
fn diff_blame_and_show_from_git() {
    if !have_git() {
        eprintln!("git not found; skipping");
        return;
    }
    let (_t, root) = repo();
    let a = root.join("a.txt");
    assert_eq!(
        diff_text("git", &root, Some(&a), DiffTarget::Index).unwrap(),
        "",
        "unchanged"
    );
    std::fs::write(&a, "one\nTWO\nthree\n").unwrap();
    std::fs::write(root.join("sub/b.txt"), "B\n").unwrap();
    let d = diff_text("git", &root, Some(&a), DiffTarget::Index).unwrap();
    assert!(d.contains("--- a/a.txt\n+++ b/a.txt\n"), "{d}");
    assert!(d.contains("-two\n+TWO\n"), "{d}");
    assert!(!d.contains("b.txt"), "only the file");
    // Staged: no diff against the index, still one against HEAD.
    git(&root, &["add", "a.txt"]);
    assert_eq!(
        diff_text("git", &root, Some(&a), DiffTarget::Index).unwrap(),
        ""
    );
    assert!(
        diff_text("git", &root, Some(&a), DiffTarget::Head)
            .unwrap()
            .contains("+TWO")
    );
    let all = diff_text("git", &root, None, DiffTarget::Head).unwrap();
    assert!(
        all.contains("a/a.txt") && all.contains("a/sub/b.txt"),
        "{all}"
    );

    let b = blame("git", &root, &a).unwrap();
    assert_eq!(b.len(), 3);
    assert_eq!(b[0].author, "t");
    assert_eq!(b[0].text, "one");
    assert!(b[0].date.len() == 10 && b[0].date.starts_with("20"));
    assert!(b[1].commit.bytes().all(|c| c == b'0'), "TWO is uncommitted");
    assert_eq!(b[1].text, "TWO");
    let view = format_blame(&b);
    let first = view.lines().next().unwrap();
    let commit = blame_line_commit(first).unwrap();
    assert!(b[0].commit.starts_with(commit));
    let shown = show_commit("git", &root, commit).unwrap();
    assert!(shown.contains("init") && shown.contains("+one"), "{shown}");

    // Errors are messages: a missing binary, a path outside, a bad commit.
    let e = diff_text("/no/such/git", &root, None, DiffTarget::Index).unwrap_err();
    assert!(e.starts_with("Git: cannot run"), "{e}");
    assert!(blame("git", &root, Path::new("/elsewhere/x")).is_err());
    assert!(show_commit("git", &root, "deadbeefdead").is_err());
}

// ---- staging ----------------------------------------------------------------

use super::stage::{Hunk, hunk_patch, map_to_old};

#[test]
fn hunks_touch_and_line_mapping() {
    let base = "a\nb\nc\nd\ne\n";
    let new = "a\nB\nc\ne\nf\n";
    let hs = hunks(base, new);
    assert_eq!(
        hs,
        [
            Hunk {
                old: 1..2,
                new: 1..2
            },
            Hunk {
                old: 3..4,
                new: 3..3
            },
            Hunk {
                old: 5..5,
                new: 4..5
            },
        ]
    );
    let n = split_lines(new).len();
    assert_eq!(hunks_at(&hs, &[(1, 1)], true, n), [0]);
    assert!(hunks_at(&hs, &[(0, 0)], true, n).is_empty());
    // A removal is on the line below it.
    assert_eq!(hunks_at(&hs, &[(3, 3)], true, n), [1]);
    assert!(hunks_at(&hs, &[(2, 2)], true, n).is_empty());
    assert_eq!(hunks_at(&hs, &[(4, 4)], true, n), [2]);
    assert_eq!(hunks_at(&hs, &[(0, 4)], true, n), [0, 1, 2]);
    // New lines to old ones.
    assert_eq!(map_to_old(&hs, (0, 0)), (0, 0));
    assert_eq!(map_to_old(&hs, (1, 1)), (1, 1));
    assert_eq!(map_to_old(&hs, (2, 2)), (2, 2));
    assert_eq!(
        map_to_old(&hs, (3, 3)),
        (4, 4),
        "e moved down by the removal"
    );
    assert_eq!(map_to_old(&hs, (4, 4)), (4, 5), "an addition: around it");
}

#[test]
fn hunk_patches_have_context_and_newline_markers() {
    let base = "1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n";
    let new = "1\nTWO\n3\n4\n5\n6\n7\n8\n9\n10\n11";
    let hs = hunks(base, new);
    assert_eq!(hs.len(), 2);
    assert_eq!(
        hunk_patch("d/a b.txt", base, new, &hs, &[0]),
        "diff --git \"a/d/a b.txt\" \"b/d/a b.txt\"\n\
         --- \"a/d/a b.txt\"\n+++ \"b/d/a b.txt\"\n\
         @@ -1,5 +1,5 @@\n 1\n-2\n+TWO\n 3\n 4\n 5\n"
    );
    assert_eq!(
        hunk_patch("a.txt", base, new, &hs, &[1]),
        "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n\
         @@ -8,3 +8,4 @@\n 8\n 9\n 10\n+11\n\\ No newline at end of file\n"
    );
    assert_eq!(hunk_patch("a.txt", base, new, &hs, &[]), "");
}

/// A repository with `base` committed as a.txt; returns its path.
fn repo_with(base: &str) -> (tempfile::TempDir, PathBuf, PathBuf) {
    let t = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(t.path()).unwrap().join("r");
    std::fs::create_dir_all(&root).unwrap();
    git(&root, &["init", "-q", "-b", "main"]);
    git(&root, &["config", "core.autocrlf", "false"]);
    let path = root.join("a.txt");
    std::fs::write(&path, base).unwrap();
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-q", "-m", "init"]);
    (t, root, path)
}

/// Commits `base` as a.txt, stages the changes of `new` on `lines` and
/// returns the index's a.txt.
fn staged(base: &str, new: &str, lines: &[(usize, usize)]) -> String {
    let (_t, root, path) = repo_with(base);
    let r = stage_hunks("git", &root, &path, new, lines);
    assert!(r.is_ok(), "{base:?} -> {new:?} at {lines:?}: {r:?}");
    base_text("git", &root, &path, DiffTarget::Index).unwrap()
}

#[test]
fn stage_hunks_at_file_edges_and_without_final_newline() {
    if !have_git() {
        eprintln!("git not found; skipping");
        return;
    }
    let cases: &[(&str, &str, (usize, usize))] = &[
        // Added at the start, removed at the start.
        ("a\nb\n", "x\na\nb\n", (0, 0)),
        ("a\nb\nc\n", "b\nc\n", (0, 0)),
        // Added at the end, removed at the end (caret on the last line or
        // the empty line after it).
        ("a\nb\n", "a\nb\nc\n", (2, 2)),
        ("a\nb\nc\n", "a\nb\n", (1, 1)),
        ("a\nb\nc\n", "a\nb\n", (2, 2)),
        // No final newline before, after or both.
        ("a\nb", "a\nb\nc", (2, 2)),
        ("a\nb", "a\nb\n", (1, 1)),
        ("a\nb\n", "a\nB", (1, 1)),
        ("a\nb", "a\nB", (1, 1)),
        ("a\nb", "x\na\nb", (0, 0)),
        // Everything removed; an empty file filled.
        ("a\nb\n", "", (0, 0)),
        ("", "a\n", (0, 0)),
    ];
    for (base, new, at) in cases {
        assert_eq!(&staged(base, new, &[*at]), new, "{base:?} -> {new:?}");
    }
}

#[test]
fn stage_and_unstage_single_hunks() {
    if !have_git() {
        eprintln!("git not found; skipping");
        return;
    }
    let base: String = (1..=20).map(|i| format!("{i}\n")).collect();
    // Changed 2, added after 10, removed 18; 4 and 6 changed close
    // together (their context overlaps).
    let new = base
        .replacen("2\n", "two\n", 1)
        .replacen("\n4\n", "\nfour\n", 1)
        .replacen("\n6\n", "\nsix\n", 1)
        .replacen("10\n", "10\nnew\n", 1)
        .replacen("18\n", "", 1);
    let lines: Vec<&str> = new.lines().collect();
    let at = |s: &str| lines.iter().position(|l| *l == s).unwrap();

    // Only the added line.
    let want = base.replacen("10\n", "10\nnew\n", 1);
    assert_eq!(staged(&base, &new, &[(at("new"), at("new"))]), want);
    // Only "six": close to "four", which stays unstaged.
    let want = base.replacen("\n6\n", "\nsix\n", 1);
    assert_eq!(staged(&base, &new, &[(at("six"), at("six"))]), want);
    // Two carets: "two" and the removal (the caret on 19, below it).
    let want = base.replacen("2\n", "two\n", 1).replacen("18\n", "", 1);
    assert_eq!(
        staged(&base, &new, &[(at("two"), at("two")), (at("19"), at("19"))]),
        want
    );
    // A selection over "four" and "six" (one patch hunk), and one over
    // everything.
    let want = base
        .replacen("\n4\n", "\nfour\n", 1)
        .replacen("\n6\n", "\nsix\n", 1);
    assert_eq!(staged(&base, &new, &[(at("four"), at("six"))]), want);
    assert_eq!(staged(&base, &new, &[(0, lines.len())]), new);

    // Unstage: stage everything, then unstage hunks at the buffer's lines.
    let (_t, root, path) = repo_with(&base);
    std::fs::write(&path, &new).unwrap();
    let r = stage_file("git", &root, &path);
    assert!(
        r.as_ref().is_ok_and(|m| m.contains("staged a.txt")),
        "{r:?}"
    );
    let index = || base_text("git", &root, &path, DiffTarget::Index).unwrap();
    assert_eq!(index(), new);
    // The buffer has one more unstaged line at the top: lines shift by one.
    let buffer = format!("top\n{new}");
    let r = unstage_hunks(
        "git",
        &root,
        &path,
        &buffer,
        &[(at("four") + 1, at("four") + 1)],
    );
    assert!(r.as_ref().is_ok_and(|m| m.contains("1 change")), "{r:?}");
    assert_eq!(index(), new.replacen("four\n", "4\n", 1));
    let r = unstage_hunks(
        "git",
        &root,
        &path,
        &buffer,
        &[(at("19") + 1, at("19") + 1)],
    );
    assert!(r.is_ok(), "{r:?}");
    assert_eq!(
        index(),
        new.replacen("four\n", "4\n", 1)
            .replacen("17\n", "17\n18\n", 1)
    );
    // Nothing staged on an unchanged line or the unstaged top line;
    // nothing unstaged on a line the buffer shares with the index.
    assert!(unstage_hunks("git", &root, &path, &buffer, &[(0, 0)]).is_err());
    assert!(unstage_hunks("git", &root, &path, &buffer, &[(1, 1)]).is_err());
    assert!(stage_hunks("git", &root, &path, &new, &[(0, 0)]).is_err());
    // Unstage the whole file.
    assert!(unstage_file("git", &root, &path).is_ok());
    assert_eq!(index(), base);
    // A new file (not in the index) stages the chosen lines, partially.
    let n = root.join("n.txt");
    std::fs::write(&n, "x\ny\nz\n").unwrap();
    let r = stage_hunks("git", &root, &n, "x\ny\nz\n", &[(0, 0), (2, 2)]);
    assert!(r.is_ok(), "{r:?}");
    assert_eq!(
        base_text("git", &root, &n, DiffTarget::Index).unwrap(),
        "x\nz\n"
    );
    // Unstaging one of those lines keeps the entry; the last one removes it
    // (the file is not in HEAD).
    let r = unstage_hunks("git", &root, &n, "x\ny\nz\n", &[(0, 0)]);
    assert!(r.is_ok(), "{r:?}");
    assert_eq!(
        base_text("git", &root, &n, DiffTarget::Index).unwrap(),
        "z\n"
    );
    let r = unstage_hunks("git", &root, &n, "x\ny\nz\n", &[(2, 2)]);
    assert!(r.is_ok(), "{r:?}");
    assert_eq!(base_text("git", &root, &n, DiffTarget::Index), None);
    // Whole-file staging and unstaging all staged lines of a new file.
    assert!(stage_file("git", &root, &n).is_ok());
    assert_eq!(
        base_text("git", &root, &n, DiffTarget::Index).unwrap(),
        "x\ny\nz\n"
    );
    let r = unstage_hunks("git", &root, &n, "x\ny\nz\n", &[(0, 2)]);
    assert!(r.is_ok(), "{r:?}");
    assert_eq!(base_text("git", &root, &n, DiffTarget::Index), None);
    assert!(unstage_file("git", &root, &n).is_ok());
    assert_eq!(base_text("git", &root, &n, DiffTarget::Index), None);
}

#[test]
fn stage_and_unstage_lines_of_a_new_file() {
    if !have_git() {
        eprintln!("git not found; skipping");
        return;
    }
    let (_t, root, _path) = repo_with("a\n");
    let n = root.join("n.txt");
    // Nothing staged yet: unstaging is an error, staging no lines too.
    assert!(unstage_hunks("git", &root, &n, "x\n", &[(0, 0)]).is_err());
    assert!(stage_hunks("git", &root, &n, "", &[(0, 0)]).is_err());
    // Stage the middle line of a new file only.
    std::fs::write(&n, "x\ny\nz\n").unwrap();
    let r = stage_hunks("git", &root, &n, "x\ny\nz\n", &[(1, 1)]);
    assert!(r.as_ref().is_ok_and(|m| m.contains("1 change")), "{r:?}");
    assert_eq!(
        base_text("git", &root, &n, DiffTarget::Index).unwrap(),
        "y\n"
    );
    // The mode of the new entry is 100644 (not executable).
    let out = Command::new("git")
        .arg("-C")
        .arg(&root)
        .args(["ls-files", "-s", "--", "n.txt"])
        .output()
        .unwrap();
    let out = String::from_utf8_lossy(&out.stdout);
    assert!(out.starts_with("100644 "), "{out:?}");
    // A selection over several lines stages them all.
    let r = stage_hunks("git", &root, &n, "x\ny\nz\n", &[(0, 2)]);
    assert!(r.is_ok(), "{r:?}");
    assert_eq!(
        base_text("git", &root, &n, DiffTarget::Index).unwrap(),
        "x\ny\nz\n"
    );
    // Unstage everything at once: the entry is removed (not in HEAD).
    let r = unstage_hunks("git", &root, &n, "x\ny\nz\n", &[(0, 2)]);
    assert!(r.is_ok(), "{r:?}");
    assert_eq!(base_text("git", &root, &n, DiffTarget::Index), None);
}

#[test]
fn stage_hunk_in_a_crlf_file() {
    if !have_git() {
        eprintln!("git not found; skipping");
        return;
    }
    // The index holds CRLF; the buffer has LF.
    let (_t, root, path) = repo_with("a\r\nb\r\nc\r\n");
    let r = stage_hunks("git", &root, &path, "a\nB\nc\n", &[(1, 1)]);
    assert!(r.is_ok(), "{r:?}");
    let out = Command::new("git")
        .arg("-C")
        .arg(&root)
        .args(["show", ":a.txt"])
        .output()
        .unwrap();
    assert_eq!(out.stdout, b"a\r\nB\r\nc\r\n");
}
