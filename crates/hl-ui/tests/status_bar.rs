use std::time::{Duration, Instant};

use hl_style::Rgba;
use hl_ui::widgets::Container;
use hl_ui::widgets::status_bar::{LineEnding, Segment, StatusBar};
use hl_ui::*;
use serde_json::json;

const RED: Rgba = Rgba::rgb(255, 0, 0);

/// Status bar style: 8 px horizontal / 4 px vertical content margin,
/// `segment_gap` 16, red `hover_bg`.
struct Style;

impl StyleResolver for Style {
    fn resolve(&self, path: &[ElementRef<'_>]) -> ElementStyle {
        let mut s = ElementStyle {
            fg: Some(Rgba::WHITE),
            ..ElementStyle::default()
        };
        if path.last().is_some_and(|el| el.class == "status_bar") {
            s.content_margin = Insets::hv(8.0, 4.0);
            s.extra.insert("segment_gap".into(), json!(16));
            s.extra.insert("hover_bg".into(), json!("#ff0000"));
        }
        s
    }
}

/// A style without `extra` keys, to exercise the defaults.
struct Plain;

impl StyleResolver for Plain {
    fn resolve(&self, _path: &[ElementRef<'_>]) -> ElementStyle {
        ElementStyle {
            fg: Some(Rgba::WHITE),
            ..ElementStyle::default()
        }
    }
}

// Test metrics: ui font 10 px at scale 1 → MonoMeasure gives 6 px per char
// and 12.5 px per line; content margin 8/4; segment gap 16.
// So "Hello world" = 66, "v1" = 12, "value2" = 36, "Line 3, Column 1" = 96,
// "Spaces: 4" = 54, "Unix" = 24, "UTF-8" = 30, "Plain Text" = 60.

fn relayout(ui: &mut Ui, width: f32) {
    ui.set_viewport(Size::new(width, 600.0), 1.0, 10.0);
    let mut text = MonoMeasure;
    ui.layout(&mut LayoutEnv {
        styles: &Style,
        text: &mut text,
    });
}

fn setup(width: f32) -> (Ui, NodeId) {
    let mut ui = Ui::new("window", Container);
    let root = ui.root();
    let bar = StatusBar::build(&mut ui, root);
    relayout(&mut ui, width);
    (ui, bar)
}

fn bar(ui: &Ui, id: NodeId) -> &StatusBar {
    ui.widget::<StatusBar>(id).unwrap()
}

/// Painted texts with origins, sorted left to right.
fn texts(ui: &mut Ui) -> Vec<(String, Point)> {
    let mut out: Vec<(String, Point)> = ui
        .paint()
        .cmds
        .iter()
        .filter_map(|c| match c {
            DrawCmd::Text { text, origin, .. } => Some((text.clone(), *origin)),
            _ => None,
        })
        .collect();
    out.sort_by(|a, b| a.1.x.partial_cmp(&b.1.x).unwrap());
    out
}

fn text_strings(ui: &mut Ui) -> Vec<String> {
    texts(ui).into_iter().map(|(t, _)| t).collect()
}

fn fill(b: &mut StatusBar) {
    b.set_message("Hello world", Duration::from_secs(600));
    b.set_status("k2", "value2");
    b.set_status("k1", "v1");
    b.set_position("Line 3, Column 1");
    b.set_indentation_spaces(4);
    b.set_line_ending(LineEnding::Unix);
    b.set_encoding("UTF-8");
    b.set_syntax("Plain Text");
}

#[test]
fn build_and_measure_one_line_plus_margins() {
    let (ui, id) = setup(500.0);
    assert_eq!(ui.class(id), Some("status_bar"));
    // One text line (12.5) plus the 4+4 vertical content margin.
    assert_eq!(ui.rect(id), Some(Rect::new(0.0, 0.0, 500.0, 20.5)));
    assert_eq!(ui.content_rect(id), Some(Rect::new(8.0, 4.0, 484.0, 12.5)));
}

#[test]
fn full_layout_left_order_and_right_alignment() {
    let (mut ui, id) = setup(1000.0);
    fill(ui.widget_mut::<StatusBar>(id).unwrap());
    relayout(&mut ui, 1000.0);
    let t = texts(&mut ui);
    let names: Vec<&str> = t.iter().map(|(s, _)| s.as_str()).collect();
    // Left: message, statuses sorted by key, position; then the right
    // segments (sorted by x here: indentation, line endings, encoding, syntax).
    assert_eq!(
        names,
        [
            "Hello world",
            "v1",
            "value2",
            "Line 3, Column 1",
            "Spaces: 4",
            "Unix",
            "UTF-8",
            "Plain Text"
        ]
    );
    // Left segments start at the content origin and advance by width + gap.
    assert_eq!(t[0].1, Point::new(8.0, 4.0));
    assert_eq!(t[1].1.x, 8.0 + 66.0 + 16.0);
    assert_eq!(t[2].1.x, 90.0 + 12.0 + 16.0);
    assert_eq!(t[3].1.x, 118.0 + 36.0 + 16.0);
    // Right segments are right-aligned against the content's right edge (992).
    assert_eq!(t[7].1.x, 992.0 - 60.0, "syntax");
    assert_eq!(t[6].1.x, 932.0 - 16.0 - 30.0, "encoding");
    assert_eq!(t[5].1.x, 886.0 - 16.0 - 24.0, "line endings");
    assert_eq!(t[4].1.x, 846.0 - 16.0 - 54.0, "indentation");
}

#[test]
fn status_entries_are_sorted_by_key_and_erasable() {
    let (mut ui, id) = setup(1000.0);
    {
        let b = ui.widget_mut::<StatusBar>(id).unwrap();
        b.set_status("zeta", "Z");
        b.set_status("alpha", "A");
        b.set_status("mid", "M");
        b.set_position("Line 1, Column 1");
    }
    relayout(&mut ui, 1000.0);
    let b = bar(&ui, id);
    assert_eq!(
        b.statuses().collect::<Vec<_>>(),
        [("alpha", "A"), ("mid", "M"), ("zeta", "Z")]
    );
    assert_eq!(text_strings(&mut ui), ["A", "M", "Z", "Line 1, Column 1"]);
    let b = ui.widget_mut::<StatusBar>(id).unwrap();
    b.erase_status("mid");
    b.set_status("zeta", ""); // empty text erases, like view.set_status
    assert_eq!(b.statuses().collect::<Vec<_>>(), [("alpha", "A")]);
    assert_eq!(b.status("alpha"), Some("A"));
    assert_eq!(b.status("zeta"), None);
}

#[test]
fn message_expires_via_tick() {
    let mut b = StatusBar::new();
    b.set_message("Saving", Duration::from_secs(30));
    assert_eq!(b.message(), Some("Saving"));
    let now = Instant::now();
    assert!(!b.tick(now), "not yet expired");
    assert_eq!(b.message(), Some("Saving"));
    assert!(b.tick(now + Duration::from_secs(31)), "expired");
    assert_eq!(b.message(), None);
    assert!(!b.tick(now + Duration::from_secs(60)), "already gone");
    // A zero duration expires on the very next tick.
    b.set_message("x", Duration::ZERO);
    assert!(b.tick(Instant::now()));
    assert_eq!(b.message(), None);
    // clear_message and empty text both clear immediately.
    b.set_message("y", Duration::from_secs(60));
    b.clear_message();
    assert_eq!(b.message(), None);
    b.set_message("z", Duration::from_secs(60));
    b.set_message("", Duration::from_secs(60));
    assert_eq!(b.message(), None);
}

#[test]
fn message_expiry_is_reflected_in_paint() {
    let (mut ui, id) = setup(1000.0);
    ui.widget_mut::<StatusBar>(id)
        .unwrap()
        .set_message("Saving", Duration::from_secs(30));
    relayout(&mut ui, 1000.0);
    assert!(text_strings(&mut ui).contains(&"Saving".to_string()));
    ui.widget_mut::<StatusBar>(id)
        .unwrap()
        .tick(Instant::now() + Duration::from_secs(31));
    relayout(&mut ui, 1000.0);
    assert!(!text_strings(&mut ui).contains(&"Saving".to_string()));
}

#[test]
fn narrow_space_drops_statuses_then_truncates_message() {
    // Width 460: content 444, right total 216, left available 212. Dropping
    // the highest-key status ("value2", 36 + gap) brings the left side to
    // 206 ≤ 212, so only "value2" disappears and the message stays whole.
    let (mut ui, id) = setup(1000.0);
    fill(ui.widget_mut::<StatusBar>(id).unwrap());
    relayout(&mut ui, 460.0);
    assert_eq!(
        text_strings(&mut ui),
        [
            "Hello world",
            "v1",
            "Line 3, Column 1",
            "Spaces: 4",
            "Unix",
            "UTF-8",
            "Plain Text"
        ]
    );

    // Width 400: left available 152. Both statuses are dropped, then the
    // message is truncated to the widest prefix + "…" that fits (40 px):
    // "Hello…" (36 px).
    relayout(&mut ui, 400.0);
    let s = text_strings(&mut ui);
    assert_eq!(
        s,
        [
            "Hello…",
            "Line 3, Column 1",
            "Spaces: 4",
            "Unix",
            "UTF-8",
            "Plain Text"
        ]
    );
    assert!(s[0].ends_with('…'));

    // Width 350: left available 102, less than the message + position, so
    // the message is dropped entirely and the position is kept.
    relayout(&mut ui, 350.0);
    assert_eq!(
        text_strings(&mut ui),
        [
            "Line 3, Column 1",
            "Spaces: 4",
            "Unix",
            "UTF-8",
            "Plain Text"
        ]
    );
}

#[test]
fn segment_hit_testing_and_menu_actions() {
    let (mut ui, id) = setup(1000.0);
    fill(ui.widget_mut::<StatusBar>(id).unwrap());
    relayout(&mut ui, 1000.0);
    let content = ui.content_rect(id).unwrap();
    // Right segment rects at width 1000: indentation 776..830,
    // line endings 846..870, encoding 886..916, syntax 932..992.
    let cases = [
        (Segment::Indentation, 800.0),
        (Segment::LineEndings, 858.0),
        (Segment::Encoding, 901.0),
        (Segment::Syntax, 962.0),
    ];
    for (seg, x) in cases {
        let pos = Point::new(x, 10.0);
        assert_eq!(bar(&ui, id).segment_at(pos, content), Some(seg));
        assert!(ui.dispatch(&Event::PointerDown {
            pos,
            button: MouseButton::Left,
            clicks: 1,
            mods: Mods::default(),
        }));
        assert!(ui.dispatch(&Event::PointerUp {
            pos,
            button: MouseButton::Left,
            mods: Mods::default(),
        }));
        let acts = ui.take_actions();
        assert_eq!(acts.len(), 1);
        assert_eq!(acts[0].source, id);
        assert_eq!(acts[0].command, "status_bar_menu");
        assert_eq!(
            acts[0].args,
            json!({ "segment": seg.name(), "x": x, "y": 10.0 })
        );
    }
    // Left side: no segment, no action.
    let pos = Point::new(100.0, 10.0);
    assert_eq!(bar(&ui, id).segment_at(pos, content), None);
    ui.dispatch(&Event::PointerDown {
        pos,
        button: MouseButton::Left,
        clicks: 1,
        mods: Mods::default(),
    });
    ui.dispatch(&Event::PointerUp {
        pos,
        button: MouseButton::Left,
        mods: Mods::default(),
    });
    assert!(ui.take_actions().is_empty());
    // Press on a segment, release elsewhere: no menu.
    ui.dispatch(&Event::PointerDown {
        pos: Point::new(962.0, 10.0),
        button: MouseButton::Left,
        clicks: 1,
        mods: Mods::default(),
    });
    ui.dispatch(&Event::PointerUp {
        pos: Point::new(100.0, 10.0),
        button: MouseButton::Left,
        mods: Mods::default(),
    });
    assert!(ui.take_actions().is_empty());
}

#[test]
fn hover_background_and_leave_clears_it() {
    let (mut ui, id) = setup(1000.0);
    fill(ui.widget_mut::<StatusBar>(id).unwrap());
    relayout(&mut ui, 1000.0);
    let red_rects = |ui: &mut Ui| -> Vec<Rect> {
        ui.paint()
            .cmds
            .iter()
            .filter_map(|c| match c {
                DrawCmd::Rect { rect, color, .. } if *color == RED => Some(*rect),
                _ => None,
            })
            .collect()
    };
    // MonoMeasure widths carry float rounding (e.g. 60.000004 for 10
    // chars), so compare the hover rect field by field.
    let assert_hover_rect = |rects: &[Rect], x: f32, w: f32| {
        assert_eq!(rects.len(), 1);
        assert!((rects[0].x - x).abs() < 0.001, "{:?}", rects[0]);
        assert!((rects[0].w - w).abs() < 0.001, "{:?}", rects[0]);
        assert_eq!((rects[0].y, rects[0].h), (4.0, 12.5));
    };
    assert!(red_rects(&mut ui).is_empty());
    ui.dispatch(&Event::PointerMove(Point::new(962.0, 10.0)));
    assert_eq!(bar(&ui, id).hovered_segment(), Some(Segment::Syntax));
    assert_hover_rect(&red_rects(&mut ui), 932.0, 60.0);
    // Moving to another segment moves the hover background.
    ui.dispatch(&Event::PointerMove(Point::new(800.0, 10.0)));
    assert_eq!(bar(&ui, id).hovered_segment(), Some(Segment::Indentation));
    assert_hover_rect(&red_rects(&mut ui), 776.0, 54.0);
    // Moving onto the left side clears it.
    ui.dispatch(&Event::PointerMove(Point::new(100.0, 10.0)));
    assert_eq!(bar(&ui, id).hovered_segment(), None);
    assert!(red_rects(&mut ui).is_empty());
    // PointerLeave clears it too.
    ui.dispatch(&Event::PointerMove(Point::new(962.0, 10.0)));
    assert_eq!(bar(&ui, id).hovered_segment(), Some(Segment::Syntax));
    ui.dispatch(&Event::PointerLeave);
    assert_eq!(bar(&ui, id).hovered_segment(), None);
    assert!(red_rects(&mut ui).is_empty());
}

#[test]
fn empty_segments_are_hidden_and_not_clickable() {
    let (mut ui, id) = setup(1000.0);
    {
        let b = ui.widget_mut::<StatusBar>(id).unwrap();
        b.set_encoding("");
        b.set_syntax("Rust");
    }
    relayout(&mut ui, 1000.0);
    let s = text_strings(&mut ui);
    assert_eq!(s, ["Rust"]);
    let content = ui.content_rect(id).unwrap();
    // The hidden encoding segment leaves no hit area: the only segment is
    // syntax, right-aligned at the far right.
    assert_eq!(
        bar(&ui, id).segment_at(Point::new(990.0, 10.0), content),
        Some(Segment::Syntax)
    );
    assert_eq!(
        bar(&ui, id).segment_at(Point::new(900.0, 10.0), content),
        None
    );
}

#[test]
fn default_segment_gap_is_16_without_extra() {
    let mut ui = Ui::new("window", Container);
    let root = ui.root();
    let id = StatusBar::build(&mut ui, root);
    {
        let b = ui.widget_mut::<StatusBar>(id).unwrap();
        b.set_encoding("UTF-8"); // 30 px
        b.set_syntax("Rust"); // 24 px
    }
    ui.set_viewport(Size::new(400.0, 600.0), 1.0, 10.0);
    let mut text = MonoMeasure;
    ui.layout(&mut LayoutEnv {
        styles: &Plain,
        text: &mut text,
    });
    // No content margin in this style: content is the full 400 px wide.
    let content = ui.content_rect(id).unwrap();
    assert_eq!(content, Rect::new(0.0, 0.0, 400.0, 12.5));
    let t = texts(&mut ui);
    let syn = t.iter().find(|(s, _)| s == "Rust").unwrap();
    let enc = t.iter().find(|(s, _)| s == "UTF-8").unwrap();
    assert_eq!(syn.1.x, 400.0 - 24.0);
    assert_eq!(enc.1.x, 400.0 - 24.0 - 16.0 - 30.0);
}

#[test]
fn segment_setters_and_line_ending_labels() {
    assert_eq!(LineEnding::Unix.label(), "Unix");
    assert_eq!(LineEnding::Windows.label(), "Windows");
    assert_eq!(LineEnding::MacOs9.label(), "Mac OS 9");
    let (mut ui, id) = setup(1000.0);
    {
        let b = ui.widget_mut::<StatusBar>(id).unwrap();
        b.set_line_ending(LineEnding::MacOs9);
        b.set_tab_size(8);
        b.set_encoding("UTF-8");
        b.set_syntax("Plain Text");
        b.set_position("Line 12, Column 5");
    }
    relayout(&mut ui, 1000.0);
    let b = bar(&ui, id);
    assert_eq!(b.line_endings(), "Mac OS 9");
    assert_eq!(b.indentation(), "Tab Size: 8");
    assert_eq!(b.encoding(), "UTF-8");
    assert_eq!(b.syntax(), "Plain Text");
    assert_eq!(b.position(), "Line 12, Column 5");
    assert_eq!(
        text_strings(&mut ui),
        [
            "Line 12, Column 5",
            "Tab Size: 8",
            "Mac OS 9",
            "UTF-8",
            "Plain Text"
        ]
    );
}
