//! Running build systems as child processes.
//!
//! [`BuildRunner::start`] expands the build system's variables with the given
//! [`BuildContext`], spawns the process and streams its stdout and stderr
//! lines (decoded as UTF-8, lossy) as [`BuildEvent::Output`] through a
//! channel; when the process exits and both pipes are drained, a
//! [`BuildEvent::Finished`] with the exit code and elapsed time is sent.
//! [`BuildHandle::cancel`] kills the process and, where the platform allows
//! without `unsafe`, its whole process tree.
//!
//! Command construction follows Sublime's rules: `shell_cmd` runs through
//! `/bin/sh -c` (or `cmd.exe /C` on Windows) and wins over `cmd`; `cmd` runs
//! directly unless `"shell": true`, in which case the arguments are joined
//! with spaces and run through the shell. `env` entries are merged over the
//! inherited environment, and `path` is prepended to the inherited `PATH`.

use crate::expand::BuildContext;
use crate::system::BuildSystem;
use crate::{Error, Result};
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// One event from a running build.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BuildEvent {
    /// One line of stdout or stderr (without the trailing newline).
    Output(String),
    /// The process exited and all output has been delivered. `exit_code` is
    /// `None` when the process was killed by a signal, and always after
    /// [`BuildHandle::cancel`] (whatever the killed shell reported: it may
    /// see its child die first and exit with 128 + signal, or 1 on Windows).
    Finished {
        /// The exit code, if the process exited normally.
        exit_code: Option<i32>,
        /// Wall-clock time from spawn to exit.
        elapsed: Duration,
    },
    /// The process could not be waited on (I/O error on the pipes).
    Error(String),
}

/// Spawns build systems. Currently stateless; exists so callers write
/// `BuildRunner::start(&system, &ctx)`.
#[derive(Clone, Copy, Debug, Default)]
pub struct BuildRunner;

impl BuildRunner {
    /// Starts `system` with variables expanded from `ctx` and returns a
    /// handle whose [`BuildHandle::events`] channel yields the output.
    pub fn start(system: &BuildSystem, ctx: &BuildContext) -> Result<BuildHandle> {
        let sys = system.expanded(ctx);
        let mut command = build_command(&sys)?;
        for (key, value) in &sys.env {
            command.env(key, value);
        }
        if !sys.env.iter().any(|(k, _)| k.eq_ignore_ascii_case("PATH")) || sys.path.is_some() {
            // `path` goes before the inherited PATH. Built by hand because
            // `env::join_paths` rejects entries that already contain the
            // separator (the inherited PATH always does).
            let inherited = std::env::var_os("PATH").unwrap_or_default();
            let home = std::env::var_os("HOME").map(PathBuf::from);
            let inherited = with_tool_dirs(inherited, home.as_deref());
            let mut joined = OsString::from(sys.path.as_deref().unwrap_or(""));
            if !joined.is_empty() && !inherited.is_empty() {
                joined.push(PATH_SEPARATOR);
            }
            joined.push(&inherited);
            command.env("PATH", joined);
        }
        if let Some(dir) = &sys.working_dir {
            command.current_dir(plain_dir(dir));
        }
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let child = command.spawn()?;
        let child = Arc::new(Mutex::new(child));
        let (tx, rx) = std::sync::mpsc::channel::<BuildEvent>();
        let started = Instant::now();

        let (stdout, stderr) = {
            let mut c = child.lock().expect("child lock is not poisoned");
            (c.stdout.take(), c.stderr.take())
        };
        let mut readers: Vec<JoinHandle<()>> = Vec::new();
        let pipes: [Option<Box<dyn Read + Send>>; 2] = [
            stdout.map(|p| Box::new(p) as Box<dyn Read + Send>),
            stderr.map(|p| Box::new(p) as Box<dyn Read + Send>),
        ];
        for pipe in pipes.into_iter().flatten() {
            let tx = tx.clone();
            readers.push(std::thread::spawn(move || stream_lines(pipe, tx)));
        }
        let monitor_tx = tx.clone();
        drop(tx);

        let finished = Arc::new(AtomicBool::new(false));
        let cancelled = Arc::new(AtomicBool::new(false));
        let monitor = {
            let child = Arc::clone(&child);
            let finished = Arc::clone(&finished);
            let cancelled = Arc::clone(&cancelled);
            std::thread::spawn(move || {
                // Poll try_wait so the child mutex is never held across a
                // blocking wait; that would stop cancel() from locking it.
                let result: std::result::Result<ExitStatus, std::io::Error> = loop {
                    let attempt = child.lock().expect("child lock is not poisoned").try_wait();
                    match attempt {
                        Ok(Some(status)) => break Ok(status),
                        Ok(None) => std::thread::sleep(Duration::from_millis(5)),
                        Err(e) => break Err(e),
                    }
                };
                for reader in readers {
                    let _ = reader.join();
                }
                finished.store(true, Ordering::SeqCst);
                match result {
                    Ok(status) => {
                        // A cancelled build has no exit code, also when the
                        // shell outlived its killed child and exited itself.
                        let exit_code = if cancelled.load(Ordering::SeqCst) {
                            None
                        } else {
                            status.code()
                        };
                        let _ = monitor_tx.send(BuildEvent::Finished {
                            exit_code,
                            elapsed: started.elapsed(),
                        });
                    }
                    Err(e) => {
                        let _ = monitor_tx.send(BuildEvent::Error(format!(
                            "failed to wait on build process: {e}"
                        )));
                        let _ = monitor_tx.send(BuildEvent::Finished {
                            exit_code: None,
                            elapsed: started.elapsed(),
                        });
                    }
                }
            })
        };

        Ok(BuildHandle {
            child,
            rx,
            started,
            finished,
            cancelled,
            monitor: Some(monitor),
        })
    }
}

/// A running build process.
#[derive(Debug)]
pub struct BuildHandle {
    child: Arc<Mutex<Child>>,
    rx: Receiver<BuildEvent>,
    started: Instant,
    finished: Arc<AtomicBool>,
    /// Set by [`BuildHandle::cancel`] before killing.
    cancelled: Arc<AtomicBool>,
    monitor: Option<JoinHandle<()>>,
}

impl BuildHandle {
    /// The channel carrying this build's events.
    pub fn events(&self) -> &Receiver<BuildEvent> {
        &self.rx
    }

    /// Receives the next event, blocking. The channel also supports
    /// `try_recv` and `recv_timeout` through [`BuildHandle::events`].
    pub fn recv(&self) -> std::result::Result<BuildEvent, RecvError> {
        self.rx.recv()
    }

    /// The process id of the spawned child.
    pub fn id(&self) -> u32 {
        self.child.lock().map(|c| c.id()).unwrap_or(0)
    }

    /// When the process was spawned.
    pub fn started(&self) -> Instant {
        self.started
    }

    /// Whether the process has exited and all output has been delivered.
    pub fn is_finished(&self) -> bool {
        self.finished.load(Ordering::SeqCst)
    }

    /// Kills the build process and, where possible without `unsafe`, its
    /// whole process tree (via `pgrep`/`kill` on Unix, `taskkill /T` on
    /// Windows). Best effort: failures are ignored. A killed process still
    /// produces a [`BuildEvent::Finished`] with `exit_code: None`.
    pub fn cancel(&mut self) {
        self.cancelled.store(true, Ordering::SeqCst);
        kill_tree_best_effort(self.id());
        if let Ok(mut c) = self.child.lock() {
            let _ = c.kill();
        }
    }
}

impl Drop for BuildHandle {
    fn drop(&mut self) {
        if !self.is_finished() {
            kill_tree_best_effort(self.id());
            if let Ok(mut c) = self.child.lock() {
                let _ = c.kill();
            }
        }
        if let Some(monitor) = self.monitor.take() {
            let _ = monitor.join();
        }
    }
}

const PATH_SEPARATOR: &str = if cfg!(windows) { ";" } else { ":" };

/// `path` followed by the usual tool folders that exist and are not on it.
/// An app started from the Dock or a desktop menu does not get the PATH of
/// the user's shell, so `mvn` or `cargo` would not be found.
fn with_tool_dirs(path: OsString, home: Option<&Path>) -> OsString {
    if cfg!(windows) {
        return path;
    }
    let system = ["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from);
    let own = [
        ".local/bin",
        ".cargo/bin",
        ".sdkman/candidates/java/current/bin",
        ".sdkman/candidates/maven/current/bin",
    ]
    .into_iter()
    .filter_map(|d| home.map(|h| h.join(d)));
    let known: Vec<PathBuf> = std::env::split_paths(&path).collect();
    let mut out = path;
    for dir in system.into_iter().chain(own) {
        if !known.contains(&dir) && dir.is_dir() {
            if !out.is_empty() {
                out.push(PATH_SEPARATOR);
            }
            out.push(dir);
        }
    }
    out
}

/// `dir` without the `\\?\` of a canonical Windows path: `cmd.exe` cannot
/// run in such a folder.
fn plain_dir(dir: &str) -> &str {
    match dir.strip_prefix(r"\\?\") {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => rest,
        _ => dir,
    }
}

/// Builds the `Command` for an (already expanded) build system.
fn build_command(sys: &BuildSystem) -> Result<Command> {
    if let Some(shell_cmd) = &sys.shell_cmd {
        return Ok(shell_command(shell_cmd));
    }
    if let Some(cmd) = &sys.cmd {
        if cmd.is_empty() {
            return Err(Error::NoCommand);
        }
        if sys.shell.unwrap_or(false) {
            return Ok(shell_command(&cmd.join(" ")));
        }
        let mut command = Command::new(&cmd[0]);
        command.args(&cmd[1..]);
        return Ok(command);
    }
    Err(Error::NoCommand)
}

/// A command line run through the system shell.
fn shell_command(script: &str) -> Command {
    let mut command = if cfg!(windows) {
        let mut c = Command::new("cmd.exe");
        c.args(["/C", script]);
        c
    } else {
        let mut c = Command::new("/bin/sh");
        c.args(["-c", script]);
        c
    };
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

/// Reads lines from a pipe and forwards them as [`BuildEvent::Output`].
fn stream_lines(reader: impl Read, tx: Sender<BuildEvent>) {
    let mut reader = BufReader::new(reader);
    let mut buf: Vec<u8> = Vec::new();
    loop {
        buf.clear();
        match reader.read_until(b'\n', &mut buf) {
            Ok(0) => break,
            Ok(_) => {
                let mut line = String::from_utf8_lossy(&buf).into_owned();
                while line.ends_with('\n') || line.ends_with('\r') {
                    line.pop();
                }
                if tx.send(BuildEvent::Output(line)).is_err() {
                    break;
                }
            }
            Err(_) => break,
        }
    }
}

/// Best-effort kill of `pid` and all its descendants, without `unsafe`.
fn kill_tree_best_effort(pid: u32) {
    if cfg!(windows) {
        let _ = Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .status();
        return;
    }
    // Collect descendants while the parent is still alive (pgrep -P), then
    // SIGKILL them. The parent itself is killed by the caller.
    let mut stack = vec![pid];
    let mut descendants: Vec<u32> = Vec::new();
    while let Some(p) = stack.pop() {
        if let Ok(out) = Command::new("pgrep").arg("-P").arg(p.to_string()).output() {
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                if let Ok(child) = line.trim().parse::<u32>()
                    && !descendants.contains(&child)
                {
                    descendants.push(child);
                    stack.push(child);
                }
            }
        }
    }
    for child in descendants {
        let _ = Command::new("kill")
            .arg("-KILL")
            .arg(child.to_string())
            .status();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn tool_folders_follow_the_inherited_path() {
        let home = tempfile::tempdir().unwrap();
        let cargo = home.path().join(".cargo/bin");
        std::fs::create_dir_all(&cargo).unwrap();
        let path = with_tool_dirs("/usr/bin".into(), Some(home.path()));
        let dirs: Vec<PathBuf> = std::env::split_paths(&path).collect();
        assert_eq!(dirs[0], Path::new("/usr/bin"));
        assert_eq!(dirs.contains(&cargo), !cfg!(windows));
        // Folders that do not exist stay out, and nothing is added twice.
        assert!(!dirs.contains(&home.path().join(".local/bin")));
        assert_eq!(with_tool_dirs(path.clone(), Some(home.path())), path);
    }

    #[test]
    fn a_canonical_windows_folder_loses_its_prefix() {
        assert_eq!(plain_dir(r"\\?\C:\p"), r"C:\p");
        assert_eq!(plain_dir(r"\\?\UNC\s\p"), r"\\?\UNC\s\p");
        assert_eq!(plain_dir("/home/p"), "/home/p");
    }

    fn ctx() -> BuildContext {
        BuildContext {
            file: Some(PathBuf::from("/tmp/proj/src/hello.py")),
            folder: Some(PathBuf::from("/tmp/proj")),
            ..Default::default()
        }
    }

    fn system(value: serde_json::Value) -> BuildSystem {
        BuildSystem::from_value(&value).unwrap()
    }

    /// Collects events until Finished/Error, failing the test on timeout.
    fn collect(handle: &BuildHandle) -> Vec<BuildEvent> {
        let mut events = Vec::new();
        loop {
            let ev = handle
                .events()
                .recv_timeout(Duration::from_secs(10))
                .expect("build finished in time");
            let done = matches!(ev, BuildEvent::Finished { .. } | BuildEvent::Error(_));
            events.push(ev);
            if done {
                break;
            }
        }
        events
    }

    fn outputs(events: &[BuildEvent]) -> Vec<&str> {
        events
            .iter()
            .filter_map(|e| match e {
                BuildEvent::Output(l) => Some(l.as_str()),
                _ => None,
            })
            .collect()
    }

    fn last_finished(events: &[BuildEvent]) -> (Option<i32>, Duration) {
        match events.last().expect("at least one event") {
            BuildEvent::Finished { exit_code, elapsed } => (*exit_code, *elapsed),
            other => panic!("expected Finished, got {other:?}"),
        }
    }

    #[test]
    fn runs_shell_cmd_and_streams_output() {
        let sys = system(json!({ "shell_cmd": "echo hello-build" }));
        let handle = BuildRunner::start(&sys, &ctx()).unwrap();
        let events = collect(&handle);
        assert_eq!(outputs(&events), vec!["hello-build"]);
        let (code, elapsed) = last_finished(&events);
        assert_eq!(code, Some(0));
        assert!(elapsed < Duration::from_secs(5));
    }

    #[test]
    fn runs_cmd_array_directly() {
        let cmd = if cfg!(windows) {
            vec!["cmd.exe", "/C", "echo direct"]
        } else {
            vec!["echo", "direct"]
        };
        let sys = system(json!({ "cmd": cmd }));
        let handle = BuildRunner::start(&sys, &ctx()).unwrap();
        let events = collect(&handle);
        assert_eq!(outputs(&events), vec!["direct"]);
        assert_eq!(last_finished(&events).0, Some(0));
    }

    #[test]
    fn shell_cmd_wins_over_cmd() {
        let sys = system(json!({ "cmd": ["echo", "ignored"], "shell_cmd": "echo chosen" }));
        let handle = BuildRunner::start(&sys, &ctx()).unwrap();
        let events = collect(&handle);
        assert_eq!(outputs(&events), vec!["chosen"]);
    }

    #[test]
    fn shell_true_joins_cmd_through_the_shell() {
        // A shell metacharacter in the joined command line only takes effect
        // when a shell interprets it.
        let arg = if cfg!(windows) {
            "one&echo two"
        } else {
            "one;echo two"
        };
        let sys = system(json!({ "cmd": ["echo", arg], "shell": true }));
        let handle = BuildRunner::start(&sys, &ctx()).unwrap();
        let events = collect(&handle);
        assert_eq!(outputs(&events), vec!["one", "two"]);

        // Without "shell": true the same arguments are passed directly and
        // the metacharacter stays literal.
        let sys = system(json!({ "cmd": ["echo", arg] }));
        let handle = BuildRunner::start(&sys, &ctx()).unwrap();
        let events = collect(&handle);
        assert_eq!(outputs(&events), vec![arg]);
    }

    #[test]
    fn failing_command_reports_exit_code() {
        let sys = system(json!({ "shell_cmd": "exit 3" }));
        let handle = BuildRunner::start(&sys, &ctx()).unwrap();
        let events = collect(&handle);
        assert_eq!(last_finished(&events).0, Some(3));
    }

    #[test]
    fn streams_stderr_too() {
        let script = if cfg!(windows) {
            "echo out & echo err 1>&2"
        } else {
            "echo out; echo err 1>&2"
        };
        let sys = system(json!({ "shell_cmd": script }));
        let handle = BuildRunner::start(&sys, &ctx()).unwrap();
        let events = collect(&handle);
        // cmd's `echo` keeps the space before `&`/`1>&2`, so compare
        // right-trimmed lines.
        let mut lines: Vec<&str> = outputs(&events).iter().map(|l| l.trim_end()).collect();
        lines.sort_unstable();
        assert_eq!(lines, vec!["err", "out"]);
    }

    #[test]
    fn expands_variables_in_the_command() {
        let sys = system(json!({ "shell_cmd": "echo $file_name" }));
        let handle = BuildRunner::start(&sys, &ctx()).unwrap();
        let events = collect(&handle);
        assert_eq!(outputs(&events), vec!["hello.py"]);
    }

    #[test]
    fn merges_env_over_inherited() {
        // NB: `$VAR` in the command would be expanded by us (to "") — env vars
        // are read by the child process itself, so ask the process for them.
        let var = "HL_BUILD_TEST";
        let script = if cfg!(windows) {
            format!("set {var}")
        } else {
            format!("printenv {var}")
        };
        let sys = system(json!({
            "shell_cmd": script,
            "env": { var: "xyzzy" },
        }));
        let handle = BuildRunner::start(&sys, &ctx()).unwrap();
        let events = collect(&handle);
        let out = outputs(&events);
        assert_eq!(out.len(), 1);
        assert!(out[0].contains("xyzzy"), "got {}", out[0]);
    }

    #[test]
    fn prepends_path_to_inherited_path() {
        let script = if cfg!(windows) {
            "set PATH"
        } else {
            "printenv PATH"
        };
        let sys = system(json!({ "shell_cmd": script, "path": "/opt/hl/bin" }));
        let handle = BuildRunner::start(&sys, &ctx()).unwrap();
        let events = collect(&handle);
        let out = outputs(&events);
        // cmd may append an empty line after `set PATH`; join before checking.
        let joined = out.join("\n");
        assert!(
            joined.contains("/opt/hl/bin"),
            "custom path missing from PATH: {joined}"
        );
    }

    #[test]
    fn runs_in_working_dir() {
        let dir = tempfile::tempdir().unwrap();
        let script = if cfg!(windows) { "cd" } else { "pwd" };
        let sys = system(json!({
            "shell_cmd": script,
            "working_dir": dir.path().to_string_lossy().into_owned(),
        }));
        let handle = BuildRunner::start(&sys, &ctx()).unwrap();
        let events = collect(&handle);
        let out = outputs(&events);
        assert_eq!(out.len(), 1);
        let got = std::path::Path::new(out[0].trim()).canonicalize().unwrap();
        assert_eq!(got, dir.path().canonicalize().unwrap());
    }

    #[test]
    fn cancel_kills_a_long_running_process() {
        let script = if cfg!(windows) {
            "ping -n 10 127.0.0.1 > nul"
        } else {
            "sleep 10"
        };
        let sys = system(json!({ "shell_cmd": script }));
        let mut handle = BuildRunner::start(&sys, &ctx()).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        handle.cancel();
        let events = collect(&handle);
        let (code, elapsed) = last_finished(&events);
        // A cancelled build has no exit code on every platform, however the
        // shell ended (killed, or exiting 137 / 1 after its child died).
        assert_eq!(code, None, "cancelled build exit code");
        assert!(
            elapsed < Duration::from_secs(5),
            "cancel took too long: {elapsed:?}"
        );
        assert!(handle.is_finished());
    }

    #[test]
    fn missing_command_is_an_error() {
        let sys = system(json!({ "name": "Empty" }));
        assert!(matches!(
            BuildRunner::start(&sys, &ctx()),
            Err(Error::NoCommand)
        ));
    }

    #[test]
    fn missing_working_dir_is_an_io_error() {
        let sys = system(json!({
            "shell_cmd": "echo hi",
            "working_dir": "/definitely/not/a/real/dir/anywhere",
        }));
        assert!(matches!(
            BuildRunner::start(&sys, &ctx()),
            Err(Error::Io(_))
        ));
    }

    #[test]
    fn recv_blocks_for_events() {
        let sys = system(json!({ "shell_cmd": "echo via-recv" }));
        let handle = BuildRunner::start(&sys, &ctx()).unwrap();
        let ev = handle.recv().expect("event available");
        assert!(matches!(ev, BuildEvent::Output(ref l) if l == "via-recv"));
    }
}
