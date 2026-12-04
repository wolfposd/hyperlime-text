//! Word-wrap layout and per-row geometry. GPU-backed; skips without an adapter.

use hl_render::headless::HeadlessRenderer;
use hl_render::{FontConfig, FrameLine, TextViewFrame, TextViewRenderer};
use hl_style::{Rgba, ViewColors};

fn gpu() -> Option<HeadlessRenderer> {
    let r = HeadlessRenderer::new();
    if r.is_none() {
        eprintln!("NOTICE: no GPU adapter available; skipping GPU test");
    }
    r
}

fn frame(lines: Vec<FrameLine>) -> TextViewFrame {
    TextViewFrame {
        size_px: (320, 200),
        scale_factor: 1.0,
        colors: ViewColors {
            background: Rgba::rgb(10, 20, 30),
            foreground: Rgba::rgb(220, 220, 220),
            caret: Some(Rgba::rgb(255, 0, 0)),
            selection: Some(Rgba::rgb(0, 0, 255)),
            gutter: Some(Rgba::rgb(40, 40, 40)),
            ..Default::default()
        },
        font: FontConfig::default(),
        scroll_px: (0.0, 0.0),
        gutter: false,
        gutter_min_digits: 0,
        lines,
        fold_buttons: false,
        fold_hover: false,
        minimap: None,
        scrollbar: None,
        hscrollbar: None,
    }
}

/// Cell width of the default font at scale 1.
fn cell(g: &mut HeadlessRenderer) -> f32 {
    let f = frame(vec![FrameLine::plain(0, "00")]);
    let r = g.renderer();
    r.x_for_col(&f, &f.lines[0], 2) - r.x_for_col(&f, &f.lines[0], 1)
}

fn row_texts(g: &mut HeadlessRenderer, text: &str, cols: f32) -> Vec<String> {
    let font = FontConfig::default();
    let w = cell(g) * cols + 0.5;
    let rows = g.renderer().wrap_rows(&font, 1.0, text, &[], w);
    let chars: Vec<char> = text.chars().collect();
    (0..rows.len())
        .map(|i| {
            let (s, e) = rows.range(i, chars.len());
            chars[s..e].iter().collect()
        })
        .collect()
}

/// Rows of `text` as FrameLines, the way the app builds them.
fn rows_as_lines(g: &mut HeadlessRenderer, number: usize, text: &str, cols: f32) -> Vec<FrameLine> {
    let font = FontConfig::default();
    let w = cell(g) * cols + 0.5;
    let rows = g.renderer().wrap_rows(&font, 1.0, text, &[], w);
    let chars: Vec<char> = text.chars().collect();
    (0..rows.len())
        .map(|i| {
            let (s, e) = rows.range(i, chars.len());
            let mut l = FrameLine::plain(number, chars[s..e].iter().collect::<String>());
            l.row_start = s;
            l.first_row = i == 0;
            l.last_row = i + 1 == rows.len();
            l.indent_px = if i == 0 { 0.0 } else { rows.indent_px };
            l
        })
        .collect()
}

#[test]
fn breakpoints_spaces_and_long_words() {
    let Some(mut g) = gpu() else { return };
    assert_eq!(row_texts(&mut g, "hello world", 20.0), vec!["hello world"]);
    assert_eq!(
        row_texts(&mut g, "the quick brown fox", 10.0),
        vec!["the quick ", "brown fox"]
    );
    assert_eq!(
        row_texts(&mut g, "abcdefghij", 4.0),
        vec!["abcd", "efgh", "ij"]
    );
    assert_eq!(row_texts(&mut g, "", 4.0), vec![""]);
}

#[test]
fn breakpoints_cjk_and_tabs() {
    let Some(mut g) = gpu() else { return };
    // CJK characters break anywhere; each is wider than a Latin cell.
    let rows = row_texts(&mut g, "你好世界你好世界你好世界", 8.0);
    assert!(rows.len() > 1, "{rows:?}");
    assert_eq!(rows.concat(), "你好世界你好世界你好世界");
    assert!(rows.iter().all(|r| r.chars().count() <= 5), "{rows:?}");
    // A tab is whitespace: break after it.
    let rows = row_texts(&mut g, "a\tbbbb cccc", 6.0);
    assert_eq!(rows.concat(), "a\tbbbb cccc");
    assert!(rows.len() >= 2);
    assert!(
        rows[0].ends_with(' ') || rows[0].ends_with('\t'),
        "{rows:?}"
    );
}

#[test]
fn continuation_rows_are_indented_and_results_cached() {
    let Some(mut g) = gpu() else { return };
    let font = FontConfig::default();
    let c = cell(&mut g);
    let text = "    alpha beta gamma delta";
    let r = g.renderer();
    let rows = r.wrap_rows(&font, 1.0, text, &[], c * 14.0 + 0.5);
    assert!(rows.len() > 1);
    assert!((rows.indent_px - 4.0 * c).abs() < 0.5, "{}", rows.indent_px);
    let before = r.cache_stats().misses;
    let again = r.wrap_rows(&font, 1.0, text, &[], c * 14.0 + 0.5);
    assert_eq!(again, rows);
    assert_eq!(r.cache_stats().misses, before, "second call is cached");
    // A different width re-wraps.
    let wide = r.wrap_rows(&font, 1.0, text, &[], c * 60.0);
    assert_eq!(wide.len(), 1);
}

#[test]
fn hit_test_and_x_for_col_per_row() {
    let Some(mut g) = gpu() else { return };
    let text = "the quick brown fox jumps over the lazy dog";
    let lines = rows_as_lines(&mut g, 0, text, 12.0);
    assert!(lines.len() >= 4);
    let f = frame(lines);
    let lh = TextViewRenderer::line_height_px(&f.font, 1.0);
    let r = g.renderer();
    for (ri, row) in f.lines.iter().enumerate() {
        let y = ri as f32 * lh + lh / 2.0;
        let n = row.row_len();
        let end = if row.last_row { n } else { n - 1 };
        for k in 0..=end {
            let col = row.row_start + k;
            let x = r.x_for_col(&f, row, col);
            assert_eq!(r.hit_test(&f, x, y), Some((ri, col)), "row {ri} col {col}");
        }
        // Far right: the last position of the row; far left: its first.
        assert_eq!(r.hit_test(&f, 10_000.0, y), Some((ri, row.row_start + end)));
        assert_eq!(r.hit_test(&f, -5.0, y), Some((ri, row.row_start)));
    }
    // Rows start at the same x (no indent) and x_for_col clamps to the row.
    let second = &f.lines[1];
    assert_eq!(
        r.x_for_col(&f, second, 0),
        r.x_for_col(&f, second, second.row_start)
    );
}

#[test]
fn wrapped_rows_draw_selection_and_caret_per_row() {
    let Some(mut g) = gpu() else { return };
    let text = "aaaa bbbb cccc dddd";
    let mut lines = rows_as_lines(&mut g, 0, text, 10.0);
    assert_eq!(lines.len(), 2, "{lines:?}");
    let split = lines[1].row_start;
    // Selection from col 2 to col 12 crosses the row break; caret at 12.
    for l in &mut lines {
        l.selections.push((2, 12));
    }
    lines[1].carets.push(12);
    lines[1].highlighted = false;
    let f = frame(lines);
    let img = g.render(&f);
    let lh = TextViewRenderer::line_height_px(&f.font, 1.0) as u32;
    let r = g.renderer();
    let bg = [10, 20, 30, 255];
    let blue = [0, 0, 255, 255];
    // Row 0: selected from col 2 to the end of the row, not before col 2.
    let x_before = r.x_for_col(&f, &f.lines[0], 1) as u32;
    let x_in = r.x_for_col(&f, &f.lines[0], 3) as u32;
    assert_eq!(img.pixel(x_before, 1), bg);
    assert_eq!(img.pixel(x_in, 1), blue);
    // Row 1: selected up to col 12 only; after it the background.
    let y1 = lh + 1;
    let a = r.x_for_col(&f, &f.lines[1], split + 1) as u32;
    let after = r.x_for_col(&f, &f.lines[1], 12) as u32 + 6;
    assert_eq!(img.pixel(a, y1), blue);
    assert_eq!(img.pixel(after, y1), bg);
    // The caret is drawn on row 1 only.
    let cx = r.x_for_col(&f, &f.lines[1], 12).round() as u32;
    assert_eq!(img.pixel(cx, y1 + 2), [255, 0, 0, 255]);
    assert_ne!(img.pixel(cx, 3), [255, 0, 0, 255]);
}

#[test]
fn gutter_numbers_only_on_first_rows() {
    let Some(mut g) = gpu() else { return };
    let mut lines = rows_as_lines(&mut g, 0, "aaaa bbbb cccc dddd eeee ffff", 10.0);
    let wrapped = lines.len();
    assert!(wrapped >= 3);
    lines.push(FrameLine::plain(1, "next"));
    let mut f = frame(lines);
    f.gutter = true;
    f.colors.gutter_foreground = Some(Rgba::rgb(255, 255, 0));
    f.size_px = (400, 200);
    let img = g.render(&f);
    let lh = TextViewRenderer::line_height_px(&f.font, 1.0) as u32;
    let gw = g.renderer().gutter_width_px(&f) as u32;
    let has_yellow = |row: u32| {
        (0..gw).any(|x| {
            (row * lh..(row + 1) * lh).any(|y| {
                let p = img.pixel(x, y);
                p[0] > 120 && p[1] > 120 && p[2] < 100
            })
        })
    };
    assert!(has_yellow(0), "first row has a number");
    for row in 1..wrapped as u32 {
        assert!(!has_yellow(row), "continuation row {row} has no number");
    }
    assert!(
        has_yellow(wrapped as u32),
        "next buffer line has its number"
    );
}

#[test]
fn wrap_width_respects_window_and_columns() {
    let Some(mut g) = gpu() else { return };
    let c = cell(&mut g);
    let mut f = frame(vec![FrameLine::plain(0, "x")]);
    f.gutter = true;
    f.gutter_min_digits = 5;
    let r = g.renderer();
    let gw = r.gutter_width_px(&f);
    assert!(gw > 5.0 * c);
    let full = r.wrap_width_px(&f, 0);
    assert!(full < f.size_px.0 as f32 - gw);
    assert!(full > f.size_px.0 as f32 - gw - 20.0);
    assert!((r.wrap_width_px(&f, 10) - 10.0 * c).abs() < 0.01);
    assert_eq!(r.wrap_width_px(&f, 10_000), full, "capped to the window");
}
