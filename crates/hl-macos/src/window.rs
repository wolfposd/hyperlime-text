//! Window ordering that winit does not offer.
//!
//! winit's `Window::set_visible(true)` calls `makeKeyAndOrderFront:` on
//! macOS, which makes the window key and takes focus from the others. The
//! tab drag ghost must appear without that (the source window losing focus
//! ends the drag), so it is ordered front here with
//! `orderFrontRegardless`, which leaves the key window alone.
#![allow(unsafe_code)]

use objc2::msg_send;
use objc2::runtime::AnyObject;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

/// Orders `window` front (making it visible) without making it key. False
/// if it is not an AppKit window.
pub fn order_front_without_focus(window: &impl HasWindowHandle) -> bool {
    let Ok(handle) = window.window_handle() else {
        return false;
    };
    let RawWindowHandle::AppKit(h) = handle.as_raw() else {
        return false;
    };
    let view = h.ns_view.as_ptr().cast::<AnyObject>();
    // SAFETY: `ns_view` is the live NSView of a window the caller borrows
    // (the handle cannot outlive it); `-[NSView window]` and
    // `-[NSWindow orderFrontRegardless]` take no arguments, return an
    // object pointer / nothing, and winit windows are used on the main
    // thread only.
    unsafe {
        let ns_window: *mut AnyObject = msg_send![view, window];
        if ns_window.is_null() {
            return false;
        }
        let () = msg_send![ns_window, orderFrontRegardless];
    }
    true
}
