//! Start-up: which windows exist when the app has started, from the hot exit
//! session of the last run and the command line. Nothing here needs a window
//! system, so the same code runs in tests and in the headless modes.
//!
//! # Rules
//!
//! 1. With `hot_exit` or `remember_open_files` on, the previous windows are
//!    **always** restored first, whether or not the command line names
//!    anything.
//! 2. Then the command line is applied. A *folder* (or project file)
//!    argument that a restored window already shows (same folder, resp. same
//!    project) focuses that window. Otherwise it opens in the first restored
//!    window that is empty (no project, no folders, only pristine untitled
//!    tabs), otherwise in a new window.
//! 3. *File* arguments open as tabs in the window the last folder/project
//!    argument ended up in; without such an argument, in the window that was
//!    focused when the last run ended (the most recently focused one).
//! 4. Without a previous session (or with both settings off) the first window
//!    is just the one the command line asked for: rule 2 and 3 apply to a
//!    single empty window.
//!
//! Arguments that are directories count as folders, `.sublime-project`
//! files as projects.

use std::path::PathBuf;

use serde_json::Value;

use crate::hot_exit::SessionFile;
use crate::session::{Session, canon};
use crate::workspace::Geometry;

/// What the command line asks to open.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Launch {
    /// Files, opened as tabs.
    pub files: Vec<PathBuf>,
    /// Folders, opened in the sidebar of a window.
    pub folders: Vec<PathBuf>,
    /// Project files.
    pub projects: Vec<PathBuf>,
}

impl Launch {
    /// Sorts `paths` (positional arguments) into files, folders and
    /// projects; `folders` and `projects` come from `--folder` / `--project`.
    pub fn classify(paths: &[PathBuf], folders: &[PathBuf], projects: &[PathBuf]) -> Launch {
        let mut l = Launch {
            files: Vec::new(),
            folders: folders.iter().map(|f| canon(f)).collect(),
            projects: projects.iter().map(|p| canon(p)).collect(),
        };
        for p in paths {
            if p.is_dir() {
                l.folders.push(canon(p));
            } else if crate::project::is_project_file(p) {
                l.projects.push(canon(p));
            } else {
                l.files.push(p.clone());
            }
        }
        l
    }

    /// True if there is nothing to open.
    pub fn is_empty(&self) -> bool {
        self.files.is_empty() && self.folders.is_empty() && self.projects.is_empty()
    }
}

/// What the planner needs to know about a window.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WinInfo {
    /// Its open folders (canonical).
    pub folders: Vec<PathBuf>,
    /// Its project file.
    pub project: Option<PathBuf>,
    /// No project, no folders, only pristine tabs.
    pub empty: bool,
}

/// One step of applying a [`Launch`].
#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    /// The window already shows it: just focus it.
    Focus(usize),
    /// Open the folder or project in this existing window.
    OpenIn(usize, PathBuf),
    /// Open it in a new window, which gets the next index.
    OpenInNew(PathBuf),
}

/// Plans `launch` over `wins` (updated as if the steps were done). `focused`
/// is the window that was focused last. Returns the steps and the index of
/// the window that gets the files (and the focus).
pub fn plan(wins: &mut Vec<WinInfo>, focused: usize, launch: &Launch) -> (Vec<Step>, usize) {
    let mut steps = Vec::new();
    let mut target = focused.min(wins.len().saturating_sub(1));
    let items = launch
        .projects
        .iter()
        .map(|p| (p, true))
        .chain(launch.folders.iter().map(|f| (f, false)));
    for (path, is_project) in items {
        let shown = wins.iter().position(|w| {
            if is_project {
                w.project.as_ref() == Some(path)
            } else {
                w.folders.contains(path)
            }
        });
        let info = |path: &PathBuf| WinInfo {
            folders: if is_project {
                Vec::new()
            } else {
                vec![path.clone()]
            },
            project: is_project.then(|| path.clone()),
            empty: false,
        };
        if let Some(i) = shown {
            steps.push(Step::Focus(i));
            target = i;
        } else if let Some(i) = wins.iter().position(|w| w.empty) {
            wins[i] = info(path);
            steps.push(Step::OpenIn(i, path.clone()));
            target = i;
        } else {
            wins.push(info(path));
            steps.push(Step::OpenInNew(path.clone()));
            target = wins.len() - 1;
        }
    }
    (steps, target)
}

/// Smallest window size a stored geometry may restore.
const MIN_RESTORED: f64 = 200.0;

/// A stored geometry that is worth restoring (sane size).
pub fn usable(g: Option<Geometry>) -> Option<Geometry> {
    g.filter(|g| {
        g.w >= MIN_RESTORED
            && g.h >= MIN_RESTORED
            && [g.x, g.y, g.w, g.h].iter().all(|v| v.is_finite())
    })
}

/// A window to create.
pub struct Opened {
    /// Its session.
    pub session: Session,
    /// Where it was.
    pub geometry: Option<Geometry>,
}

/// The windows at start-up.
pub struct Startup {
    /// In creation order; never empty.
    pub windows: Vec<Opened>,
    /// The window to focus.
    pub focused: usize,
}

fn info_of(s: &Session) -> WinInfo {
    WinInfo {
        folders: s.window().folders.iter().map(|f| canon(f)).collect(),
        project: s.project().map(|p| canon(&p.file)),
        empty: s.is_empty_window(),
    }
}

/// Restores `restore` (if any) into `first` and further windows, then
/// applies `launch`, see the module docs.
pub fn start(first: Session, restore: Option<SessionFile>, launch: &Launch) -> Startup {
    let mut first = first;
    let mut geometry = None;
    let mut rest = Vec::new();
    let mut focused = 0;
    if let Some(file) = restore {
        focused = file.focused.unwrap_or(0);
        let mut windows = file.windows.into_iter();
        if let Some(w0) = windows.next() {
            first.restore_window(&w0);
            geometry = usable(w0.geometry);
            rest = windows.collect();
        }
    }
    let mut windows = vec![Opened {
        session: first,
        geometry,
    }];
    for snap in rest {
        match windows[0].session.new_window_session() {
            Ok(mut s) => {
                s.restore_window(&snap);
                windows.push(Opened {
                    session: s,
                    geometry: usable(snap.geometry),
                });
            }
            Err(e) => crate::app_event::log(&format!("restore window: {e}")),
        }
    }
    focused = focused.min(windows.len() - 1);
    let mut wins: Vec<WinInfo> = windows.iter().map(|w| info_of(&w.session)).collect();
    let (steps, target) = plan(&mut wins, focused, launch);
    for step in steps {
        match step {
            Step::Focus(_) => {}
            Step::OpenIn(i, path) => open_here(&mut windows[i].session, &path),
            Step::OpenInNew(path) => match windows[0].session.new_window_session() {
                Ok(mut s) => {
                    open_here(&mut s, &path);
                    windows.push(Opened {
                        session: s,
                        geometry: None,
                    });
                }
                Err(e) => crate::app_event::log(&format!("new window: {e}")),
            },
        }
    }
    let target = target.min(windows.len() - 1);
    for f in &launch.files {
        windows[target].session.open_path(f);
    }
    Startup {
        windows,
        focused: target,
    }
}

fn open_here(s: &mut Session, path: &std::path::Path) {
    if let Err(e) = s.open_here(path) {
        crate::app_event::log(&format!("open {}: {e}", path.display()));
    }
}

/// A short description of the state of `startup` for the hidden
/// `--dump-session` flag: windows with folders and tabs (title, text length,
/// first characters).
pub fn describe(startup: &Startup) -> Value {
    let windows: Vec<Value> = startup
        .windows
        .iter()
        .map(|w| {
            let snap = w.session.capture_window(true);
            let groups: Vec<Value> = snap
                .groups
                .iter()
                .map(|g| {
                    let tabs: Vec<Value> = g
                        .sheets
                        .iter()
                        .map(|d| {
                            serde_json::json!({
                                "file": d.file,
                                "dirty": d.dirty,
                                "text": d.contents,
                            })
                        })
                        .collect();
                    serde_json::json!({"tabs": tabs, "active": g.active})
                })
                .collect();
            serde_json::json!({"folders": snap.folders, "project": snap.project, "groups": groups})
        })
        .collect();
    serde_json::json!({"focused": startup.focused, "windows": windows})
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::DataDirs;
    use crate::workspace::WindowSnapshot;

    fn w(folder: Option<&str>, empty: bool) -> WinInfo {
        WinInfo {
            folders: folder.map(PathBuf::from).into_iter().collect(),
            project: None,
            empty,
        }
    }

    fn folders(fs: &[&str]) -> Launch {
        Launch {
            folders: fs.iter().map(PathBuf::from).collect(),
            ..Launch::default()
        }
    }

    #[test]
    fn matching_folder_focuses_its_window() {
        let mut wins = vec![w(Some("/a"), false), w(Some("/b"), false)];
        let (steps, target) = plan(&mut wins, 0, &folders(&["/b"]));
        assert_eq!(steps, [Step::Focus(1)]);
        assert_eq!(target, 1);
        assert_eq!(wins.len(), 2);
    }

    #[test]
    fn other_folder_fills_an_empty_window_else_opens_a_new_one() {
        let mut wins = vec![w(Some("/a"), false), w(None, true)];
        let (steps, target) = plan(&mut wins, 0, &folders(&["/c"]));
        assert_eq!(steps, [Step::OpenIn(1, "/c".into())]);
        assert_eq!(target, 1);
        // Now nothing is empty any more: the next folder gets a new window.
        let (steps, target) = plan(&mut wins, 0, &folders(&["/d", "/c"]));
        assert_eq!(steps, [Step::OpenInNew("/d".into()), Step::Focus(1)]);
        assert_eq!(target, 1);
        assert_eq!(wins.len(), 3);
    }

    #[test]
    fn no_folder_arguments_keep_the_focused_window_for_files() {
        let mut wins = vec![w(Some("/a"), false), w(Some("/b"), false)];
        let (steps, target) = plan(&mut wins, 1, &Launch::default());
        assert!(steps.is_empty());
        assert_eq!(target, 1);
    }

    fn dirs() -> (tempfile::TempDir, DataDirs) {
        let t = tempfile::tempdir().unwrap();
        let d = DataDirs::at(t.path().join("data"));
        (t, d)
    }

    fn fresh(d: &DataDirs) -> Session {
        Session::with_args(d.clone(), &[], &[], false).unwrap()
    }

    fn untitled(texts: &[&str]) -> WindowSnapshot {
        use crate::workspace::{DocSnapshot, GroupSnapshot};
        WindowSnapshot {
            groups: vec![GroupSnapshot {
                sheets: texts
                    .iter()
                    .map(|t| DocSnapshot {
                        contents: Some((*t).into()),
                        dirty: true,
                        ..DocSnapshot::default()
                    })
                    .collect(),
                active: Some(texts.len() - 1),
            }],
            ..WindowSnapshot::default()
        }
    }

    fn tab_texts(s: &Session) -> Vec<Option<String>> {
        s.capture_window(true).groups[0]
            .sheets
            .iter()
            .map(|d| d.contents.clone())
            .collect()
    }

    #[test]
    fn four_untitled_buffers_round_trip_in_order() {
        let (_t, d) = dirs();
        let texts = ["one", "two\nlines", "", "four \u{1F600}"];
        let file = SessionFile::new(vec![untitled(&texts)]);
        let st = start(fresh(&d), Some(file), &Launch::default());
        assert_eq!(st.windows.len(), 1);
        let got = tab_texts(&st.windows[0].session);
        assert_eq!(
            got,
            [
                Some("one".into()),
                Some("two\nlines".into()),
                None,
                Some("four \u{1F600}".into())
            ]
        );
        // And what was captured restores the same again.
        let again = SessionFile::new(vec![st.windows[0].session.capture_window(true)]);
        let st2 = start(fresh(&d), Some(again), &Launch::default());
        assert_eq!(tab_texts(&st2.windows[0].session), got);
    }

    #[test]
    fn restore_happens_with_cli_folders_matching_and_not() {
        let (t, d) = dirs();
        let a = t.path().join("proj-a");
        let b = t.path().join("proj-b");
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        let (a, b) = (canon(&a), canon(&b));
        let mut wa = untitled(&["in a"]);
        wa.folders = vec![a.to_string_lossy().into_owned()];
        let wb = untitled(&["no folder"]);
        let mut file = SessionFile::new(vec![wa, wb]);
        file.focused = Some(1);

        // Matching folder: the restored window is focused, nothing new.
        let l = Launch::classify(std::slice::from_ref(&a), &[], &[]);
        let st = start(fresh(&d), Some(file.clone()), &l);
        assert_eq!(st.windows.len(), 2);
        assert_eq!(st.focused, 0);
        assert_eq!(
            tab_texts(&st.windows[0].session),
            [Some("in a".to_string())]
        );

        // Not matching, and no empty window (the second has unsaved text):
        // a new window.
        let l = Launch::classify(std::slice::from_ref(&b), &[], &[]);
        let st = start(fresh(&d), Some(file.clone()), &l);
        assert_eq!(st.windows.len(), 3);
        assert_eq!(st.focused, 2);
        assert_eq!(
            st.windows[2].session.window().folders,
            std::slice::from_ref(&b)
        );
        assert_eq!(
            tab_texts(&st.windows[1].session),
            [Some("no folder".to_string())]
        );

        // The first restored window is empty: it takes the folder.
        let empty = SessionFile::new(vec![WindowSnapshot::default()]);
        let st = start(fresh(&d), Some(empty), &l);
        assert_eq!(st.windows.len(), 1);
        assert_eq!(
            st.windows[0].session.window().folders,
            std::slice::from_ref(&b)
        );

        // Files go to the focused restored window without folder arguments.
        let f = t.path().join("x.txt");
        std::fs::write(&f, "x").unwrap();
        let l = Launch::classify(std::slice::from_ref(&f), &[], &[]);
        let st = start(fresh(&d), Some(file), &l);
        assert_eq!(st.focused, 1);
        let tabs = tab_texts(&st.windows[1].session);
        assert_eq!(tabs.len(), 2);
        assert_eq!(tab_texts(&st.windows[0].session).len(), 1);
    }

    /// Force quit: the app state is dropped without the quit path; only what
    /// the debounced background save wrote is there at the next start.
    #[test]
    fn force_quit_after_a_debounced_save_restores_everything() {
        use crate::hot_exit::{self, Autosaver};
        use std::time::{Duration, Instant};
        let (_t, d) = dirs();
        let texts = ["a1", "b2", "c3", "d4"];
        let first = start(
            fresh(&d),
            Some(SessionFile::new(vec![untitled(&texts)])),
            &Launch::default(),
        );
        let t0 = Instant::now();
        let mut saver = Autosaver::new(d.clone(), hot_exit::AUTOSAVE_INTERVAL, t0);
        saver.mark_changed(t0);
        assert!(!saver.due(t0 + Duration::from_millis(500)));
        let now = t0 + hot_exit::QUIET;
        assert!(saver.due(now));
        let mut file = SessionFile::new(vec![first.windows[0].session.capture_window(true)]);
        file.focused = Some(0);
        assert!(saver.save_if_changed(&file, now));
        // The edits after that are not saved yet; then everything is dropped
        // without `save_now` (a SIGKILL runs no destructors at all, so also
        // leak the saver's writer thread state by forgetting it after the
        // queue is flushed).
        saver.flush();
        std::mem::forget(saver);
        drop(first);
        let restored = hot_exit::read(&d).expect("session file");
        let st = start(fresh(&d), Some(restored), &Launch::default());
        assert_eq!(
            tab_texts(&st.windows[0].session),
            texts.map(|t| Some(t.to_string()))
        );
    }

    /// Prints how long a snapshot of 4 buffers of 10k lines takes.
    #[test]
    fn snapshot_of_four_big_buffers_is_fast() {
        use std::time::Instant;
        let (_t, d) = dirs();
        let big: String = (0..10_000)
            .map(|n| format!("let value_{n} = compute({n}, {n} * 2); // a comment\n"))
            .collect();
        let texts = [big.as_str(); 4];
        let st = start(
            fresh(&d),
            Some(SessionFile::new(vec![untitled(&texts)])),
            &Launch::default(),
        );
        let s = &st.windows[0].session;
        let mut best = std::time::Duration::MAX;
        let mut size = 0;
        for _ in 0..5 {
            let t = Instant::now();
            let file = SessionFile::new(vec![s.capture_window(true)]);
            let text = serde_json::to_string(&file).unwrap();
            best = best.min(t.elapsed());
            size = text.len();
        }
        eprintln!(
            "snapshot + serialize of 4 x 10k lines ({} KB): {best:?}",
            size / 1024
        );
        assert!(best.as_millis() < 500, "{best:?}");
    }

    #[test]
    fn no_previous_session_just_opens_the_arguments() {
        let (t, d) = dirs();
        let a = t.path().join("proj");
        std::fs::create_dir_all(&a).unwrap();
        let l = Launch::classify(std::slice::from_ref(&a), &[], &[]);
        let st = start(fresh(&d), None, &l);
        assert_eq!(st.windows.len(), 1);
        assert_eq!(st.windows[0].session.window().folders, [canon(&a)]);
    }
}
