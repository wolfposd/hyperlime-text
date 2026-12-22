//! Headless snapshot mode: `hyperlime --snapshot OUT.png [--size WxH]
//! [--scale N] [--folder DIR] [--commands JSON] [--settings JSON] [--type TEXT]
//! [--preedit TEXT] [FILE...]`. Renders the whole window (sidebar, tabs,
//! editor, panels, status bar) with the same shell as the real window.
//!
//! Three environment variables serve debugging plugins: `HL_SNAPSHOT_PLUGINS=1`
//! starts the Python host (use `HYPERLIME_DATA_DIR` for a data folder with the
//! packages), so `--commands` can run plugin commands and the console is
//! printed to stderr; `HL_SNAPSHOT_SCROLL=x,y,dy` wheels over a window point
//! after the commands (negative `dy` scrolls down); `HL_SNAPSHOT_KEYS=a,b`
//! presses keys (`super+minus`) before that and prints the font size after each.

use std::io::BufWriter;
use std::path::PathBuf;

use hl_render::headless::{HeadlessUi, RgbaImage};
use serde_json::{Map, Value};

use crate::frame::Preedit;
use crate::paths::DataDirs;
use crate::session::{RunResult, Session};
use crate::shell::Shell;

/// Parsed snapshot options.
#[derive(Debug)]
pub struct SnapshotArgs {
    /// Output PNG path.
    pub out: PathBuf,
    /// Logical size in points.
    pub size: (u32, u32),
    /// Device pixel ratio.
    pub scale: f32,
    /// Commands to run before rendering.
    pub commands: Vec<(String, Value)>,
    /// View-local settings applied before the commands (`--settings`).
    pub settings: Map<String, Value>,
    /// Files to open in tabs.
    pub files: Vec<PathBuf>,
    /// Folders to open in the sidebar.
    pub folders: Vec<PathBuf>,
    /// Text typed into the focused widget after the commands (`--type`).
    pub type_text: Option<String>,
    /// Render as if this text were being composed at the caret(s).
    pub preedit: Option<String>,
}

/// Parse `[["name", {args}], ...]`.
pub fn parse_commands(json: &str) -> Result<Vec<(String, Value)>, String> {
    let v: Value = serde_json::from_str(json).map_err(|e| format!("bad --commands: {e}"))?;
    let arr = v.as_array().ok_or("--commands must be a JSON array")?;
    arr.iter()
        .map(|c| {
            let name = c
                .get(0)
                .and_then(Value::as_str)
                .ok_or("each command is [name, args]")?;
            Ok((name.to_string(), c.get(1).cloned().unwrap_or(Value::Null)))
        })
        .collect()
}

/// Parse the `--settings` JSON object.
pub fn parse_settings(json: &str) -> Result<Map<String, Value>, String> {
    match serde_json::from_str(json).map_err(|e| format!("bad --settings: {e}"))? {
        Value::Object(m) => Ok(m),
        _ => Err("--settings must be a JSON object".into()),
    }
}

/// Parse `WxH`.
pub fn parse_size(s: &str) -> Result<(u32, u32), String> {
    let (w, h) = s.split_once('x').ok_or("--size must be WxH")?;
    Ok((
        w.parse().map_err(|_| "bad width")?,
        h.parse().map_err(|_| "bad height")?,
    ))
}

/// Run the commands on the session and render the whole window (UI and
/// embedded editor). `None` if no GPU is available.
pub fn render(session: Session, args: &SnapshotArgs) -> Result<Option<RgbaImage>, String> {
    let Some(mut hu) = HeadlessUi::new() else {
        return Ok(None);
    };
    let mut shell = Shell::new(session);
    shell.set_gfx(hu.ui_shared(), hu.editor_shared());
    let size = (
        (args.size.0 as f32 * args.scale) as u32,
        (args.size.1 as f32 * args.scale) as u32,
    );
    shell.resize(size, args.scale);
    if let Some(vs) = shell.session.doc.settings().cloned() {
        for (k, v) in &args.settings {
            vs.set(k, v.clone());
        }
    }
    shell.session.sync_settings();
    let plugins = start_plugins(&mut shell);
    for (name, a) in &args.commands {
        match shell.run_command(name, a) {
            RunResult::Ran => {}
            RunResult::Unimplemented => {
                let Some(host) = &plugins else {
                    return Err(format!("unknown command {name}"));
                };
                let key = shell.session.key();
                let doc = shell.session.active_id();
                // The host registers its commands while it starts up.
                let started = std::time::Instant::now();
                let mut ran = false;
                while !ran && started.elapsed() < std::time::Duration::from_secs(15) {
                    let mut ws = SnapWs(&mut shell);
                    ran = host
                        .borrow_mut()
                        .run_command(&mut ws, key, Some(doc), name, a);
                    if !ran {
                        host.borrow_mut().poll(&mut ws);
                        std::thread::sleep(std::time::Duration::from_millis(50));
                    }
                }
                if !ran {
                    dump_console();
                    return Err(format!("unknown command {name}"));
                }
                settle_plugins(host, &mut shell);
            }
            RunResult::Failed(e) => return Err(format!("{name}: {e}")),
        }
    }
    if let Some(host) = &plugins {
        settle_plugins(host, &mut shell);
    }
    // `HL_SNAPSHOT_KEYS=super+minus,super+0` presses keys (the keymap's
    // spelling) after the commands, and prints the font size after each.
    if let Some(keys) = std::env::var("HL_SNAPSHOT_KEYS")
        .ok()
        .filter(|s| !s.is_empty())
    {
        for k in keys.split(',') {
            let Ok(press) = hl_keymap::KeyPress::parse(k.trim(), shell.session.platform()) else {
                return Err(format!("bad key {k}"));
            };
            shell.paint_blocking();
            // A plain character key types its character, as a keyboard does.
            let text = match press.key {
                hl_keymap::Key::Char(c) if !press.mods.ctrl && !press.mods.super_ => {
                    Some(c.to_string())
                }
                _ => None,
            };
            let used = shell.key(press, text.as_deref());
            if let Some(host) = &plugins {
                settle_plugins(host, &mut shell);
            }
            shell.paint_blocking();
            eprintln!("key {k}: used={used} font={}", shell.session.font().size_pt);
        }
    }
    // `HL_SNAPSHOT_SCROLL=x,y,dy` wheels over (x, y) (negative `dy` scrolls
    // down), to see what a scroll does to a preview or panel.
    if let Some(s) = std::env::var("HL_SNAPSHOT_SCROLL")
        .ok()
        .filter(|s| !s.is_empty())
    {
        let n: Vec<f32> = s.split(',').filter_map(|v| v.trim().parse().ok()).collect();
        if let [x, y, dy] = n[..] {
            shell.paint_blocking();
            shell.scroll(x * args.scale, y * args.scale, 0.0, dy * args.scale);
            if let Some(host) = &plugins {
                shell.paint_blocking();
                settle_plugins(host, &mut shell);
            }
        }
    }
    if let Some(t) = &args.type_text {
        shell.type_text(t);
    }
    if plugins.is_some() {
        dump_console();
    }
    // Background work (find in files, builds) finishes before the picture is taken.
    while shell.session.busy() {
        shell.poll_background();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    // Whole text underlined, the IME cursor after its last char.
    shell.set_ime_preedit(
        args.preedit
            .as_deref()
            .and_then(|t| Preedit::from_ime(t, Some((t.len(), t.len())))),
    );
    let list = shell.paint_blocking();
    let clear = shell.clear_color();
    let editors = shell.editor_frames();
    Ok(Some(hu.render_embeddings(&list, size, clear, &editors)))
}

/// A one-window workspace over the snapshot's shell, for the plugin host.
struct SnapWs<'a>(&'a mut Shell);

impl crate::plugins::Workspace for SnapWs<'_> {
    fn shell(&mut self, key: u64) -> Option<&mut Shell> {
        (key == self.0.session.key()).then_some(&mut *self.0)
    }
    fn window_keys(&self) -> Vec<u64> {
        vec![self.0.session.key()]
    }
    fn session(&mut self, key: u64) -> Option<&mut Session> {
        (key == self.0.session.key()).then_some(&mut self.0.session)
    }
    fn session_ref(&self, key: u64) -> Option<&Session> {
        (key == self.0.session.key()).then_some(&self.0.session)
    }
    fn run_command(&mut self, key: u64, name: &str, args: &Value) {
        if key == self.0.session.key() {
            self.0.run_command(name, args);
        }
    }
}

/// Starts the Python plugin host when `HL_SNAPSHOT_PLUGINS` is set, so a
/// snapshot can run plugin commands (`--commands '[["mdglance_open_side_by_side"]]'`)
/// and show what they draw. Without it plugin commands are "unknown".
fn start_plugins(shell: &mut Shell) -> Option<crate::plugins::HostRef> {
    std::env::var_os("HL_SNAPSHOT_PLUGINS").filter(|v| !v.is_empty())?;
    let dirs = shell.session.dirs().clone();
    let prefs = shell.session.settings_store().load_settings("Preferences");
    let (legacy, modern) = crate::plugins::choose_interpreters(
        &prefs.get_str("python_interpreter", ""),
        &prefs.get_str("python_interpreter_modern", ""),
        &dirs.local(),
    );
    let mut host =
        crate::plugins::PluginHost::with_modern(dirs, legacy, modern, std::sync::Arc::new(|| {}));
    host.start(&mut SnapWs(shell));
    let host: crate::plugins::HostRef = std::rc::Rc::new(std::cell::RefCell::new(host));
    shell.session.set_plugin_host(host.clone());
    // `plugin_loaded` and the first timers.
    settle_plugins(&host, shell);
    Some(host)
}

/// Serves the host until it has been quiet for a while (or a few seconds
/// passed): what a plugin does with `set_timeout` and threads lands first.
fn settle_plugins(host: &crate::plugins::HostRef, shell: &mut Shell) {
    let started = std::time::Instant::now();
    let mut quiet = 0;
    while quiet < 100 && started.elapsed() < std::time::Duration::from_secs(8) {
        let before = shell.session.active_id();
        {
            let mut ws = SnapWs(shell);
            let mut h = host.borrow_mut();
            h.poll(&mut ws);
            h.after_input(&mut ws);
        }
        for (name, a, doc) in shell.session.take_unknown_commands() {
            let key = shell.session.key();
            let mut ws = SnapWs(shell);
            host.borrow_mut()
                .run_command(&mut ws, key, Some(doc), &name, &a);
            quiet = 0;
        }
        shell.poll_background();
        quiet = if before == shell.session.active_id() {
            quiet + 1
        } else {
            0
        };
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
}

/// What the plugins logged (tracebacks included), for whoever debugs.
fn dump_console() {
    for line in crate::console::since(0).0 {
        eprintln!("console: {line}");
    }
}

/// Entry point of the snapshot mode. Uses a throwaway data directory
/// (`HYPERLIME_DATA_DIR` if set), never the user's.
pub fn run(args: SnapshotArgs) -> Result<(), String> {
    let (dirs, temp) = match std::env::var_os(crate::paths::DATA_DIR_ENV).filter(|v| !v.is_empty())
    {
        Some(d) => (DataDirs::at(d), None),
        None => {
            let t = std::env::temp_dir().join(format!("hyperlime-snapshot-{}", std::process::id()));
            (DataDirs::at(&t), Some(t))
        }
    };
    let result = run_in(&args, dirs);
    if let Some(t) = temp {
        let _ = std::fs::remove_dir_all(t);
    }
    result
}

fn run_in(args: &SnapshotArgs, dirs: DataDirs) -> Result<(), String> {
    let session = Session::with_args(dirs, &args.files, &args.folders, false)?;
    let img = render(session, args)?.ok_or("no GPU adapter available")?;
    let file = BufWriter::new(std::fs::File::create(&args.out).map_err(|e| e.to_string())?);
    let mut enc = png::Encoder::new(file, img.width, img.height);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header()
        .and_then(|mut w| w.write_image_data(&img.data))
        .map_err(|e| e.to_string())?;
    println!(
        "wrote {} ({}x{})",
        args.out.display(),
        img.width,
        img.height
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_args() {
        assert_eq!(parse_size("800x600").unwrap(), (800, 600));
        assert!(parse_size("800").is_err());
        let c = parse_commands(r#"[["move",{"by":"lines"}],["undo"]]"#).unwrap();
        assert_eq!(c.len(), 2);
        assert_eq!(c[1].1, Value::Null);
        assert!(parse_commands("{}").is_err());
    }

    #[test]
    fn parses_settings() {
        let m = parse_settings(r#"{"word_wrap": true}"#).unwrap();
        assert_eq!(m["word_wrap"], true);
        assert!(parse_settings("[]").is_err());
    }

    #[test]
    fn renders_if_gpu() {
        let t = tempfile::tempdir().unwrap();
        let session = Session::new(DataDirs::at(t.path()), None, false).unwrap();
        let args = SnapshotArgs {
            out: PathBuf::new(),
            size: (400, 200),
            scale: 1.0,
            commands: vec![("insert".into(), serde_json::json!({"characters": "hi"}))],
            settings: serde_json::Map::new(),
            files: Vec::new(),
            folders: Vec::new(),
            type_text: None,
            preedit: None,
        };
        match render(session, &args).unwrap() {
            Some(img) => assert_eq!((img.width, img.height), (400, 200)),
            None => eprintln!("no GPU, skipping"),
        }
    }
}
