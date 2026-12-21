//! The saved state of one window: open files per group with selection,
//! scroll and folds, the layout, the sidebar, the right panel, the find state
//! and the build system choice.
//!
//! The same [`WindowSnapshot`] is used in two places:
//!
//! * a project's workspace file, `<name>.sublime-workspace` next to the
//!   `.sublime-project` (JSON: `{"version": 1, "window": {...}}`), written
//!   when the project closes or the app quits and read when it opens;
//! * the hot exit session, `Local/Session.hyperlime_session` (see
//!   [`crate::hot_exit`]), which holds one snapshot per window.
//!
//! Positions (selections, folds) are character offsets. With `hot_exit` the
//! snapshot also carries the text of unsaved buffers (see [`DocSnapshot`]).

use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};

/// Format version written to workspace and session files.
pub const VERSION: u32 = 1;

/// One open document.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DocSnapshot {
    /// Path of the file; `None` for an untitled or scratch document.
    pub file: Option<String>,
    /// Name of a scratch document (Find Results).
    pub scratch: Option<String>,
    /// The buffer text, for documents whose text exists only in memory
    /// (unsaved changes, untitled text). `None` for documents that are
    /// re-read from `file`.
    pub contents: Option<String>,
    /// The buffer had unsaved changes.
    pub dirty: bool,
    /// Hash of the file on disk when the snapshot was taken (dirty files):
    /// if it differs at restore time the file changed behind the editor's
    /// back.
    pub disk_hash: Option<String>,
    /// Selection regions as `[anchor, caret]`.
    pub selection: Vec<[usize; 2]>,
    /// Scroll offset `[x, y]` in physical pixels.
    pub scroll: [f32; 2],
    /// Folded regions as `[start, end]`.
    pub folds: Vec<[usize; 2]>,
}

/// One editor group.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GroupSnapshot {
    /// The tabs, left to right.
    pub sheets: Vec<DocSnapshot>,
    /// Index of the selected tab.
    pub active: Option<usize>,
}

/// The group grid (`set_layout` shape).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LayoutSnapshot {
    /// Column boundaries.
    pub cols: Vec<f32>,
    /// Row boundaries.
    pub rows: Vec<f32>,
    /// `[x1, y1, x2, y2]` per group.
    pub cells: Vec<[usize; 4]>,
}

/// The find panel state.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FindSnapshot {
    /// The last pattern.
    pub pattern: String,
    /// The last replacement.
    pub replacement: String,
    /// Regular expression mode.
    pub regex: bool,
    /// Case sensitive.
    pub case_sensitive: bool,
    /// Whole word.
    pub whole_word: bool,
    /// Wrap around.
    pub wrap: bool,
    /// In selection.
    pub in_selection: bool,
    /// Highlight matches.
    pub highlight_matches: bool,
    /// Preserve case.
    pub preserve_case: bool,
    /// Patterns searched for, oldest first.
    pub history: Vec<String>,
}

/// The remembered build system choice.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BuildChoiceSnapshot {
    /// The system's name.
    pub system: String,
    /// The variant, if one was picked.
    pub variant: Option<String>,
}

/// Where the window was on screen (logical pixels).
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Geometry {
    /// Left edge.
    pub x: f64,
    /// Top edge.
    pub y: f64,
    /// Content width.
    pub w: f64,
    /// Content height.
    pub h: f64,
}

/// The right panel's saved state. Its tabs are not saved: the built-in ones
/// come back with the app.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RightPanelSnapshot {
    /// The panel is shown.
    pub visible: bool,
    /// Width in logical pixels.
    pub width: f32,
    /// The selected tab's id.
    pub active: Option<String>,
}

impl Default for RightPanelSnapshot {
    fn default() -> Self {
        RightPanelSnapshot {
            visible: false,
            width: crate::shell::RIGHT_PANEL_WIDTH,
            active: Some("outline".into()),
        }
    }
}

/// Everything that is restored of one window.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowSnapshot {
    /// The project file, for a project window.
    pub project: Option<String>,
    /// Open folders (a project window takes its folders from the project).
    pub folders: Vec<String>,
    /// The editor groups.
    pub groups: Vec<GroupSnapshot>,
    /// The group grid.
    pub layout: Option<LayoutSnapshot>,
    /// The group with keyboard focus.
    pub active_group: usize,
    /// Sidebar shown.
    pub sidebar_visible: bool,
    /// Sidebar width in logical pixels (informational: the width is fixed).
    pub sidebar_width: f32,
    /// `toggle_minimap` state.
    pub minimap: Option<bool>,
    /// The right panel.
    pub right_panel: RightPanelSnapshot,
    /// Find panel state.
    pub find: FindSnapshot,
    /// Build system choice.
    pub build_system: Option<BuildChoiceSnapshot>,
    /// Window position and size (hot exit only).
    pub geometry: Option<Geometry>,
}

impl Default for WindowSnapshot {
    fn default() -> Self {
        WindowSnapshot {
            project: None,
            folders: Vec::new(),
            groups: Vec::new(),
            layout: None,
            active_group: 0,
            sidebar_visible: false,
            sidebar_width: crate::shell::SIDEBAR_WIDTH,
            minimap: None,
            right_panel: RightPanelSnapshot::default(),
            find: FindSnapshot::default(),
            build_system: None,
            geometry: None,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct WorkspaceFile {
    version: u32,
    window: WindowSnapshot,
}

/// Writes `snap` to the workspace file `path` (atomically).
pub fn write_workspace(path: &Path, snap: &WindowSnapshot) -> io::Result<()> {
    let text = serde_json::to_string_pretty(&WorkspaceFile {
        version: VERSION,
        window: snap.clone(),
    })
    .map_err(io::Error::other)?;
    crate::document::atomic_write(path, text.as_bytes())
}

/// Reads a workspace file. `Ok(None)` if there is none; an unreadable one
/// is an error.
pub fn read_workspace(path: &Path) -> Result<Option<WindowSnapshot>, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    let f: WorkspaceFile = serde_json::from_str(&text)
        .map_err(|e| format!("{}: not a Hyperlime workspace: {e}", path.display()))?;
    Ok(Some(f.window))
}

/// FNV-1a hash of `bytes` as hex (stable across runs, unlike the std
/// hashers).
pub fn hash_bytes(bytes: &[u8]) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{h:016x}")
}

/// [`hash_bytes`] of the file at `path`, if it can be read.
pub fn hash_file(path: &Path) -> Option<String> {
    std::fs::read(path).ok().map(|b| hash_bytes(&b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_fields_take_defaults_and_unknown_ones_are_ignored() {
        let f: WorkspaceFile =
            serde_json::from_str(r#"{"version":1,"window":{"folders":["/a"],"future":1}}"#)
                .unwrap();
        assert_eq!(f.window.folders, ["/a"]);
        assert!(f.window.groups.is_empty());
        assert_eq!(f.window.find, FindSnapshot::default());
    }

    #[test]
    fn a_workspace_without_a_right_panel_loads_with_the_defaults() {
        // Files written before the right panel have no `right_panel` key.
        let f: WorkspaceFile = serde_json::from_str(
            r#"{"version":1,"window":{"sidebar_visible":true,"minimap":false}}"#,
        )
        .unwrap();
        assert!(f.window.sidebar_visible);
        assert_eq!(f.window.right_panel, RightPanelSnapshot::default());
        assert!(!f.window.right_panel.visible);
        assert_eq!(f.window.right_panel.width, crate::shell::RIGHT_PANEL_WIDTH);
        assert_eq!(f.window.right_panel.active.as_deref(), Some("outline"));
        // A saved panel reads back as saved.
        let saved: RightPanelSnapshot =
            serde_json::from_str(r#"{"visible":true,"width":300.0,"active":"agent"}"#).unwrap();
        assert_eq!(
            saved,
            RightPanelSnapshot {
                visible: true,
                width: 300.0,
                active: Some("agent".into()),
            }
        );
    }

    #[test]
    fn workspace_file_round_trips_and_missing_is_none() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a.sublime-workspace");
        assert_eq!(read_workspace(&p), Ok(None));
        let snap = WindowSnapshot {
            folders: vec!["/x".into()],
            groups: vec![GroupSnapshot {
                sheets: vec![DocSnapshot {
                    file: Some("/x/a.rs".into()),
                    selection: vec![[1, 4]],
                    scroll: [0.0, 12.5],
                    folds: vec![[2, 9]],
                    ..DocSnapshot::default()
                }],
                active: Some(0),
            }],
            ..WindowSnapshot::default()
        };
        write_workspace(&p, &snap).unwrap();
        assert_eq!(read_workspace(&p).unwrap(), Some(snap));
        std::fs::write(&p, "nope").unwrap();
        assert!(read_workspace(&p).is_err());
    }

    #[test]
    fn hash_is_stable() {
        assert_eq!(hash_bytes(b""), "cbf29ce484222325");
        assert_ne!(hash_bytes(b"a"), hash_bytes(b"b"));
    }
}
