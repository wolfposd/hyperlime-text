//! The memory cap: `--max-memory SIZE`, else `HL_MAX_MEMORY=SIZE`, else
//! half the machine's RAM. `off` (or `0`) turns it off.
//!
//! macOS does not enforce `ulimit -v` (`RLIMIT_AS`), so a runaway leak can
//! fill the RAM and swap until the whole machine stalls. With a cap set, a
//! watchdog thread reads the process footprint (what Activity Monitor shows,
//! GPU memory included) twice a second and aborts the process once it is
//! over. Aborting rather than exiting: no destructors or saving that could
//! hang or allocate more, and macOS writes a crash report with every
//! thread's stack, which shows where the time went. Hot exit has autosaved
//! the session before, so it comes back on the next start.
//!
//! Before that, from [`WARN_AT`] of the cap on, the status bar shows a red
//! warning in its centre ([`warning`]); the watchdog wakes the UI through
//! [`set_waker`] whenever that text changes.

use std::sync::{Mutex, OnceLock};
use std::time::Duration;

/// The environment variable that sets the cap (the flag wins).
pub const ENV: &str = "HL_MAX_MEMORY";

/// Caps below this are refused: the editor needs more just to start.
const MIN: u64 = 256 << 20;

/// How often the footprint is read.
const INTERVAL: Duration = Duration::from_millis(500);

/// Share of the cap from which the status bar warns.
pub const WARN_AT: f64 = 0.70;

/// Below this share a showing warning goes away again (a little lower than
/// [`WARN_AT`], so it does not flicker at the edge).
const CLEAR_AT: f64 = 0.67;

/// The status bar warning; empty when none shows.
static WARNING: Mutex<String> = Mutex::new(String::new());

/// Called (from the watchdog thread) when [`warning`] changed.
static WAKER: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();

/// The warning the status bar shows now, if any.
pub fn warning() -> Option<String> {
    let w = WARNING.lock().ok()?;
    (!w.is_empty()).then(|| w.clone())
}

/// Registers what wakes the UI when [`warning`] changes (once; later calls
/// are ignored).
pub fn set_waker(f: impl Fn() + Send + Sync + 'static) {
    let _ = WAKER.set(Box::new(f));
}

/// The warning for a footprint of `now` under a cap of `max`, given whether
/// one shows already (`showing`): from [`WARN_AT`] on, kept down to
/// [`CLEAR_AT`].
fn warning_text(now: u64, max: u64, showing: bool) -> String {
    let share = now as f64 / max as f64;
    if share >= WARN_AT || (showing && share >= CLEAR_AT) {
        format!(
            "Memory high: {} of {} ({:.0}%)",
            human(now),
            human(max),
            share * 100.0
        )
    } else {
        String::new()
    }
}

/// Stores `text` as the warning; true if it changed.
fn publish(text: String) -> bool {
    let Ok(mut w) = WARNING.lock() else {
        return false;
    };
    if *w == text {
        return false;
    }
    *w = text;
    true
}

/// Parses a cap: [`parse_size`], or `off` / `none` / `unlimited` / `0` for
/// no cap (`None`).
pub fn parse_cap(s: &str) -> Result<Option<u64>, String> {
    match s.trim().to_ascii_lowercase().as_str() {
        "off" | "none" | "unlimited" | "0" => Ok(None),
        _ => parse_size(s).map(Some),
    }
}

/// The default cap: half the RAM (`None` where the RAM is unknown).
pub fn default_cap() -> Option<u64> {
    hl_macos::total_ram().map(|ram| (ram / 2).max(MIN))
}

/// The cap to use: `flag` (an already validated `--max-memory` value), else
/// `HL_MAX_MEMORY`, else [`default_cap`].
pub fn resolve(flag: Option<&str>) -> Result<Option<u64>, String> {
    if let Some(f) = flag {
        return parse_cap(f);
    }
    match std::env::var(ENV) {
        Ok(v) if !v.trim().is_empty() => parse_cap(&v).map_err(|e| format!("{ENV}: {e}")),
        _ => Ok(default_cap()),
    }
}

/// Parses `SIZE`: a number with an optional `K`, `M`, `G` or `T` suffix
/// (binary units; `B`/`iB` after it allowed, any case), e.g. `8G`, `512M`,
/// `1.5GiB`. A bare number means megabytes.
pub fn parse_size(s: &str) -> Result<u64, String> {
    let bad = || format!("bad memory size {s:?} (expected e.g. 8G, 512M or off)");
    let t = s.trim().to_ascii_uppercase();
    let t = t
        .strip_suffix("IB")
        .or_else(|| t.strip_suffix('B'))
        .unwrap_or(&t);
    let (num, shift) = match t.chars().last() {
        Some('K') => (&t[..t.len() - 1], 10),
        Some('M') => (&t[..t.len() - 1], 20),
        Some('G') => (&t[..t.len() - 1], 30),
        Some('T') => (&t[..t.len() - 1], 40),
        _ => (t, 20),
    };
    let n: f64 = num.trim().parse().map_err(|_| bad())?;
    if !n.is_finite() || n <= 0.0 {
        return Err(bad());
    }
    let bytes = n * (1u64 << shift) as f64;
    if bytes < MIN as f64 {
        return Err(format!(
            "memory cap {s:?} is too small (at least {} MiB)",
            MIN >> 20
        ));
    }
    Ok(bytes.min(u64::MAX as f64) as u64)
}

/// `bytes` as `1.5 GiB` / `300 MiB`.
fn human(bytes: u64) -> String {
    if bytes >= 1 << 30 {
        format!("{:.1} GiB", bytes as f64 / (1u64 << 30) as f64)
    } else {
        format!("{} MiB", bytes >> 20)
    }
}

/// Starts the watchdog for a cap of `max` bytes. Returns false (after a
/// warning on stderr) where the footprint cannot be read.
pub fn start(max: u64) -> bool {
    if hl_macos::memory_footprint().is_none() {
        eprintln!("hyperlime: the memory cap is not supported on this platform; ignored");
        return false;
    }
    crate::app_event::log(&format!("memory cap: {}", human(max)));
    std::thread::Builder::new()
        .name("mem-limit".into())
        .spawn(move || {
            loop {
                let Some(now) = hl_macos::memory_footprint() else {
                    std::thread::sleep(INTERVAL);
                    continue;
                };
                let showing = warning().is_some();
                let text = warning_text(now, max, showing);
                if publish(text.clone()) {
                    crate::app_event::log_target(if text.is_empty() {
                        "memory warning cleared"
                    } else {
                        &text
                    });
                    if let Some(wake) = WAKER.get() {
                        wake();
                    }
                }
                if now > max {
                    let msg = format!(
                        "hyperlime: memory {} is over the cap of {}; aborting (raise it with --max-memory SIZE or {ENV}=SIZE, `off` to disable)",
                        human(now),
                        human(max)
                    );
                    eprintln!("{msg}");
                    crate::app_event::log_target(&msg);
                    std::process::abort();
                }
                std::thread::sleep(INTERVAL);
            }
        })
        .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_parse_in_binary_units() {
        assert_eq!(parse_size("8G"), Ok(8 << 30));
        assert_eq!(parse_size("8g"), Ok(8 << 30));
        assert_eq!(parse_size("8GB"), Ok(8 << 30));
        assert_eq!(parse_size("8GiB"), Ok(8 << 30));
        assert_eq!(parse_size("512M"), Ok(512 << 20));
        assert_eq!(parse_size("1.5G"), Ok(3 << 29));
        assert_eq!(parse_size("2048"), Ok(2 << 30), "bare number is MiB");
        assert_eq!(parse_size("1T"), Ok(1 << 40));
        assert_eq!(parse_size("1048576K"), Ok(1 << 30));
    }

    #[test]
    fn nonsense_and_tiny_caps_are_refused() {
        for s in ["", "G", "abc", "-1G", "0", "1X", "nanG", "inf"] {
            assert!(parse_size(s).is_err(), "{s}");
        }
        let e = parse_size("100M").unwrap_err();
        assert!(e.contains("too small"), "{e}");
        assert!(parse_size("256M").is_ok());
    }

    #[test]
    fn off_means_no_cap() {
        for s in ["off", "OFF", "none", "unlimited", "0", " off "] {
            assert_eq!(parse_cap(s), Ok(None), "{s}");
        }
        assert_eq!(parse_cap("8G"), Ok(Some(8 << 30)));
        assert!(parse_cap("nope").is_err());
    }

    #[test]
    fn the_default_is_half_the_ram() {
        // RAM is readable on macOS and Linux only; elsewhere there is no
        // default cap.
        if cfg!(any(target_os = "macos", target_os = "linux")) {
            let ram = hl_macos::total_ram().expect("readable on macOS and Linux");
            assert_eq!(default_cap(), Some(ram / 2));
        } else {
            assert_eq!(default_cap(), None);
        }
    }

    #[test]
    fn the_flag_wins() {
        assert_eq!(resolve(Some("off")), Ok(None));
        assert_eq!(resolve(Some("2G")), Ok(Some(2 << 30)));
        assert!(resolve(Some("x")).is_err());
    }

    #[test]
    fn the_warning_starts_at_70_percent_and_holds_down_to_67() {
        let max = 10 << 30;
        let at = |pct: u64| max * pct / 100;
        assert_eq!(warning_text(at(69), max, false), "");
        assert_eq!(
            warning_text(at(70), max, false),
            "Memory high: 7.0 GiB of 10.0 GiB (70%)"
        );
        assert!(!warning_text(at(68), max, true).is_empty(), "held");
        assert_eq!(warning_text(at(66), max, true), "", "cleared");
        assert!(!warning_text(at(120), max, false).is_empty());
    }

    #[test]
    fn sizes_print_readably() {
        assert_eq!(human(3 << 29), "1.5 GiB");
        assert_eq!(human(300 << 20), "300 MiB");
    }
}
