//! End-to-end sessions against `tests/fixtures/fake_adapter.py` (a small
//! DAP server in Python), over stdio and TCP, plus client timeouts.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use hl_dap::{
    AdapterSpec, DapClient, DapError, DebugSession, DebugState, Incoming, LaunchConfig,
    SessionEvent, SourceBreakpoint,
};
use serde_json::{Value, json};

/// The Python interpreter, if there is one (`python3`, else `python`).
fn python() -> Option<String> {
    ["python3", "python"]
        .into_iter()
        .map(str::to_owned)
        .find(|p| {
            Command::new(p)
                .arg("--version")
                .output()
                .is_ok_and(|o| o.status.success())
        })
}

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake_adapter.py")
}

fn spec(py: &str) -> AdapterSpec {
    AdapterSpec {
        command: vec![py.to_owned(), fixture().to_string_lossy().into_owned()],
        ..Default::default()
    }
}

fn wake() -> hl_dap::Wake {
    Arc::new(|| {})
}

const PROGRAM: &str = "x = 1\nprint hello\ny = 2\nprint world\nz = 3\n";

fn program(dir: &Path) -> PathBuf {
    let p = dir.join("prog.txt");
    std::fs::write(&p, PROGRAM).unwrap();
    p
}

fn config(program: &Path, extra: Value) -> LaunchConfig {
    let mut v = json!({
        "name": "Fake",
        "type": "fake",
        "request": "launch",
        "program": program,
    });
    if let (Some(o), Some(e)) = (v.as_object_mut(), extra.as_object()) {
        o.extend(e.clone());
    }
    LaunchConfig::from_json(&v).unwrap()
}

fn bps(path: &Path, lines: &[i64]) -> BTreeMap<PathBuf, Vec<SourceBreakpoint>> {
    let list = lines
        .iter()
        .map(|&line| SourceBreakpoint {
            line,
            ..Default::default()
        })
        .collect();
    BTreeMap::from([(path.to_path_buf(), list)])
}

/// Every event seen, and how far [`until`] has looked.
#[derive(Debug, Default)]
struct Log {
    all: Vec<SessionEvent>,
    next: usize,
}

impl Log {
    fn iter(&self) -> std::slice::Iter<'_, SessionEvent> {
        self.all.iter()
    }
}

/// Polls until `done` holds for an event after the last one returned (all
/// events are kept in `seen`).
fn until(
    s: &mut DebugSession,
    seen: &mut Log,
    done: impl Fn(&SessionEvent) -> bool,
) -> SessionEvent {
    let end = Instant::now() + Duration::from_secs(20);
    loop {
        while seen.next < seen.all.len() {
            let e = &seen.all[seen.next];
            seen.next += 1;
            if done(e) {
                return e.clone();
            }
        }
        seen.all.extend(s.poll_wait(Duration::from_millis(50)));
        assert!(Instant::now() < end, "timed out; seen: {seen:#?}");
    }
}

fn output(seen: &Log) -> String {
    seen.iter()
        .filter_map(|e| match e {
            SessionEvent::Output { category, text } if category != "adapter" => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

#[test]
fn breakpoints_stack_variables_stepping_and_exit() {
    let Some(py) = python() else {
        eprintln!("no python: skipped");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let prog = program(dir.path());
    let mut s = DebugSession::start(
        &spec(&py),
        config(&prog, json!({"args": ["a", "b"]})),
        bps(&prog, &[3, 99]),
        wake(),
    )
    .unwrap();
    let mut seen = Log::default();
    let stop = until(&mut s, &mut seen, |e| {
        matches!(e, SessionEvent::Stopped { .. })
    });
    let SessionEvent::Stopped { reason, frames, .. } = stop else {
        unreachable!()
    };
    assert_eq!(reason, "breakpoint");
    assert_eq!(frames.len(), 2);
    assert_eq!(frames[0].line, 3);
    assert_eq!(frames[0].name, "main");
    assert_eq!(frames[0].path(), Some(prog.to_str().unwrap()));
    assert!(matches!(
        s.state(),
        DebugState::Stopped { thread_id: 1, .. }
    ));
    assert!(s.capabilities().supports_configuration_done_request);
    let out = output(&seen);
    assert!(out.contains("hello\n"), "{out}");
    assert!(out.contains("args: a b"), "{out}");
    assert!(!out.contains("world"), "{out}");
    // The adapter's stderr arrives as adapter output.
    let verdict = seen.iter().find_map(|e| match e {
        SessionEvent::Breakpoints { breakpoints, .. } => Some(breakpoints.clone()),
        _ => None,
    });
    let verdict = verdict.expect("setBreakpoints answered");
    assert!(verdict[0].verified);
    assert!(!verdict[1].verified);

    // The top frame's locals (Globals is expensive and not fetched).
    let vars = until(&mut s, &mut seen, |e| {
        matches!(e, SessionEvent::Variables { reference: 1, .. })
    });
    let SessionEvent::Variables { variables, .. } = vars else {
        unreachable!()
    };
    let names: Vec<&str> = variables.iter().map(|v| v.name.as_str()).collect();
    assert_eq!(names, ["x", "obj"]);
    assert_eq!(variables[0].value, "1");
    assert!(seen.iter().any(|e| matches!(
        e,
        SessionEvent::Scopes { frame_id: 1, scopes } if scopes.len() == 2
    )));
    assert!(
        !seen
            .iter()
            .any(|e| matches!(e, SessionEvent::Variables { reference: 3, .. }))
    );

    // Expanding a structured value.
    s.request_variables(2);
    let child = until(&mut s, &mut seen, |e| {
        matches!(e, SessionEvent::Variables { reference: 2, .. })
    });
    let SessionEvent::Variables { variables, .. } = child else {
        unreachable!()
    };
    assert_eq!(variables[1].value, "'two'");

    // Step over: the next line, with y assigned.
    s.step_over().unwrap();
    assert_eq!(s.state(), &DebugState::Running);
    let stop = until(&mut s, &mut seen, |e| {
        matches!(e, SessionEvent::Stopped { .. })
    });
    let SessionEvent::Stopped { reason, frames, .. } = stop else {
        unreachable!()
    };
    assert_eq!((reason.as_str(), frames[0].line), ("step", 4));
    assert!(s.continue_().is_ok());
    assert!(s.continue_().is_err(), "already running");
    let end = until(&mut s, &mut seen, |e| {
        matches!(e, SessionEvent::Terminated { .. })
    });
    assert_eq!(end, SessionEvent::Terminated { exit_code: Some(0) });
    assert!(output(&seen).contains("world\n"));
    assert!(s.is_terminated());
}

#[test]
fn breakpoints_added_while_running_are_sent() {
    let Some(py) = python() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let prog = program(dir.path());
    let mut s = DebugSession::start(
        &spec(&py),
        config(&prog, json!({"stopOnEntry": true})),
        BTreeMap::new(),
        wake(),
    )
    .unwrap();
    let mut seen = Log::default();
    let stop = until(&mut s, &mut seen, |e| {
        matches!(e, SessionEvent::Stopped { .. })
    });
    assert!(matches!(stop, SessionEvent::Stopped { ref reason, .. } if reason == "entry"));
    s.set_breakpoints(
        &prog,
        vec![SourceBreakpoint {
            line: 4,
            condition: Some("y == 2".into()),
            ..Default::default()
        }],
    );
    until(&mut s, &mut seen, |e| {
        matches!(e, SessionEvent::Breakpoints { .. })
    });
    s.continue_().unwrap();
    let stop = until(&mut s, &mut seen, |e| {
        matches!(e, SessionEvent::Stopped { .. })
    });
    let SessionEvent::Stopped { frames, .. } = stop else {
        unreachable!()
    };
    assert_eq!(frames[0].line, 4);
    // Stop while stopped: terminate, terminated, disconnect.
    s.stop();
    until(&mut s, &mut seen, |e| {
        matches!(e, SessionEvent::Terminated { .. })
    });
    assert!(s.is_terminated());
}

#[test]
fn a_failing_launch_ends_the_session_with_an_error() {
    let Some(py) = python() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing.txt");
    let mut s = DebugSession::start(
        &spec(&py),
        config(&missing, json!({})),
        BTreeMap::new(),
        wake(),
    )
    .unwrap();
    let mut seen = Log::default();
    until(&mut s, &mut seen, |e| {
        matches!(e, SessionEvent::Terminated { .. })
    });
    assert!(
        seen.iter().any(
            |e| matches!(e, SessionEvent::Error(m) if m.contains("launch failed: cannot read program"))
        ),
        "{seen:#?}"
    );
}

#[test]
fn an_adapter_that_cannot_start_is_an_error() {
    let r = DebugSession::start(
        &AdapterSpec {
            command: vec!["/nonexistent/hl-dap-adapter".into()],
            ..Default::default()
        },
        config(Path::new("x"), json!({})),
        BTreeMap::new(),
        wake(),
    );
    assert!(r.unwrap_err().contains("cannot run"));
}

#[test]
fn tcp_adapter_runs_to_the_end() {
    let Some(py) = python() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let prog = program(dir.path());
    // The port is only reserved by binding and releasing it, so something else
    // (on Windows, another test's ephemeral client socket) can grab it before
    // the adapter does. Retry with a fresh port rather than flaking.
    let mut attempt = 0;
    let mut s = loop {
        attempt += 1;
        let port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let spec = AdapterSpec::from_json(&json!({
            "command": [py, fixture(), "--port", port.to_string()],
            "connect": {"port": port},
        }))
        .unwrap();
        assert_eq!(spec.connect, Some(("127.0.0.1".into(), port)));
        match DebugSession::start(&spec, config(&prog, json!({})), BTreeMap::new(), wake()) {
            Ok(s) => break s,
            Err(e) if attempt < 3 => eprintln!("attempt {attempt} failed: {e}"),
            Err(e) => panic!("{e}"),
        }
    };
    let mut seen = Log::default();
    let end = until(&mut s, &mut seen, |e| {
        matches!(e, SessionEvent::Terminated { .. })
    });
    assert_eq!(end, SessionEvent::Terminated { exit_code: Some(0) });
    let out = output(&seen);
    assert!(out.contains("hello\n") && out.contains("world\n"), "{out}");
}

#[test]
fn unanswered_requests_time_out() {
    // A peer that reads nothing and says nothing.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let stream = std::net::TcpStream::connect(addr).unwrap();
    let (_peer, _) = listener.accept().unwrap();
    let reader = std::io::BufReader::new(stream.try_clone().unwrap());
    let mut c = DapClient::from_streams(reader, stream, wake());
    let seq = c
        .send_request_with("evaluate", json!({}), Some(Duration::from_millis(50)))
        .unwrap();
    assert_eq!(c.pending(), vec![(seq, "evaluate".to_owned())]);
    let got = c.next_timeout(Duration::from_secs(5));
    assert_eq!(
        got,
        Some(Incoming::Timeout {
            seq,
            command: "evaluate".into()
        })
    );
    assert!(c.pending().is_empty());
    assert_eq!(
        c.request_blocking("threads", Value::Null, Duration::from_millis(50)),
        Err(DapError::Timeout)
    );
}

#[test]
fn adapter_specs_are_read_from_settings() {
    let s = AdapterSpec::from_json(&json!({"command": "lldb-dap"})).unwrap();
    assert_eq!(s.command, ["lldb-dap"]);
    assert_eq!(s.connect, None);
    let s = AdapterSpec::from_json(&json!({"port": 5678, "env": {"A": "1", "N": 2}})).unwrap();
    assert!(s.command.is_empty());
    assert_eq!(s.connect, Some(("127.0.0.1".into(), 5678)));
    assert_eq!(s.env, [("A".into(), "1".into()), ("N".into(), "2".into())]);
    assert!(AdapterSpec::from_json(&json!({})).is_err());
    assert!(AdapterSpec::from_json(&json!({"command": [1]})).is_err());
    assert!(AdapterSpec::from_json(&json!({"connect": {"port": 70000}})).is_err());
}

/// Against the real debugpy adapter (`pip install debugpy`).
#[test]
#[ignore = "needs debugpy"]
fn debugpy_stops_at_a_breakpoint() {
    let py = python().expect("python");
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("script.py");
    std::fs::write(&script, "a = 1\nb = a + 1\nprint(b)\n").unwrap();
    let script = std::fs::canonicalize(&script).unwrap();
    let spec = AdapterSpec {
        command: vec![py, "-m".into(), "debugpy.adapter".into()],
        ..Default::default()
    };
    let cfg = LaunchConfig::from_json(&json!({
        "name": "Python", "type": "python", "request": "launch",
        "program": script, "console": "internalConsole", "justMyCode": true,
    }))
    .unwrap();
    let mut s = DebugSession::start(&spec, cfg, bps(&script, &[2]), wake()).unwrap();
    let mut seen = Log::default();
    let stop = until(&mut s, &mut seen, |e| {
        matches!(e, SessionEvent::Stopped { .. })
    });
    let SessionEvent::Stopped { frames, .. } = stop else {
        unreachable!()
    };
    assert_eq!(frames[0].line, 2);
    let vars = until(&mut s, &mut seen, |e| {
        matches!(e, SessionEvent::Variables { .. })
    });
    let SessionEvent::Variables { variables, .. } = vars else {
        unreachable!()
    };
    assert!(variables.iter().any(|v| v.name == "a" && v.value == "1"));
    s.continue_().unwrap();
    until(&mut s, &mut seen, |e| {
        matches!(e, SessionEvent::Terminated { .. })
    });
    assert!(output(&seen).contains('2'));
}
