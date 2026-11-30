//! Hyperlime: `hyperlime [FILE]`.

mod app;
mod app_event;
mod document;
mod frame;
mod highlight_worker;
mod keymap;
mod mouse;
#[cfg(test)]
mod perf_bench;
mod snapshot;
mod wrap;

use std::path::PathBuf;
use std::sync::Arc;

use hl_syntax::{ColorScheme, Syntaxes};

const USAGE: &str = "Usage: hyperlime [FILE]\n       hyperlime --snapshot OUT.png [--size WxH] [--scale N] [--commands JSON] FILE";

fn main() {
    if let Err(e) = real_main() {
        eprintln!("hyperlime: {e}");
        std::process::exit(1);
    }
}

fn real_main() -> Result<(), String> {
    let mut args = std::env::args().skip(1);
    let mut file: Option<PathBuf> = None;
    let mut snap: Option<PathBuf> = None;
    let mut size = (1000, 700);
    let mut scale = 2.0f32;
    let mut commands = Vec::new();
    let mut preedit = None;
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
            "--commands" => commands = snapshot::parse_commands(&value("--commands")?)?,
            // Hidden: render as if TEXT were being composed (for testing).
            "--preedit" => preedit = Some(value("--preedit")?),
            s if app_event::is_psn_arg(s) => {}
            s if s.starts_with("--") => return Err(format!("unknown option {s}\n{USAGE}")),
            _ if file.is_none() => file = Some(app::path_arg(&a)),
            _ => return Err(format!("too many arguments\n{USAGE}")),
        }
    }
    if let Some(out) = snap {
        return snapshot::run(snapshot::SnapshotArgs {
            out,
            size,
            scale,
            commands,
            file,
            preedit,
        });
    }
    let syntaxes = Arc::new(Syntaxes::with_defaults());
    let scheme = ColorScheme::default_dark();
    let doc = match file {
        Some(p) => {
            app_event::log(&format!("open {}", p.display()));
            document::Document::open(&p, syntaxes, scheme)
                .map_err(|e| format!("{}: {e}", p.display()))?
        }
        None => document::Document::untitled(syntaxes, scheme),
    };
    app::run(doc);
    Ok(())
}
