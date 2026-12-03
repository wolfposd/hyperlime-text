//! The menu model: what every menu of the app shows, as plain data.
//!
//! A menu is a list of [`Entry`]s: caption, shortcut text, the command it
//! runs (and its arguments), enabled / checked state, children. The model
//! has no GUI types, so every menu (the main menu bar, the editor, tab,
//! sidebar and status bar context menus) is unit-tested here; the menu bar
//! ([`crate::menus`]) and the popup menu of the shell only present entries.
//!
//! Entries come from three places:
//! - the merged `.sublime-menu` files, resolved against the command
//!   registry ([`from_resolved`]),
//! - the fixed context menus built here ([`tab_menu`], [`sidebar_menu`],
//!   [`status_menu`]),
//! - dynamic submenus ([`build_system_entries`]).
//!
//! Every entry's command runs through the shell of the focused window.

use std::collections::HashMap;
use std::path::Path;

use hl_buffer::io::LineEnding;
use hl_commands::ResolvedItem;
use hl_keymap::{Keymap, Platform, display_chord};
use serde_json::{Value, json};

use crate::file_format::{ENCODING_LABELS, line_ending_label};
use crate::sidebar_ops::file_manager_name;
use crate::window::DocId;

/// One row of a menu.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Entry {
    /// Caption without `&` mnemonic markers.
    pub caption: String,
    /// Mnemonic character.
    pub mnemonic: Option<char>,
    /// Shortcut text of the first key binding (`⌘S`, `Ctrl+S`), display only.
    pub shortcut: Option<String>,
    /// The command to run when chosen.
    pub command: Option<String>,
    /// Arguments of the command.
    pub args: Value,
    /// False for items that cannot run now.
    pub enabled: bool,
    /// The item has a check mark slot (checked or not).
    pub checkbox: bool,
    /// Check mark.
    pub checked: bool,
    /// A separator line.
    pub separator: bool,
    /// Submenu entries.
    pub children: Vec<Entry>,
}

impl Entry {
    /// An enabled item running `command` with `args`.
    pub fn item(caption: &str, command: &str, args: Value) -> Entry {
        Entry {
            caption: caption.to_string(),
            command: Some(command.to_string()),
            args,
            enabled: true,
            ..Entry::default()
        }
    }

    /// A separator.
    pub fn separator() -> Entry {
        Entry {
            separator: true,
            args: Value::Null,
            ..Entry::default()
        }
    }

    /// A submenu.
    pub fn submenu(caption: &str, children: Vec<Entry>) -> Entry {
        Entry {
            caption: caption.to_string(),
            enabled: true,
            children,
            args: Value::Null,
            ..Entry::default()
        }
    }

    /// Sets the enabled state.
    pub fn enabled(mut self, on: bool) -> Entry {
        self.enabled = on;
        self
    }

    /// Makes the item a checkbox with the given state.
    pub fn checked(mut self, on: bool) -> Entry {
        self.checkbox = true;
        self.checked = on;
        self
    }

    /// Sets the shortcut text.
    pub fn with_shortcut(mut self, text: Option<String>) -> Entry {
        self.shortcut = text;
        self
    }

    /// True if this entry opens a submenu.
    pub fn is_submenu(&self) -> bool {
        !self.separator && self.command.is_none() && !self.children.is_empty()
    }

    /// The caption with the shortcut appended (two spaces apart), for
    /// native menus that cannot show a display-only shortcut column.
    /// Only the macOS menu bar ([`crate::menus`]) uses this; the popup
    /// menus of the shell show the shortcut column separately.
    #[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
    pub fn caption_with_shortcut(&self) -> String {
        match &self.shortcut {
            Some(s) => format!("{}    {s}", self.caption),
            None => self.caption.clone(),
        }
    }
}

/// Looks up the text of key bindings.
#[derive(Debug, Clone, Copy)]
pub struct Shortcuts<'a> {
    keymap: &'a Keymap,
    platform: Platform,
}

impl<'a> Shortcuts<'a> {
    /// Shortcuts of `keymap` shown for `platform`.
    pub fn new(keymap: &'a Keymap, platform: Platform) -> Self {
        Self { keymap, platform }
    }

    /// The first binding of `command` with exactly `args`, as text
    /// (`⌘S`, `Ctrl+K, Ctrl+U`).
    pub fn text(&self, command: &str, args: &Value) -> Option<String> {
        self.keymap
            .bindings_for(command, args)
            .first()
            .map(|keys| display_chord(keys, self.platform))
    }
}

/// Converts resolved `.sublime-menu` items to entries: invisible items are
/// dropped, every item with a command gets its shortcut text, and items
/// whose `id` is in `dynamic` get that list as their children (even when
/// the file has none).
pub fn from_resolved(
    items: &[ResolvedItem],
    shortcuts: &Shortcuts<'_>,
    dynamic: &HashMap<&str, Vec<Entry>>,
) -> Vec<Entry> {
    let mut out = Vec::new();
    for it in items {
        let injected = it.id.as_deref().and_then(|id| dynamic.get(id));
        if !it.visible && injected.is_none() {
            continue;
        }
        if it.separator {
            out.push(Entry::separator());
            continue;
        }
        let children = match injected {
            Some(c) => c.clone(),
            None => from_resolved(&it.children, shortcuts, dynamic),
        };
        let shortcut = it
            .command
            .as_deref()
            .and_then(|c| shortcuts.text(c, &it.args));
        out.push(Entry {
            caption: it.caption.clone(),
            mnemonic: it.mnemonic,
            shortcut,
            command: it.command.clone(),
            args: it.args.clone(),
            enabled: it.enabled,
            checkbox: it.checkbox,
            checked: it.checked,
            separator: false,
            children,
        });
    }
    // Dropping hidden items can leave leading, trailing or doubled
    // separators.
    let mut cleaned: Vec<Entry> = Vec::with_capacity(out.len());
    for e in out {
        if e.separator && cleaned.last().is_none_or(|l| l.separator) {
            continue;
        }
        cleaned.push(e);
    }
    if cleaned.last().is_some_and(|l| l.separator) {
        cleaned.pop();
    }
    cleaned
}

/// `Tools > Build System`: Automatic, then every discovered system; the
/// chosen one (`current`, `None` for Automatic) is checked.
pub fn build_system_entries(systems: &[(String, String)], current: Option<&str>) -> Vec<Entry> {
    let mut out = vec![
        Entry::item(
            "Automatic",
            "set_build_system",
            json!({ "file": "Automatic" }),
        )
        .checked(current.is_none()),
    ];
    if !systems.is_empty() {
        out.push(Entry::separator());
    }
    for (name, resource) in systems {
        out.push(
            Entry::item(name, "set_build_system", json!({ "file": resource }))
                .checked(current == Some(name.as_str())),
        );
    }
    out
}

/// The tab context menu for tab `id`, which is at `index` of `count` tabs
/// in its group and has (`has_path`) or lacks a file.
pub fn tab_menu(
    shortcuts: &Shortcuts<'_>,
    id: DocId,
    index: usize,
    count: usize,
    has_path: bool,
    groups: usize,
    group: usize,
) -> Vec<Entry> {
    let by_id = json!({ "id": id });
    let mut entries = vec![
        Entry::item("Close", "close_tab", by_id.clone())
            .with_shortcut(shortcuts.text("close", &json!({}))),
        Entry::item("Close Other Tabs", "close_others", by_id.clone()).enabled(count > 1),
        Entry::item("Close Tabs to the Right", "close_to_right", by_id.clone())
            .enabled(index + 1 < count),
        Entry::separator(),
    ];
    if groups > 1 {
        // "Move to Group ›": the other groups, numbered like the
        // ctrl+shift+1..4 shortcuts.
        let others = (0..groups)
            .filter(|&g| g != group)
            .map(|g| {
                Entry::item(
                    &format!("Group {}", g + 1),
                    "move_to_group",
                    json!({ "id": id, "group": g }),
                )
            })
            .collect();
        entries.push(Entry::submenu("Move to Group", others));
        entries.push(Entry::separator());
    }
    entries.push(
        Entry::item("New File", "new_file", json!({}))
            .with_shortcut(shortcuts.text("new_file", &json!({}))),
    );
    entries.push(Entry::item("Reveal in Side Bar", "reveal_in_side_bar", by_id).enabled(has_path));
    entries
}

/// The git entries appended to the context menu of tab `id` when its file
/// is in a git work tree: a separator, Diff File, Blame File, Stage File
/// and Unstage File.
pub fn git_tab_entries(id: DocId) -> Vec<Entry> {
    let by_id = json!({ "id": id });
    vec![
        Entry::separator(),
        Entry::item("Git: Diff File", "show_git_diff", by_id.clone()),
        Entry::item("Git: Blame File", "show_git_blame", by_id.clone()),
        Entry::item("Git: Stage File", "git_stage_file", by_id.clone()),
        Entry::item("Git: Unstage File", "git_unstage_file", by_id),
    ]
}

/// The git entries appended to the sidebar context menu of file `path`
/// when it is in a git work tree: a separator, Stage File and Unstage
/// File.
pub fn git_sidebar_entries(path: &Path) -> Vec<Entry> {
    let by_path = json!({ "path": path.to_string_lossy() });
    vec![
        Entry::separator(),
        Entry::item("Git: Stage File", "git_stage_file", by_path.clone()),
        Entry::item("Git: Unstage File", "git_unstage_file", by_path),
    ]
}

/// The sidebar context menu for `target`: a folder (`is_dir`) or a file;
/// `is_root` for a top-level folder, which cannot be renamed or deleted
/// from here.
pub fn sidebar_menu(target: &Path, is_dir: bool, is_root: bool) -> Vec<Entry> {
    let dir = if is_dir {
        target
    } else {
        target.parent().unwrap_or(target)
    };
    let path = target.to_string_lossy();
    let by_path = json!({ "path": path });
    vec![
        Entry::item(
            "New File",
            "sidebar_new_file",
            json!({ "dir": dir.to_string_lossy() }),
        ),
        Entry::item(
            "New Folder\u{2026}",
            "sidebar_new_folder",
            json!({ "dir": dir.to_string_lossy() }),
        ),
        Entry::separator(),
        Entry::item("Rename\u{2026}", "sidebar_rename", by_path.clone()).enabled(!is_root),
        Entry::item("Delete", "sidebar_delete", by_path.clone()).enabled(!is_root),
        Entry::separator(),
        Entry::item(
            &format!("Reveal in {}", file_manager_name()),
            "sidebar_reveal",
            by_path.clone(),
        ),
        Entry::item("Copy Path", "sidebar_copy_path", by_path),
    ]
}

/// What the status bar menus need to know about the active document.
#[derive(Debug, Clone, PartialEq)]
pub struct StatusMenuState {
    /// `translate_tabs_to_spaces`.
    pub translate_tabs: bool,
    /// `tab_size`.
    pub tab_size: usize,
    /// The document's line endings.
    pub line_ending: LineEnding,
    /// The encoding label ([`crate::file_format::encoding_label`]).
    pub encoding: String,
    /// The syntax name.
    pub syntax: String,
    /// Every syntax: `(name, base scope)`, sorted by name.
    pub syntaxes: Vec<(String, String)>,
    /// The document has a file to reopen.
    pub can_reopen: bool,
}

/// The menu of a status bar segment (`indentation`, `line_endings`,
/// `encoding`, `syntax`); empty for other names.
pub fn status_menu(segment: &str, st: &StatusMenuState) -> Vec<Entry> {
    match segment {
        "indentation" => {
            let mut out = vec![
                Entry::item(
                    "Indent Using Spaces",
                    "toggle_setting",
                    json!({ "setting": "translate_tabs_to_spaces" }),
                )
                .checked(st.translate_tabs),
                Entry::separator(),
            ];
            for n in 1..=8usize {
                out.push(
                    Entry::item(
                        &format!("Tab Width: {n}"),
                        "set_setting",
                        json!({ "setting": "tab_size", "value": n }),
                    )
                    .checked(st.tab_size == n),
                );
            }
            out.push(Entry::separator());
            out.push(Entry::item(
                "Convert Indentation to Spaces",
                "expand_tabs",
                json!({ "set_translate_tabs": true }),
            ));
            out.push(Entry::item(
                "Convert Indentation to Tabs",
                "unexpand_tabs",
                json!({ "set_translate_tabs": true }),
            ));
            out
        }
        "line_endings" => [
            (LineEnding::Unix, "unix"),
            (LineEnding::Windows, "windows"),
            (LineEnding::Mac, "cr"),
        ]
        .into_iter()
        .map(|(le, ty)| {
            Entry::item(
                line_ending_label(le),
                "set_line_endings",
                json!({ "type": ty }),
            )
            .checked(st.line_ending == le)
        })
        .collect(),
        "encoding" => {
            let save: Vec<Entry> = ENCODING_LABELS
                .iter()
                .map(|l| {
                    Entry::item(l, "set_encoding", json!({ "encoding": l }))
                        .checked(st.encoding == *l)
                })
                .collect();
            let reopen: Vec<Entry> = ENCODING_LABELS
                .iter()
                .map(|l| Entry::item(l, "reopen_with_encoding", json!({ "encoding": l })))
                .collect();
            vec![
                Entry::submenu("Save with Encoding", save),
                Entry::submenu("Reopen with Encoding", reopen).enabled(st.can_reopen),
            ]
        }
        "syntax" => st
            .syntaxes
            .iter()
            .map(|(name, scope)| {
                Entry::item(name, "set_file_type", json!({ "syntax": scope }))
                    .checked(*name == st.syntax)
            })
            .collect(),
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hl_commands::Menu;
    use hl_resources::Platform as ResPlatform;

    fn shortcuts(km: &Keymap) -> Shortcuts<'_> {
        Shortcuts::new(km, Platform::Osx)
    }

    fn captions(es: &[Entry]) -> Vec<&str> {
        es.iter()
            .map(|e| if e.separator { "-" } else { e.caption.as_str() })
            .collect()
    }

    fn resolved(id: &str, caption: &str, cmd: Option<&str>) -> ResolvedItem {
        ResolvedItem {
            id: Some(id.into()),
            caption: caption.into(),
            mnemonic: None,
            command: cmd.map(str::to_owned),
            args: json!({}),
            enabled: true,
            checkbox: false,
            checked: false,
            visible: true,
            separator: false,
            children: Vec::new(),
        }
    }

    #[test]
    fn shortcut_text_is_the_first_binding() {
        let km = Keymap::hyperlime_default(Platform::Osx);
        let sc = shortcuts(&km);
        assert_eq!(sc.text("save", &Value::Null).as_deref(), Some("\u{2318}S"));
        assert_eq!(sc.text("no_such_command", &Value::Null), None);
        let win = Keymap::hyperlime_default(Platform::Windows);
        assert_eq!(
            Shortcuts::new(&win, Platform::Windows)
                .text("save", &Value::Null)
                .as_deref(),
            Some("Ctrl+S")
        );
    }

    #[test]
    fn resolved_items_keep_state_shortcuts_and_drop_hidden_ones() {
        let km = Keymap::hyperlime_default(Platform::Osx);
        let mut save = resolved("save", "Save", Some("save"));
        save.enabled = false;
        let mut wrap = resolved("w", "Word Wrap", Some("toggle_setting"));
        wrap.args = json!({"setting": "word_wrap"});
        wrap.checked = true;
        let mut hidden = resolved("h", "Hidden", Some("x"));
        hidden.visible = false;
        let sep = ResolvedItem {
            separator: true,
            caption: String::new(),
            ..resolved("s", "", None)
        };
        let items = vec![
            sep.clone(),
            save,
            hidden,
            sep.clone(),
            sep.clone(),
            wrap,
            sep,
        ];
        let es = from_resolved(&items, &shortcuts(&km), &HashMap::new());
        assert_eq!(captions(&es), ["Save", "-", "Word Wrap"]);
        assert!(!es[0].enabled);
        assert_eq!(es[0].shortcut.as_deref(), Some("\u{2318}S"));
        assert_eq!(es[0].caption_with_shortcut(), "Save    \u{2318}S");
        assert!(es[2].checked && es[2].enabled);
        assert_eq!(es[2].args, json!({"setting": "word_wrap"}));
    }

    #[test]
    fn dynamic_children_replace_an_empty_submenu() {
        let km = Keymap::hyperlime_default(Platform::Osx);
        let mut sub = resolved("build_system", "Build System", None);
        sub.visible = false; // no children in the file
        let mut dynamic = HashMap::new();
        dynamic.insert(
            "build_system",
            build_system_entries(
                &[("Make".into(), "Packages/X/Make.sublime-build".into())],
                None,
            ),
        );
        let es = from_resolved(&[sub], &shortcuts(&km), &dynamic);
        assert_eq!(es.len(), 1);
        assert!(es[0].is_submenu());
        assert_eq!(captions(&es[0].children), ["Automatic", "-", "Make"]);
    }

    #[test]
    fn build_system_submenu_checks_the_current_one() {
        let systems = vec![
            (
                "Make".to_string(),
                "Packages/X/Make.sublime-build".to_string(),
            ),
            (
                "Rust".to_string(),
                "Packages/Hyperlime/Rust.sublime-build".to_string(),
            ),
        ];
        let auto = build_system_entries(&systems, None);
        assert_eq!(
            auto.iter()
                .filter(|e| e.checked)
                .map(|e| e.caption.as_str())
                .collect::<Vec<_>>(),
            ["Automatic"]
        );
        let rust = build_system_entries(&systems, Some("Rust"));
        assert_eq!(
            rust.iter()
                .filter(|e| e.checked)
                .map(|e| e.caption.as_str())
                .collect::<Vec<_>>(),
            ["Rust"]
        );
        let last = rust.last().unwrap();
        assert_eq!(last.command.as_deref(), Some("set_build_system"));
        assert_eq!(
            last.args,
            json!({"file": "Packages/Hyperlime/Rust.sublime-build"})
        );
    }

    #[test]
    fn builtin_main_menu_merges_with_package_overlays() {
        let mut m = Menu::builtin_main(ResPlatform::Osx);
        m.add_source(
            "User/Main.sublime-menu",
            r#"[{"id":"tools","children":[{"caption":"Mine","command":"x"}]},
                {"id":"mine","caption":"Mine","children":[{"caption":"A","command":"a"}]}]"#,
            ResPlatform::Osx,
        );
        let tools = m
            .items
            .iter()
            .find(|i| i.id.as_deref() == Some("tools"))
            .unwrap();
        assert_eq!(tools.caption.as_deref(), Some("Tools"));
        assert_eq!(
            tools.children.last().and_then(|c| c.caption.as_deref()),
            Some("Mine")
        );
        assert_eq!(
            m.items.last().and_then(|i| i.caption.as_deref()),
            Some("Mine")
        );
        assert!(m.errors.is_empty());
    }

    #[test]
    fn tab_menu_enables_by_position() {
        let km = Keymap::hyperlime_default(Platform::Osx);
        let sc = shortcuts(&km);
        let es = tab_menu(&sc, 7, 0, 3, true, 1, 0);
        assert_eq!(
            captions(&es),
            [
                "Close",
                "Close Other Tabs",
                "Close Tabs to the Right",
                "-",
                "New File",
                "Reveal in Side Bar"
            ]
        );
        assert!(es.iter().filter(|e| !e.separator).all(|e| e.enabled));
        assert_eq!(es[0].args, json!({"id": 7}));
        assert_eq!(es[0].shortcut.as_deref(), Some("\u{2318}W"));
        let last = tab_menu(&sc, 7, 2, 3, false, 1, 0);
        assert!(!last[2].enabled && !last[5].enabled && last[1].enabled);
        let only = tab_menu(&sc, 7, 0, 1, true, 1, 0);
        assert!(!only[1].enabled && !only[2].enabled);
    }

    #[test]
    fn tab_menu_lists_the_other_groups() {
        let km = Keymap::hyperlime_default(Platform::Osx);
        let sc = shortcuts(&km);
        let es = tab_menu(&sc, 7, 0, 3, true, 3, 1);
        let sub = es.iter().find(|e| e.caption == "Move to Group").unwrap();
        assert!(sub.is_submenu());
        assert_eq!(captions(&sub.children), ["Group 1", "Group 3"]);
        assert_eq!(sub.children[1].command.as_deref(), Some("move_to_group"));
        assert_eq!(sub.children[1].args, json!({"id": 7, "group": 2}));
    }

    #[test]
    fn sidebar_menu_targets_the_folder_or_the_files_parent() {
        let file = sidebar_menu(Path::new("/p/src/a.rs"), false, false);
        assert_eq!(
            captions(&file),
            [
                "New File",
                "New Folder\u{2026}",
                "-",
                "Rename\u{2026}",
                "Delete",
                "-",
                &format!("Reveal in {}", file_manager_name()),
                "Copy Path"
            ]
        );
        assert_eq!(file[0].args, json!({"dir": "/p/src"}));
        assert_eq!(file[3].args, json!({"path": "/p/src/a.rs"}));
        let dir = sidebar_menu(Path::new("/p/src"), true, false);
        assert_eq!(dir[0].args, json!({"dir": "/p/src"}));
        let root = sidebar_menu(Path::new("/p"), true, true);
        assert!(!root[3].enabled && !root[4].enabled && root[0].enabled);
        let vcs = git_sidebar_entries(Path::new("/p/src/a.rs"));
        assert_eq!(
            captions(&vcs),
            ["-", "Git: Stage File", "Git: Unstage File"]
        );
        assert_eq!(vcs[1].command.as_deref(), Some("git_stage_file"));
        assert_eq!(vcs[2].args, json!({"path": "/p/src/a.rs"}));
    }

    fn state() -> StatusMenuState {
        StatusMenuState {
            translate_tabs: true,
            tab_size: 4,
            line_ending: LineEnding::Windows,
            encoding: "UTF-8 with BOM".into(),
            syntax: "Rust".into(),
            syntaxes: vec![
                ("Plain Text".into(), "text.plain".into()),
                ("Rust".into(), "source.rust".into()),
            ],
            can_reopen: true,
        }
    }

    fn checked(es: &[Entry]) -> Vec<&str> {
        es.iter()
            .filter(|e| e.checked)
            .map(|e| e.caption.as_str())
            .collect()
    }

    #[test]
    fn indentation_menu() {
        let es = status_menu("indentation", &state());
        assert_eq!(es[0].caption, "Indent Using Spaces");
        assert!(es[0].checked);
        assert_eq!(es[0].command.as_deref(), Some("toggle_setting"));
        let widths: Vec<_> = es
            .iter()
            .filter(|e| e.caption.starts_with("Tab Width"))
            .collect();
        assert_eq!(widths.len(), 8);
        assert_eq!(widths[0].caption, "Tab Width: 1");
        assert_eq!(widths[7].args, json!({"setting": "tab_size", "value": 8}));
        assert_eq!(checked(&es), ["Indent Using Spaces", "Tab Width: 4"]);
        let tail: Vec<_> = es
            .iter()
            .rev()
            .take(2)
            .map(|e| e.command.clone().unwrap())
            .collect();
        assert_eq!(tail, ["unexpand_tabs", "expand_tabs"]);
        let mut tabs = state();
        tabs.translate_tabs = false;
        tabs.tab_size = 8;
        assert_eq!(
            checked(&status_menu("indentation", &tabs)),
            ["Tab Width: 8"]
        );
    }

    #[test]
    fn line_endings_menu() {
        let es = status_menu("line_endings", &state());
        assert_eq!(captions(&es), ["Unix", "Windows", "Mac OS 9"]);
        assert_eq!(checked(&es), ["Windows"]);
        assert_eq!(es[2].args, json!({"type": "cr"}));
        assert_eq!(es[2].command.as_deref(), Some("set_line_endings"));
    }

    #[test]
    fn encoding_menu() {
        let es = status_menu("encoding", &state());
        assert_eq!(
            captions(&es),
            ["Save with Encoding", "Reopen with Encoding"]
        );
        assert!(es.iter().all(Entry::is_submenu));
        let save = &es[0].children;
        assert_eq!(save[0].caption, "UTF-8");
        assert!(save.iter().any(|e| e.caption == "Western (Windows 1252)"));
        assert_eq!(checked(save), ["UTF-8 with BOM"]);
        assert_eq!(save[1].command.as_deref(), Some("set_encoding"));
        assert_eq!(
            es[1].children[1].command.as_deref(),
            Some("reopen_with_encoding")
        );
        assert!(es[1].enabled);
        let mut st = state();
        st.can_reopen = false;
        assert!(!status_menu("encoding", &st)[1].enabled);
    }

    #[test]
    fn syntax_menu_lists_every_syntax() {
        let es = status_menu("syntax", &state());
        assert_eq!(captions(&es), ["Plain Text", "Rust"]);
        assert_eq!(checked(&es), ["Rust"]);
        assert_eq!(es[1].command.as_deref(), Some("set_file_type"));
        assert_eq!(es[1].args, json!({"syntax": "source.rust"}));
        assert!(status_menu("nope", &state()).is_empty());
    }
}
