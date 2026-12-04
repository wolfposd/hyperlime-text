//! The project symbol index: definitions and references of every file in
//! the window's folders, for Goto Symbol in Project, Goto Definition, Goto
//! Reference and the plugin API (`window.symbol_locations` & co.).
//!
//! # Design
//!
//! * A worker thread per window walks the folders with the Goto Anything
//!   filter (`folder_exclude_patterns`, `file_exclude_patterns`,
//!   `binary_file_patterns`, `.gitignore`) plus `index_exclude_patterns`,
//!   and indexes each file with its syntax: one parse yields the
//!   `showInIndexedSymbolList` definitions and the
//!   `showInIndexedReferenceList` references (see
//!   [`hl_syntax::Highlighter::symbols_for_lists`]). Files larger than
//!   [`MAX_FILE_BYTES`] or not valid UTF-8 are skipped.
//! * Entries remember the file's modification time and size; a rescan only
//!   re-reads files whose stamp changed. A file saved in the editor is
//!   re-indexed at once.
//! * The folders are watched (`notify`, recursively): changes made outside
//!   the editor arrive as events, debounced for [`CHANGE_DEBOUNCE`]. A
//!   changed indexed file is re-indexed, a new file that a scan would list
//!   ([`FileFilter::lists`]: exclude patterns, hidden names, `.gitignore`)
//!   is indexed, a deleted file or folder is forgotten, and a new folder
//!   triggers a (stamp-based) rescan; events in excluded places (`.git`,
//!   ignored build output) cost nothing more. A periodic rescan remains as
//!   a safety net: every [`RESCAN_WATCHED`] while watching, every
//!   [`RESCAN_EVERY`] when the watcher could not start (e.g. the inotify
//!   watch limit).
//! * With the `index_cache` setting (on by default) the index is kept in
//!   `Cache/Symbol Index/<folders hash>.json` and loaded when the window
//!   opens, so a restart only re-reads the files that changed meanwhile.
//!   It is written when the worker goes idle after changes.
//! * Lookups never wait for the worker: they read whatever is indexed so
//!   far (the window merges in its open files, see `Session`).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant, UNIX_EPOCH};

use hl_buffer::Buffer;
use hl_syntax::{ColorScheme, Highlighter, Symbol, SymbolKind, SymbolList, Syntaxes};
use serde::{Deserialize, Serialize};

use crate::files::{FileFilter, list_files};

/// Files larger than this are not indexed.
pub const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;
/// At most this many files are indexed per window.
pub const MAX_FILES: usize = 100_000;
/// How often the worker rescans the folders when they cannot be watched.
pub const RESCAN_EVERY: Duration = Duration::from_secs(60);
/// How often it rescans them while watching (a safety net for missed
/// events).
pub const RESCAN_WATCHED: Duration = Duration::from_secs(600);
/// File events are handled once none arrived for this long.
pub const CHANGE_DEBOUNCE: Duration = Duration::from_millis(200);
/// Bumped when the cache format or the indexing rules change.
const CACHE_VERSION: u32 = 1;
/// Messages are looked at every this many indexed files during a scan.
const POLL_EVERY: usize = 32;
/// The window is woken at most this often for progress during a scan.
const WAKE_EVERY: Duration = Duration::from_millis(250);

/// Wakes the window's event loop (the session's wake callback).
pub type Wake = Arc<dyn Fn() + Send + Sync>;

/// One indexed symbol or reference.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// The (transformed) name.
    pub name: String,
    /// 0-based row of its start.
    pub row: usize,
    /// 0-based column (chars) of its start.
    pub col: usize,
    /// The kind (`function`, `class`, ...), for definitions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
}

/// The index of one file.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileIndex {
    /// Modification time (ns since the epoch) when indexed.
    pub mtime: u128,
    /// Size in bytes when indexed.
    pub size: u64,
    /// The syntax's name (empty: no syntax, nothing indexed).
    pub syntax: String,
    /// Definitions (`showInIndexedSymbolList`).
    pub symbols: Vec<Entry>,
    /// References (`showInIndexedReferenceList`).
    pub references: Vec<Entry>,
}

/// Definitions or references.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Which {
    /// Where symbols are defined.
    Definitions,
    /// Where they are used.
    References,
}

/// A symbol (or reference) found somewhere.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Location {
    /// The file.
    pub path: PathBuf,
    /// The name.
    pub name: String,
    /// 0-based row and column (chars).
    pub row: usize,
    pub col: usize,
    /// The kind name, for definitions.
    pub kind: Option<String>,
    /// The file's syntax name.
    pub syntax: String,
    /// The open tab it was found in, when it came from an open file (then
    /// `path` may be empty: an unsaved file).
    pub doc: Option<u64>,
}

/// The indexed files and the name lookup tables.
#[derive(Debug, Default)]
pub struct IndexData {
    files: BTreeMap<PathBuf, FileIndex>,
    defs: HashMap<String, HashSet<PathBuf>>,
    refs: HashMap<String, HashSet<PathBuf>>,
}

impl IndexData {
    fn unlink(&mut self, path: &Path) {
        let Some(old) = self.files.get(path) else {
            return;
        };
        for (entries, map) in [
            (&old.symbols, &mut self.defs),
            (&old.references, &mut self.refs),
        ] {
            for e in entries {
                if let Some(set) = map.get_mut(&e.name) {
                    set.remove(path);
                    if set.is_empty() {
                        map.remove(&e.name);
                    }
                }
            }
        }
    }

    /// Stores (or replaces) the index of `path`.
    pub fn set_file(&mut self, path: PathBuf, fi: FileIndex) {
        self.unlink(&path);
        for e in &fi.symbols {
            self.defs
                .entry(e.name.clone())
                .or_default()
                .insert(path.clone());
        }
        for e in &fi.references {
            self.refs
                .entry(e.name.clone())
                .or_default()
                .insert(path.clone());
        }
        self.files.insert(path, fi);
    }

    /// Forgets `path`.
    pub fn remove_file(&mut self, path: &Path) {
        self.unlink(path);
        self.files.remove(path);
    }

    /// The index of `path`, if indexed.
    pub fn file(&self, path: &Path) -> Option<&FileIndex> {
        self.files.get(path)
    }

    /// Number of indexed files.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn file_count(&self) -> usize {
        self.files.len()
    }

    /// Every location of `name`, sorted by path and position.
    pub fn lookup(&self, name: &str, which: Which) -> Vec<Location> {
        let map = match which {
            Which::Definitions => &self.defs,
            Which::References => &self.refs,
        };
        let Some(paths) = map.get(name) else {
            return Vec::new();
        };
        let mut paths: Vec<&PathBuf> = paths.iter().collect();
        paths.sort();
        let mut out = Vec::new();
        for p in paths {
            let fi = &self.files[p];
            let entries = match which {
                Which::Definitions => &fi.symbols,
                Which::References => &fi.references,
            };
            out.extend(
                entries
                    .iter()
                    .filter(|e| e.name == name)
                    .map(|e| location(p, fi, e)),
            );
        }
        out
    }

    /// Every definition of the project, sorted by path and position.
    pub fn all_symbols(&self) -> Vec<Location> {
        self.files
            .iter()
            .flat_map(|(p, fi)| fi.symbols.iter().map(move |e| location(p, fi, e)))
            .collect()
    }
}

fn location(path: &Path, fi: &FileIndex, e: &Entry) -> Location {
    Location {
        path: path.to_path_buf(),
        name: e.name.clone(),
        row: e.row,
        col: e.col,
        kind: e.kind.clone(),
        syntax: fi.syntax.clone(),
        doc: None,
    }
}

/// The name of a symbol kind (`function`, `class`, ...).
pub fn kind_name(k: SymbolKind) -> &'static str {
    match k {
        SymbolKind::Function => "function",
        SymbolKind::Class => "class",
        SymbolKind::Struct => "struct",
        SymbolKind::Enum => "enum",
        SymbolKind::Trait => "trait",
        SymbolKind::Module => "module",
        SymbolKind::Type => "type",
        SymbolKind::Constant => "constant",
        SymbolKind::Section => "section",
    }
}

/// What to index and where to keep it.
#[derive(Clone, Debug)]
pub struct Config {
    /// The window's folders.
    pub roots: Vec<PathBuf>,
    /// Which files (Goto Anything's filter plus `index_exclude_patterns`):
    /// one per root (a project folder adds its own patterns), or a single
    /// one for every root.
    pub filters: Vec<FileFilter>,
    /// The cache file (`None`: `index_cache` is off).
    pub cache_file: Option<PathBuf>,
}

impl Config {
    /// The filter of root `i`.
    fn filter(&self, i: usize) -> FileFilter {
        self.filters
            .get(i)
            .or(self.filters.last())
            .cloned()
            .unwrap_or_default()
    }

    fn signature(&self) -> String {
        format!("{self:?}")
    }

    /// The index's own folder (where the cache file goes), as given and
    /// with symlinks resolved: the watcher reports real paths, and the data
    /// folder may be reached through a link (`/tmp` -> `/private/tmp` on
    /// macOS). Created if missing, so it can be resolved.
    fn own_dirs(&self) -> Vec<PathBuf> {
        let Some(dir) = self.cache_file.as_deref().and_then(Path::parent) else {
            return Vec::new();
        };
        let _ = std::fs::create_dir_all(dir);
        let mut dirs = vec![dir.to_path_buf()];
        if let Ok(real) = std::fs::canonicalize(dir)
            && real != dir
        {
            dirs.push(real);
        }
        dirs
    }
}

/// The cache file for `roots` under `cache_dir`: one per folder set.
pub fn cache_file_for(cache_dir: &Path, roots: &[PathBuf]) -> PathBuf {
    // FNV-1a: stable across runs and Rust versions.
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut sorted: Vec<&PathBuf> = roots.iter().collect();
    sorted.sort();
    for r in sorted {
        for b in r.to_string_lossy().bytes().chain([0]) {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    }
    cache_dir
        .join("Symbol Index")
        .join(format!("{h:016x}.json"))
}

#[derive(Serialize, Deserialize)]
struct CacheFile {
    version: u32,
    roots: Vec<PathBuf>,
    files: Vec<(PathBuf, FileIndex)>,
}

enum Msg {
    Configure(Config),
    Saved(PathBuf),
    /// Forget everything (and the cache file) and index again.
    Rebuild,
    /// Paths the folder watcher reported (not counted by `wait_idle`).
    Changed(Vec<PathBuf>),
    /// The window closed.
    Shutdown,
}

/// The window's handle on its index (see the [module docs](self)).
pub struct SymbolIndex {
    tx: Sender<Msg>,
    data: Arc<RwLock<IndexData>>,
    signature: Option<String>,
    progress: Arc<std::sync::Mutex<Option<(usize, usize)>>>,
    /// Messages sent / handled, for [`wait_idle`](Self::wait_idle).
    sent: u64,
    #[cfg_attr(not(test), allow(dead_code))]
    handled: Arc<AtomicU64>,
}

impl std::fmt::Debug for SymbolIndex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SymbolIndex")
            .field("signature", &self.signature)
            .finish_non_exhaustive()
    }
}

impl SymbolIndex {
    /// Starts the worker; nothing is indexed until
    /// [`configure`](Self::configure). `wake` is called when indexing
    /// progress changes (to redraw the status bar).
    pub fn new(syntaxes: Syntaxes, wake: Option<Wake>) -> SymbolIndex {
        let (tx, rx) = mpsc::channel();
        let data = Arc::new(RwLock::new(IndexData::default()));
        let handled = Arc::new(AtomicU64::new(0));
        let progress = Arc::new(std::sync::Mutex::new(None));
        let worker = Worker {
            self_tx: tx.clone(),
            watcher: None,
            changed: HashSet::new(),
            change_deadline: None,
            rx,
            progress: progress.clone(),
            wake,
            last_wake: Instant::now(),
            data: data.clone(),
            handled: handled.clone(),
            syntaxes,
            config: None,
            dirty: false,
            queue: Vec::new(),
            own_dirs: Vec::new(),
        };
        let spawned = std::thread::Builder::new()
            .name("hl-symbol-index".into())
            .spawn(move || worker.run());
        if let Err(e) = spawned {
            crate::app_event::log(&format!("symbol index thread: {e}"));
        }
        SymbolIndex {
            tx,
            data,
            progress,
            signature: None,
            sent: 0,
            handled,
        }
    }

    fn send(&mut self, m: Msg) {
        if self.tx.send(m).is_ok() {
            self.sent += 1;
        }
    }

    /// Points the index at `config` (no-op when nothing changed).
    pub fn configure(&mut self, config: Config) {
        let sig = config.signature();
        if self.signature.as_deref() == Some(sig.as_str()) {
            return;
        }
        self.signature = Some(sig);
        self.send(Msg::Configure(config));
    }

    /// `path` was saved: re-index it (if it is in the folders).
    pub fn saved(&mut self, path: &Path) {
        self.send(Msg::Saved(path.to_path_buf()));
    }

    /// Drops the index and its cache file and indexes everything again
    /// (`rebuild_index`).
    pub fn rebuild(&mut self) {
        self.send(Msg::Rebuild);
    }

    /// Locations of `name` indexed so far.
    pub fn lookup(&self, name: &str, which: Which) -> Vec<Location> {
        self.data
            .read()
            .map(|d| d.lookup(name, which))
            .unwrap_or_default()
    }

    /// Every definition indexed so far.
    pub fn all_symbols(&self) -> Vec<Location> {
        self.data
            .read()
            .map(|d| d.all_symbols())
            .unwrap_or_default()
    }

    /// `(indexed, to index)` while files are being (re-)indexed; `None`
    /// when nothing is (a rescan that finds no changes shows nothing).
    pub fn progress(&self) -> Option<(usize, usize)> {
        self.progress.lock().ok().and_then(|p| *p)
    }

    /// Sets the progress (tests of the status bar).
    #[cfg(test)]
    pub fn set_progress(&self, p: Option<(usize, usize)>) {
        if let Ok(mut g) = self.progress.lock() {
            *g = p;
        }
    }

    /// Number of indexed files.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn file_count(&self) -> usize {
        self.data.read().map(|d| d.file_count()).unwrap_or(0)
    }

    /// True once the worker handled everything sent so far.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn is_idle(&self) -> bool {
        self.handled.load(Ordering::SeqCst) >= self.sent
    }

    /// Waits until [`is_idle`](Self::is_idle) or `timeout` (tests and the
    /// snapshot mode).
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn wait_idle(&self, timeout: Duration) -> bool {
        let end = Instant::now() + timeout;
        while !self.is_idle() {
            if Instant::now() >= end {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        true
    }
}

impl Drop for SymbolIndex {
    fn drop(&mut self) {
        // The watcher's callback holds a sender too, so the channel does
        // not disconnect by itself.
        let _ = self.tx.send(Msg::Shutdown);
    }
}

struct Worker {
    /// For the folder watcher's callback.
    self_tx: Sender<Msg>,
    /// Watches the folders (kept alive while configured).
    watcher: Option<notify::RecommendedWatcher>,
    /// Watcher paths waiting for the debounce, and when it ends.
    changed: HashSet<PathBuf>,
    change_deadline: Option<Instant>,
    rx: Receiver<Msg>,
    /// `(indexed, to index)` while a scan indexes changed files.
    progress: Arc<std::sync::Mutex<Option<(usize, usize)>>>,
    wake: Option<Wake>,
    last_wake: Instant,
    data: Arc<RwLock<IndexData>>,
    handled: Arc<AtomicU64>,
    syntaxes: Syntaxes,
    config: Option<Config>,
    /// Changed since the cache was last written.
    dirty: bool,
    /// Messages taken from the channel during a scan, handled next.
    queue: Vec<Msg>,
    /// The cache folder ([`Config::own_dirs`]): never indexed.
    own_dirs: Vec<PathBuf>,
}

impl Worker {
    fn run(mut self) {
        loop {
            let msg = if !self.queue.is_empty() {
                self.queue.remove(0)
            } else {
                let rescan = if self.watcher.is_some() {
                    RESCAN_WATCHED
                } else {
                    RESCAN_EVERY
                };
                let timeout = self
                    .change_deadline
                    .map_or(rescan, |d| d.saturating_duration_since(Instant::now()));
                match self.rx.recv_timeout(timeout) {
                    Ok(m) => m,
                    Err(RecvTimeoutError::Timeout) => {
                        if self.change_deadline.is_some_and(|d| Instant::now() >= d) {
                            self.change_deadline = None;
                            let paths: Vec<PathBuf> = self.changed.drain().collect();
                            self.apply_changes(paths);
                        } else if self.config.is_some() {
                            self.scan();
                        }
                        self.write_cache_if_idle();
                        continue;
                    }
                    Err(RecvTimeoutError::Disconnected) => {
                        self.write_cache();
                        return;
                    }
                }
            };
            match msg {
                Msg::Changed(paths) => {
                    // Debounced: handled once the events stop.
                    self.changed.extend(paths);
                    self.change_deadline = Some(Instant::now() + CHANGE_DEBOUNCE);
                }
                Msg::Shutdown => {
                    self.watcher = None;
                    self.write_cache();
                    return;
                }
                msg => {
                    self.handle(msg);
                    // Counted once its cache write is done too, so
                    // `wait_idle` means "nothing left to do".
                    self.write_cache_if_idle();
                    self.handled.fetch_add(1, Ordering::SeqCst);
                }
            }
        }
    }

    /// Watches `roots` recursively; events come back as [`Msg::Changed`].
    fn watch(&mut self, roots: &[PathBuf]) {
        use notify::{EventKind, RecursiveMode, Watcher as _};
        self.watcher = None;
        let tx = self.self_tx.clone();
        let made = notify::recommended_watcher(move |ev: notify::Result<notify::Event>| {
            let Ok(ev) = ev else { return };
            if matches!(ev.kind, EventKind::Access(_)) || ev.paths.is_empty() {
                return;
            }
            let _ = tx.send(Msg::Changed(ev.paths));
        });
        let mut w = match made {
            Ok(w) => w,
            Err(e) => {
                crate::app_event::log(&format!("symbol index: cannot watch folders: {e}"));
                return;
            }
        };
        for r in roots {
            if let Err(e) = w.watch(r, RecursiveMode::Recursive) {
                crate::app_event::log(&format!("symbol index: cannot watch {}: {e}", r.display()));
                return;
            }
        }
        self.watcher = Some(w);
    }

    /// Handles a debounced batch of watcher paths (see the module docs).
    fn apply_changes(&mut self, paths: Vec<PathBuf>) {
        let Some(cfg) = self.config.clone() else {
            return;
        };
        let mut rescan = false;
        for p in paths {
            if self.is_own(&p) {
                continue;
            }
            let Some(i) = cfg.roots.iter().position(|r| p.starts_with(r)) else {
                continue;
            };
            let root = &cfg.roots[i];
            let filter = cfg.filter(i);
            let known = self.data.read().is_ok_and(|d| d.files.contains_key(&p));
            match std::fs::metadata(&p) {
                Ok(m) if m.is_file() => {
                    if known || filter.lists(root, &p) {
                        self.update(&p);
                    }
                }
                Ok(m) if m.is_dir() => {
                    // A new or renamed folder: let a scan sort it out, unless
                    // it is somewhere a scan would not look anyway.
                    if p == *root || filter.lists(root, &p.join("x")) {
                        rescan = true;
                    }
                }
                Ok(_) => {}
                Err(_) => {
                    // Gone: the file, or every file below a gone folder.
                    let gone: Vec<PathBuf> = self
                        .data
                        .read()
                        .map(|d| {
                            d.files
                                .keys()
                                .filter(|f| f.starts_with(&p))
                                .cloned()
                                .collect()
                        })
                        .unwrap_or_default();
                    if !gone.is_empty()
                        && let Ok(mut d) = self.data.write()
                    {
                        for f in &gone {
                            d.remove_file(f);
                        }
                        self.dirty = true;
                    }
                }
            }
        }
        if rescan {
            self.scan();
        }
    }

    fn handle(&mut self, msg: Msg) {
        match msg {
            Msg::Configure(c) => {
                // A different folder set: start over (from its cache).
                let same_roots = self.config.as_ref().is_some_and(|o| o.roots == c.roots);
                if !same_roots {
                    self.write_cache();
                    if let Ok(mut d) = self.data.write() {
                        *d = IndexData::default();
                    }
                    self.dirty = false;
                    if let Some(f) = &c.cache_file {
                        self.load_cache(f, &c.roots);
                    }
                    self.changed.clear();
                    self.change_deadline = None;
                    self.watch(&c.roots);
                }
                self.own_dirs = c.own_dirs();
                self.config = Some(c);
                self.scan();
            }
            Msg::Rebuild => {
                if let Ok(mut d) = self.data.write() {
                    *d = IndexData::default();
                }
                if let Some(f) = self.config.as_ref().and_then(|c| c.cache_file.as_ref()) {
                    let _ = std::fs::remove_file(f);
                }
                self.dirty = true;
                self.scan();
            }
            // Handled in `run`.
            Msg::Changed(_) | Msg::Shutdown => {}
            Msg::Saved(p) => {
                let Some(cfg) = &self.config else { return };
                if !cfg.roots.iter().any(|r| p.starts_with(r)) || self.is_own(&p) {
                    return;
                }
                self.update(&p);
            }
        }
    }

    /// True for the index's own files (the cache folder and the temporary
    /// files written there). They are never indexed: with the cache inside
    /// a watched folder (the data folder opened as a project), each cache
    /// write would be indexed and make the next one, forever.
    fn is_own(&self, path: &Path) -> bool {
        self.own_dirs.iter().any(|d| path.starts_with(d))
    }

    /// True when `Configure` or `Shutdown` is waiting: the scan in
    /// progress is moot.
    fn poll_messages(&mut self) -> bool {
        while let Ok(m) = self.rx.try_recv() {
            self.queue.push(m);
        }
        self.queue
            .iter()
            .any(|m| matches!(m, Msg::Configure(_) | Msg::Shutdown))
    }

    /// Walks the folders: indexes new and changed files, forgets gone ones.
    fn scan(&mut self) {
        let Some(cfg) = self.config.clone() else {
            return;
        };
        let mut files: Vec<PathBuf> = Vec::new();
        for (i, root) in cfg.roots.iter().enumerate() {
            let left = MAX_FILES.saturating_sub(files.len());
            files.extend(list_files(std::slice::from_ref(root), left, &cfg.filter(i)));
        }
        files.retain(|p| !self.is_own(p));
        let mut seen: HashSet<PathBuf> = HashSet::with_capacity(files.len());
        // First the cheap part: which files changed.
        let mut todo: Vec<(PathBuf, (u128, u64))> = Vec::new();
        for (i, path) in files.into_iter().enumerate() {
            if i % (POLL_EVERY * 16) == 0 && self.poll_messages() {
                return;
            }
            if let Some(stamp) = self.stale_stamp(&path) {
                todo.push((path.clone(), stamp));
            }
            seen.insert(path);
        }
        // Then index those, with progress for the status bar.
        let total = todo.len();
        if total > 0 {
            self.report(Some((0, total)), true);
        }
        for (i, (path, stamp)) in todo.into_iter().enumerate() {
            if i % POLL_EVERY == 0 && self.poll_messages() {
                self.report(None, true);
                return;
            }
            self.index(&path, stamp);
            self.report(Some((i + 1, total)), false);
        }
        if total > 0 {
            self.report(None, true);
        }
        let gone: Vec<PathBuf> = self
            .data
            .read()
            .map(|d| {
                d.files
                    .keys()
                    .filter(|p| !seen.contains(*p))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        if !gone.is_empty()
            && let Ok(mut d) = self.data.write()
        {
            for p in &gone {
                d.remove_file(p);
            }
            self.dirty = true;
        }
    }

    /// Indexes `path` if its stamp changed (or forgets it if it is gone or
    /// too big).
    /// `(mtime, size)` of `path` if it needs (re-)indexing; `None` if it is
    /// up to date, or gone / too big (then it is forgotten).
    fn stale_stamp(&mut self, path: &Path) -> Option<(u128, u64)> {
        let meta = std::fs::metadata(path).ok().filter(|m| m.is_file());
        let Some(meta) = meta.filter(|m| m.len() <= MAX_FILE_BYTES) else {
            if let Ok(mut d) = self.data.write()
                && d.files.contains_key(path)
            {
                d.remove_file(path);
                self.dirty = true;
            }
            return None;
        };
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos());
        let unchanged = self.data.read().is_ok_and(|d| {
            d.file(path)
                .is_some_and(|f| f.mtime == mtime && f.size == meta.len())
        });
        (!unchanged).then_some((mtime, meta.len()))
    }

    fn index(&mut self, path: &Path, (mtime, size): (u128, u64)) {
        let fi = index_file(&self.syntaxes, path, mtime, size);
        if let Ok(mut d) = self.data.write() {
            d.set_file(path.to_path_buf(), fi);
        }
        self.dirty = true;
    }

    /// Indexes `path` if its stamp changed (or forgets it if it is gone or
    /// too big).
    fn update(&mut self, path: &Path) {
        if let Some(stamp) = self.stale_stamp(path) {
            self.index(path, stamp);
        }
    }

    /// Publishes scan progress and wakes the window (at most every
    /// [`WAKE_EVERY`] unless `force`).
    fn report(&mut self, progress: Option<(usize, usize)>, force: bool) {
        if let Ok(mut p) = self.progress.lock() {
            *p = progress;
        }
        if force || self.last_wake.elapsed() >= WAKE_EVERY {
            self.last_wake = Instant::now();
            if let Some(w) = &self.wake {
                w();
            }
        }
    }

    fn load_cache(&mut self, file: &Path, roots: &[PathBuf]) {
        let Ok(bytes) = std::fs::read(file) else {
            return;
        };
        let Ok(cache) = serde_json::from_slice::<CacheFile>(&bytes) else {
            crate::app_event::log(&format!(
                "symbol index: unreadable cache {}",
                file.display()
            ));
            return;
        };
        if cache.version != CACHE_VERSION || cache.roots != roots {
            return;
        }
        if let Ok(mut d) = self.data.write() {
            for (p, fi) in cache.files {
                d.set_file(p, fi);
            }
        }
    }

    fn write_cache_if_idle(&mut self) {
        if self.queue.is_empty() && self.dirty {
            self.write_cache();
        }
    }

    fn write_cache(&mut self) {
        if !self.dirty {
            return;
        }
        let Some(cfg) = &self.config else { return };
        let Some(file) = &cfg.cache_file else {
            self.dirty = false;
            return;
        };
        let files: Vec<(PathBuf, FileIndex)> = match self.data.read() {
            Ok(d) => d
                .files
                .iter()
                .map(|(p, f)| (p.clone(), f.clone()))
                .collect(),
            Err(_) => return,
        };
        let cache = CacheFile {
            version: CACHE_VERSION,
            roots: cfg.roots.clone(),
            files,
        };
        let write = || -> std::io::Result<()> {
            if let Some(dir) = file.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let json = serde_json::to_vec(&cache).map_err(std::io::Error::other)?;
            crate::document::atomic_write(file, &json)
        };
        match write() {
            Ok(()) => self.dirty = false,
            Err(e) => {
                crate::app_event::log(&format!("symbol index: writing {}: {e}", file.display()));
                self.dirty = false;
            }
        }
    }
}

/// Indexes one file: its definitions and references, by its syntax (found
/// from the path, then the first line).
pub fn index_file(syntaxes: &Syntaxes, path: &Path, mtime: u128, size: u64) -> FileIndex {
    let mut fi = FileIndex {
        mtime,
        size,
        ..FileIndex::default()
    };
    let Ok(text) = std::fs::read_to_string(path) else {
        return fi;
    };
    let first = text.lines().next().unwrap_or("");
    let Some(id) = syntaxes
        .for_path(path)
        .or_else(|| syntaxes.for_first_line(first))
        .filter(|&id| id != syntaxes.plain_text())
    else {
        return fi;
    };
    let buf = Buffer::from_str(&text);
    let (symbols, references) = index_buffer(syntaxes, id, &buf);
    fi.syntax = syntaxes.name(id).to_owned();
    fi.symbols = symbols;
    fi.references = references;
    fi
}

/// The definitions and references of `buf` with syntax `id`.
pub fn index_buffer(
    syntaxes: &Syntaxes,
    id: hl_syntax::SyntaxId,
    buf: &Buffer,
) -> (Vec<Entry>, Vec<Entry>) {
    // The colour scheme does not matter for symbols.
    let h = Highlighter::new(syntaxes, id, &ColorScheme::default_dark());
    let md = syntaxes.metadata_for_scope(&syntaxes.scope(id));
    let mut lists = h.symbols_for_lists(buf, &md, &[SymbolList::Indexed, SymbolList::References]);
    let refs = lists.pop().unwrap_or_default();
    let defs = lists.pop().unwrap_or_default();
    let entry = |s: Symbol, with_kind: bool| {
        let (row, col) = buf.rowcol(s.region.start);
        Entry {
            name: s.name,
            row,
            col,
            kind: if with_kind {
                s.kind.map(|k| kind_name(k).to_owned())
            } else {
                None
            },
        }
    };
    (
        defs.into_iter().map(|s| entry(s, true)).collect(),
        refs.into_iter().map(|s| entry(s, false)).collect(),
    )
}

#[cfg(test)]
mod tests;
