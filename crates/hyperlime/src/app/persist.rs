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
use crate::startup::{self, Launch};
use crate::workspace::{Geometry, WindowSnapshot};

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
        let mut file = SessionFile::new(windows);
        file.focused = self
            .target_window()
            .map(|i| i.min(self.windows.len().saturating_sub(1)));
        file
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
        self.autosave.save_now(&file);
    }

    /// Saves the session if the debounce or the periodic timer ran out and
    /// something changed. The snapshot is taken here; the file is written on
    /// a background thread.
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
        if self.autosave.save_if_changed(&file, now) {
            app_event::log("session saved");
        }
    }

    /// Opens the windows of the last session and then what the command line
    /// asked for (see [`crate::startup`]); `first` is the session the app
    /// started with.
    pub(super) fn open_initial_windows(
        &mut self,
        el: &ActiveEventLoop,
        first: Session,
        restore: Option<SessionFile>,
        launch: &Launch,
    ) {
        let baseline = restore.clone();
        let st = startup::start(first, restore, launch);
        let mut focused_id = None;
        for (i, o) in st.windows.into_iter().enumerate() {
            let id = self.create_window(el, o.session, None, o.geometry);
            if i == st.focused {
                focused_id = Some(id);
            }
        }
        self.last_focused = focused_id.or(self.last_focused);
        self.sync_window_counts();
        // An untouched start leaves the previous session file alone; what
        // the command line changed is saved soon.
        match baseline {
            Some(b) => self.autosave.set_baseline(&b),
            None => {
                let file = self.snapshot_all();
                self.autosave.set_baseline(&file);
            }
        }
        if !launch.is_empty() {
            self.autosave.mark_changed(Instant::now());
        }
        // Requests the first session queued while it was built.
        for i in 0..self.windows.len() {
            self.after_input(el, i);
        }
    }
}
