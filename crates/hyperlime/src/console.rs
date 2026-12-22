//! The console: a process-wide log of what Hyperlime and its plugins say
//! (startup information, plugin loads, `print()` output, errors), shown by
//! `View > Show Console` / `` Ctrl+` `` as an output panel.
//!
//! Lines are kept in memory (the newest [`MAX_LINES`]); every window's
//! panel reads the lines it has not shown yet with [`since`].

use std::sync::OnceLock;
use std::time::Instant;

use crate::paths::DataDirs;

/// Lines kept; older ones are dropped.
pub const MAX_LINES: usize = 20_000;

struct Log {
    lines: Vec<String>,
    /// How many lines were dropped from the front so far.
    dropped: usize,
}

impl Log {
    const fn new() -> Self {
        Self {
            lines: Vec::new(),
            dropped: 0,
        }
    }
}

/// Runs `f` on the log. `None` if it is unavailable.
#[cfg(not(test))]
fn with_log<R>(f: impl FnOnce(&mut Log) -> R) -> Option<R> {
    static LOG: std::sync::Mutex<Log> = std::sync::Mutex::new(Log::new());
    LOG.lock().ok().map(|mut log| f(&mut log))
}

/// In tests every thread has its own log. Tests run in parallel and nearly
/// all of them log something, which would show up in the console of a test
/// that checks for new lines. So a test sees only what its own thread logs,
/// not lines from background threads (plugin output, for example).
#[cfg(test)]
fn with_log<R>(f: impl FnOnce(&mut Log) -> R) -> Option<R> {
    use std::cell::RefCell;
    thread_local! {
        static LOG: RefCell<Log> = const { RefCell::new(Log::new()) };
    }
    // Fails only while the thread is being torn down.
    LOG.try_with(|log| f(&mut log.borrow_mut())).ok()
}

static START: OnceLock<Instant> = OnceLock::new();

/// Marks the process start (for "startup time"); call first thing.
pub fn mark_start() {
    let _ = START.set(Instant::now());
}

/// Seconds since [`mark_start`].
pub fn elapsed() -> f64 {
    START.get().map_or(0.0, |s| s.elapsed().as_secs_f64())
}

/// Adds `text` (one or more lines) to the console.
pub fn push(text: &str) {
    with_log(|log| {
        log.lines.extend(text.lines().map(str::to_owned));
        let over = log.lines.len().saturating_sub(MAX_LINES);
        if over > 0 {
            log.lines.drain(..over);
            log.dropped += over;
        }
    });
}

/// The lines added after the first `seen` ones (counted since the start),
/// and the new count to pass next time.
pub fn since(seen: usize) -> (Vec<String>, usize) {
    with_log(|log| {
        let total = log.dropped + log.lines.len();
        let from = seen.max(log.dropped) - log.dropped;
        (log.lines[from.min(log.lines.len())..].to_vec(), total)
    })
    .unwrap_or_else(|| (Vec::new(), seen))
}

/// The first lines of a Sublime console: version, paths, settings.
pub fn startup_banner(dirs: &DataDirs, ignored_packages: &str) {
    let exe = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    let cwd = std::env::current_dir()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    push(&format!(
        "startup, version: {} {} {} channel: stable",
        env!("CARGO_PKG_VERSION"),
        crate::plugins::platform_name(),
        crate::plugins::arch_name(),
    ));
    push(&format!("executable: {exe}"));
    push(&format!("working dir: {cwd}"));
    push(&format!("packages path: {}", dirs.packages().display()));
    push(&format!("state path: {}", dirs.local().display()));
    push(&format!("zip path: {}", dirs.installed().display()));
    push(&format!("ignored_packages: {ignored_packages}"));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_are_read_once_and_in_order() {
        let (_, mark) = since(usize::MAX / 2);
        let (_, base) = since(0);
        assert!(base >= mark.min(base));
        push("one\ntwo");
        push("three");
        let (lines, next) = since(base);
        assert!(lines.ends_with(&["one".into(), "two".into(), "three".into()]));
        let (again, same) = since(next);
        assert!(again.is_empty());
        assert_eq!(same, next);
    }

    #[test]
    fn a_test_does_not_see_what_other_threads_log() {
        let (_, before) = since(0);
        std::thread::spawn(|| push("from another thread"))
            .join()
            .unwrap();
        assert_eq!(since(before), (Vec::new(), before));
    }

    #[test]
    fn the_banner_names_the_paths() {
        let (_, before) = since(0);
        startup_banner(&DataDirs::at("/x/y"), "[]");
        let (lines, _) = since(before);
        let text = lines.join("\n");
        assert!(text.contains("startup, version:"));
        let packages = DataDirs::at("/x/y").packages();
        assert!(
            text.contains(&format!("packages path: {}", packages.display())),
            "{text}"
        );
        assert!(text.contains("ignored_packages: []"));
    }
}
