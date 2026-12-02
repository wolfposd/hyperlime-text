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
