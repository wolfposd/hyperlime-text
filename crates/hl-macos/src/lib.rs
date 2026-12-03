//! macOS platform glue for Hyperlime.
//!
//! This is the single crate in the workspace allowed to use `unsafe`
//! (see CONTRIBUTING.md). On other platforms the API is a no-op so the rest
//! of the workspace builds everywhere.

use std::path::PathBuf;

#[cfg(target_os = "macos")]
mod apple_events;
#[cfg(target_os = "macos")]
mod defaults;
#[cfg(target_os = "macos")]
mod window;

/// Turns off AppKit's AutoFill heuristics for this process, so macOS does
/// not start an "AutoFill (hyperlime)" helper for the editor's text input
/// (see `defaults.rs`). Call it on the main thread before creating the
/// event loop. No-op on other platforms.
pub fn disable_autofill() {
    #[cfg(target_os = "macos")]
    defaults::disable_autofill_heuristics();
}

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

/// Shows `window` in front of the others without taking focus from the
/// focused window (a drag ghost, a tooltip-like window). Returns false when
/// the platform has no such call (the caller then shows it normally).
pub fn order_front_without_focus(window: &impl raw_window_handle::HasWindowHandle) -> bool {
    #[cfg(target_os = "macos")]
    return window::order_front_without_focus(window);
    #[cfg(not(target_os = "macos"))]
    {
        let _ = window;
        false
    }
}
