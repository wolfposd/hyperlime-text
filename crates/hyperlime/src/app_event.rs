//! Events posted to the event loop from other threads or from the OS, plus
//! the tiny `HL_LOG` diagnostic logger.

use std::io::Write;
use std::path::PathBuf;

use crate::highlight_worker::HighlightsReady;

/// User events delivered through the winit `EventLoopProxy`.
#[derive(Debug)]
pub enum AppEvent {
    /// The highlighter worker produced new spans.
    HighlightsReady,
    /// The OS asked us to open these files (Finder, Dock drop, `open -a`).
    OpenFiles(Vec<PathBuf>),
    /// A native menu item was chosen (its id; see [`crate::menus`]).
    Menu(String),
    /// A `.sublime-settings` file changed on disk.
    SettingsChanged,
    /// The plugin host sent something (see [`crate::plugins`]).
    Plugins,
    /// The command line of another process (`subl`-style, see
    /// [`crate::instance`]).
    Remote(crate::instance::Incoming),
    /// The memory warning for the status bar changed (see
    /// [`crate::mem_limit`]).
    MemoryWarning,
    /// The Package Control download finished (the saved package, or why
    /// not).
    PackageControlInstalled(Result<PathBuf, String>),
    /// A Python download finished (the version and its interpreter, or why
    /// not).
    PythonInstalled(crate::python_install::Version, Result<PathBuf, String>),
    /// The Node.js download finished: its `bin` folder, or why it failed.
    NodeInstalled(Result<PathBuf, String>),
    /// An update check finished (`manual`: asked for from the menu).
    UpdateChecked {
        outcome: crate::update::Outcome,
        manual: bool,
    },
}

impl From<HighlightsReady> for AppEvent {
    fn from(_: HighlightsReady) -> Self {
        AppEvent::HighlightsReady
    }
}

/// How `HL_LOG` asks for logging.
#[derive(Debug, PartialEq, Eq)]
enum LogTarget {
    Off,
    Stderr,
    File(PathBuf),
}

/// `HL_LOG` unset/empty/`0` is off, `1` is stderr, anything else a file path.
fn parse_log_target(v: Option<&str>) -> LogTarget {
    match v {
        None | Some("") | Some("0") => LogTarget::Off,
        Some("1") => LogTarget::Stderr,
        Some(p) => LogTarget::File(PathBuf::from(p)),
    }
}

/// Whether `HL_LOG` is set (read once).
pub fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        !matches!(
            parse_log_target(std::env::var("HL_LOG").ok().as_deref()),
            LogTarget::Off
        )
    })
}

/// Main-thread work slower than this is logged by [`Slow`].
const SLOW: std::time::Duration = std::time::Duration::from_millis(100);

/// Logs, when dropped, how long a piece of main-thread work took if it was
/// slow (over 100 ms) and `HL_LOG` is on: finds what makes the UI stall.
pub struct Slow {
    start: std::time::Instant,
    what: Option<String>,
}

impl Slow {
    /// Starts timing; `what` (only called when logging is on) names the
    /// work in the log line.
    pub fn start(what: impl FnOnce() -> String) -> Self {
        Self {
            start: std::time::Instant::now(),
            what: enabled().then(what),
        }
    }
}

impl Drop for Slow {
    fn drop(&mut self) {
        let took = self.start.elapsed();
        if took >= SLOW
            && let Some(w) = &self.what
        {
            let mut w = w.clone();
            if w.len() > 200 {
                let mut cut = 200;
                while !w.is_char_boundary(cut) {
                    cut -= 1;
                }
                w.truncate(cut);
            }
            // Not the console: a slow frame would log a line, the console
            // would redraw for it, and that frame would be slow again.
            log_target(&format!("slow: {} ms in {w}", took.as_millis()));
        }
    }
}

/// Appends a line to the `HL_LOG` destination, if enabled.
pub fn log(msg: &str) {
    crate::console::push(msg);
    log_target(msg);
}

/// [`log`] without the console: only the `HL_LOG` destination.
pub fn log_target(msg: &str) {
    match parse_log_target(std::env::var("HL_LOG").ok().as_deref()) {
        LogTarget::Off => {}
        LogTarget::Stderr => eprintln!("hyperlime: {msg}"),
        LogTarget::File(p) => {
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(p)
            {
                let _ = writeln!(f, "hyperlime: {msg}");
            }
        }
    }
}

/// True for the `-psn_0_12345` process-serial-number argument that older
/// macOS versions pass when launching an app from Finder.
pub fn is_psn_arg(s: &str) -> bool {
    s.starts_with("-psn_")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn psn_args() {
        assert!(is_psn_arg("-psn_0_12345"));
        assert!(!is_psn_arg("--psn"));
        assert!(!is_psn_arg("file.txt"));
    }

    #[test]
    fn log_target() {
        assert_eq!(parse_log_target(None), LogTarget::Off);
        assert_eq!(parse_log_target(Some("")), LogTarget::Off);
        assert_eq!(parse_log_target(Some("0")), LogTarget::Off);
        assert_eq!(parse_log_target(Some("1")), LogTarget::Stderr);
        assert_eq!(
            parse_log_target(Some("/tmp/x.log")),
            LogTarget::File("/tmp/x.log".into())
        );
    }
}
