//! Hot exit and workspaces at the application level: snapshot every window
//! on quit (and periodically), restore them at the next start, and save a
//! project window's workspace when it closes.

use std::time::Instant;

use winit::dpi::{LogicalPosition, LogicalSize};
use winit::event_loop::ActiveEventLoop;

use super::{App, WindowState};
use crate::app_event;
use crate::hot_exit::SessionFile;
use crate::session::Session;
use crate::workspace::{Geometry, WindowSnapshot};

/// Smallest window size a stored geometry may restore.
const MIN_RESTORED: f64 = 200.0;

impl WindowState {
    /// Where the window is, in logical pixels.
    fn geometry(&self) -> Option<Geometry> {
        let w = &self.gfx.window;
        let scale = w.scale_factor();
        let pos: LogicalPosition<f64> = w.outer_position().ok()?.to_logical(scale);
        let size: LogicalSize<f64> = w.inner_size().to_logical(scale);
        Some(Geometry {
            x: pos.x,
            y: pos.y,
            w: size.width,
            h: size.height,
        })
    }
}

/// A stored geometry that is worth restoring (sane size).
pub(super) fn usable(g: Option<Geometry>) -> Option<Geometry> {
    g.filter(|g| {
        g.w >= MIN_RESTORED
            && g.h >= MIN_RESTORED
            && [g.x, g.y, g.w, g.h].iter().all(|v| v.is_finite())
    })
}

impl App {
    /// Tells every window how many windows there are (closing the last one
    /// is a quit, which `hot_exit` does not prompt for).
    pub(super) fn sync_window_counts(&mut self) {
        let n = self.windows.len();
        for w in &mut self.windows {
            w.shell.session.set_window_count(n);
        }
    }

    /// True if anything of the windows is kept across runs.
    fn persist_enabled(&self) -> bool {
        self.windows
            .first()
            .is_some_and(|w| w.shell.session.persist_enabled())
    }

    /// The state of every window.
    fn snapshot_all(&mut self) -> SessionFile {
        let windows: Vec<WindowSnapshot> = self
            .windows
            .iter_mut()
            .map(|w| {
                let unsaved = w.shell.session.hot_exit_enabled();
                let mut snap = w.shell.capture_window(unsaved);
                snap.geometry = w.geometry();
                snap
            })
            .collect();
        SessionFile::new(windows)
    }

    /// Quit: saves the session file and every project window's workspace.
    pub(super) fn persist_all(&mut self) {
        for w in &mut self.windows {
            w.shell.session.save_workspace();
        }
        if !self.persist_enabled() {
            return;
        }
        let file = self.snapshot_all();
        if let Some(dirs) = self.windows.first().map(|w| w.shell.session.dirs().clone()) {
            self.autosave.save_now(&dirs, &file);
        }
    }

    /// Records the state at start-up as already saved, so an untouched start
    /// leaves the previous session file alone.
    pub(super) fn set_autosave_baseline(&mut self) {
        let file = self.snapshot_all();
        self.autosave.set_baseline(&file);
    }

    /// Saves the session if the timer ran out and something changed.
    pub(super) fn autosave_tick(&mut self, now: Instant) {
        if !self.autosave.due(now) || self.windows.is_empty() {
            return;
        }
        if !self.persist_enabled() {
            // Look again later (the setting may change).
            self.autosave.defer(now);
            return;
        }
        let file = self.snapshot_all();
        let dirs = self.windows[0].shell.session.dirs().clone();
        if self.autosave.save_if_changed(&dirs, &file, now) {
            app_event::log("session saved");
        }
    }

    /// Opens the windows of the last session (`first` is the one the app
    /// started with); with no stored session just `first`.
    pub(super) fn open_initial_windows(
        &mut self,
        el: &ActiveEventLoop,
        mut first: Session,
        restore: Option<SessionFile>,
    ) {
        let mut rest = Vec::new();
        let mut geometry = None;
        if let Some(file) = restore {
            let mut windows = file.windows.into_iter();
            if let Some(w0) = windows.next() {
                first.restore_window(&w0);
                geometry = usable(w0.geometry);
                rest = windows.collect();
            }
        }
        self.create_window(el, first, None, geometry);
        for snap in rest {
            match self.windows[0].shell.session.new_window_session() {
                Ok(mut s) => {
                    s.restore_window(&snap);
                    self.create_window(el, s, None, usable(snap.geometry));
                }
                Err(e) => app_event::log(&format!("restore window: {e}")),
            }
        }
        self.sync_window_counts();
        self.set_autosave_baseline();
        // Requests the first session queued while it was built (extra
        // project files on the command line).
        self.after_input(el, 0);
    }
}
