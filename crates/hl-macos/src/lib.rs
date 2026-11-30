//! macOS platform glue for Hyperlime.
//!
//! This is the single crate in the workspace allowed to use `unsafe`
//! (see CONTRIBUTING.md). On other platforms the API is a no-op so the rest
//! of the workspace builds everywhere.

use std::path::PathBuf;

#[cfg(target_os = "macos")]
mod apple_events;

/// Registers `callback` to receive the files macOS asks the app to open
/// (Finder double-click, "Open With", Dock drops, `open -a App file`).
///
/// Call it on the main thread after creating the winit event loop and before
/// running it: the launch-time open event arrives very early. The callback
/// runs on the main thread and must not block. No-op on other platforms.
pub fn install_open_files_handler(callback: impl Fn(Vec<PathBuf>) + Send + 'static) {
    #[cfg(target_os = "macos")]
    apple_events::install(Box::new(callback));
    #[cfg(not(target_os = "macos"))]
    let _ = callback;
}
