//! Hyperlime: `hyperlime [FILE|DIR]...`.

// Release builds on Windows are GUI programs (no console window when
// started from Explorer); the `hlime` launcher (crate `hl-hlime`) is the
// console program for terminals.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod app_event;
mod commands;
mod completion_popup;
mod console;
mod context;
mod default_package;
mod dialogs;
mod document;
mod file_format;
mod files;
mod find_ops;
mod folder_watch;
mod frame;
mod ghost;
mod git;
mod headless;
mod highlight_worker;
mod hot_exit;
mod html_popup;
mod html_sheet;
mod input_panel;
mod instance;
mod keymap;
mod language;
mod mem_limit;
mod menu_model;
mod menus;
mod minimap;
mod mouse;
mod node_install;
mod package_control;
mod paths;
#[cfg(test)]
mod perf_bench;
mod phantoms;
mod plugins;
mod project;
mod python_install;
mod session;
mod shell;
mod sidebar_ops;
mod snapshot;
mod spell;
mod startup;
mod surface;
mod symbol_index;
mod tab_drag;
mod theme;
mod update;
mod window;
mod workspace;
mod wrap;

use std::path::PathBuf;

/// Set by the `hlime` launcher (crate `hl-hlime`) for the `hyperlime` it runs.
const LAUNCHER_ENV: &str = "HYPERLIME_CLI";

const USAGE: &str = "Usage: hyperlime [OPTIONS] [FILE[:LINE[:COLUMN]]|DIR|-]...

With an instance running, the arguments go to it (like `subl`).
  -n, --new-window   open in a new window
  -a, --add          add the folders to the current window
  -w, --wait         wait until the opened files are closed (for $EDITOR)
  -b, --background   do not bring the window to the front
  --project FILE     open a .sublime-project file
  --command 'CMD'    run a command, e.g. --command 'goto_line {\"line\": 3}'
  --max-memory SIZE  abort if the app uses more than SIZE (e.g. 8G, or off);
                     default HL_MAX_MEMORY, else half the RAM
  -                  read stdin into a new tab
  --version, --help
       hyperlime --snapshot OUT.png [--size WxH] [--scale N] [--folder DIR] [--commands JSON] [--settings JSON] [--type TEXT] [FILE...]";

fn main() {
    if let Err(e) = real_main() {
        eprintln!("hyperlime: {e}");
        std::process::exit(1);
    }
}

fn real_main() -> Result<(), String> {
    console::mark_start();
    let mut args = std::env::args().skip(1);
    let mut paths: Vec<PathBuf> = Vec::new();
    let mut folders: Vec<PathBuf> = Vec::new();
    let mut projects: Vec<PathBuf> = Vec::new();
    let mut snap: Option<PathBuf> = None;
    let mut size = (1000, 700);
    let mut scale = 2.0f32;
    let mut commands = Vec::new();
    let mut settings = serde_json::Map::new();
    let mut preedit = None;
    let mut type_text = None;
    let mut dump_session = false;
    let mut headless_edit = None;
    let mut req = instance::Request::default();
    let mut new_instance = false;
    let mut max_memory = None;
    let cwd = std::env::current_dir().unwrap_or_default();
    while let Some(a) = args.next() {
        let mut value = |name: &str| args.next().ok_or(format!("{name} needs a value"));
        match a.as_str() {
            "-h" | "--help" => {
                println!("{USAGE}");
                return Ok(());
            }
            "--version" => {
                println!("hyperlime {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            "--snapshot" => snap = Some(PathBuf::from(value("--snapshot")?)),
            "--size" => size = snapshot::parse_size(&value("--size")?)?,
            "--scale" => {
                scale = value("--scale")?.parse().map_err(|_| "bad --scale")?;
            }
            "--project" => projects.push(cwd.join(value("--project")?)),
            "-n" | "--new-window" => req.new_window = true,
            "-a" | "--add" => req.add = true,
            "-w" | "--wait" => req.wait = true,
            "-b" | "--background" => req.background = true,
            // Accepted for `subl` compatibility.
            "-s" | "--stay" | "--launch-or-new-window" => {}
            "--command" => req.command = Some(value("--command")?),
            "--max-memory" => {
                let v = value("--max-memory")?;
                mem_limit::parse_cap(&v)?;
                max_memory = Some(v);
            }
            // Hidden: start an app even when one is running (also what
            // `--wait` starts when none is).
            "--new-instance" => new_instance = true,
            "-" => {
                let mut text = String::new();
                std::io::Read::read_to_string(&mut std::io::stdin(), &mut text)
                    .map_err(|e| format!("reading stdin: {e}"))?;
                req.stdin = Some(text);
            }
            "--folder" => folders.push(app::path_arg(&value("--folder")?)),
            "--commands" => commands = snapshot::parse_commands(&value("--commands")?)?,
            "--settings" => settings = snapshot::parse_settings(&value("--settings")?)?,
            "--type" => type_text = Some(value("--type")?),
            // Hidden: render as if TEXT were being composed (for testing).
            "--preedit" => preedit = Some(value("--preedit")?),
            // Hidden: window-less hot exit checks, see `headless`.
            "--dump-session" => dump_session = true,
            "--headless-edit" => {
                headless_edit = Some(snapshot::parse_commands(&value("--headless-edit")?)?);
            }
            s if app_event::is_psn_arg(s) => {}
            s if s.starts_with('-') && s.len() > 1 => {
                return Err(format!("unknown option {s}\n{USAGE}"));
            }
            _ => {
                let f = instance::parse_file_arg(&a, &cwd);
                if f.path.is_dir() {
                    folders.push(f.path);
                } else if f.path.extension().is_some_and(|e| e == "sublime-project") {
                    projects.push(f.path);
                } else {
                    req.files.push(f);
                }
            }
        }
    }
    paths.extend(req.files.iter().map(|f| f.path.clone()));
    if let Some(out) = snap {
        return snapshot::run(snapshot::SnapshotArgs {
            out,
            size,
            scale,
            commands,
            settings,
            files: paths,
            folders,
            type_text,
            preedit,
        });
    }
    if dump_session || headless_edit.is_some() {
        let launch = startup::Launch::classify(&paths, &folders, &projects);
        if dump_session {
            return headless::dump(paths::DataDirs::from_env(), &launch);
        }
        if let Some(commands) = headless_edit {
            return headless::edit(paths::DataDirs::from_env(), &launch, &commands);
        }
    }
    req.folders = folders.clone();
    req.projects = projects.clone();
    // A running instance does it (`subl`).
    let local = paths::DataDirs::from_env().local();
    if !new_instance {
        match instance::send(&local, req.clone()) {
            instance::Sent::Done => return Ok(()),
            instance::Sent::Failed(e) => return Err(e),
            instance::Sent::NoInstance => {}
        }
        // Started by the `hlime` launcher, which waits for this process:
        // the app must run beside it, as for --wait.
        let from_launcher = std::env::var_os(LAUNCHER_ENV).is_some();
        if req.wait || from_launcher {
            // Waiting needs this process free: start the app beside it.
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            let mut cmd = std::process::Command::new(exe);
            cmd.arg("--new-instance");
            if let Some(max) = &max_memory {
                cmd.arg("--max-memory").arg(max);
            }
            cmd.env_remove(LAUNCHER_ENV)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            // Its own process group: closing the terminal leaves it running.
            #[cfg(unix)]
            std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
            cmd.spawn()
                .map_err(|e| format!("starting hyperlime: {e}"))?;
            if !instance::wait_for_instance(&local, std::time::Duration::from_secs(20)) {
                return Err("hyperlime did not start".into());
            }
            return match instance::send(&local, req) {
                instance::Sent::Failed(e) => Err(e),
                _ => Ok(()),
            };
        }
    }
    // This process is the app from here on: the cap applies to it.
    if let Some(max) = mem_limit::resolve(max_memory.as_deref())? {
        mem_limit::start(max);
    }
    let launch = startup::Launch::classify(&paths, &folders, &projects);
    // The last session always comes back (hot exit); the arguments are
    // opened on top of it, see `startup`.
    let session = session::Session::with_args(paths::DataDirs::from_env(), &[], &[], true)?;
    let restore = if session.persist_enabled() {
        hot_exit::read(session.dirs())
    } else {
        None
    };
    // Positions, stdin text and --command apply once the window exists.
    let first = (req.files.iter().any(|f| f.line.is_some())
        || req.stdin.is_some()
        || req.command.is_some())
    .then(|| instance::Request {
        folders: Vec::new(),
        projects: Vec::new(),
        new_window: false,
        add: false,
        wait: false,
        ..req
    });
    app::run(session, restore, launch, first);
    Ok(())
}
