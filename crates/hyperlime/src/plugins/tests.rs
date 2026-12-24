//! The API and the event watcher against headless windows (no Python).

use std::path::PathBuf;

use serde_json::{Value, json};

use super::*;
use crate::paths::DataDirs;
use crate::session::RunResult;
use crate::shell::Shell;

/// Windows for tests, first = focused.
struct Ws {
    shells: Vec<Shell>,
}

impl Workspace for Ws {
    fn shell(&mut self, key: u64) -> Option<&mut crate::shell::Shell> {
        self.shells.iter_mut().find(|w| w.session.key() == key)
    }
    fn window_keys(&self) -> Vec<u64> {
        self.shells.iter().map(|s| s.session.key()).collect()
    }
    fn session(&mut self, key: u64) -> Option<&mut Session> {
        self.shells
            .iter_mut()
            .find(|s| s.session.key() == key)
            .map(|s| &mut s.session)
    }
    fn session_ref(&self, key: u64) -> Option<&Session> {
        self.shells
            .iter()
            .find(|s| s.session.key() == key)
            .map(|s| &s.session)
    }
    fn run_command(&mut self, key: u64, name: &str, args: &Value) {
        if let Some(s) = self.shells.iter_mut().find(|s| s.session.key() == key) {
            s.run_command(name, args);
        }
    }
}

struct Fx {
    _t: tempfile::TempDir,
    root: PathBuf,
    ws: Ws,
    st: ApiState,
}

fn fx(text: &str) -> Fx {
    let t = tempfile::tempdir().unwrap();
    // Canonical (`/var` is a symlink to `/private/var` on macOS), like the
    // folders and the project index.
    let root = std::fs::canonicalize(t.path()).unwrap().join("proj");
    std::fs::create_dir_all(&root).unwrap();
    let file = root.join("a.txt");
    std::fs::write(&file, text).unwrap();
    let session = Session::with_args(
        DataDirs::at(t.path().join("data")),
        &[file],
        std::slice::from_ref(&root),
        false,
    )
    .unwrap();
    Fx {
        _t: t,
        root,
        ws: Ws {
            shells: vec![Shell::new(session)],
        },
        st: ApiState::default(),
    }
}

impl Fx {
    fn key(&self) -> u64 {
        self.ws.shells[0].session.key()
    }
    fn view(&self) -> u64 {
        let s = &self.ws.shells[0].session;
        view_id(s.key(), s.active_id())
    }
    fn call(&mut self, m: &str, p: Value) -> Result<Value, String> {
        api::serve(&mut self.ws, &mut self.st, m, p)
    }
    fn ok(&mut self, m: &str, p: Value) -> Value {
        self.call(m, p).unwrap_or_else(|e| panic!("{m}: {e}"))
    }
    fn text(&self) -> String {
        self.ws.shells[0].session.doc.view().buffer().text()
    }
}

#[test]
fn clone_file_makes_a_second_view_that_follows_the_text() {
    let mut f = fx("abc");
    let a = f.view();
    f.ws.shells[0].run_command("clone_file", &Value::Null);
    let b = f.view();
    assert_ne!(a, b);
    let k = f.key();
    // One buffer, named by its first view.
    assert_eq!(f.ok("view.buffer_id", json!({"view_id": b})), json!(a));
    assert_eq!(f.ok("view.clones", json!({"view_id": a})), json!([b]));
    assert_eq!(f.ok("view.clones", json!({"view_id": b})), json!([a]));
    assert_eq!(f.ok("view.is_primary", json!({"view_id": a})), json!(true));
    assert_eq!(f.ok("view.is_primary", json!({"view_id": b})), json!(false));
    assert_eq!(f.ok("window.views", json!({"window_id": k})), json!([a, b]));
    let text = |f: &mut Fx, v: u64| f.ok("view.substr", json!({"view_id": v, "region": [0, 100]}));
    let dirty = |f: &mut Fx, v: u64| f.ok("view.is_dirty", json!({"view_id": v}));

    // Typing in the clone shows in the first view.
    f.ws.shells[0].run_command("insert", &json!({"characters": "X"}));
    assert_eq!(text(&mut f, b), json!("Xabc"));
    assert_eq!(text(&mut f, a), json!("Xabc"));
    assert_eq!(
        (dirty(&mut f, a), dirty(&mut f, b)),
        (json!(true), json!(true))
    );

    // And the other way round, with a plugin-style edit through the API.
    let (_, da) = split_view_id(a);
    f.ws.shells[0].session.activate(da);
    f.ws.shells[0].run_command("move_to", &json!({"to": "eof"}));
    f.ws.shells[0].run_command("insert", &json!({"characters": "!"}));
    assert_eq!(text(&mut f, b), json!("Xabc!"));
    // Undo in either view takes the text back in both.
    f.ws.shells[0].run_command("undo", &Value::Null);
    assert_eq!(text(&mut f, a), json!("Xabc"));
    assert_eq!(text(&mut f, b), json!("Xabc"));

    // Saving one saves both.
    f.ws.shells[0].run_command("save", &Value::Null);
    assert_eq!(
        (dirty(&mut f, a), dirty(&mut f, b)),
        (json!(false), json!(false))
    );
    assert_eq!(
        std::fs::read_to_string(f.root.join("a.txt")).unwrap(),
        "Xabc"
    );

    // Undoing back to the saved text leaves both clean again.
    f.ws.shells[0].run_command("insert", &json!({"characters": "Y"}));
    assert_eq!(dirty(&mut f, b), json!(true));
    f.ws.shells[0].run_command("undo", &Value::Null);
    assert_eq!(
        (dirty(&mut f, a), dirty(&mut f, b)),
        (json!(false), json!(false))
    );

    // Closing the clone leaves a plain view.
    assert_eq!(f.ok("view.close", json!({"view_id": b})), json!(true));
    assert_eq!(f.ok("view.clones", json!({"view_id": a})), json!([]));
    assert_eq!(f.ok("view.buffer_id", json!({"view_id": a})), json!(a));
}

#[test]
fn a_plugin_edit_of_a_clone_reaches_the_other_view_when_the_window_is_touched() {
    let mut f = fx("abc");
    let a = f.view();
    f.ws.shells[0].run_command("clone_file", &Value::Null);
    let b = f.view();
    f.st.set_edit(Some((7, b)));
    f.ws.shells[0]
        .session
        .doc
        .view_mut()
        .begin_edit("plugin_cmd");
    f.ok(
        "view.insert",
        json!({"view_id": b, "edit_token": 7, "point": 3, "text": "!"}),
    );
    f.ws.shells[0].session.doc.view_mut().end_edit();
    let k = f.key();
    f.ws.touched(k);
    assert_eq!(
        f.ok("view.substr", json!({"view_id": a, "region": [0, 10]})),
        json!("abc!")
    );
}

#[test]
fn closing_a_clone_with_unsaved_text_asks_nothing_and_loses_nothing() {
    let mut f = fx("abc");
    let a = f.view();
    f.ws.shells[0].run_command("clone_file", &Value::Null);
    let b = f.view();
    f.ws.shells[0].run_command("insert", &json!({"characters": "X"}));
    assert_eq!(f.ok("view.close", json!({"view_id": a})), json!(true));
    // The primary went; the survivor is primary now and keeps the text.
    assert_eq!(f.ok("view.is_primary", json!({"view_id": b})), json!(true));
    assert_eq!(f.text(), "Xabc");
    assert_eq!(f.ok("view.is_dirty", json!({"view_id": b})), json!(true));
}

#[test]
fn export_to_html_styles_scopes_and_escapes() {
    let mut f = fx_as("a.py", "x = 'a<b'  # c\n\tz\n");
    let v = f.view();
    let all = f.ok("view.export_html", json!({"view_id": v}));
    let all = all.as_str().unwrap();
    assert!(all.contains("&lt;"), "{all}");
    assert!(all.contains("<span style=\""), "{all}");
    assert!(all.contains("<br>"), "{all}");
    // Two spaces keep their width; tabs become tab-size non-breaking spaces.
    assert!(all.contains(" &nbsp;"), "{all}");
    assert!(all.contains("&nbsp;&nbsp;&nbsp;&nbsp;z"), "{all}");
    assert!(!all.contains("<div"), "{all}");
    // Only the asked region, in a wrapper with the view's colours and font.
    let part = f.ok(
        "view.export_html",
        json!({"view_id": v, "regions": [[0, 1]], "enclosing_tags": true}),
    );
    let part = part.as_str().unwrap();
    assert!(part.starts_with("<div style=\"color:#"), "{part}");
    assert!(part.contains("background-color:#"), "{part}");
    assert!(
        part.contains("font-family:") && part.contains("font-size:"),
        "{part}"
    );
    assert!(part.ends_with("x</div>"), "{part}");
    let bare = f.ok(
        "view.export_html",
        json!({"view_id": v, "enclosing_tags": true, "font_size": false, "font_family": false}),
    );
    assert!(!bare.as_str().unwrap().contains("font-"), "{bare}");
    // The scheme's global colours.
    let st = f.ok("view.style", json!({"view_id": v}));
    assert!(st["background"].as_str().unwrap().starts_with('#'));
    assert!(st["foreground"].as_str().unwrap().starts_with('#'));
}

#[test]
fn a_plugin_can_record_a_jump_with_view_run_command() {
    let mut f = fx("one\ntwo\nthree\n");
    let v = f.view();
    f.ok(
        "view.run_command",
        json!({"view_id": v, "name": "add_jump_record", "args": {"selection": [[5, 5]]}}),
    );
    f.ws.shells[0].run_command("move_to", &json!({"to": "eof"}));
    f.ws.shells[0].run_command("jump_back", &Value::Null);
    let sel = f.ws.shells[0].session.doc.view().selection().clone();
    assert_eq!(sel.iter().map(|r| (r.a, r.b)).collect::<Vec<_>>(), [(5, 5)]);
}

#[test]
fn meta_info_gives_the_syntax_preferences_at_a_point() {
    let mut f = fx_as("a.rs", "fn main() {}\n");
    let v = f.view();
    let vars = f.ok(
        "view.meta_info",
        json!({"view_id": v, "key": "shellVariables", "point": 0}),
    );
    let comment = vars
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["name"] == "TM_COMMENT_START")
        .unwrap_or_else(|| panic!("no TM_COMMENT_START in {vars}"));
    assert_eq!(comment["value"], json!("// "));
    assert!(
        f.ok(
            "view.meta_info",
            json!({"view_id": v, "key": "noSuchSetting", "point": 0})
        )
        .is_null()
    );
}

#[test]
fn view_ids_round_trip() {
    assert_eq!(split_view_id(view_id(3, 17)), (3, 17));
    assert_ne!(view_id(1, 2), view_id(2, 1));
}

#[test]
fn app_and_window_basics() {
    let mut f = fx("hello\nworld\n");
    let (k, v) = (f.key(), f.view());
    assert_eq!(f.ok("app.windows", json!({})), json!([k]));
    assert_eq!(f.ok("app.active_window", json!({})), json!(k));
    assert_eq!(
        f.ok("window.active_view", json!({"window_id": k})),
        json!(v)
    );
    assert_eq!(f.ok("window.views", json!({"window_id": k})), json!([v]));
    assert_eq!(f.ok("window.num_groups", json!({"window_id": k})), json!(1));
    assert_eq!(
        f.ok(
            "window.get_view_index",
            json!({"window_id": k, "view_id": v})
        ),
        json!([0, 0])
    );
    assert_eq!(
        f.ok("window.folders", json!({"window_id": k})),
        json!([f.root.canonicalize().unwrap()])
    );
    let vars = f.ok("window.extract_variables", json!({"window_id": k}));
    assert_eq!(vars["file_name"], json!("a.txt"));
    assert_eq!(vars["file_extension"], json!("txt"));
    assert!(f.call("window.views", json!({"window_id": 999})).is_err());
    assert!(f.call("nope.x", json!({})).unwrap_err().contains("unknown"));
}

#[test]
fn reading_text_and_geometry() {
    let mut f = fx("hello\nworld\n");
    let v = f.view();
    assert_eq!(f.ok("view.size", json!({"view_id": v})), json!(12));
    assert_eq!(
        f.ok("view.substr", json!({"view_id": v, "region": [6, 11]})),
        json!("world")
    );
    assert_eq!(
        f.ok("view.substr", json!({"view_id": v, "region": 1})),
        json!("e")
    );
    assert_eq!(
        f.ok("view.rowcol", json!({"view_id": v, "point": 8})),
        json!([1, 2])
    );
    assert_eq!(
        f.ok("view.text_point", json!({"view_id": v, "row": 1, "col": 2})),
        json!(8)
    );
    assert_eq!(
        f.ok("view.line", json!({"view_id": v, "region": [7, 7]})),
        json!([6, 11])
    );
    assert_eq!(
        f.ok("view.full_line", json!({"view_id": v, "region": [7, 7]})),
        json!([6, 12])
    );
    assert_eq!(
        f.ok("view.lines", json!({"view_id": v, "region": [2, 8]})),
        json!([[0, 5], [6, 11]])
    );
    assert_eq!(
        f.ok(
            "view.split_by_newlines",
            json!({"view_id": v, "region": [2, 8]})
        ),
        json!([[2, 5], [6, 8]])
    );
    assert!(
        f.ok("view.file_name", json!({"view_id": v}))
            .as_str()
            .unwrap()
            .ends_with("a.txt")
    );
    assert_eq!(
        f.ok("view.line_endings", json!({"view_id": v})),
        json!("Unix")
    );
    assert_eq!(f.ok("view.encoding", json!({"view_id": v})), json!("UTF-8"));
    assert_eq!(f.ok("view.is_valid", json!({"view_id": v})), json!(true));
    assert_eq!(
        f.ok("view.is_valid", json!({"view_id": v + 1})),
        json!(false)
    );
}

#[test]
fn edits_need_the_running_commands_token() {
    let mut f = fx("abc");
    let v = f.view();
    let e = f.call(
        "view.insert",
        json!({"view_id": v, "edit_token": 1, "point": 0, "text": "x"}),
    );
    assert_eq!(e, Err("invalid edit".into()));
    f.st.set_edit(Some((7, v)));
    f.ws.shells[0]
        .session
        .doc
        .view_mut()
        .begin_edit("plugin_cmd");
    f.ok(
        "view.insert",
        json!({"view_id": v, "edit_token": 7, "point": 0, "text": ">>"}),
    );
    f.ok(
        "view.replace",
        json!({"view_id": v, "edit_token": 7, "region": [2, 3], "text": "A"}),
    );
    f.ok(
        "view.erase",
        json!({"view_id": v, "edit_token": 7, "region": [4, 5]}),
    );
    f.ws.shells[0].session.doc.view_mut().end_edit();
    assert_eq!(f.text(), ">>Ab");
    assert!(f.st.touched.contains(&f.key()));
    // One undo step.
    f.ws.shells[0].run_command("undo", &Value::Null);
    assert_eq!(f.text(), "abc");
}

#[test]
fn selection_round_trip() {
    let mut f = fx("hello world");
    let v = f.view();
    f.ok(
        "view.sel_set",
        json!({"view_id": v, "regions": [[0, 5], [6, 6], [99, 99]]}),
    );
    assert_eq!(
        f.ok("view.sel", json!({"view_id": v})),
        json!([[0, 5], [6, 6], [11, 11]])
    );
}

#[test]
fn a_cleared_selection_is_empty_until_something_is_selected() {
    let mut f = fx("hello world");
    let v = f.view();
    let set = |f: &mut Fx, r: Value| {
        f.ok("view.sel_set", json!({"view_id": v, "regions": r}));
    };
    let sel = |f: &mut Fx| f.ok("view.sel", json!({"view_id": v}));
    set(&mut f, json!([[3, 3]]));
    // `view.sel().clear()`: `add()` reads the list and appends to it, so no
    // caret may be left over at the start.
    set(&mut f, json!([]));
    assert_eq!(sel(&mut f), json!([]));
    set(&mut f, json!([[6, 6]]));
    assert_eq!(sel(&mut f), json!([[6, 6]]));
    // The user moving the caret selects something again.
    set(&mut f, json!([]));
    f.ws.shells[0].run_command("move", &json!({"by": "characters", "forward": true}));
    assert_eq!(sel(&mut f), json!([[1, 1]]));
}

#[test]
fn settings_of_a_closed_view_are_empty() {
    let mut f = fx("x");
    let t = json!({"view": f.view() + 1000});
    for (m, want) in [
        ("settings.get", Value::Null),
        ("settings.has", json!(false)),
        ("settings.set", Value::Null),
        ("settings.erase", Value::Null),
        ("settings.to_dict", json!({})),
    ] {
        let p = json!({"target": t, "key": "tab_size", "value": 1});
        assert_eq!(f.ok(m, p), want, "{m}");
    }
    for m in [
        "view.erase_status",
        "view.erase_regions",
        "view.hide_popup",
        "view.syntax",
    ] {
        let p = json!({"view_id": f.view() + 1000, "key": "k"});
        assert_eq!(f.ok(m, p), Value::Null, "{m}");
    }
}

#[test]
fn new_file_takes_a_syntax() {
    let mut f = fx("x");
    let w = f.key();
    let java = "Packages/Java/Java.sublime-syntax";
    let v = f.ok("window.new_file", json!({"window_id": w, "syntax": java}));
    let got = f.ok(
        "settings.get",
        json!({"target": {"view": v}, "key": "syntax"}),
    );
    assert_eq!(got, json!(java));
}

#[test]
fn settings_for_views_and_files() {
    let mut f = fx("x");
    let v = f.view();
    let t = json!({"view": v});
    f.ok(
        "settings.set",
        json!({"target": t, "key": "my_flag", "value": 3}),
    );
    assert_eq!(
        f.ok("settings.get", json!({"target": t, "key": "my_flag"})),
        json!(3)
    );
    assert_eq!(
        f.ok("settings.has", json!({"target": t, "key": "my_flag"})),
        json!(true)
    );
    // A real default comes through the layers.
    assert!(
        f.ok("settings.get", json!({"target": t, "key": "tab_size"}))
            .is_u64()
    );
    f.ok("settings.erase", json!({"target": t, "key": "my_flag"}));
    assert_eq!(
        f.ok("settings.get", json!({"target": t, "key": "my_flag"})),
        Value::Null
    );

    let file = json!({"file": "My Plugin.sublime-settings"});
    f.ok(
        "settings.set",
        json!({"target": file, "key": "a", "value": [1]}),
    );
    // The handle outlives the call: the edit is still there.
    assert_eq!(
        f.ok("settings.get", json!({"target": file, "key": "a"})),
        json!([1])
    );
    f.ok(
        "settings.save",
        json!({"file": "My Plugin.sublime-settings"}),
    );
    let user = f.ws.shells[0].session.dirs().user();
    let saved = std::fs::read_to_string(user.join("My Plugin.sublime-settings")).unwrap();
    assert!(saved.contains("\"a\""), "{saved}");
}

#[test]
fn statuses_and_regions() {
    let mut f = fx("0123456789");
    let v = f.view();
    f.ok(
        "view.set_status",
        json!({"view_id": v, "key": "lint", "value": "2 errors"}),
    );
    assert_eq!(
        f.ok("view.get_status", json!({"view_id": v, "key": "lint"})),
        json!("2 errors")
    );
    // The status lives on the document now (it moves with the view and is
    // dropped with it), and the window is marked touched for a redraw.
    assert_eq!(f.ws.shells[0].session.doc.plugin_status("lint"), "2 errors");
    assert!(f.st.touched.contains(&f.key()));
    // An empty value erases the entry.
    f.ok(
        "view.set_status",
        json!({"view_id": v, "key": "lint", "value": ""}),
    );
    assert_eq!(
        f.ok("view.get_status", json!({"view_id": v, "key": "lint"})),
        json!("")
    );
    f.ok(
        "view.set_status",
        json!({"view_id": v, "key": "lint", "value": "2 errors"}),
    );
    f.ok("view.erase_status", json!({"view_id": v, "key": "lint"}));
    assert_eq!(
        f.ok("view.get_status", json!({"view_id": v, "key": "lint"})),
        json!("")
    );

    f.ok(
        "view.add_regions",
        json!({
            "view_id": v, "key": "k", "regions": [[4, 6]],
            "scope": "region.redish", "icon": "dot", "flags": 64,
        }),
    );
    let pr = f.ws.shells[0].session.doc.plugin_region("k").unwrap();
    assert_eq!(pr.scope, "region.redish");
    assert_eq!(pr.icon, "dot");
    assert_eq!(pr.flags, 64);
    assert_eq!(pr.regions, vec![hl_text::Region::new(4, 6)]);
    assert!(f.st.touched.contains(&f.key()));
    // An edit before the regions moves them.
    f.st.set_edit(Some((1, v)));
    f.ok(
        "view.insert",
        json!({"view_id": v, "edit_token": 1, "point": 0, "text": "ab"}),
    );
    assert_eq!(
        f.ok("view.get_regions", json!({"view_id": v, "key": "k"})),
        json!([[6, 8]])
    );
    // The stored set was mapped forward too.
    assert_eq!(
        f.ws.shells[0]
            .session
            .doc
            .plugin_region("k")
            .unwrap()
            .regions,
        vec![hl_text::Region::new(6, 8)]
    );
    f.ok("view.erase_regions", json!({"view_id": v, "key": "k"}));
    assert_eq!(
        f.ok("view.get_regions", json!({"view_id": v, "key": "k"})),
        json!([])
    );
    assert!(f.ws.shells[0].session.doc.plugin_region("k").is_none());
}

#[test]
fn open_and_find_files() {
    let mut f = fx("x");
    let k = f.key();
    let b = f.root.join("b.txt");
    std::fs::write(&b, "one\ntwo\nthree\n").unwrap();
    let enc = format!("{}:2:3", b.display());
    let id = f.ok(
        "window.open_file",
        json!({"window_id": k, "path": enc, "flags": 1}),
    );
    assert_eq!(
        f.ok("window.find_open_file", json!({"window_id": k, "path": b})),
        id
    );
    let sel = f.ok("view.sel", json!({"view_id": id}));
    assert_eq!(sel, json!([[6, 6]]));
    assert_eq!(f.ok("window.active_view", json!({"window_id": k})), id);
    let missing = f.root.join("nope.txt");
    assert_eq!(
        f.ok(
            "window.find_open_file",
            json!({"window_id": k, "path": missing})
        ),
        json!(0)
    );
}

#[test]
fn split_encoded_positions() {
    use std::path::Path;
    let (p, pos) = api_split("/a/b.rs:12:4");
    assert_eq!((p.as_path(), pos), (Path::new("/a/b.rs"), Some((12, 4))));
    let (p, pos) = api_split("/a/b.rs:12");
    assert_eq!((p.as_path(), pos), (Path::new("/a/b.rs"), Some((12, 1))));
    let (p, pos) = api_split("/a/b.rs");
    assert_eq!((p.as_path(), pos), (Path::new("/a/b.rs"), None));
}

fn api_split(s: &str) -> (PathBuf, Option<(usize, usize)>) {
    api::split_encoded_for_tests(s)
}

#[test]
fn watcher_reports_changes_in_order() {
    let mut f = fx("abc");
    let v = f.view();
    let mut w = watch::Watcher::default();
    w.reset(&f.ws);
    assert!(w.diff(&f.ws).is_empty());
    f.ws.shells[0].run_command("insert", &json!({"characters": "x"}));
    let evs = w.diff(&f.ws);
    let names: Vec<&str> = evs.iter().map(|e| e["name"].as_str().unwrap()).collect();
    assert_eq!(
        names,
        ["on_text_changed", "on_modified", "on_selection_modified"]
    );
    // The change, with positions in the text before it.
    assert_eq!(
        evs[0]["changes"],
        json!([{
            "a": {"pt": 0, "row": 0, "col": 0, "col_utf16": 0, "col_utf8": 0},
            "b": {"pt": 0, "row": 0, "col": 0, "col_utf16": 0, "col_utf8": 0},
            "str": "x", "len_utf16": 0, "len_utf8": 0,
        }])
    );
    // And the count it led to, however late a plugin asks.
    let count = f.ok("view.change_count", json!({"view_id": v}));
    assert_eq!(evs[0]["change_count"], count);
    f.ws.shells[0].run_command("new_file", &Value::Null);
    let evs = w.diff(&f.ws);
    let names: Vec<&str> = evs.iter().map(|e| e["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["on_new", "on_deactivated", "on_activated"]);
    assert_eq!(evs[1]["view_id"], json!(v));
    f.ws.shells[0].run_command("close", &Value::Null);
    let names: Vec<String> = w
        .diff(&f.ws)
        .iter()
        .map(|e| e["name"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(names, ["on_activated", "on_close"]);
}

/// Panel views are watched like tab documents: on_new / on_modified /
/// on_selection_modified on the panel, on_close when it is destroyed.
#[test]
fn watcher_reports_panel_view_events() {
    let mut f = fx("abc");
    let k = f.key();
    let mut w = watch::Watcher::default();
    w.reset(&f.ws);
    let pid = f
        .ok(
            "window.create_output_panel",
            json!({"window_id": k, "name": "log"}),
        )
        .as_u64()
        .unwrap();
    let (d, _) = (split_view_id(pid).1, ());
    let evs = w.diff(&f.ws);
    let names: Vec<&str> = evs.iter().map(|e| e["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["on_new"]);
    assert_eq!(evs[0]["view_id"], json!(pid));
    // A plugin edit of the panel: on_modified + on_selection_modified.
    f.st.set_edit(Some((5, pid)));
    f.ws.shells[0]
        .session
        .document_mut(d)
        .unwrap()
        .view_mut()
        .begin_edit("plugin_cmd");
    f.ok(
        "view.insert",
        json!({"view_id": pid, "edit_token": 5, "point": 0, "text": "hi\n"}),
    );
    f.ws.shells[0]
        .session
        .document_mut(d)
        .unwrap()
        .view_mut()
        .end_edit();
    f.st.set_edit(None);
    let evs = w.diff(&f.ws);
    let names: Vec<&str> = evs.iter().map(|e| e["name"].as_str().unwrap()).collect();
    assert_eq!(
        names,
        ["on_text_changed", "on_modified", "on_selection_modified"]
    );
    assert!(evs.iter().all(|e| e["view_id"] == json!(pid)));
    // Destroying the panel closes its view.
    f.ok(
        "window.destroy_output_panel",
        json!({"window_id": k, "name": "log"}),
    );
    let evs = w.diff(&f.ws);
    let names: Vec<&str> = evs.iter().map(|e| e["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["on_close"]);
    assert_eq!(evs[0]["view_id"], json!(pid));
}

/// `view.set_read_only` / `view.is_read_only` / `view.assign_syntax` on a
/// panel view, through the API.
#[test]
fn panel_read_only_and_assign_syntax_via_api() {
    let mut f = fx("hello\n");
    let k = f.key();
    let pid = f
        .ok(
            "window.create_output_panel",
            json!({"window_id": k, "name": "log"}),
        )
        .as_u64()
        .unwrap();
    let d = split_view_id(pid).1;
    assert_eq!(
        f.ok("view.is_read_only", json!({"view_id": pid})),
        json!(false)
    );
    f.ok("view.set_read_only", json!({"view_id": pid, "flag": true}));
    assert_eq!(
        f.ok("view.is_read_only", json!({"view_id": pid})),
        json!(true)
    );
    // Plugin edits are refused on a read-only view...
    f.st.set_edit(Some((3, pid)));
    f.ws.shells[0]
        .session
        .document_mut(d)
        .unwrap()
        .view_mut()
        .begin_edit("plugin_cmd");
    let r = f.call(
        "view.insert",
        json!({"view_id": pid, "edit_token": 3, "point": 0, "text": "x"}),
    );
    assert_eq!(r, Err("view is read-only".into()));
    f.ws.shells[0]
        .session
        .document_mut(d)
        .unwrap()
        .view_mut()
        .end_edit();
    f.st.set_edit(None);
    assert_eq!(
        f.ok("view.substr", json!({"view_id": pid, "region": [0, 100]})),
        json!("")
    );
    // ...but `append` (how plugins fill read-only panels) still works.
    f.ok(
        "view.run_command",
        json!({"view_id": pid, "name": "append", "args": {"characters": "a\nb\n"}}),
    );
    assert_eq!(
        f.ok("view.substr", json!({"view_id": pid, "region": [0, 100]})),
        json!("a\nb\n")
    );
    // `insert` as a command is refused while read-only.
    f.ok(
        "view.run_command",
        json!({"view_id": pid, "name": "insert", "args": {"characters": "z"}}),
    );
    assert_eq!(
        f.ok("view.substr", json!({"view_id": pid, "region": [0, 100]})),
        json!("a\nb\n")
    );
    f.ok("view.set_read_only", json!({"view_id": pid, "flag": false}));
    // assign_syntax switches the panel's syntax (path, name or scope).
    f.ok(
        "view.assign_syntax",
        json!({"view_id": pid, "syntax": "Packages/Rust/Rust.sublime-syntax"}),
    );
    assert_eq!(
        f.ok("view.syntax", json!({"view_id": pid}))["name"],
        json!("Rust")
    );
    f.ok(
        "view.assign_syntax",
        json!({"view_id": pid, "syntax": "scope:source.python"}),
    );
    assert_eq!(
        f.ok("view.syntax", json!({"view_id": pid}))["name"],
        json!("Python")
    );
    // An unknown syntax is ignored, not an error.
    f.ok(
        "view.assign_syntax",
        json!({"view_id": pid, "syntax": "No Such Syntax"}),
    );
    // The panel view's element.
    assert_eq!(
        f.ok("view.element", json!({"view_id": pid})),
        json!("output.log")
    );
}

/// `view.settings().get("syntax")` is the syntax's resource path, as in
/// Sublime (Pretty JSON and many others read it); setting it assigns it.
#[test]
fn the_syntax_view_setting_is_the_syntax_path() {
    let mut f = fx("hello\n");
    let k = f.key();
    let id = f
        .ok("window.active_view", json!({"window_id": k}))
        .as_u64()
        .unwrap();
    let t = json!({"view": id});
    f.ok(
        "view.assign_syntax",
        json!({"view_id": id, "syntax": "Packages/Rust/Rust.sublime-syntax"}),
    );
    let get = |f: &mut Fx, m: &str| f.ok(m, json!({"target": t, "key": "syntax"}));
    assert_eq!(
        get(&mut f, "settings.get"),
        json!("Packages/Rust/Rust.sublime-syntax")
    );
    assert_eq!(get(&mut f, "settings.has"), json!(true));
    let dict = f.ok("settings.to_dict", json!({"target": t}));
    assert_eq!(dict["syntax"], json!("Packages/Rust/Rust.sublime-syntax"));
    // Setting it switches the syntax; erasing it changes nothing.
    f.ok(
        "settings.set",
        json!({"target": t, "key": "syntax", "value": "Packages/Python/Python.sublime-syntax"}),
    );
    assert_eq!(
        f.ok("view.syntax", json!({"view_id": id}))["name"],
        json!("Python")
    );
    f.ok("settings.erase", json!({"target": t, "key": "syntax"}));
    assert_eq!(
        f.ok("view.syntax", json!({"view_id": id}))["name"],
        json!("Python")
    );
    assert_eq!(
        get(&mut f, "settings.get"),
        json!("Packages/Python/Python.sublime-syntax")
    );
}

/// Sends a key press to the window's shell, as the window system would.
fn press(f: &mut Fx, k: &str) {
    let p = hl_keymap::KeyPress::parse(k, f.ws.shells[0].session.platform()).unwrap();
    let text = (k.chars().count() == 1).then_some(k);
    f.ws.shells[0].key(p, text);
}

/// Fixed-pitch metrics for tests that paint: 8 px per column after a
/// 40 px gutter (same fake as the shell tests).
struct FakeMetrics;
impl crate::frame::Metrics for FakeMetrics {
    fn x_for_col(
        &mut self,
        f: &hl_render::TextViewFrame,
        _l: &hl_render::FrameLine,
        col: usize,
    ) -> f32 {
        40.0 + col as f32 * 8.0 - f.scroll_px.0
    }
    fn gutter_width_px(&mut self, _f: &hl_render::TextViewFrame) -> f32 {
        40.0
    }
    fn wrap_rows(
        &mut self,
        _: &hl_render::FontConfig,
        _: f32,
        _: &str,
        _: f32,
    ) -> std::rc::Rc<hl_render::WrapRows> {
        std::rc::Rc::new(hl_render::WrapRows::single())
    }
    fn wrap_width_px(&mut self, _f: &hl_render::TextViewFrame, _: usize) -> f32 {
        800.0
    }
    fn char_x_offsets(&mut self, _: &hl_render::FontConfig, _: f32, t: &str) -> Vec<f32> {
        (0..=t.chars().count()).map(|i| i as f32 * 8.0).collect()
    }
    fn hit_test(&mut self, f: &hl_render::TextViewFrame, x: f32, y: f32) -> Option<(usize, usize)> {
        let row = (y / crate::frame::line_height(&f.font, f.scale_factor)) as usize;
        (row < f.lines.len()).then(|| (row, ((x - 40.0) / 8.0 + 0.5).max(0.0) as usize))
    }
}

/// Installs fake text metrics so the shell lays out and paints.
fn gfx(f: &mut Fx) {
    f.ws.shells[0].set_gfx(
        std::rc::Rc::new(std::cell::RefCell::new(hl_ui::MonoMeasure)),
        std::rc::Rc::new(std::cell::RefCell::new(FakeMetrics)),
    );
    f.ws.shells[0].resize((1000, 700), 1.0);
}

#[test]
fn quick_panel_item_parsing() {
    let items = api::quick_items(&json!([
        "plain",
        ["row", "detail a", "detail b"],
        {"trigger": "obj", "details": ["d1", "d2"], "annotation": "ann", "kind": [3, "f", "function"]},
        {"trigger": "str details", "details": "one"},
        {"trigger": "ambiguous", "kind": [0, "", ""]},
    ]))
    .unwrap();
    assert_eq!(items[0].trigger, "plain");
    assert!(items[0].details.is_empty());
    assert_eq!(items[1].trigger, "row");
    assert_eq!(items[1].details, ["detail a", "detail b"]);
    assert_eq!(items[2].trigger, "obj");
    assert_eq!(items[2].details, ["d1", "d2"]);
    assert_eq!(items[2].annotation, "ann");
    assert_eq!(
        items[2].kind,
        Some(("f".to_string(), "function".to_string()))
    );
    assert_eq!(
        items[2].kind_color,
        crate::completion_popup::kind_color("function")
    );
    assert!(items[2].kind_color.is_some());
    assert_eq!(items[3].details, ["one"]);
    // KIND_AMBIGUOUS has no letter or name: no badge column.
    assert_eq!(items[4].kind, None);
    assert!(api::quick_items(&json!([42])).is_err());
    assert!(api::quick_items(&json!("x")).is_err());
}

#[test]
fn quick_panel_and_input_panel_via_api() {
    let mut f = fx("hello\n");
    let (k, v) = (f.key(), f.view());
    // -- quick panel ---------------------------------------------------------
    let r = f.ok(
        "window.show_quick_panel",
        json!({
            "window_id": k,
            "items": ["aa", ["bb", "detail"], {"trigger": "cc", "annotation": "x"}],
            "flags": 1,
            "selected_index": 2,
            "placeholder": "pick",
            "token": 101,
            "highlight_token": 102,
        }),
    );
    assert_eq!(r, Value::Null);
    {
        let sh = &f.ws.shells[0];
        assert!(sh.overlay_visible());
        assert_eq!(sh.overlay_rows(), ["aa", "bb", "cc"]);
    }
    // Highlight + select flow through the shell's key handling.
    press(&mut f, "up");
    press(&mut f, "enter");
    assert!(!f.ws.shells[0].overlay_visible());
    let cbs = f.ws.shells[0].take_plugin_callbacks();
    // selected_index 2, then "up" moves to original index 1.
    assert!(cbs.contains(&(102, json!([1]))), "{cbs:?}");
    assert!(cbs.contains(&(101, json!([1]))), "{cbs:?}");
    // Cancel: the select token fires -1.
    f.ok(
        "window.show_quick_panel",
        json!({"window_id": k, "items": ["x"], "token": 201, "selected_index": -1}),
    );
    press(&mut f, "escape");
    assert_eq!(
        f.ws.shells[0].take_plugin_callbacks(),
        vec![(201, json!([-1]))]
    );
    // -- input panel ---------------------------------------------------------
    let r = f.ok(
        "window.show_input_panel",
        json!({
            "window_id": k,
            "caption": "Name:",
            "initial_text": "ab",
            "done_token": 301,
            "change_token": 302,
            "cancel_token": 303,
        }),
    );
    // No input view this wave.
    assert_eq!(r, json!(0));
    assert!(f.ws.shells[0].input_open());
    press(&mut f, "escape");
    assert!(!f.ws.shells[0].input_open());
    assert_eq!(
        f.ws.shells[0].take_plugin_callbacks(),
        vec![(303, json!([]))]
    );
    // The editor still works after the panels.
    f.ws.shells[0].run_command("insert", &json!({"characters": "!"}));
    assert_eq!(f.text(), "!hello\n");
    let _ = v;
}

#[test]
fn output_panels_via_api() {
    let mut f = fx("hello\n");
    let (k, v) = (f.key(), f.view());
    let p = f.ok(
        "window.create_output_panel",
        json!({"window_id": k, "name": "log", "unlisted": false}),
    );
    let pid = p.as_u64().unwrap();
    assert_ne!(pid, 0);
    // A real, writable scratch view — but not a tab and not in views().
    assert_eq!(f.ok("window.views", json!({"window_id": k})), json!([v]));
    assert_eq!(f.ok("view.is_valid", json!({"view_id": pid})), json!(true));
    assert_eq!(
        f.ok("view.is_scratch", json!({"view_id": pid})),
        json!(true)
    );
    assert_eq!(
        f.ok("view.element", json!({"view_id": pid})),
        json!("output.log")
    );
    assert_eq!(
        f.ok(
            "window.find_output_panel",
            json!({"window_id": k, "name": "log"})
        ),
        json!(pid)
    );
    assert_eq!(
        f.ok(
            "window.find_output_panel",
            json!({"window_id": k, "name": "nope"})
        ),
        json!(0)
    );
    // Creating it again returns the same view.
    assert_eq!(
        f.ok(
            "window.create_output_panel",
            json!({"window_id": k, "name": "log"})
        ),
        json!(pid)
    );
    // Unlisted panels exist but are not listed.
    let secret = f.ok(
        "window.create_output_panel",
        json!({"window_id": k, "name": "secret", "unlisted": true}),
    );
    assert_ne!(secret, json!(0));
    assert_eq!(
        f.ok("window.panels", json!({"window_id": k})),
        json!(["output.log"])
    );
    // Write into it the way a running plugin text command would.
    let (_, d) = split_view_id(pid);
    f.st.set_edit(Some((9, pid)));
    f.ws.shells[0]
        .session
        .document_mut(d)
        .unwrap()
        .view_mut()
        .begin_edit("plugin_cmd");
    f.ok(
        "view.insert",
        json!({"view_id": pid, "edit_token": 9, "point": 0, "text": "line1\nline2\n"}),
    );
    f.ws.shells[0]
        .session
        .document_mut(d)
        .unwrap()
        .view_mut()
        .end_edit();
    f.st.set_edit(None);
    assert_eq!(
        f.ok("view.substr", json!({"view_id": pid, "region": [0, 100]})),
        json!("line1\nline2\n")
    );
    // show_panel through window.run_command shows it at the bottom.
    f.ok(
        "window.run_command",
        json!({"window_id": k, "name": "show_panel", "args": {"panel": "output.log"}}),
    );
    assert!(f.ws.shells[0].output_panel_visible());
    assert_eq!(
        f.ok("window.active_panel", json!({"window_id": k})),
        json!("output.log")
    );
    // While shown, the panel is the window's find and result target.
    assert_eq!(f.ws.shells[0].session.find_doc_id(), Some(d));
    assert_eq!(f.ws.shells[0].session.current_result_panel(), Some(d));
    // toggle hides it.
    f.ok(
        "window.run_command",
        json!({"window_id": k, "name": "show_panel", "args": {"panel": "output.log", "toggle": true}}),
    );
    assert!(!f.ws.shells[0].output_panel_visible());
    assert_eq!(
        f.ok("window.active_panel", json!({"window_id": k})),
        Value::Null
    );
    // The build panel still works through the same command.
    f.ok(
        "window.run_command",
        json!({"window_id": k, "name": "show_panel", "args": {"panel": "output.exec"}}),
    );
    assert!(f.ws.shells[0].output_panel_visible());
    assert_eq!(
        f.ok("window.active_panel", json!({"window_id": k})),
        json!("output.exec")
    );
    f.ok(
        "window.run_command",
        json!({"window_id": k, "name": "hide_panel"}),
    );
    assert!(!f.ws.shells[0].output_panel_visible());
    // destroy removes the view and hides a shown panel.
    f.ok(
        "window.run_command",
        json!({"window_id": k, "name": "show_panel", "args": {"panel": "output.log"}}),
    );
    assert!(f.ws.shells[0].output_panel_visible());
    f.ok(
        "window.destroy_output_panel",
        json!({"window_id": k, "name": "log"}),
    );
    assert_eq!(
        f.ok(
            "window.find_output_panel",
            json!({"window_id": k, "name": "log"})
        ),
        json!(0)
    );
    assert_eq!(f.ok("view.is_valid", json!({"view_id": pid})), json!(false));
    assert!(!f.ws.shells[0].output_panel_visible());
    assert_eq!(
        f.ok("window.active_panel", json!({"window_id": k})),
        Value::Null
    );
    assert_eq!(f.ok("window.panels", json!({"window_id": k})), json!([]));
}

#[test]
fn find_and_find_all() {
    let mut f = fx("foo bar foo\nbaz FOO\n");
    let v = f.view();
    let find = |f: &mut Fx, pat: &str, start: u64, flags: u64| {
        f.ok(
            "view.find",
            json!({"view_id": v, "pattern": pat, "start_point": start, "flags": flags}),
        )
    };
    assert_eq!(find(&mut f, "foo", 0, 0), json!([0, 3]));
    assert_eq!(find(&mut f, "foo", 1, 0), json!([8, 11]));
    assert_eq!(find(&mut f, "foo", 12, 0), json!([-1, -1]));
    assert_eq!(find(&mut f, "FOO", 0, 0), json!([16, 19]));
    assert_eq!(find(&mut f, "FOO", 0, 2), json!([0, 3])); // IGNORECASE
    assert_eq!(find(&mut f, "f.o", 0, 0), json!([0, 3])); // regex
    assert_eq!(find(&mut f, "f.o", 0, 1), json!([-1, -1])); // LITERAL
    assert_eq!(find(&mut f, "^baz", 0, 0), json!([12, 15])); // ^ is per line
    assert_eq!(find(&mut f, "", 0, 0), json!([-1, -1])); // empty pattern
    assert_eq!(
        f.ok(
            "view.find_all",
            json!({"view_id": v, "pattern": "foo", "flags": 0})
        ),
        json!([[0, 3], [8, 11]])
    );
    assert_eq!(
        f.ok(
            "view.find_all",
            json!({"view_id": v, "pattern": "foo", "flags": 2})
        ),
        json!([[0, 3], [8, 11], [16, 19]])
    );
    assert_eq!(
        f.ok(
            "view.find_all",
            json!({"view_id": v, "pattern": "zzz", "flags": 0})
        ),
        json!([])
    );
}

#[test]
fn word_classify_and_class_navigation() {
    // f0 o1 o2 B3 a4 r5 ' '6 b7 a8 z9 .10 q11 u12 x13 \n14
    let mut f = fx("fooBar baz.qux\n");
    let v = f.view();
    let c = |f: &mut Fx, pt: u64| {
        f.ok("view.classify", json!({"view_id": v, "point": pt}))
            .as_u64()
            .unwrap()
    };
    assert_eq!(c(&mut f, 0), 1 | 64); // WORD_START | LINE_START
    assert_eq!(c(&mut f, 3), 16 | 32); // camelCase boundary: SUB_WORD_START | SUB_WORD_END
    assert_eq!(c(&mut f, 6), 2); // WORD_END
    assert_eq!(c(&mut f, 7), 1); // WORD_START
    assert_eq!(c(&mut f, 10), 2 | 4); // WORD_END | PUNCTUATION_START
    assert_eq!(c(&mut f, 11), 1 | 8); // WORD_START | PUNCTUATION_END
    assert_eq!(c(&mut f, 14), 2 | 128); // WORD_END | LINE_END

    let word =
        |f: &mut Fx, r: (u64, u64)| f.ok("view.word", json!({"view_id": v, "region": [r.0, r.1]}));
    assert_eq!(word(&mut f, (3, 3)), json!([0, 6])); // "fooBar"
    assert_eq!(word(&mut f, (8, 8)), json!([7, 10])); // "baz"
    assert_eq!(word(&mut f, (10, 11)), json!([7, 14])); // spans the dot: both words
    assert_eq!(word(&mut f, (6, 6)), json!([0, 6])); // on the space: word to the left

    let fbc = |f: &mut Fx, pt: u64, fwd: bool, classes: u64, seps: &str| {
        f.ok(
            "view.find_by_class",
            json!({"view_id": v, "point": pt, "forward": fwd, "classes": classes, "separators": seps}),
        )
    };
    assert_eq!(fbc(&mut f, 0, true, 1, ""), json!(7)); // next WORD_START
    assert_eq!(fbc(&mut f, 0, true, 16, ""), json!(3)); // next SUB_WORD_START
    assert_eq!(fbc(&mut f, 14, false, 1, ""), json!(11)); // back to a WORD_START
    assert_eq!(fbc(&mut f, 0, true, 4, ""), json!(10)); // next PUNCTUATION_START
    assert_eq!(fbc(&mut f, 0, true, 4, "."), json!(15)); // '.' skipped: buffer end
    assert_eq!(fbc(&mut f, 0, false, 1, ""), json!(0)); // nothing before 0

    let ebc = |f: &mut Fx, r: (u64, u64), classes: u64| {
        f.ok(
            "view.expand_by_class",
            json!({"view_id": v, "region": [r.0, r.1], "classes": classes}),
        )
    };
    assert_eq!(ebc(&mut f, (1, 1), 1 | 2), json!([0, 6])); // grows onto the word ends
    assert_eq!(ebc(&mut f, (6, 6), 1 | 2), json!([6, 6])); // already on a word end
}

#[test]
fn a_zoom_narrows_the_viewport_width_plugins_fit_html_to() {
    // Zoomed 13 -> 26 pt, an HTML box's px sizes double, so the room holds half
    // as many of them (MarkdownGlance counts table columns from this width).
    // The height, compared with the layout extent, stays in plain DIPs.
    let mut f = fx(&"x\n".repeat(100));
    let v = f.view();
    let before = f.ok("view.viewport_extent", json!({"view_id": v}));
    for _ in 0..13 {
        f.ws.shells[0]
            .session
            .run_command("increase_font_size", &Value::Null);
    }
    let after = f.ok("view.viewport_extent", json!({"view_id": v}));
    assert_eq!(f.ws.shells[0].session.font().size_pt, 26.0);
    assert_eq!(
        after[0].as_f64().unwrap(),
        before[0].as_f64().unwrap() / 2.0
    );
    assert_eq!(after[1], before[1]);
}

#[test]
fn viewport_geometry() {
    // 100 lines of "x\n" -> 101 buffer lines (trailing empty line counts).
    let mut f = fx(&"x\n".repeat(100));
    let v = f.view();
    let lh = 18.0; // round(13pt * 1.35) at scale 1.0, in DIPs
    let cell = 13.0 * 0.6;
    let gutter = cell * 3.0 + 16.0 + 14.0; // 3 digits + padding + fold column
    assert_eq!(f.ok("view.line_height", json!({"view_id": v})), json!(lh));
    assert_eq!(f.ok("view.em_width", json!({"view_id": v})), json!(13.0));
    // The window is 1000x700 physical px; the minimap takes 90.
    assert_eq!(
        f.ok("view.viewport_extent", json!({"view_id": v})),
        json!([910.0, 700.0])
    );
    assert_eq!(
        f.ok("view.viewport_position", json!({"view_id": v})),
        json!([0.0, 0.0])
    );
    let w = gutter + 4.0 + cell; // widest line is one column
    let ext = f.ok("view.layout_extent", json!({"view_id": v}));
    assert!((ext[0].as_f64().unwrap() - w as f64).abs() < 1e-4, "{ext}");
    assert!(
        (ext[1].as_f64().unwrap() - 101.0 * lh as f64).abs() < 1e-4,
        "{ext}"
    );
    // Row 2, col 1: point 5.
    let (tx, ty) = (gutter + 4.0 + cell, 2.0 * lh);
    let xy = |f: &mut Fx, m: &str, p: Value| {
        let got = f.ok(m, p);
        (
            got[0].as_f64().unwrap() as f32,
            got[1].as_f64().unwrap() as f32,
        )
    };
    let (gx, gy) = xy(
        &mut f,
        "view.text_to_layout",
        json!({"view_id": v, "point": 5}),
    );
    assert!(
        (gx - tx).abs() < 1e-4 && (gy - ty).abs() < 1e-4,
        "({gx}, {gy})"
    );
    assert_eq!(
        f.ok("view.layout_to_text", json!({"view_id": v, "xy": [tx, ty]})),
        json!(5)
    );
    // Scroll to row 5; the visible region starts there.
    f.ok(
        "view.set_viewport_position",
        json!({"view_id": v, "xy": [0.0, 5.0 * lh], "animate": true}),
    );
    assert_eq!(
        f.ok("view.viewport_position", json!({"view_id": v})),
        json!([0.0, 5.0 * lh])
    );
    assert_eq!(
        f.ok("view.visible_region", json!({"view_id": v})),
        json!([10, 90]) // rows 5..=44
    );
    // Window coords are layout minus the viewport (origin 0 here).
    let (wx, wy) = (tx, ty - 5.0 * lh);
    let (gx, gy) = xy(
        &mut f,
        "view.text_to_window",
        json!({"view_id": v, "point": 5}),
    );
    assert!(
        (gx - wx).abs() < 1e-4 && (gy - wy).abs() < 1e-4,
        "({gx}, {gy})"
    );
    assert_eq!(
        f.ok("view.window_to_text", json!({"view_id": v, "xy": [wx, wy]})),
        json!(5)
    );
    // show() reveals row 90 (no surrounds); show_at_center centers row 50.
    f.ok(
        "view.show",
        json!({"view_id": v, "region": [180, 181], "show_surrounds": false,
               "keep_to_left": true, "animate": false}),
    );
    let y = f.ok("view.viewport_position", json!({"view_id": v}))[1]
        .as_f64()
        .unwrap();
    assert!((y - 938.0).abs() < 1e-4, "{y}");
    f.ok(
        "view.show_at_center",
        json!({"view_id": v, "region": [100, 101], "animate": true}),
    );
    let y = f.ok("view.viewport_position", json!({"view_id": v}))[1]
        .as_f64()
        .unwrap();
    assert!((y - 559.0).abs() < 1e-4, "{y}");
}

#[test]
fn scopes_style_and_backtrace() {
    let mut f = fx("hello world\n");
    let v = f.view();
    let scope = f.ok("view.scope_name", json!({"view_id": v, "point": 0}));
    let scope = scope.as_str().unwrap().to_owned();
    assert!(!scope.is_empty());
    // extract_scope covers the whole line (one scope in plain text).
    assert_eq!(
        f.ok("view.extract_scope", json!({"view_id": v, "point": 2})),
        json!([0, 12]) // full line, newline included
    );
    // The backtrace is the scope stack, outermost first.
    assert_eq!(
        f.ok("view.context_backtrace", json!({"view_id": v, "point": 0})),
        json!(scope.split_whitespace().collect::<Vec<_>>())
    );
    let style = f.ok(
        "view.style_for_scope",
        json!({"view_id": v, "scope": scope.trim()}),
    );
    let fg = style["foreground"].as_str().unwrap();
    assert!(fg.starts_with('#') && fg.len() == 7, "{fg}");
}

#[test]
fn folds_and_indentation() {
    // "a {\n    b\n    c\n}\n": lines [0,4) [4,10) [10,16) [16,18)
    let mut f = fx("a {\n    b\n    c\n}\n");
    let v = f.view();
    assert_eq!(
        f.ok("view.folded_regions", json!({"view_id": v})),
        json!([])
    );
    assert_eq!(
        f.ok("view.fold", json!({"view_id": v, "regions": [[4, 16]]})),
        json!(true)
    );
    assert_eq!(
        f.ok("view.folded_regions", json!({"view_id": v})),
        json!([[4, 16]])
    );
    assert_eq!(
        f.ok("view.is_folded", json!({"view_id": v, "region": [5, 10]})),
        json!(true)
    );
    assert_eq!(
        f.ok("view.is_folded", json!({"view_id": v, "region": [0, 3]})),
        json!(false)
    );
    // Folding hides lines 1-2 from the visible region.
    assert_eq!(
        f.ok("view.visible_region", json!({"view_id": v})),
        json!([0, 18])
    );
    assert_eq!(
        f.ok("view.unfold", json!({"view_id": v, "regions": [[5, 6]]})),
        json!([[4, 16]])
    );
    assert_eq!(
        f.ok("view.folded_regions", json!({"view_id": v})),
        json!([])
    );

    // "if x:\n    a\n    b\ny\n": lines [0,6) [6,13) [13,20) [20,22)
    let mut f = fx("if x:\n    a\n    b\ny\n");
    let v = f.view();
    assert_eq!(
        f.ok("view.indentation_level", json!({"view_id": v, "point": 6})),
        json!(1)
    );
    assert_eq!(
        f.ok("view.indentation_level", json!({"view_id": v, "point": 0})),
        json!(0)
    );
    assert_eq!(
        f.ok("view.indented_region", json!({"view_id": v, "point": 6})),
        json!([6, 18]) // the two indented lines, as full lines
    );
}

#[test]
fn plugin_command_lists() {
    let c =
        PluginCommands::from_params(&json!({"text": ["a"], "window": ["b"], "application": []}));
    assert_eq!(c.kind_of("a"), Some("text"));
    assert_eq!(c.kind_of("b"), Some("window"));
    assert_eq!(c.kind_of("c"), None);
}

#[test]
fn interpreter_choice() {
    let installed = Some(PathBuf::from("/data/Local/Python/3.8/bin/python3.8"));
    // The setting beats everything.
    assert_eq!(interpreter(Some("/opt/py"), installed.clone()), "/opt/py");
    // Otherwise (no `$HL_PYTHON` here) the downloaded Python beats the
    // bundled one and `python3`.
    if std::env::var_os("HL_PYTHON").is_none() {
        assert_eq!(
            interpreter(Some(""), installed.clone()),
            "/data/Local/Python/3.8/bin/python3.8"
        );
        assert_eq!(
            interpreter(None, installed),
            "/data/Local/Python/3.8/bin/python3.8"
        );
    }
    let fallback = interpreter(Some(""), None);
    assert!(!fallback.is_empty());
}

#[test]
fn the_newer_interpreter_is_the_downloaded_one_unless_everything_is_pinned() {
    let p315 = Some(PathBuf::from("/data/Local/Python/3.15/bin/python3.15"));
    let s = |x: &str| Some(x.to_owned());
    // Nothing installed, nothing set: one host runs everything.
    assert_eq!(modern_interpreter(Some(""), None, false, None), None);
    // Installed 3.15 runs the packages that ask for a newer Python.
    assert_eq!(
        modern_interpreter(Some(""), None, false, p315.clone()),
        s("/data/Local/Python/3.15/bin/python3.15")
    );
    // The setting, then the environment, win over the download.
    assert_eq!(
        modern_interpreter(Some("/opt/py313"), s("/env/py"), false, p315.clone()),
        s("/opt/py313")
    );
    assert_eq!(
        modern_interpreter(Some(""), s("/env/py"), false, p315.clone()),
        s("/env/py")
    );
    // A Python pinned by hand for everything is not overruled by a download,
    // but a newer one set by hand next to it is honoured.
    assert_eq!(modern_interpreter(Some(""), None, true, p315.clone()), None);
    assert_eq!(
        modern_interpreter(Some("/opt/py313"), None, true, p315),
        s("/opt/py313")
    );
}

#[test]
fn bundled_interpreter_is_found_beside_the_app() {
    let t = tempfile::tempdir().unwrap();
    let mac = t.path().join("Hyperlime.app/Contents");
    let exe = mac.join("MacOS/hyperlime");
    std::fs::create_dir_all(mac.join("MacOS")).unwrap();
    assert_eq!(bundled_interpreter(&exe), None);

    let py = mac.join("Resources/python/bin/python3.8");
    std::fs::create_dir_all(py.parent().unwrap()).unwrap();
    std::fs::write(&py, "").unwrap();
    let found = bundled_interpreter(&exe).unwrap();
    assert_eq!(found.canonicalize().unwrap(), py.canonicalize().unwrap());

    // A portable build keeps `python/` next to the executable.
    let portable = t.path().join("portable");
    let py = portable.join("python/bin/python3.8");
    std::fs::create_dir_all(py.parent().unwrap()).unwrap();
    std::fs::write(&py, "").unwrap();
    assert_eq!(bundled_interpreter(&portable.join("hyperlime")), Some(py));
}

/// The host's own `exec` window command (the target build systems can name)
/// runs a program and streams its output into the `exec` panel.
#[test]
#[cfg(unix)]
fn real_host_exec_command_fills_the_exec_panel() {
    let has_python = std::process::Command::new("python3")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success());
    if !has_python {
        eprintln!("python3 not found; skipping");
        return;
    }
    let mut f = fx("abc");
    let dirs = f.ws.shells[0].session.dirs().clone();
    let mut host = PluginHost::new(dirs, "python3".into(), std::sync::Arc::new(|| {}));
    host.start(&mut f.ws);
    assert!(host.is_running(), "host failed to start");
    assert_eq!(host.commands().kind_of("exec"), Some("window"));
    let key = f.key();
    let doc = f.ws.shells[0].session.active_id();
    let args = json!({"shell_cmd": "echo from-exec", "file_regex": "^(x)$"});
    assert!(host.run_command(&mut f.ws, key, Some(doc), "exec", &args));
    let text = |f: &Fx| -> String {
        let ses = &f.ws.shells[0].session;
        ses.find_output_panel("exec")
            .and_then(|id| ses.document(id))
            .map(|d| d.view().buffer().text())
            .unwrap_or_default()
    };
    for _ in 0..300 {
        host.poll(&mut f.ws);
        host.after_input(&mut f.ws);
        if text(&f).contains("[Finished") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let out = text(&f);
    assert!(out.contains("from-exec"), "{out:?}");
    assert!(out.contains("[Finished in"), "{out:?}");
}

/// The real Python host: loads a plugin package, runs its text and window
/// commands, and gets an event listener's async API call served by `poll`.
#[test]
fn real_host_runs_plugin_commands_and_events() {
    let has_python = std::process::Command::new("python3")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success());
    if !has_python {
        eprintln!("python3 not found; skipping");
        return;
    }
    let mut f = fx("abc");
    let dirs = f.ws.shells[0].session.dirs().clone();
    let pkg = dirs.packages().join("Greeter");
    std::fs::create_dir_all(&pkg).unwrap();
    std::fs::write(
        pkg.join("util.py"),
        "def greeting(who):\n    return 'hello %s ' % who\n",
    )
    .unwrap();
    std::fs::write(
        pkg.join("greeter.py"),
        r#"
import sublime, sublime_plugin
from .util import greeting

class HelloCommand(sublime_plugin.TextCommand):
    def run(self, edit, who="world"):
        self.view.insert(edit, 0, greeting(who))
        self.view.settings().set("hello_ran", True)
        sublime.status_message("said hello")

class CountViewsCommand(sublime_plugin.WindowCommand):
    def run(self):
        sublime.set_clipboard(str(len(self.window.views())))

class Sizes(sublime_plugin.EventListener):
    def on_modified(self, view):
        view.set_status("size", str(view.size()))
        view.add_regions("err", [sublime.Region(0, 2)], "region.redish", "dot",
                         sublime.DRAW_SOLID_UNDERLINE)

class SearchCommand(sublime_plugin.TextCommand):
    def run(self, edit):
        v = self.view
        r = v.find("abc", 0, 0)
        v.set_status("f", str(r))
        v.set_status("w", str(v.word(r.begin())))
        v.set_status("n", str(len(v.find_all("o", 0, sublime.IGNORECASE))))
        v.set_status("c", str(v.classify(0)))
        v.set_status("lh", "%.2f" % v.line_height())
        v.set_status("em", "%.2f" % v.em_width())
        v.set_status("ex", str(v.extract_scope(0)))
        v.set_status("bt", ",".join(v.context_backtrace(0)))
        st = v.style_for_scope(v.scope_name(0).strip())
        v.set_status("fg", st.get("foreground", ""))
        v.set_status("vp", "%.1f,%.1f" % v.viewport_position())
        v.show(r)
        v.set_viewport_position([3.0, 0.0])
        v.set_status("vp2", "%.1f,%.1f" % v.viewport_position())
        v.set_status("lay", "%.1f" % v.text_to_layout(0)[0])

class Ctx(sublime_plugin.EventListener):
    def on_query_context(self, view, key, operator, operand, match_all):
        if key != "greeter_size_over":
            return None
        big = view.size() > operand and view.settings().get("tab_size") is not None
        return big if operator == sublime.OP_EQUAL else not big
"#,
    )
    .unwrap();
    let mut host = PluginHost::new(dirs, "python3".into(), std::sync::Arc::new(|| {}));
    host.start(&mut f.ws);
    assert!(host.is_running(), "host failed to start");
    assert_eq!(host.commands().kind_of("hello"), Some("text"));
    assert_eq!(host.commands().kind_of("count_views"), Some("window"));

    let key = f.key();
    let doc = f.ws.shells[0].session.active_id();
    assert!(host.run_command(&mut f.ws, key, Some(doc), "hello", &json!({"who": "rust"})));
    assert_eq!(f.text(), "hello rust abc");
    let v = f.view();
    let t = json!({"view": v});
    assert_eq!(
        api::serve(
            &mut f.ws,
            &mut host.api,
            "settings.get",
            json!({"target": t, "key": "hello_ran"})
        ),
        Ok(json!(true))
    );
    // One undo step for the whole command.
    f.ws.shells[0].run_command("undo", &Value::Null);
    assert_eq!(f.text(), "abc");
    f.ws.shells[0].run_command("redo", &Value::Null);

    assert!(host.run_command(&mut f.ws, key, Some(doc), "count_views", &Value::Null));
    assert_eq!(f.ws.shells[0].session.clipboard_get(), "1");
    assert!(!host.run_command(&mut f.ws, key, Some(doc), "no_such_command", &Value::Null));

    // The new view API, end to end through the real Python host. The text is
    // "hello rust abc" here.
    assert!(host.run_command(&mut f.ws, key, Some(doc), "search", &Value::Null));
    let status = |f: &mut Fx, host: &mut PluginHost, k: &str| {
        let v = f.view();
        api::serve(
            &mut f.ws,
            &mut host.api,
            "view.get_status",
            json!({"view_id": v, "key": k}),
        )
        .unwrap()
        .as_str()
        .unwrap()
        .to_owned()
    };
    let mut st = status(&mut f, &mut host, "f");
    assert_eq!(st, "(11, 14)");
    assert_eq!(status(&mut f, &mut host, "w"), "(11, 14)");
    assert_eq!(status(&mut f, &mut host, "n"), "1");
    assert_eq!(status(&mut f, &mut host, "c"), "65"); // WORD_START | LINE_START
    assert_eq!(status(&mut f, &mut host, "lh"), "18.00");
    assert_eq!(status(&mut f, &mut host, "em"), "13.00");
    assert_eq!(status(&mut f, &mut host, "ex"), "(0, 14)");
    let v = f.view();
    let scope = api::serve(
        &mut f.ws,
        &mut host.api,
        "view.scope_name",
        json!({"view_id": v, "point": 0}),
    )
    .unwrap();
    let want_bt = scope
        .as_str()
        .unwrap()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(",");
    assert_eq!(status(&mut f, &mut host, "bt"), want_bt);
    st = status(&mut f, &mut host, "fg");
    assert!(st.starts_with('#') && st.len() == 7, "{st}");
    assert_eq!(status(&mut f, &mut host, "vp"), "0.0,0.0");
    assert_eq!(status(&mut f, &mut host, "vp2"), "3.0,0.0");
    let lay = status(&mut f, &mut host, "lay");
    assert!(lay.parse::<f32>().unwrap() > 0.0, "{lay}");

    // An edit → on_modified (a notification) → the listener's set_status
    // arrives as a request outside any call and is served by poll.
    host.after_input(&mut f.ws);
    f.ws.shells[0].run_command("insert", &json!({"characters": "!"}));
    host.after_input(&mut f.ws);
    let want = json!(f.ws.shells[0].session.doc.view().buffer().len().to_string());
    let mut got = Value::Null;
    for _ in 0..200 {
        host.poll(&mut f.ws);
        got = api::serve(
            &mut f.ws,
            &mut host.api,
            "view.get_status",
            json!({"view_id": v, "key": "size"}),
        )
        .unwrap();
        if got == want {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(got, want);
    // The same listener drew regions: wait until its add_regions request
    // (sent after the set_status one) has been served.
    for _ in 0..200 {
        host.poll(&mut f.ws);
        if f.ws.shells[0].session.doc.plugin_region("err").is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    {
        let doc = &mut f.ws.shells[0].session.doc;
        let pr = doc.plugin_region("err").expect("err regions set");
        assert_eq!(pr.scope, "region.redish");
        assert_eq!(pr.icon, "dot");
        assert_eq!(pr.flags, 64); // DRAW_SOLID_UNDERLINE
        assert_eq!(pr.regions, vec![hl_text::Region::new(0, 2)]);
        let decos = doc.plugin_decos();
        assert!(decos.iter().any(|d| {
            d.region == hl_text::Region::new(0, 2)
                && d.flags == 64
                && d.icon == Some(hl_render::GutterIcon::Dot)
        }));
        // get_regions still answers with the mapped regions.
        assert_eq!(
            f.ok("view.get_regions", json!({"view_id": v, "key": "err"})),
            json!([[0, 2]])
        );
    }
    // on_query_context, with the plugin reading the view meanwhile.
    let doc = &f.ws.shells[0].session.doc;
    let q = |key: &str, op, n: u64| host.query_context(v, doc, key, op, &json!(n), false);
    use hl_keymap::Operator::{Equal, NotEqual};
    let mut q = q;
    assert_eq!(q("greeter_size_over", Equal, 2), Some(true));
    assert_eq!(q("greeter_size_over", Equal, 1000), Some(false));
    assert_eq!(q("greeter_size_over", NotEqual, 1000), Some(true));
    assert_eq!(q("nobody_knows", Equal, 1), None);

    host.shutdown();
    assert!(!host.is_running());
}

/// Waits until the (real) host served an API call that set the clipboard.
fn wait_clipboard(host: &mut PluginHost, f: &mut Fx, want: &str) {
    for _ in 0..200 {
        host.poll(&mut f.ws);
        host.after_input(&mut f.ws);
        if f.ws.shells[0].session.clipboard_get() == want {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(f.ws.shells[0].session.clipboard_get(), want);
}

/// A plugin toggles an output panel the way LSP's panel manager does: a
/// name with spaces, the panel created twice (the second time after
/// settings and a syntax were assigned), then `show_panel` / `hide_panel`
/// chosen by `active_panel()`.
#[test]
fn real_host_toggles_an_output_panel_by_active_panel() {
    if !python3_available() {
        eprintln!("python3 not found; skipping");
        return;
    }
    let mut f = fx("abc");
    let dirs = f.ws.shells[0].session.dirs().clone();
    let pkg = dirs.packages().join("Toggler");
    std::fs::create_dir_all(&pkg).unwrap();
    std::fs::write(
        pkg.join("toggler.py"),
        r#"
import sublime, sublime_plugin

class TogglePanelCommand(sublime_plugin.WindowCommand):
    def run(self):
        name = "LSP Log Panel"
        v = self.window.find_output_panel(name)
        if not v:
            v = self.window.create_output_panel(name)
            v.settings().set("is_widget", True)
            v.assign_syntax("Packages/Rust/Rust.sublime-syntax")
            v = self.window.create_output_panel(name)
            v.set_read_only(True)
        is_open = self.window.is_valid() and self.window.active_panel() == "output." + name
        cmd = "hide_panel" if is_open else "show_panel"
        self.window.run_command(cmd, {"panel": "output." + name})
        sublime.set_clipboard("%s:%s" % (cmd, self.window.active_panel()))
"#,
    )
    .unwrap();
    let mut host = PluginHost::new(dirs, "python3".into(), std::sync::Arc::new(|| {}));
    host.start(&mut f.ws);
    assert!(host.is_running(), "host failed to start");
    let (key, doc) = (f.key(), f.ws.shells[0].session.active_id());
    assert!(host.run_command(&mut f.ws, key, Some(doc), "toggle_panel", &Value::Null));
    wait_clipboard(&mut host, &mut f, "show_panel:output.LSP Log Panel");
    assert!(f.ws.shells[0].output_panel_visible(), "panel not shown");
    assert!(host.run_command(&mut f.ws, key, Some(doc), "toggle_panel", &Value::Null));
    wait_clipboard(&mut host, &mut f, "hide_panel:None");
    assert!(!f.ws.shells[0].output_panel_visible(), "panel not hidden");
}

/// LSP fills its panels with a text command that lifts the panel's
/// read-only flag, replaces the whole text and clears the selection.
#[test]
fn real_host_text_command_fills_a_read_only_panel() {
    if !python3_available() {
        eprintln!("python3 not found; skipping");
        return;
    }
    let mut f = fx("abc");
    let dirs = f.ws.shells[0].session.dirs().clone();
    let pkg = dirs.packages().join("Filler");
    std::fs::create_dir_all(&pkg).unwrap();
    std::fs::write(
        pkg.join("filler.py"),
        r#"
import sublime, sublime_plugin

class FillPanelCommand(sublime_plugin.WindowCommand):
    def run(self):
        v = self.window.create_output_panel("Fill Panel")
        v.set_read_only(True)
        self.window.run_command("show_panel", {"panel": "output.Fill Panel"})
        v.run_command("fill_text", {"characters": "hello\nworld"})

class FillTextCommand(sublime_plugin.TextCommand):
    def run(self, edit, characters=""):
        self.view.unfold(sublime.Region(0, self.view.size()))
        self.view.set_read_only(False)
        try:
            self.view.replace(edit, sublime.Region(0, self.view.size()), characters)
        finally:
            self.view.set_read_only(True)
        self.view.sel().clear()
"#,
    )
    .unwrap();
    let mut host = PluginHost::new(dirs, "python3".into(), std::sync::Arc::new(|| {}));
    host.start(&mut f.ws);
    assert!(host.is_running(), "host failed to start");
    let (key, doc) = (f.key(), f.ws.shells[0].session.active_id());
    assert!(host.run_command(&mut f.ws, key, Some(doc), "fill_panel", &Value::Null));
    let panel_text = |f: &Fx| {
        let ses = &f.ws.shells[0].session;
        ses.find_output_panel("Fill Panel")
            .and_then(|id| ses.document(id))
            .map(|d| d.view().buffer().text())
            .unwrap_or_default()
    };
    for _ in 0..200 {
        host.poll(&mut f.ws);
        // What the app does with commands only plugins know.
        for (name, args, doc) in f.ws.shells[0].session.take_unknown_commands() {
            host.run_command(&mut f.ws, key, Some(doc), &name, &args);
        }
        host.after_input(&mut f.ws);
        if panel_text(&f) == "hello\nworld" {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(panel_text(&f), "hello\nworld");
}

/// Runs `code` as a plugin in the real host, then `command` in it.
fn run_plugin(code: &str, command: &str) -> Option<(Fx, PluginHost)> {
    if !python3_available() {
        eprintln!("python3 not found; skipping");
        return None;
    }
    let mut f = fx("abc");
    let dirs = f.ws.shells[0].session.dirs().clone();
    let pkg = dirs.packages().join("Nested");
    std::fs::create_dir_all(&pkg).unwrap();
    std::fs::write(pkg.join("nested.py"), code).unwrap();
    let mut host = PluginHost::new(dirs, "python3".into(), std::sync::Arc::new(|| {}));
    host.start(&mut f.ws);
    assert!(host.is_running(), "host failed to start");
    let (key, doc) = (f.key(), f.ws.shells[0].session.active_id());
    assert!(host.run_command(&mut f.ws, key, Some(doc), command, &Value::Null));
    Some((f, host))
}

fn output_panel_text(f: &Fx, name: &str) -> String {
    let ses = &f.ws.shells[0].session;
    ses.find_output_panel(name)
        .and_then(|id| ses.document(id))
        .map(|d| d.view().buffer().text())
        .unwrap_or_default()
}

/// LSP's references panel: a plugin command clears it, `append` fills it.
/// The clearing has to be over when `run_command` returns.
const REFERENCES: &str = r#"
import sublime, sublime_plugin

class ClearItCommand(sublime_plugin.TextCommand):
    def run(self, edit):
        self.view.erase(edit, sublime.Region(0, self.view.size()))

def fill(window):
    v = window.create_output_panel("refs")
    for word in ("old", "new"):
        v.run_command("clear_it")
        v.run_command("append", {"characters": word, "force": True})
    sublime.set_clipboard("filled:" + v.substr(sublime.Region(0, v.size())))

class FillNowCommand(sublime_plugin.WindowCommand):
    def run(self):
        fill(self.window)

class FillLaterCommand(sublime_plugin.WindowCommand):
    def run(self):
        sublime.set_timeout(lambda: fill(self.window), 1)
"#;

#[test]
fn real_host_runs_a_plugins_own_command_at_once() {
    let Some((f, _host)) = run_plugin(REFERENCES, "fill_now") else {
        return;
    };
    assert_eq!(output_panel_text(&f, "refs"), "new");
}

/// The same from a timer, where the editor is not waiting for the host.
#[test]
fn real_host_runs_a_plugins_own_command_at_once_from_a_timer() {
    let Some((mut f, mut host)) = run_plugin(REFERENCES, "fill_later") else {
        return;
    };
    wait_clipboard(&mut host, &mut f, "filled:new");
    assert_eq!(output_panel_text(&f, "refs"), "new");
    let ses = &f.ws.shells[0].session;
    let d = ses.find_output_panel("refs").unwrap();
    assert!(
        !ses.document(d).unwrap().view().in_edit(),
        "undo group open"
    );
}

/// Commands within a command are one undo step, and listeners may rewrite
/// them (without being asked about their own answer).
#[test]
fn real_host_nested_commands_share_the_undo_step_and_the_listeners() {
    let code = r#"
import sublime, sublime_plugin

class PutCommand(sublime_plugin.TextCommand):
    def run(self, edit, text):
        self.view.insert(edit, 0, text)

class OuterCommand(sublime_plugin.TextCommand):
    def run(self, edit):
        self.view.insert(edit, 0, "1")
        self.view.run_command("put", {"text": "2"})
        self.view.insert(edit, 0, "3")

class Listen(sublime_plugin.EventListener):
    def on_text_command(self, view, name, args):
        if name == "put":
            return ("put", {"text": args["text"] + "!"})
"#;
    let Some((mut f, _host)) = run_plugin(code, "outer") else {
        return;
    };
    let ses = &mut f.ws.shells[0].session;
    assert_eq!(ses.doc.view().buffer().text(), "32!1abc");
    ses.run_command("undo", &Value::Null);
    assert_eq!(ses.doc.view().buffer().text(), "abc");
}

/// A thread (LSP's log) that asks for a panel while the editor waits for an
/// `on_text_command` answer gets it afterwards, not an error.
#[test]
fn real_host_other_requests_wait_for_a_command_hook() {
    let code = r#"
import sublime, sublime_plugin, threading, time

class ReadyCommand(sublime_plugin.WindowCommand):
    def run(self):
        pass

def ask(window):
    try:
        sublime.set_clipboard("panel:%s" % window.active_panel())
    except Exception as e:
        sublime.set_clipboard("error:%s" % e)

class Listen(sublime_plugin.EventListener):
    def on_text_command(self, view, name, args):
        if name == "insert":
            threading.Thread(target=ask, args=(view.window(),)).start()
            time.sleep(0.05)
"#;
    let Some((mut f, host)) = run_plugin(code, "ready") else {
        return;
    };
    let host = std::rc::Rc::new(std::cell::RefCell::new(host));
    f.ws.shells[0].session.set_plugin_host(host.clone());
    f.ws.shells[0].run_command("insert", &json!({"characters": "x"}));
    wait_clipboard(&mut host.borrow_mut(), &mut f, "panel:None");
}

/// The real Python host: a timer's request that a key's context query left
/// for later doesn't block the completion question that comes right after.
#[test]
fn real_host_completions_after_a_put_off_request() {
    let code = r#"
import sublime, sublime_plugin

class ReadyCommand(sublime_plugin.WindowCommand):
    def run(self):
        view = self.window.active_view()
        sublime.set_timeout(lambda: view.size(), 0)

class Listen(sublime_plugin.EventListener):
    def on_query_context(self, view, key, operator, operand, match_all):
        return True if key == "mine" else None

    def on_query_completions(self, view, prefix, locations):
        return ["zzfoo"]
"#;
    let Some((mut f, mut host)) = run_plugin(code, "ready") else {
        return;
    };
    // The timer's request is on its way; nobody polls.
    std::thread::sleep(std::time::Duration::from_millis(300));
    let doc = f.ws.shells[0].session.active_id();
    let v = view_id(f.key(), doc);
    let known = host.query_context(
        v,
        f.ws.shells[0].session.document(doc).unwrap(),
        "mine",
        hl_keymap::Operator::Equal,
        &json!(true),
        false,
    );
    assert_eq!(known, Some(true));
    let q = crate::session::CompletionQuestion {
        id: 1,
        view: v,
        prefix: "zz".into(),
        locations: vec![0],
    };
    let c = host.query_completions(&mut f.ws, &q);
    assert_eq!(c.pending, 0, "timed out");
    assert_eq!(c.items.len(), 1);
}

/// The real Python host: a plugin opens a quick panel and receives the
/// highlight / selection callbacks, shows a plugin output panel through
/// `run_command("show_panel", ...)`, and drives an input panel.
#[test]
fn real_host_panels_and_callbacks() {
    let has_python = std::process::Command::new("python3")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success());
    if !has_python {
        eprintln!("python3 not found; skipping");
        return;
    }
    let mut f = fx("abc");
    let dirs = f.ws.shells[0].session.dirs().clone();
    let pkg = dirs.packages().join("Panels");
    std::fs::create_dir_all(&pkg).unwrap();
    std::fs::write(
        pkg.join("panels.py"),
        r#"
import sublime, sublime_plugin

class PickCommand(sublime_plugin.TextCommand):
    def run(self, edit):
        sublime.active_window().show_quick_panel(
            ["aa", "bb", "cc"], self.on_pick,
            on_highlight=self.on_hl, placeholder="pick")

    def on_pick(self, index):
        sublime.set_clipboard("picked:%d" % index)

    def on_hl(self, index):
        sublime.set_clipboard("hl:%d" % index)


class PanelCommand(sublime_plugin.WindowCommand):
    def run(self):
        v = self.window.create_output_panel("log")
        v.set_read_only(True)
        v.assign_syntax("Packages/Rust/Rust.sublime-syntax")
        v.settings().set("result_file_regex",
                         r"^(?P<file>[^:]+):(?P<line>\d+):(?P<column>\d+): (?P<message>.*)$")
        v.settings().set("result_base_dir", self.window.folders()[0])
        self.window.run_command("show_panel", {"panel": "output.log"})
        v.run_command("append", {"characters": "a.txt:1:1: boom\n"})
        sublime.set_clipboard("panel:%d:%s:%s" % (v.id(), self.window.active_panel(),
                                                  v.syntax().name))


class AskCommand(sublime_plugin.WindowCommand):
    def run(self):
        self.window.show_input_panel("Name:", "x", self.done, self.change, self.cancel)

    def done(self, text):
        sublime.set_clipboard("done:%s" % text)

    def change(self, text):
        sublime.set_clipboard("change:%s" % text)

    def cancel(self):
        sublime.set_clipboard("cancelled")
"#,
    )
    .unwrap();
    let mut host = PluginHost::new(dirs, "python3".into(), std::sync::Arc::new(|| {}));
    host.start(&mut f.ws);
    assert!(host.is_running(), "host failed to start");
    assert_eq!(host.commands().kind_of("pick"), Some("text"));
    assert_eq!(host.commands().kind_of("panel"), Some("window"));
    assert_eq!(host.commands().kind_of("ask"), Some("window"));

    let key = f.key();
    let doc = f.ws.shells[0].session.active_id();
    let view = f.view();

    // -- quick panel: open, highlight, select --------------------------------
    assert!(host.run_command(&mut f.ws, key, Some(doc), "pick", &Value::Null));
    {
        let sh = &f.ws.shells[0];
        assert!(sh.overlay_visible(), "quick panel did not open");
        assert_eq!(sh.overlay_rows(), ["aa", "bb", "cc"]);
    }
    press(&mut f, "down");
    press(&mut f, "enter");
    assert!(!f.ws.shells[0].overlay_visible());
    host.after_input(&mut f.ws);
    wait_clipboard(&mut host, &mut f, "picked:1");

    // -- output panel through run_command("show_panel", ...): a real view --
    assert!(host.run_command(&mut f.ws, key, Some(doc), "panel", &Value::Null));
    {
        let sh = &f.ws.shells[0];
        assert!(sh.output_panel_visible(), "output panel did not open");
    }
    // The plugin made the panel read-only, gave it the Rust syntax and
    // appended an error line; the panel view is the result target.
    let panel = api::serve(
        &mut f.ws,
        &mut host.api,
        "window.find_output_panel",
        json!({"window_id": key, "name": "log"}),
    )
    .unwrap();
    let pd = split_view_id(panel.as_u64().unwrap()).1;
    assert_eq!(
        api::serve(
            &mut f.ws,
            &mut host.api,
            "view.is_read_only",
            json!({"view_id": panel})
        ),
        Ok(json!(true))
    );
    assert_eq!(
        api::serve(
            &mut f.ws,
            &mut host.api,
            "view.syntax",
            json!({"view_id": panel})
        )
        .unwrap()["name"],
        json!("Rust")
    );
    assert_eq!(
        api::serve(
            &mut f.ws,
            &mut host.api,
            "view.substr",
            json!({"view_id": panel, "region": [0, 100]})
        ),
        Ok(json!("a.txt:1:1: boom\n"))
    );
    assert_eq!(f.ws.shells[0].session.current_result_panel(), Some(pd));
    // F4 (next_result) navigates the plugin panel's result_*: opens a.txt.
    f.ws.shells[0].run_command("next_result", &Value::Null);
    assert!(
        f.ws.shells[0]
            .session
            .doc
            .path()
            .unwrap()
            .ends_with("a.txt"),
        "next_result did not open a.txt"
    );
    assert_eq!(f.ws.shells[0].session.doc.caret(), (0, 0));
    // Back to the editor; the panel is still shown (F4 does not hide it).
    api::serve(
        &mut f.ws,
        &mut host.api,
        "window.run_command",
        json!({"window_id": key, "name": "focus_view", "args": {"view_id": view}}),
    )
    .unwrap();
    assert!(f.ws.shells[0].output_panel_visible());
    // The panel view is not among the window's views.
    assert_eq!(
        api::serve(
            &mut f.ws,
            &mut host.api,
            "window.views",
            json!({"window_id": key})
        ),
        Ok(json!([view]))
    );
    let cb = f.ws.shells[0].session.clipboard_get();
    assert!(
        cb.starts_with("panel:") && cb.ends_with(":output.log:Rust"),
        "{cb}"
    );
    assert_eq!(
        api::serve(
            &mut f.ws,
            &mut host.api,
            "window.active_panel",
            json!({"window_id": key})
        ),
        Ok(json!("output.log"))
    );
    assert_eq!(
        api::serve(
            &mut f.ws,
            &mut host.api,
            "window.panels",
            json!({"window_id": key})
        ),
        Ok(json!(["output.log"]))
    );
    // hide_panel via run_command hides it again.
    api::serve(
        &mut f.ws,
        &mut host.api,
        "window.run_command",
        json!({"window_id": key, "name": "hide_panel"}),
    )
    .unwrap();
    assert!(!f.ws.shells[0].output_panel_visible());

    // -- input panel: change + done -------------------------------------------
    assert!(host.run_command(&mut f.ws, key, Some(doc), "ask", &Value::Null));
    assert!(f.ws.shells[0].input_open(), "input panel did not open");
    press(&mut f, "h");
    press(&mut f, "i");
    press(&mut f, "enter");
    assert!(!f.ws.shells[0].input_open());
    host.after_input(&mut f.ws);
    wait_clipboard(&mut host, &mut f, "done:hi");

    // -- input panel cancelled -------------------------------------------------
    assert!(host.run_command(&mut f.ws, key, Some(doc), "ask", &Value::Null));
    press(&mut f, "escape");
    host.after_input(&mut f.ws);
    wait_clipboard(&mut host, &mut f, "cancelled");

    host.shutdown();
    assert!(!host.is_running());
}

#[test]
fn hooks_of_parses_the_reported_listeners() {
    let h = hooks_of(&json!({"hooks": ["on_text_command", "on_pre_save"]}));
    assert!(h.contains("on_text_command") && h.contains("on_pre_save"));
    assert!(hooks_of(&json!({"text": []})).is_empty());
    assert!(hooks_of(&json!({"hooks": "nope"})).is_empty());
}

#[test]
fn watcher_reports_post_save_even_when_the_save_edited_the_buffer() {
    let mut f = fx("abc");
    let mut w = watch::Watcher::default();
    w.reset(&f.ws);
    f.ws.shells[0].run_command("insert", &json!({"characters": "x"}));
    w.diff(&f.ws); // now dirty; the watcher saw that state
    // on_pre_save edited the buffer again and the write marked it saved.
    f.ws.shells[0].run_command("insert", &json!({"characters": "y"}));
    f.ws.shells[0].session.doc.view_mut().mark_saved();
    let evs = w.diff(&f.ws);
    let names: Vec<&str> = evs.iter().map(|e| e["name"].as_str().unwrap()).collect();
    assert_eq!(
        names,
        [
            "on_text_changed",
            "on_modified",
            "on_selection_modified",
            "on_post_save"
        ]
    );
}

/// A package with files, created before the session so the `PackageSet`
/// (palette, menus) sees it too.
fn fx_pkg(text: &str, pkg: &str, files: &[(&str, &str)]) -> Fx {
    let t = tempfile::tempdir().unwrap();
    // Canonical (`/var` is a symlink to `/private/var` on macOS), like the
    // folders and the project index.
    let root = std::fs::canonicalize(t.path()).unwrap().join("proj");
    std::fs::create_dir_all(&root).unwrap();
    let file = root.join("a.txt");
    std::fs::write(&file, text).unwrap();
    let data = t.path().join("data");
    let pkg_dir = data.join("Packages").join(pkg);
    std::fs::create_dir_all(&pkg_dir).unwrap();
    for (name, content) in files {
        std::fs::write(pkg_dir.join(name), content).unwrap();
    }
    let session = Session::with_args(
        DataDirs::at(data),
        &[file],
        std::slice::from_ref(&root),
        false,
    )
    .unwrap();
    Fx {
        _t: t,
        root,
        ws: Ws {
            shells: vec![Shell::new(session)],
        },
        st: ApiState::default(),
    }
}

fn python3_available() -> bool {
    std::process::Command::new("python3")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

/// The real Python host: `on_text_command` / `on_window_command` rewrite
/// and cancel, `on_post_*_command` fires, a plugin command is rewritten to
/// another plugin command, `on_pre_save` formats the buffer before the
/// write, and `on_post_save` arrives through the watcher.
#[test]
fn real_host_command_hooks_pre_save_and_palette() {
    if !python3_available() {
        eprintln!("python3 not found; skipping");
        return;
    }
    let mut f = fx_pkg(
        "abc",
        "Hooks",
        &[
            (
                "hooks.py",
                r#"
import sublime, sublime_plugin

class HelloCommand(sublime_plugin.TextCommand):
    def run(self, edit, who="world"):
        self.view.insert(edit, 0, "hello %s " % who)

class OrigCommand(sublime_plugin.TextCommand):
    def run(self, edit):
        self.view.insert(edit, 0, "orig ")

class CancelMeCommand(sublime_plugin.TextCommand):
    def run(self, edit):
        self.view.insert(edit, 0, "CANCELLED ")

class FmtSaveCommand(sublime_plugin.TextCommand):
    def run(self, edit):
        self.view.replace(edit, sublime.Region(0, self.view.size()), "formatted")

class PalThingCommand(sublime_plugin.TextCommand):
    def run(self, edit):
        pass
    def is_enabled(self):
        return self.view.settings().get("pal_on") is True
    def description(self):
        return "Pal Thing"

class Hooks(sublime_plugin.EventListener):
    def on_text_command(self, view, name, args):
        if name == "insert" and isinstance(args, dict) and args.get("characters") == "hook":
            return ("insert", {"characters": "XX"})
        if name == "insert" and isinstance(args, dict) and args.get("characters") == "no":
            return ""
        if name == "orig":
            return ("hello", {"who": "rewritten"})
        if name == "cancel_me":
            return ""
        return None
    def on_window_command(self, window, name, args):
        if name == "close":
            return ""
        return None
    def on_post_text_command(self, view, name, args):
        view.set_status("post", name)
    def on_post_window_command(self, window, name, args):
        sublime.set_clipboard("post:" + name)
    def on_pre_save(self, view):
        view.run_command("fmt_save")
    def on_post_save(self, view):
        view.set_status("saved", "yes")
"#,
            ),
            (
                "Hooks.sublime-commands",
                r#"[{"caption": "Original caption", "command": "pal_thing"}]"#,
            ),
            (
                "Main.sublime-menu",
                r#"[{"caption": "Pal Menu", "command": "pal_thing", "id": "pal_menu"}]"#,
            ),
        ],
    );
    let dirs = f.ws.shells[0].session.dirs().clone();
    let host = std::rc::Rc::new(std::cell::RefCell::new(PluginHost::new(
        dirs,
        "python3".into(),
        std::sync::Arc::new(|| {}),
    )));
    host.borrow_mut().start(&mut f.ws);
    assert!(host.borrow_mut().is_running(), "host failed to start");
    assert!(host.borrow().has_hook("on_text_command"));
    assert!(host.borrow().has_hook("on_window_command"));
    assert!(host.borrow().has_hook("on_pre_save"));
    assert!(host.borrow().has_hook("on_post_save"));
    assert!(!host.borrow().has_hook("on_activated"));
    f.ws.shells[0].session.set_plugin_host(host.clone());
    let key = f.key();
    let doc = f.ws.shells[0].session.active_id();
    let v = f.view();

    // Palette and menu query the plugin command through command.query.
    let entries = f.ws.shells[0].session.palette_entries();
    assert!(
        !entries.iter().any(|e| e.command == "pal_thing"),
        "disabled plugin command must be hidden: {entries:?}"
    );
    let mut h = host.borrow_mut();
    api::serve(
        &mut f.ws,
        &mut h.api,
        "settings.set",
        json!({"target": {"view": v}, "key": "pal_on", "value": true}),
    )
    .unwrap();
    drop(h);
    let entries = f.ws.shells[0].session.palette_entries();
    let pal = entries.iter().find(|e| e.command == "pal_thing");
    assert_eq!(pal.map(|e| e.caption.as_str()), Some("Pal Thing"));
    let menu = f.ws.shells[0].session.main_menu_entries();
    let item = menu
        .iter()
        .find(|e| e.command.as_deref() == Some("pal_thing"))
        .expect("menu entry for the plugin command");
    assert!(item.enabled, "{item:?}");
    // The command's description overrides the menu caption, as for native ones.
    assert_eq!(item.caption, "Pal Thing");

    // on_text_command rewrites a native command.
    f.ws.shells[0].run_command("insert", &json!({"characters": "hook"}));
    assert_eq!(f.text(), "XXabc");
    // ... and cancels it.
    let r = f.ws.shells[0].run_command("insert", &json!({"characters": "no"}));
    assert_eq!(r, RunResult::Ran);
    assert_eq!(f.text(), "XXabc");
    // on_post_text_command ran and its set_status arrived via poll.
    let mut post = Value::Null;
    for _ in 0..200 {
        host.borrow_mut().poll(&mut f.ws);
        post = api::serve(
            &mut f.ws,
            &mut host.borrow_mut().api,
            "view.get_status",
            json!({"view_id": v, "key": "post"}),
        )
        .unwrap();
        if post == json!("insert") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(post, json!("insert"));

    // on_window_command cancels "close" (a cancelled command gets no post event).
    let docs_before = f.ws.shells[0].session.doc_ids().len();
    let r = f.ws.shells[0].run_command("close", &Value::Null);
    assert_eq!(r, RunResult::Ran);
    assert_eq!(f.ws.shells[0].session.doc_ids().len(), docs_before);
    // A window command that runs gets on_post_window_command.
    f.ws.shells[0].run_command("toggle_side_bar", &Value::Null);
    for _ in 0..200 {
        host.borrow_mut().poll(&mut f.ws);
        if f.ws.shells[0].session.clipboard_get() == "post:toggle_side_bar" {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(
        f.ws.shells[0].session.clipboard_get(),
        "post:toggle_side_bar"
    );

    // A plugin command rewritten to another plugin command.
    assert!(
        host.borrow_mut()
            .run_command(&mut f.ws, key, Some(doc), "orig", &json!({}))
    );
    assert_eq!(f.text(), "hello rewritten XXabc");
    assert!(
        host.borrow_mut()
            .run_command(&mut f.ws, key, Some(doc), "cancel_me", &json!({}))
    );
    assert_eq!(f.text(), "hello rewritten XXabc");

    // on_pre_save formats the buffer; the formatted text is what is saved.
    host.borrow_mut().after_input(&mut f.ws);
    f.ws.shells[0].run_command("save", &Value::Null);
    let saved = std::fs::read_to_string(f.root.join("a.txt")).unwrap();
    assert_eq!(saved, "formatted");
    // on_post_save comes through the watcher path.
    let mut saved_status = Value::Null;
    for _ in 0..200 {
        host.borrow_mut().poll(&mut f.ws);
        host.borrow_mut().after_input(&mut f.ws);
        saved_status = api::serve(
            &mut f.ws,
            &mut host.borrow_mut().api,
            "view.get_status",
            json!({"view_id": v, "key": "saved"}),
        )
        .unwrap();
        if saved_status == json!("yes") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(saved_status, json!("yes"));

    host.borrow_mut().shutdown();
    assert!(!host.borrow_mut().is_running());
}

/// Like [`fx`], but the opened file has another name (its syntax follows).
fn fx_as(name: &str, text: &str) -> Fx {
    let t = tempfile::tempdir().unwrap();
    // Canonical (`/var` is a symlink to `/private/var` on macOS), like the
    // folders and the project index.
    let root = std::fs::canonicalize(t.path()).unwrap().join("proj");
    std::fs::create_dir_all(&root).unwrap();
    let file = root.join(name);
    std::fs::write(&file, text).unwrap();
    let session = Session::with_args(
        DataDirs::at(t.path().join("data")),
        &[file],
        std::slice::from_ref(&root),
        false,
    )
    .unwrap();
    Fx {
        _t: t,
        root,
        ws: Ws {
            shells: vec![Shell::new(session)],
        },
        st: ApiState::default(),
    }
}

#[test]
fn find_flags_wholeword_reverse_wrap() {
    // "cat concatenate cat\nscat\n"
    let mut f = fx("cat concatenate cat\nscat\n");
    let v = f.view();
    let find = |f: &mut Fx, pat: &str, start: u64, flags: u64| {
        f.ok(
            "view.find",
            json!({"view_id": v, "pattern": pat, "start_point": start, "flags": flags}),
        )
    };
    let ww = sublime_flag_wholeword();
    assert_eq!(find(&mut f, "cat", 0, ww), json!([0, 3])); // whole word
    assert_eq!(find(&mut f, "cat", 4, ww), json!([16, 19])); // skips "concatenate"
    assert_eq!(find(&mut f, "cat", 4, 0), json!([7, 10])); // inside "concatenate"
    assert_eq!(find(&mut f, "cat", 20, ww), json!([-1, -1])); // "scat" is not whole
    // REVERSE searches backwards from start_point (matches ending at or
    // before it).
    assert_eq!(find(&mut f, "cat", 24, 8), json!([21, 24])); // REVERSE ("scat")
    assert_eq!(find(&mut f, "cat", 20, 8), json!([16, 19]));
    assert_eq!(find(&mut f, "cat", 2, 8), json!([-1, -1])); // nothing before
    // WRAP wraps around the end (forward) / start (reverse).
    assert_eq!(find(&mut f, "cat", 24, 16), json!([0, 3])); // WRAP: back to the start
    assert_eq!(find(&mut f, "cat", 0, 8 | 16), json!([21, 24])); // REVERSE|WRAP
    assert_eq!(find(&mut f, "cat", 24, 0), json!([-1, -1])); // no wrap: nothing after
    // find_all honours WHOLEWORD; REVERSE/WRAP do not change the set.
    assert_eq!(
        f.ok(
            "view.find_all",
            json!({"view_id": v, "pattern": "cat", "flags": ww})
        ),
        json!([[0, 3], [16, 19]])
    );
    assert_eq!(
        f.ok(
            "view.find_all",
            json!({"view_id": v, "pattern": "cat", "flags": 8 | 16})
        ),
        json!([[0, 3], [7, 10], [16, 19], [21, 24]])
    );
}

/// `sublime.WHOLEWORD` (the value sublime.py sends).
fn sublime_flag_wholeword() -> u64 {
    4
}

#[test]
fn find_by_selector_and_syntax_objects() {
    let mut f = fx_as("a.py", "def foo():\n    pass\n");
    let v = f.view();
    // The file's syntax was detected from the extension.
    let syn = f.ok("view.syntax", json!({"view_id": v}));
    assert_eq!(syn["name"], json!("Python"));
    assert_eq!(syn["scope"], json!("source.python"));
    assert_eq!(syn["path"], json!("Packages/Python/Python.sublime-syntax"));
    assert_eq!(syn["hidden"], json!(false));

    // find_by_selector: matched regions, adjacent tokens merged.
    let all = f.ok(
        "view.find_by_selector",
        json!({"view_id": v, "selector": "source.python"}),
    );
    assert_eq!(all, json!([[0, 20]])); // the whole buffer, one merged region
    assert_eq!(
        f.ok(
            "view.find_by_selector",
            json!({"view_id": v, "selector": "entity.name.function"})
        ),
        json!([[4, 7]])
    );
    assert_eq!(
        f.ok(
            "view.find_by_selector",
            json!({"view_id": v, "selector": "keyword"})
        ),
        // `def` (keyword.declaration.function) and "pass", newline included
        // (last token of the line)
        json!([[0, 3], [15, 20]])
    );
    assert_eq!(
        f.ok(
            "view.find_by_selector",
            json!({"view_id": v, "selector": "keyword.declaration.function"})
        ),
        json!([[0, 3]]) // "def"
    );
    assert_eq!(
        f.ok(
            "view.find_by_selector",
            json!({"view_id": v, "selector": "no.such.scope"})
        ),
        json!([])
    );

    // assign_syntax by path and by scope:.
    f.ok(
        "view.assign_syntax",
        json!({"view_id": v, "syntax": "scope:source.rust"}),
    );
    let syn = f.ok("view.syntax", json!({"view_id": v}));
    assert_eq!(syn["name"], json!("Rust"));
    f.ok(
        "view.assign_syntax",
        json!({"view_id": v, "syntax": "Packages/Python/Python.sublime-syntax"}),
    );
    assert_eq!(
        f.ok("view.syntax", json!({"view_id": v}))["name"],
        json!("Python")
    );
    // An unknown syntax leaves the view's syntax alone (no error).
    f.ok(
        "view.assign_syntax",
        json!({"view_id": v, "syntax": "Packages/Nope/Nope.sublime-syntax"}),
    );
    assert_eq!(
        f.ok("view.syntax", json!({"view_id": v}))["name"],
        json!("Python")
    );

    // The application-level syntax queries.
    let all = f.ok("app.list_syntaxes", json!({}));
    let arr = all.as_array().unwrap();
    assert!(arr.len() > 50);
    assert!(
        arr.iter().any(|s| s["name"] == json!("Rust")
            && s["path"] == json!("Packages/Rust/Rust.sublime-syntax"))
    );
    let by_name = f.ok("app.find_syntax_by_name", json!({"name": "Rust"}));
    assert_eq!(by_name.as_array().unwrap().len(), 1);
    assert_eq!(
        f.ok("app.find_syntax_by_name", json!({"name": "No Such Syntax"})),
        json!([])
    );
    let by_scope = f.ok(
        "app.find_syntax_by_scope",
        json!({"scope": "source.python"}),
    );
    assert_eq!(by_scope[0]["name"], json!("Python"));
    let for_file = f.ok(
        "app.find_syntax_for_file",
        json!({"path": "/tmp/x/main.rs"}),
    );
    assert_eq!(for_file["name"], json!("Rust"));
    let shebang = f.ok(
        "app.find_syntax_for_file",
        json!({"path": "/tmp/x/run", "first_line": "#!/usr/bin/env python3"}),
    );
    assert_eq!(shebang["name"], json!("Python"));
    assert_eq!(
        f.ok("app.syntax_from_path", json!({"path": "/tmp/x/Makefile"}))["name"],
        f.ok(
            "app.find_syntax_for_file",
            json!({"path": "/tmp/x/Makefile"})
        )["name"]
    );
    // Unknown extensions fall back to Plain Text.
    assert_eq!(
        f.ok(
            "app.find_syntax_for_file",
            json!({"path": "/tmp/x/file.unknownext"})
        )["name"],
        json!("Plain Text")
    );
}

#[test]
fn window_layout_sheets_and_symbols() {
    let mut f = fx_as(
        "main.rs",
        "fn main() {\n    let x = 1;\n}\n\nfn helper() {}\n",
    );
    let k = f.key();
    let v = f.view();
    // The default layout: one group filling the area.
    assert_eq!(
        f.ok("window.get_layout", json!({"window_id": k})),
        json!({"cols": [0.0, 1.0], "rows": [0.0, 1.0], "cells": [[0, 0, 1, 1]]})
    );
    assert_eq!(
        f.ok("window.layout", json!({"window_id": k})),
        json!({
            "cols": [0.0, 1.0], "rows": [0.0, 1.0], "cells": [[0, 0, 1, 1]]
        })
    );
    // Split into two columns.
    f.ok(
        "window.set_layout",
        json!({"window_id": k, "layout": {
            "cols": [0.0, 0.5, 1.0], "rows": [0.0, 1.0],
            "cells": [[0, 0, 1, 1], [1, 0, 2, 1]]
        }}),
    );
    assert_eq!(f.ok("window.num_groups", json!({"window_id": k})), json!(2));
    assert_eq!(
        f.ok("window.get_layout", json!({"window_id": k})),
        json!({"cols": [0.0, 0.5, 1.0], "rows": [0.0, 1.0],
               "cells": [[0, 0, 1, 1], [1, 0, 2, 1]]})
    );
    // Bad layouts are rejected.
    assert!(
        f.call(
            "window.set_layout",
            json!({"window_id": k, "layout": {"cols": [0.0, 0.2], "rows": [0.0, 1.0],
                   "cells": [[0, 0, 1, 1], [0, 0, 1, 1]]}})
        )
        .is_err()
    );
    // Sheets: one per tab, in order; the view's sheet is its own handle.
    assert_eq!(f.ok("window.sheets", json!({"window_id": k})), json!([v]));
    assert_eq!(f.ok("view.sheet", json!({"view_id": v})), json!(v));
    // A second document, then select_sheets focuses it.
    let b = f.root.join("b.rs");
    std::fs::write(&b, "fn other() {}\n").unwrap();
    let v2 = f.ok("window.open_file", json!({"window_id": k, "path": b}));
    assert_eq!(
        f.ok("window.sheets", json!({"window_id": k})),
        json!([v, v2])
    );
    f.ok(
        "window.select_sheets",
        json!({"window_id": k, "sheet_ids": [v]}),
    );
    assert_eq!(
        f.ok("window.active_view", json!({"window_id": k})),
        json!(v)
    );
    f.ok(
        "window.select_sheets",
        json!({"window_id": k, "sheet_ids": [v2]}),
    );
    assert_eq!(
        f.ok("window.active_view", json!({"window_id": k})),
        json!(v2)
    );
    // Symbols of the open files.
    let locs = f.ok(
        "window.lookup_symbol_in_open_files",
        json!({"window_id": k, "symbol": "helper"}),
    );
    let arr = locs.as_array().unwrap();
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["row"], json!(4));
    assert_eq!(arr[0]["col"], json!(3));
    assert_eq!(arr[0]["syntax"], json!("Rust"));
    assert!(arr[0]["path"].as_str().unwrap().ends_with("main.rs"));
    assert_eq!(arr[0]["display_name"], json!("main.rs")); // relative to the folder
    // The project index (main.rs and b.rs on disk) gives the same answer
    // once it has caught up.
    f.ws.shells[0].session.sync_settings();
    let idle = f.ws.shells[0]
        .session
        .symbol_index()
        .expect("the folder is indexed")
        .wait_idle(std::time::Duration::from_secs(120));
    assert!(idle);
    assert_eq!(
        f.ok(
            "window.lookup_symbol_in_index",
            json!({"window_id": k, "symbol": "helper"})
        ),
        locs
    );
    // symbol_locations: both lists by default; `type` 1 = definitions,
    // 2 = references; kinds come as [id, letter, name].
    let any = f.ok(
        "window.symbol_locations",
        json!({"window_id": k, "symbol": "other"}),
    );
    assert_eq!(any.as_array().unwrap().len(), 1);
    assert_eq!(any[0]["type"], json!(1));
    assert_eq!(any[0]["kind"], json!([3, "f", "function"]));
    assert_eq!(
        f.ok(
            "window.lookup_references_in_index",
            json!({"window_id": k, "symbol": "other"})
        ),
        json!([])
    );
    assert_eq!(
        f.ok(
            "window.lookup_symbol_in_open_files",
            json!({"window_id": k, "symbol": "no_such_symbol"})
        ),
        json!([])
    );
}

#[test]
fn view_name_scratch_read_only_retarget_close_and_format() {
    let mut f = fx("hello\n");
    let (k, v) = (f.key(), f.view());
    // name / set_name
    assert_eq!(f.ok("view.name", json!({"view_id": v})), json!(""));
    f.ok("view.set_name", json!({"view_id": v, "name": "My Tab"}));
    assert_eq!(f.ok("view.name", json!({"view_id": v})), json!("My Tab"));
    assert_eq!(f.ws.shells[0].session.doc.name(), "My Tab");
    // read_only
    assert_eq!(
        f.ok("view.is_read_only", json!({"view_id": v})),
        json!(false)
    );
    f.ok("view.set_read_only", json!({"view_id": v, "flag": true}));
    assert_eq!(
        f.ok("view.is_read_only", json!({"view_id": v})),
        json!(true)
    );
    // scratch
    assert_eq!(f.ok("view.is_scratch", json!({"view_id": v})), json!(false));
    f.ok("view.set_scratch", json!({"view_id": v, "flag": true}));
    assert_eq!(f.ok("view.is_scratch", json!({"view_id": v})), json!(true));
    f.ok("view.set_scratch", json!({"view_id": v, "flag": false}));
    assert_eq!(f.ok("view.is_scratch", json!({"view_id": v})), json!(false));
    // retarget changes the save path
    let new_path = f.root.join("renamed.txt");
    f.ok(
        "view.retarget",
        json!({"view_id": v, "new_fname": new_path}),
    );
    assert!(
        f.ok("view.file_name", json!({"view_id": v}))
            .as_str()
            .unwrap()
            .ends_with("renamed.txt")
    );
    assert_eq!(
        f.ok(
            "window.find_open_file",
            json!({"window_id": k, "path": new_path})
        ),
        json!(v)
    );
    // encoding / line endings
    assert_eq!(f.ok("view.encoding", json!({"view_id": v})), json!("UTF-8"));
    f.ok(
        "view.set_encoding",
        json!({"view_id": v, "encoding": "UTF-16LE"}),
    );
    assert_eq!(
        f.ok("view.encoding", json!({"view_id": v})),
        json!("UTF-16LE")
    );
    f.ok(
        "view.set_line_endings",
        json!({"view_id": v, "line_endings": "Windows"}),
    );
    assert_eq!(
        f.ok("view.line_endings", json!({"view_id": v})),
        json!("Windows")
    );
    assert!(
        f.call(
            "view.set_line_endings",
            json!({"view_id": v, "line_endings": "Nope"})
        )
        .is_err()
    );
    // close: the view handle dies and is in no sheet.
    assert_eq!(f.ok("view.sheet", json!({"view_id": v})), json!(v));
    assert_eq!(f.ok("view.close", json!({"view_id": v})), json!(true));
    assert_eq!(f.ok("view.is_valid", json!({"view_id": v})), json!(false));
    assert_eq!(f.ok("view.sheet", json!({"view_id": v})), json!(0));
    // Closing the last tab leaves a fresh untitled one.
    let views = f.ok("window.views", json!({"window_id": k}));
    assert_eq!(views.as_array().unwrap().len(), 1);
    assert_ne!(views[0], json!(v));
}

/// The real Python host: the F3 API gaps through `sublime.py` — find flags,
/// find_by_selector, syntax objects, layout/sheets, view flags, symbols.
#[test]
fn real_host_api_gaps_f3() {
    if !python3_available() {
        eprintln!("python3 not found; skipping");
        return;
    }
    let mut f = fx_pkg(
        "def foo():\n    pass\n",
        "Gaps",
        &[(
            "gaps.py",
            r#"
import sublime, sublime_plugin

class ProbeCommand(sublime_plugin.TextCommand):
    def run(self, edit):
        v = self.view
        w = v.window()
        out = []
        # find flags
        r = v.find("pass", 0, sublime.WHOLEWORD | sublime.LITERAL)
        out.append(("ww", (r.begin(), r.end())))
        r = v.find("pass", v.size(), sublime.REVERSE)
        out.append(("rev", (r.begin(), r.end())))
        r = v.find("def", v.size(), sublime.WRAP)
        out.append(("wrap", (r.begin(), r.end())))
        out.append(("all", [(r.begin(), r.end()) for r in
                            v.find_all("pass|def", 0, sublime.WHOLEWORD)]))
        # find_by_selector
        out.append(("sel", [(r.begin(), r.end()) for r in
                            v.find_by_selector("keyword")]))
        out.append(("selall", [(r.begin(), r.end()) for r in
                               v.find_by_selector("source.python")]))
        # syntax objects
        syn = v.syntax()
        out.append(("syntax", (syn.name, syn.scope, syn.path)))
        out.append(("by_name", [s.name for s in sublime.find_syntax_by_name("Rust")]))
        out.append(("list", len(sublime.list_syntaxes()) > 50))
        out.append(("for_file", sublime.find_syntax_for_file("/x/main.rs").name))
        # window layout / sheets
        out.append(("layout", w.get_layout()["cells"]))
        w.set_layout({"cols": [0.0, 0.5, 1.0], "rows": [0.0, 1.0],
                      "cells": [[0, 0, 1, 1], [1, 0, 2, 1]]})
        out.append(("groups", w.num_groups()))
        out.append(("layout2", w.layout()["cols"]))
        out.append(("sheets", [s.id() for s in w.sheets()]))
        out.append(("mysheet", v.sheet().id() == v.id()))
        w.select_sheets([w.sheets()[0]])
        # view flags
        v.set_name("Probe Tab")
        out.append(("name", v.name()))
        v.set_read_only(True)
        out.append(("ro", v.is_read_only()))
        v.set_read_only(False)
        v.set_scratch(True)
        out.append(("scratch", v.is_scratch()))
        v.set_scratch(False)
        # symbols
        locs = w.lookup_symbol_in_open_files("foo")
        out.append(("sym", [(l.row, l.col, l.syntax) for l in locs]))
        # settings edge cases
        s = sublime.load_settings("dir/Preferences.sublime-settings")
        s.set("k", 1)
        out.append(("settings", sublime.load_settings("Preferences.sublime-settings").get("k")))
        out.append(("expand", sublime.expand_variables("${a}!", {"a": "x"})))
        out.append(("platform", (sublime.platform(), sublime.arch(), sublime.version(),
                                 sublime.channel())))
        out.append(("exe", bool(sublime.executable_path())))
        sublime.set_clipboard(repr(out))
"#,
        )],
    );
    // The probe file must be Python-highlighted for find_by_selector.
    let probe = f.root.join("probe.py");
    std::fs::write(&probe, "def foo():\n    pass\n").unwrap();
    f.ws.shells[0].session.open_path(&probe);
    let dirs = f.ws.shells[0].session.dirs().clone();
    let mut host = PluginHost::new(dirs, "python3".into(), std::sync::Arc::new(|| {}));
    host.start(&mut f.ws);
    assert!(host.is_running(), "host failed to start");
    assert_eq!(host.commands().kind_of("probe"), Some("text"));

    let key = f.key();
    let doc = f.ws.shells[0].session.active_id();
    assert!(host.run_command(&mut f.ws, key, Some(doc), "probe", &Value::Null));
    // The command's repr(out) went to the clipboard through the real host.
    let mut got = String::new();
    for _ in 0..200 {
        host.poll(&mut f.ws);
        host.after_input(&mut f.ws);
        got = f.ws.shells[0].session.clipboard_get();
        if got.starts_with("[('ww'") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(got.starts_with("[('ww'"), "{got}");
    let has = |needle: &str| assert!(got.contains(needle), "{needle} not in {got}");
    has("('ww', (15, 19))"); // WHOLEWORD finds "pass"
    has("('rev', (15, 19))"); // REVERSE from the end finds "pass"
    has("('wrap', (0, 3))"); // WRAP finds "def" again
    has("('all', [(0, 3), (15, 19)])");
    has("('sel', [(0, 3), (15, 20)])"); // "def", "pass" + newline
    has("('selall', [(0, 20)])"); // the whole buffer merged
    has("('syntax', ('Python', 'source.python', 'Packages/Python/Python.sublime-syntax'))");
    has("('by_name', ['Rust'])");
    has("('list', True)");
    has("('for_file', 'Rust')");
    has("('layout', [[0, 0, 1, 1]])");
    has("('groups', 2)");
    has("('layout2', [0.0, 0.5, 1.0])");
    has("('mysheet', True)");
    has("('name', 'Probe Tab')");
    has("('ro', True)");
    has("('scratch', True)");
    has("('sym', [(0, 4, 'Python')])");
    has("('settings', 1)");
    has("('expand', 'x!')");
    has("('platform', ('");
    has("'4200', 'stable')");
    has("('exe', True)");
    // The flags really reached the window model and the document.
    assert_eq!(
        api::serve(
            &mut f.ws,
            &mut host.api,
            "window.num_groups",
            json!({"window_id": key})
        ),
        Ok(json!(2))
    );
    let pv = view_id(key, doc);
    assert_eq!(
        api::serve(
            &mut f.ws,
            &mut host.api,
            "view.name",
            json!({"view_id": pv})
        ),
        Ok(json!("Probe Tab"))
    );
    host.shutdown();
    assert!(!host.is_running());
}

#[test]
fn input_handler_info_parses_query_answer() {
    let v = json!({
        "id": 7, "name": "stage_list", "type": "list", "placeholder": "Stage",
        "initial_text": "hi", "initial_selection": [[0, 2]], "want_event": false,
        "command_description": "Pick a stage",
    });
    let info = InputHandlerInfo::from_value(&v).unwrap();
    assert_eq!(info.id, 7);
    assert_eq!(info.name, "stage_list");
    assert_eq!(info.kind, InputHandlerKind::List);
    assert_eq!(info.placeholder, "Stage");
    assert_eq!(info.initial_text, "hi");
    assert_eq!(info.initial_selection, vec![(0, 2)]);
    assert_eq!(info.description, "Pick a stage");
    assert_eq!(
        InputHandlerInfo::from_value(&json!({"id": 1, "name": "n", "type": "text"}))
            .unwrap()
            .kind,
        InputHandlerKind::Text
    );
    assert_eq!(
        InputHandlerInfo::from_value(&json!({"id": 1, "name": "n", "type": "back"}))
            .unwrap()
            .kind,
        InputHandlerKind::Back
    );
    assert!(InputHandlerInfo::from_value(&Value::Null).is_none());
    assert!(InputHandlerInfo::from_value(&json!({"name": "n"})).is_none());
}

/// The real Python host, driven through the `input.call` protocol the way
/// the palette drives it: `command.query` `what: "input"` opens a
/// ListInputHandler, then a chained TextInputHandler, and the command runs
/// with both collected arguments.
#[test]
fn real_host_input_handler_protocol() {
    if !python3_available() {
        eprintln!("python3 not found; skipping");
        return;
    }
    let mut f = fx_pkg(
        "abc",
        "Chain",
        &[(
            "chain.py",
            r#"
import sublime, sublime_plugin

class PickCommand(sublime_plugin.WindowCommand):
    def input(self, args):
        return StageListInputHandler()
    def input_description(self):
        return "Pick a stage"
    def run(self, stage=None, note_text=None):
        sublime.set_clipboard("ran:%s:%s" % (stage, note_text))

class NoInputCommand(sublime_plugin.WindowCommand):
    def run(self):
        pass

class StageListInputHandler(sublime_plugin.ListInputHandler):
    def placeholder(self):
        return "Stage"
    def list_items(self):
        return [("One", 1), ("Two", 2), "plain"]
    def preview(self, item):
        return "chose %r" % (item,)
    def validate(self, item):
        return item != 2
    def next_input(self, args):
        return NoteTextInputHandler()

class NoteTextInputHandler(sublime_plugin.TextInputHandler):
    def placeholder(self):
        return "Note"
    def description(self, text):
        return "Note: %s" % (text,)
    def preview(self, text):
        return sublime.Html("<b>%d</b> chars &amp; more" % len(text))
    def validate(self, text):
        return len(text) > 0
    def next_input(self, args):
        if args.get("note_text") == "back":
            return sublime_plugin.BackInputHandler()
        return None
"#,
        )],
    );
    let dirs = f.ws.shells[0].session.dirs().clone();
    let mut host = PluginHost::new(dirs, "python3".into(), std::sync::Arc::new(|| {}));
    host.start(&mut f.ws);
    assert!(host.is_running(), "host failed to start");
    let key = f.key();
    let view = f.view();
    fn chain_doc(f: &Fx) -> &crate::document::Document {
        &f.ws.shells[0].session.doc
    }
    let call = |host: &mut PluginHost, f: &Fx, id: u64, method: &str, arg: &Value, fast: bool| {
        host.input_call_doc(chain_doc(f), view, id, method, arg, fast)
    };
    let query = |host: &mut PluginHost, f: &Fx, name: &str, args: &Value| {
        host.query_input_doc(chain_doc(f), view, "window", key, name, args)
    };

    // No handler for a command without input().
    assert!(query(&mut host, &f, "no_input", &Value::Null).is_none());
    // The handler descriptor comes back through command.query what: "input".
    let info = query(&mut host, &f, "pick", &json!({})).expect("pick has an input handler");
    assert_eq!(info.kind, InputHandlerKind::List);
    assert_eq!(info.name, "stage_list");
    assert_eq!(info.placeholder, "Stage");
    assert_eq!(info.description, "Pick a stage");

    // list_items: rows with their values.
    let items = call(&mut host, &f, info.id, "list_items", &Value::Null, false).unwrap();
    assert_eq!(items["selected_index"], json!(-1));
    let rows = items["items"].as_array().unwrap();
    assert_eq!(rows[0]["trigger"], json!("One"));
    assert_eq!(rows[0]["value"], json!(1));
    assert_eq!(rows[2]["value"], json!("plain"));
    // preview / validate use the fast timeout.
    assert_eq!(
        call(&mut host, &f, info.id, "preview", &json!(1), true),
        Some(json!("chose 1"))
    );
    assert_eq!(
        call(&mut host, &f, info.id, "validate", &json!(2), true),
        Some(json!(false))
    );
    // confirm + next advance the chain to the text handler.
    assert_eq!(
        call(&mut host, &f, info.id, "confirm", &json!(1), false),
        Some(Value::Null)
    );
    let next = call(&mut host, &f, info.id, "next", &json!(1), false).unwrap();
    let note = InputHandlerInfo::from_value(&next).unwrap();
    assert_eq!(note.kind, InputHandlerKind::Text);
    assert_eq!(note.name, "note_text");
    assert_eq!(note.placeholder, "Note");
    // The Html preview is stripped to plain text host-side.
    assert_eq!(
        call(&mut host, &f, note.id, "preview", &json!("ab"), true),
        Some(json!("2 chars & more"))
    );
    assert_eq!(
        call(&mut host, &f, note.id, "description", &json!(1), false),
        Some(json!("Note: 1"))
    );
    // next_input may return a BackInputHandler.
    call(&mut host, &f, note.id, "confirm", &json!("back"), false);
    let back = call(&mut host, &f, note.id, "next", &json!("back"), false).unwrap();
    assert_eq!(
        InputHandlerInfo::from_value(&back).unwrap().kind,
        InputHandlerKind::Back
    );
    // A finished chain: next is null, then the command runs with both args.
    let info2 = query(&mut host, &f, "pick", &json!({})).unwrap();
    call(&mut host, &f, info2.id, "confirm", &json!(1), false);
    let note2 = InputHandlerInfo::from_value(
        &call(&mut host, &f, info2.id, "next", &json!(1), false).unwrap(),
    )
    .unwrap();
    call(&mut host, &f, note2.id, "confirm", &json!("yo"), false);
    assert_eq!(
        call(&mut host, &f, note2.id, "next", &json!("yo"), false),
        Some(Value::Null)
    );
    assert!(host.run_command(
        &mut f.ws,
        key,
        None,
        "pick",
        &json!({"stage": 1, "note_text": "yo"})
    ));
    assert_eq!(f.ws.shells[0].session.clipboard_get(), "ran:1:yo");
    // cancel forgets a handler; a forgotten id errors (logged, None here).
    assert_eq!(
        call(&mut host, &f, info.id, "cancel", &Value::Null, false),
        Some(Value::Null)
    );
    assert_eq!(
        call(&mut host, &f, info.id, "preview", &json!(1), true),
        None
    );
    host.shutdown();
}

/// Plugin popups through the API: show / update / hide / is_popup_visible,
/// rendering into the window's paint, link clicks firing `on_navigate`,
/// and the hide rules (Escape, typing, caret move, mouse flags).
#[test]
fn popups_via_api() {
    let mut f = fx("hello\n");
    gfx(&mut f);
    let v = f.view();
    let vp = json!({"view_id": v});
    let show = |f: &mut Fx, content: &str, flags: u64, nav: u64, hide: u64| {
        f.ok(
            "view.show_popup",
            json!({
                "view_id": v,
                "content": content,
                "flags": flags,
                "location": -1,
                "max_width": 320,
                "max_height": 240,
                "navigate_token": nav,
                "hide_token": hide,
            }),
        );
        f.ws.shells[0].paint(); // sync the popup node into the window
    };
    let texts = |f: &mut Fx| -> Vec<String> {
        f.ws.shells[0]
            .paint()
            .cmds
            .iter()
            .filter_map(|c| match c {
                hl_ui::paint::DrawCmd::Text { text, .. } => Some(text.clone()),
                _ => None,
            })
            .collect()
    };

    assert_eq!(f.ok("view.is_popup_visible", vp.clone()), json!(false));

    // Show a popup with a link.
    show(&mut f, "<b>Hi</b> <a href=\"subl:go\">go</a>", 0, 5, 6);
    assert_eq!(f.ok("view.is_popup_visible", vp.clone()), json!(true));
    let t = texts(&mut f);
    assert!(
        t.iter().any(|s| s == "Hi") && t.iter().any(|s| s == "go"),
        "{t:?}"
    );
    assert!(f.ws.shells[0].html_popup_visible());
    let rect = f.ws.shells[0].html_popup_rect().expect("popup rect");
    assert!(rect.w > 0.0 && rect.h > 0.0 && rect.w <= 320.0 && rect.h <= 240.0);
    assert!(rect.right() <= 1000.0 && rect.bottom() <= 700.0, "{rect:?}");

    // Click the link: on_navigate fires with the href, and does not hide.
    let link = {
        let sh = &f.ws.shells[0];
        let l = sh.html_popup_layout().expect("layout");
        l.links
            .iter()
            .find(|(_, href)| href == "subl:go")
            .map(|(r, _)| *r)
            .expect("link rect")
    };
    let (cx, cy) = (
        rect.x + crate::html_popup::POPUP_PAD + link.x + 1.0,
        rect.y + crate::html_popup::POPUP_PAD + link.y + 1.0,
    );
    f.ws.shells[0].pointer_down(cx, cy, hl_ui::MouseButton::Left, hl_keymap::Modifiers::NONE);
    f.ws.shells[0].pointer_up(cx, cy, hl_ui::MouseButton::Left, hl_keymap::Modifiers::NONE);
    assert_eq!(
        f.ws.shells[0].take_plugin_callbacks(),
        vec![(5, json!(["subl:go"]))]
    );
    assert!(
        f.ws.shells[0].html_popup_visible(),
        "a link click must not hide"
    );

    // A new popup hides the old one: its on_hide fires.
    show(
        &mut f,
        "<i>Keep</i>",
        u64::from(POPUP_KEEP_ON_SELECTION_MODIFIED),
        7,
        8,
    );
    assert_eq!(f.ws.shells[0].take_plugin_callbacks(), vec![(6, json!([]))]);
    assert_eq!(f.ok("view.is_popup_visible", vp.clone()), json!(true));
    assert!(texts(&mut f).iter().any(|s| s == "Keep"));

    // update_popup re-renders the content.
    f.ok(
        "view.update_popup",
        json!({"view_id": v, "content": "<i>Newer</i>"}),
    );
    let t = texts(&mut f);
    assert!(
        t.iter().any(|s| s == "Newer") && !t.iter().any(|s| s == "Keep"),
        "{t:?}"
    );

    // Typing moves the caret: kept because of KEEP_ON_SELECTION_MODIFIED.
    press(&mut f, "x");
    assert_eq!(f.text(), "xhello\n");
    assert!(
        f.ws.shells[0].html_popup_visible(),
        "KEEP_ON_SELECTION_MODIFIED must keep the popup"
    );
    assert_eq!(f.ws.shells[0].take_plugin_callbacks(), vec![]);

    // HIDE_ON_CHARACTER_EVENT hides on a typed character even when kept.
    show(
        &mut f,
        "<i>Char</i>",
        u64::from(POPUP_KEEP_ON_SELECTION_MODIFIED | POPUP_HIDE_ON_CHARACTER_EVENT),
        9,
        10,
    );
    assert_eq!(f.ws.shells[0].take_plugin_callbacks(), vec![(8, json!([]))]);
    press(&mut f, "y");
    assert!(!f.ws.shells[0].html_popup_visible());
    assert_eq!(f.ok("view.is_popup_visible", vp.clone()), json!(false));
    assert_eq!(
        f.ws.shells[0].take_plugin_callbacks(),
        vec![(10, json!([]))]
    );

    // Without KEEP_ON_SELECTION_MODIFIED, a caret move hides the popup.
    show(&mut f, "<i>Move</i>", 0, 11, 12);
    press(&mut f, "z");
    assert!(!f.ws.shells[0].html_popup_visible());
    assert_eq!(
        f.ws.shells[0].take_plugin_callbacks(),
        vec![(12, json!([]))]
    );

    // Escape hides (and is consumed by the popup).
    show(&mut f, "<i>Esc</i>", 0, 13, 14);
    assert!(f.ws.shells[0].html_popup_visible());
    press(&mut f, "escape");
    assert!(!f.ws.shells[0].html_popup_visible());
    assert_eq!(
        f.ws.shells[0].take_plugin_callbacks(),
        vec![(14, json!([]))]
    );
    assert_eq!(f.text(), "xyzhello\n", "escape must not edit");

    // HIDE_ON_MOUSE_MOVE hides on any pointer move.
    show(
        &mut f,
        "<i>Move1</i>",
        u64::from(POPUP_HIDE_ON_MOUSE_MOVE),
        15,
        16,
    );
    f.ws.shells[0].pointer_moved(300.0, 100.0);
    assert!(!f.ws.shells[0].html_popup_visible());
    assert_eq!(
        f.ws.shells[0].take_plugin_callbacks(),
        vec![(16, json!([]))]
    );

    // HIDE_ON_MOUSE_MOVE_AWAY hides only when moving away from the popup.
    show(
        &mut f,
        "<i>Move2</i>",
        u64::from(POPUP_HIDE_ON_MOUSE_MOVE_AWAY),
        17,
        18,
    );
    let r = f.ws.shells[0].html_popup_rect().unwrap();
    let near = (r.right() + 20.0, r.y + 2.0); // outside, but approaching
    let far = (r.right() + 400.0, r.bottom() + 300.0);
    f.ws.shells[0].pointer_moved(near.0, near.1);
    assert!(
        f.ws.shells[0].html_popup_visible(),
        "approaching must not hide"
    );
    f.ws.shells[0].pointer_moved(far.0, far.1);
    assert!(!f.ws.shells[0].html_popup_visible());
    assert_eq!(
        f.ws.shells[0].take_plugin_callbacks(),
        vec![(18, json!([]))]
    );

    // view.hide_popup hides and fires on_hide.
    show(&mut f, "<i>Bye</i>", 0, 19, 20);
    f.ok("view.hide_popup", vp.clone());
    assert_eq!(f.ok("view.is_popup_visible", vp.clone()), json!(false));
    assert_eq!(
        f.ws.shells[0].take_plugin_callbacks(),
        vec![(20, json!([]))]
    );
}

/// What LSP does for a definition: `add_jump_record`, then `open_file`,
/// `new_file` (a class in a jar) or `focus_view`. Closing the tab goes back.
#[test]
fn closing_a_tab_a_plugin_went_to_goes_back() {
    let mut f = fx("abc");
    let win = f.key();
    let dir = f.ws.shells[0].session.dirs().user();
    std::fs::create_dir_all(&dir).unwrap();
    let open = |f: &mut Fx, name: &str| {
        let p = dir.join(name);
        std::fs::write(&p, "x\n").unwrap();
        f.ok("window.open_file", json!({"window_id": win, "path": p}))
    };
    let active = |f: &Fx| f.view();
    let close = |f: &mut Fx| {
        f.ws.shells[0].run_command("close", &Value::Null);
        f.view()
    };
    let home = active(&f);
    let other = open(&mut f, "other.txt").as_u64().unwrap();
    f.ok(
        "window.focus_view",
        json!({"window_id": win, "view_id": home}),
    );
    let third = open(&mut f, "third.txt").as_u64().unwrap();
    assert_eq!(active(&f), third);
    // Tabs: home, third, other.
    let jar = f.ok("window.new_file", json!({"window_id": win}));
    f.ok(
        "window.focus_view",
        json!({"window_id": win, "view_id": jar}),
    );
    assert_eq!(close(&mut f), third);
    assert_eq!(close(&mut f), home);

    // An open tab: only when the plugin records the jump or a link in a
    // popup was clicked, else it is a plain switch.
    let third = open(&mut f, "third.txt").as_u64().unwrap();
    f.ok(
        "window.focus_view",
        json!({"window_id": win, "view_id": other}),
    );
    f.ok(
        "view.run_command",
        json!({"view_id": other, "name": "add_jump_record", "args": {"selection": [[0, 0]]}}),
    );
    f.ok(
        "window.focus_view",
        json!({"window_id": win, "view_id": home}),
    );
    let untitled = f.ok("window.new_file", json!({"window_id": win}));
    assert_eq!(json!(active(&f)), untitled);
    assert_eq!(close(&mut f), home);
    f.ok(
        "window.focus_view",
        json!({"window_id": win, "view_id": third}),
    );
    f.ok(
        "window.focus_view",
        json!({"window_id": win, "view_id": home}),
    );
    f.ok(
        "view.run_command",
        json!({"view_id": home, "name": "add_jump_record"}),
    );
    f.ok(
        "window.focus_view",
        json!({"window_id": win, "view_id": other}),
    );
    assert_eq!(close(&mut f), home);
}

/// A hover popup (`HIDE_ON_MOUSE_MOVE_AWAY`) stays while the pointer is on
/// the word or on its way to the popup, and its links can be clicked.
#[test]
fn a_hover_popup_can_be_reached_and_clicked() {
    let mut f = fx("Cart other = new Cart();\n");
    gfx(&mut f);
    let v = f.view();
    let show = |f: &mut Fx, content: &str| {
        f.ok(
            "view.show_popup",
            json!({
                "view_id": v, "content": content, "location": 2,
                "flags": POPUP_HIDE_ON_MOUSE_MOVE_AWAY,
                "max_width": 320, "max_height": 5000,
                "navigate_token": 1, "hide_token": 2,
            }),
        );
        f.ws.shells[0].paint();
    };
    let at = |f: &mut Fx, pt: u64| {
        let p = f.ok("view.text_to_window", json!({"view_id": v, "point": pt}));
        (
            p[0].as_f64().unwrap() as f32,
            p[1].as_f64().unwrap() as f32 + 4.0,
        )
    };
    let visible = |f: &Fx| f.ws.shells[0].html_popup_visible();
    let go = |f: &mut Fx, (x, y): (f32, f32)| f.ws.shells[0].pointer_moved(x, y);
    let link = "<a href=\"subl:toggle_side_bar\">Definition</a>";

    // Anywhere on the word, back and forth.
    show(&mut f, link);
    let (start, end) = (at(&mut f, 0), at(&mut f, 4));
    for x in [end.0 - 1.0, start.0 + 1.0, end.0 - 2.0, start.0 + 3.0] {
        go(&mut f, (x, start.1));
        assert!(visible(&f), "hidden on the word at {x}");
    }
    // Down to the popup, and around in it.
    let r = f.ws.shells[0].html_popup_rect().unwrap();
    for p in [
        (r.x + 4.0, r.y - 1.0),
        (r.x + 4.0, r.y + 3.0),
        (r.right() - 2.0, r.bottom() - 2.0),
        (r.x + 2.0, r.y + 2.0),
    ] {
        go(&mut f, p);
        assert!(visible(&f), "hidden at {p:?}");
    }
    // Resting on it is not a hover over the text underneath.
    assert!(!f.ws.shells[0].over_editor(r.x + 2.0, r.y + 2.0));

    // A click on the link tells the plugin and runs the link's command.
    let l = f.ws.shells[0].html_popup_layout().unwrap().links[0].0;
    let pad = crate::html_popup::POPUP_PAD;
    let p = (r.x + pad + l.x + 1.0, r.y + pad + l.y + 1.0);
    assert!(f.ws.shells[0].over_popup_link(p.0, p.1));
    let bar = f.ws.shells[0].session.window().sidebar_visible;
    f.ws.shells[0].pointer_down(p.0, p.1, hl_ui::MouseButton::Left, Modifiers::NONE);
    assert!(visible(&f), "hidden by the press");
    f.ws.shells[0].pointer_up(p.0, p.1, hl_ui::MouseButton::Left, Modifiers::NONE);
    assert_ne!(f.ws.shells[0].session.window().sidebar_visible, bar);
    assert_eq!(
        f.ws.shells[0].take_plugin_callbacks(),
        vec![(1, json!(["subl:toggle_side_bar"])), (2, json!([]))]
    );
    assert!(!visible(&f));
    f.ws.shells[0].session.window_mut().sidebar_visible = bar;

    // Along the line to another word: gone.
    show(&mut f, link);
    let (word, other) = (at(&mut f, 1), at(&mut f, 17));
    go(&mut f, word);
    go(&mut f, other);
    assert!(!visible(&f));

    // Too long for the window: it fits, and the wheel scrolls to the link
    // at the end instead of hiding it.
    let long = format!("{}{link}", "<p>text</p>".repeat(200));
    show(&mut f, &long);
    let r = f.ws.shells[0].html_popup_rect().unwrap();
    assert!(r.y >= 0.0 && r.bottom() <= 700.0, "{r:?}");
    go(&mut f, (r.x + 5.0, r.y + 5.0));
    f.ws.shells[0].scroll(r.x + 5.0, r.y + 5.0, 0.0, -100_000.0);
    assert!(visible(&f), "hidden by scrolling it");
    let sh = &f.ws.shells[0];
    let hit =
        (0..r.h as usize).any(|dy| sh.over_popup_link(r.x + pad + l.x + 1.0, r.y + dy as f32));
    assert!(hit, "the link is out of reach");
}

/// The real Python host: a plugin shows a popup (`view.show_popup` with
/// `on_navigate` / `on_hide`), a link click delivers the href, Escape
/// delivers `on_hide`, and the mouse resting over the text delivers
/// `on_hover(view, point, hover_zone)`.
#[test]
fn real_host_popups_and_hover() {
    if !python3_available() {
        eprintln!("python3 not found; skipping");
        return;
    }
    let mut f = fx_pkg(
        "abc",
        "Pops",
        &[(
            "pops.py",
            r#"
import sublime, sublime_plugin

class ShowPopCommand(sublime_plugin.TextCommand):
    def run(self, edit):
        self.view.show_popup(
            "<b>hi</b> <a href=\"subl:thing\">thing</a>",
            flags=sublime.HIDE_ON_CHARACTER_EVENT | sublime.KEEP_ON_SELECTION_MODIFIED,
            on_navigate=lambda href: sublime.set_clipboard("nav:" + href),
            on_hide=lambda: sublime.set_clipboard("hidden"))
        sublime.set_clipboard("shown:" + str(self.view.is_popup_visible()))

class HoverListener(sublime_plugin.EventListener):
    def on_hover(self, view, point, hover_zone):
        view.set_status("hover", "%d:%d" % (point, hover_zone))
"#,
        )],
    );
    gfx(&mut f);
    let dirs = f.ws.shells[0].session.dirs().clone();
    let host = std::rc::Rc::new(std::cell::RefCell::new(PluginHost::new(
        dirs,
        "python3".into(),
        std::sync::Arc::new(|| {}),
    )));
    host.borrow_mut().start(&mut f.ws);
    assert!(host.borrow_mut().is_running(), "host failed to start");
    assert!(host.borrow().has_hook("on_hover"));
    f.ws.shells[0].session.set_plugin_host(host.clone());
    let key = f.key();
    let doc = f.ws.shells[0].session.active_id();
    let v = f.view();

    // The plugin shows the popup; the API reports it visible and the
    // window paints its content.
    assert!(
        host.borrow_mut()
            .run_command(&mut f.ws, key, Some(doc), "show_pop", &Value::Null)
    );
    wait_clipboard(&mut host.borrow_mut(), &mut f, "shown:True");
    assert_eq!(
        api::serve(
            &mut f.ws,
            &mut host.borrow_mut().api,
            "view.is_popup_visible",
            json!({"view_id": v})
        ),
        Ok(json!(true))
    );
    assert!(
        f.ws.shells[0]
            .paint()
            .cmds
            .iter()
            .any(|c| matches!(c, hl_ui::paint::DrawCmd::Text { text, .. } if text == "thing"))
    );
    assert!(f.ws.shells[0].html_popup_visible());

    // Click the link -> on_navigate(href).
    let rect = f.ws.shells[0].html_popup_rect().unwrap();
    let link = {
        let sh = &f.ws.shells[0];
        let l = sh.html_popup_layout().unwrap();
        l.links
            .iter()
            .find(|(_, h)| h == "subl:thing")
            .map(|(r, _)| *r)
            .unwrap()
    };
    let (cx, cy) = (
        rect.x + crate::html_popup::POPUP_PAD + link.x + 1.0,
        rect.y + crate::html_popup::POPUP_PAD + link.y + 1.0,
    );
    f.ws.shells[0].pointer_down(cx, cy, hl_ui::MouseButton::Left, hl_keymap::Modifiers::NONE);
    f.ws.shells[0].pointer_up(cx, cy, hl_ui::MouseButton::Left, hl_keymap::Modifiers::NONE);
    wait_clipboard(&mut host.borrow_mut(), &mut f, "nav:subl:thing");

    // Escape hides the popup -> on_hide.
    press(&mut f, "escape");
    wait_clipboard(&mut host.borrow_mut(), &mut f, "hidden");
    assert_eq!(
        api::serve(
            &mut f.ws,
            &mut host.borrow_mut().api,
            "view.is_popup_visible",
            json!({"view_id": v})
        ),
        Ok(json!(false))
    );

    // The mouse resting over the text fires on_hover(view, point, zone):
    // hover just right of text point 0, so the zone is HOVER_TEXT.
    let w0 = f.ok("view.text_to_window", json!({"view_id": v, "point": 0}));
    let (ax, ay) = (
        w0[0].as_f64().unwrap() as f32,
        w0[1].as_f64().unwrap() as f32,
    );
    f.ws.shells[0].pointer_moved(ax + 5.0, ay + 5.0);
    f.ws.shells[0].tick(std::time::Instant::now() + std::time::Duration::from_millis(400));
    let mut hover = Value::Null;
    for _ in 0..200 {
        host.borrow_mut().poll(&mut f.ws);
        host.borrow_mut().after_input(&mut f.ws);
        hover = api::serve(
            &mut f.ws,
            &mut host.borrow_mut().api,
            "view.get_status",
            json!({"view_id": v, "key": "hover"}),
        )
        .unwrap();
        if hover != json!("") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let hs = hover.as_str().unwrap_or("");
    let (pt, zone) = hs.split_once(':').expect("point:zone status");
    assert!(pt.parse::<u64>().is_ok(), "point must be a number: {hs:?}");
    assert_eq!(zone, "1", "hover zone must be HOVER_TEXT, got {hs:?}");

    host.borrow_mut().shutdown();
    assert!(!host.borrow_mut().is_running());
}

/// Phantoms through the API: add/query/erase, mapping through edits, the
/// extra height reserved in the frame (and in `view.text_to_layout`), the
/// boxes the window draws, link clicks firing `on_navigate`, and region
/// annotations with `on_navigate` / `on_close`.
/// At a device scale above 1 the box sits right under its line: the window
/// rects are in physical pixels while an absolute node position is in DIPs,
/// and the embed's origin (the tab bar, the sidebar) must not be scaled twice.
#[test]
fn phantom_boxes_sit_under_their_line_on_a_hidpi_window() {
    let mut f = fx("hello world\nsecond line\n");
    f.ws.shells[0].set_gfx(
        std::rc::Rc::new(std::cell::RefCell::new(hl_ui::MonoMeasure)),
        std::rc::Rc::new(std::cell::RefCell::new(FakeMetrics)),
    );
    f.ws.shells[0].resize((2000, 1400), 2.0);
    let v = f.view();
    let pid = f
        .ok(
            "view.add_phantom",
            json!({"view_id": v, "key": "k", "region": [0, 0],
                   "content": "<b>oops</b>", "layout": 1}),
        )
        .as_u64()
        .unwrap();
    f.ws.shells[0].invalidate();
    f.ws.shells[0].paint();
    let embed = f.ws.shells[0].editor_rect().unwrap();
    assert!(embed.y > 0.0, "the editor sits below the tab bar");
    let lh = {
        let (_, frame) = f.ws.shells[0].editor_frame().unwrap();
        crate::frame::line_height(&frame.font, frame.scale_factor)
    };
    let shown = f.ws.shells[0].phantom_shown();
    let (_, r) = shown
        .iter()
        .find(|(a, _)| *a == crate::phantoms::BoxAnchor::Phantom(pid))
        .unwrap();
    // The node position is in DIPs; in pixels the box starts one line below
    // the editor's top.
    let (x_px, y_px) = (r.x * 2.0, r.y * 2.0);
    assert!(
        (y_px - (embed.y + lh)).abs() < 1.0,
        "box y {y_px} vs line bottom {}",
        embed.y + lh
    );
    assert!(x_px >= embed.x && x_px < embed.x + 200.0, "box x {x_px}");
}

/// The wheel over a phantom reaches the view: a block phantom as tall as the
/// document (a Markdown preview is one) must still scroll.
#[test]
fn the_wheel_over_a_tall_block_phantom_scrolls_the_view() {
    for wrap in [true, false] {
        wheel_over_a_tall_phantom(wrap);
    }
}

fn wheel_over_a_tall_phantom(wrap: bool) {
    let mut f = fx("\n");
    f.ws.shells[0].set_gfx(
        std::rc::Rc::new(std::cell::RefCell::new(hl_ui::MonoMeasure)),
        std::rc::Rc::new(std::cell::RefCell::new(FakeMetrics)),
    );
    f.ws.shells[0].resize((1000, 700), 1.0);
    let v = f.view();
    let tall = "<p>line</p>".repeat(200);
    f.ok("view.set_read_only", json!({"view_id": v, "flag": true}));
    f.ok(
        "settings.set",
        json!({"target": {"view": v}, "key": "word_wrap", "value": wrap}),
    );
    f.ok(
        "view.add_phantom",
        json!({"view_id": v, "key": "k", "region": [0, 0], "content": tall, "layout": 2}),
    );
    f.ws.shells[0].invalidate();
    f.ws.shells[0].paint();
    // The wheel goes over the box itself.
    let (_, bx) = f.ws.shells[0].phantom_shown().remove(0);
    let (wx, wy) = (bx.x + bx.w / 2.0, bx.y + 100.0);
    let y = |f: &Fx| f.ws.shells[0].editor_frame().unwrap().1.scroll_px.1;
    assert_eq!(y(&f), 0.0, "starts at the top (wrap: {wrap})");
    f.ws.shells[0].scroll(wx, wy, 0.0, -120.0);
    f.ws.shells[0].invalidate();
    f.ws.shells[0].paint();
    assert!(
        (y(&f) - 120.0).abs() < 1.0,
        "scrolled to {} (wrap: {wrap})",
        y(&f)
    );
    // And on, deeper into the phantom than one line.
    f.ws.shells[0].scroll(wx, wy, 0.0, -1000.0);
    f.ws.shells[0].invalidate();
    f.ws.shells[0].paint();
    assert!(y(&f) > 1000.0, "scrolled to {} (wrap: {wrap})", y(&f));
}

#[test]
fn phantoms_and_annotations_via_api() {
    let mut f = fx("hello world\nsecond line\n");
    gfx(&mut f);
    let v = f.view();

    // A BELOW phantom at point 12 (line 1) with a link; a BLOCK phantom on
    // line 0.
    let pid = f
        .ok(
            "view.add_phantom",
            json!({
                "view_id": v, "key": "err", "region": [12, 12],
                "content": "<b>oops</b> <a href=\"subl:fix\">fix</a>",
                "layout": 1, "navigate_token": 42,
            }),
        )
        .as_u64()
        .unwrap();
    assert!(pid > 0);
    let pid2 = f
        .ok(
            "view.add_phantom",
            json!({
                "view_id": v, "key": "err", "region": [0, 5],
                "content": "<i>block</i>", "layout": 2,
            }),
        )
        .as_u64()
        .unwrap();
    assert_eq!(
        f.ok("view.query_phantom", json!({"view_id": v, "id": pid})),
        json!([12, 12])
    );
    assert_eq!(
        f.ok(
            "view.query_phantoms",
            json!({"view_id": v, "ids": [pid, pid2, 999]})
        ),
        json!([[12, 12], [0, 5], [-1, -1]])
    );

    // The frame reserves extra height below both lines, and the geometry
    // API accounts for it.
    f.ws.shells[0].invalidate();
    f.ws.shells[0].paint();
    let (lh, tops, extras) = {
        let (_, frame) = f.ws.shells[0].editor_frame().unwrap();
        let lh = crate::frame::line_height(&frame.font, frame.scale_factor);
        assert!(
            frame.lines[0].extra_height_px > 0.0,
            "BLOCK phantom reserves space"
        );
        assert!(
            frame.lines[1].extra_height_px > 0.0,
            "BELOW phantom reserves space"
        );
        let tops = frame.row_tops();
        assert!(tops[1] > lh, "line 1 is pushed down by line 0's phantom");
        assert!(tops[2] > 2.0 * lh);
        (lh, tops, frame.scale_factor)
    };
    let _ = tops;
    let t1 = f.ok("view.text_to_layout", json!({"view_id": v, "point": 12}));
    assert!(t1[1].as_f64().unwrap() > lh as f64 / extras as f64);
    let lay = f.ok("view.layout_extent", json!({"view_id": v}));
    assert!(lay[1].as_f64().unwrap() > 2.0 * (lh / extras) as f64);

    // The window draws both boxes.
    let shown = f.ws.shells[0].phantom_shown();
    assert_eq!(shown.len(), 2, "{shown:?}");
    let rect_of = |id: u64| {
        shown
            .iter()
            .find(|(a, _)| *a == crate::phantoms::BoxAnchor::Phantom(id))
            .map(|(_, r)| *r)
            .unwrap()
    };
    let r0 = rect_of(pid2);
    let r1 = rect_of(pid);
    assert!(r0.w > 0.0 && r0.h > 0.0 && r1.w > 0.0 && r1.h > 0.0);
    assert!(
        r1.y > r0.y,
        "the line-1 phantom is below the line-0 one: {r0:?} {r1:?}"
    );
    // The content is painted.
    let texts: Vec<String> = f.ws.shells[0]
        .paint()
        .cmds
        .iter()
        .filter_map(|c| match c {
            hl_ui::paint::DrawCmd::Text { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect();
    assert!(
        texts.iter().any(|s| s == "oops") && texts.iter().any(|s| s == "block"),
        "{texts:?}"
    );

    // A link click fires on_navigate(href) on the phantom's token.
    let (cx, cy) = f.ws.shells[0]
        .box_link_point(&crate::phantoms::BoxAnchor::Phantom(pid), "subl:fix")
        .expect("link point");
    f.ws.shells[0].pointer_down(cx, cy, hl_ui::MouseButton::Left, hl_keymap::Modifiers::NONE);
    f.ws.shells[0].pointer_up(cx, cy, hl_ui::MouseButton::Left, hl_keymap::Modifiers::NONE);
    assert_eq!(
        f.ws.shells[0].take_plugin_callbacks(),
        vec![(42, json!(["subl:fix"]))]
    );

    // An edit maps the phantom's region.
    f.ws.shells[0].run_command("insert", &json!({"characters": "xx"}));
    assert_eq!(f.text(), "xxhello world\nsecond line\n");
    assert_eq!(
        f.ok("view.query_phantom", json!({"view_id": v, "id": pid})),
        json!([14, 14])
    );
    assert_eq!(
        f.ok("view.query_phantom", json!({"view_id": v, "id": pid2})),
        json!([2, 7])
    );

    // Erase by id, then the whole key.
    assert_eq!(
        f.ok("view.erase_phantom_by_id", json!({"view_id": v, "id": pid})),
        json!(true)
    );
    assert_eq!(
        f.ok("view.query_phantom", json!({"view_id": v, "id": pid})),
        json!([-1, -1])
    );
    f.ok("view.erase_phantoms", json!({"view_id": v, "key": "err"}));
    assert_eq!(
        f.ok("view.query_phantom", json!({"view_id": v, "id": pid2})),
        json!([-1, -1])
    );
    f.ws.shells[0].invalidate();
    f.ws.shells[0].paint();
    assert!(f.ws.shells[0].phantom_shown().is_empty());
    let all_zero = f.ws.shells[0]
        .editor_frame()
        .unwrap()
        .1
        .lines
        .iter()
        .all(|l| l.extra_height_px == 0.0);
    assert!(all_zero);

    // Region annotations: drawn right-aligned at the region's last line,
    // with on_navigate on link clicks and on_close on erase.
    f.ok(
        "view.add_regions",
        json!({
            "view_id": v, "key": "ann", "regions": [[6, 11]], "scope": "region.redish",
            "annotations": ["<a href=\"subl:note\">note</a>"],
            "annotation_color": "#FF0000", "navigate_token": 77, "close_token": 78,
        }),
    );
    assert_eq!(
        f.ok("view.get_regions", json!({"view_id": v, "key": "ann"})),
        json!([[6, 11]])
    );
    f.ws.shells[0].invalidate();
    f.ws.shells[0].paint();
    let shown = f.ws.shells[0].phantom_shown();
    let ann = shown
        .iter()
        .find(|(a, _)| *a == crate::phantoms::BoxAnchor::Annotation("ann".into(), 0))
        .map(|(_, r)| *r)
        .expect("annotation box shown");
    assert!(ann.w > 0.0 && ann.h > 0.0);
    // Right-aligned: near the right edge of the 1000px window.
    assert!(ann.right() > 900.0, "{ann:?}");
    // Several lines (LSP's quick fixes) are as wide as the longest one.
    let links = "<a href=\"subl:note\">note note note note</a><br>".repeat(20);
    f.ok(
        "view.add_regions",
        json!({
            "view_id": v, "key": "fixes", "regions": [[6, 11]], "annotations": [links],
        }),
    );
    f.ws.shells[0].invalidate();
    f.ws.shells[0].paint();
    let fixes = f.ws.shells[0]
        .phantom_shown()
        .iter()
        .find(|(a, _)| *a == crate::phantoms::BoxAnchor::Annotation("fixes".into(), 0))
        .map(|(_, r)| *r)
        .expect("annotation box shown");
    assert!(fixes.x > 500.0, "{fixes:?}");
    f.ok("view.erase_regions", json!({"view_id": v, "key": "fixes"}));
    f.ws.shells[0].paint();
    let (cx, cy) = f.ws.shells[0]
        .box_link_point(
            &crate::phantoms::BoxAnchor::Annotation("ann".into(), 0),
            "subl:note",
        )
        .expect("annotation link point");
    f.ws.shells[0].pointer_down(cx, cy, hl_ui::MouseButton::Left, hl_keymap::Modifiers::NONE);
    f.ws.shells[0].pointer_up(cx, cy, hl_ui::MouseButton::Left, hl_keymap::Modifiers::NONE);
    assert_eq!(
        f.ws.shells[0].take_plugin_callbacks(),
        vec![(77, json!(["subl:note"]))]
    );
    // Replacing the set fires the old on_close; erasing fires it too.
    f.ok(
        "view.add_regions",
        json!({
            "view_id": v, "key": "ann", "regions": [[6, 11]],
            "annotations": ["plain"], "close_token": 79,
        }),
    );
    assert_eq!(
        f.ws.shells[0].take_plugin_callbacks(),
        vec![(78, json!([]))]
    );
    f.ok("view.erase_regions", json!({"view_id": v, "key": "ann"}));
    assert_eq!(
        f.ws.shells[0].take_plugin_callbacks(),
        vec![(79, json!([]))]
    );
}

/// The real Python host: a `PhantomSet` update cycle (add, keep by
/// region+content+layout, change, clear), `query_phantom` mapped through an
/// edit, and a phantom link click delivering `on_navigate(href)`.
#[test]
fn real_host_phantom_set_cycle() {
    if !python3_available() {
        eprintln!("python3 not found; skipping");
        return;
    }
    let mut f = fx_pkg(
        "abc\ndef\n",
        "Phant",
        &[(
            "phant.py",
            r#"
import sublime, sublime_plugin

STATE = {}

class PhantCommand(sublime_plugin.TextCommand):
    def run(self, edit):
        v = self.view
        ps = sublime.PhantomSet(v, "diag")
        p = sublime.Phantom(sublime.Region(0, 3),
                            "<b>err</b> <a href=\"subl:fix\">fix</a>",
                            sublime.LAYOUT_BELOW,
                            on_navigate=lambda href: sublime.set_clipboard("nav:" + href))
        ps.update([p])
        STATE["ps"] = ps
        STATE["p"] = p
        sublime.set_clipboard("first:%s:%s" % (p.id, v.query_phantom(p.id)))

class PhantSameCommand(sublime_plugin.TextCommand):
    def run(self, edit):
        v = self.view
        ps, p = STATE["ps"], STATE["p"]
        ps.update([sublime.Phantom(sublime.Region(0, 3),
                                  "<b>err</b> <a href=\"subl:fix\">fix</a>",
                                  sublime.LAYOUT_BELOW)])
        sublime.set_clipboard("same:%s" % (ps.phantoms[0].id == p.id))

class PhantQueryCommand(sublime_plugin.TextCommand):
    def run(self, edit):
        v = self.view
        p = STATE["p"]
        rs = v.query_phantoms([p.id, 999])
        sublime.set_clipboard("q:%s:%s" % (v.query_phantom(p.id), rs[1]))

class PhantChangeCommand(sublime_plugin.TextCommand):
    def run(self, edit):
        v = self.view
        ps, p = STATE["ps"], STATE["p"]
        p2 = sublime.Phantom(sublime.Region(0, 3), "<i>warn</i>", sublime.LAYOUT_BELOW)
        ps.update([p2])
        STATE["p"] = p2
        sublime.set_clipboard("changed:%s:%s" % (v.query_phantom(p.id), p2.id))

class PhantClearCommand(sublime_plugin.TextCommand):
    def run(self, edit):
        v = self.view
        ps, p = STATE["ps"], STATE["p"]
        ps.update([])
        sublime.set_clipboard("cleared:%s" % v.query_phantom(p.id))
"#,
        )],
    );
    gfx(&mut f);
    let dirs = f.ws.shells[0].session.dirs().clone();
    let host = std::rc::Rc::new(std::cell::RefCell::new(PluginHost::new(
        dirs,
        "python3".into(),
        std::sync::Arc::new(|| {}),
    )));
    host.borrow_mut().start(&mut f.ws);
    assert!(host.borrow_mut().is_running(), "host failed to start");
    f.ws.shells[0].session.set_plugin_host(host.clone());
    let key = f.key();
    let doc = f.ws.shells[0].session.active_id();
    let v = f.view();

    // update() adds the phantom; query_phantom reports its region.
    assert!(
        host.borrow_mut()
            .run_command(&mut f.ws, key, Some(doc), "phant", &Value::Null)
    );
    wait_clipboard(&mut host.borrow_mut(), &mut f, "first:1:(0, 3)");

    // The same phantom again keeps its id (no erase/add).
    assert!(
        host.borrow_mut()
            .run_command(&mut f.ws, key, Some(doc), "phant_same", &Value::Null)
    );
    wait_clipboard(&mut host.borrow_mut(), &mut f, "same:True");

    // An edit maps the phantom's region; a missing id queries (-1, -1).
    f.ws.shells[0].run_command("insert", &json!({"characters": "x"}));
    assert!(
        host.borrow_mut()
            .run_command(&mut f.ws, key, Some(doc), "phant_query", &Value::Null)
    );
    wait_clipboard(&mut host.borrow_mut(), &mut f, "q:(1, 4):(-1, -1)");

    // The window draws the phantom below line 0; clicking its link fires
    // on_navigate.
    f.ws.shells[0].invalidate();
    f.ws.shells[0].paint();
    let shown = f.ws.shells[0].phantom_shown();
    assert_eq!(shown.len(), 1, "{shown:?}");
    let (cx, cy) = f.ws.shells[0]
        .box_link_point(&crate::phantoms::BoxAnchor::Phantom(1), "subl:fix")
        .expect("phantom link point");
    f.ws.shells[0].pointer_down(cx, cy, hl_ui::MouseButton::Left, hl_keymap::Modifiers::NONE);
    f.ws.shells[0].pointer_up(cx, cy, hl_ui::MouseButton::Left, hl_keymap::Modifiers::NONE);
    wait_clipboard(&mut host.borrow_mut(), &mut f, "nav:subl:fix");

    // A changed phantom gets a new id; the old one is gone.
    assert!(
        host.borrow_mut()
            .run_command(&mut f.ws, key, Some(doc), "phant_change", &Value::Null)
    );
    wait_clipboard(&mut host.borrow_mut(), &mut f, "changed:(-1, -1):2");

    // Clearing the set erases everything.
    assert!(
        host.borrow_mut()
            .run_command(&mut f.ws, key, Some(doc), "phant_clear", &Value::Null)
    );
    wait_clipboard(&mut host.borrow_mut(), &mut f, "cleared:(-1, -1)");
    let _ = v;

    host.borrow_mut().shutdown();
    assert!(!host.borrow_mut().is_running());
}

/// The triggers in the completion popup, in order.
fn popup_triggers(f: &Fx) -> Vec<String> {
    f.ws.shells[0]
        .session
        .popup()
        .map(|p| p.items.iter().map(|c| c.item.trigger.clone()).collect())
        .unwrap_or_default()
}

/// Highlights the popup row with `trigger` and commits it.
fn commit_trigger(f: &mut Fx, trigger: &str) {
    let i = popup_triggers(f)
        .iter()
        .position(|t| t == trigger)
        .unwrap_or_else(|| panic!("{trigger} not in {:?}", popup_triggers(f)));
    let s = &mut f.ws.shells[0].session;
    let cur = s.popup().unwrap().selected as isize;
    s.popup_move(i as isize - cur);
    s.run_command("commit_completion", &json!({}));
}

/// The real Python host: `on_query_completions` answers (legacy pairs with
/// annotations, `CompletionItem` snippet / command completions, flags) are
/// merged into the popup; a `CompletionList` filled later arrives as
/// `completions.update`; `is_auto_complete_visible` reports the popup.
#[test]
fn real_host_query_completions() {
    if !python3_available() {
        eprintln!("python3 not found; skipping");
        return;
    }
    let mut f = fx_pkg(
        "zzword alpha\n",
        "Comp",
        &[(
            "comp.py",
            r#"
import sublime, sublime_plugin

class Comp(sublime_plugin.EventListener):
    seen = None

    def on_modified(self, view):
        self.seen = view.size()

    def on_query_completions(self, view, prefix, locations):
        if prefix == "zz":
            return ([
                ["zzfoo\tFoo", "zzfoo(${1:x})"],
                sublime.CompletionItem.command_completion(
                    "zzcmd", "insert", {"characters": "CMD"}),
                sublime.CompletionItem("zzkeep", completion="!",
                                       flags=sublime.COMPLETION_FLAG_KEEP_PREFIX),
                "zzsize%d" % view.size(),
                "zzsaw%s" % self.seen,
            ], sublime.INHIBIT_WORD_COMPLETIONS)
        if prefix == "qq":
            clist = sublime.CompletionList()
            sublime.set_timeout(lambda: clist.set_completions(
                [sublime.CompletionItem("qqlate", kind=sublime.KIND_FUNCTION)]), 50)
            return clist
        return None
"#,
        )],
    );
    let dirs = f.ws.shells[0].session.dirs().clone();
    let host = std::rc::Rc::new(std::cell::RefCell::new(PluginHost::new(
        dirs,
        "python3".into(),
        std::sync::Arc::new(|| {}),
    )));
    host.borrow_mut().start(&mut f.ws);
    assert!(host.borrow_mut().is_running(), "host failed to start");
    assert!(host.borrow().has_hook("on_query_completions"));
    f.ws.shells[0].session.set_plugin_host(host.clone());
    let s = &mut f.ws.shells[0].session;
    // a.txt is prose: let typing open the popup anywhere.
    s.run_command(
        "set_setting",
        &json!({"setting": "auto_complete_selector", "value": ""}),
    );
    s.run_command("move_to", &json!({"to": "eof"}));
    for c in ["z", "z"] {
        s.run_command("insert", &json!({"characters": c}));
    }
    host.borrow_mut().after_input(&mut f.ws);

    // The plugins heard of the typed letter before they were asked.
    let t = popup_triggers(&f);
    assert!(t.contains(&"zzsaw15".to_owned()), "{t:?}");
    // Plugin items only: INHIBIT_WORD_COMPLETIONS hides "zzword"; the
    // plugin read the view (size 15) while the editor waited.
    let t = popup_triggers(&f);
    assert!(t.contains(&"zzfoo".to_owned()), "{t:?}");
    assert!(t.contains(&"zzsize15".to_owned()), "{t:?}");
    assert!(!t.contains(&"zzword".to_owned()), "{t:?}");
    let foo = f.ws.shells[0]
        .session
        .popup()
        .unwrap()
        .items
        .iter()
        .find(|c| c.item.trigger == "zzfoo")
        .cloned()
        .unwrap();
    assert_eq!(foo.item.annotation, "Foo");
    assert_eq!(
        foo.item.insert,
        hl_snippets::Insert::Snippet("zzfoo(${1:x})".into())
    );

    // A snippet completion replaces the prefix and expands.
    commit_trigger(&mut f, "zzfoo");
    assert_eq!(f.text(), "zzword alpha\nzzfoo(x)");
    assert!(f.ws.shells[0].session.popup().is_none());

    // A command completion removes the prefix and runs the command.
    let s = &mut f.ws.shells[0].session;
    s.run_command("move_to", &json!({"to": "eof"}));
    s.run_command("insert", &json!({"characters": " "}));
    for c in ["z", "z"] {
        s.run_command("insert", &json!({"characters": c}));
    }
    host.borrow_mut().after_input(&mut f.ws);
    commit_trigger(&mut f, "zzcmd");
    assert_eq!(f.text(), "zzword alpha\nzzfoo(x) CMD");

    // KEEP_PREFIX leaves the typed prefix in place.
    let s = &mut f.ws.shells[0].session;
    s.run_command("insert", &json!({"characters": " "}));
    for c in ["z", "z"] {
        s.run_command("insert", &json!({"characters": c}));
    }
    host.borrow_mut().after_input(&mut f.ws);
    commit_trigger(&mut f, "zzkeep");
    assert_eq!(f.text(), "zzword alpha\nzzfoo(x) CMD zz!");

    // A CompletionList filled later is merged when it arrives.
    let s = &mut f.ws.shells[0].session;
    s.run_command("insert", &json!({"characters": " "}));
    for c in ["q", "q"] {
        s.run_command("insert", &json!({"characters": c}));
    }
    host.borrow_mut().after_input(&mut f.ws);
    assert!(!popup_triggers(&f).contains(&"qqlate".to_owned()));
    let mut h = host.borrow_mut();
    for _ in 0..200 {
        h.poll(&mut f.ws);
        h.after_input(&mut f.ws);
        if popup_triggers(&f).contains(&"qqlate".to_owned()) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let p = f.ws.shells[0]
        .session
        .popup()
        .expect("late completions shown");
    assert_eq!(p.items[0].item.trigger, "qqlate");
    assert_eq!(
        p.items[0].item.kind,
        Some(hl_snippets::Kind::named("function"))
    );
    let v = f.view();
    assert_eq!(
        api::serve(
            &mut f.ws,
            &mut h.api,
            "view.is_auto_complete_visible",
            json!({"view_id": v})
        ),
        Ok(json!(true))
    );
    drop(h);

    // Hiding the popup forgets the query: nothing late reopens it.
    let s = &mut f.ws.shells[0].session;
    s.run_command("hide_auto_complete", &json!({}));
    assert!(s.popup().is_none());
    assert!(!s.plugin_completions_arrived(0, Vec::new(), 0));
    host.borrow_mut().shutdown();
}

/// An INLINE phantom opens blank columns in its line: the text after it
/// shifts right, no height is reserved, the box sits over the gap, carets
/// and clicks map past it, and edits before it move it along.
#[test]
fn inline_phantoms_shift_the_text() {
    let mut f = fx("ab cd\nnext\n");
    gfx(&mut f);
    let v = f.view();
    let pid = f
        .ok(
            "view.add_phantom",
            json!({
                "view_id": v, "key": "hint", "region": [2, 2],
                "content": "<b>XYZ</b>", "layout": 0,
            }),
        )
        .as_u64()
        .unwrap();
    f.ws.shells[0].invalidate();
    f.ws.shells[0].paint();
    let gap = hl_view::GAP_CHAR;
    let (text, cells) = {
        let (_, frame) = f.ws.shells[0].editor_frame().unwrap();
        let l0 = &frame.lines[0];
        assert_eq!(l0.extra_height_px, 0.0, "inline phantoms take no height");
        let cells = l0.text.chars().filter(|&c| c == gap).count();
        (l0.text.clone(), cells)
    };
    assert!(cells >= 3, "gap wide enough for the content: {text:?}");
    assert_eq!(text, format!("ab{} cd", gap.to_string().repeat(cells)));
    // The box sits on line 0 at column 2.
    let shown = f.ws.shells[0].phantom_shown();
    let (_, r) = shown
        .iter()
        .find(|(a, _)| *a == crate::phantoms::BoxAnchor::Phantom(pid))
        .cloned()
        .expect("inline box shown");
    let embed = f.ws.shells[0].editor_rect().unwrap();
    assert_eq!(r.x - embed.x, 40.0 + 2.0 * 8.0);
    let lh = {
        let (_, frame) = f.ws.shells[0].editor_frame().unwrap();
        crate::frame::line_height(&frame.font, frame.scale_factor)
    };
    assert!(r.y - embed.y < lh, "on line 0: {r:?}");

    // A click after the gap lands after it. (A click on the gap itself hits
    // the phantom's box, which keeps it; the gap's columns all map to the
    // phantom's position.)
    let click = |f: &mut Fx, col: usize| {
        let x = embed.x + 40.0 + col as f32 * 8.0;
        let y = embed.y + lh / 2.0;
        let sh = &mut f.ws.shells[0];
        sh.pointer_down(x, y, hl_ui::MouseButton::Left, hl_keymap::Modifiers::NONE);
        sh.pointer_up(x, y, hl_ui::MouseButton::Left, hl_keymap::Modifiers::NONE);
        let r = sh.session.doc.view().selection().last().unwrap();
        r.b
    };
    assert_eq!(click(&mut f, 2 + cells + 2), 4);
    let dl = f.ws.shells[0].session.doc.view().display_line(0);
    assert!((2..=2 + cells).all(|c| dl.pos_of(c) == 2));
    // The caret at the phantom's position is drawn before the gap.
    f.ws.shells[0].run_command("move", &json!({"by": "characters", "forward": false}));
    f.ws.shells[0].run_command("move", &json!({"by": "characters", "forward": false}));
    assert_eq!(f.ws.shells[0].session.doc.caret_display(), (0, 2));

    // Typing at the phantom's position goes before it and moves it along.
    f.ws.shells[0].run_command("insert", &json!({"characters": "Q"}));
    assert_eq!(f.text(), "abQ cd\nnext\n");
    assert_eq!(
        f.ok("view.query_phantom", json!({"view_id": v, "id": pid})),
        json!([3, 3])
    );
    f.ws.shells[0].invalidate();
    f.ws.shells[0].paint();
    let (_, frame) = f.ws.shells[0].editor_frame().unwrap();
    assert!(
        frame.lines[0].text.starts_with("abQ\u{a0}"),
        "{:?}",
        frame.lines[0].text
    );

    // Content taller than a line makes its row taller; the box starts at
    // the row's top.
    let tall = f
        .ok(
            "view.add_phantom",
            json!({
                "view_id": v, "key": "tall", "region": [8, 8],
                "content": "<div>one</div><div>two</div><div>three</div>", "layout": 0,
            }),
        )
        .as_u64()
        .unwrap();
    f.ws.shells[0].invalidate();
    f.ws.shells[0].paint();
    let (extra1, top0) = {
        let (_, frame) = f.ws.shells[0].editor_frame().unwrap();
        (frame.lines[1].extra_height_px, frame.row_tops()[0])
    };
    assert!(extra1 > 0.0, "line 1 grows for the tall phantom");
    let (_, r) = f.ws.shells[0]
        .phantom_shown()
        .into_iter()
        .find(|(a, _)| *a == crate::phantoms::BoxAnchor::Phantom(tall))
        .expect("tall box shown");
    let embed = f.ws.shells[0].editor_rect().unwrap();
    assert!(
        (r.y - embed.y - (top0 + lh)).abs() < 1.0,
        "at line 1's top: {r:?}"
    );
    assert!(r.h > lh, "{r:?}");
    f.ok("view.erase_phantoms", json!({"view_id": v, "key": "tall"}));

    // Erasing it closes the gap.
    f.ok("view.erase_phantoms", json!({"view_id": v, "key": "hint"}));
    f.ws.shells[0].invalidate();
    f.ws.shells[0].paint();
    let (_, frame) = f.ws.shells[0].editor_frame().unwrap();
    assert_eq!(frame.lines[0].text, "abQ cd");
}

/// A `w` x `h` opaque red PNG as a `data:` URI.
fn red_png_uri(w: u32, h: u32) -> String {
    const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut bytes = Vec::new();
    let mut enc = png::Encoder::new(&mut bytes, w, h);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut wr = enc.write_header().unwrap();
    let px: Vec<u8> = [255u8, 0, 0, 255]
        .iter()
        .copied()
        .cycle()
        .take((w * h * 4) as usize)
        .collect();
    wr.write_image_data(&px).unwrap();
    wr.finish().unwrap();
    let mut b64 = String::new();
    for c in bytes.chunks(3) {
        let n = (u32::from(c[0]) << 16)
            | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
            | u32::from(*c.get(2).unwrap_or(&0));
        for i in 0..4 {
            if i <= c.len() {
                b64.push(T[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                b64.push('=');
            }
        }
    }
    format!("data:image/png;base64,{b64}")
}

fn drawn_texts(list: &hl_ui::DisplayList) -> Vec<String> {
    list.cmds
        .iter()
        .filter_map(|c| match c {
            hl_ui::DrawCmd::Text { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn html_sheets_are_tabs_but_not_views() {
    let mut f = fx("abc");
    let k = f.key();
    let v = f.view();
    let sid = f
        .ok(
            "window.new_html_sheet",
            json!({"window_id": k, "name": "Docs", "contents": "<p>hello</p>"}),
        )
        .as_u64()
        .unwrap();
    // A tab in the window model, selected, with its own name.
    assert_ne!(sid, v);
    assert_eq!(
        f.ok("window.sheets", json!({"window_id": k})),
        json!([v, sid])
    );
    assert_eq!(
        f.ok("window.html_sheets", json!({"window_id": k})),
        json!([sid])
    );
    assert_eq!(f.ok("sheet.kind", json!({"sheet_id": sid})), json!("html"));
    assert_eq!(f.ok("sheet.kind", json!({"sheet_id": v})), json!("text"));
    assert_eq!(f.ok("sheet.name", json!({"sheet_id": sid})), json!("Docs"));
    assert_eq!(f.ok("sheet.window", json!({"sheet_id": sid})), json!(k));
    assert_eq!(f.ok("sheet.group", json!({"sheet_id": sid})), json!(0));
    assert_eq!(
        f.ok("sheet.is_selected", json!({"sheet_id": sid})),
        json!(true)
    );
    assert_eq!(
        f.ok(
            "window.active_sheet_in_group",
            json!({"window_id": k, "group": 0})
        ),
        json!(sid)
    );
    // ...but not a view: not listed, no active view.
    assert_eq!(f.ok("window.views", json!({"window_id": k})), json!([v]));
    assert_eq!(
        f.ok("window.views_in_group", json!({"window_id": k, "group": 0})),
        json!([v])
    );
    assert_eq!(
        f.ok(
            "window.sheets_in_group",
            json!({"window_id": k, "group": 0})
        ),
        json!([v, sid])
    );
    assert_eq!(
        f.ok("window.active_view", json!({"window_id": k})),
        json!(0)
    );
    // The tab bar shows its title.
    let titles: Vec<String> = f.ws.shells[0]
        .session
        .sheet_infos()
        .into_iter()
        .map(|i| i.title)
        .collect();
    assert_eq!(titles, ["a.txt", "Docs"]);
    // Rename and re-content; contents of a text sheet are refused.
    f.ok("sheet.set_name", json!({"sheet_id": sid, "name": "Manual"}));
    f.ok(
        "sheet.set_contents",
        json!({"sheet_id": sid, "contents": "<p>again</p>"}),
    );
    let doc = f.ws.shells[0]
        .session
        .document(split_view_id(sid).1)
        .unwrap();
    assert_eq!(doc.html_contents(), Some(("<p>again</p>", 1)));
    assert_eq!(doc.name(), "Manual");
    assert!(
        f.call(
            "sheet.set_contents",
            json!({"sheet_id": v, "contents": "x"})
        )
        .is_err()
    );
    // Selecting sheets moves focus between tabs; closing removes the tab.
    f.ok(
        "window.select_sheets",
        json!({"window_id": k, "sheet_ids": [v]}),
    );
    assert_eq!(
        f.ok("window.active_view", json!({"window_id": k})),
        json!(v)
    );
    assert_eq!(f.ok("sheet.close", json!({"sheet_id": sid})), json!(true));
    assert_eq!(f.ok("window.sheets", json!({"window_id": k})), json!([v]));
    assert_eq!(f.ok("sheet.window", json!({"sheet_id": sid})), json!(0));
    assert_eq!(f.ok("sheet.kind", json!({"sheet_id": sid})), Value::Null);
}

#[test]
fn html_sheet_page_scrolls_and_links_run_commands() {
    let mut f = fx("abc");
    gfx(&mut f);
    let k = f.key();
    let lines: String = (0..60).map(|i| format!("<p>line{i}</p>")).collect();
    let html = format!(
        "<p>top <a href=\"subl:new_file\">newf</a> <img src=\"{}\"></p>{lines}",
        red_png_uri(24, 12)
    );
    let sid = f
        .ok(
            "window.new_html_sheet",
            json!({"window_id": k, "name": "Page", "contents": html}),
        )
        .as_u64()
        .unwrap();
    let list = f.ws.shells[0].paint();
    let texts = drawn_texts(&list);
    assert!(texts.contains(&"top".to_string()), "{texts:?}");
    assert!(texts.contains(&"newf".to_string()));
    assert!(
        list.cmds.iter().any(|c| matches!(c,
            hl_ui::DrawCmd::Image { rect, image, .. }
                if image.width == 24 && rect.w == 24.0 && rect.h == 12.0)),
        "the <img> is drawn as an image command"
    );

    // Scrolling moves the page up.
    let first_y = |list: &hl_ui::DisplayList| {
        list.cmds.iter().find_map(|c| match c {
            hl_ui::DrawCmd::Text { text, origin, .. } if text == "top" => Some(origin.y),
            _ => None,
        })
    };
    let y0 = first_y(&list).unwrap();
    let editor = f.ws.shells[0].editor_rect().unwrap();
    f.ws.shells[0].scroll(editor.x + 50.0, editor.y + 50.0, 0.0, -40.0);
    let y1 = first_y(&f.ws.shells[0].paint()).unwrap();
    assert!((y0 - y1 - 40.0).abs() < 0.5, "{y0} {y1}");
    f.ws.shells[0].scroll(editor.x + 50.0, editor.y + 50.0, 0.0, 400.0);
    let list = f.ws.shells[0].paint();
    assert_eq!(first_y(&list), Some(y0), "clamped at the top");

    // Clicking the link runs the command: `new_file` adds a tab.
    let (lx, ly) = list
        .cmds
        .iter()
        .find_map(|c| match c {
            hl_ui::DrawCmd::Text { text, origin, .. } if text == "newf" => {
                Some((origin.x + 2.0, origin.y + 2.0))
            }
            _ => None,
        })
        .unwrap();
    let before = f.ws.shells[0].session.doc_ids().len();
    f.ws.shells[0].pointer_down(lx, ly, hl_ui::MouseButton::Left, hl_keymap::Modifiers::NONE);
    f.ws.shells[0].pointer_up(lx, ly, hl_ui::MouseButton::Left, hl_keymap::Modifiers::NONE);
    assert_eq!(f.ws.shells[0].session.doc_ids().len(), before + 1);

    // Back on the HTML sheet, new contents replace the page.
    f.ok(
        "window.select_sheets",
        json!({"window_id": k, "sheet_ids": [sid]}),
    );
    f.ok(
        "sheet.set_contents",
        json!({"sheet_id": sid, "contents": "<p>second</p>"}),
    );
    let texts = drawn_texts(&f.ws.shells[0].paint());
    assert!(texts.contains(&"second".to_string()), "{texts:?}");
    assert!(!texts.contains(&"top".to_string()));
    // A text tab hides the page again.
    let text_view = f.view_of_first_text_tab();
    f.ok(
        "window.select_sheets",
        json!({"window_id": k, "sheet_ids": [text_view]}),
    );
    let texts = drawn_texts(&f.ws.shells[0].paint());
    assert!(!texts.contains(&"second".to_string()), "{texts:?}");
}

/// Where the text `word` is drawn in `list`.
fn text_origin(list: &hl_ui::DisplayList, word: &str) -> Option<hl_ui::Point> {
    list.cmds.iter().find_map(|c| match c {
        hl_ui::DrawCmd::Text { text, origin, .. } if text == word => Some(*origin),
        _ => None,
    })
}

#[test]
fn html_sheet_keyboard_scrolls_and_text_selects_and_copies() {
    use hl_keymap::Modifiers;
    use hl_ui::MouseButton;
    let mut f = fx("abc");
    gfx(&mut f);
    let k = f.key();
    let lines: String = (0..80).map(|i| format!("<p>line{i} word{i}</p>")).collect();
    let html = format!("<p>alpha beta_gamma delta</p>{lines}");
    f.ok(
        "window.new_html_sheet",
        json!({"window_id": k, "name": "Page", "contents": html}),
    );
    let y = |f: &mut Fx| text_origin(&f.ws.shells[0].paint(), "alpha").unwrap().y;
    let y0 = y(&mut f);
    // Arrows, Page Down, space, Home and End scroll the page.
    press(&mut f, "down");
    let y1 = y(&mut f);
    assert!(
        (y0 - y1 - crate::html_sheet::LINE_STEP).abs() < 0.5,
        "{y0} {y1}"
    );
    press(&mut f, "up");
    press(&mut f, "up");
    assert_eq!(y(&mut f), y0, "clamped at the top");
    press(&mut f, "pagedown");
    let y2 = y(&mut f);
    assert!(y0 - y2 > 200.0, "a page: {y0} {y2}");
    press(&mut f, "shift+space");
    assert_eq!(y(&mut f), y0);
    press(&mut f, "space");
    assert_eq!(y(&mut f), y2);
    press(&mut f, "end");
    let editor = f.ws.shells[0].editor_rect().unwrap();
    let list = f.ws.shells[0].paint();
    let last = text_origin(&list, "word79").unwrap();
    assert!(
        last.y < editor.bottom() && last.y > editor.y,
        "{last:?} {editor:?}"
    );
    press(&mut f, "home");
    assert_eq!(y(&mut f), y0);
    // The keys did not reach the sheet's (empty) buffer.
    assert_eq!(f.ws.shells[0].session.doc.view().buffer().len(), 0);

    // Drag-select from "alpha" to the middle of "delta", then copy.
    let list = f.ws.shells[0].paint();
    let a = text_origin(&list, "alpha").unwrap();
    let b = text_origin(&list, "beta_gamma").unwrap();
    let d = text_origin(&list, "delta").unwrap();
    let cw = (b.x - a.x) / 6.0; // "alpha " is six chars
    let sh = &mut f.ws.shells[0];
    sh.pointer_down(a.x + 1.0, a.y + 3.0, MouseButton::Left, Modifiers::NONE);
    sh.pointer_moved(d.x + 2.0 * cw + 1.0, d.y + 3.0);
    sh.pointer_up(
        d.x + 2.0 * cw + 1.0,
        d.y + 3.0,
        MouseButton::Left,
        Modifiers::NONE,
    );
    let list = sh.paint();
    // The selection is highlighted over the words.
    let sel = sh.session.doc.colors().selection;
    if let Some(sel) = sel {
        assert!(list.cmds.iter().any(|c| matches!(c,
            hl_ui::DrawCmd::Rect { color, rect, .. } if *color == sel && rect.x <= a.x + 1.0)));
    }
    press(&mut f, "primary+c");
    assert_eq!(
        f.ws.shells[0].session.clipboard_get(),
        "alpha beta_gamma de"
    );
    // A double click selects the word under the pointer.
    let sh = &mut f.ws.shells[0];
    for _ in 0..2 {
        sh.pointer_down(
            b.x + 2.0 * cw,
            b.y + 3.0,
            MouseButton::Left,
            Modifiers::NONE,
        );
        sh.pointer_up(
            b.x + 2.0 * cw,
            b.y + 3.0,
            MouseButton::Left,
            Modifiers::NONE,
        );
    }
    press(&mut f, "primary+c");
    assert_eq!(f.ws.shells[0].session.clipboard_get(), "beta_gamma");
    // Select All takes the whole page.
    press(&mut f, "primary+a");
    press(&mut f, "primary+c");
    let all = f.ws.shells[0].session.clipboard_get();
    assert!(
        all.starts_with("alpha beta_gamma delta\nline0 word0\n"),
        "{all}"
    );
    assert!(all.ends_with("line79 word79"), "{all}");
}

#[test]
fn multi_selected_sheets_and_promote_sheet() {
    let mut f = fx("abc");
    let k = f.key();
    let v = f.view();
    let sid = f
        .ok(
            "window.new_html_sheet",
            json!({"window_id": k, "name": "Docs", "contents": "<p>x</p>"}),
        )
        .as_u64()
        .unwrap();
    let selected = |f: &mut Fx| {
        f.ok(
            "window.selected_sheets_in_group",
            json!({"window_id": k, "group": 0}),
        )
    };
    assert_eq!(selected(&mut f), json!([sid]));
    f.ok(
        "window.select_sheets",
        json!({"window_id": k, "sheet_ids": [sid, v]}),
    );
    assert_eq!(selected(&mut f), json!([v, sid]), "tab order");
    assert_eq!(
        f.ok("window.active_view", json!({"window_id": k})),
        json!(v)
    );
    for id in [v, sid] {
        assert_eq!(
            f.ok("sheet.is_selected", json!({"sheet_id": id})),
            json!(true)
        );
    }
    assert_eq!(
        f.ok(
            "window.selected_sheets_in_group",
            json!({"window_id": k, "group": 5})
        ),
        json!([])
    );
    // Focusing one sheet the plain way ends the multi-selection.
    f.ok("window.focus_view", json!({"window_id": k, "view_id": sid}));
    assert_eq!(selected(&mut f), json!([sid]));
    assert_eq!(
        f.ok("sheet.is_selected", json!({"sheet_id": v})),
        json!(false)
    );

    // A transient (preview) sheet is promoted to a permanent one.
    let p = f.root.join("b.txt");
    std::fs::write(&p, "b").unwrap();
    let b = f
        .ok(
            "window.open_file",
            json!({"window_id": k, "path": p.to_string_lossy(), "flags": 2}),
        )
        .as_u64()
        .unwrap();
    assert_eq!(
        f.ok("sheet.is_transient", json!({"sheet_id": b})),
        json!(true)
    );
    f.ok(
        "window.promote_sheet",
        json!({"window_id": k, "sheet_id": b}),
    );
    assert_eq!(
        f.ok("sheet.is_transient", json!({"sheet_id": b})),
        json!(false)
    );
}

#[test]
fn open_file_on_an_image_makes_an_image_sheet() {
    let mut f = fx("abc");
    gfx(&mut f);
    let k = f.key();
    let v = f.view();
    let p = f.root.join("pic.png");
    let mut bytes = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut bytes, 4000, 10);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut w = enc.write_header().unwrap();
        w.write_image_data(&vec![255; 4000 * 10 * 4]).unwrap();
    }
    std::fs::write(&p, &bytes).unwrap();
    let sid = f
        .ok(
            "window.open_file",
            json!({"window_id": k, "path": p.to_string_lossy()}),
        )
        .as_u64()
        .unwrap();
    assert_eq!(f.ok("sheet.kind", json!({"sheet_id": sid})), json!("image"));
    assert_eq!(
        f.ok("window.image_sheets", json!({"window_id": k})),
        json!([sid])
    );
    assert_eq!(
        f.ok("window.html_sheets", json!({"window_id": k})),
        json!([])
    );
    assert_eq!(
        f.ok("sheet.name", json!({"sheet_id": sid})),
        json!("pic.png")
    );
    // Not a view.
    assert_eq!(f.ok("window.views", json!({"window_id": k})), json!([v]));
    assert_eq!(
        f.ok("window.active_view", json!({"window_id": k})),
        json!(0)
    );
    assert_eq!(
        f.ok(
            "window.find_open_file",
            json!({"window_id": k, "path": p.to_string_lossy()})
        ),
        json!(sid)
    );
    // Drawn scaled down to the view's width (it is 4000 px wide).
    let list = f.ws.shells[0].paint();
    let editor = f.ws.shells[0].editor_rect().unwrap();
    let img = list
        .cmds
        .iter()
        .find_map(|c| match c {
            hl_ui::DrawCmd::Image { rect, image, .. } if image.width == 4000 => Some(*rect),
            _ => None,
        })
        .expect("drawn");
    assert!(
        img.w < editor.w && img.w > editor.w * 0.9,
        "{img:?} {editor:?}"
    );
    assert!((img.h / img.w - 10.0 / 4000.0).abs() < 1e-3, "aspect kept");
}

impl Fx {
    /// The view id of the first tab that is a text document.
    fn view_of_first_text_tab(&self) -> u64 {
        let s = &self.ws.shells[0].session;
        let d = s
            .doc_ids()
            .into_iter()
            .find(|&d| !s.is_html_sheet(d))
            .unwrap();
        view_id(s.key(), d)
    }
}

/// The real Python host: a plugin opens an `HtmlSheet` and changes its
/// contents, renames it, lists sheets and closes it.
#[test]
fn real_host_html_sheet() {
    let has_python = std::process::Command::new("python3")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success());
    if !has_python {
        eprintln!("python3 not found; skipping");
        return;
    }
    let mut f = fx("abc");
    let dirs = f.ws.shells[0].session.dirs().clone();
    let pkg = dirs.packages().join("Sheets");
    std::fs::create_dir_all(&pkg).unwrap();
    std::fs::write(
        pkg.join("sheets.py"),
        r#"
import sublime, sublime_plugin

class OpenSheetCommand(sublime_plugin.WindowCommand):
    def run(self):
        sh = self.window.new_html_sheet("Report", "<p>first</p>")
        sh.set_contents("<p>second</p>")
        sh.set_name("Report 2")
        kinds = ",".join(type(s).__name__ for s in self.window.sheets())
        sublime.set_clipboard("%s:%s:%s:%s:%d" % (
            type(sh).__name__, sh.name(), kinds,
            self.window.active_sheet() == sh, len(self.window.views())))

class CloseSheetCommand(sublime_plugin.WindowCommand):
    def run(self):
        for s in self.window.sheets():
            if isinstance(s, sublime.HtmlSheet):
                s.close()
        sublime.set_clipboard("closed:%d" % len(self.window.sheets()))
"#,
    )
    .unwrap();
    gfx(&mut f);
    let mut host = PluginHost::new(dirs, "python3".into(), std::sync::Arc::new(|| {}));
    host.start(&mut f.ws);
    assert!(host.is_running(), "host failed to start");
    let key = f.key();
    assert!(host.run_command(&mut f.ws, key, None, "open_sheet", &Value::Null));
    wait_clipboard(
        &mut host,
        &mut f,
        "HtmlSheet:Report 2:TextSheet,HtmlSheet:True:1",
    );
    let texts = drawn_texts(&f.ws.shells[0].paint());
    assert!(texts.contains(&"second".to_string()), "{texts:?}");
    let titles: Vec<String> = f.ws.shells[0]
        .session
        .sheet_infos()
        .into_iter()
        .map(|i| i.title)
        .collect();
    assert_eq!(titles, ["a.txt", "Report 2"]);
    assert!(host.run_command(&mut f.ws, key, None, "close_sheet", &Value::Null));
    wait_clipboard(&mut host, &mut f, "closed:1");
    assert_eq!(f.ws.shells[0].session.sheet_infos().len(), 1);
}

#[test]
fn restricted_context_answers_window_reads() {
    let f = fx("text\n");
    let (k, v) = (f.key(), f.view());
    let doc = &f.ws.shells[0].session.doc;
    let call = |m: &str, p: Value| api::serve_doc(doc, v, m, p);
    assert_eq!(call("view.window", json!({"view_id": v})), Ok(json!(k)));
    assert_eq!(call("app.active_window", json!({})), Ok(json!(k)));
    assert_eq!(call("app.windows", json!({})), Ok(json!([k])));
    assert_eq!(
        call("window.active_view", json!({"window_id": k})),
        Ok(json!(v))
    );
    assert!(call("window.active_view", json!({"window_id": k + 1})).is_err());
    assert!(call("window.run_command", json!({"window_id": k, "name": "x"})).is_err());
}

/// `Window.active_sheet()` and `Sheet.view()` work from `is_enabled`
/// (MarkdownGlance's zoom command asks for the active sheet there).
#[test]
fn session_query_context_reads_the_active_sheet() {
    let mut f = fx("text\n");
    let (k, v) = (f.key(), f.view());
    let call = |f: &mut Fx, m: &str, p: Value| {
        api::serve_session(&mut f.ws.shells[0].session, &mut f.st, v, m, p)
    };
    assert_eq!(
        call(
            &mut f,
            "window.active_sheet_in_group",
            json!({"window_id": k, "group": 0})
        ),
        Ok(json!(v))
    );
    assert_eq!(
        call(
            &mut f,
            "window.sheets_in_group",
            json!({"window_id": k, "group": 0})
        ),
        Ok(json!([v]))
    );
    assert_eq!(
        call(&mut f, "window.html_sheets", json!({"window_id": k})),
        Ok(json!([]))
    );
    assert_eq!(
        call(&mut f, "view.is_valid", json!({"view_id": v})),
        Ok(json!(true))
    );
    assert_eq!(
        call(&mut f, "view.is_valid", json!({"view_id": v + 999})),
        Ok(json!(false))
    );
    assert_eq!(
        call(&mut f, "sheet.kind", json!({"sheet_id": v})),
        Ok(json!("text"))
    );
    assert_eq!(
        call(&mut f, "sheet.group", json!({"sheet_id": v})),
        Ok(json!(0))
    );
    // Other windows and writes stay out of reach.
    assert!(
        call(
            &mut f,
            "window.active_sheet_in_group",
            json!({"window_id": k + 1, "group": 0})
        )
        .is_err()
    );
    assert!(call(&mut f, "sheet.close", json!({"sheet_id": v})).is_err());
}

#[test]
fn session_query_context_reads_window_and_settings_files() {
    let mut f = fx("text\n");
    let (k, v) = (f.key(), f.view());
    let call = |f: &mut Fx, m: &str, p: Value| {
        api::serve_session(&mut f.ws.shells[0].session, &mut f.st, v, m, p)
    };
    let folders = json!(f.ws.shells[0].session.window().folders);
    assert_eq!(
        call(&mut f, "window.folders", json!({"window_id": k})),
        Ok(folders)
    );
    assert_eq!(
        call(&mut f, "window.views", json!({"window_id": k})),
        Ok(json!([v]))
    );
    assert_eq!(
        call(&mut f, "window.num_groups", json!({"window_id": k})),
        Ok(json!(1))
    );
    assert_eq!(
        call(
            &mut f,
            "settings.has",
            json!({"target": {"file": "Preferences.sublime-settings"}, "key": "tab_size"})
        ),
        Ok(json!(true))
    );
    // Falls back to the document reads, and other windows stay unreachable.
    assert_eq!(
        call(&mut f, "view.window", json!({"view_id": v})),
        Ok(json!(k))
    );
    assert!(call(&mut f, "window.folders", json!({"window_id": k + 1})).is_err());
    // Writes work, like LSP's inlay-hint command does from is_enabled:
    // named settings, the window's own settings and output panels.
    let prefs = json!({"target": {"file": "Preferences.sublime-settings"}});
    assert_eq!(
        call(&mut f, "settings.set", {
            let mut o = prefs.clone();
            o["key"] = json!("hl_query");
            o["value"] = json!(1);
            o
        }),
        Ok(Value::Null)
    );
    assert_eq!(
        call(&mut f, "settings.get", {
            let mut o = prefs.clone();
            o["key"] = json!("hl_query");
            o
        }),
        Ok(json!(1))
    );
    assert_eq!(
        call(
            &mut f,
            "settings.set",
            json!({"target": {"window": k}, "key": "hl_win", "value": true})
        ),
        Ok(Value::Null)
    );
    assert_eq!(
        call(
            &mut f,
            "settings.get",
            json!({"target": {"window": k}, "key": "hl_win"})
        ),
        Ok(json!(true))
    );
    let panel = call(
        &mut f,
        "window.create_output_panel",
        json!({"window_id": k, "name": "LSP: Query Test"}),
    )
    .unwrap();
    assert_ne!(panel, json!(0));
    assert_eq!(
        call(
            &mut f,
            "window.find_output_panel",
            json!({"window_id": k, "name": "LSP: Query Test"})
        ),
        Ok(panel)
    );
}

#[test]
fn assign_syntax_by_package_path_when_name_differs() {
    let t = tempfile::tempdir().unwrap();
    let syn_dir = t.path().join("data/Packages/Pkg/Syntaxes");
    std::fs::create_dir_all(&syn_dir).unwrap();
    std::fs::write(
        syn_dir.join("ServerLog.sublime-syntax"),
        "%YAML 1.2\n---\nname: Pkg Server Output\nhidden: true\nscope: output.pkg.log\ncontexts:\n  main:\n    - match: x\n      scope: keyword.x\n",
    )
    .unwrap();
    let session = Session::with_args(DataDirs::at(t.path().join("data")), &[], &[], false).unwrap();
    let mut ws = Ws {
        shells: vec![Shell::new(session)],
    };
    let mut st = ApiState::default();
    let k = ws.shells[0].session.key();
    let v = view_id(k, ws.shells[0].session.active_id());
    api::serve(
        &mut ws,
        &mut st,
        "view.assign_syntax",
        json!({"view_id": v, "syntax": "Packages/Pkg/Syntaxes/ServerLog.sublime-syntax"}),
    )
    .unwrap();
    let syn = api::serve(&mut ws, &mut st, "view.syntax", json!({"view_id": v})).unwrap();
    assert_eq!(syn["scope"], json!("output.pkg.log"));
}

#[test]
fn window_settings_round_trip_and_are_readable_in_queries() {
    let mut f = fx("text\n");
    let (k, v) = (f.key(), f.view());
    let t = json!({"window": k});
    assert_eq!(
        f.ok("settings.has", json!({"target": t, "key": "lsp_x"})),
        json!(false)
    );
    f.ok(
        "settings.set",
        json!({"target": t, "key": "lsp_x", "value": 3}),
    );
    assert_eq!(
        f.ok("settings.get", json!({"target": t, "key": "lsp_x"})),
        json!(3)
    );
    assert_eq!(
        api::serve_session(
            &mut f.ws.shells[0].session,
            &mut f.st,
            v,
            "settings.get",
            json!({"target": t, "key": "lsp_x"})
        ),
        Ok(json!(3))
    );
    f.ok("settings.erase", json!({"target": t, "key": "lsp_x"}));
    assert_eq!(f.ok("settings.to_dict", json!({"target": t})), json!({}));
}

#[test]
fn ui_info_has_the_documented_keys() {
    let mut f = fx("text\n");
    let r = f.call("app.ui_info", json!({})).unwrap();
    assert_eq!(
        r["system"],
        json!(std::env::consts::OS.replace("macos", "osx"))
    );
    assert!(r.get("theme").is_some());
    assert!(r.get("color_scheme").is_some());
}

#[test]
fn set_project_data_updates_the_project_file_and_folders() {
    let f = fx("text\n");
    let project = f.root.join("t.sublime-project");
    std::fs::write(
        &project,
        r#"{"folders": [{"path": "."}], "settings": {"tab_size": 2}}"#,
    )
    .unwrap();
    let mut f = f;
    f.ws.shells[0].session.open_project(&project).unwrap();
    assert_eq!(f.ws.shells[0].session.window().folders.len(), 1);
    f.ok(
        "window.set_project_data",
        json!({"window_id": f.key(), "data": {"folders": [{"path": "."}], "settings": {"tab_size": 4}, "build_systems": [{"name": "B", "cmd": ["b"]}]}}),
    );
    let ses = &f.ws.shells[0].session;
    let pr = ses.project().unwrap();
    assert_eq!(pr.raw["settings"]["tab_size"], json!(4));
    assert_eq!(pr.raw["build_systems"][0]["name"], json!("B"));
    // The file was written.
    let on_disk = std::fs::read_to_string(&project).unwrap();
    assert!(on_disk.contains("\"tab_size\": 4"), "{on_disk}");
}

#[test]
fn set_project_data_without_a_project_file_is_kept_in_memory() {
    let mut f = fx("text\n");
    let k = f.key();
    assert_eq!(
        f.ok("window.project_data", json!({"window_id": k})),
        json!(null)
    );
    f.ok(
        "window.set_project_data",
        json!({"window_id": k, "data": {"settings": {"lsp_x": 1}}}),
    );
    assert_eq!(
        f.ok("window.project_data", json!({"window_id": k})),
        json!({"settings": {"lsp_x": 1}})
    );
}

#[test]
fn packages_changed_loads_new_package_syntaxes() {
    let mut f = fx("text\n");
    let pkg = f._t.path().join("data/Packages/NewPkg");
    std::fs::create_dir_all(&pkg).unwrap();
    std::fs::write(
        pkg.join("ServerLog.sublime-syntax"),
        "%YAML 1.2\n---\nname: NewPkg Server Output\nhidden: true\nscope: output.newpkg.log\ncontexts:\n  main:\n    - match: x\n      scope: keyword.x\n",
    )
    .unwrap();
    f.ok("app.packages_changed", json!({}));
    let found = f.ok(
        "app.find_syntax_by_name",
        json!({"name": "NewPkg Server Output"}),
    );
    assert_eq!(found[0]["scope"], json!("output.newpkg.log"));
    let v = f.view();
    f.ok(
        "view.assign_syntax",
        json!({"view_id": v, "syntax": "Packages/NewPkg/ServerLog.sublime-syntax"}),
    );
    assert_eq!(
        f.ok("view.syntax", json!({"view_id": v}))["scope"],
        json!("output.newpkg.log")
    );
}

#[test]
fn packages_changed_rescans_resources() {
    let mut f = fx("text\n");
    let pkg = f._t.path().join("data/Packages/NewPkg");
    std::fs::create_dir_all(&pkg).unwrap();
    std::fs::write(pkg.join("popups.css"), "body {}").unwrap();
    assert!(
        f.call(
            "app.load_resource",
            json!({"name": "Packages/NewPkg/popups.css"})
        )
        .is_err()
    );
    f.ok("app.packages_changed", json!({}));
    assert_eq!(
        f.ok(
            "app.load_resource",
            json!({"name": "Packages/NewPkg/popups.css"})
        ),
        json!("body {}")
    );
}

/// Resting the mouse on a call shows the `show_definitions` popup (the
/// window's hover timer, no plugin involved).
#[test]
fn hovering_a_call_shows_the_definitions_popup() {
    let mut f = fx_as("main.rs", "fn main() {\n    helper();\n}\n");
    std::fs::write(f.root.join("lib.rs"), "fn helper() {}\n").unwrap();
    gfx(&mut f);
    f.ws.shells[0].session.sync_settings();
    // The session indexed the folder when it was created, in the background:
    // that scan may have run before `lib.rs` was written, and the folder
    // watcher only reports it after its debounce. Index again, so the wait
    // below covers `lib.rs` however the scan and the write interleaved.
    f.ws.shells[0]
        .session
        .run_command("rebuild_index", &json!({}));
    let idle = f.ws.shells[0]
        .session
        .symbol_index()
        .unwrap()
        .wait_idle(std::time::Duration::from_secs(120));
    assert!(idle);
    f.ws.shells[0].invalidate();
    f.ws.shells[0].paint();
    // Over the `e` of `helper` (row 1, col 5), in the fake metrics' grid:
    // 40 px gutter, 8 px per column.
    let embed = f.ws.shells[0].editor_rect().unwrap();
    let lh = {
        let (_, frame) = f.ws.shells[0].editor_frame().unwrap();
        crate::frame::line_height(&frame.font, frame.scale_factor)
    };
    f.ws.shells[0].pointer_moved(embed.x + 40.0 + 5.0 * 8.0 + 3.0, embed.y + lh * 1.5);
    let tick =
        f.ws.shells[0].tick(std::time::Instant::now() + std::time::Duration::from_millis(400));
    assert!(tick.redraw, "the popup asks for a redraw");
    let popup = f.ws.shells[0]
        .session
        .doc
        .plugin_popup()
        .expect("definitions popup");
    assert!(popup.content.contains(">lib.rs:1<"), "{}", popup.content);
    // Past the end of the line is the margin: no popup there.
    f.ws.shells[0].session.doc.hide_plugin_popup();
    f.ws.shells[0].pointer_moved(embed.x + 40.0 + 30.0 * 8.0, embed.y + lh * 1.5);
    f.ws.shells[0].tick(std::time::Instant::now() + std::time::Duration::from_millis(800));
    assert!(!f.ws.shells[0].session.doc.plugin_popup_visible());
}

/// "Install Python" switches the running hosts to other interpreters: the old
/// one is stopped, plugins load again on the new one and their commands run.
/// `HL_TEST_PYTHON` names the interpreter to switch to (the test suite uses
/// `python3` itself otherwise).
#[test]
fn reconfigure_runs_plugins_on_the_new_interpreter() {
    let to = std::env::var("HL_TEST_PYTHON").unwrap_or_else(|_| "python3".into());
    let works = |p: &str| {
        std::process::Command::new(p)
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
    };
    if !works("python3") || !works(&to) {
        eprintln!("python3 or {to} not found; skipping");
        return;
    }
    let mut f = fx("abc");
    let dirs = f.ws.shells[0].session.dirs().clone();
    let pkg = dirs.packages().join("Versions");
    std::fs::create_dir_all(&pkg).unwrap();
    std::fs::write(
        pkg.join("versions.py"),
        r#"
import sys
import sublime, sublime_plugin

class PyVersionCommand(sublime_plugin.TextCommand):
    def run(self, edit):
        self.view.insert(edit, 0, "py%d.%d " % sys.version_info[:2])
"#,
    )
    .unwrap();
    let mut host = PluginHost::new(dirs, "python3".into(), std::sync::Arc::new(|| {}));
    host.start(&mut f.ws);
    assert!(host.is_running(), "host failed to start");
    let key = f.key();
    let doc = f.ws.shells[0].session.active_id();
    assert!(host.run_command(&mut f.ws, key, Some(doc), "py_version", &Value::Null));
    let first = f.text();
    assert!(
        first.ends_with("abc") && first.starts_with("py3."),
        "{first}"
    );

    assert!(host.reconfigure(&mut f.ws, to.clone(), None));
    assert!(host.is_running());
    assert_eq!(host.commands().kind_of("py_version"), Some("text"));
    assert!(host.run_command(&mut f.ws, key, Some(doc), "py_version", &Value::Null));
    assert!(f.text().starts_with("py3."), "{}", f.text());
    let out = std::process::Command::new(&to)
        .arg("--version")
        .output()
        .unwrap();
    let ver = String::from_utf8_lossy(&out.stdout).replace("Python ", "");
    let mut parts = ver.trim().split('.');
    let want = format!("py{}.{} ", parts.next().unwrap(), parts.next().unwrap());
    assert!(f.text().starts_with(&want), "{} vs {want}", f.text());

    // A host that cannot start reports it instead of pretending.
    assert!(!host.reconfigure(&mut f.ws, "/no/such/python".into(), None));
    assert!(!host.is_running());
    host.shutdown();
}

/// One host per Python: packages run on the host their `.python-version`
/// asks for; commands, events and panel callbacks reach the right one.
#[test]
fn two_hosts_run_packages_by_the_python_they_ask_for() {
    if !python3_available() {
        eprintln!("python3 not found; skipping");
        return;
    }
    // `HL_TEST_PYTHON_LEGACY` / `HL_TEST_PYTHON` pick the two interpreters
    // (say a 3.8 and a 3.15); the system's `python3` runs both otherwise.
    let legacy = std::env::var("HL_TEST_PYTHON_LEGACY").unwrap_or_else(|_| "python3".into());
    let modern = std::env::var("HL_TEST_PYTHON").unwrap_or_else(|_| "python3".into());
    let minor_of = |py: &str| {
        let out = std::process::Command::new(py)
            .arg("--version")
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned()
            + &String::from_utf8_lossy(&out.stderr);
        let v: Vec<&str> = text
            .trim()
            .trim_start_matches("Python ")
            .split('.')
            .collect();
        format!("{}.{}", v[0], v[1])
    };
    let (legacy_v, modern_v) = (minor_of(&legacy), minor_of(&modern));
    let mut f = fx("abc");
    let dirs = f.ws.shells[0].session.dirs().clone();
    // `Old` has no `.python-version` (so it asks for 3.3), `New` asks for 3.14.
    let plugin = |name: &str, tag: &str| {
        format!(
            r#"
import sublime, sublime_plugin

class {name}WhoCommand(sublime_plugin.ApplicationCommand):
    def run(self):
        import sys
        sublime.set_clipboard("{tag}:%s:%d.%d" % ((sublime_plugin._role,) + sys.version_info[:2]))

class {name}PickCommand(sublime_plugin.WindowCommand):
    def run(self):
        self.window.show_quick_panel(["x", "y"], self.picked)

    def picked(self, index):
        sublime.set_clipboard("{tag}-picked:%d" % index)

class {name}Listener(sublime_plugin.EventListener):
    def on_modified(self, view):
        view.set_status("{tag}", "{tag}:%d" % view.size())

    def on_query_context(self, view, key, operator, operand, match_all):
        if key == "{tag}_ctx":
            return True
        return None

    def on_query_completions(self, view, prefix, locations):
        return [("{tag}_item", "{tag}_item")]

    def on_pre_save(self, view):
        view.run_command("{tag}_mark")

class {name}MarkCommand(sublime_plugin.TextCommand):
    def run(self, edit):
        self.view.insert(edit, self.view.size(), "[{tag}]")
"#
        )
    };
    for (pkg, tag, version) in [("Old", "old", None), ("New", "new", Some("3.14"))] {
        let dir = dirs.packages().join(pkg);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("plugin.py"), plugin(pkg, tag)).unwrap();
        if let Some(v) = version {
            std::fs::write(dir.join(".python-version"), v).unwrap();
        }
    }

    // One Python: everything runs on it, and the host says who wanted more.
    let wake: hl_ipc::Wake = std::sync::Arc::new(|| {});
    let mut single = PluginHost::new(dirs, "python3".into(), wake);
    single.start(&mut f.ws);
    assert!(single.is_running());
    assert_eq!(single.commands().kind_of("old_who"), Some("application"));
    assert_eq!(single.commands().kind_of("new_who"), Some("application"));
    assert_eq!(single.wants_newer_python(), ["New"]);
    assert!(!single.has_modern());

    // A second Python is installed: the editor switches to two hosts, and
    // each runs its own packages.
    let mut host = single;
    assert!(host.reconfigure(&mut f.ws, legacy, Some(modern)));
    assert!(host.is_running(), "a host failed to start");
    assert!(host.has_modern() && host.wants_newer_python().is_empty());
    for c in ["old_who", "new_who", "old_pick", "new_pick"] {
        assert!(host.commands().kind_of(c).is_some(), "{c} is unknown");
    }
    let key = f.key();
    let doc = f.ws.shells[0].session.active_id();
    assert!(host.run_command(&mut f.ws, key, Some(doc), "old_who", &Value::Null));
    wait_clipboard(&mut host, &mut f, &format!("old:legacy:{legacy_v}"));
    assert!(host.run_command(&mut f.ws, key, Some(doc), "new_who", &Value::Null));
    wait_clipboard(&mut host, &mut f, &format!("new:modern:{modern_v}"));

    // Quick panel callbacks go back to the host that opened the panel.
    assert!(host.run_command(&mut f.ws, key, Some(doc), "new_pick", &Value::Null));
    assert!(f.ws.shells[0].overlay_visible());
    press(&mut f, "down");
    press(&mut f, "enter");
    host.after_input(&mut f.ws);
    wait_clipboard(&mut host, &mut f, "new-picked:1");
    assert!(host.run_command(&mut f.ws, key, Some(doc), "old_pick", &Value::Null));
    press(&mut f, "enter");
    host.after_input(&mut f.ws);
    wait_clipboard(&mut host, &mut f, "old-picked:0");

    // Events reach both hosts.
    f.ws.shells[0].run_command("insert", &json!({"characters": "z"}));
    let status = |f: &mut Fx, host: &mut PluginHost, k: &str| -> Value {
        let v = f.view();
        api::serve(
            &mut f.ws,
            &mut host.api,
            "view.get_status",
            json!({"view_id": v, "key": k}),
        )
        .unwrap()
    };
    for _ in 0..200 {
        host.poll(&mut f.ws);
        host.after_input(&mut f.ws);
        if status(&mut f, &mut host, "old") == json!("old:4")
            && status(&mut f, &mut host, "new") == json!("new:4")
        {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(status(&mut f, &mut host, "old"), json!("old:4"));
    assert_eq!(status(&mut f, &mut host, "new"), json!("new:4"));

    // Keymap contexts are asked of each host in turn, completions of all.
    {
        let v = f.view();
        let doc = &f.ws.shells[0].session.doc;
        use hl_keymap::Operator::Equal;
        let mut q = |key: &str| host.query_context(v, doc, key, Equal, &json!(true), false);
        assert_eq!(q("old_ctx"), Some(true));
        assert_eq!(q("new_ctx"), Some(true));
        assert_eq!(q("nobody_knows"), None);
        let q = crate::session::CompletionQuestion {
            id: 1,
            view: v,
            prefix: String::new(),
            locations: vec![0],
        };
        let c = host.query_completions(&mut f.ws, &q);
        let mut triggers: Vec<&str> = c.items.iter().map(|i| i.trigger.as_str()).collect();
        triggers.sort_unstable();
        assert_eq!(triggers, ["new_item", "old_item"]);
    }

    // `on_pre_save` runs on both when the document is saved.
    let host = std::rc::Rc::new(std::cell::RefCell::new(host));
    f.ws.shells[0].session.set_plugin_host(host.clone());
    host.borrow_mut().after_input(&mut f.ws);
    f.ws.shells[0].run_command("save", &Value::Null);
    let saved = std::fs::read_to_string(f.root.join("a.txt")).unwrap();
    assert!(
        saved.contains("[old]") && saved.contains("[new]"),
        "{saved:?}"
    );
    host.borrow_mut().shutdown();
}

// ---- dialogs plugins open ---------------------------------------------------

mod dialog_calls {
    use super::*;
    use crate::dialogs::tests::{Script, Scripted};
    use crate::dialogs::{Answer, FileKind, Level};
    use std::cell::RefCell;
    use std::rc::Rc;

    fn scripted(f: &mut Fx) -> Rc<RefCell<Script>> {
        let script = Rc::new(RefCell::new(Script::default()));
        f.ws.shells[0]
            .session
            .set_dialogs(Box::new(Scripted(script.clone())));
        script
    }

    #[test]
    fn messages_open_a_dialog_with_the_level() {
        let mut f = fx("text\n");
        let script = scripted(&mut f);
        f.ok("app.message_dialog", json!({"message": "hello"}));
        f.ok("app.error_message", json!({"message": "broken"}));
        let s = script.borrow();
        assert_eq!(s.messages.len(), 2);
        assert_eq!(s.messages[0].0, Level::Info);
        assert_eq!(
            (s.messages[0].1.as_str(), s.messages[0].2.as_str()),
            ("Hyperlime", "hello")
        );
        assert_eq!(s.messages[1].0, Level::Error);
    }

    #[test]
    fn without_a_window_messages_go_to_the_status_bar() {
        let mut f = fx("text\n");
        f.ok("app.error_message", json!({"message": "broken"}));
        assert!(
            f.ws.shells[0]
                .session
                .take_messages()
                .contains(&"broken".to_string())
        );
        // Questions are answered "cancel" and file dialogs return nothing.
        assert_eq!(
            f.ok("app.ok_cancel_dialog", json!({"message": "q"})),
            json!(false)
        );
        assert_eq!(
            f.ok("app.yes_no_cancel_dialog", json!({"message": "q"})),
            json!(0)
        );
        assert_eq!(f.ok("app.file_dialog", json!({"kind": "open"})), json!([]));
    }

    #[test]
    fn ok_cancel_maps_the_answer_and_names_the_buttons() {
        let mut f = fx("text\n");
        let script = scripted(&mut f);
        assert_eq!(
            f.ok("app.ok_cancel_dialog", json!({"message": "q"})),
            json!(false)
        );
        script.borrow_mut().answer = Some(Answer::Yes);
        let r = f.ok(
            "app.ok_cancel_dialog",
            json!({"message": "q2", "ok_title": "Do it", "title": "Careful"}),
        );
        assert_eq!(r, json!(true));
        let s = script.borrow();
        assert_eq!(
            s.questions[0],
            ("Hyperlime".into(), "q".into(), "OK".into(), None)
        );
        assert_eq!(
            s.questions[1],
            ("Careful".into(), "q2".into(), "Do it".into(), None)
        );
    }

    #[test]
    fn yes_no_cancel_uses_sublimes_numbers() {
        let mut f = fx("text\n");
        let script = scripted(&mut f);
        let ask = |f: &mut Fx| {
            f.ok(
                "app.yes_no_cancel_dialog",
                json!({"message": "q", "no_title": ""}),
            )
        };
        assert_eq!(ask(&mut f), json!(0));
        script.borrow_mut().answer = Some(Answer::Yes);
        assert_eq!(ask(&mut f), json!(1));
        script.borrow_mut().answer = Some(Answer::No);
        assert_eq!(ask(&mut f), json!(2));
        let s = script.borrow();
        assert_eq!(s.questions[0].2, "Yes");
        assert_eq!(s.questions[0].3.as_deref(), Some("No"));
    }

    #[test]
    fn file_dialogs_pass_their_options_and_return_the_paths() {
        let mut f = fx("text\n");
        let script = scripted(&mut f);
        script.borrow_mut().paths = vec!["/a/x.txt".into(), "/a/y.txt".into()];
        let r = f.ok(
            "app.file_dialog",
            json!({
                "kind": "open",
                "file_types": [["Text", ["txt", ".md", "*.log"]], ["bad"]],
                "directory": "/a",
                "multi_select": true,
                "allow_folders": true,
            }),
        );
        assert_eq!(r, json!(["/a/x.txt", "/a/y.txt"]));
        f.ok(
            "app.file_dialog",
            json!({"kind": "save", "name": "n", "extension": "json"}),
        );
        f.ok("app.file_dialog", json!({"kind": "folder"}));
        let s = script.borrow();
        let open = &s.requests[0];
        assert_eq!(open.kind, FileKind::Open);
        assert_eq!(
            open.filters,
            vec![(
                "Text".to_string(),
                vec!["txt".to_string(), "md".into(), "log".into()]
            )]
        );
        assert_eq!(open.directory.as_deref(), Some(std::path::Path::new("/a")));
        assert!(open.multi_select);
        assert!(open.allow_folders);
        assert!(!s.requests[1].allow_folders);
        assert!(!s.requests[2].allow_folders);
        assert_eq!(s.requests[1].kind, FileKind::Save);
        assert_eq!(s.requests[1].name.as_deref(), Some("n"));
        assert_eq!(s.requests[1].extension.as_deref(), Some("json"));
        assert_eq!(s.requests[2].kind, FileKind::Folder);
    }

    #[test]
    fn an_unknown_file_dialog_kind_is_an_error() {
        let mut f = fx("text\n");
        assert!(f.call("app.file_dialog", json!({"kind": "weird"})).is_err());
    }
}

// ---- window state, undo stack, change ids ------------------------------------

mod window_state_calls {
    use super::*;

    #[test]
    fn ui_state_reports_and_sets_every_part() {
        let mut f = fx("text\n");
        let k = f.key();
        let r = f.ok("window.ui_state", json!({"window_id": k}));
        assert_eq!(r["status_bar"], json!(true));
        assert_eq!(r["tabs"], json!(true));
        assert_eq!(r["menu"], json!(true));
        for part in ["sidebar", "minimap", "status_bar", "tabs", "menu"] {
            let before = f.ok("window.ui_state", json!({"window_id": k}))[part]
                .as_bool()
                .unwrap();
            f.ok(
                "window.set_ui_visible",
                json!({"window_id": k, "part": part, "flag": !before}),
            );
            let after = f.ok("window.ui_state", json!({"window_id": k}))[part]
                .as_bool()
                .unwrap();
            assert_eq!(after, !before, "{part}");
        }
        assert!(
            f.call(
                "window.set_ui_visible",
                json!({"window_id": k, "part": "toolbar", "flag": true})
            )
            .is_err()
        );
    }

    #[test]
    fn workspace_file_name_sits_next_to_the_project_file() {
        let mut f = fx("text\n");
        let k = f.key();
        assert_eq!(
            f.ok("window.workspace_file_name", json!({"window_id": k})),
            Value::Null
        );
        let project = f.root.join("t.sublime-project");
        std::fs::write(&project, r#"{"folders": [{"path": "."}]}"#).unwrap();
        f.ws.shells[0].session.open_project(&project).unwrap();
        let r = f.ok("window.workspace_file_name", json!({"window_id": k}));
        assert_eq!(
            r,
            json!(f.root.join("t.sublime-workspace").to_string_lossy())
        );
    }

    #[test]
    fn template_settings_are_their_own_map() {
        let mut f = fx("text\n");
        let k = f.key();
        f.ok(
            "settings.set",
            json!({"target": {"window": k}, "key": "a", "value": 1}),
        );
        f.ok(
            "settings.set",
            json!({"target": {"window": k, "template": true}, "key": "a", "value": 2}),
        );
        assert_eq!(
            f.ok("settings.get", json!({"target": {"window": k}, "key": "a"})),
            json!(1)
        );
        assert_eq!(
            f.ok(
                "settings.get",
                json!({"target": {"window": k, "template": true}, "key": "a"})
            ),
            json!(2)
        );
    }

    #[test]
    fn transient_in_group_names_the_preview_sheet() {
        let mut f = fx("text\n");
        let k = f.key();
        let none = f.ok(
            "window.transient_in_group",
            json!({"window_id": k, "group": 0}),
        );
        assert_eq!(none, json!(0));
        let active = f.ws.shells[0].session.active_id();
        f.ws.shells[0].session.window_mut().transient = Some(active);
        let want = json!(view_id(k, active));
        let got = f.ok(
            "window.transient_in_group",
            json!({"window_id": k, "group": 0}),
        );
        assert_eq!(got, want);
        let views = f.ok(
            "window.transient_in_group",
            json!({"window_id": k, "group": 0, "views_only": true}),
        );
        assert_eq!(views, want);
        let other = f.ok(
            "window.transient_in_group",
            json!({"window_id": k, "group": 1}),
        );
        assert_eq!(other, json!(0));
    }

    #[test]
    fn window_views_leaves_out_the_preview_tab_unless_asked() {
        let mut f = fx("text\n");
        let k = f.key();
        let all = f.ok("window.views", json!({"window_id": k}));
        assert_eq!(all.as_array().unwrap().len(), 1, "no preview: every view");
        let active = f.ws.shells[0].session.active_id();
        f.ws.shells[0].session.window_mut().transient = Some(active);
        let without = f.ok("window.views", json!({"window_id": k}));
        assert_eq!(
            without,
            json!([]),
            "the preview tab is not a view by default"
        );
        let with = f.ok(
            "window.views",
            json!({"window_id": k, "include_transient": true}),
        );
        assert_eq!(with, json!([view_id(k, active)]));
    }

    fn type_text(f: &mut Fx, at: usize, text: &str) {
        let v = f.view();
        f.st.set_edit(Some((7, v)));
        f.ws.shells[0]
            .session
            .doc
            .view_mut()
            .begin_edit("plugin_cmd");
        f.ok(
            "view.insert",
            json!({"view_id": v, "edit_token": 7, "point": at, "text": text}),
        );
        f.ws.shells[0].session.doc.view_mut().end_edit();
    }

    #[test]
    fn clear_undo_stack_forgets_history_but_keeps_the_text_and_dirty_state() {
        let mut f = fx("abc");
        let v = f.view();
        type_text(&mut f, 0, "xx");
        assert!(f.ws.shells[0].session.doc.view().history().can_undo());
        f.ok("view.clear_undo_stack", json!({"view_id": v}));
        assert!(!f.ws.shells[0].session.doc.view().history().can_undo());
        assert_eq!(f.text(), "xxabc");
        assert_eq!(f.ok("view.is_dirty", json!({"view_id": v})), json!(true));
        // Undo has nothing left to undo.
        f.ws.shells[0].run_command("undo", &Value::Null);
        assert_eq!(f.text(), "xxabc");
    }

    #[test]
    fn overwrite_status_is_the_views_overwrite_mode() {
        let mut f = fx("abc");
        let v = f.view();
        assert_eq!(
            f.ok("view.overwrite_status", json!({"view_id": v})),
            json!(false)
        );
        f.ok(
            "view.set_overwrite_status",
            json!({"view_id": v, "flag": true}),
        );
        assert!(f.ws.shells[0].session.doc.view().overwrite());
        assert_eq!(
            f.ok("view.overwrite_status", json!({"view_id": v})),
            json!(true)
        );
        f.ws.shells[0].run_command("toggle_overwrite", &Value::Null);
        assert_eq!(
            f.ok("view.overwrite_status", json!({"view_id": v})),
            json!(false)
        );
    }

    #[test]
    fn clear_undo_stack_on_a_clean_buffer_stays_clean() {
        let mut f = fx("abc");
        let v = f.view();
        f.ok("view.clear_undo_stack", json!({"view_id": v}));
        assert_eq!(f.ok("view.is_dirty", json!({"view_id": v})), json!(false));
    }

    #[test]
    fn transform_region_from_follows_the_edits_made_since() {
        let mut f = fx("abcdef");
        let v = f.view();
        let count = f.ok("view.change_count", json!({"view_id": v}));
        type_text(&mut f, 0, ">>");
        let r = f.ok(
            "view.transform_region_from",
            json!({"view_id": v, "region": [2, 4], "change_count": count}),
        );
        assert_eq!(r, json!([4, 6]));
        // From the current state nothing moves.
        let now = f.ok("view.change_count", json!({"view_id": v}));
        let same = f.ok(
            "view.transform_region_from",
            json!({"view_id": v, "region": [2, 4], "change_count": now}),
        );
        assert_eq!(same, json!([2, 4]));
    }

    #[test]
    fn syntax_by_first_line_finds_a_shebang() {
        let mut f = fx("text\n");
        let r = f.ok(
            "app.find_syntax_by_first_line",
            json!({"first_line": "#!/usr/bin/env python3"}),
        );
        assert!(
            r.as_array().is_some_and(|a| a
                .iter()
                .any(|s| s["name"].as_str().is_some_and(|n| n.contains("Python")))),
            "{r}"
        );
        let none = f.ok(
            "app.find_syntax_by_first_line",
            json!({"first_line": "just words"}),
        );
        assert_eq!(none, json!([]));
    }
}

mod view_symbol_calls {
    use super::*;

    const SRC: &str = "fn helper() {}\n\nfn main() {\n    helper();\n}\n";

    fn names(v: &Value) -> Vec<String> {
        v.as_array()
            .unwrap()
            .iter()
            .map(|e| e[1].as_str().unwrap().to_owned())
            .collect()
    }

    #[test]
    fn symbols_lists_the_definitions_with_their_regions() {
        let mut f = fx_as("main.rs", SRC);
        let v = f.view();
        let syms = f.ok("view.symbols", json!({"view_id": v}));
        assert_eq!(names(&syms), ["helper", "main"]);
        // The region covers just the name.
        assert_eq!(syms[0][0], json!([3, 9]));
        assert_eq!(syms[1][0], json!([19, 23]));
        let idx = f.ok("view.indexed_symbols", json!({"view_id": v}));
        assert_eq!(names(&idx), ["helper", "main"]);
    }

    #[test]
    fn symbols_follow_the_current_text() {
        let mut f = fx_as("main.rs", SRC);
        let v = f.view();
        f.st.set_edit(Some((7, v)));
        f.ws.shells[0]
            .session
            .doc
            .view_mut()
            .begin_edit("plugin_cmd");
        f.ok(
            "view.insert",
            json!({"view_id": v, "edit_token": 7, "point": 0, "text": "fn first() {}\n"}),
        );
        f.ws.shells[0].session.doc.view_mut().end_edit();
        let syms = f.ok("view.symbols", json!({"view_id": v}));
        assert_eq!(names(&syms), ["first", "helper", "main"]);
    }

    #[test]
    fn symbol_regions_mixes_definitions_and_references_by_position() {
        let mut f = fx_as("main.rs", SRC);
        let v = f.view();
        let all = f.ok("view.symbol_regions", json!({"view_id": v}));
        let all = all.as_array().unwrap();
        assert!(!all.is_empty());
        let starts: Vec<u64> = all
            .iter()
            .map(|e| e["region"][0].as_u64().unwrap())
            .collect();
        assert!(starts.windows(2).all(|w| w[0] <= w[1]), "{starts:?}");
        for e in all {
            assert_eq!(e["syntax"], json!("Rust"));
            match e["type"].as_u64().unwrap() {
                1 => assert_eq!(e["kind"][2], json!("function"), "{e}"),
                2 => assert!(e["kind"].is_null(), "{e}"),
                t => panic!("type {t}"),
            }
        }
        let helper = all.iter().find(|e| e["name"] == "helper" && e["type"] == 1);
        assert_eq!(helper.unwrap()["kind"], json!([3, "f", "function"]));
        // The call in `main` is the one reference.
        let call = all.iter().find(|e| e["type"] == 2).unwrap();
        assert_eq!(
            (call["name"].as_str(), &call["region"]),
            (Some("helper"), &json!([32, 38]))
        );
        let refs = f.ok("view.indexed_references", json!({"view_id": v}));
        assert_eq!(refs, json!([[[32, 38], "helper"]]));
        assert_eq!(
            refs.as_array().unwrap().len(),
            all.iter().filter(|e| e["type"] == 2).count()
        );
    }

    #[test]
    fn a_plain_text_view_has_no_symbols() {
        let mut f = fx("just words\n");
        let v = f.view();
        assert_eq!(f.ok("view.symbols", json!({"view_id": v})), json!([]));
        assert_eq!(
            f.ok("view.symbol_regions", json!({"view_id": v})),
            json!([])
        );
    }
}

// ---- right panel plugin tabs (`window.create_side_panel` and friends) --------

use hl_keymap::{Key, KeyPress, Modifiers};

/// Without the mark the change is only drawn with the next user input.
#[test]
fn side_panel_changes_ask_for_a_redraw() {
    let mut f = fx("abc");
    let w = f.key();
    let id = "agents.chat";
    for (method, extra) in [
        (
            "window.create_side_panel",
            json!({"title": "Chat", "kind": "chat"}),
        ),
        ("side_panel.show", json!({"focus": false})),
        ("side_panel.set_html", json!({"html": "<p>thinking</p>"})),
        ("side_panel.append_html", json!({"html": "<p>more</p>"})),
        ("side_panel.close", json!({})),
    ] {
        f.st.touched.clear();
        let mut params = extra;
        params["window_id"] = json!(w);
        params["panel_id"] = json!(id);
        f.ok(method, params);
        assert!(f.st.touched.contains(&w), "{method}");
    }
}

#[test]
fn side_panels_create_update_and_list() {
    let mut f = fx("abc");
    let w = f.key();
    assert_eq!(
        f.ok("window.side_panels", json!({"window_id": w})),
        json!([{"panel_id": "outline", "title": "Outline", "kind": "tree"}])
    );
    let create = |title: &str, kind: &str, tok: u64| json!({"window_id": w, "panel_id": "agents.tree", "title": title, "kind": kind, "select_token": tok});
    assert_eq!(
        f.ok("window.create_side_panel", create("Agents", "tree", 5)),
        json!("agents.tree")
    );
    // Not shown by creating it.
    assert!(!f.ws.shells[0].session.window().right_panel.visible);
    // Creating it again updates the title and the tokens.
    f.ok("window.create_side_panel", create("Agents 2", "tree", 6));
    assert_eq!(
        f.ok("window.side_panels", json!({"window_id": w})),
        json!([
            {"panel_id": "outline", "title": "Outline", "kind": "tree"},
            {"panel_id": "agents.tree", "title": "Agents 2", "kind": "tree"},
        ])
    );
    let tab = f.ws.shells[0]
        .session
        .window()
        .right_panel
        .tab("agents.tree")
        .unwrap();
    assert_eq!(tab.tokens.select, Some(6));
    // Errors: a kind change, the reserved id, an unknown kind, another host.
    assert!(
        f.call("window.create_side_panel", create("x", "html", 1))
            .is_err()
    );
    assert!(
        f.call(
            "window.create_side_panel",
            json!({"window_id": w, "panel_id": "outline", "title": "x", "kind": "tree"})
        )
        .is_err()
    );
    assert!(
        f.call(
            "window.create_side_panel",
            json!({"window_id": w, "panel_id": "p", "title": "x", "kind": "grid"})
        )
        .is_err()
    );
    f.st.host = 3;
    assert!(
        f.call("window.create_side_panel", create("y", "tree", 1))
            .is_err()
    );
    f.st.host = 0;
    assert!(
        f.call("window.create_side_panel", json!({"window_id": w}))
            .is_err()
    );
}

#[test]
fn side_panels_show_and_close() {
    let mut f = fx("abc");
    let w = f.key();
    f.ok(
        "window.create_side_panel",
        json!({"window_id": w, "panel_id": "t", "title": "T", "kind": "tree"}),
    );
    assert!(
        f.call(
            "side_panel.show",
            json!({"window_id": w, "panel_id": "nope"})
        )
        .is_err()
    );
    f.ok("side_panel.show", json!({"window_id": w, "panel_id": "t"}));
    let rp = &f.ws.shells[0].session.window().right_panel;
    assert!(rp.visible);
    assert_eq!(rp.active.as_deref(), Some("t"));
    // The built-in tab cannot be closed; a plugin tab can, and is gone.
    assert!(
        f.call(
            "side_panel.close",
            json!({"window_id": w, "panel_id": "outline"})
        )
        .is_err()
    );
    assert_eq!(
        f.ok("side_panel.close", json!({"window_id": w, "panel_id": "t"})),
        Value::Null
    );
    assert_eq!(
        f.ok("window.side_panels", json!({"window_id": w}))
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(
        f.call("side_panel.show", json!({"window_id": w, "panel_id": "t"}))
            .is_err()
    );
    assert!(
        f.ws.shells[0]
            .session
            .window()
            .right_panel
            .active
            .as_deref()
            == Some("outline")
    );
}

#[test]
fn side_panels_check_kinds_and_items() {
    let mut f = fx("abc");
    let w = f.key();
    f.ok(
        "window.create_side_panel",
        json!({"window_id": w, "panel_id": "page", "title": "P", "kind": "html"}),
    );
    f.ok(
        "window.create_side_panel",
        json!({"window_id": w, "panel_id": "tree", "title": "T", "kind": "tree"}),
    );
    f.ok(
        "window.create_side_panel",
        json!({"window_id": w, "panel_id": "chat", "title": "C", "kind": "chat"}),
    );
    let tree = json!([{"id": "a", "label": "A", "children": [{"id": "b", "label": "B"}]}]);
    // set_tree is for trees only; set_html for html and chat only.
    assert!(
        f.call(
            "side_panel.set_tree",
            json!({"window_id": w, "panel_id": "page", "items": tree})
        )
        .is_err()
    );
    assert!(
        f.call(
            "side_panel.set_html",
            json!({"window_id": w, "panel_id": "tree", "html": "x"})
        )
        .is_err()
    );
    assert!(
        f.call(
            "side_panel.input_view",
            json!({"window_id": w, "panel_id": "page"})
        )
        .is_err()
    );
    assert!(
        f.call(
            "side_panel.set_html",
            json!({"window_id": w, "panel_id": "outline", "html": "x"})
        )
        .is_err()
    );
    assert!(
        f.call(
            "side_panel.set_html",
            json!({"window_id": w, "panel_id": "nope", "html": "x"})
        )
        .is_err()
    );
    // Bad items: duplicate ids, a missing label, a bad region.
    for bad in [
        json!([{"id": "a", "label": "A"}, {"id": "a", "label": "B"}]),
        json!([{"id": "a"}]),
        json!([{"id": "a", "label": "A", "region": [5, 2]}]),
        json!({"id": "a"}),
    ] {
        assert!(
            f.call(
                "side_panel.set_tree",
                json!({"window_id": w, "panel_id": "tree", "items": bad})
            )
            .is_err()
        );
    }
    assert_eq!(
        f.ok(
            "side_panel.set_tree",
            json!({"window_id": w, "panel_id": "tree", "items": tree})
        ),
        Value::Null
    );
    f.ok(
        "side_panel.set_html",
        json!({"window_id": w, "panel_id": "page", "html": "<p>x</p>"}),
    );
    f.ok(
        "side_panel.append_html",
        json!({"window_id": w, "panel_id": "page", "html": "<p>y</p>"}),
    );
    f.ok(
        "side_panel.set_html",
        json!({"window_id": w, "panel_id": "chat", "html": "<p>t</p>"}),
    );
    // The chat's input is a real view that the window does not list.
    let input = f.ok(
        "side_panel.input_view",
        json!({"window_id": w, "panel_id": "chat"}),
    );
    let v = input.as_u64().unwrap();
    assert_eq!(f.ok("view.is_valid", json!({"view_id": v})), json!(true));
    let views = f.ok("window.views", json!({"window_id": w}));
    assert!(!views.as_array().unwrap().contains(&json!(v)));
    assert_eq!(
        f.ok(
            "side_panel.input_view",
            json!({"window_id": w, "panel_id": "chat"})
        ),
        json!(v),
        "the same input every time"
    );
}

#[test]
fn side_panel_tree_and_link_callbacks() {
    let mut f = fx("abc");
    let w = f.key();
    f.ok(
        "window.create_side_panel",
        json!({"window_id": w, "panel_id": "t", "title": "T", "kind": "tree", "select_token": 7, "close_token": 9}),
    );
    f.ok(
        "side_panel.set_tree",
        json!({"window_id": w, "panel_id": "t", "items": [
            {"id": "cls", "label": "Cls", "kind": "class", "annotation": "1 method", "children": [
                {"id": "m", "label": "m", "kind": "method"}]},
            {"id": "other", "label": "other"}]}),
    );
    f.ok(
        "side_panel.show",
        json!({"window_id": w, "panel_id": "t", "focus": true}),
    );
    let sh = &mut f.ws.shells[0];
    let plat = sh.session.platform();
    // Arrow down selects a row: a preview (the class, then its method).
    sh.key(KeyPress::parse("down", plat).unwrap(), None);
    sh.key(KeyPress::parse("down", plat).unwrap(), None);
    // Enter opens the selected file row (on a folder it only toggles).
    sh.key(KeyPress::parse("enter", plat).unwrap(), None);
    let cbs = sh.take_plugin_callbacks();
    assert_eq!(
        cbs,
        vec![
            (7, json!(["cls", "preview"])),
            (7, json!(["m", "preview"])),
            (7, json!(["m", "open"])),
        ]
    );
    // A single click on a row opens it as a preview; a double click opens.
    let row = crate::shell::side_panels::row_id_for_test;
    sh.side_panel_test_action(
        "t",
        "open_file",
        json!({"id": row("other"), "transient": true}),
    );
    sh.side_panel_test_action("t", "open_file", json!({"id": row("m")}));
    assert_eq!(
        sh.take_plugin_callbacks(),
        vec![(7, json!(["other", "preview"])), (7, json!(["m", "open"]))]
    );
    // Links: subl: runs a command; anything else goes to navigate_token.
    f.ok(
        "window.create_side_panel",
        json!({"window_id": w, "panel_id": "h", "title": "H", "kind": "html", "navigate_token": 11}),
    );
    f.ok(
        "side_panel.set_html",
        json!({"window_id": w, "panel_id": "h", "html": "<a href='x'>x</a>"}),
    );
    let sh = &mut f.ws.shells[0];
    sh.side_panel_test_action(
        "h",
        "html_sheet_navigate",
        json!({"href": "https://example.com/a"}),
    );
    sh.side_panel_test_action(
        "h",
        "html_sheet_navigate",
        json!({"href": "subl:select_all"}),
    );
    assert_eq!(
        sh.take_plugin_callbacks(),
        vec![(11, json!(["https://example.com/a"]))]
    );
    // Closing the tab from its close button fires close_token and removes it.
    sh.side_panel_closed_by_user("t");
    assert_eq!(sh.take_plugin_callbacks(), vec![(9, json!([]))]);
    assert!(
        f.call("side_panel.show", json!({"window_id": w, "panel_id": "t"}))
            .is_err()
    );
}

#[test]
fn chat_submit_goes_through_the_keymap_and_clears_the_input() {
    let mut f = fx("abc");
    let w = f.key();
    f.ok(
        "window.create_side_panel",
        json!({"window_id": w, "panel_id": "c", "title": "C", "kind": "chat", "submit_token": 21}),
    );
    f.ok(
        "side_panel.show",
        json!({"window_id": w, "panel_id": "c", "focus": true}),
    );
    let input = f.ok(
        "side_panel.input_view",
        json!({"window_id": w, "panel_id": "c"}),
    );
    let doc = split_view_id(input.as_u64().unwrap()).1;
    let sh = &mut f.ws.shells[0];
    let plat = sh.session.platform();
    fn type_keys(sh: &mut crate::shell::Shell, s: &str) {
        for c in s.chars() {
            sh.key(
                KeyPress::new(Key::Char(c), Modifiers::NONE),
                Some(&c.to_string()),
            );
        }
    }
    type_keys(sh, "a");
    // Shift+Enter adds a line; Enter submits.
    sh.key(KeyPress::parse("shift+enter", plat).unwrap(), None);
    type_keys(sh, "b");
    assert_eq!(
        sh.session.document(doc).unwrap().view().buffer().text(),
        "a\nb"
    );
    sh.key(KeyPress::parse("enter", plat).unwrap(), None);
    assert_eq!(sh.take_plugin_callbacks(), vec![(21, json!(["a\nb"]))]);
    assert_eq!(sh.session.document(doc).unwrap().view().buffer().text(), "");
    // Blank input is not sent.
    sh.key(KeyPress::parse("enter", plat).unwrap(), None);
    assert!(sh.take_plugin_callbacks().is_empty());
    // The editor is untouched by the chat's keys.
    assert_eq!(sh.session.doc.view().buffer().text(), "abc");
}

#[test]
fn side_panels_of_a_restarted_host_go_away() {
    let mut f = fx("abc");
    let w = f.key();
    f.st.host = 1;
    f.ok(
        "window.create_side_panel",
        json!({"window_id": w, "panel_id": "old", "title": "O", "kind": "tree"}),
    );
    f.st.host = 2;
    f.ok(
        "window.create_side_panel",
        json!({"window_id": w, "panel_id": "other", "title": "X", "kind": "html"}),
    );
    f.st.host = 1;
    f.ok(
        "view.set_outline",
        json!({"view_id": f.view(), "items": [{"id": "m", "label": "M", "region": [0, 1]}]}),
    );
    f.ws.shells[0].drop_plugin_panels(1);
    let names: Vec<Value> = f
        .ok("window.side_panels", json!({"window_id": w}))
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["panel_id"].clone())
        .collect();
    assert_eq!(names, vec![json!("outline"), json!("other")]);
    assert!(f.ws.shells[0].outline_providers_for_test().is_empty());
}

#[test]
fn view_set_outline_replaces_and_null_drops() {
    let mut f = fx("abc\ndef\n");
    let v = f.view();
    f.st.host = 4;
    assert_eq!(
        f.ok(
            "view.set_outline",
            json!({"view_id": v, "items": [{"id": "a", "label": "A", "region": [0, 3]}]})
        ),
        Value::Null
    );
    assert_eq!(
        f.ws.shells[0].outline_providers_for_test(),
        vec![(split_view_id(v).1, 4)]
    );
    assert!(
        f.call(
            "view.set_outline",
            json!({"view_id": 999999999, "items": []})
        )
        .is_err()
    );
    assert!(
        f.call("view.set_outline", json!({"view_id": v, "items": 3}))
            .is_err()
    );
    assert_eq!(
        f.ok("view.set_outline", json!({"view_id": v, "items": null})),
        Value::Null
    );
    assert!(f.ws.shells[0].outline_providers_for_test().is_empty());
}
