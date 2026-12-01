//! Hot exit: the state of every window, including unsaved buffers, saved to
//! `Local/Session.hyperlime_session` when the app quits (and periodically, so
//! a crash loses little) and restored at the next start.
//!
//! The file is JSON: `{"version": 1, "windows": [WindowSnapshot, ...]}`, see
//! [`crate::workspace`]. It is written atomically (temp file + rename), so a
//! crash while saving leaves the previous session intact.
//!
//! Settings: `hot_exit` (default `true`) keeps unsaved buffers and skips the
//! "save changes?" prompts when quitting; `remember_open_files` (default
//! `true`) reopens the files (but not unsaved text) of the last session.

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::paths::DataDirs;
use crate::workspace::{VERSION, WindowSnapshot};

/// How often the session is saved while something changed.
pub const AUTOSAVE_INTERVAL: Duration = Duration::from_secs(30);

/// The session file.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionFile {
    /// Format version.
    pub version: u32,
    /// One snapshot per window, in creation order.
    pub windows: Vec<WindowSnapshot>,
}

impl SessionFile {
    /// A session of `windows`.
    pub fn new(windows: Vec<WindowSnapshot>) -> SessionFile {
        SessionFile {
            version: VERSION,
            windows,
        }
    }
}

/// Writes the session file (atomically).
pub fn write(dirs: &DataDirs, file: &SessionFile) -> std::io::Result<()> {
    let text = serde_json::to_string(file).map_err(std::io::Error::other)?;
    write_text(dirs, &text)
}

fn write_text(dirs: &DataDirs, text: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(dirs.local())?;
    crate::document::atomic_write(&dirs.session_file(), text.as_bytes())
}

/// Reads the session file. `None` if there is none, it is unreadable or has
/// no windows (a broken file is logged and left alone).
pub fn read(dirs: &DataDirs) -> Option<SessionFile> {
    let path = dirs.session_file();
    let text = std::fs::read_to_string(&path).ok()?;
    match serde_json::from_str::<SessionFile>(&text) {
        Ok(f) if !f.windows.is_empty() => Some(f),
        Ok(_) => None,
        Err(e) => {
            crate::app_event::log(&format!("session file {}: {e}", path.display()));
            None
        }
    }
}

/// Decides when to save the session: every [`AUTOSAVE_INTERVAL`], and only if
/// the state differs from what was saved last.
#[derive(Debug)]
pub struct Autosaver {
    interval: Duration,
    last_text: Option<String>,
    next: Instant,
}

impl Autosaver {
    /// A saver that is due `interval` after `now`.
    pub fn new(interval: Duration, now: Instant) -> Autosaver {
        Autosaver {
            interval,
            last_text: None,
            next: now + interval,
        }
    }

    /// Treats `file` as already saved (the state at start-up), so an
    /// untouched start does not overwrite the previous session.
    pub fn set_baseline(&mut self, file: &SessionFile) {
        self.last_text = serde_json::to_string(file).ok();
    }

    /// True when the timer ran out.
    pub fn due(&self, now: Instant) -> bool {
        now >= self.next
    }

    /// When to look again.
    pub fn next_deadline(&self) -> Instant {
        self.next
    }

    /// Restarts the timer without saving.
    pub fn defer(&mut self, now: Instant) {
        self.next = now + self.interval;
    }

    /// Restarts the timer and writes `file` if it changed. Returns whether
    /// a file was written.
    pub fn save_if_changed(&mut self, dirs: &DataDirs, file: &SessionFile, now: Instant) -> bool {
        self.next = now + self.interval;
        let Ok(text) = serde_json::to_string(file) else {
            return false;
        };
        if self.last_text.as_deref() == Some(text.as_str()) {
            return false;
        }
        match write_text(dirs, &text) {
            Ok(()) => {
                self.last_text = Some(text);
                true
            }
            Err(e) => {
                crate::app_event::log(&format!("cannot save session: {e}"));
                false
            }
        }
    }

    /// Writes `file` now (quit) and remembers it.
    pub fn save_now(&mut self, dirs: &DataDirs, file: &SessionFile) {
        match write(dirs, file) {
            Ok(()) => self.last_text = serde_json::to_string(file).ok(),
            Err(e) => crate::app_event::log(&format!("cannot save session: {e}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(n: usize) -> SessionFile {
        SessionFile::new(vec![
            WindowSnapshot {
                folders: vec!["/a".into()],
                ..WindowSnapshot::default()
            };
            n
        ])
    }

    #[test]
    fn write_read_round_trip_is_atomic_and_missing_is_none() {
        let t = tempfile::tempdir().unwrap();
        let dirs = DataDirs::at(t.path().join("data"));
        assert!(read(&dirs).is_none());
        write(&dirs, &file(2)).unwrap();
        assert_eq!(read(&dirs), Some(file(2)));
        assert!(
            dirs.session_file()
                .ends_with("Local/Session.hyperlime_session")
        );
        // No temp file is left behind, and a rewrite replaces the content.
        write(&dirs, &file(1)).unwrap();
        assert_eq!(read(&dirs), Some(file(1)));
        let names: Vec<_> = std::fs::read_dir(dirs.local())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["Session.hyperlime_session"]);
    }

    #[test]
    fn broken_or_empty_session_is_ignored_and_kept() {
        let t = tempfile::tempdir().unwrap();
        let dirs = DataDirs::at(t.path().join("data"));
        std::fs::create_dir_all(dirs.local()).unwrap();
        std::fs::write(dirs.session_file(), "{ not json").unwrap();
        assert!(read(&dirs).is_none());
        assert_eq!(
            std::fs::read_to_string(dirs.session_file()).unwrap(),
            "{ not json"
        );
        write(&dirs, &SessionFile::new(vec![])).unwrap();
        assert!(read(&dirs).is_none());
    }

    #[test]
    fn autosave_is_periodic_and_only_when_changed() {
        let t = tempfile::tempdir().unwrap();
        let dirs = DataDirs::at(t.path().join("data"));
        let t0 = Instant::now();
        let mut a = Autosaver::new(Duration::from_secs(30), t0);
        assert!(!a.due(t0 + Duration::from_secs(29)));
        assert!(a.due(t0 + Duration::from_secs(30)));
        a.set_baseline(&file(1));
        // Unchanged since the baseline: nothing is written.
        let t1 = t0 + Duration::from_secs(30);
        assert!(!a.save_if_changed(&dirs, &file(1), t1));
        assert!(!dirs.session_file().exists());
        assert_eq!(a.next_deadline(), t1 + Duration::from_secs(30));
        // Changed: written; same again: not.
        let t2 = t1 + Duration::from_secs(30);
        assert!(a.save_if_changed(&dirs, &file(2), t2));
        assert_eq!(read(&dirs), Some(file(2)));
        assert!(!a.save_if_changed(&dirs, &file(2), t2 + Duration::from_secs(30)));
        a.save_now(&dirs, &file(3));
        assert_eq!(read(&dirs), Some(file(3)));
    }
}
