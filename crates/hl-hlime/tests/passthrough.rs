//! The real `hlime` binary against a stand-in `hyperlime` script.
#![cfg(unix)]

use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Stdio};

#[test]
fn arguments_streams_and_exit_code_pass_through() {
    let t = tempfile::tempdir().unwrap();
    let fake = t.path().join("hyperlime");
    let out = t.path().join("out.txt");
    std::fs::write(
        &fake,
        format!(
            "#!/bin/sh\nprintf '%s|' \"$@\" > '{0}'\necho \"cli=$HYPERLIME_CLI\" >> '{0}'\ncat >> '{0}'\nexit 3\n",
            out.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_hlime"))
        .args(["-w", "file with space.txt:3"])
        .env("HYPERLIME_BIN", &fake)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"piped").unwrap();
    let status = child.wait().unwrap();
    assert_eq!(status.code(), Some(3));
    assert_eq!(
        std::fs::read_to_string(&out).unwrap(),
        "-w|file with space.txt:3|cli=1\npiped"
    );
}

#[test]
fn a_missing_hyperlime_is_reported() {
    let out = Command::new(env!("CARGO_BIN_EXE_hlime"))
        .env("HYPERLIME_BIN", "/nonexistent/hyperlime")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(126));
    assert!(String::from_utf8_lossy(&out.stderr).contains("cannot run"));
}
