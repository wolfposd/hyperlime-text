//! Headless snapshot mode: `hyperlime --snapshot OUT.png [--size WxH]
//! [--scale N] [--commands JSON] [--preedit TEXT] FILE`. Uses the same layout code as the window.

use std::io::BufWriter;
use std::path::PathBuf;
use std::sync::Arc;

use hl_render::FontConfig;
use hl_render::headless::{HeadlessRenderer, RgbaImage};
use hl_syntax::{ColorScheme, Syntaxes};
use hl_view::CommandResult;
use serde_json::Value;

use crate::document::Document;
use crate::frame::Preedit;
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

/// Parse `WxH`.
pub fn parse_size(s: &str) -> Result<(u32, u32), String> {
    let (w, h) = s.split_once('x').ok_or("--size must be WxH")?;
    Ok((
        w.parse().map_err(|_| "bad width")?,
        h.parse().map_err(|_| "bad height")?,
    ))
}

/// Run the commands on `doc` and render it. `None` if no GPU is available.
pub fn render(doc: &mut Document, args: &SnapshotArgs) -> Result<Option<RgbaImage>, String> {
    let mut hr = HeadlessRenderer::new();
    let font = FontConfig::default();
    let colors = doc.colors();
    let size = (
        (args.size.0 as f32 * args.scale) as u32,
        (args.size.1 as f32 * args.scale) as u32,
    );
    for (name, a) in &args.commands {
        let res = match hr.as_mut() {
            // Word wrap: motion needs the real row layout.
            Some(hr) if doc.view().settings().word_wrap => {
                let lines = doc.view().buffer().line_count();
                let cols = doc.view().settings().wrap_width;
                let mut layout =
                    RendererLayout::new(hr.renderer(), &font, size, args.scale, lines, cols);
                doc.run_command_with_layout(name, a, &mut layout)
            }
            _ => doc.run_command(name, a),
        };
        match res {
            CommandResult::Handled | CommandResult::Clipboard(_) => {}
            CommandResult::Unknown => return Err(format!("unknown command {name}")),
            CommandResult::Error(e) => return Err(format!("{name}: {e}")),
        }
    }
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

/// Entry point of the snapshot mode.
pub fn run(args: SnapshotArgs) -> Result<(), String> {
    let syntaxes = Arc::new(Syntaxes::with_defaults());
    let scheme = ColorScheme::default_dark();
    let mut doc = match &args.file {
        Some(p) => {
            Document::open(p, syntaxes, scheme).map_err(|e| format!("{}: {e}", p.display()))?
        }
        None => Document::untitled(syntaxes, scheme),
    };
    let img = render(&mut doc, &args)?.ok_or("no GPU adapter available")?;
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
    fn renders_if_gpu() {
        let mut doc = Document::untitled(
            Arc::new(Syntaxes::with_defaults()),
            ColorScheme::default_dark(),
        );
        let args = SnapshotArgs {
            out: PathBuf::new(),
            size: (200, 100),
            scale: 1.0,
            commands: vec![("insert".into(), serde_json::json!({"characters": "hi"}))],
            file: None,
            preedit: None,
        };
        match render(&mut doc, &args).unwrap() {
            Some(img) => assert_eq!((img.width, img.height), (200, 100)),
            None => eprintln!("no GPU, skipping"),
        }
    }
}
