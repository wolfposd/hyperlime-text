//! A child process speaking the protocol on its stdio.

use std::io::{self, BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use crate::{Peer, Wake};

/// A running plugin host: the child process and the [`Peer`] on its stdin /
/// stdout. Its stderr lines go to the `log` callback. Dropping it kills the
/// process.
pub struct HostProcess {
    /// The connection.
    pub peer: Peer,
    child: Child,
}

impl std::fmt::Debug for HostProcess {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostProcess")
            .field("pid", &self.child.id())
            .field("peer", &self.peer)
            .finish()
    }
}

impl HostProcess {
    /// Spawns `cmd` with piped stdio. `wake` runs after every message from
    /// the child; `log` gets every stderr line.
    pub fn spawn(
        mut cmd: Command,
        wake: Wake,
        log: Arc<dyn Fn(&str) + Send + Sync>,
    ) -> io::Result<HostProcess> {
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn()?;
        let (Some(stdin), Some(stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            let _ = child.kill();
            return Err(io::Error::other("child stdio not piped"));
        };
        thread::Builder::new()
            .name("hl-ipc-stderr".into())
            .spawn(move || {
                for line in BufReader::new(stderr).lines() {
                    let Ok(line) = line else { break };
                    log(&line);
                }
            })?;
        let peer = Peer::new(BufReader::new(stdout), stdin, wake);
        Ok(HostProcess { peer, child })
    }

    /// The child's process id.
    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// True while the child hasn't exited.
    pub fn is_running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    /// Waits up to `grace` for the child to exit on its own, then kills it.
    pub fn shutdown(&mut self, grace: Duration) {
        let deadline = Instant::now() + grace;
        while Instant::now() < deadline {
            if !self.is_running() {
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for HostProcess {
    fn drop(&mut self) {
        if self.is_running() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}
