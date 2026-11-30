//! Debounced file watching for hot reload.

use hl_resources::{PackageRoots, Platform};
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher as _};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

const EXT: &str = ".sublime-settings";

/// The base settings name of a `.sublime-settings` path (platform suffix
/// removed): `Preferences (OSX).sublime-settings` gives `Preferences`.
/// Returns `None` for other files.
pub fn settings_name(path: &Path) -> Option<String> {
    let file = path.file_name()?.to_str()?;
    let stem = file.strip_suffix(EXT)?;
    for p in [Platform::Osx, Platform::Windows, Platform::Linux] {
        if let Some(s) = stem.strip_suffix(&format!(" ({})", p.name())) {
            return Some(s.to_owned());
        }
    }
    Some(stem.to_owned())
}

/// Watches directories for changes to `.sublime-settings` files.
///
/// Events are debounced: [`Watcher::poll`] only reports a path set once no new
/// event has arrived for the debounce interval (default 100 ms). Directories
/// are watched non-recursively (settings live at package roots), so packages
/// created after the watcher started are not covered until it is recreated.
#[derive(Debug)]
pub struct Watcher {
    _inner: RecommendedWatcher,
    rx: Receiver<notify::Result<Event>>,
    pending: BTreeSet<PathBuf>,
    last_event: Option<Instant>,
    debounce: Duration,
}

impl Watcher {
    /// Watches exactly `dirs` (non-recursively) with the given debounce.
    pub fn new<I>(dirs: I, debounce: Duration) -> notify::Result<Watcher>
    where
        I: IntoIterator<Item = PathBuf>,
    {
        let (tx, rx) = channel();
        let mut inner = notify::recommended_watcher(move |ev| {
            let _ = tx.send(ev);
        })?;
        for d in dirs {
            inner.watch(&d, RecursiveMode::NonRecursive)?;
        }
        Ok(Watcher {
            _inner: inner,
            rx,
            pending: BTreeSet::new(),
            last_event: None,
            debounce,
        })
    }

    /// Watches the loose package directories of `roots` (the `Packages`
    /// directory itself and each package folder in it, which includes
    /// `User`) with a 100 ms debounce. Missing directories are skipped.
    pub fn for_roots(roots: &PackageRoots) -> notify::Result<Watcher> {
        let mut dirs = Vec::new();
        if let Some(p) = &roots.packages {
            if let Ok(rd) = std::fs::read_dir(p) {
                for e in rd.flatten() {
                    if e.path().is_dir() {
                        dirs.push(e.path());
                    }
                }
            }
            if p.is_dir() {
                dirs.push(p.clone());
            }
        }
        Watcher::new(dirs, Duration::from_millis(100))
    }

    /// Non-blocking. Returns the settings files changed since the last call
    /// once the debounce interval has elapsed with no further events;
    /// otherwise an empty list. Intended for a UI tick.
    pub fn poll(&mut self) -> Vec<PathBuf> {
        while let Ok(ev) = self.rx.try_recv() {
            let Ok(ev) = ev else { continue };
            if matches!(ev.kind, EventKind::Access(_)) {
                continue;
            }
            for p in ev.paths {
                if settings_name(&p).is_some() {
                    self.pending.insert(p);
                    self.last_event = Some(Instant::now());
                }
            }
        }
        match self.last_event {
            Some(t) if t.elapsed() >= self.debounce && !self.pending.is_empty() => {
                self.last_event = None;
                std::mem::take(&mut self.pending).into_iter().collect()
            }
            _ => Vec::new(),
        }
    }

    /// Blocks (polling) for up to `timeout` until a debounced change set is
    /// available; returns an empty list on timeout.
    pub fn wait(&mut self, timeout: Duration) -> Vec<PathBuf> {
        let start = Instant::now();
        loop {
            let v = self.poll();
            if !v.is_empty() || start.elapsed() >= timeout {
                return v;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}
