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
mod memory;
#[cfg(target_os = "macos")]
mod window;

/// This process's memory use in bytes, as the system counts it against the
/// machine's RAM: the physical footprint on macOS (what Activity Monitor
/// shows, GPU memory included), the resident set (`VmRSS`) on Linux.
/// `None` where it cannot be read (other platforms, or the call failed).
pub fn memory_footprint() -> Option<u64> {
    #[cfg(target_os = "macos")]
    return memory::phys_footprint();
    #[cfg(target_os = "linux")]
    return std::fs::read_to_string("/proc/self/status")
        .ok()?
        .lines()
        .find_map(|l| l.strip_prefix("VmRSS:"))?
        .trim()
        .strip_suffix("kB")?
        .trim()
        .parse::<u64>()
        .ok()
        .map(|kb| kb * 1024);
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    None
}

/// The machine's physical RAM in bytes (`hw.memsize` on macOS, `MemTotal`
/// on Linux). `None` where it cannot be read.
pub fn total_ram() -> Option<u64> {
    #[cfg(target_os = "macos")]
    return memory::total_ram();
    #[cfg(target_os = "linux")]
    return std::fs::read_to_string("/proc/meminfo")
        .ok()?
        .lines()
        .find_map(|l| l.strip_prefix("MemTotal:"))?
        .trim()
        .strip_suffix("kB")?
        .trim()
        .parse::<u64>()
        .ok()
        .map(|kb| kb * 1024);
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    None
}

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

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
mod memory_tests {
    #[test]
    fn the_footprint_grows_with_touched_memory() {
        let before = super::memory_footprint().expect("readable here");
        assert!(before > 0);
        let block = vec![1u8; 256 << 20];
        let after = super::memory_footprint().unwrap();
        assert!(block.iter().step_by(4096).all(|&b| b == 1));
        assert!(after >= before + (200 << 20), "{before} -> {after}");
    }

    #[test]
    fn the_ram_is_at_least_a_gigabyte_and_more_than_we_use() {
        let ram = super::total_ram().expect("readable here");
        assert!(ram >= 1 << 30, "{ram}");
        assert!(ram > super::memory_footprint().unwrap());
    }
}
