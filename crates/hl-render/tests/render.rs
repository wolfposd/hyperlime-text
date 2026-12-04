//! GPU-backed tests. They skip (with a notice) when no adapter is available.

use hl_render::headless::HeadlessRenderer;
use hl_render::{FontConfig, FrameLine, TextViewFrame};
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
        size_px: (320, 120),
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

#[test]
fn hit_test_round_trips_with_x_for_col() {
    let Some(mut g) = gpu() else { return };
    let f = frame(vec![
        FrameLine::plain(0, "hello world"),
        FrameLine::plain(1, "\tindented 你好 🎉 end"),
        FrameLine::plain(2, ""),
    ]);
    let lh = hl_render::TextViewRenderer::line_height_px(&f.font, 1.0);
    for (li, line) in f.lines.iter().enumerate() {
        let n = line.text.chars().count();
        let y = li as f32 * lh + lh / 2.0;
        let r = g.renderer();
        for col in 0..=n {
            let x = r.x_for_col(&f, line, col);
            assert_eq!(r.hit_test(&f, x, y), Some((li, col)), "line {li} col {col}");
        }
        // Past the end of the line gives end of line; left of it gives 0.
        assert_eq!(r.hit_test(&f, 10_000.0, y), Some((li, n)));
        assert_eq!(r.hit_test(&f, -50.0, y), Some((li, 0)));
    }
    let r = g.renderer();
    assert_eq!(r.hit_test(&f, 5.0, -1.0), None);
    assert_eq!(r.hit_test(&f, 5.0, 3.0 * lh + 1.0), None);
}

#[test]
fn tabs_and_wide_chars_have_expected_widths() {
    let Some(mut g) = gpu() else { return };
    let f = frame(vec![
        FrameLine::plain(0, "\tx"),
        FrameLine::plain(1, "x你x"),
    ]);
    let r = g.renderer();
    let cell = r.x_for_col(&f, &f.lines[1], 1) - r.x_for_col(&f, &f.lines[1], 0);
    let tab = r.x_for_col(&f, &f.lines[0], 1) - r.x_for_col(&f, &f.lines[0], 0);
    assert!((tab - 4.0 * cell).abs() < 1.0, "tab {tab} vs cell {cell}");
    let wide = r.x_for_col(&f, &f.lines[1], 2) - r.x_for_col(&f, &f.lines[1], 1);
    assert!(wide > cell * 1.2, "CJK {wide} vs cell {cell}");
}

#[test]
fn shaped_lines_are_cached_between_frames() {
    let Some(mut g) = gpu() else { return };
    let mut f = frame(vec![
        FrameLine::plain(0, "alpha"),
        FrameLine::plain(1, "beta"),
    ]);
    g.render(&f);
    let first = g.renderer().cache_stats();
    g.render(&f);
    let second = g.renderer().cache_stats();
    assert_eq!(second.misses, first.misses, "unchanged frame reshaped");
    assert!(second.hits > first.hits);
    f.lines[1].text = "beta!".into();
    g.render(&f);
    let third = g.renderer().cache_stats();
    assert_eq!(third.misses, second.misses + 1, "only the edited line");
}

#[test]
fn pixels_background_caret_selection() {
    let Some(mut g) = gpu() else { return };
    let mut line = FrameLine::plain(0, "abcdefghij");
    line.carets.push(2);
    line.selections.push((4, 8));
    let f = frame(vec![line]);
    let img = g.render(&f);
    let bg = f.colors.background;
    assert_eq!(img.pixel(319, 119), [bg.r, bg.g, bg.b, 255]);

    let lh = hl_render::TextViewRenderer::line_height_px(&f.font, 1.0);
    let y = (lh / 2.0) as u32;
    let cx = g.renderer().x_for_col(&f, &f.lines[0], 2).round() as u32;
    assert_eq!(img.pixel(cx, y), [255, 0, 0, 255], "caret colour");
    assert_eq!(img.pixel(cx + 1, y), [255, 0, 0, 255], "caret is 2px wide");
    assert_eq!(
        img.pixel(cx + 3, 1),
        [bg.r, bg.g, bg.b, 255],
        "next to caret"
    );

    let sx0 = g.renderer().x_for_col(&f, &f.lines[0], 4);
    let sx1 = g.renderer().x_for_col(&f, &f.lines[0], 8);
    assert_eq!(img.pixel(((sx0 + sx1) / 2.0) as u32, 1), [0, 0, 255, 255]);
    assert_eq!(img.pixel(sx1 as u32 + 3, 1), [bg.r, bg.g, bg.b, 255]);
    // Below the only line: plain background.
    assert_eq!(img.pixel(100, 100), [bg.r, bg.g, bg.b, 255]);
}

#[test]
fn whitespace_in_a_selection_is_marked() {
    let Some(mut g) = gpu() else { return };
    // Tab, space, tab; only the first two are selected.
    let mut line = FrameLine::plain(0, "\t \tx");
    line.selections.push((0, 2));
    line.white_space.push((0, 2));
    let f = frame(vec![line]);
    let img = g.render(&f);
    let lh = hl_render::TextViewRenderer::line_height_px(&f.font, 1.0);
    let mid = (lh / 2.0).round() as u32;
    let r = g.renderer();
    let mut x = |c| r.x_for_col(&f, &f.lines[0], c);
    // The dash covers the middle of the tab's whole width.
    let tab_mid = ((x(0) + x(1)) / 2.0) as u32;
    let blue = [0, 0, 255, 255];
    assert_ne!(img.pixel(tab_mid, mid), blue, "tab dash");
    assert_ne!(img.pixel(x(0) as u32 + 6, mid), blue, "dash is stretched");
    // The space has a centred dot.
    let sp_mid = ((x(1) + x(2)) / 2.0) as u32;
    assert!(
        (mid - 1..=mid + 1).any(|y| img.pixel(sp_mid, y) != blue),
        "space dot"
    );
    // The unselected second tab has no mark.
    let bg = f.colors.background;
    let t2 = ((x(2) + x(3)) / 2.0) as u32;
    assert_eq!(img.pixel(t2, mid), [bg.r, bg.g, bg.b, 255]);
}

#[test]
fn gutter_and_scale() {
    let Some(mut g) = gpu() else { return };
    let mut f = frame(vec![FrameLine::plain(0, "x")]);
    f.gutter = true;
    f.scale_factor = 2.0;
    f.size_px = (400, 160);
    let w = g.renderer().gutter_width_px(&f);
    assert!(w > 20.0);
    let img = g.render(&f);
    assert_eq!(img.pixel(1, 150), [40, 40, 40, 255], "gutter background");
    assert_eq!(img.pixel(w as u32 + 40, 150), [10, 20, 30, 255]);
    // x_for_col(0) sits right of the gutter.
    assert!(g.renderer().x_for_col(&f, &f.lines[0].clone(), 0) > w);
}

#[test]
fn minimap_is_drawn_at_the_right_edge_and_text_is_clipped() {
    let Some(mut g) = gpu() else { return };
    let mut f = frame(vec![FrameLine::plain(0, "abc")]);
    let red = Rgba::rgb(255, 0, 0);
    f.minimap = Some(hl_render::MinimapFrame {
        width_px: 60.0,
        char_px: 1.0,
        row_px: 4.0,
        top_px: 0.0,
        rows: vec![hl_render::MinimapRow {
            runs: vec![(0, 10, red)],
            decos: vec![],
        }],
        viewport: (0.0, 40.0),
        background: Some(Rgba::rgb(0, 0, 0)),
        viewport_fill: Rgba::rgb(0, 255, 0).with_alpha(255),
        viewport_border: Rgba::rgb(0, 255, 0),
        run_alpha: 255,
    });
    let img = g.render(&f);
    // Inside the viewport box, in the run: red; below the box: the minimap
    // background; left of the minimap: the view background.
    assert_eq!(img.pixel(262, 1), [255, 0, 0, 255]);
    assert_eq!(img.pixel(300, 100), [0, 0, 0, 255]);
    assert_eq!(img.pixel(300, 20), [0, 255, 0, 255]);
    let bg = f.colors.background;
    assert_eq!(img.pixel(200, 100), [bg.r, bg.g, bg.b, 255]);
}

#[test]
fn plugin_region_decorations_and_gutter_icon_are_drawn() {
    use hl_render::{Decoration, GutterIcon, RegionDraw};
    let Some(mut g) = gpu() else { return };
    let red = Rgba::rgb(255, 0, 0);
    let mut line = FrameLine::plain(0, "abcdefghij");
    // Fill + outline over columns 2..6, a solid underline over 7..9.
    line.decorations.push(Decoration {
        range: (2, 6),
        draw: RegionDraw::FillOutline,
        color: red,
    });
    line.decorations.push(Decoration {
        range: (7, 9),
        draw: RegionDraw::SolidUnderline,
        color: red,
    });
    line.gutter_icon = Some((GutterIcon::Dot, red));
    let mut f = frame(vec![line]);
    f.gutter = true;
    let img = g.render(&f);
    let bg = f.colors.background;
    let lh = hl_render::TextViewRenderer::line_height_px(&f.font, 1.0);
    let y = (lh / 2.0) as u32;
    let mut x = |col: usize| g.renderer().x_for_col(&f, &f.lines[0], col);
    // Inside the fill (drawn at 0x50 alpha over the background).
    let mid = ((x(2) + x(6)) / 2.0) as u32;
    let px = img.pixel(mid, y);
    assert!(
        px[0] > bg.r && px[1] < bg.g && px[2] < bg.b,
        "fill tinted red: {px:?}"
    );
    // Just outside the fill: background again.
    let before = (x(2) - 3.0).max(0.0) as u32;
    assert_eq!(img.pixel(before, y), [bg.r, bg.g, bg.b, 255]);
    // The underline sits below the baseline, inside columns 7..9.
    let ux = ((x(7) + x(9)) / 2.0) as u32;
    assert!(
        (0..lh as u32).any(|yy| img.pixel(ux, yy) == [255, 0, 0, 255]),
        "underline drawn under columns 7..9"
    );
    let past = (x(9) + 2.0) as u32;
    assert!(
        (0..lh as u32).all(|yy| img.pixel(past, yy) != [255, 0, 0, 255]),
        "no underline past column 9"
    );
    // The gutter dot sits at the left of the gutter (cx = pad + 3*scale).
    let gw = g.renderer().gutter_width_px(&f);
    assert_eq!(img.pixel(11, y), [255, 0, 0, 255], "dot icon in the gutter");
    assert!(gw > 12.0);
}

#[test]
fn fold_buttons_widen_the_gutter_and_draw_arrows() {
    let Some(mut g) = gpu() else { return };
    let mut f = frame(vec![FrameLine::plain(0, "x")]);
    f.gutter = true;
    let plain = g.renderer().gutter_width_px(&f);
    f.fold_buttons = true;
    f.lines[0].fold_button = hl_render::FoldButton::Folded;
    let wide = g.renderer().gutter_width_px(&f);
    assert_eq!(wide, plain + hl_render::FOLD_COLUMN);
    let img = g.render(&f);
    // Some pixel of the fold column differs from the gutter colour.
    let gut = f.colors.gutter.unwrap();
    let lh = hl_render::TextViewRenderer::line_height_px(&f.font, 1.0) as u32;
    let found = (wide as u32 - 14..wide as u32)
        .flat_map(|x| (0..lh).map(move |y| (x, y)))
        .any(|(x, y)| img.pixel(x, y) != [gut.r, gut.g, gut.b, 255]);
    assert!(found, "arrow drawn");
    // Open arrows only show while hovering the gutter.
    f.lines[0].fold_button = hl_render::FoldButton::Open;
    let img = g.render(&f);
    let found = (wide as u32 - 14..wide as u32)
        .flat_map(|x| (0..lh).map(move |y| (x, y)))
        .any(|(x, y)| img.pixel(x, y) != [gut.r, gut.g, gut.b, 255]);
    assert!(!found, "open arrow hidden without hover");
    f.fold_hover = true;
    let img = g.render(&f);
    let found = (wide as u32 - 14..wide as u32)
        .flat_map(|x| (0..lh).map(move |y| (x, y)))
        .any(|(x, y)| img.pixel(x, y) != [gut.r, gut.g, gut.b, 255]);
    assert!(found, "open arrow shown on hover");
}
