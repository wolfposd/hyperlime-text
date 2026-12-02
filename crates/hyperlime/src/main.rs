//! Hyperlime: `hyperlime [FILE|DIR]...`.

mod app;
mod app_event;
mod commands;
mod completion_popup;
mod context;
mod default_package;
mod document;
mod file_format;
mod files;
mod find_ops;
mod frame;
mod ghost;
mod git;
mod headless;
mod highlight_worker;
mod hot_exit;
mod html_popup;
mod html_sheet;
mod input_panel;
mod keymap;
mod language;
mod menu_model;
mod menus;
mod minimap;
mod mouse;
mod paths;
#[cfg(test)]
mod perf_bench;
mod phantoms;
mod plugins;
mod project;
mod session;
mod shell;
mod sidebar_ops;
mod snapshot;
mod startup;
mod symbol_index;
mod tab_drag;
mod theme;
mod window;
mod workspace;
mod wrap;

use std::path::PathBuf;

const USAGE: &str = "Usage: hyperlime [--project FILE.sublime-project] [FILE|DIR]...\n       hyperlime --snapshot OUT.png [--size WxH] [--scale N] [--folder DIR] [--commands JSON] [--settings JSON] [--type TEXT] [FILE...]";

fn main() {
    if let Err(e) = real_main() {
        eprintln!("hyperlime: {e}");
        std::process::exit(1);
    }
}

fn real_main() -> Result<(), String> {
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
            "--project" => projects.push(app::path_arg(&value("--project")?)),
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
            s if s.starts_with("--") => return Err(format!("unknown option {s}\n{USAGE}")),
            _ => paths.push(app::path_arg(&a)),
        }
    }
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
    let launch = startup::Launch::classify(&paths, &folders, &projects);
    if dump_session {
        return headless::dump(paths::DataDirs::from_env(), &launch);
    }
    if let Some(commands) = headless_edit {
        return headless::edit(paths::DataDirs::from_env(), &launch, &commands);
    }
    // The last session always comes back (hot exit); the arguments are
    // opened on top of it, see `startup`.
    let session = session::Session::with_args(paths::DataDirs::from_env(), &[], &[], true)?;
    let restore = if session.persist_enabled() {
        hot_exit::read(session.dirs())
    } else {
        None
    };
    app::run(session, restore, launch);
    Ok(())
}
