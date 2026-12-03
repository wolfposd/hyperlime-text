//! One running instance per data directory, and the `subl`-compatible
//! command line on top of it.
//!
//! The running app listens on a local endpoint in its `Local` folder: a
//! Unix domain socket (`instance.sock`, protected by the folder's
//! permissions) or, on Windows, a TCP port on 127.0.0.1 with a random
//! token (`instance.json`), since std has no named pipes. Running
//! `hyperlime ARGS` (or the binary installed as `subl`) while an instance
//! runs sends the arguments there instead of starting a second app.
//!
//! # Protocol
//!
//! One JSON object per line. The client sends a [`Request`]; the app
//! answers `{"ok": true}` once it opened everything, or `{"error": ...}`.
//! With `wait` the connection stays open until every tab the request
//! opened (or, with none, the window it used) is closed; then the app sends
//! `{"closed": true}` and the client exits. That makes
//! `hyperlime --wait` usable as `$EDITOR` / `GIT_EDITOR`.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender};
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// A file to open, with an optional 1-based position.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileArg {
    /// The file (absolute).
    pub path: PathBuf,
    /// 1-based line, if given (`file:12`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    /// 1-based column, if given (`file:12:4`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub col: Option<usize>,
}

/// What the command line asks of the running app.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    /// The Windows token (empty elsewhere).
    #[serde(default)]
    pub token: String,
    /// Files to open.
    #[serde(default)]
    pub files: Vec<FileArg>,
    /// Folders to open (in a new window unless `add`).
    #[serde(default)]
    pub folders: Vec<PathBuf>,
    /// `.sublime-project` files to open.
    #[serde(default)]
    pub projects: Vec<PathBuf>,
    /// `-n`: open in a new window.
    #[serde(default)]
    pub new_window: bool,
    /// `-a`: add the folders to the current window.
    #[serde(default)]
    pub add: bool,
    /// `-w`: answer only once the opened tabs are closed.
    #[serde(default)]
    pub wait: bool,
    /// `-b`: do not bring the window to the front.
    #[serde(default)]
    pub background: bool,
    /// `--command 'name {args}'`: run a command in the window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// `-`: text read from stdin, opened in a new tab.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stdin: Option<String>,
}

/// Splits `file:line[:col]` when the plain name is not an existing file
/// but the part before the numbers is (or the numbers are clearly a
/// position). `cwd` makes the path absolute.
pub fn parse_file_arg(arg: &str, cwd: &Path) -> FileArg {
    let abs = |p: &str| {
        let p = Path::new(p);
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            cwd.join(p)
        }
    };
    let whole = abs(arg);
    if whole.exists() {
        return FileArg {
            path: whole,
            ..FileArg::default()
        };
    }
    let num = |s: &str| s.parse::<usize>().ok().filter(|n| *n > 0);
    let parts: Vec<&str> = arg.rsplitn(3, ':').collect();
    match parts.as_slice() {
        [c, l, p] if num(l).is_some() && num(c).is_some() && !p.is_empty() => FileArg {
            path: abs(p),
            line: num(l),
            col: num(c),
        },
        [l, p, ..] if num(l).is_some() && !p.is_empty() => {
            // `file:12` (parts = [12, rest...]): rejoin what rsplitn split.
            let path = &arg[..arg.len() - l.len() - 1];
            FileArg {
                path: abs(path),
                line: num(l),
                col: None,
            }
        }
        _ => FileArg {
            path: whole,
            ..FileArg::default()
        },
    }
}

// ---- endpoint ---------------------------------------------------------------

/// The Unix socket path of the instance for `local` (the data `Local`
/// folder).
#[cfg(unix)]
pub fn socket_path(local: &Path) -> PathBuf {
    local.join("instance.sock")
}

/// The Windows endpoint file (`{"port", "token"}`).
#[cfg_attr(unix, allow(dead_code))]
pub fn endpoint_file(local: &Path) -> PathBuf {
    local.join("instance.json")
}

#[cfg_attr(unix, allow(dead_code))]
#[derive(Serialize, Deserialize)]
struct Endpoint {
    port: u16,
    token: String,
}

#[cfg_attr(unix, allow(dead_code))]
fn random_token() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut out = String::new();
    for i in 0..4u64 {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u64(i);
        h.write_u128(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos()),
        );
        out.push_str(&format!("{:016x}", h.finish()));
    }
    out
}

/// A stream to the running instance.
trait Stream: std::io::Read + Write + Send {}
impl<T: std::io::Read + Write + Send> Stream for T {}

/// Connects to the instance of `local`, if one is running. Returns the
/// stream and the token to send.
fn connect(local: &Path) -> Option<(Box<dyn Stream>, String)> {
    #[cfg(unix)]
    {
        let s = std::os::unix::net::UnixStream::connect(socket_path(local)).ok()?;
        Some((Box::new(s), String::new()))
    }
    #[cfg(not(unix))]
    {
        let text = std::fs::read_to_string(endpoint_file(local)).ok()?;
        let ep: Endpoint = serde_json::from_str(&text).ok()?;
        let s = std::net::TcpStream::connect_timeout(
            &std::net::SocketAddr::from(([127, 0, 0, 1], ep.port)),
            Duration::from_millis(500),
        )
        .ok()?;
        Some((Box::new(s), ep.token))
    }
}

/// What the app tells a waiting client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    /// Everything was opened.
    Opened,
    /// Opening failed.
    Error(String),
    /// The waited-for tabs were closed.
    Closed,
}

/// The outcome of [`send`].
#[derive(Debug, PartialEq, Eq)]
pub enum Sent {
    /// No instance is running.
    NoInstance,
    /// The instance did it (and, with `wait`, the tabs were closed).
    Done,
    /// The instance reported a problem.
    Failed(String),
}

/// Sends `req` to the instance of `local`. With `req.wait`, blocks until
/// the app reports the tabs closed (or the connection drops: the app quit).
pub fn send(local: &Path, mut req: Request) -> Sent {
    let Some((mut stream, token)) = connect(local) else {
        return Sent::NoInstance;
    };
    req.token = token;
    let Ok(line) = serde_json::to_string(&req) else {
        return Sent::Failed("cannot encode the request".into());
    };
    if writeln!(stream, "{line}")
        .and_then(|()| stream.flush())
        .is_err()
    {
        return Sent::NoInstance;
    }
    let mut reader = BufReader::new(stream);
    let mut opened = false;
    loop {
        let mut buf = String::new();
        match reader.read_line(&mut buf) {
            Ok(0) | Err(_) => {
                // The app went away: done waiting (or it never answered).
                return if opened || req.wait {
                    Sent::Done
                } else {
                    Sent::Failed("the running instance did not answer".into())
                };
            }
            Ok(_) => {}
        }
        let v: serde_json::Value = serde_json::from_str(buf.trim()).unwrap_or_default();
        if let Some(e) = v.get("error").and_then(|e| e.as_str()) {
            return Sent::Failed(e.to_owned());
        }
        if v.get("closed").is_some() {
            return Sent::Done;
        }
        if v.get("ok").is_some() {
            opened = true;
            if !req.wait {
                return Sent::Done;
            }
        }
    }
}

/// Waits up to `timeout` for an instance of `local` to start listening.
pub fn wait_for_instance(local: &Path, timeout: Duration) -> bool {
    let end = std::time::Instant::now() + timeout;
    while std::time::Instant::now() < end {
        if connect(local).is_some() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    false
}

// ---- server -----------------------------------------------------------------

/// A request that reached the app, with the channel for its answers (the
/// connection thread writes them to the client).
#[derive(Debug)]
pub struct Incoming {
    /// The request.
    pub request: Request,
    /// Where the answers go.
    pub reply: Sender<Answer>,
}

/// Listens for requests (see the [module docs](self)). Dropping it stops
/// listening and removes the endpoint file.
#[derive(Debug)]
pub struct Server {
    path: PathBuf,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

impl Server {
    /// Starts listening for the data folder `local`; each request is handed
    /// to `deliver` (on a connection thread). `None` if another instance
    /// already listens there or the endpoint cannot be created.
    pub fn start(
        local: &Path,
        deliver: impl Fn(Incoming) + Send + Sync + 'static,
    ) -> Option<Server> {
        std::fs::create_dir_all(local).ok()?;
        let deliver = std::sync::Arc::new(deliver);
        #[cfg(unix)]
        {
            let path = socket_path(local);
            if connect(local).is_some() {
                return None; // someone is listening
            }
            let _ = std::fs::remove_file(&path); // a stale socket
            let listener = std::os::unix::net::UnixListener::bind(&path).ok()?;
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
            }
            std::thread::Builder::new()
                .name("hl-instance".into())
                .spawn(move || {
                    for s in listener.incoming().flatten() {
                        let d = deliver.clone();
                        let _ = std::thread::Builder::new()
                            .name("hl-instance-conn".into())
                            .spawn(move || serve(Box::new(s), "", &*d));
                    }
                })
                .ok()?;
            Some(Server { path })
        }
        #[cfg(not(unix))]
        {
            if connect(local).is_some() {
                return None;
            }
            let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).ok()?;
            let port = listener.local_addr().ok()?.port();
            let token = random_token();
            let path = endpoint_file(local);
            let ep = serde_json::to_string(&Endpoint {
                port,
                token: token.clone(),
            })
            .ok()?;
            std::fs::write(&path, ep).ok()?;
            std::thread::Builder::new()
                .name("hl-instance".into())
                .spawn(move || {
                    for s in listener.incoming().flatten() {
                        let d = deliver.clone();
                        let t = token.clone();
                        let _ = std::thread::Builder::new()
                            .name("hl-instance-conn".into())
                            .spawn(move || serve(Box::new(s), &t, &*d));
                    }
                })
                .ok()?;
            Some(Server { path })
        }
    }
}

/// One connection: read the request, hand it over, relay the answers.
fn serve(stream: Box<dyn Stream>, token: &str, deliver: &(dyn Fn(Incoming) + Send + Sync)) {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    if reader.read_line(&mut line).is_err() {
        return;
    }
    let mut stream = reader.into_inner();
    let mut answer = |v: serde_json::Value| {
        let _ = writeln!(stream, "{v}");
        let _ = stream.flush();
    };
    let request: Request = match serde_json::from_str(line.trim()) {
        Ok(r) => r,
        Err(e) => {
            answer(serde_json::json!({"error": format!("bad request: {e}")}));
            return;
        }
    };
    if request.token != token {
        answer(serde_json::json!({"error": "bad token"}));
        return;
    }
    let (tx, rx): (Sender<Answer>, Receiver<Answer>) = std::sync::mpsc::channel();
    deliver(Incoming { request, reply: tx });
    // Relay until the app drops the sender (done) or reports the end.
    while let Ok(a) = rx.recv() {
        match a {
            Answer::Opened => answer(serde_json::json!({"ok": true})),
            Answer::Error(e) => {
                answer(serde_json::json!({ "error": e }));
                return;
            }
            Answer::Closed => {
                answer(serde_json::json!({"closed": true}));
                return;
            }
        }
    }
}

// ---- waiting ----------------------------------------------------------------

/// One `--wait` request: its tabs (`(window key, tab)`), its window, and
/// where to answer.
type Wait = (Vec<(u64, u64)>, Option<u64>, Sender<Answer>);

/// The `--wait` requests in progress: each waits for a set of tabs
/// (`(window key, tab)`), or for a window when it opened none.
#[derive(Debug, Default)]
pub struct Waits {
    pending: Vec<Wait>,
}

impl Waits {
    /// Waits for `tabs` (or, if empty, for `window` to close).
    pub fn add(&mut self, tabs: Vec<(u64, u64)>, window: Option<u64>, reply: Sender<Answer>) {
        self.pending.push((tabs, window, reply));
    }

    /// True if nothing is waited for.
    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    /// Answers the requests whose tabs are all gone: `tab_open(window,
    /// tab)` and `window_open(window)` tell what still exists.
    pub fn check(
        &mut self,
        tab_open: impl Fn(u64, u64) -> bool,
        window_open: impl Fn(u64) -> bool,
    ) {
        self.pending.retain(|(tabs, window, reply)| {
            let done = if tabs.is_empty() {
                window.is_none_or(|w| !window_open(w))
            } else {
                tabs.iter().all(|&(w, t)| !tab_open(w, t))
            };
            if done {
                let _ = reply.send(Answer::Closed);
            }
            !done
        });
    }
}

#[cfg(test)]
mod tests;
