//! The window's git integration (see [`crate::git`]): keeps a
//! [`GitWorker`] watching the repositories of the open folders and files
//! and the diff bases of the open files, applies its results (repository
//! states for the sidebar and status bar, bases for the gutter marks), and
//! answers the shell's questions about them.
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
        let (status, diff, git_bin, target) = self.git_settings();
        if status != self.vcs.show_status {
            self.vcs.show_status = status;
            self.vcs.version += 1;
        }
        if !status && !diff {
            if self.vcs.worker.is_some() {
                let version = self.vcs.version + 1;
                self.vcs = super::vcs::Vcs {
                    version,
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
        let Some(worker) = &self.vcs.worker else {
            return false;
        };
        let replies = worker.poll();
        let mut changed = false;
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
}
