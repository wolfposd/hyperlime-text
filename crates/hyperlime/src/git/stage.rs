//! Staging: whole files (`git add`, `git reset`) and single changes
//! ("hunks") through a patch made here and applied to the index with `git
//! apply --cached`.
//!
//! # Decisions
//!
//! * A hunk is a run of changed lines of a line diff (the same diff as the
//!   gutter's marks), the one at a caret is the one whose gutter mark the
//!   caret's line carries (a removal: the line below it, or the last line).
//! * Stage Hunk diffs the index against the buffer (unsaved edits
//!   included) and stages the hunks at the carets. Unstage Hunk maps the
//!   carets' lines to the index through the same diff, then applies the
//!   chosen hunks of the index→`HEAD` diff to the index. Both patches are
//!   applied forwards, so Git's search for the hunk's place starts at the
//!   exact line.
//! * A file that is not in the index (untracked) is staged line by line:
//!   the carets' lines become the file's first index entry (`git
//!   hash-object` + `git update-index --cacheinfo`). A staged file that is
//!   not in `HEAD` is unstaged the same way; the entry is removed when no
//!   line is left.
//! * Patches carry up to three context lines, never more than the unchanged
//!   run next to the hunk (so a context line is the same on both sides), and
//!   hunks that would share context are joined. Lines without a final
//!   newline get Git's `\ No newline at end of file`.
//! * A CRLF file in the index is compared with the buffer's lines in CRLF.

use std::ops::Range;
use std::path::Path;
use std::process::{Command, Stdio};

/// Context lines around a hunk in a generated patch.
const CONTEXT: usize = 3;

/// A run of changed lines: lines `old` of the old text became lines `new`
/// of the new text (0-based, either may be empty).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hunk {
    /// The replaced lines of the old text.
    pub old: Range<usize>,
    /// The lines that replace them in the new text.
    pub new: Range<usize>,
}

/// The lines of `text`, each with its `\n` (the last may lack one).
pub fn split_lines(text: &str) -> Vec<&str> {
    text.split_inclusive('\n').collect()
}

/// The hunks of the line diff of `old` and `new`, in order.
pub fn hunks(old: &str, new: &str) -> Vec<Hunk> {
    hunks_of(&split_lines(old), &split_lines(new))
}

fn hunks_of(old: &[&str], new: &[&str]) -> Vec<Hunk> {
    use similar::{Algorithm, DiffTag, capture_diff_slices_deadline};
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    let ops = capture_diff_slices_deadline(Algorithm::Myers, old, new, Some(deadline));
    let mut out: Vec<Hunk> = Vec::new();
    for op in ops {
        if op.tag() == DiffTag::Equal {
            continue;
        }
        let (o, n) = (op.old_range(), op.new_range());
        match out.last_mut() {
            Some(h) if h.old.end == o.start && h.new.end == n.start => {
                h.old.end = o.end;
                h.new.end = n.end;
            }
            _ => out.push(Hunk { old: o, new: n }),
        }
    }
    out
}

/// The lines a hunk's gutter mark is on, given the side's `range` and its
/// line count: the changed lines, or for a removal the line below it (at
/// the end: the last line and the empty one after it).
fn touched(range: &Range<usize>, lines: usize) -> Range<usize> {
    if !range.is_empty() {
        return range.clone();
    }
    let at = range.start.min(lines.saturating_sub(1));
    at.min(range.start)..range.start + 1
}

fn overlaps(a: &Range<usize>, b: &Range<usize>) -> bool {
    a.start < b.end && b.start < a.end
}

/// The indices of the hunks of `hunks` on the lines `lines` (inclusive
/// ranges of 0-based lines) of the new side (`new_side`) or old side,
/// which has `count` lines.
pub fn hunks_at(
    hunks: &[Hunk],
    lines: &[(usize, usize)],
    new_side: bool,
    count: usize,
) -> Vec<usize> {
    hunks
        .iter()
        .enumerate()
        .filter(|(_, h)| {
            let r = touched(if new_side { &h.new } else { &h.old }, count);
            lines.iter().any(|&(a, b)| overlaps(&r, &(a..b + 1)))
        })
        .map(|(i, _)| i)
        .collect()
}

/// Maps the inclusive new-side line range `(a, b)` to old-side lines
/// through `hunks`: unchanged lines to themselves, changed lines to the
/// lines they replaced (a removal point to the lines around it).
pub fn map_to_old(hunks: &[Hunk], (a, b): (usize, usize)) -> (usize, usize) {
    let one = |l: usize| -> Range<usize> {
        let mut delta: isize = 0;
        for h in hunks {
            if h.new.contains(&l) {
                return if h.old.is_empty() {
                    h.old.start.saturating_sub(1)..h.old.start + 1
                } else {
                    h.old.clone()
                };
            }
            if h.new.start > l {
                break;
            }
            delta = h.old.end as isize - h.new.end as isize;
        }
        let o = (l as isize + delta).max(0) as usize;
        o..o + 1
    };
    let (ra, rb) = (one(a), one(b));
    (ra.start, rb.end.max(ra.start + 1) - 1)
}

/// Appends patch line `line` (with `prefix`), adding Git's marker when it
/// has no final newline.
fn patch_line(out: &mut String, prefix: char, line: &str) {
    out.push(prefix);
    out.push_str(line);
    if !line.ends_with('\n') {
        out.push_str("\n\\ No newline at end of file\n");
    }
}

/// A path for a patch header: `a/rel`, quoted the way Git quotes names
/// with unusual characters.
fn patch_name(prefix: &str, rel: &str) -> String {
    let name = format!("{prefix}{rel}");
    let plain = name
        .bytes()
        .all(|b| (0x21..0x7f).contains(&b) && b != b'"' && b != b'\\');
    if plain {
        return name;
    }
    let mut q = String::from("\"");
    for b in name.bytes() {
        match b {
            b'"' => q.push_str("\\\""),
            b'\\' => q.push_str("\\\\"),
            b'\t' => q.push_str("\\t"),
            b'\n' => q.push_str("\\n"),
            0x20..0x7f => q.push(b as char),
            _ => q.push_str(&format!("\\{b:03o}")),
        }
    }
    q.push('"');
    q
}

/// A unified diff of file `rel` (relative to the work tree, `/`
/// separators) that turns `old` into `old` with only the hunks `chosen`
/// (indices into `hunks`, the hunks of `old` → `new`) applied. Hunk
/// headers give the new side's place in that result, so `git apply`
/// finds each hunk at once. Empty if nothing is chosen.
pub fn hunk_patch(rel: &str, old: &str, new: &str, hunks: &[Hunk], chosen: &[usize]) -> String {
    let (o, n) = (split_lines(old), split_lines(new));
    let mut chosen: Vec<usize> = chosen
        .iter()
        .copied()
        .filter(|&i| i < hunks.len())
        .collect();
    chosen.sort_unstable();
    chosen.dedup();
    if chosen.is_empty() {
        return String::new();
    }
    // Groups of chosen hunks that share context: consecutive in `hunks`
    // with at most 2 * CONTEXT unchanged lines between them.
    let mut groups: Vec<Vec<usize>> = Vec::new();
    for &i in &chosen {
        match groups.last_mut() {
            Some(g)
                if g.last().is_some_and(|&p| p + 1 == i)
                    && hunks[i].old.start - hunks[i - 1].old.end <= 2 * CONTEXT =>
            {
                g.push(i)
            }
            _ => groups.push(vec![i]),
        }
    }
    let mut out = format!(
        "diff --git {} {}\n--- {}\n+++ {}\n",
        patch_name("a/", rel),
        patch_name("b/", rel),
        patch_name("a/", rel),
        patch_name("b/", rel)
    );
    // Lines added minus removed by the chosen hunks so far.
    let mut shift: isize = 0;
    for g in groups {
        let (first, last) = (&hunks[g[0]], &hunks[*g.last().unwrap_or(&g[0])]);
        // Unchanged lines before the first and after the last hunk.
        let prev_end = match g[0] {
            0 => 0,
            i => hunks[i - 1].old.end,
        };
        let next_start = hunks
            .get(g[g.len() - 1] + 1)
            .map_or(o.len(), |h| h.old.start);
        let before = (first.old.start - prev_end).min(CONTEXT);
        let after = (next_start - last.old.end).min(CONTEXT);
        let start = first.old.start - before;
        let end = last.old.end + after;
        let mut body = String::new();
        let mut at = start;
        let (mut old_len, mut new_len) = (0usize, 0usize);
        for &i in &g {
            let h = &hunks[i];
            for l in &o[at..h.old.start] {
                patch_line(&mut body, ' ', l);
            }
            old_len += h.old.start - at;
            new_len += h.old.start - at;
            for l in &o[h.old.clone()] {
                patch_line(&mut body, '-', l);
            }
            for l in &n[h.new.clone()] {
                patch_line(&mut body, '+', l);
            }
            old_len += h.old.len();
            new_len += h.new.len();
            at = h.old.end;
        }
        for l in &o[at..end] {
            patch_line(&mut body, ' ', l);
        }
        old_len += end - at;
        new_len += end - at;
        let new_start = (start as isize + shift).max(0) as usize;
        let pos = |s: usize, len: usize| if len == 0 { s } else { s + 1 };
        out.push_str(&format!(
            "@@ -{},{} +{},{} @@\n",
            pos(start, old_len),
            old_len,
            pos(new_start, new_len),
            new_len
        ));
        out.push_str(&body);
        shift += new_len as isize - old_len as isize;
    }
    out
}

/// Runs `git -C root args…` with `input` on standard input; Git's first
/// error line on failure. While another git command holds the index lock
/// (`index.lock exists`), tries again for up to a second.
fn run_input(
    git: &str,
    root: &Path,
    args: &[&str],
    input: Option<&[u8]>,
) -> Result<Vec<u8>, String> {
    let mut tries = 0;
    loop {
        match run_once(git, root, args, input) {
            Err(e) if e.contains("index.lock") && tries < 20 => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            r => return r,
        }
    }
}

fn run_once(
    git: &str,
    root: &Path,
    args: &[&str],
    input: Option<&[u8]>,
) -> Result<Vec<u8>, String> {
    use std::io::Write;
    let mut child = Command::new(git)
        .arg("-C")
        .arg(root)
        .args(args)
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("GIT_TERMINAL_PROMPT", "0")
        .spawn()
        .map_err(|e| format!("Git: cannot run `{git}` ({e}); see the git_binary setting"))?;
    if let (Some(data), Some(mut stdin)) = (input, child.stdin.take()) {
        // A failed write shows up as Git's own error below.
        let _ = stdin.write_all(data);
    }
    let out = child.wait_with_output().map_err(|e| format!("Git: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let line = err
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or("failed");
        return Err(format!("Git: {line}"));
    }
    Ok(out.stdout)
}

/// The text of blob `spec` (`:rel`, `HEAD:rel`), `None` if there is none.
fn blob(git: &str, root: &Path, spec: &str) -> Result<Option<String>, String> {
    match run_input(git, root, &["cat-file", "-e", spec], None) {
        Ok(_) => {}
        Err(_) => return Ok(None),
    }
    let out = run_input(git, root, &["cat-file", "blob", spec], None)?;
    String::from_utf8(out)
        .map(Some)
        .map_err(|_| "Git: the file is not UTF-8 text".to_owned())
}

/// The file's name for messages.
fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into(),
    )
}

/// `git add` of file `path` (as saved) in work tree `root`.
pub fn stage_file(git: &str, root: &Path, path: &Path) -> Result<String, String> {
    let rel = super::rel_path(root, path)?;
    run_input(git, root, &["add", "--", &rel], None)?;
    Ok(format!("Git: staged {}", file_name(path)))
}

/// Unstages file `path`: its index entry goes back to `HEAD`'s (or away,
/// before the first commit). The work tree is not touched.
pub fn unstage_file(git: &str, root: &Path, path: &Path) -> Result<String, String> {
    let rel = super::rel_path(root, path)?;
    run_input(git, root, &["reset", "-q", "--", &rel], None)?;
    Ok(format!("Git: unstaged {}", file_name(path)))
}

fn count(n: usize) -> String {
    if n == 1 {
        "1 change".to_owned()
    } else {
        format!("{n} changes")
    }
}

/// Applies `patch` to the index.
fn apply_cached(git: &str, root: &Path, patch: &str) -> Result<(), String> {
    run_input(
        git,
        root,
        &["apply", "--cached", "--whitespace=nowarn", "-"],
        Some(patch.as_bytes()),
    )
    .map(|_| ())
}

/// The sorted, deduplicated 0-based lines the inclusive ranges cover (of at
/// most `count` lines).
fn covered_lines(lines: &[(usize, usize)], count: usize) -> Vec<usize> {
    let mut out: Vec<usize> = Vec::new();
    if count == 0 {
        return out;
    }
    for &(a, b) in lines {
        for l in a..=b.min(count - 1) {
            out.push(l);
        }
    }
    out.sort_unstable();
    out.dedup();
    out
}

/// The mode the file has in the index (`100644`, `100755`, `120000`), or the
/// work tree's default for a new entry.
fn index_mode(git: &str, root: &Path, rel: &str, path: &Path) -> String {
    if let Ok(out) = run_input(git, root, &["ls-files", "-s", "--", rel], None)
        && let Some(first) = String::from_utf8_lossy(&out).split_whitespace().next()
        && first.len() == 6
        && first.bytes().all(|b| b.is_ascii_digit())
    {
        return first.to_owned();
    }
    #[cfg(not(unix))]
    let _ = path; // only Unix has an executable bit to carry over
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if std::fs::metadata(path)
            .map(|m| m.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
        {
            return "100755".to_owned();
        }
    }
    "100644".to_owned()
}

/// Puts `text` in the index for `rel` as a new blob, keeping the entry's mode.
fn write_index_blob(
    git: &str,
    root: &Path,
    rel: &str,
    path: &Path,
    text: &str,
) -> Result<(), String> {
    let sha = run_input(
        git,
        root,
        &["hash-object", "-w", "--stdin"],
        Some(text.as_bytes()),
    )?;
    let sha = String::from_utf8_lossy(&sha).trim().to_owned();
    let mode = index_mode(git, root, rel, path);
    run_input(
        git,
        root,
        &["update-index", "--add", "--cacheinfo", &mode, &sha, rel],
        None,
    )?;
    Ok(())
}

/// Takes `rel` out of the index (the work tree is not touched).
fn remove_from_index(git: &str, root: &Path, rel: &str) -> Result<(), String> {
    run_input(
        git,
        root,
        &["update-index", "--force-remove", "--", rel],
        None,
    )?;
    Ok(())
}

/// Stages `lines` (inclusive 0-based ranges) of the buffer `text` of a file
/// that is not in the index yet, as the file's first index entry.
fn stage_new_file_lines(
    git: &str,
    root: &Path,
    rel: &str,
    path: &Path,
    name: &str,
    text: &str,
    lines: &[(usize, usize)],
) -> Result<String, String> {
    let chosen = covered_lines(lines, split_lines(text).len());
    if chosen.is_empty() {
        return Err("Git: no lines at the caret".into());
    }
    let new_lines = split_lines(text);
    let target: String = chosen.iter().map(|&i| new_lines[i]).collect();
    write_index_blob(git, root, rel, path, &target)?;
    Ok(format!("Git: staged {} in {name}", count(chosen.len())))
}

/// Stages the changes of `text` (the buffer of file `path`) against the
/// index that lie on `lines` (inclusive 0-based line ranges: the carets).
pub fn stage_hunks(
    git: &str,
    root: &Path,
    path: &Path,
    text: &str,
    lines: &[(usize, usize)],
) -> Result<String, String> {
    let rel = super::rel_path(root, path)?;
    let name = file_name(path);
    let index = blob(git, root, &format!(":{rel}"))?;
    let text = match &index {
        Some(i) if i.contains("\r\n") => text.replace("\r\n", "\n").replace('\n', "\r\n"),
        _ => text.to_owned(),
    };
    let Some(index) = index else {
        return stage_new_file_lines(git, root, &rel, path, &name, &text, lines);
    };
    let hs = hunks(&index, &text);
    let count_new = split_lines(&text).len();
    let chosen = hunks_at(&hs, lines, true, count_new);
    if chosen.is_empty() {
        return Err("Git: no unstaged change at the caret".into());
    }
    apply_cached(git, root, &hunk_patch(&rel, &index, &text, &hs, &chosen))?;
    Ok(format!("Git: staged {} in {name}", count(chosen.len())))
}

/// Removes `at` (inclusive index line ranges) from the index entry of a file
/// that is not in `HEAD`; the entry goes away when no line is left.
fn unstage_new_file_lines(
    git: &str,
    root: &Path,
    rel: &str,
    path: &Path,
    name: &str,
    index: &str,
    at: &[(usize, usize)],
) -> Result<String, String> {
    let idx_lines = split_lines(index);
    let remove = covered_lines(at, idx_lines.len());
    if remove.is_empty() {
        return Err("Git: no staged change at the caret".into());
    }
    let target: String = idx_lines
        .iter()
        .enumerate()
        .filter(|(i, _)| !remove.contains(i))
        .map(|(_, l)| *l)
        .collect();
    if target.is_empty() {
        remove_from_index(git, root, rel)?;
    } else {
        write_index_blob(git, root, rel, path, &target)?;
    }
    Ok(format!("Git: unstaged {} in {name}", count(remove.len())))
}

/// Unstages the staged changes (index against `HEAD`) at `lines` of
/// `text` (the buffer of file `path`; its lines are mapped to the index's).
pub fn unstage_hunks(
    git: &str,
    root: &Path,
    path: &Path,
    text: &str,
    lines: &[(usize, usize)],
) -> Result<String, String> {
    let rel = super::rel_path(root, path)?;
    let name = file_name(path);
    let Some(index) = blob(git, root, &format!(":{rel}"))? else {
        return Err(format!("Git: {name} is not in the index"));
    };
    let to_index = hunks(&index.replace("\r\n", "\n"), &text.replace("\r\n", "\n"));
    let at: Vec<(usize, usize)> = lines.iter().map(|&r| map_to_old(&to_index, r)).collect();
    let Some(head) = blob(git, root, &format!("HEAD:{rel}"))? else {
        return unstage_new_file_lines(git, root, &rel, path, &name, &index, &at);
    };
    let hs = hunks(&index, &head);
    let chosen = hunks_at(&hs, &at, false, split_lines(&index).len());
    if chosen.is_empty() {
        return Err("Git: no staged change at the caret".into());
    }
    apply_cached(git, root, &hunk_patch(&rel, &index, &head, &hs, &chosen))?;
    Ok(format!("Git: unstaged {} in {name}", count(chosen.len())))
}
