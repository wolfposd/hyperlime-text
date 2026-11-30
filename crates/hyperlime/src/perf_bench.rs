//! Large-file benchmark (ignored by default). Run with
//!
//! ```text
//! cargo test -p hyperlime --release perf_big_file -- --ignored --nocapture
//! ```
//!
//! It generates a ~1M-line Rust file into `$HL_BENCH_DIR` (default: the
//! system temp dir), then times the steps a user hits on a huge file. Each
//! step reports the time the UI thread was busy (`ui`, edit plus layout) and
//! the time until the visible lines were highlighted (`settle`, only
//! meaningful with the background highlighter; the UI never waits for it).
//! Set `HL_BENCH_FILL=1` to let the worker parse ahead while idle (off by
//! default so each step measures a cold parse).

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use hl_render::{FontConfig, FrameLine, TextViewFrame};
use hl_selection::Selection;
use hl_syntax::{ColorScheme, Syntaxes};
use hl_text::Region;
use serde_json::json;

use crate::document::Document;
use crate::frame::Metrics;

struct Fake;
impl Metrics for Fake {
    fn x_for_col(&mut self, f: &TextViewFrame, _l: &FrameLine, col: usize) -> f32 {
        50.0 + col.min(1000) as f32 * 8.0 - f.scroll_px.0
    }
    fn gutter_width_px(&mut self, _f: &TextViewFrame) -> f32 {
        40.0
    }
    // The benchmark runs without word wrap: every line is a single row.
    fn wrap_rows(
        &mut self,
        _: &hl_render::FontConfig,
        _: f32,
        _: &str,
        _: f32,
    ) -> std::rc::Rc<hl_render::wrap::WrapRows> {
        std::rc::Rc::new(hl_render::wrap::WrapRows {
            starts: vec![0],
            indent_px: 0.0,
        })
    }
    fn wrap_width_px(&mut self, _: &TextViewFrame, _: usize) -> f32 {
        f32::INFINITY
    }
    fn char_x_offsets(&mut self, _: &hl_render::FontConfig, _: f32, text: &str) -> Vec<f32> {
        (0..=text.chars().count()).map(|i| i as f32 * 8.0).collect()
    }
}

const BLOCK: &str = r#"/* Block comment describing item NUM.
 * It spans a few lines, like real code.
 */

/// Documentation for `Item` NUM.
#[derive(Debug, Clone, PartialEq)]
pub struct ItemNUM {
    pub name: String,
    pub values: Vec<u32>,
    count: usize,
}

impl ItemNUM {
    /// Creates a new item.
    pub fn new(name: &str) -> Self {
        // Start empty.
        Self { name: name.to_string(), values: Vec::new(), count: 0 }
    }

    pub fn push(&mut self, v: u32) -> Result<(), String> {
        if v > 1_000_000 {
            return Err(format!("value {} too large for NUM", v));
        }
        self.values.push(v);
        self.count += 1;
        Ok(())
    }

    pub fn total(&self) -> u64 {
        let mut sum = 0u64;
        for v in &self.values {
            match *v {
                0 => continue,
                n if n % 2 == 0 => sum += n as u64,
                n => sum += (n as u64) * 3,
            }
        }
        sum
    }
}

"#;

fn bench_file(lines: usize) -> PathBuf {
    let dir = std::env::var_os("HL_BENCH_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let path = dir.join(format!("hl-bench-{lines}.rs"));
    if !path.exists() {
        let per = BLOCK.lines().count();
        let mut s = String::with_capacity(lines * 30);
        let mut i = 0;
        while i * per < lines {
            s.push_str(&BLOCK.replace("NUM", &i.to_string()));
            i += 1;
        }
        std::fs::write(&path, s).unwrap();
    }
    path
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

struct Bench {
    doc: Document,
    scroll: (f32, f32),
}

impl Bench {
    fn layout(&mut self) {
        let font = FontConfig::default();
        let colors = self.doc.colors();
        let size = (1600, 1000);
        self.doc
            .layout(size, 2.0, &font, &colors, &mut self.scroll, true, &mut Fake);
    }

    /// Runs `act` then lays out; prints UI time and settle time.
    fn step(&mut self, name: &str, act: impl FnOnce(&mut Document)) {
        let t = Instant::now();
        act(&mut self.doc);
        self.layout();
        let ui = t.elapsed();
        let t = Instant::now();
        settle(&mut self.doc);
        let settle = t.elapsed();
        println!(
            "{name:<34} ui {:>10.2} ms   settle {:>10.1} ms",
            ms(ui),
            ms(settle)
        );
    }
}

fn settle(doc: &mut Document) {
    assert!(doc.wait_highlighted());
}

#[test]
#[ignore = "perf: run with --release -- --ignored --nocapture"]
fn perf_big_file() {
    let path = bench_file(1_000_000);
    let syn = Arc::new(Syntaxes::with_defaults());
    let scheme = ColorScheme::default_dark();
    println!(
        "file: {} ({} MB)",
        path.display(),
        std::fs::metadata(&path).unwrap().len() >> 20
    );

    let t = Instant::now();
    let (b, _) = hl_buffer::io::load_file(&path, hl_buffer::io::default_fallback()).unwrap();
    println!(
        "{:<34} {:>10.1} ms  ({} lines)",
        "load (read+decode+Buffer)",
        ms(t.elapsed()),
        b.line_count()
    );
    drop(b);
    let t = Instant::now();
    let doc = Document::open(&path, syn, scheme).unwrap();
    println!(
        "{:<34} {:>10.1} ms",
        "Document::open (total)",
        ms(t.elapsed())
    );
    if std::env::var_os("HL_BENCH_FILL").is_none() {
        doc.set_background_highlighting(false);
    }
    let mut b = Bench {
        doc,
        scroll: (0.0, 0.0),
    };
    let n = b.doc.view().buffer().line_count();

    b.step("frame at top (cold)", |_| {});
    b.step("frame after jump to middle", |d| {
        let mid = d.view().buffer().text_point(n / 2, 0);
        d.view_mut()
            .set_selection(Selection::from_regions(vec![Region::point(mid)]));
    });
    b.step("frame after jump to end (Cmd+Down)", |d| {
        d.run_command("move_to", &json!({"to": "eof"}));
    });
    b.step("jump back to top", |d| {
        d.run_command("move_to", &json!({"to": "bof"}));
    });
    b.step("type one char at top", |d| {
        d.run_command("insert", &json!({"characters": "x"}));
    });
    b.step("insert \"/*\" at top", |d| {
        d.run_command("insert", &json!({"characters": "/*"}));
    });
    b.step("then jump to end (stale zone)", |d| {
        d.run_command("move_to", &json!({"to": "eof"}));
    });
}
