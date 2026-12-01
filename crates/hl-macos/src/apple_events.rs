//! "Open documents" Apple Event handler (`aevt`/`odoc`).
//!
//! Its `unsafe` (like that of `window.rs`) is confined to calls into Objective-C for which
//! the generated bindings are `unsafe` or missing.
#![allow(unsafe_code)]

use std::path::PathBuf;
use std::sync::Mutex;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject};
use objc2::{ClassType, DeclaredClass, declare_class, msg_send, msg_send_id, mutability, sel};
use objc2_foundation::{
    NSAppleEventDescriptor, NSAppleEventManager,
    NSAppleEventManagerWillProcessFirstEventNotification, NSNotification, NSNotificationCenter,
};

type Callback = Box<dyn Fn(Vec<PathBuf>) + Send + 'static>;

/// The user callback. The handler runs on the main thread only; the mutex
/// is just there to make the static `Sync`.
static CALLBACK: Mutex<Option<Callback>> = Mutex::new(None);

/// Packs a four-character code (`'odoc'`) into the `u32` Apple Events use.
pub(crate) const fn four_cc(c: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*c)
}

const CORE_EVENT_CLASS: u32 = four_cc(b"aevt");
const OPEN_DOCUMENTS: u32 = four_cc(b"odoc");
const KEY_DIRECT_OBJECT: u32 = four_cc(b"----");
const TYPE_FILE_URL: u32 = four_cc(b"furl");

declare_class!(
    struct OpenHandler;

    // SAFETY: NSObject has no subclassing requirements, and the class has no
    // ivars and does not implement Drop.
    unsafe impl ClassType for OpenHandler {
        type Super = NSObject;
        type Mutability = mutability::InteriorMutable;
        const NAME: &'static str = "HLOpenDocumentsHandler";
    }

    impl DeclaredClass for OpenHandler {}

    // SAFETY: the signature matches the Apple Event handler selector
    // `handleEvent:withReplyEvent:` (two object pointers, returns void).
    // The reply may be nil, so it is taken as `Option`.
    unsafe impl OpenHandler {
        // NSApplication installs its own `odoc` handler while finishing
        // launch, replacing one registered earlier. This notification is
        // posted just before the first Apple Event is dispatched, i.e. after
        // that, so we (re)register here.
        #[method(willProcessFirstEvent:)]
        fn will_process_first_event(&self, _note: &NSNotification) {
            register(self);
        }

        #[method(handleOpenDocuments:withReplyEvent:)]
        fn handle_open_documents(&self, event: &NSAppleEventDescriptor, _reply: Option<&AnyObject>) {
            let paths = paths_from_event(event);
            if paths.is_empty() {
                return;
            }
            if let Ok(guard) = CALLBACK.lock()
                && let Some(cb) = guard.as_ref() {
                    cb(paths);
                }
        }
    }
);

/// Extracts the file paths from an `odoc` event's direct object.
fn paths_from_event(event: &NSAppleEventDescriptor) -> Vec<PathBuf> {
    // SAFETY: `paramDescriptorForKeyword:` takes an AEKeyword (u32) and
    // returns an optional NSAppleEventDescriptor, as declared here.
    let direct: Option<Retained<NSAppleEventDescriptor>> =
        unsafe { msg_send_id![event, paramDescriptorForKeyword: KEY_DIRECT_OBJECT] };
    let Some(direct) = direct else {
        return Vec::new();
    };
    // SAFETY: plain getter on a live descriptor.
    let count = unsafe { direct.numberOfItems() };
    let mut out = Vec::new();
    if count == 0 {
        // A single, non-list direct object.
        out.extend(path_of(&direct));
    }
    for i in 1..=count {
        // SAFETY: Apple Event lists are 1-indexed and `i` is in 1..=count.
        let item = unsafe { direct.descriptorAtIndex(i) };
        if let Some(item) = item {
            out.extend(path_of(&item));
        }
    }
    out
}

/// Coerces `desc` to a file URL and returns its path.
fn path_of(desc: &NSAppleEventDescriptor) -> Option<PathBuf> {
    // SAFETY: `coerceToDescriptorType:` takes a DescType (u32) and returns an
    // optional descriptor (nil if the coercion is impossible).
    let url: Option<Retained<NSAppleEventDescriptor>> =
        unsafe { msg_send_id![desc, coerceToDescriptorType: TYPE_FILE_URL] };
    // SAFETY: plain getters on live objects.
    let path = unsafe { url?.fileURLValue()?.path()? };
    Some(PathBuf::from(path.to_string()))
}

/// Points the shared Apple Event manager's `odoc` handler at `handler`.
fn register(handler: &OpenHandler) {
    // SAFETY: plain class method returning the singleton.
    let manager = unsafe { NSAppleEventManager::sharedAppleEventManager() };
    // SAFETY: the selector exists on `OpenHandler` with the signature the
    // manager expects; class/ID are valid four-char codes.
    unsafe {
        let _: () = msg_send![
            &*manager,
            setEventHandler: handler,
            andSelector: sel!(handleOpenDocuments:withReplyEvent:),
            forEventClass: CORE_EVENT_CLASS,
            andEventID: OPEN_DOCUMENTS
        ];
    }
}

/// Installs the handler; see [`crate::install_open_files_handler`].
pub(crate) fn install(callback: Callback) {
    if let Ok(mut guard) = CALLBACK.lock() {
        *guard = Some(callback);
    }
    let handler: Retained<OpenHandler> = {
        // SAFETY: `init` on a freshly allocated NSObject subclass.
        unsafe { msg_send_id![OpenHandler::alloc(), init] }
    };
    register(&handler);
    // NSApplication replaces handlers while finishing launch; redo it once
    // the first event is about to be dispatched.
    // SAFETY: the selector exists on `OpenHandler` and takes the
    // notification; the name is a valid static NSString constant.
    unsafe {
        let center = NSNotificationCenter::defaultCenter();
        center.addObserver_selector_name_object(
            &handler,
            sel!(willProcessFirstEvent:),
            Some(NSAppleEventManagerWillProcessFirstEventNotification),
            None,
        );
    }
    // Neither the manager nor the notification centre retains the handler:
    // keep it alive for the process.
    std::mem::forget(handler);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn four_char_codes() {
        assert_eq!(four_cc(b"aevt"), 0x6165_7674);
        assert_eq!(four_cc(b"odoc"), 0x6F64_6F63);
        assert_eq!(four_cc(b"----"), 0x2D2D_2D2D);
        assert_eq!(four_cc(b"furl"), 0x6675_726C);
    }
}
