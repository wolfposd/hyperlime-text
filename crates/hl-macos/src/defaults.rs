//! AppKit behaviour switched off through the registration domain of the
//! user defaults.
//!
//! Since macOS 14, AppKit's `NSAutoFillHeuristicController` watches every
//! view that accepts text input (winit's editor view included) and, for
//! each launch, starts a `com.apple.SafariPlatformSupport.Helper` XPC
//! service ("AutoFill (hyperlime)" in Activity Monitor) to offer password,
//! contact and credit card AutoFill. A code editor has no use for it, and
//! the helpers outlive the app. Registering `NSAutoFillHeuristicsEnabled =
//! NO` turns the heuristics off. Registered defaults are the lowest layer,
//! so `defaults write org.hyperlime.Hyperlime NSAutoFillHeuristicsEnabled
//! -bool true` still turns them back on.
#![allow(unsafe_code)]

use objc2::rc::autoreleasepool;
use objc2::runtime::{AnyObject, Bool};
use objc2::{class, msg_send};
use objc2_foundation::NSString;

/// The defaults key AppKit reads (`NSAutoFillHeuristicsEnabled`).
const AUTOFILL_HEURISTICS: &str = "NSAutoFillHeuristicsEnabled";

/// Registers `NSAutoFillHeuristicsEnabled = NO` (see the module docs).
pub fn disable_autofill_heuristics() {
    autoreleasepool(|_| {
        let key = NSString::from_str(AUTOFILL_HEURISTICS);
        // SAFETY: plain Foundation class methods with the documented
        // argument types: `+[NSNumber numberWithBool:]` (BOOL),
        // `+[NSDictionary dictionaryWithObject:forKey:]` (two non-nil
        // objects), `+[NSUserDefaults standardUserDefaults]` and
        // `-[NSUserDefaults registerDefaults:]` (an NSDictionary). The
        // returned objects are autoreleased and only used inside this pool.
        unsafe {
            let no: *mut AnyObject = msg_send![class!(NSNumber), numberWithBool: Bool::NO];
            let dict: *mut AnyObject =
                msg_send![class!(NSDictionary), dictionaryWithObject: no, forKey: &*key];
            let defaults: *mut AnyObject = msg_send![class!(NSUserDefaults), standardUserDefaults];
            if dict.is_null() || defaults.is_null() {
                return;
            }
            let () = msg_send![defaults, registerDefaults: dict];
        }
    });
}
