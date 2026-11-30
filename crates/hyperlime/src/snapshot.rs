//! Headless snapshot mode: `hyperlime --snapshot OUT.png [--size WxH]
//! [--scale N] [--commands JSON] [--settings JSON] [--preedit TEXT] FILE`. Uses the same layout code as the window.

use std::io::BufWriter;
use std::path::PathBuf;

use hl_render::headless::{HeadlessRenderer, RgbaImage};
use serde_json::{Map, Value};

use crate::frame::Preedit;
use crate::paths::DataDirs;
use crate::session::{RunResult, Session};
use crate::wrap::RendererLayout;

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
    /// File to open.
    pub file: Option<PathBuf>,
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

/// Run the commands on the session's document and render it. `None` if no
/// GPU is available.
pub fn render(session: &mut Session, args: &SnapshotArgs) -> Result<Option<RgbaImage>, String> {
    let mut hr = HeadlessRenderer::new();
    if let Some(vs) = session.doc.settings().cloned() {
        for (k, v) in &args.settings {
            vs.set(k, v.clone());
        }
    }
    session.sync_settings();
    let font = session.font().clone();
    let size = (
        (args.size.0 as f32 * args.scale) as u32,
        (args.size.1 as f32 * args.scale) as u32,
    );
    for (name, a) in &args.commands {
        let wrapped = session.doc.view().settings().word_wrap;
        let native = hl_view::COMMAND_NAMES.contains(&name.as_str());
        match hr.as_mut() {
            // Word wrap: motion needs the real row layout. The headless
            // renderer cannot be shared with the registry, so these run on
            // the document directly (no macro recording or last_command).
            Some(hr) if wrapped && native && name != "toggle_setting" && name != "set_setting" => {
                let lines = session.doc.view().buffer().line_count();
                let cols = session.doc.view().settings().wrap_width;
                let mut layout =
                    RendererLayout::new(hr.renderer(), &font, size, args.scale, lines, cols);
                match session.doc.run_command_with_layout(name, a, &mut layout) {
                    hl_view::CommandResult::Error(e) => return Err(format!("{name}: {e}")),
                    hl_view::CommandResult::Unknown => {
                        return Err(format!("unknown command {name}"));
                    }
                    _ => {}
                }
            }
            _ => match session.run_command(name, a) {
                RunResult::Ran => {}
                RunResult::Unimplemented => return Err(format!("unknown command {name}")),
                RunResult::Failed(e) => return Err(format!("{name}: {e}")),
            },
        }
    }
    let font = session.font().clone();
    let colors = session.doc.colors();
    let doc = &mut session.doc;
    let Some(mut hr) = hr else {
        return Ok(None);
    };
    // Whole text underlined, the IME cursor after its last char.
    doc.set_preedit(
        args.preedit
            .as_deref()
            .and_then(|t| Preedit::from_ime(t, Some((t.len(), t.len())))),
    );
    let mut scroll = (0.0, 0.0);
    // The first layout tells the worker which lines are visible; wait for
    // them (the only place that blocks on the highlighter), then lay out again.
    let mut frame = doc.layout(
        size,
        args.scale,
        &font,
        &colors,
        &mut scroll,
        true,
        hr.renderer(),
    );
    if doc.wait_highlighted() {
        frame = doc.layout(
            size,
            args.scale,
            &font,
            &colors,
            &mut scroll,
            true,
            hr.renderer(),
        );
    }
    Ok(Some(hr.render(&frame)))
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
    let mut session = Session::new(dirs, args.file.as_deref(), false)?;
    let img = render(&mut session, args)?.ok_or("no GPU adapter available")?;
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
        let mut session = Session::new(DataDirs::at(t.path()), None, false).unwrap();
        let args = SnapshotArgs {
            out: PathBuf::new(),
            size: (200, 100),
            scale: 1.0,
            commands: vec![("insert".into(), serde_json::json!({"characters": "hi"}))],
            settings: serde_json::Map::new(),
            file: None,
            preedit: None,
        };
        match render(&mut session, &args).unwrap() {
            Some(img) => assert_eq!((img.width, img.height), (200, 100)),
            None => eprintln!("no GPU, skipping"),
        }
    }
}
