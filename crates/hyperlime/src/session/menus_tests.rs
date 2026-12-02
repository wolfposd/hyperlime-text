//! Tests of the session's menu entries (included by `menus.rs`).

use serde_json::json;

use super::*;
use crate::paths::DataDirs;

fn session() -> (tempfile::TempDir, Session) {
    let t = tempfile::tempdir().unwrap();
    let p = t.path().join("a.rs");
    std::fs::write(&p, "fn main() {}\n").unwrap();
    let s = Session::with_args(DataDirs::at(t.path().join("data")), &[p], &[], false).unwrap();
    (t, s)
}

fn find<'a>(es: &'a [Entry], caption: &str) -> &'a Entry {
    es.iter().find(|e| e.caption == caption).unwrap_or_else(|| {
        panic!(
            "no {caption} in {:?}",
            es.iter().map(|e| &e.caption).collect::<Vec<_>>()
        )
    })
}

#[test]
fn main_menu_has_the_top_level_menus_with_shortcuts() {
    let (_t, mut s) = session();
    let m = s.main_menu_entries();
    let tops: Vec<&str> = m.iter().map(|e| e.caption.as_str()).collect();
    assert_eq!(
        tops,
        [
            "File",
            "Edit",
            "Selection",
            "Find",
            "View",
            "Goto",
            "Tools",
            "Preferences",
            "Help"
        ]
    );
    let file = find(&m, "File");
    let save = find(&file.children, "Save");
    assert_eq!(save.command.as_deref(), Some("save"));
    assert!(save.enabled);
    // The shortcut is displayed for the host platform: ⌘S on macOS, Ctrl+S
    // on Windows and Linux.
    let want_shortcut = if cfg!(target_os = "macos") {
        "\u{2318}S"
    } else {
        "Ctrl+S"
    };
    assert_eq!(save.shortcut.as_deref(), Some(want_shortcut));
    assert_eq!(
        file.children.iter().filter(|e| e.caption == "Save").count(),
        1
    );
}

#[test]
fn view_menu_checkboxes_follow_settings_and_layout_submenu_exists() {
    let (_t, mut s) = session();
    let m = s.main_menu_entries();
    let view = find(&m, "View");
    let wrap = find(&view.children, "Word Wrap");
    assert!(wrap.checkbox && !wrap.checked);
    let layout = find(&view.children, "Layout");
    assert!(layout.is_submenu());
    let cols = find(&layout.children, "Columns: 2");
    assert_eq!(cols.command.as_deref(), Some("set_layout"));
    s.run_command("toggle_setting", &json!({"setting": "word_wrap"}));
    let m = s.main_menu_entries();
    let wrap = find(&find(&m, "View").children, "Word Wrap").clone();
    assert!(wrap.checked);
    // Running the menu item's own command toggles it back.
    s.run_command(wrap.command.as_deref().unwrap(), &wrap.args);
    let m = s.main_menu_entries();
    assert!(!find(&find(&m, "View").children, "Word Wrap").checked);
    // Layout items run through the registry.
    s.run_command("set_layout", &cols.args);
    assert_eq!(s.window().groups.len(), 2);
}

#[test]
fn tools_menu_lists_build_systems_with_the_current_one_checked() {
    let (_t, mut s) = session();
    let m = s.main_menu_entries();
    let tools = find(&m, "Tools");
    let bs = find(&tools.children, "Build System");
    assert!(bs.is_submenu());
    assert_eq!(bs.children[0].caption, "Automatic");
    assert!(bs.children[0].checked);
    let rust = bs
        .children
        .iter()
        .find(|e| e.caption == "Rust")
        .expect("Rust build system");
    assert!(!rust.checked);
    s.run_command(rust.command.as_deref().unwrap(), &rust.args);
    let m = s.main_menu_entries();
    let bs = find(&find(&m, "Tools").children, "Build System").clone();
    assert!(!bs.children[0].checked);
    let checked: Vec<&str> = bs
        .children
        .iter()
        .filter(|e| e.checked)
        .map(|e| e.caption.as_str())
        .collect();
    assert_eq!(checked, ["Rust"]);
}

#[test]
fn unregistered_commands_are_listed_but_disabled() {
    let (_t, s) = session();
    let mut menu = Menu::default();
    menu.add_source(
        "t",
        r#"[{"id":"x","caption":"X","children":[{"caption":"Nope","command":"no_such_command"}]}]"#,
        s.platform,
    );
    let env = hl_commands::Env {
        app: &(),
        window: &s.win,
        view: Some(&s.doc),
    };
    let items = menu.resolve(&s.reg, &env);
    let es = menu_model::from_resolved(&items, &s.shortcuts(), &HashMap::new());
    assert_eq!(es[0].children[0].caption, "Nope");
    assert!(!es[0].children[0].enabled);
}

#[test]
fn tab_and_status_entries_reflect_the_document() {
    let (_t, s) = session();
    let id = s.active_id();
    let tab = s.tab_menu_entries(id);
    assert_eq!(tab[0].args, json!({"id": id}));
    assert!(!find(&tab, "Close Other Tabs").enabled);
    assert!(find(&tab, "Reveal in Side Bar").enabled);
    assert!(s.tab_menu_entries(9999).is_empty());
    let syn = s.status_menu_entries("syntax");
    assert!(syn.len() > 20);
    let rust = find(&syn, "Rust");
    assert!(rust.checked);
    assert_eq!(rust.args, json!({"syntax": "source.rust"}));
    let le = s.status_menu_entries("line_endings");
    assert!(find(&le, "Unix").checked);
    let enc = s.status_menu_entries("encoding");
    let save = &find(&enc, "Save with Encoding").children;
    assert!(find(save, "UTF-8").checked);
    assert!(find(&enc, "Reopen with Encoding").enabled);
    let ind = s.status_menu_entries("indentation");
    assert!(
        ind.iter()
            .any(|e| e.checked && e.caption.starts_with("Tab Width"))
    );
}

#[test]
fn context_menu_entries_come_from_the_context_file() {
    let (_t, mut s) = session();
    let cm = s.context_menu_entries();
    let caps: Vec<&str> = cm
        .iter()
        .filter(|e| !e.separator)
        .map(|e| e.caption.as_str())
        .collect();
    assert_eq!(caps, ["Cut", "Copy", "Paste", "Select All"]);
    assert!(cm.iter().any(|e| e.separator));
    assert!(find(&cm, "Copy").shortcut.is_some());
}
