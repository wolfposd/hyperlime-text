//! Breakpoints, key bindings and a whole debugging session against the
//! fake adapter of `hl-dap` (`crates/hl-dap/tests/fixtures`).

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use hl_keymap::KeyPress;
use serde_json::{Value, json};

use super::*;
use crate::paths::DataDirs;
use crate::session::{AppRequest, KeyOutcome, Session};

struct Fx {
    t: tempfile::TempDir,
    s: Session,
    file: PathBuf,
}

const PROGRAM: &str = "x = 1\nprint hello\ny = 2\nprint world\nz = 3\n";

fn fx() -> Fx {
    let t = tempfile::tempdir().unwrap();
    let file = t.path().join("prog.txt");
    std::fs::write(&file, PROGRAM).unwrap();
    let s = Session::new(DataDirs::at(t.path().join("data")), Some(&file), false).unwrap();
    Fx { t, s, file }
}

impl Fx {
    fn key(&mut self, k: &str) -> KeyOutcome {
        let p = KeyPress::parse(k, self.s.platform()).unwrap();
        self.s.handle_press(p)
    }
    fn caret_line(&mut self, row: usize) {
        self.s.goto_row_col(row, 0);
    }
    fn lines(&mut self) -> Vec<usize> {
        doc_breakpoints(&mut self.s.doc)
            .into_iter()
            .map(|b| b.line)
            .collect()
    }
    fn user_prefs(&mut self, body: &Value) {
        let p = self.s.dirs().user_preferences();
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body.to_string()).unwrap();
        self.s.reload_settings();
    }
    fn panel(&self) -> String {
        let id = self.s.find_output_panel(PANEL).expect("debug panel");
        self.s.document(id).unwrap().view().buffer().text()
    }
    /// Polls the session until `done` holds.
    fn until(&mut self, what: &str, done: impl Fn(&mut Session) -> bool) {
        let end = Instant::now() + Duration::from_secs(20);
        while !done(&mut self.s) {
            self.s.poll_background();
            assert!(
                Instant::now() < end,
                "timed out waiting for {what}; panel:\n{}",
                self.panel()
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

#[test]
fn toggling_adds_and_removes_and_marks_the_gutter() {
    let mut f = fx();
    f.caret_line(2);
    f.s.run_command("toggle_breakpoint", &Value::Null);
    assert_eq!(f.lines(), [2]);
    let r = f.s.doc.plugin_region(BREAKPOINTS_KEY).unwrap();
    assert_eq!(r.icon, "dot");
    // Two carets, one on a breakpoint: both lines get one.
    let third = f.s.doc.view().buffer().text_point(2, 0);
    f.s.doc
        .view_mut()
        .set_selection(hl_selection::Selection::from_regions([
            hl_text::Region::point(0),
            hl_text::Region::point(third),
        ]));
    f.s.run_command("toggle_breakpoint", &Value::Null);
    assert_eq!(f.lines(), [0, 2]);
    // Now every caret line has one: both go.
    f.s.run_command("toggle_breakpoint", &Value::Null);
    assert!(f.lines().is_empty());
    assert!(f.s.doc.plugin_region(BREAKPOINTS_KEY).is_none());
}

#[test]
fn breakpoints_follow_edits() {
    let mut f = fx();
    f.caret_line(3);
    f.s.run_command("toggle_breakpoint", &Value::Null);
    // Lines inserted above move it down.
    f.caret_line(0);
    f.s.run_command("insert", &json!({"characters": "a\nb\n"}));
    assert_eq!(f.lines(), [5]);
    // Typing at the start of its own line keeps it there.
    f.caret_line(5);
    f.s.run_command("insert", &json!({"characters": "    "}));
    assert_eq!(f.lines(), [5]);
    // A new line typed at the start of its line pushes it down with its text.
    f.s.run_command("move_to", &json!({"to": "bol"}));
    f.s.run_command("insert", &json!({"characters": "\n"}));
    assert_eq!(f.lines(), [6]);
    // Deleting lines above moves it up.
    f.s.select_region(0..4);
    f.s.run_command("left_delete", &Value::Null);
    assert_eq!(f.lines(), [4]);
    assert_eq!(f.s.all_breakpoints().values().next().unwrap()[0].line, 4);
}

#[test]
fn conditional_breakpoints_keep_their_condition() {
    let mut f = fx();
    f.caret_line(1);
    f.s.run_command("toggle_breakpoint", &json!({"condition": "x > 1 && y < 2"}));
    let bps = doc_breakpoints(&mut f.s.doc);
    assert_eq!(
        bps,
        [Bp {
            line: 1,
            condition: Some("x > 1 && y < 2".into())
        }]
    );
    let r = f.s.doc.plugin_region(CONDITIONAL_KEY).unwrap();
    assert_eq!(r.icon, "circle");
    assert_eq!(r.annotations, ["x &gt; 1 &amp;&amp; y &lt; 2"]);
    assert!(f.s.doc.plugin_region(BREAKPOINTS_KEY).is_none());
    // An empty condition makes it plain; toggling removes it.
    f.s.run_command("toggle_breakpoint", &json!({"condition": ""}));
    assert_eq!(f.lines(), [1]);
    assert!(f.s.doc.plugin_region(CONDITIONAL_KEY).is_none());
    f.s.run_command("toggle_breakpoint", &Value::Null);
    assert!(f.lines().is_empty());
}

#[test]
fn breakpoints_outlive_their_tab_and_can_be_cleared() {
    let mut f = fx();
    f.caret_line(4);
    f.s.run_command("toggle_breakpoint", &Value::Null);
    let id = f.s.active_id();
    assert!(f.s.close_tab(id));
    assert_eq!(f.s.debugger().saved()[&f.file][0].line, 4);
    let file = f.file.clone();
    f.s.open_path(&file);
    assert_eq!(f.lines(), [4]);
    f.s.run_command("debug_clear_breakpoints", &Value::Null);
    assert!(f.lines().is_empty());
    assert!(f.s.debugger().saved().is_empty());
}

#[test]
fn keys_toggle_breakpoints_and_step_only_while_debugging() {
    let mut f = fx();
    f.caret_line(1);
    assert_eq!(f.key("f9"), KeyOutcome::Ran);
    assert_eq!(f.lines(), [1]);
    // Not debugging: F10 is free, F11 is still full screen.
    assert_eq!(f.key("f10"), KeyOutcome::Unbound);
    f.s.take_app_requests();
    if f.s.platform() != hl_keymap::Platform::Osx {
        f.key("f11");
        assert_eq!(f.s.take_app_requests(), [AppRequest::ToggleFullScreen]);
    }
    // The commands are disabled without a session.
    let env = hl_commands::Env {
        app: &(),
        window: &f.s.win,
        view: Some(&f.s.doc),
    };
    assert!(f.s.reg.is_enabled(&env, "debug_start", &Value::Null));
    assert!(!f.s.reg.is_enabled(&env, "debug_continue", &Value::Null));
    assert!(!f.s.reg.is_enabled(&env, "debug_stop", &Value::Null));
}

#[test]
fn starting_without_configurations_or_adapter_explains_why() {
    let mut f = fx();
    f.s.run_command("debug_start", &Value::Null);
    let m = f.s.take_messages();
    assert!(
        m.iter().any(|m| m.contains("No debugger configurations")),
        "{m:?}"
    );
    f.s.set_project_data(json!({"debugger_configurations": [
        {"name": "A", "type": "nope", "request": "launch"},
        {"name": "B", "type": "nope", "request": "attach"},
    ]}))
    .unwrap();
    f.s.run_command("debug_start", &Value::Null);
    let reqs = f.s.take_shell_requests();
    let (name, args) = reqs.iter().find(|(n, _)| n == "show_choices").unwrap();
    assert_eq!(name, "show_choices");
    let labels: Vec<&str> = args["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["label"].as_str().unwrap())
        .collect();
    assert_eq!(labels, ["A", "B"]);
    assert_eq!(args["items"][1]["args"], json!({"index": 1}));
    f.s.run_command("debug_start", &json!({"name": "B"}));
    let m = f.s.take_messages();
    assert!(
        m.iter().any(|m| m.contains("No debug adapter \"nope\"")),
        "{m:?}"
    );
}

#[test]
fn a_python_file_gets_a_default_configuration() {
    let mut f = fx();
    let py = f.t.path().join("main.py");
    std::fs::write(&py, "print(1)\n").unwrap();
    f.s.open_path(&py);
    let configs = f.s.debug_configurations();
    assert_eq!(configs.len(), 1);
    assert_eq!(configs[0]["type"], "python");
    assert_eq!(configs[0]["program"], "${file}");
}

/// The Python interpreter, if there is one.
fn python() -> Option<String> {
    ["python3", "python"]
        .into_iter()
        .map(str::to_owned)
        .find(|p| {
            std::process::Command::new(p)
                .arg("--version")
                .output()
                .is_ok_and(|o| o.status.success())
        })
}

fn fake_adapter() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../hl-dap/tests/fixtures/fake_adapter.py")
}

#[test]
fn a_session_stops_steps_shows_variables_and_ends() {
    let Some(py) = python() else {
        eprintln!("no python: skipped");
        return;
    };
    let mut f = fx();
    f.user_prefs(&json!({
        "debug_adapters": {"fake": {"command": [py, fake_adapter()]}},
    }));
    f.s.set_project_data(json!({"debugger_configurations": [{
        "name": "Fake: current file",
        "type": "fake",
        "request": "launch",
        "program": "${file}",
        "args": ["${file_name}"],
    }]}))
    .unwrap();
    // A breakpoint on `y = 2`.
    f.caret_line(2);
    f.key("f9");
    let doc = f.s.active_id();
    f.s.run_command("debug_start", &Value::Null);
    assert!(
        f.s.take_shell_requests()
            .iter()
            .any(|(n, a)| n == "show_panel" && a["panel"] == "output.debug")
    );
    f.until("the stop", |s| s.debugger().state_name() == Some("stopped"));
    f.until("the locals", |s| {
        let id = s.find_output_panel(PANEL).unwrap();
        s.document(id)
            .unwrap()
            .view()
            .buffer()
            .text()
            .contains("Locals:")
    });
    let panel = f.panel();
    assert!(
        panel.contains("[Starting Fake: current file with"),
        "{panel}"
    );
    assert!(panel.contains("args: prog.txt"), "{panel}");
    assert!(panel.contains("hello"), "{panel}");
    assert!(!panel.contains("world"), "{panel}");
    assert!(
        panel.contains("-- Paused (breakpoint), thread 1 --"),
        "{panel}"
    );
    assert!(panel.contains("  #0 main ("), "{panel}");
    assert!(panel.contains("prog.txt:3)"), "{panel}");
    assert!(panel.contains("  x = 1 (int)"), "{panel}");
    assert!(!panel.contains("__name__"), "expensive scopes stay closed");
    // The stopped line is marked in the program's document.
    assert_eq!(f.s.active_id(), doc);
    let mark = f.s.doc.plugin_regions_mapped(CURRENT_LINE_KEY);
    let buf = f.s.doc.view().buffer();
    assert_eq!(mark.len(), 1);
    assert_eq!(buf.line_of(mark[0].a), 2);
    assert_eq!(
        f.s.doc.plugin_region(CURRENT_LINE_KEY).unwrap().icon,
        "arrow"
    );
    let status = f.s.status_info().statuses;
    assert_eq!(status[DEBUG_STATUS_KEY], "Debug: paused (breakpoint)");
    assert!(f.s.win.debug_stopped && f.s.win.debug_active);
    // The call stack panel lines lead to their frames.
    let errors = f.s.panel_errors(f.s.find_output_panel(PANEL).unwrap());
    assert_eq!(errors.len(), 2);
    assert_eq!(errors[0].1.line, Some(3));

    // Variables: the scopes, then a structured value's children.
    f.s.run_command("debug_show_variables", &Value::Null);
    let reqs = f.s.take_shell_requests();
    let scopes = &reqs.iter().find(|(n, _)| n == "show_choices").unwrap().1;
    assert_eq!(scopes["items"][0]["label"], "Locals");
    let locals = scopes["items"][0]["args"].clone();
    f.s.run_command("debug_show_variables", &locals);
    let reqs = f.s.take_shell_requests();
    let vars = &reqs.iter().find(|(n, _)| n == "show_choices").unwrap().1;
    let obj = vars["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["label"].as_str().unwrap().starts_with("obj = "))
        .unwrap()
        .clone();
    assert_eq!(obj["command"], "debug_show_variables");
    f.s.run_command("debug_show_variables", &obj["args"]);
    f.until("the children", |s| {
        s.take_shell_requests()
            .iter()
            .any(|(n, a)| n == "show_choices" && a["title"] == "Locals › obj")
    });

    // The call stack picker.
    f.s.run_command("debug_show_stack", &Value::Null);
    let reqs = f.s.take_shell_requests();
    let stack = &reqs.iter().find(|(n, _)| n == "show_choices").unwrap().1;
    assert_eq!(stack["items"][1]["label"], "<module>");
    assert!(
        stack["items"][0]["detail"]
            .as_str()
            .unwrap()
            .ends_with("prog.txt:3")
    );

    // F10 steps over to the next line.
    assert_eq!(f.key("f10"), KeyOutcome::Ran);
    assert!(f.s.doc.plugin_region(CURRENT_LINE_KEY).is_none());
    f.until("the step", |s| {
        s.doc.plugin_region(CURRENT_LINE_KEY).is_some()
    });
    let mark = f.s.doc.plugin_regions_mapped(CURRENT_LINE_KEY);
    assert_eq!(f.s.doc.view().buffer().line_of(mark[0].a), 3);
    assert!(f.panel().contains("-- Paused (step), thread 1 --"));

    // F5 runs to the end.
    assert_eq!(f.key("f5"), KeyOutcome::Ran);
    f.until("the end", |s| s.debugger().state_name().is_none());
    let panel = f.panel();
    assert!(panel.contains("world"), "{panel}");
    assert!(panel.contains("[Debugging ended, exit code 0]"), "{panel}");
    assert!(f.s.doc.plugin_region(CURRENT_LINE_KEY).is_none());
    assert!(!f.s.status_info().statuses.contains_key(DEBUG_STATUS_KEY));
    assert!(!f.s.win.debug_active);
    // Breakpoints stay.
    assert_eq!(f.lines(), [2]);
}

#[test]
fn breakpoints_toggled_while_paused_reach_the_adapter_and_stop_ends_it() {
    let Some(py) = python() else {
        return;
    };
    let mut f = fx();
    f.user_prefs(&json!({
        "debug_adapters": {"fake": {"command": [py, fake_adapter()]}},
        "debugger_configurations": [{
            "name": "Entry", "type": "fake", "request": "launch",
            "program": "${file}", "stopOnEntry": true,
        }],
    }));
    f.s.run_command("debug_start", &json!({"index": 0}));
    f.until("the entry stop", |s| {
        s.debugger().state_name() == Some("stopped")
    });
    assert!(f.s.status_info().statuses[DEBUG_STATUS_KEY].contains("entry"));
    f.caret_line(3);
    f.key("f9");
    f.s.run_command("debug_continue", &Value::Null);
    f.until("the breakpoint", |s| {
        s.doc.plugin_region(CURRENT_LINE_KEY).is_some()
    });
    let mark = f.s.doc.plugin_regions_mapped(CURRENT_LINE_KEY);
    assert_eq!(f.s.doc.view().buffer().line_of(mark[0].a), 3);
    // Shift+F5 stops.
    assert_eq!(f.key("shift+f5"), KeyOutcome::Ran);
    f.until("the end", |s| s.debugger().state_name().is_none());
    assert!(f.panel().contains("[Debugging ended"));
    assert!(f.s.doc.plugin_region(CURRENT_LINE_KEY).is_none());
}
