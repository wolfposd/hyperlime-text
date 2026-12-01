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
    fn shell_ref(&self, key: u64) -> Option<&crate::shell::Shell> {
        self.shells.iter().find(|w| w.session.key() == key)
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
    let root = t.path().join("proj");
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
    f.st.edit = Some((7, v));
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
    f.st.edit = Some((1, v));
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
    let names: Vec<String> = w
        .diff(&f.ws)
        .iter()
        .map(|e| e["name"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(names, ["on_modified", "on_selection_modified"]);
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

/// Sends a key press to the window's shell, as the window system would.
fn press(f: &mut Fx, k: &str) {
    let p = hl_keymap::KeyPress::parse(k, f.ws.shells[0].session.platform()).unwrap();
    let text = (k.chars().count() == 1).then_some(k);
    f.ws.shells[0].key(p, text);
}

#[test]
fn quick_panel_item_parsing() {
    let items = api::quick_items(&json!([
        "plain",
        ["row", "detail a", "detail b"],
        {"trigger": "obj", "details": ["d1", "d2"], "annotation": "ann", "kind": [3, "f", "function"]},
        {"trigger": "str details", "details": "one"},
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
    assert_eq!(items[3].details, ["one"]);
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
    f.st.edit = Some((9, pid));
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
    f.st.edit = None;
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
    assert_eq!(f.ws.shells[0].output_panel_lines(), ["line1", "line2", ""]);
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
    assert_eq!(interpreter(Some("/opt/py")), "/opt/py");
    let fallback = interpreter(Some(""));
    assert!(!fallback.is_empty());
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
        self.window.run_command("show_panel", {"panel": "output.log"})
        sublime.set_clipboard("panel:%d:%s" % (v.id(), self.window.active_panel()))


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

    // -- output panel through run_command("show_panel", ...) ------------------
    assert!(host.run_command(&mut f.ws, key, Some(doc), "panel", &Value::Null));
    {
        let sh = &f.ws.shells[0];
        assert!(sh.output_panel_visible(), "output panel did not open");
    }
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
        cb.starts_with("panel:") && cb.ends_with(":output.log"),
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
        ["on_modified", "on_selection_modified", "on_post_save"]
    );
}

/// A package with files, created before the session so the `PackageSet`
/// (palette, menus) sees it too.
fn fx_pkg(text: &str, pkg: &str, files: &[(&str, &str)]) -> Fx {
    let t = tempfile::tempdir().unwrap();
    let root = t.path().join("proj");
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
