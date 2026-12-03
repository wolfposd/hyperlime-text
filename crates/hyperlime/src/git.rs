//! Git integration through the `git` command line: repository discovery,
//! file status for the sidebar, the branch for the status bar, and the base
//! text of a file for the gutter's line-diff marks ("mini diff").
//!
//! # Decisions
//!
//! * The `git` binary (setting `git_binary`, default `git` on `PATH`) is
//!   used rather than a Git library: no large dependency, and exactly the
//!   behaviour of the user's Git (config, attributes, worktrees). Without
//!   Git the features are simply off.
//! * Status comes from one `git status --porcelain=v2 --branch -z
//!   --untracked-files=normal --ignored=traditional`: the branch and every
//!   changed, untracked or ignored path. Untracked and ignored directories
//!   are reported collapsed (`dir/`), so a huge ignored build directory
//!   costs one entry; lookups below such a directory inherit its state.
//! * The diff base is the file in the index (`git show :path`, Sublime's
//!   default `git_diff_target: "index"`) or in `HEAD` (`"head"`). A file
//!   that is untracked or new has no base: all its lines are "added" only
//!   when it is in the index with no `HEAD` version (otherwise no marks).
//! * Line marks come from a line diff of the base and the current text
//!   ([`diff_marks`], the `similar` crate with a time limit so a huge file
//!   never blocks the frame).
//! * The diff and blame views show Git's own output: `git diff` against
//!   the same base (files as saved, not unsaved edits), `git blame
//!   --line-porcelain` laid out in columns ([`format_blame`]) and `git
//!   show`. They run on a thread of their own (`session/vcs.rs`).
//! * Staging (files and single changes) is in [`stage`]: `git add`, `git
//!   reset` and patches applied with `git apply --cached`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

/// The state of a path in the working tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FileStatus {
    /// Changed in the working tree or the index.
    Modified,
    /// New in the index.
    Added,
    /// Not tracked.
    Untracked,
    /// Deleted.
    Deleted,
    /// Renamed or copied.
    Renamed,
    /// A merge conflict.
    Conflict,
    /// Ignored.
    Ignored,
}

impl FileStatus {
    /// The sidebar attribute (`vcs_modified`, ..., `vcs_ignored`).
    pub fn attribute(self) -> &'static str {
        match self {
            FileStatus::Modified => "vcs_modified",
            FileStatus::Added => "vcs_added",
            FileStatus::Untracked => "vcs_untracked",
            FileStatus::Deleted => "vcs_deleted",
            FileStatus::Renamed => "vcs_renamed",
            FileStatus::Conflict => "vcs_conflict",
            FileStatus::Ignored => "vcs_ignored",
        }
    }
}

/// A repository's branch and changed paths.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RepoState {
    /// The work tree root.
    pub root: PathBuf,
    /// The branch, or `(detached)` / the short commit when detached.
    pub branch: Option<String>,
    /// Changed, untracked and ignored paths (absolute). Directory entries
    /// (collapsed untracked / ignored folders) end in `/` in Git's output
    /// and are stored without it in `dirs`.
    pub files: HashMap<PathBuf, FileStatus>,
    /// Collapsed directories: every path below shares the state.
    pub dirs: Vec<(PathBuf, FileStatus)>,
}

impl RepoState {
    /// The state of `path` (a file or folder): its own entry, a collapsed
    /// directory above it, or for a folder the most important state of the
    /// files below it (conflicts, then changes; ignored and untracked alone
    /// do not mark a folder unless the folder itself is collapsed).
    pub fn status_of(&self, path: &Path) -> Option<FileStatus> {
        if let Some(s) = self.files.get(path) {
            return Some(*s);
        }
        if let Some((_, s)) = self
            .dirs
            .iter()
            .filter(|(d, _)| path.starts_with(d))
            .max_by_key(|(d, _)| d.components().count())
        {
            return Some(*s);
        }
        None
    }

    /// True if a file below folder `dir` is changed (not just untracked or
    /// ignored): the folder gets a badge.
    pub fn folder_has_changes(&self, dir: &Path) -> bool {
        self.files.iter().any(|(p, s)| {
            p.starts_with(dir)
                && p != dir
                && !matches!(s, FileStatus::Ignored | FileStatus::Untracked)
        })
    }
}

/// The work tree root holding `path`: the nearest ancestor with a `.git`
/// entry (a folder, or a file for worktrees and submodules).
pub fn find_repo(path: &Path) -> Option<PathBuf> {
    path.ancestors()
        .find(|a| a.join(".git").exists())
        .map(Path::to_path_buf)
}

/// The `.git` directory of work tree `root` (follows a `gitdir:` file).
pub fn git_dir(root: &Path) -> Option<PathBuf> {
    let dot = root.join(".git");
    if dot.is_dir() {
        return Some(dot);
    }
    let text = std::fs::read_to_string(&dot).ok()?;
    let rel = text.strip_prefix("gitdir:")?.trim();
    let p = Path::new(rel);
    Some(if p.is_absolute() {
        p.to_path_buf()
    } else {
        root.join(p)
    })
}

fn run(git: &str, root: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let out = Command::new(git)
        .arg("-C")
        .arg(root)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        // Reading in the background must not take the index lock (`git
        // status` refreshes the index when it may), which would make the
        // user's own git commands and staging fail.
        .env("GIT_OPTIONAL_LOCKS", "0")
        .output()
        .ok()?;
    out.status.success().then_some(out.stdout)
}

/// Reads the branch and status of work tree `root`. `None` if Git is
/// missing or `root` is not a repository.
pub fn read_state(git: &str, root: &Path) -> Option<RepoState> {
    let out = run(
        git,
        root,
        &[
            "status",
            "--porcelain=v2",
            "--branch",
            "-z",
            "--untracked-files=normal",
            "--ignored=traditional",
        ],
    )?;
    Some(parse_status(&out, root))
}

/// Parses `git status --porcelain=v2 --branch -z` output (see
/// [`read_state`]).
pub fn parse_status(out: &[u8], root: &Path) -> RepoState {
    let mut st = RepoState {
        root: root.to_path_buf(),
        ..RepoState::default()
    };
    let mut oid = None;
    let mut fields = out
        .split(|b| *b == 0)
        .map(|f| String::from_utf8_lossy(f).into_owned());
    while let Some(rec) = fields.next() {
        if rec.is_empty() {
            continue;
        }
        if let Some(h) = rec.strip_prefix("# branch.head ") {
            st.branch = Some(h.to_owned());
        } else if let Some(o) = rec.strip_prefix("# branch.oid ") {
            oid = Some(o.to_owned());
        } else if let Some(rest) = rec.strip_prefix("1 ") {
            // 1 XY sub mH mI mW hH hI path
            let xy = &rest[..2];
            if let Some(path) = rest.splitn(8, ' ').nth(7) {
                put(&mut st, path, status_of_xy(xy));
            }
        } else if let Some(rest) = rec.strip_prefix("2 ") {
            // 2 XY sub mH mI mW hH hI Xscore path, then the original path.
            if let Some(path) = rest.splitn(9, ' ').nth(8) {
                put(&mut st, path, FileStatus::Renamed);
            }
            let _orig = fields.next();
        } else if let Some(rest) = rec.strip_prefix("u ") {
            if let Some(path) = rest.splitn(10, ' ').nth(9) {
                put(&mut st, path, FileStatus::Conflict);
            }
        } else if let Some(path) = rec.strip_prefix("? ") {
            put(&mut st, path, FileStatus::Untracked);
        } else if let Some(path) = rec.strip_prefix("! ") {
            put(&mut st, path, FileStatus::Ignored);
        }
    }
    if st.branch.as_deref() == Some("(detached)")
        && let Some(o) = oid.filter(|o| o.len() >= 7 && o != "(initial)")
    {
        st.branch = Some(o[..7].to_owned());
    }
    st
}

/// Records `path` (relative, `dir/` for a collapsed directory).
fn put(st: &mut RepoState, path: &str, s: FileStatus) {
    let root = st.root.clone();
    if let Some(d) = path.strip_suffix('/') {
        st.dirs.push((root.join(d), s));
    } else {
        st.files.insert(root.join(path), s);
    }
}

fn status_of_xy(xy: &str) -> FileStatus {
    let (x, y) = (xy.as_bytes()[0], xy.as_bytes()[1]);
    match (x, y) {
        (b'D', _) | (_, b'D') => FileStatus::Deleted,
        (b'A', _) => FileStatus::Added,
        (b'R', _) | (b'C', _) => FileStatus::Renamed,
        _ => FileStatus::Modified,
    }
}

/// What the gutter diff compares with (`git_diff_target`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffTarget {
    /// The staged version (Sublime's default).
    Index,
    /// The last commit.
    Head,
}

impl DiffTarget {
    /// From the setting's value (`"head"`, else the index).
    pub fn from_setting(s: &str) -> DiffTarget {
        if s.eq_ignore_ascii_case("head") {
            DiffTarget::Head
        } else {
            DiffTarget::Index
        }
    }
}

/// The base text of `path` (a file in work tree `root`) for the gutter
/// diff. `None` if it has none there (untracked, new, not in a repository)
/// or is not UTF-8.
pub fn base_text(git: &str, root: &Path, path: &Path, target: DiffTarget) -> Option<String> {
    let rel = path.strip_prefix(root).ok()?;
    let rel = rel.to_string_lossy().replace('\\', "/");
    let spec = match target {
        DiffTarget::Index => format!(":{rel}"),
        DiffTarget::Head => format!("HEAD:{rel}"),
    };
    let out = run(git, root, &["show", &spec])?;
    let text = String::from_utf8(out).ok()?;
    // Git hands out the blob with its own line endings; the buffer works
    // with \n.
    Some(text.replace("\r\n", "\n"))
}

pub use hl_render::DiffMark;

/// The line marks of `current` against `base`: `(0-based line, mark)`,
/// sorted by line. A diff that takes longer than `deadline` returns what
/// it found so far (similar's timeout).
pub fn diff_marks(base: &str, current: &str, deadline: Duration) -> Vec<(usize, DiffMark)> {
    use similar::{Algorithm, DiffOp, TextDiff};
    let diff = TextDiff::configure()
        .algorithm(Algorithm::Myers)
        .timeout(deadline)
        .diff_lines(base, current);
    let new_lines = current.lines().count().max(1);
    let mut out = Vec::new();
    for op in diff.ops() {
        match *op {
            DiffOp::Equal { .. } => {}
            DiffOp::Insert {
                new_index, new_len, ..
            } => out.extend((new_index..new_index + new_len).map(|l| (l, DiffMark::Added))),
            DiffOp::Replace {
                new_index, new_len, ..
            } => out.extend((new_index..new_index + new_len).map(|l| (l, DiffMark::Modified))),
            DiffOp::Delete { new_index, .. } => {
                if new_index >= new_lines {
                    out.push((new_lines - 1, DiffMark::DeletedBelow));
                } else {
                    out.push((new_index, DiffMark::DeletedAbove));
                }
            }
        }
    }
    // A line both changed and with a removal above keeps "changed".
    out.sort_by_key(|&(l, m)| {
        (
            l,
            matches!(m, DiffMark::DeletedAbove | DiffMark::DeletedBelow),
        )
    });
    out.dedup_by_key(|(l, _)| *l);
    out
}

// ---- diff and blame views ------------------------------------------------

/// Runs `git -C root args…` and returns its standard output, or a message
/// for the status bar: Git missing, or Git's own first error line.
fn run_text(git: &str, root: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new(git)
        .arg("-C")
        .arg(root)
        .args(args)
        .stdin(Stdio::null())
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .map_err(|e| format!("Git: cannot run `{git}` ({e}); see the git_binary setting"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let line = err
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or("failed");
        return Err(format!("Git: {line}"));
    }
    Ok(String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n"))
}

/// `path` relative to work tree `root`, with `/` separators.
fn rel_path(root: &Path, path: &Path) -> Result<String, String> {
    path.strip_prefix(root)
        .map(|r| r.to_string_lossy().replace('\\', "/"))
        .map_err(|_| format!("Git: {} is outside {}", path.display(), root.display()))
}

/// The unified diff (`git diff`) of the work tree against `target` (the
/// same base as the gutter marks): of file `path` only, or of the whole
/// work tree `root` without it. Files on disk are compared, not unsaved
/// edits. Empty when nothing changed.
pub fn diff_text(
    git: &str,
    root: &Path,
    path: Option<&Path>,
    target: DiffTarget,
) -> Result<String, String> {
    let rel = path.map(|p| rel_path(root, p)).transpose()?;
    let mut args = vec!["diff", "--no-color", "--no-ext-diff"];
    if target == DiffTarget::Head {
        args.push("HEAD");
    }
    if let Some(rel) = &rel {
        args.push("--");
        args.push(rel);
    }
    run_text(git, root, &args)
}

/// `git show <commit>`: the commit's message and patch.
pub fn show_commit(git: &str, root: &Path, commit: &str) -> Result<String, String> {
    run_text(
        git,
        root,
        &["show", "--no-color", "--no-ext-diff", commit, "--"],
    )
}

/// One line of `git blame` output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlameLine {
    /// The full commit id (all zeros: not committed yet).
    pub commit: String,
    /// The author's name.
    pub author: String,
    /// The author date as `YYYY-MM-DD` in the author's time zone.
    pub date: String,
    /// The line's text.
    pub text: String,
}

/// How many hex digits of a commit id the blame view shows.
pub const SHORT_HASH: usize = 8;

/// `git blame` of file `path` as saved on disk (unsaved edits are not
/// blamed), parsed.
pub fn blame(git: &str, root: &Path, path: &Path) -> Result<Vec<BlameLine>, String> {
    let rel = rel_path(root, path)?;
    let out = run_text(git, root, &["blame", "--line-porcelain", "--", &rel])?;
    Ok(parse_blame(&out))
}

/// Parses `git blame --line-porcelain` output: per line a header
/// `<commit> <orig line> <final line> [<group size>]`, `key value` lines
/// (`author`, `author-time`, `author-tz`, …) and the text after a tab.
pub fn parse_blame(out: &str) -> Vec<BlameLine> {
    let mut lines = Vec::new();
    let mut commit = String::new();
    let mut author = String::new();
    let mut time: Option<i64> = None;
    let mut tz = 0i64;
    for l in out.lines() {
        if let Some(text) = l.strip_prefix('\t') {
            lines.push(BlameLine {
                commit: std::mem::take(&mut commit),
                author: std::mem::take(&mut author),
                date: time.take().map(|t| ymd(t + tz)).unwrap_or_default(),
                text: text.to_owned(),
            });
            tz = 0;
        } else if commit.is_empty() {
            let id = l.split(' ').next().unwrap_or("");
            if id.len() >= 40 && id.bytes().all(|b| b.is_ascii_hexdigit()) {
                commit = id.to_owned();
            }
        } else if let Some(a) = l.strip_prefix("author ") {
            author = a.to_owned();
        } else if let Some(t) = l.strip_prefix("author-time ") {
            time = t.trim().parse().ok();
        } else if let Some(z) = l.strip_prefix("author-tz ") {
            tz = tz_seconds(z.trim());
        }
    }
    lines
}

/// `+hhmm` / `-hhmm` as seconds east of UTC (0 if malformed).
fn tz_seconds(z: &str) -> i64 {
    let (sign, digits) = match z.as_bytes().first() {
        Some(b'-') => (-1, &z[1..]),
        Some(b'+') => (1, &z[1..]),
        _ => (1, z),
    };
    match (digits.get(..2), digits.get(2..4)) {
        (Some(h), Some(m)) => match (h.parse::<i64>(), m.parse::<i64>()) {
            (Ok(h), Ok(m)) => sign * (h * 3600 + m * 60),
            _ => 0,
        },
        _ => 0,
    }
}

/// The calendar date (`YYYY-MM-DD`) of Unix time `secs` (proleptic
/// Gregorian; the usual days-to-civil arithmetic).
fn ymd(secs: i64) -> String {
    let z = secs.div_euclid(86_400) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

/// The longest author name the blame view shows (longer ones are cut).
const MAX_AUTHOR: usize = 24;

/// The blame view's text: per line the short commit, the author, the date
/// and the line, in fixed-width columns. Line *n* of the view is line *n*
/// of the file.
pub fn format_blame(lines: &[BlameLine]) -> String {
    let author_w = lines
        .iter()
        .map(|l| l.author.chars().count().min(MAX_AUTHOR))
        .max()
        .unwrap_or(0);
    let mut out = String::new();
    for l in lines {
        let hash: String = l.commit.chars().take(SHORT_HASH).collect();
        let author: String = l.author.chars().take(MAX_AUTHOR).collect();
        let pad = author_w - author.chars().count();
        out.push_str(&format!(
            "{hash:<SHORT_HASH$}  {author}{:pad$}  {:<10}  {}\n",
            "", l.date, l.text
        ));
    }
    out
}

/// The commit a blame view line names (its first column), or `None` for
/// a line that is not committed yet or is no blame line.
pub fn blame_line_commit(line: &str) -> Option<&str> {
    let id = line.split(' ').next()?;
    (id.len() >= 7 && id.bytes().all(|b| b.is_ascii_hexdigit()) && !id.bytes().all(|b| b == b'0'))
        .then_some(id)
}

mod stage;
pub use stage::{
    hunks, hunks_at, split_lines, stage_file, stage_hunks, unstage_file, unstage_hunks,
};

#[cfg(test)]
mod tests;

// ---- background worker ----------------------------------------------------

/// A request to the [`GitWorker`].
enum Req {
    /// Keep `root`'s status current.
    Watch(PathBuf),
    /// Keep the diff base of open file `path` (tab `doc`) current.
    Track { doc: u64, path: PathBuf },
    /// Tab `doc` closed.
    Forget(u64),
    /// Re-read everything now (a save, the window got focus).
    Refresh,
    /// The `git` binary and diff target.
    Config { git: String, target: DiffTarget },
}

/// What the worker found.
#[derive(Debug)]
pub enum Reply {
    /// A repository's status.
    State(RepoState),
    /// Tab `doc`'s diff base (`None`: no marks).
    Base {
        /// The tab.
        doc: u64,
        /// The file it was read for.
        path: PathBuf,
        /// The base text.
        text: Option<String>,
    },
}

/// How often the worker looks at `.git/index` and `.git/HEAD` for changes
/// made outside the editor (commits, staging, checkouts).
pub const POLL_EVERY: Duration = Duration::from_secs(2);

/// Runs Git off the UI thread for one window: status of the repositories
/// it watches and the diff bases of its open files, refreshed when the
/// repository's index or HEAD changes, on request and on [`POLL_EVERY`].
/// Results come back through [`GitWorker::poll`]; `wake` is called when
/// some are ready.
pub struct GitWorker {
    tx: std::sync::mpsc::Sender<Req>,
    rx: std::sync::mpsc::Receiver<Reply>,
}

impl std::fmt::Debug for GitWorker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitWorker").finish_non_exhaustive()
    }
}

impl GitWorker {
    /// Starts the worker thread.
    pub fn new(
        git: String,
        target: DiffTarget,
        wake: Option<std::sync::Arc<dyn Fn() + Send + Sync>>,
    ) -> GitWorker {
        let (tx, req_rx) = std::sync::mpsc::channel::<Req>();
        let (reply_tx, rx) = std::sync::mpsc::channel::<Reply>();
        let spawned = std::thread::Builder::new()
            .name("hl-git".into())
            .spawn(move || worker(git, target, req_rx, reply_tx, wake));
        if let Err(e) = spawned {
            crate::app_event::log(&format!("git thread: {e}"));
        }
        GitWorker { tx, rx }
    }

    /// Keeps the status of work tree `root` current.
    pub fn watch(&self, root: &Path) {
        let _ = self.tx.send(Req::Watch(root.to_path_buf()));
    }

    /// Keeps the diff base of `path` (open in tab `doc`) current.
    pub fn track(&self, doc: u64, path: &Path) {
        let _ = self.tx.send(Req::Track {
            doc,
            path: path.to_path_buf(),
        });
    }

    /// Stops tracking tab `doc`.
    pub fn forget(&self, doc: u64) {
        let _ = self.tx.send(Req::Forget(doc));
    }

    /// Re-reads every status and base now.
    pub fn refresh(&self) {
        let _ = self.tx.send(Req::Refresh);
    }

    /// Changes the `git` binary or diff target (re-reads everything).
    pub fn configure(&self, git: &str, target: DiffTarget) {
        let _ = self.tx.send(Req::Config {
            git: git.to_owned(),
            target,
        });
    }

    /// The replies that arrived. Never blocks.
    pub fn poll(&self) -> Vec<Reply> {
        self.rx.try_iter().collect()
    }
}

/// The modification stamps of a repository's index and HEAD.
fn repo_stamp(root: &Path) -> Option<(std::time::SystemTime, std::time::SystemTime)> {
    let dir = git_dir(root)?;
    let m = |f: &str| {
        std::fs::metadata(dir.join(f))
            .and_then(|m| m.modified())
            .ok()
    };
    Some((
        m("index").unwrap_or(std::time::UNIX_EPOCH),
        m("HEAD").unwrap_or(std::time::UNIX_EPOCH),
    ))
}

fn worker(
    mut git: String,
    mut target: DiffTarget,
    rx: std::sync::mpsc::Receiver<Req>,
    tx: std::sync::mpsc::Sender<Reply>,
    wake: Option<std::sync::Arc<dyn Fn() + Send + Sync>>,
) {
    use std::sync::mpsc::RecvTimeoutError;
    let mut roots: HashMap<PathBuf, Option<(std::time::SystemTime, std::time::SystemTime)>> =
        HashMap::new();
    let mut docs: HashMap<u64, PathBuf> = HashMap::new();
    let wake_up = || {
        if let Some(w) = &wake {
            w();
        }
    };
    let status = |git: &str, root: &Path| -> bool {
        match read_state(git, root) {
            Some(st) => tx.send(Reply::State(st)).is_ok(),
            None => true,
        }
    };
    let base = |git: &str, target: DiffTarget, doc: u64, path: &Path| -> bool {
        let text = find_repo(path).and_then(|r| base_text(git, &r, path, target));
        tx.send(Reply::Base {
            doc,
            path: path.to_path_buf(),
            text,
        })
        .is_ok()
    };
    loop {
        let req = match rx.recv_timeout(POLL_EVERY) {
            Ok(r) => Some(r),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        let mut changed_roots: Vec<PathBuf> = Vec::new();
        let mut bases: Vec<(u64, PathBuf)> = Vec::new();
        match req {
            Some(Req::Watch(root)) => {
                if !roots.contains_key(&root) {
                    roots.insert(root.clone(), repo_stamp(&root));
                    changed_roots.push(root);
                }
            }
            Some(Req::Track { doc, path }) => {
                docs.insert(doc, path.clone());
                bases.push((doc, path));
            }
            Some(Req::Forget(doc)) => {
                docs.remove(&doc);
            }
            Some(Req::Refresh) => {
                changed_roots.extend(roots.keys().cloned());
                bases.extend(docs.iter().map(|(d, p)| (*d, p.clone())));
            }
            Some(Req::Config { git: g, target: t }) => {
                git = g;
                target = t;
                changed_roots.extend(roots.keys().cloned());
                bases.extend(docs.iter().map(|(d, p)| (*d, p.clone())));
            }
            None => {
                // Commits, staging and checkouts done elsewhere.
                for (root, stamp) in roots.iter_mut() {
                    let now = repo_stamp(root);
                    if now != *stamp {
                        *stamp = now;
                        changed_roots.push(root.clone());
                        bases.extend(
                            docs.iter()
                                .filter(|(_, p)| p.starts_with(root.as_path()))
                                .map(|(d, p)| (*d, p.clone())),
                        );
                    }
                }
            }
        }
        if changed_roots.is_empty() && bases.is_empty() {
            continue;
        }
        changed_roots.sort();
        changed_roots.dedup();
        for r in &changed_roots {
            if !status(&git, r) {
                return;
            }
        }
        bases.sort();
        bases.dedup();
        for (doc, path) in &bases {
            if !base(&git, target, *doc, path) {
                return;
            }
        }
        wake_up();
    }
}
