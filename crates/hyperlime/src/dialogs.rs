//! Modal dialogs opened by plugins: `sublime.message_dialog`,
//! `error_message`, `ok_cancel_dialog`, `yes_no_cancel_dialog`,
//! `open_dialog`, `save_dialog` and `select_folder_dialog`.
//!
//! A session owns one [`Dialogs`]. Windows get [`Native`] (the `rfd` system
//! dialogs); tests and headless runs get [`Silent`], which opens nothing and
//! answers "cancelled" so a plugin never waits for a person who is not there.

use std::path::PathBuf;

/// Title of the dialogs when the plugin gives none.
pub const DEFAULT_TITLE: &str = "Hyperlime";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Level {
    Info,
    Error,
}

/// What the person chose in a yes / no / cancel dialog.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Answer {
    Yes,
    No,
    Cancel,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FileKind {
    Open,
    Save,
    Folder,
}

/// A file dialog request, the arguments of Sublime's `open_dialog`,
/// `save_dialog` and `select_folder_dialog`.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct FileRequest {
    pub kind: FileKind,
    /// `(description, extensions)`, extensions without the dot.
    pub filters: Vec<(String, Vec<String>)>,
    pub directory: Option<PathBuf>,
    /// Suggested file name (save dialogs).
    pub name: Option<String>,
    /// Added to the chosen name when it has no extension (save dialogs).
    pub extension: Option<String>,
    pub multi_select: bool,
    /// Open dialogs may also choose folders (`open_dialog(allow_folders=True)`).
    pub allow_folders: bool,
}

pub trait Dialogs {
    /// True when the dialogs really appear. When false, plugin messages go to
    /// the status bar instead.
    fn modal(&self) -> bool;
    /// Shows `text` and waits until it is dismissed.
    fn message(&mut self, level: Level, title: &str, text: &str);
    /// Asks a question. `no` is `None` for a plain OK / Cancel box.
    fn confirm(&mut self, title: &str, text: &str, yes: &str, no: Option<&str>) -> Answer;
    /// The chosen paths, empty when the dialog was cancelled.
    fn pick(&mut self, request: &FileRequest) -> Vec<PathBuf>;
}

/// Opens nothing; every question is answered "cancel".
pub struct Silent;

impl Dialogs for Silent {
    fn modal(&self) -> bool {
        false
    }

    fn message(&mut self, level: Level, _title: &str, text: &str) {
        crate::app_event::log(&format!("plugin {level:?} message: {text}"));
    }

    fn confirm(&mut self, _title: &str, text: &str, _yes: &str, _no: Option<&str>) -> Answer {
        crate::app_event::log(&format!("plugin question not asked (no window): {text}"));
        Answer::Cancel
    }

    fn pick(&mut self, _request: &FileRequest) -> Vec<PathBuf> {
        Vec::new()
    }
}

/// The system dialogs.
pub struct Native;

impl Dialogs for Native {
    fn modal(&self) -> bool {
        true
    }

    fn message(&mut self, level: Level, title: &str, text: &str) {
        rfd::MessageDialog::new()
            .set_level(match level {
                Level::Info => rfd::MessageLevel::Info,
                Level::Error => rfd::MessageLevel::Error,
            })
            .set_title(title)
            .set_description(text)
            .show();
    }

    fn confirm(&mut self, title: &str, text: &str, yes: &str, no: Option<&str>) -> Answer {
        let buttons = match no {
            Some(no) => rfd::MessageButtons::YesNoCancelCustom(
                yes.to_owned(),
                no.to_owned(),
                "Cancel".to_owned(),
            ),
            None => rfd::MessageButtons::OkCancelCustom(yes.to_owned(), "Cancel".to_owned()),
        };
        let r = rfd::MessageDialog::new()
            .set_level(rfd::MessageLevel::Info)
            .set_title(title)
            .set_description(text)
            .set_buttons(buttons)
            .show();
        answer_of(r, yes, no)
    }

    fn pick(&mut self, request: &FileRequest) -> Vec<PathBuf> {
        let mut d = rfd::FileDialog::new();
        for (description, extensions) in &request.filters {
            let exts: Vec<&str> = extensions.iter().map(String::as_str).collect();
            d = d.add_filter(description, &exts);
        }
        if let Some(dir) = &request.directory {
            d = d.set_directory(dir);
        }
        match request.kind {
            FileKind::Open if request.allow_folders => pick_files_and_folders(request),
            FileKind::Open if request.multi_select => d.pick_files().unwrap_or_default(),
            FileKind::Open => d.pick_file().into_iter().collect(),
            FileKind::Folder if request.multi_select => d.pick_folders().unwrap_or_default(),
            FileKind::Folder => d.pick_folder().into_iter().collect(),
            FileKind::Save => {
                if let Some(name) = &request.name {
                    d = d.set_file_name(name);
                }
                d.save_file()
                    .map(|p| with_extension(p, request.extension.as_deref()))
                    .into_iter()
                    .collect()
            }
        }
    }
}

/// Picks files *and* folders in one dialog (`open_dialog(allow_folders=True)`).
/// `rfd` cannot do that, so on macOS the chooser is an `NSOpenPanel` with both
/// `canChooseFiles` and `canChooseDirectories` set;
/// elsewhere the stock file picker is used and folders cannot be chosen.
fn pick_files_and_folders(request: &FileRequest) -> Vec<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        if let Some(paths) = pick_files_and_folders_macos(request) {
            return paths;
        }
    }
    let mut d = rfd::FileDialog::new();
    if let Some(dir) = &request.directory {
        d = d.set_directory(dir);
    }
    if request.multi_select {
        d.pick_files().unwrap_or_default()
    } else {
        d.pick_file().into_iter().collect()
    }
}

/// Runs an `NSOpenPanel` that takes files and folders, in this process on the
/// main thread (where the plugin API is served), like `rfd` does for its own
/// dialogs. `None` when that cannot be done (not on the main thread), so the
/// caller falls back to the plain file picker.
///
/// It once ran through `osascript`, whose panel stayed hidden behind the
/// editor while the editor's thread waited for it: a beach ball until a click,
/// then no answer.
#[cfg(target_os = "macos")]
#[allow(deprecated)] // setAllowedFileTypes: still the API that takes extensions
fn pick_files_and_folders_macos(request: &FileRequest) -> Option<Vec<PathBuf>> {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSApplication, NSModalResponseOK, NSOpenPanel};
    use objc2_foundation::{NSArray, NSString, NSURL};

    let mtm = MainThreadMarker::new()?;
    let panel = NSOpenPanel::openPanel(mtm);
    panel.setCanChooseFiles(true);
    panel.setCanChooseDirectories(true);
    panel.setAllowsMultipleSelection(request.multi_select);
    if let Some(dir) = &request.directory {
        let url = NSURL::fileURLWithPath(&NSString::from_str(&dir.to_string_lossy()));
        panel.setDirectoryURL(Some(&url));
    }
    let exts: Vec<_> = request
        .filters
        .iter()
        .flat_map(|(_, exts)| exts)
        .map(|e| NSString::from_str(e.trim_start_matches('.')))
        .collect();
    if !exts.is_empty() {
        panel.setAllowedFileTypes(Some(&NSArray::from_retained_slice(&exts)));
    }
    #[allow(deprecated)]
    NSApplication::sharedApplication(mtm).activateIgnoringOtherApps(true);
    if panel.runModal() != NSModalResponseOK {
        return Some(Vec::new());
    }
    Some(
        panel
            .URLs()
            .iter()
            .filter_map(|u| u.path())
            .map(|p| PathBuf::from(p.to_string()))
            .collect(),
    )
}

/// Maps the button `rfd` reports to an [`Answer`]. Custom buttons come back
/// as `Custom(label)`; some platforms report `Yes` / `Ok` / `No` instead.
fn answer_of(r: rfd::MessageDialogResult, yes: &str, no: Option<&str>) -> Answer {
    use rfd::MessageDialogResult as R;
    match r {
        R::Yes | R::Ok => Answer::Yes,
        R::No => Answer::No,
        R::Custom(s) if s == yes => Answer::Yes,
        R::Custom(s) if no == Some(s.as_str()) => Answer::No,
        _ => Answer::Cancel,
    }
}

/// `path` with `extension` appended when it has none.
fn with_extension(path: PathBuf, extension: Option<&str>) -> PathBuf {
    match extension.map(|e| e.trim_start_matches('.')) {
        Some(e) if !e.is_empty() && path.extension().is_none() => path.with_extension(e),
        _ => path,
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    /// What a scripted dialog was shown and what it answers.
    #[derive(Default)]
    pub struct Script {
        pub messages: Vec<(Level, String, String)>,
        pub questions: Vec<(String, String, String, Option<String>)>,
        pub requests: Vec<FileRequest>,
        pub answer: Option<Answer>,
        pub paths: Vec<PathBuf>,
    }

    /// Dialogs that record every call in a shared [`Script`].
    pub struct Scripted(pub Rc<RefCell<Script>>);

    impl Dialogs for Scripted {
        fn modal(&self) -> bool {
            true
        }

        fn message(&mut self, level: Level, title: &str, text: &str) {
            let mut s = self.0.borrow_mut();
            s.messages.push((level, title.into(), text.into()));
        }

        fn confirm(&mut self, title: &str, text: &str, yes: &str, no: Option<&str>) -> Answer {
            let mut s = self.0.borrow_mut();
            s.questions
                .push((title.into(), text.into(), yes.into(), no.map(Into::into)));
            s.answer.unwrap_or(Answer::Cancel)
        }

        fn pick(&mut self, request: &FileRequest) -> Vec<PathBuf> {
            let mut s = self.0.borrow_mut();
            s.requests.push(request.clone());
            s.paths.clone()
        }
    }

    #[test]
    fn silent_dialogs_cancel_everything() {
        let mut d = Silent;
        assert!(!d.modal());
        assert_eq!(d.confirm("t", "q", "OK", None), Answer::Cancel);
        let r = FileRequest {
            kind: FileKind::Open,
            filters: vec![],
            directory: None,
            name: None,
            extension: None,
            multi_select: false,
            allow_folders: false,
        };
        assert!(d.pick(&r).is_empty());
    }

    #[test]
    fn custom_buttons_map_to_answers() {
        use rfd::MessageDialogResult as R;
        assert_eq!(
            answer_of(R::Custom("Save".into()), "Save", Some("No")),
            Answer::Yes
        );
        assert_eq!(
            answer_of(R::Custom("No".into()), "Save", Some("No")),
            Answer::No
        );
        assert_eq!(
            answer_of(R::Custom("Cancel".into()), "Save", Some("No")),
            Answer::Cancel
        );
        assert_eq!(answer_of(R::Ok, "OK", None), Answer::Yes);
        assert_eq!(answer_of(R::Cancel, "OK", None), Answer::Cancel);
        // A button named like the "no" one must not count as yes.
        assert_eq!(
            answer_of(R::Custom("No".into()), "OK", None),
            Answer::Cancel
        );
    }

    #[test]
    fn a_missing_extension_is_added_to_a_saved_name() {
        let p = |s: &str| PathBuf::from(s);
        assert_eq!(with_extension(p("/a/b"), Some(".txt")), p("/a/b.txt"));
        assert_eq!(with_extension(p("/a/b"), Some("txt")), p("/a/b.txt"));
        assert_eq!(with_extension(p("/a/b.md"), Some("txt")), p("/a/b.md"));
        assert_eq!(with_extension(p("/a/b"), Some("")), p("/a/b"));
        assert_eq!(with_extension(p("/a/b"), None), p("/a/b"));
    }
}
