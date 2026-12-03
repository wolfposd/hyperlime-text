//! The window's git integration (see [`crate::git`]): keeps a
//! [`GitWorker`] watching the repositories of the open folders and files
//! and the diff bases of the open files, applies its results (repository
//! states for the sidebar and status bar, bases for the gutter marks), and
//! answers the shell's questions about them. It also carries out the git
//! commands ([`GIT_COMMANDS`](crate::commands::GIT_COMMANDS)): diff,
//! blame and commit views in read-only scratch tabs, staging and
//! unstaging files and the changes at the carets, reverting those changes
//! in the buffer.
//!
//! Settings: `show_git_status` (sidebar badges and the branch, default
//! on), `mini_diff` (gutter marks, default on), `git_diff_target`
//! (`"index"` or `"head"`) and Hyperlime's `git_binary`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::Session;
use crate::git::{self, DiffTarget, GitWorker, Reply, RepoState};
use crate::window::DocId;

/// The window's git state.
#[derive(Debug, Default)]
pub(super) struct Vcs {
    worker: Option<GitWorker>,
    /// `(git binary, diff target)` the worker was configured with.
    config: Option<(String, DiffTarget)>,
    /// Repository states by work tree root.
    repos: HashMap<PathBuf, RepoState>,
    /// Watched work tree roots.
    watched: HashSet<PathBuf>,
    /// Tracked tabs and the file each was tracked for.
    docs: HashMap<DocId, PathBuf>,
    /// Bumped when a repository state changed (the shell refreshes the
    /// sidebar).
    version: u64,
    /// `show_git_status`, as of the last sync.
    show_status: bool,
    /// Views being made and staging being done off the UI thread.
    jobs: Vec<std::sync::mpsc::Receiver<Result<GitDone, String>>>,
    /// Open blame views and the work tree each blames in.
    blame_views: HashMap<DocId, PathBuf>,
    /// `(what was probed, file in a repository, any in one)`: the last
    /// probe for the git commands' visibility.
    probe: Option<(ProbeKey, bool, bool)>,
}

/// The active file and the folders, as probed for repositories.
type ProbeKey = (Option<PathBuf>, Vec<PathBuf>);

/// A finished git job.
#[derive(Debug)]
enum GitDone {
    /// A view to open.
    View(GitView),
    /// The index changed (staging): the message for the status bar.
    Index(String),
}

/// A finished git view, ready to open as a read-only scratch tab.
#[derive(Debug)]
struct GitView {
    /// The tab name (`a.rs (diff)`).
    name: String,
    /// Its text; empty: nothing to show, `empty` goes to the status bar.
    text: String,
    /// The message for an empty result.
    empty: String,
    /// Coloured with the `Diff` syntax.
    diff: bool,
    /// A blame view of a file in this work tree.
    blame_root: Option<PathBuf>,
}

impl Session {
    fn git_settings(&self) -> (bool, bool, String, DiffTarget) {
        let vs = self.store.view_settings(None);
        let status = vs.get_bool("show_git_status", true);
        let diff = !matches!(vs.get("mini_diff"), Some(Value::Bool(false)));
        let git = vs.get_str("git_binary", "git");
        let git = if git.is_empty() {
            "git".to_owned()
        } else {
            git
        };
        let target = DiffTarget::from_setting(&vs.get_str("git_diff_target", "index"));
        (status, diff, git, target)
    }

    /// Brings the git worker up to date with the folders, the open files
    /// and the settings. Cheap when nothing changed.
    pub fn sync_vcs(&mut self) {
        self.sync_git_flags();
        let (status, diff, git_bin, target) = self.git_settings();
        if status != self.vcs.show_status {
            self.vcs.show_status = status;
            self.vcs.version += 1;
        }
        if !status && !diff {
            if self.vcs.worker.is_some() {
                let version = self.vcs.version + 1;
                // The views (commands, not settings) stay.
                let old = std::mem::take(&mut self.vcs);
                self.vcs = super::vcs::Vcs {
                    version,
                    jobs: old.jobs,
                    blame_views: old.blame_views,
                    probe: old.probe,
                    ..super::vcs::Vcs::default()
                };
                for id in self.window.all_docs() {
                    if let Some(d) = self.doc_mut(id) {
                        d.set_diff_base(None);
                    }
                }
            }
            return;
        }
        // The repositories to watch: the folders' and the open files'.
        let mut wanted_docs: Vec<(DocId, PathBuf)> = Vec::new();
        for id in self.window.all_docs() {
            if let Some(p) = self
                .doc_ref(id)
                .and_then(|d| d.path().map(Path::to_path_buf))
            {
                wanted_docs.push((id, p));
            }
        }
        let changed_docs = wanted_docs.len() != self.vcs.docs.len()
            || wanted_docs
                .iter()
                .any(|(id, p)| self.vcs.docs.get(id) != Some(p));
        let folders = self.window.folders.clone();
        let new_folder = folders.iter().any(|f| {
            !self
                .vcs
                .watched
                .iter()
                .any(|r| f.starts_with(r) || r.starts_with(f))
        });
        let config = (git_bin.clone(), target);
        let config_changed = self.vcs.config.as_ref() != Some(&config);
        if !changed_docs && !new_folder && !config_changed {
            return;
        }
        let worker = self
            .vcs
            .worker
            .get_or_insert_with(|| GitWorker::new(git_bin.clone(), target, self.wake.clone()));
        if config_changed {
            if self.vcs.config.is_some() {
                worker.configure(&git_bin, target);
            }
            self.vcs.config = Some(config);
        }
        let mut roots: Vec<PathBuf> = folders.iter().filter_map(|f| git::find_repo(f)).collect();
        // Open files: track new ones, forget closed ones.
        let gone: Vec<DocId> = self
            .vcs
            .docs
            .keys()
            .filter(|id| !wanted_docs.iter().any(|(w, _)| w == *id))
            .copied()
            .collect();
        for id in gone {
            self.vcs.docs.remove(&id);
            worker.forget(id);
        }
        for (id, p) in wanted_docs {
            if self.vcs.docs.get(&id) == Some(&p) {
                continue;
            }
            self.vcs.docs.insert(id, p.clone());
            if let Some(root) = git::find_repo(&p) {
                roots.push(root);
                worker.track(id, &p);
            }
        }
        for r in roots {
            if self.vcs.watched.insert(r.clone()) {
                worker.watch(&r);
            }
        }
    }

    /// Takes the git worker's results: repository states and diff bases.
    /// True if anything changed (redraw).
    pub(super) fn poll_vcs(&mut self) -> bool {
        let mut changed = self.poll_git_views();
        let Some(worker) = &self.vcs.worker else {
            return changed;
        };
        let replies = worker.poll();
        for r in replies {
            match r {
                Reply::State(st) => {
                    if self.vcs.repos.get(&st.root) != Some(&st) {
                        self.vcs.repos.insert(st.root.clone(), st);
                        self.vcs.version += 1;
                        changed = true;
                    }
                }
                Reply::Base { doc, path, text } => {
                    let (_, diff, _, _) = self.git_settings();
                    if self.vcs.docs.get(&doc) == Some(&path)
                        && let Some(d) = self.doc_mut(doc)
                    {
                        d.set_diff_base(if diff { text } else { None });
                        changed = true;
                    }
                }
            }
        }
        changed
    }

    /// Asks the worker to re-read statuses and bases (after a save, or the
    /// window getting focus).
    pub fn refresh_vcs(&mut self) {
        if let Some(w) = &self.vcs.worker {
            w.refresh();
        }
    }

    /// Bumped whenever a repository state changed.
    pub fn vcs_version(&self) -> u64 {
        self.vcs.version
    }

    /// The state of the repository holding `path`, if known.
    pub fn repo_state(&self, path: &Path) -> Option<&RepoState> {
        self.vcs
            .repos
            .values()
            .filter(|r| path.starts_with(&r.root))
            .max_by_key(|r| r.root.components().count())
    }

    /// The sidebar attribute of `path` (`vcs_modified`, ..., `vcs_ignored`;
    /// `vcs_folder` for a folder holding changes), if any and
    /// `show_git_status` is on.
    pub fn vcs_attribute(&self, path: &Path, is_dir: bool) -> Option<&'static str> {
        if !self.vcs.show_status {
            return None;
        }
        let st = self.repo_state(path)?;
        if let Some(s) = st.status_of(path) {
            return Some(s.attribute());
        }
        (is_dir && st.folder_has_changes(path)).then_some("vcs_folder")
    }

    /// The sidebar attribute of tab `id`'s file (the OPEN FILES section),
    /// like [`vcs_attribute`](Self::vcs_attribute). A file opened by a
    /// path through a symbolic link is also looked up by its canonical
    /// path (the folders' repositories are known by theirs).
    pub fn doc_vcs_attribute(&self, id: DocId) -> Option<&'static str> {
        if !self.vcs.show_status {
            return None;
        }
        let path = self.doc_ref(id)?.path()?;
        self.vcs_attribute(path, false).or_else(|| {
            let canon = std::fs::canonicalize(path).ok()?;
            (canon != path)
                .then(|| self.vcs_attribute(&canon, false))
                .flatten()
        })
    }

    /// The branch for the status bar: of the active file's repository,
    /// else of the first folder's. `None` with `show_git_status` off.
    pub fn git_branch(&self) -> Option<String> {
        if !self.vcs.show_status {
            return None;
        }
        let path = self
            .doc
            .path()
            .map(Path::to_path_buf)
            .or_else(|| self.window.folders.first().cloned())?;
        self.repo_state(&path)?.branch.clone()
    }

    // ---- diff and blame views ---------------------------------------------

    /// Updates what the git commands' visibility depends on (the window
    /// context's `git_*` flags). Probes the file system only when the
    /// active file or the folders changed.
    pub(super) fn sync_git_flags(&mut self) {
        let key = (
            self.doc.path().map(Path::to_path_buf),
            self.window.folders.clone(),
        );
        if self.vcs.probe.as_ref().map(|p| &p.0) != Some(&key) {
            let file = key.0.as_deref().and_then(git::find_repo).is_some();
            let repo = file || key.1.iter().any(|f| git::find_repo(f).is_some());
            self.vcs.probe = Some((key, file, repo));
        }
        if let Some((_, file, repo)) = self.vcs.probe {
            self.win.git_file = file;
            self.win.git_repo = repo;
        }
        let window = &self.window;
        self.vcs.blame_views.retain(|id, _| window.contains(*id));
        self.win.git_blame_view = self.vcs.blame_views.contains_key(&self.active_id);
    }

    /// Carries out one of [`GIT_COMMANDS`](crate::commands::GIT_COMMANDS).
    /// False for other commands.
    pub(super) fn vcs_command(&mut self, name: &str, args: &Value) -> bool {
        match name {
            "show_git_diff" => self.git_file_view(false, args),
            "show_git_blame" => self.git_file_view(true, args),
            "show_git_diff_all" => self.git_diff_all(),
            "show_git_commit" => self.git_line_commit(),
            "git_stage_file" => self.git_stage_file(true, args),
            "git_unstage_file" => self.git_stage_file(false, args),
            "git_stage_hunk" => self.git_stage_hunk(true),
            "git_unstage_hunk" => self.git_stage_hunk(false),
            "git_revert_hunk" => self.git_revert_hunk(),
            _ => return false,
        }
        true
    }

    /// `show_git_diff` / `show_git_blame` of tab `args.id` (default the
    /// active one): the file as saved, against the gutter's diff base.
    fn git_file_view(&mut self, blame: bool, args: &Value) {
        let id = args
            .get("id")
            .and_then(Value::as_u64)
            .filter(|id| self.window.contains(*id))
            .unwrap_or(self.active_id);
        let Some(doc) = self.doc_ref(id) else {
            return;
        };
        let Some(path) = doc.path().map(Path::to_path_buf) else {
            self.messages
                .push("Git: the file has not been saved yet".into());
            return;
        };
        let dirty = doc.view().is_dirty();
        let file = path.file_name().map_or_else(
            || path.display().to_string(),
            |n| n.to_string_lossy().into(),
        );
        let Some(root) = git::find_repo(&path) else {
            self.messages
                .push(format!("Git: {file} is not in a git repository"));
            return;
        };
        let (_, _, git_bin, target) = self.git_settings();
        // Unsaved edits are not part of either view: the name says so.
        let what = match (blame, dirty) {
            (false, false) => "diff",
            (false, true) => "diff of saved file",
            (true, false) => "blame",
            (true, true) => "blame of saved file",
        };
        let name = format!("{file} ({what})");
        self.spawn_git_view(move || {
            if blame {
                let lines = git::blame(&git_bin, &root, &path)?;
                Ok(GitView {
                    name,
                    text: git::format_blame(&lines),
                    empty: format!("Git: {file} has no lines to blame"),
                    diff: false,
                    blame_root: Some(root),
                })
            } else {
                Ok(GitView {
                    name,
                    text: git::diff_text(&git_bin, &root, Some(&path), target)?,
                    empty: format!("Git: no changes in {file}"),
                    diff: true,
                    blame_root: None,
                })
            }
        });
    }

    /// `show_git_diff_all`: the work tree of the active file (else of the
    /// first folder in one) against the diff base.
    fn git_diff_all(&mut self) {
        let root = self
            .doc
            .path()
            .and_then(git::find_repo)
            .or_else(|| self.window.folders.iter().find_map(|f| git::find_repo(f)));
        let Some(root) = root else {
            self.messages.push("Git: not in a git repository".into());
            return;
        };
        let (_, _, git_bin, target) = self.git_settings();
        let repo = root.file_name().map_or_else(
            || root.display().to_string(),
            |n| n.to_string_lossy().into(),
        );
        self.spawn_git_view(move || {
            Ok(GitView {
                name: format!("{repo} (diff)"),
                text: git::diff_text(&git_bin, &root, None, target)?,
                empty: format!("Git: no changes in {repo}"),
                diff: true,
                blame_root: None,
            })
        });
    }

    /// `show_git_commit`: in a blame view, `git show` of the commit of the
    /// line under the caret.
    fn git_line_commit(&mut self) {
        let Some(root) = self.vcs.blame_views.get(&self.active_id).cloned() else {
            self.messages.push("Git: not a blame view".into());
            return;
        };
        let line = {
            let view = self.doc.view();
            let buf = view.buffer();
            let at = view.selection().iter().next().map_or(0, |r| r.b);
            buf.substr(buf.line_region(buf.line_of(at)))
        };
        let Some(commit) = git::blame_line_commit(&line).map(str::to_owned) else {
            self.messages
                .push("Git: this line is not committed yet".into());
            return;
        };
        let (_, _, git_bin, _) = self.git_settings();
        self.spawn_git_view(move || {
            Ok(GitView {
                name: format!("{commit} (commit)"),
                text: git::show_commit(&git_bin, &root, &commit)?,
                empty: format!("Git: commit {commit} not found"),
                diff: true,
                blame_root: None,
            })
        });
    }

    /// The file a staging command acts on: `args.path` (the sidebar),
    /// else tab `args.id`'s, else the active tab's; with its work tree.
    /// `None` (and a status message) if there is none.
    fn git_target(&mut self, args: &Value) -> Option<(PathBuf, PathBuf)> {
        let path = match args.get("path").and_then(Value::as_str) {
            Some(p) => Some(PathBuf::from(p)),
            None => {
                let id = args
                    .get("id")
                    .and_then(Value::as_u64)
                    .filter(|id| self.window.contains(*id))
                    .unwrap_or(self.active_id);
                self.doc_ref(id)
                    .and_then(|d| d.path().map(Path::to_path_buf))
            }
        };
        let Some(path) = path else {
            self.messages
                .push("Git: the file has not been saved yet".into());
            return None;
        };
        match git::find_repo(&path) {
            Some(root) => Some((path, root)),
            None => {
                let file = path.file_name().map_or_else(
                    || path.display().to_string(),
                    |n| n.to_string_lossy().into(),
                );
                self.messages
                    .push(format!("Git: {file} is not in a git repository"));
                None
            }
        }
    }

    /// `git_stage_file` / `git_unstage_file` (`stage` false) of
    /// `args.path`, tab `args.id` or the active tab: the file as saved.
    fn git_stage_file(&mut self, stage: bool, args: &Value) {
        let Some((path, root)) = self.git_target(args) else {
            return;
        };
        let dirty = self.window.all_docs().into_iter().any(|id| {
            self.doc_ref(id)
                .is_some_and(|d| d.path() == Some(path.as_path()) && d.view().is_dirty())
        });
        let (_, _, git_bin, _) = self.git_settings();
        self.spawn_git_job(move || {
            let msg = if stage {
                git::stage_file(&git_bin, &root, &path)?
            } else {
                git::unstage_file(&git_bin, &root, &path)?
            };
            Ok(GitDone::Index(if stage && dirty {
                format!("{msg} as saved (the tab has unsaved changes)")
            } else {
                msg
            }))
        });
    }

    /// The lines of the active tab's selections: inclusive 0-based ranges.
    fn caret_lines(&self) -> Vec<(usize, usize)> {
        let view = self.doc.view();
        let buf = view.buffer();
        view.selection()
            .iter()
            .map(|r| (buf.line_of(r.begin()), buf.line_of(r.end())))
            .collect()
    }

    /// `git_stage_hunk` / `git_unstage_hunk` (`stage` false): the changes
    /// at the carets of the active tab, its buffer as it is (unsaved edits
    /// included) against the index.
    fn git_stage_hunk(&mut self, stage: bool) {
        let Some((path, root)) = self.git_target(&Value::Null) else {
            return;
        };
        let text = self.doc.view().buffer().text();
        let lines = self.caret_lines();
        let (_, _, git_bin, _) = self.git_settings();
        self.spawn_git_job(move || {
            let msg = if stage {
                git::stage_hunks(&git_bin, &root, &path, &text, &lines)?
            } else {
                git::unstage_hunks(&git_bin, &root, &path, &text, &lines)?
            };
            Ok(GitDone::Index(msg))
        });
    }

    /// `git_revert_hunk`: replaces the changes at the carets with the
    /// gutter's base text (one undo step). The file on disk and the index
    /// are not touched.
    fn git_revert_hunk(&mut self) {
        if self.doc.is_read_only() {
            self.messages.push("Git: the tab is read-only".into());
            return;
        }
        let Some(base) = self.doc.diff_base() else {
            self.messages
                .push("Git: no base to revert to (not tracked by git)".into());
            return;
        };
        let lines = self.caret_lines();
        let text = self.doc.view().buffer().text();
        let hunks = git::hunks(&base, &text);
        let chosen = git::hunks_at(&hunks, &lines, true, git::split_lines(&text).len());
        if chosen.is_empty() {
            self.messages.push("Git: no change at the caret".into());
            return;
        }
        let old = git::split_lines(&base);
        let view = self.doc.view_mut();
        // Line starts as character offsets, before any edit.
        let start = |view: &hl_view::View, l: usize| {
            let buf = view.buffer();
            if l >= buf.line_count() {
                buf.len()
            } else {
                buf.full_line_region(l).a
            }
        };
        let edits: Vec<(hl_text::Region, String)> = chosen
            .iter()
            .map(|&i| {
                let h = &hunks[i];
                let r = hl_text::Region::new(start(view, h.new.start), start(view, h.new.end));
                (r, old[h.old.clone()].concat())
            })
            .collect();
        view.begin_edit("git_revert_hunk");
        // Bottom up, so the earlier offsets stay valid.
        for (r, t) in edits.into_iter().rev() {
            view.edit_replace(r, &t);
        }
        view.end_edit();
        let n = chosen.len();
        self.messages.push(if n == 1 {
            "Git: reverted 1 change".to_owned()
        } else {
            format!("Git: reverted {n} changes")
        });
    }

    /// Runs `make` on its own thread; [`poll_git_views`](Self::poll_git_views)
    /// opens the result.
    fn spawn_git_view(&mut self, make: impl FnOnce() -> Result<GitView, String> + Send + 'static) {
        self.spawn_git_job(move || make().map(GitDone::View));
    }

    /// Runs git job `make` on its own thread;
    /// [`poll_git_views`](Self::poll_git_views) takes the result.
    fn spawn_git_job(&mut self, make: impl FnOnce() -> Result<GitDone, String> + Send + 'static) {
        let (tx, rx) = std::sync::mpsc::channel();
        let wake = self.wake.clone();
        let spawned = std::thread::Builder::new()
            .name("hl-git-view".into())
            .spawn(move || {
                let _ = tx.send(make());
                if let Some(w) = wake {
                    w();
                }
            });
        match spawned {
            Ok(_) => self.vcs.jobs.push(rx),
            Err(e) => self.messages.push(format!("Git: {e}")),
        }
    }

    /// Opens the git views that are ready, each in a read-only scratch tab;
    /// errors, empty results and staging results become status messages
    /// (staging also refreshes statuses and diff bases). True if a tab
    /// opened.
    fn poll_git_views(&mut self) -> bool {
        use std::sync::mpsc::TryRecvError;
        let mut done = Vec::new();
        self.vcs.jobs.retain(|rx| match rx.try_recv() {
            Ok(r) => {
                done.push(r);
                false
            }
            Err(TryRecvError::Empty) => true,
            Err(TryRecvError::Disconnected) => {
                done.push(Err("Git: the command stopped".into()));
                false
            }
        });
        let mut opened = false;
        for r in done {
            let v = match r {
                Ok(GitDone::Index(msg)) => {
                    // Status and gutter marks follow the new index.
                    self.messages.push(msg);
                    self.refresh_vcs();
                    continue;
                }
                Ok(GitDone::View(v)) if v.text.is_empty() => Err(v.empty),
                Ok(GitDone::View(v)) => Ok(v),
                Err(e) => Err(e),
            };
            match v {
                Ok(v) => {
                    let mut doc = self.new_scratch_doc(&v.name, &v.text);
                    if v.diff
                        && let Some(syn) = self.syntaxes.by_name("Diff")
                    {
                        doc.set_syntax_id(syn);
                    }
                    doc.set_read_only(true);
                    let id = self.install(doc, false);
                    if let Some(root) = v.blame_root {
                        self.vcs.blame_views.insert(id, root);
                    }
                    self.sync_git_flags();
                    opened = true;
                }
                Err(e) => self.messages.push(e),
            }
        }
        opened
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::process::Command;
    use std::time::{Duration, Instant};

    use serde_json::json;

    use crate::git::DiffMark;
    use crate::paths::DataDirs;
    use crate::session::{GIT_STATUS_KEY, Session};

    fn git(root: &Path, args: &[&str]) -> bool {
        Command::new("git")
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
            .is_ok_and(|o| o.status.success())
    }

    /// Polls the session until `cond` holds (the worker answers
    /// asynchronously).
    fn until(s: &mut Session, mut cond: impl FnMut(&mut Session) -> bool) -> bool {
        let end = Instant::now() + Duration::from_secs(30);
        while Instant::now() < end {
            s.poll_background();
            if cond(s) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    }

    #[test]
    fn diff_marks_status_and_branch_from_git() {
        let t = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(t.path()).unwrap().join("r");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        if !git(&root, &["init", "-q", "-b", "trunk"]) {
            eprintln!("git not available; skipping");
            return;
        }
        std::fs::write(root.join("a.txt"), "one\ntwo\nthree\n").unwrap();
        std::fs::write(root.join("sub/b.txt"), "b\n").unwrap();
        assert!(git(&root, &["add", "-A"]));
        assert!(git(&root, &["commit", "-q", "-m", "init"]));
        let mut s = Session::with_args(
            DataDirs::at(t.path().join("data")),
            &[root.join("a.txt")],
            std::slice::from_ref(&root),
            false,
        )
        .unwrap();
        s.sync_settings();
        assert!(
            until(&mut s, |s| s.doc.has_diff_base()),
            "diff base arrives"
        );
        assert!(s.doc.diff_marks().is_empty(), "unchanged file: no marks");

        // Unsaved edits are marked against the index.
        s.run_command("move_to", &json!({"to": "bof"}));
        s.run_command("insert", &json!({"characters": "zero\n"}));
        s.run_command("move", &json!({"by": "lines", "forward": true}));
        s.run_command("move_to", &json!({"to": "eol"}));
        s.run_command("insert", &json!({"characters": "!"}));
        assert_eq!(
            s.doc.diff_marks().as_slice(),
            &[(0, DiffMark::Added), (2, DiffMark::Modified)],
            "zero added, two! changed"
        );
        // The frame's rows carry them.
        let font = hl_render::FontConfig::default();
        let colors = hl_style::ViewColors::default();
        let vp = crate::frame::Viewport {
            size_px: (800, 400),
            scale_factor: 1.0,
            font: &font,
            colors: &colors,
            scroll_px: (0.0, 0.0),
            gutter: true,
            preedit: None,
            fold_buttons: false,
            fold_hover: false,
            extras: Default::default(),
        };
        let mut f = s.doc.build_frame(&vp);
        s.doc.apply_diff_marks_for_test(&mut f);
        assert_eq!(f.lines[0].diff_mark, Some(DiffMark::Added));
        assert_eq!(f.lines[1].diff_mark, None);
        assert_eq!(f.lines[2].diff_mark, Some(DiffMark::Modified));

        // The branch leads the status bar entries.
        assert!(until(&mut s, |s| s.git_branch().is_some()));
        assert_eq!(
            s.status_info()
                .statuses
                .get(GIT_STATUS_KEY)
                .map(String::as_str),
            Some("\u{2387} trunk")
        );

        // Saving makes the file modified for the sidebar; its folder and
        // an untouched file are not.
        assert!(s.save());
        let a = root.join("a.txt");
        assert!(until(&mut s, |s| s.vcs_attribute(&a, false)
            == Some("vcs_modified")));
        assert_eq!(s.vcs_attribute(&root.join("sub/b.txt"), false), None);
        assert_eq!(s.vcs_attribute(&root.join("sub"), true), None);
        // A change below a folder gives it the folder badge.
        std::fs::write(root.join("sub/b.txt"), "changed\n").unwrap();
        s.refresh_vcs();
        assert!(until(&mut s, |s| s.vcs_attribute(&root.join("sub"), true)
            == Some("vcs_folder")));

        // mini_diff: false clears the marks.
        s.run_command(
            "set_setting",
            &json!({"setting": "mini_diff", "value": false}),
        );
        assert!(s.doc.diff_marks().is_empty());
        s.run_command(
            "set_setting",
            &json!({"setting": "mini_diff", "value": true}),
        );

        // A commit made elsewhere is noticed (the index changes) and the
        // base follows it: the saved file has no marks any more.
        assert!(git(&root, &["commit", "-qam", "more"]));
        assert!(
            until(&mut s, |s| s.doc.diff_marks().is_empty()),
            "base follows the commit"
        );
        assert!(until(&mut s, |s| s.vcs_attribute(&a, false).is_none()));
    }

    /// Waits for a status message containing `want`.
    fn message(s: &mut Session, want: &str) -> bool {
        let mut seen = Vec::new();
        let found = until(s, |s| {
            let m = s.take_messages();
            let hit = m.iter().any(|m| m.contains(want));
            seen.extend(m);
            hit
        });
        if !found {
            eprintln!("no message {want:?} in {seen:?}");
        }
        found
    }

    fn captions(s: &mut Session) -> Vec<String> {
        s.palette_entries().into_iter().map(|e| e.caption).collect()
    }

    #[test]
    fn diff_and_blame_views() {
        let t = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(t.path()).unwrap().join("r");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        if !git(&root, &["init", "-q", "-b", "main"]) {
            eprintln!("git not available; skipping");
            return;
        }
        let a = root.join("a.txt");
        std::fs::write(&a, "one\ntwo\nthree\n").unwrap();
        std::fs::write(root.join("sub/b.txt"), "b\n").unwrap();
        assert!(git(&root, &["add", "-A"]));
        assert!(git(&root, &["commit", "-q", "-m", "init"]));
        std::fs::write(&a, "one\nTWO\nthree\n").unwrap();
        std::fs::write(root.join("sub/b.txt"), "B\n").unwrap();
        let outside = std::fs::canonicalize(t.path()).unwrap().join("plain.txt");
        std::fs::write(&outside, "x\n").unwrap();
        let mut s = Session::with_args(
            DataDirs::at(t.path().join("data")),
            &[a.clone(), outside.clone()],
            std::slice::from_ref(&root),
            false,
        )
        .unwrap();
        let id_of = |s: &Session, p: &Path| {
            s.doc_ids()
                .into_iter()
                .find(|&id| s.doc_ref(id).and_then(|d| d.path()) == Some(p))
                .unwrap()
        };
        let a_id = id_of(&s, &a);
        let out_id = id_of(&s, &outside);

        // A file outside any repository: only the folder's Diff All shows;
        // its own commands are status messages.
        s.activate(out_id);
        let caps = captions(&mut s);
        assert!(caps.iter().any(|c| c == "Git: Diff All"), "{caps:?}");
        assert!(!caps.iter().any(|c| c == "Git: Diff File"));
        s.run_command("show_git_diff", &json!({}));
        assert!(
            s.take_messages()
                .iter()
                .any(|m| m.contains("not in a git repository"))
        );

        // The repository's file: palette, editor and tab context menus.
        s.activate(a_id);
        let caps = captions(&mut s);
        assert!(caps.iter().any(|c| c == "Git: Diff File"), "{caps:?}");
        assert!(caps.iter().any(|c| c == "Git: Blame File"));
        assert!(!caps.iter().any(|c| c == "Git: Show Commit of Line"));
        let cm = s.context_menu_entries();
        assert!(cm.iter().any(|e| e.caption == "Git: Diff File"));
        assert!(!cm.iter().any(|e| e.caption == "Git: Show Commit of Line"));
        let tm = s.tab_menu_entries(a_id);
        let blame = tm.iter().find(|e| e.caption == "Git: Blame File").unwrap();
        assert_eq!(blame.args, json!({ "id": a_id }));
        assert!(
            !s.tab_menu_entries(out_id)
                .iter()
                .any(|e| e.caption.starts_with("Git:"))
        );

        // Diff File: a read-only Diff tab with git's unified diff.
        s.run_command("show_git_diff", &json!({}));
        assert!(until(&mut s, |s| s.doc.name() == "a.txt (diff)"));
        let text = s.doc.view().buffer().text();
        assert!(text.contains("-two\n+TWO\n"), "{text}");
        assert!(!text.contains("b.txt"));
        assert_eq!(s.doc.syntax_name(), "Diff");
        assert!(s.doc.is_read_only());
        assert!(!s.doc.needs_save_prompt());

        // Blame File of the edited (dirty) tab by id: the saved file.
        s.activate(a_id);
        s.run_command("insert", &json!({"characters": "zero\n"}));
        s.run_command("show_git_blame", &json!({ "id": a_id }));
        assert!(until(&mut s, |s| s.doc.name() == "a.txt (blame of saved file)"));
        let blame_id = s.active_id();
        let text = s.doc.view().buffer().text();
        let rows: Vec<&str> = text.lines().collect();
        assert_eq!(rows.len(), 3, "{text}");
        assert!(rows[0].contains("  t  ") && rows[0].ends_with("  one"));
        assert!(rows[1].starts_with("00000000") && rows[1].ends_with("  TWO"));
        assert!(s.doc.is_read_only());
        let caps = captions(&mut s);
        assert!(caps.iter().any(|c| c == "Git: Show Commit of Line"));

        // Show Commit of the first line (caret at the start).
        s.run_command("show_git_commit", &json!({}));
        assert!(until(&mut s, |s| s.doc.name().ends_with(" (commit)")));
        let text = s.doc.view().buffer().text();
        assert!(text.contains("init") && text.contains("+one"), "{text}");
        assert_eq!(s.doc.syntax_name(), "Diff");
        // An uncommitted line has no commit to show.
        s.activate(blame_id);
        s.run_command("move", &json!({"by": "lines", "forward": true}));
        s.run_command("show_git_commit", &json!({}));
        assert!(message(&mut s, "not committed yet"));

        // Diff All: the whole work tree.
        s.run_command("show_git_diff_all", &json!({}));
        assert!(until(&mut s, |s| s.doc.name() == "r (diff)"));
        let text = s.doc.view().buffer().text();
        assert!(text.contains("a/a.txt") && text.contains("a/sub/b.txt"));

        // Nothing to show is a message, not an empty tab.
        assert!(git(&root, &["add", "-A"]));
        let tabs = s.doc_ids().len();
        s.run_command("show_git_diff", &json!({ "id": a_id }));
        assert!(message(&mut s, "no changes in a.txt"));
        assert_eq!(s.doc_ids().len(), tabs);
    }

    /// Puts the caret at the start of 0-based line `line`.
    fn caret_to(s: &mut Session, line: usize) {
        s.run_command("move_to", &json!({"to": "bof"}));
        for _ in 0..line {
            s.run_command("move", &json!({"by": "lines", "forward": true}));
        }
    }

    #[test]
    fn stage_unstage_and_revert() {
        let t = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(t.path()).unwrap().join("r");
        std::fs::create_dir_all(&root).unwrap();
        if !git(&root, &["init", "-q", "-b", "main"]) {
            eprintln!("git not available; skipping");
            return;
        }
        let a = root.join("a.txt");
        std::fs::write(&a, "one\ntwo\nthree\n").unwrap();
        assert!(git(&root, &["add", "-A"]));
        assert!(git(&root, &["commit", "-q", "-m", "init"]));
        let mut s = Session::with_args(
            DataDirs::at(t.path().join("data")),
            std::slice::from_ref(&a),
            std::slice::from_ref(&root),
            false,
        )
        .unwrap();
        s.sync_settings();
        assert!(until(&mut s, |s| s.doc.has_diff_base()));

        // Palette, editor and tab context menus.
        let caps = captions(&mut s);
        for c in [
            "Git: Stage File",
            "Git: Unstage File",
            "Git: Stage Hunk",
            "Git: Unstage Hunk",
            "Git: Revert Hunk",
        ] {
            assert!(caps.iter().any(|x| x == c), "{c} in {caps:?}");
        }
        let cm = s.context_menu_entries();
        assert!(cm.iter().any(|e| e.caption == "Git: Stage Hunk"));
        assert!(cm.iter().any(|e| e.caption == "Git: Revert Hunk"));
        let tm = s.tab_menu_entries(s.active_id());
        assert!(tm.iter().any(|e| e.caption == "Git: Stage File"));

        // Two unsaved changes: two → TWO, and four added at the end.
        caret_to(&mut s, 1);
        s.run_command("move_to", &json!({"to": "eol"}));
        s.run_command("left_delete", &json!({}));
        s.run_command("left_delete", &json!({}));
        s.run_command("left_delete", &json!({}));
        s.run_command("insert", &json!({"characters": "TWO"}));
        s.run_command("move_to", &json!({"to": "eof"}));
        s.run_command("insert", &json!({"characters": "four\n"}));
        assert_eq!(s.doc.view().buffer().text(), "one\nTWO\nthree\nfour\n");
        assert_eq!(
            s.doc.diff_marks().as_slice(),
            &[(1, DiffMark::Modified), (3, DiffMark::Added)]
        );

        // Stage the change at the caret: its mark goes (the gutter diffs
        // against the index), the file becomes modified.
        caret_to(&mut s, 1);
        s.run_command("git_stage_hunk", &json!({}));
        assert!(message(&mut s, "staged 1 change in a.txt"));
        assert!(until(&mut s, |s| s.doc.diff_marks().as_slice()
            == [(3, DiffMark::Added)]));
        assert!(until(&mut s, |s| s.vcs_attribute(&a, false)
            == Some("vcs_modified")));
        // Nothing left to stage there; unstaging brings the mark back.
        s.run_command("git_stage_hunk", &json!({}));
        assert!(message(&mut s, "no unstaged change at the caret"));
        s.run_command("git_unstage_hunk", &json!({}));
        assert!(message(&mut s, "unstaged 1 change in a.txt"));
        assert!(until(&mut s, |s| s.doc.diff_marks().len() == 2));

        // Revert the added line: one undo step, disk untouched.
        caret_to(&mut s, 3);
        s.run_command("git_revert_hunk", &json!({}));
        assert!(
            s.take_messages()
                .iter()
                .any(|m| m == "Git: reverted 1 change")
        );
        assert_eq!(s.doc.view().buffer().text(), "one\nTWO\nthree\n");
        s.run_command("undo", &json!({}));
        assert_eq!(s.doc.view().buffer().text(), "one\nTWO\nthree\nfour\n");
        // Both at once with a selection over everything.
        s.run_command("select_all", &json!({}));
        s.run_command("git_revert_hunk", &json!({}));
        assert_eq!(s.doc.view().buffer().text(), "one\ntwo\nthree\n");
        s.run_command("undo", &json!({}));
        assert_eq!(s.doc.view().buffer().text(), "one\nTWO\nthree\nfour\n");
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "one\ntwo\nthree\n");
        caret_to(&mut s, 0);
        s.run_command("git_revert_hunk", &json!({}));
        assert!(
            s.take_messages()
                .iter()
                .any(|m| m.contains("no change at the caret"))
        );

        // Stage File stages the file as saved; Unstage File (by path, as
        // the sidebar does) undoes it.
        assert!(s.save());
        s.run_command("git_stage_file", &json!({}));
        assert!(message(&mut s, "staged a.txt"));
        assert!(until(&mut s, |s| s.doc.diff_marks().is_empty()));
        s.run_command("git_unstage_file", &json!({ "path": a.to_string_lossy() }));
        assert!(message(&mut s, "unstaged a.txt"));
        assert!(until(&mut s, |s| s.doc.diff_marks().len() == 2));
    }
}
