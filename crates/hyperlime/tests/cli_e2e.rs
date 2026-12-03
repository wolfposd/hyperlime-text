//! The `subl`-style command line against a running instance: the real
//! binary connects to a stand-in instance (a Unix socket in the data
//! folder's `Local`) and sends its request; with `--wait` it exits only
//! when told the tabs were closed.

#![cfg(unix)]

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;

const BIN: &str = env!("CARGO_BIN_EXE_hyperlime");

#[test]
fn forwards_to_the_running_instance_and_waits() {
    let t = tempfile::tempdir().unwrap();
    let data = t.path().join("data");
    let local = data.join("Local");
    std::fs::create_dir_all(&local).unwrap();
    // Canonical: the client resolves relative paths against its current
    // directory, which the OS reports symlink-free (`/var` is a symlink to
    // `/private/var` on macOS).
    let work = std::fs::canonicalize(t.path()).unwrap().join("work");
    std::fs::create_dir_all(work.join("dir")).unwrap();
    std::fs::write(work.join("a.txt"), "a\n").unwrap();
    let listener = UnixListener::bind(local.join("instance.sock")).unwrap();

    // Plain forward: the client exits after {"ok": true}.
    let mut child = Command::new(BIN)
        .args(["-n", "a.txt:12:3", "dir", "-"])
        .current_dir(&work)
        .env("HYPERLIME_DATA_DIR", &data)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"from stdin")
        .unwrap();
    let (stream, _) = listener.accept().unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let req: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(req["new_window"], Value::Bool(true));
    assert_eq!(
        req["files"][0]["path"].as_str().unwrap(),
        work.join("a.txt").to_str().unwrap()
    );
    assert_eq!(req["files"][0]["line"], 12);
    assert_eq!(req["files"][0]["col"], 3);
    assert_eq!(
        req["folders"][0].as_str().unwrap(),
        work.join("dir").to_str().unwrap()
    );
    assert_eq!(req["stdin"], "from stdin");
    let mut w = stream;
    writeln!(w, "{{\"ok\": true}}").unwrap();
    assert!(child.wait().unwrap().success());

    // --wait: still running after "ok", done after "closed".
    let mut child = Command::new(BIN)
        .args(["--wait", "a.txt"])
        .current_dir(&work)
        .env("HYPERLIME_DATA_DIR", &data)
        .spawn()
        .unwrap();
    let (stream, _) = listener.accept().unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let req: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(req["wait"], Value::Bool(true));
    let mut w = stream;
    writeln!(w, "{{\"ok\": true}}").unwrap();
    std::thread::sleep(Duration::from_millis(300));
    assert!(child.try_wait().unwrap().is_none(), "still waiting");
    writeln!(w, "{{\"closed\": true}}").unwrap();
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(st) = child.try_wait().unwrap() {
            assert!(st.success());
            break;
        }
        assert!(Instant::now() < end, "client did not exit after closed");
        std::thread::sleep(Duration::from_millis(20));
    }

    // An error from the instance fails the client.
    let child = Command::new(BIN)
        .args(["a.txt"])
        .current_dir(&work)
        .env("HYPERLIME_DATA_DIR", &data)
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let (stream, _) = listener.accept().unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let mut w = stream;
    writeln!(w, "{{\"error\": \"no window\"}}").unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("no window"));
}
