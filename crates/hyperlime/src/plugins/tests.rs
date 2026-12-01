//! The API and the event watcher against headless windows (no Python).

use std::path::PathBuf;

use serde_json::{Value, json};

use super::*;
use crate::paths::DataDirs;

/// Windows for tests, first = focused.
struct Ws {
    shells: Vec<Shell>,
}

impl Workspace for Ws {
    fn window_keys(&self) -> Vec<u64> {
        self.shells.iter().map(|s| s.session.key()).collect()
    }
    fn shell(&mut self, key: u64) -> Option<&mut Shell> {
        self.shells.iter_mut().find(|s| s.session.key() == key)
    }
    fn shell_ref(&self, key: u64) -> Option<&Shell> {
        self.shells.iter().find(|s| s.session.key() == key)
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
    f.ok("view.erase_status", json!({"view_id": v, "key": "lint"}));
    assert_eq!(
        f.ok("view.get_status", json!({"view_id": v, "key": "lint"})),
        json!("")
    );

    f.ok(
        "view.add_regions",
        json!({"view_id": v, "key": "k", "regions": [[4, 6]]}),
    );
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
    f.ok("view.erase_regions", json!({"view_id": v, "key": "k"}));
    assert_eq!(
        f.ok("view.get_regions", json!({"view_id": v, "key": "k"})),
        json!([])
    );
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
