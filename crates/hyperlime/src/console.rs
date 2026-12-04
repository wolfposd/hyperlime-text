//! The console: a process-wide log of what Hyperlime and its plugins say
//! (startup information, plugin loads, `print()` output, errors), shown by
//! `View > Show Console` / `` Ctrl+` `` as an output panel.
//!
//! Lines are kept in memory (the newest [`MAX_LINES`]); every window's
//! panel reads the lines it has not shown yet with [`since`].

use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use crate::paths::DataDirs;

/// Lines kept; older ones are dropped.
pub const MAX_LINES: usize = 20_000;

struct Log {
    lines: Vec<String>,
    /// How many lines were dropped from the front so far.
    dropped: usize,
}

static LOG: Mutex<Log> = Mutex::new(Log {
    lines: Vec::new(),
    dropped: 0,
});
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
    let Ok(mut log) = LOG.lock() else { return };
    for line in text.lines() {
        log.lines.push(line.to_owned());
    }
    let over = log.lines.len().saturating_sub(MAX_LINES);
    if over > 0 {
        log.lines.drain(..over);
        log.dropped += over;
    }
}

/// The lines added after the first `seen` ones (counted since the start),
/// and the new count to pass next time.
pub fn since(seen: usize) -> (Vec<String>, usize) {
    let Ok(log) = LOG.lock() else {
        return (Vec::new(), seen);
    };
    let total = log.dropped + log.lines.len();
    let from = seen.max(log.dropped) - log.dropped;
    (log.lines[from.min(log.lines.len())..].to_vec(), total)
}

/// Serializes tests that push to the console or check that nothing new
/// arrived: the log is process-wide and tests run in parallel.
#[cfg(test)]
pub fn test_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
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
        let _lock = test_lock();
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
    fn the_banner_names_the_paths() {
        let _lock = test_lock();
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
