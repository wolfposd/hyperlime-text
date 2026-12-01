//! End to end: the real binary builds a session with four new files, writes
//! it through the debounced background saver, is killed with SIGKILL (no quit
//! path, no destructors), and the next start restores it, with and without a
//! folder argument. Uses the hidden window-less `--headless-edit` and
//! `--dump-session` modes and a temporary data directory.

use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Command, Stdio};

use serde_json::Value;

const BIN: &str = env!("CARGO_BIN_EXE_hyperlime");

fn dump(data: &Path, args: &[&Path]) -> Value {
    let out = Command::new(BIN)
        .arg("--dump-session")
        .args(args)
        .env("HYPERLIME_DATA_DIR", data)
        .output()
        .expect("run");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("json")
}

fn texts(window: &Value) -> Vec<Option<String>> {
    window["groups"][0]["tabs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["text"].as_str().map(str::to_string))
        .collect()
}

#[test]
fn four_new_files_survive_sigkill_with_and_without_folder_argument() {
    let t = tempfile::tempdir().unwrap();
    let data = t.path().join("data");
    let proj = std::fs::canonicalize(t.path()).unwrap().join("proj");
    let other = std::fs::canonicalize(t.path()).unwrap().join("other");
    std::fs::create_dir_all(&proj).unwrap();
    std::fs::create_dir_all(&other).unwrap();

    let mut cmds = Vec::new();
    for word in ["alpha", "beta", "gamma", "delta"] {
        cmds.push(serde_json::json!(["new_file"]));
        cmds.push(serde_json::json!(["insert", {"characters": word}]));
    }
    let mut child = Command::new(BIN)
        .arg("--headless-edit")
        .arg(Value::Array(cmds).to_string())
        .arg(&proj)
        .env("HYPERLIME_DATA_DIR", &data)
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn");
    // Wait for the debounced save (about a second), then kill without mercy.
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert_eq!(line.trim(), "SAVED");
    child.kill().unwrap(); // SIGKILL on Unix
    child.wait().unwrap();

    let want: Vec<Option<String>> = ["alpha", "beta", "gamma", "delta"]
        .iter()
        .map(|s| Some(s.to_string()))
        .collect();
    let tabs_of = |w: &Value| {
        let mut v = texts(w);
        // The pristine first tab is replaced when the first file is created
        // or stays as an empty tab; only the typed ones matter.
        v.retain(Option::is_some);
        v
    };

    // Plain start.
    let d = dump(&data, &[]);
    assert_eq!(d["windows"].as_array().unwrap().len(), 1);
    assert_eq!(tabs_of(&d["windows"][0]), want);
    assert_eq!(d["windows"][0]["folders"][0], proj.to_str().unwrap());

    // Start with the same folder: the restored window is used.
    let d = dump(&data, &[&proj]);
    assert_eq!(d["windows"].as_array().unwrap().len(), 1);
    assert_eq!(tabs_of(&d["windows"][0]), want);

    // Start with another folder: restored window plus a new one.
    let d = dump(&data, &[&other]);
    assert_eq!(d["windows"].as_array().unwrap().len(), 2);
    assert_eq!(tabs_of(&d["windows"][0]), want);
    assert_eq!(d["windows"][1]["folders"][0], other.to_str().unwrap());
    assert_eq!(d["focused"], 1);
}
