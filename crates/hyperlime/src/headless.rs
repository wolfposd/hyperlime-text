//! Hidden window-less modes that run the real start-up and session saving
//! code, for end-to-end tests of hot exit:
//!
//! * `hyperlime --dump-session [FILE|DIR]...` restores the last session,
//!   applies the arguments like the app would, prints the resulting windows
//!   as JSON and exits;
//! * `hyperlime --headless-edit COMMANDS_JSON [FILE|DIR]...` does the same,
//!   runs the commands (`[["new_file"], ["insert", {"characters": "x"}]]`) in
//!   the focused window, waits for the debounced session save, prints
//!   `SAVED` and then idles until it is killed (the test kills it with
//!   SIGKILL, which gives it no chance to save on exit).
//!
//! Both honour `HYPERLIME_DATA_DIR`.

use std::time::{Duration, Instant};

use serde_json::Value;

use crate::hot_exit::{self, Autosaver, SessionFile};
use crate::paths::DataDirs;
use crate::session::{RunResult, Session};
use crate::shell::Shell;
use crate::startup::{self, Launch};

fn begin(
    dirs: &DataDirs,
    launch: &Launch,
) -> Result<(startup::Startup, Option<SessionFile>), String> {
    let session = Session::with_args(dirs.clone(), &[], &[], false)?;
    let restore = if session.persist_enabled() {
        hot_exit::read(dirs)
    } else {
        None
    };
    let baseline = restore.clone();
    Ok((startup::start(session, restore, launch), baseline))
}

/// `--dump-session`: prints the windows after start-up.
pub fn dump(dirs: DataDirs, launch: &Launch) -> Result<(), String> {
    let (st, _) = begin(&dirs, launch)?;
    println!("{}", startup::describe(&st));
    Ok(())
}

/// `--headless-edit`: see the module docs. Does not return.
pub fn edit(dirs: DataDirs, launch: &Launch, commands: &[(String, Value)]) -> Result<(), String> {
    let (st, baseline) = begin(&dirs, launch)?;
    let focused = st.focused;
    let mut shells: Vec<Shell> = st
        .windows
        .into_iter()
        .map(|w| {
            let mut s = Shell::new(w.session);
            s.resize((1000, 700), 1.0);
            s
        })
        .collect();
    for (name, args) in commands {
        match shells[focused].run_command(name, args) {
            RunResult::Ran => {}
            RunResult::Unimplemented => return Err(format!("unknown command {name}")),
            RunResult::Failed(e) => return Err(format!("{name}: {e}")),
        }
    }
    let mut saver = Autosaver::new(dirs, hot_exit::AUTOSAVE_INTERVAL, Instant::now());
    if let Some(b) = &baseline {
        saver.set_baseline(b);
    }
    saver.mark_changed(Instant::now());
    // The same loop the app runs: sleep to the deadline, snapshot, queue.
    loop {
        let now = Instant::now();
        if saver.due(now) {
            let windows = shells
                .iter_mut()
                .map(|s| s.capture_window(true))
                .collect::<Vec<_>>();
            let mut file = SessionFile::new(windows);
            file.focused = Some(focused);
            saver.save_if_changed(&file, now);
            saver.flush();
            println!("SAVED");
            break;
        }
        std::thread::sleep(saver.next_deadline().saturating_duration_since(now));
    }
    loop {
        std::thread::sleep(Duration::from_secs(3600));
    }
}
