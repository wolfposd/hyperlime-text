//! Hot exit: the state of every window, including unsaved buffers, saved to
//! `Local/Session.hyperlime_session` when the app quits and, so a force quit
//! or a crash loses next to nothing, about a second after every change (see
//! [`Autosaver`]). It is restored at the next start.
//!
//! The file is JSON: `{"version": 1, "windows": [WindowSnapshot, ...]}`, see
//! [`crate::workspace`]. It is written atomically (temp file + rename) on a
//! background thread, so a crash while saving leaves the previous session
//! intact.
//!
//! Settings: `hot_exit` (default `true`) keeps unsaved buffers and skips the
//! "save changes?" prompts when quitting; `remember_open_files` (default
//! `true`) reopens the files (but not unsaved text) of the last session.

use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::paths::DataDirs;
use crate::workspace::{VERSION, WindowSnapshot};

/// How often the session is checked regardless of changes (safety net).
pub const AUTOSAVE_INTERVAL: Duration = Duration::from_secs(30);

/// A session change is saved this long after the last change ...
pub const QUIET: Duration = Duration::from_secs(1);

/// ... but never later than this after the first unsaved change, however
/// long the typing goes on.
pub const MAX_WAIT: Duration = Duration::from_secs(2);

/// The session file.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionFile {
    /// Format version.
    pub version: u32,
    /// Index of the window that was focused last (it gets the files of the
    /// command line at the next start).
    pub focused: Option<usize>,
    /// One snapshot per window, in creation order.
    pub windows: Vec<WindowSnapshot>,
}

impl SessionFile {
    /// A session of `windows`.
    pub fn new(windows: Vec<WindowSnapshot>) -> SessionFile {
        SessionFile {
            version: VERSION,
            focused: None,
            windows,
        }
    }
}

/// Writes the session file (atomically) on the calling thread.
#[cfg(test)]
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

enum Msg {
    Write(String),
    Flush(mpsc::Sender<()>),
}

/// Writes the session file on a background thread (atomically), so the UI
/// thread only pays for taking the snapshot. Writes are applied in order
/// and a queue of several is collapsed to the newest.
#[derive(Debug)]
pub struct SessionWriter {
    tx: Option<mpsc::Sender<Msg>>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl SessionWriter {
    /// Starts the writer thread for the session file of `dirs`.
    pub fn spawn(dirs: DataDirs) -> SessionWriter {
        let (tx, rx) = mpsc::channel::<Msg>();
        let handle = std::thread::Builder::new()
            .name("session-writer".into())
            .spawn(move || {
                while let Ok(first) = rx.recv() {
                    let mut latest = None;
                    let mut acks = Vec::new();
                    let mut msg = Some(first);
                    while let Some(m) = msg {
                        match m {
                            Msg::Write(t) => latest = Some(t),
                            Msg::Flush(a) => acks.push(a),
                        }
                        msg = rx.try_recv().ok();
                    }
                    if let Some(t) = latest
                        && let Err(e) = write_text(&dirs, &t)
                    {
                        crate::app_event::log(&format!("cannot save session: {e}"));
                    }
                    for a in acks {
                        let _ = a.send(());
                    }
                }
            })
            .ok();
        SessionWriter {
            tx: handle.is_some().then_some(tx),
            handle,
        }
    }

    /// Queues `text` to be written; returns at once.
    pub fn submit(&self, text: String) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(Msg::Write(text));
        }
    }

    /// Waits until everything submitted so far is on disk.
    pub fn flush(&self) {
        if let Some(tx) = &self.tx {
            let (a, b) = mpsc::channel();
            if tx.send(Msg::Flush(a)).is_ok() {
                let _ = b.recv();
            }
        }
    }
}

impl Drop for SessionWriter {
    fn drop(&mut self) {
        self.tx = None;
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// Decides when to save the session. Anything that changes it calls
/// [`mark_changed`](Self::mark_changed); the session is then snapshotted
/// [`QUIET`] after the last change (at the latest [`MAX_WAIT`] after the
/// first one), and every `interval` regardless as a safety net. A snapshot
/// that equals the last saved one is not written again. The file write is
/// done by a [`SessionWriter`]. All times are passed in, so tests inject them.
#[derive(Debug)]
pub struct Autosaver {
    interval: Duration,
    last_text: Option<String>,
    next: Instant,
    first_change: Option<Instant>,
    last_change: Option<Instant>,
    writer: SessionWriter,
}

impl Autosaver {
    /// A saver for the session file of `dirs`; the periodic check is due
    /// `interval` after `now`.
    pub fn new(dirs: DataDirs, interval: Duration, now: Instant) -> Autosaver {
        Autosaver {
            interval,
            last_text: None,
            next: now + interval,
            first_change: None,
            last_change: None,
            writer: SessionWriter::spawn(dirs),
        }
    }

    /// Treats `file` as already saved (the state at start-up), so an
    /// untouched start does not overwrite the previous session.
    pub fn set_baseline(&mut self, file: &SessionFile) {
        self.last_text = serde_json::to_string(file).ok();
    }

    /// Something that is part of the session changed at `now`.
    pub fn mark_changed(&mut self, now: Instant) {
        self.first_change.get_or_insert(now);
        self.last_change = Some(now);
    }

    fn debounce_due(&self) -> Option<Instant> {
        let first = self.first_change?;
        let last = self.last_change.unwrap_or(first);
        Some((last + QUIET).min(first + MAX_WAIT))
    }

    /// True when a snapshot should be taken: the debounce ran out or the
    /// periodic timer did.
    pub fn due(&self, now: Instant) -> bool {
        now >= self.next_deadline()
    }

    /// When to look again.
    pub fn next_deadline(&self) -> Instant {
        self.debounce_due().map_or(self.next, |d| d.min(self.next))
    }

    /// Restarts the timers without saving.
    pub fn defer(&mut self, now: Instant) {
        self.next = now + self.interval;
        self.first_change = None;
        self.last_change = None;
    }

    /// Restarts the timers and queues `file` for writing if it differs from
    /// the last saved one. Returns whether a write was queued.
    pub fn save_if_changed(&mut self, file: &SessionFile, now: Instant) -> bool {
        self.defer(now);
        let Ok(text) = serde_json::to_string(file) else {
            return false;
        };
        if self.last_text.as_deref() == Some(text.as_str()) {
            return false;
        }
        self.writer.submit(text.clone());
        self.last_text = Some(text);
        true
    }

    /// Writes `file` now and waits for it (quit), after everything queued.
    pub fn save_now(&mut self, file: &SessionFile) {
        match serde_json::to_string(file) {
            Ok(text) => {
                self.writer.submit(text.clone());
                self.writer.flush();
                self.last_text = Some(text);
            }
            Err(e) => crate::app_event::log(&format!("cannot save session: {e}")),
        }
    }

    /// Waits until everything queued is on disk.
    pub fn flush(&self) {
        self.writer.flush();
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
    fn debounce_saves_after_quiet_and_at_most_max_wait_while_typing() {
        let t = tempfile::tempdir().unwrap();
        let dirs = DataDirs::at(t.path().join("data"));
        let t0 = Instant::now();
        let ms = Duration::from_millis;
        let mut a = Autosaver::new(dirs.clone(), Duration::from_secs(30), t0);
        a.set_baseline(&file(1));
        // Nothing changed: only the periodic timer.
        assert_eq!(a.next_deadline(), t0 + Duration::from_secs(30));
        assert!(!a.due(t0 + Duration::from_secs(29)));
        // One change: due QUIET later.
        a.mark_changed(t0);
        assert!(!a.due(t0 + ms(999)));
        assert!(a.due(t0 + QUIET));
        // More changes push it back, but never beyond MAX_WAIT.
        a.mark_changed(t0 + ms(800));
        assert_eq!(a.next_deadline(), t0 + ms(1800));
        a.mark_changed(t0 + ms(1700));
        assert_eq!(a.next_deadline(), t0 + MAX_WAIT);
        assert!(a.due(t0 + MAX_WAIT));
        // An unchanged snapshot is not written, and resets the debounce.
        assert!(!a.save_if_changed(&file(1), t0 + MAX_WAIT));
        assert_eq!(a.next_deadline(), t0 + MAX_WAIT + Duration::from_secs(30));
        a.flush();
        assert!(!dirs.session_file().exists());
        // A changed one is written in the background.
        a.mark_changed(t0 + Duration::from_secs(5));
        assert!(a.save_if_changed(&file(2), t0 + Duration::from_secs(7)));
        a.flush();
        assert_eq!(read(&dirs), Some(file(2)));
        // The periodic safety net fires without any change being marked.
        let later = t0 + Duration::from_secs(7 + 30);
        assert!(a.due(later));
        assert!(a.save_if_changed(&file(3), later));
        a.save_now(&file(4));
        assert_eq!(read(&dirs), Some(file(4)));
    }

    #[test]
    fn background_writes_are_ordered_atomic_and_flushed() {
        let t = tempfile::tempdir().unwrap();
        let dirs = DataDirs::at(t.path().join("data"));
        let w = SessionWriter::spawn(dirs.clone());
        for n in 1..=50 {
            w.submit(serde_json::to_string(&file(n)).unwrap());
            // Whatever a reader sees in between is a complete file.
            if let Ok(text) = std::fs::read_to_string(dirs.session_file()) {
                assert!(serde_json::from_str::<SessionFile>(&text).is_ok());
            }
        }
        w.flush();
        assert_eq!(read(&dirs), Some(file(50)));
        let names: Vec<_> = std::fs::read_dir(dirs.local())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["Session.hyperlime_session"]);
        // Dropping waits for queued writes.
        w.submit(serde_json::to_string(&file(7)).unwrap());
        drop(w);
        assert_eq!(read(&dirs), Some(file(7)));
    }
}
