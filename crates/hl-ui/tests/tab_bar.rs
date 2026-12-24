use hl_style::Rgba;
use hl_ui::widgets::Container;
use hl_ui::widgets::tab_bar::{TABSET_CLASS, Tab, TabBar, TabHit};
use hl_ui::*;
use serde_json::json;

/// Test style: white fg plus the tab colours the widget reads from `extra`.
struct Style;

impl StyleResolver for Style {
    fn resolve(&self, path: &[ElementRef<'_>]) -> ElementStyle {
        let mut s = ElementStyle {
            fg: Some(Rgba::WHITE),
            ..ElementStyle::default()
        };
        if path.last().unwrap().class == TABSET_CLASS {
            s.extra.insert("selected_bg".into(), json!("#ff0000"));
            s.extra.insert("hover_bg".into(), json!("#00ff00"));
            s.extra.insert("dirty_color".into(), json!("#0000ff"));
        }
        s
    }
}

/// A style with custom tab metrics, to prove the `extra` keys are read.
struct MetricsStyle;

impl StyleResolver for MetricsStyle {
    fn resolve(&self, path: &[ElementRef<'_>]) -> ElementStyle {
        let mut s = ElementStyle {
            fg: Some(Rgba::WHITE),
            ..ElementStyle::default()
        };
        if path.last().unwrap().class == TABSET_CLASS {
            s.extra.insert("tab_min_width".into(), json!(100.0));
            s.extra.insert("tab_max_width".into(), json!(120.0));
            s.extra.insert("tab_padding".into(), json!(5.0));
            s.extra.insert("close_width".into(), json!(10.0));
        }
        s
    }
}

// With MonoMeasure at ui_font_size 10 and scale 1: char width 6, text
// height 12.5. Defaults: pad 10, pad_v 6, close 18, min 80, max 240, so a
// short tab is 80 wide and the strip is 24.5 tall.
const TAB_H: f32 = 24.5;
const MIN_W: f32 = 80.0;
const CLOSE_W: f32 = 18.0;
const Y: f32 = 10.0;

fn relayout(ui: &mut Ui, w: f32, styles: &dyn StyleResolver) {
    ui.set_viewport(Size::new(w, 400.0), 1.0, 10.0);
    let mut text = MonoMeasure;
    ui.layout(&mut LayoutEnv {
        styles,
        text: &mut text,
    });
}

fn setup(tabs: Vec<Tab>) -> (Ui, NodeId) {
    setup_w(400.0, tabs)
}

fn setup_w(w: f32, tabs: Vec<Tab>) -> (Ui, NodeId) {
    let mut ui = Ui::new("window", Container);
    let root = ui.root();
    let id = ui
        .add(
            root,
            TABSET_CLASS,
            LayoutStyle {
                width: Length::Fill(1.0),
                height: Length::Fit,
                clip: true,
                ..LayoutStyle::default()
            },
            TabBar::new(),
        )
        .unwrap();
    ui.widget_mut::<TabBar>(id).unwrap().set_tabs(tabs);
    relayout(&mut ui, w, &Style);
    (ui, id)
}

fn bar(ui: &Ui, id: NodeId) -> &TabBar {
    ui.widget::<TabBar>(id).unwrap()
}

fn down(ui: &mut Ui, x: f32, button: MouseButton, clicks: u8) -> Vec<Action> {
    ui.dispatch(&Event::PointerDown {
        pos: Point::new(x, Y),
        button,
        clicks,
        mods: Mods::default(),
    });
    ui.take_actions()
}

fn up(ui: &mut Ui, x: f32, button: MouseButton) -> Vec<Action> {
    ui.dispatch(&Event::PointerUp {
        pos: Point::new(x, Y),
        button,
        mods: Mods::default(),
    });
    ui.take_actions()
}

fn click(ui: &mut Ui, x: f32) -> Vec<Action> {
    let mut a = down(ui, x, MouseButton::Left, 1);
    a.extend(up(ui, x, MouseButton::Left));
    a
}

fn move_to(ui: &mut Ui, x: f32) {
    ui.dispatch(&Event::PointerMove(Point::new(x, Y)));
}

fn cmds(acts: &[Action]) -> Vec<(String, serde_json::Value)> {
    acts.iter()
        .map(|a| (a.command.clone(), a.args.clone()))
        .collect()
}

fn texts(ui: &mut Ui) -> Vec<(String, Point, TextStyle)> {
    ui.paint()
        .cmds
        .iter()
        .filter_map(|c| match c {
            DrawCmd::Text {
                text,
                origin,
                style,
            } => Some((text.clone(), *origin, style.clone())),
            _ => None,
        })
        .collect()
}

fn text_strings(ui: &mut Ui) -> Vec<String> {
    texts(ui).into_iter().map(|t| t.0).collect()
}

fn rects(ui: &mut Ui) -> Vec<(Rect, Rgba)> {
    ui.paint()
        .cmds
        .iter()
        .filter_map(|c| match c {
            DrawCmd::Rect { rect, color, .. } => Some((*rect, *color)),
            _ => None,
        })
        .collect()
}

#[test]
fn layout_widths_min_max_and_truncation() {
    let long = "x".repeat(50);
    let (mut ui, id) = setup_w(
        500.0,
        vec![
            Tab::new(1, "a"),
            Tab::new(2, long),
            Tab::new(3, "medium title"),
        ],
    );
    let c = ui.content_rect(id).unwrap();
    assert_eq!(ui.rect(id).unwrap().h, TAB_H);
    // Short title clamps up to the minimum width.
    assert_eq!(
        bar(&ui, id).tab_rect(0, c),
        Some(Rect::new(0.0, 0.0, MIN_W, TAB_H))
    );
    // 50 chars * 6 px + 38 chrome > 240: clamps down to the max width.
    assert_eq!(
        bar(&ui, id).tab_rect(1, c),
        Some(Rect::new(80.0, 0.0, 240.0, TAB_H))
    );
    // "medium title" is 12 chars = 72 px + 38 chrome = 110, between min and max.
    assert_eq!(
        bar(&ui, id).tab_rect(2, c),
        Some(Rect::new(320.0, 0.0, 110.0, TAB_H))
    );
    assert_eq!(bar(&ui, id).tab_rect(3, c), None);
    assert_eq!(bar(&ui, id).content_width(), 430.0);
    // The long title is truncated with "…" to fit 240 - 38 = 202 px:
    // 32 chars + "…" = 33 chars = 198 px.
    let t = texts(&mut ui);
    assert_eq!(t[0].0, "a");
    assert_eq!(t[1].0, format!("{}…", "x".repeat(32)));
    assert_eq!(t[1].0.chars().count(), 33);
    assert_eq!(t[2].0, "medium title");
    // The truncated title is drawn inside the tab, after the padding.
    assert_eq!(t[1].1.x, 80.0 + 10.0);
}

#[test]
fn extra_metric_keys_are_honoured() {
    let mut ui = Ui::new("window", Container);
    let id = ui
        .add(
            ui.root(),
            TABSET_CLASS,
            LayoutStyle {
                width: Length::Fill(1.0),
                height: Length::Fit,
                clip: true,
                ..LayoutStyle::default()
            },
            TabBar::new(),
        )
        .unwrap();
    ui.widget_mut::<TabBar>(id)
        .unwrap()
        .set_tabs(vec![Tab::new(1, "a"), Tab::new(2, "x".repeat(50))]);
    relayout(&mut ui, 400.0, &MetricsStyle);
    let c = ui.content_rect(id).unwrap();
    // min 100, max 120, padding 5, close 10: chrome 20.
    assert_eq!(bar(&ui, id).tab_rect(0, c).unwrap().w, 100.0);
    assert_eq!(bar(&ui, id).tab_rect(1, c).unwrap().w, 120.0);
    // Truncated to 120 - 20 = 100 px: 15 chars + "…" = 96 px.
    let t = texts(&mut ui);
    assert_eq!(t[1].0, format!("{}…", "x".repeat(15)));
}

#[test]
fn hit_testing_tab_vs_close_button() {
    let (ui, id) = setup(vec![Tab::new(1, "a"), Tab::new(2, "b")]);
    let c = ui.content_rect(id).unwrap();
    let b = bar(&ui, id);
    assert_eq!(b.hit(Point::new(30.0, Y), c), Some(TabHit::Tab(0)));
    // Close area: rightmost 18 px of the 80 px tab.
    assert_eq!(b.hit(Point::new(MIN_W - 1.0, Y), c), Some(TabHit::Close(0)));
    assert_eq!(
        b.hit(Point::new(MIN_W - CLOSE_W, Y), c),
        Some(TabHit::Close(0))
    );
    assert_eq!(
        b.hit(Point::new(MIN_W - CLOSE_W - 1.0, Y), c),
        Some(TabHit::Tab(0))
    );
    assert_eq!(b.hit(Point::new(85.0, Y), c), Some(TabHit::Tab(1)));
    assert_eq!(b.hit(Point::new(155.0, Y), c), Some(TabHit::Close(1)));
    // Empty area right of the tabs, and outside the strip vertically.
    assert_eq!(b.hit(Point::new(300.0, Y), c), None);
    assert_eq!(b.hit(Point::new(30.0, 100.0), c), None);
}

#[test]
fn click_on_tab_selects_and_emits() {
    let (mut ui, id) = setup(vec![Tab::new(1, "a"), Tab::new(2, "b")]);
    assert_eq!(
        cmds(&click(&mut ui, 30.0)),
        [("select_tab".to_string(), json!({"id": 1}))]
    );
    assert_eq!(bar(&ui, id).selected(), Some(1));
    assert_eq!(
        cmds(&click(&mut ui, 85.0)),
        [("select_tab".to_string(), json!({"id": 2}))]
    );
    assert_eq!(bar(&ui, id).selected(), Some(2));
}

#[test]
fn click_on_close_button_emits_close_tab_only_on_release_inside() {
    let (mut ui, id) = setup(vec![Tab::new(1, "a"), Tab::new(2, "b")]);
    // Press on the close area, release on the tab body: no close.
    let mut a = down(&mut ui, 70.0, MouseButton::Left, 1);
    assert!(a.is_empty(), "pressing close does not select: {a:?}");
    a.extend(up(&mut ui, 30.0, MouseButton::Left));
    assert!(a.is_empty());
    // Press and release inside the close area.
    let mut a = down(&mut ui, 70.0, MouseButton::Left, 1);
    a.extend(up(&mut ui, 70.0, MouseButton::Left));
    assert_eq!(cmds(&a), [("close_tab".to_string(), json!({"id": 1}))]);
    assert_eq!(bar(&ui, id).selected(), None, "close does not select");
    // Close area of the second tab.
    let a = click(&mut ui, 155.0);
    assert_eq!(cmds(&a), [("close_tab".to_string(), json!({"id": 2}))]);
}

#[test]
fn middle_click_emits_close_tab() {
    let (mut ui, _id) = setup(vec![Tab::new(1, "a"), Tab::new(2, "b")]);
    assert_eq!(
        cmds(&down(&mut ui, 30.0, MouseButton::Middle, 1)),
        [("close_tab".to_string(), json!({"id": 1}))]
    );
    // Middle click on the empty area does nothing.
    assert!(down(&mut ui, 300.0, MouseButton::Middle, 1).is_empty());
    // The matching button-up emits nothing.
    assert!(up(&mut ui, 30.0, MouseButton::Middle).is_empty());
}

#[test]
fn double_click_on_empty_area_emits_new_file() {
    let (mut ui, _id) = setup(vec![Tab::new(1, "a")]);
    assert!(
        down(&mut ui, 300.0, MouseButton::Left, 1).is_empty(),
        "single click on empty"
    );
    assert_eq!(
        cmds(&down(&mut ui, 300.0, MouseButton::Left, 2)),
        [("new_file".to_string(), json!({}))]
    );
    // Double click on a tab is just a select, not new_file.
    let a = down(&mut ui, 30.0, MouseButton::Left, 2);
    assert_eq!(cmds(&a), [("select_tab".to_string(), json!({"id": 1}))]);
}

#[test]
fn right_click_emits_tab_context_menu_with_position() {
    let (mut ui, _id) = setup(vec![Tab::new(1, "a"), Tab::new(2, "b")]);
    assert_eq!(
        cmds(&down(&mut ui, 85.0, MouseButton::Right, 1)),
        [(
            "tab_context_menu".to_string(),
            json!({"id": 2, "x": 85.0, "y": Y})
        )]
    );
    // Right click on the empty area emits nothing.
    assert!(down(&mut ui, 300.0, MouseButton::Right, 1).is_empty());
}

#[test]
fn wheel_scrolls_horizontally_and_clamps() {
    let tabs: Vec<Tab> = (0..10).map(|i| Tab::new(i + 1, format!("t{i}"))).collect();
    let (mut ui, id) = setup(tabs);
    // 10 tabs * 80 px = 800 px in a 400 px viewport: max scroll 400.
    assert_eq!(bar(&ui, id).scroll_offset(), 0.0);
    ui.dispatch(&Event::Scroll {
        pos: Point::new(100.0, Y),
        delta: Point::new(50.0, 0.0),
    });
    assert_eq!(bar(&ui, id).scroll_offset(), 50.0, "horizontal delta");
    ui.dispatch(&Event::Scroll {
        pos: Point::new(100.0, Y),
        delta: Point::new(0.0, 30.0),
    });
    assert_eq!(bar(&ui, id).scroll_offset(), 80.0, "vertical wheel delta");
    ui.dispatch(&Event::Scroll {
        pos: Point::new(100.0, Y),
        delta: Point::new(-1000.0, 0.0),
    });
    assert_eq!(bar(&ui, id).scroll_offset(), 0.0, "clamped at 0");
    for _ in 0..20 {
        ui.dispatch(&Event::Scroll {
            pos: Point::new(100.0, Y),
            delta: Point::new(100.0, 0.0),
        });
    }
    assert_eq!(bar(&ui, id).scroll_offset(), 400.0, "clamped at max");
    // Scrolled tabs move left; the hit test follows the scroll offset. The
    // first 18 px are the stack of the tabs that went out of view.
    let c = ui.content_rect(id).unwrap();
    assert_eq!(
        bar(&ui, id).hit(Point::new(30.0, Y), c),
        Some(TabHit::Tab(5))
    );
    // Scroll outside the strip is not handled.
    assert!(!ui.dispatch(&Event::Scroll {
        pos: Point::new(100.0, 300.0),
        delta: Point::new(10.0, 0.0),
    }));
}

#[test]
fn selecting_a_tab_scrolls_it_into_view() {
    let tabs: Vec<Tab> = (0..10).map(|i| Tab::new(i + 1, format!("t{i}"))).collect();
    let (mut ui, id) = setup(tabs);
    // id 9 is index 8 and spans 640..720 in a 400 px viewport.
    ui.widget_mut::<TabBar>(id).unwrap().select(9);
    relayout(&mut ui, 400.0, &Style);
    ui.paint();
    // The last tab is a 6 px strip beside it.
    assert_eq!(bar(&ui, id).scroll_offset(), 326.0);
    ui.widget_mut::<TabBar>(id).unwrap().select(10);
    relayout(&mut ui, 400.0, &Style);
    ui.paint();
    assert_eq!(bar(&ui, id).scroll_offset(), 400.0, "clamped at max scroll");
    ui.widget_mut::<TabBar>(id).unwrap().select(1);
    relayout(&mut ui, 400.0, &Style);
    ui.paint();
    assert_eq!(
        bar(&ui, id).scroll_offset(),
        0.0,
        "scrolled back to the start"
    );
    // Clicking a visible tab also keeps it in view.
    let a = click(&mut ui, 30.0);
    assert_eq!(cmds(&a), [("select_tab".to_string(), json!({"id": 1}))]);
    assert_eq!(bar(&ui, id).scroll_offset(), 0.0);
}

#[test]
fn dirty_dot_and_hover_close_glyph() {
    let (mut ui, _id) = setup(vec![Tab::new(1, "a").with_dirty(true), Tab::new(2, "b")]);
    // Not hovered: the dirty tab shows the dot, the clean tab shows nothing.
    let mut t = texts(&mut ui);
    assert_eq!(text_strings(&mut ui), ["a", "●", "b"]);
    let dot = t.iter().find(|t| t.0 == "●").unwrap();
    assert_eq!(dot.2.color, Rgba::rgb(0, 0, 255), "dirty_color extra");
    // Hovering the dirty tab swaps the dot for the close cross.
    move_to(&mut ui, 30.0);
    t = texts(&mut ui);
    assert_eq!(text_strings(&mut ui), ["a", "×", "b"]);
    assert!(t.iter().all(|t| t.0 != "●"));
    // Hovering the clean tab shows the cross there; the dirty tab gets its dot back.
    move_to(&mut ui, 85.0);
    assert_eq!(text_strings(&mut ui), ["a", "●", "b", "×"]);
    // PointerLeave clears the hover.
    ui.dispatch(&Event::PointerLeave);
    assert_eq!(text_strings(&mut ui), ["a", "●", "b"]);
}

#[test]
fn selected_and_hover_backgrounds() {
    let (mut ui, _id) = setup(vec![Tab::new(1, "a").with_selected(true), Tab::new(2, "b")]);
    let sel = Rgba::rgb(255, 0, 0);
    let hov = Rgba::rgb(0, 255, 0);
    let r = rects(&mut ui);
    assert_eq!(r.len(), 1, "selected tab only");
    assert_eq!(r[0].1, sel);
    assert_eq!((r[0].0.x, r[0].0.w), (0.0, MIN_W));
    // Hovering the other tab paints hover_bg there; selected stays.
    move_to(&mut ui, 85.0);
    let r = rects(&mut ui);
    assert_eq!(r.len(), 2);
    assert!(r.iter().any(|r| r.1 == sel && r.0.x == 0.0));
    assert!(r.iter().any(|r| r.1 == hov && r.0.x == MIN_W));
    // Leaving the strip clears the hover background.
    ui.dispatch(&Event::PointerLeave);
    let r = rects(&mut ui);
    assert_eq!(r.len(), 1);
    assert_eq!(r[0].1, sel);
}

#[test]
fn transient_tab_title_is_italic() {
    let (mut ui, _id) = setup(vec![
        Tab::new(1, "a").with_transient(true),
        Tab::new(2, "b"),
    ]);
    let t = texts(&mut ui);
    assert!(t.iter().find(|t| t.0 == "a").unwrap().2.italic);
    assert!(!t.iter().find(|t| t.0 == "b").unwrap().2.italic);
}

#[test]
fn drag_past_half_a_neighbour_emits_move_tab_on_release() {
    let (mut ui, _id) = setup(vec![Tab::new(1, "a"), Tab::new(2, "b"), Tab::new(3, "c")]);
    // Drag tab 0 right, release past tab 1's midpoint (x = 120): moves to index 1.
    let mut a = down(&mut ui, 40.0, MouseButton::Left, 1);
    assert_eq!(cmds(&a), [("select_tab".to_string(), json!({"id": 1}))]);
    move_to(&mut ui, 121.0);
    a = up(&mut ui, 121.0, MouseButton::Left);
    assert_eq!(
        cmds(&a),
        [
            ("drag_tab_start".to_string(), json!({"id": 1})),
            ("move_tab".to_string(), json!({"id": 1, "index": 1}))
        ]
    );
    // Release before the neighbour's midpoint: no move.
    let a = down(&mut ui, 120.0, MouseButton::Left, 1);
    assert_eq!(cmds(&a), [("select_tab".to_string(), json!({"id": 2}))]);
    move_to(&mut ui, 110.0);
    let a = up(&mut ui, 110.0, MouseButton::Left);
    assert_eq!(
        cmds(&a),
        [("drag_tab_start".to_string(), json!({"id": 2}))],
        "released left of the midpoint: no move_tab"
    );
    // Drag tab 2 left past tab 1's midpoint: moves to index 1.
    let a = down(&mut ui, 200.0, MouseButton::Left, 1);
    assert_eq!(cmds(&a), [("select_tab".to_string(), json!({"id": 3}))]);
    move_to(&mut ui, 110.0);
    let a = up(&mut ui, 110.0, MouseButton::Left);
    assert_eq!(
        cmds(&a),
        [
            ("drag_tab_start".to_string(), json!({"id": 3})),
            ("move_tab".to_string(), json!({"id": 3, "index": 1}))
        ]
    );
    // Drag all the way right: index 2.
    down(&mut ui, 40.0, MouseButton::Left, 1);
    move_to(&mut ui, 300.0);
    let a = up(&mut ui, 300.0, MouseButton::Left);
    assert_eq!(
        cmds(&a),
        [
            ("drag_tab_start".to_string(), json!({"id": 1})),
            ("move_tab".to_string(), json!({"id": 1, "index": 2}))
        ]
    );
    // A plain click (no movement past the threshold) never emits move_tab.
    let mut a = click(&mut ui, 40.0);
    assert_eq!(cmds(&a), [("select_tab".to_string(), json!({"id": 1}))]);
    a.clear();
}

#[test]
fn drag_survives_a_tab_resync_and_announces_itself_once() {
    let tabs = || vec![Tab::new(1, "a"), Tab::new(2, "b"), Tab::new(3, "c")];
    let (mut ui, id) = setup(tabs());
    down(&mut ui, 130.0, MouseButton::Left, 1);
    // The app re-syncs the tabs (e.g. after select_tab) mid-drag.
    ui.widget_mut::<TabBar>(id).unwrap().set_tabs(tabs());
    move_to(&mut ui, 100.0);
    move_to(&mut ui, 30.0);
    let a = up(&mut ui, 30.0, MouseButton::Left);
    assert_eq!(
        cmds(&a),
        [
            ("drag_tab_start".to_string(), json!({"id": 2})),
            ("move_tab".to_string(), json!({"id": 2, "index": 0}))
        ]
    );
    // A tab that disappears mid-drag cancels it.
    down(&mut ui, 40.0, MouseButton::Left, 1);
    ui.widget_mut::<TabBar>(id)
        .unwrap()
        .set_tabs(vec![Tab::new(2, "b"), Tab::new(3, "c")]);
    move_to(&mut ui, 150.0);
    let a = up(&mut ui, 150.0, MouseButton::Left);
    assert!(cmds(&a).iter().all(|c| c.0 != "move_tab"), "{a:?}");
}

#[test]
fn releasing_far_below_the_strip_does_not_reorder_and_maps_insertion_points() {
    let (mut ui, id) = setup(vec![Tab::new(1, "a"), Tab::new(2, "b"), Tab::new(3, "c")]);
    down(&mut ui, 40.0, MouseButton::Left, 1);
    ui.dispatch(&Event::PointerMove(Point::new(150.0, 200.0)));
    ui.dispatch(&Event::PointerUp {
        pos: Point::new(150.0, 200.0),
        button: MouseButton::Left,
        mods: Mods::default(),
    });
    let a = ui.take_actions();
    assert_eq!(
        cmds(&a),
        [("drag_tab_start".to_string(), json!({"id": 1}))],
        "no move_tab when released far below the strip"
    );
    let content = ui.content_rect(id).unwrap();
    let b = bar(&ui, id);
    assert_eq!(b.insertion_index(content.x + 10.0, content), 0);
    assert_eq!(b.insertion_index(content.x + 100.0, content), 1);
    assert_eq!(b.insertion_index(content.x + 150.0, content), 2);
    assert_eq!(b.insertion_index(content.x + 399.0, content), 3);
    assert_eq!(b.boundary_x(0, content), content.x);
    assert_eq!(b.boundary_x(2, content), content.x + 2.0 * MIN_W);
    assert_eq!(b.boundary_x(3, content), content.x + 3.0 * MIN_W);
}

#[test]
fn set_tabs_and_selection_api() {
    let (mut ui, id) = setup(vec![]);
    {
        let b = ui.widget_mut::<TabBar>(id).unwrap();
        b.set_tabs(vec![
            Tab::new(1, "a"),
            Tab::new(2, "b").with_selected(true),
            Tab::new(3, "c").with_selected(true),
        ]);
        assert_eq!(b.tab_ids(), [1, 2, 3]);
        assert_eq!(
            b.selected(),
            Some(2),
            "at most one selected: the first wins"
        );
        b.select(3);
        assert_eq!(b.selected(), Some(3));
        b.select(99);
        assert_eq!(b.selected(), Some(3), "unknown id ignored");
        b.set_tabs(vec![Tab::new(1, "a")]);
        assert_eq!(b.selected(), None, "selection whose id is gone clears");
        b.set_tabs(vec![
            Tab::new(7, "f")
                .with_tooltip("tip")
                .with_dirty(true)
                .with_transient(true),
        ]);
        let t = &b.tabs()[0];
        assert_eq!(t.id, 7);
        assert_eq!(t.tooltip.as_deref(), Some("tip"));
        assert!(t.dirty && t.transient && !t.selected);
    }
    relayout(&mut ui, 400.0, &Style);
    assert_eq!(bar(&ui, id).tab_ids(), [7]);
}

#[test]
fn a_reorder_drag_shows_the_tab_under_the_pointer_and_opens_a_gap() {
    let (mut ui, _id) = setup(vec![Tab::new(1, "a"), Tab::new(2, "b"), Tab::new(3, "c")]);
    let at = |ui: &mut Ui| -> Vec<(String, f32)> {
        texts(ui)
            .into_iter()
            .filter(|(t, ..)| t.len() == 1 && t != "●" && t != "×")
            .map(|(t, p, _)| (t, p.x))
            .collect()
    };
    assert_eq!(
        at(&mut ui),
        [("a".into(), 10.0), ("b".into(), 90.0), ("c".into(), 170.0)]
    );
    // Grab "a" at x 40 and drag it to 130: past b's midpoint, so b slides
    // into slot 0 and a (drawn last, on top) follows the pointer.
    down(&mut ui, 40.0, MouseButton::Left, 1);
    move_to(&mut ui, 130.0);
    assert_eq!(
        at(&mut ui),
        [("b".into(), 10.0), ("c".into(), 170.0), ("a".into(), 100.0)]
    );
    // Far below the strip it is no reorder any more: normal layout.
    ui.dispatch(&Event::PointerMove(Point::new(130.0, 200.0)));
    assert_eq!(
        at(&mut ui),
        [("a".into(), 10.0), ("b".into(), 90.0), ("c".into(), 170.0)]
    );
    // Released: the layout is normal again (the app applies move_tab).
    move_to(&mut ui, 130.0);
    up(&mut ui, 130.0, MouseButton::Left);
    assert_eq!(
        at(&mut ui),
        [("a".into(), 10.0), ("b".into(), 90.0), ("c".into(), 170.0)]
    );
}

#[test]
fn primary_click_toggles_multi_selection_and_paints_it() {
    let (mut ui, id) = setup(vec![
        Tab::new(1, "a").with_selected(true),
        Tab::new(2, "b").with_also_selected(true),
        Tab::new(3, "c"),
    ]);
    let primary = if cfg!(target_os = "macos") {
        Mods {
            super_: true,
            ..Mods::default()
        }
    } else {
        Mods {
            ctrl: true,
            ..Mods::default()
        }
    };
    ui.dispatch(&Event::PointerDown {
        pos: Point::new(2.0 * MIN_W + 10.0, Y),
        button: MouseButton::Left,
        clicks: 1,
        mods: primary,
    });
    assert_eq!(
        cmds(&ui.take_actions()),
        [("toggle_tab_selection".to_string(), json!({"id": 3}))]
    );
    assert_eq!(bar(&ui, id).selected(), Some(1), "the app decides");
    ui.dispatch(&Event::PointerUp {
        pos: Point::new(2.0 * MIN_W + 10.0, Y),
        button: MouseButton::Left,
        mods: primary,
    });
    // Both the selected and the also-selected tab get the selected bg.
    let red = Rgba::rgb(255, 0, 0);
    let bgs: Vec<Rect> = rects(&mut ui)
        .into_iter()
        .filter(|(_, c)| *c == red)
        .map(|(r, _)| r)
        .collect();
    assert_eq!(bgs.len(), 2, "{bgs:?}");
    assert!(bgs.iter().any(|r| r.x < MIN_W) && bgs.iter().any(|r| r.x >= MIN_W));
}

fn tab_rects(ui: &Ui, id: NodeId) -> Vec<(f32, f32)> {
    let c = ui.content_rect(id).unwrap();
    (0..bar(ui, id).tabs().len())
        .map(|i| bar(ui, id).tab_rect(i, c).unwrap())
        .map(|r| (r.x, r.w))
        .collect()
}

#[test]
fn the_widest_tabs_shrink_first_down_to_the_minimum() {
    let tabs = || {
        vec![
            Tab::new(1, "a"),
            Tab::new(2, "x".repeat(50)),
            Tab::new(3, "y".repeat(50)),
        ]
    };
    // 80 + 240 + 240 = 560 fit.
    let (ui, id) = setup_w(560.0, tabs());
    assert_eq!(
        tab_rects(&ui, id),
        [(0.0, 80.0), (80.0, 240.0), (320.0, 240.0)]
    );
    // The two long ones share what the short one leaves.
    let (mut ui, id) = setup_w(400.0, tabs());
    assert_eq!(
        tab_rects(&ui, id),
        [(0.0, 80.0), (80.0, 160.0), (240.0, 160.0)]
    );
    // 160 - 38 = 122 px: 19 chars + "…" = 120 px.
    assert_eq!(texts(&mut ui)[1].0, format!("{}…", "x".repeat(19)));
    let (ui, id) = setup_w(240.0, tabs());
    assert_eq!(
        tab_rects(&ui, id),
        [(0.0, 80.0), (80.0, 80.0), (160.0, 80.0)]
    );
}

#[test]
fn tabs_without_room_are_stacked_at_both_ends() {
    let tabs: Vec<Tab> = (1..=20).map(|i| Tab::new(i, format!("t{i}"))).collect();
    let (mut ui, id) = setup(tabs);
    // At the start all of the stack is on the right: tabs 5, 6 and 7 as
    // strips, the rest without width; tab 4 has what is left.
    let r = tab_rects(&ui, id);
    assert_eq!(r[..4], [0.0, 80.0, 160.0, 240.0].map(|x| (x, 80.0)));
    assert_eq!(r[4], (320.0, 62.0));
    assert_eq!(r[5..8], [(382.0, 6.0), (388.0, 6.0), (394.0, 6.0)]);
    assert!(r[8..].iter().all(|r| *r == (400.0, 0.0)), "{r:?}");
    assert_eq!(text_strings(&mut ui), ["t1", "t2", "t3", "t4", "t5"]);

    // A tab in the middle: a stack on both sides, the tab fully visible.
    ui.widget_mut::<TabBar>(id).unwrap().select(10);
    relayout(&mut ui, 400.0, &Style);
    ui.paint();
    let r = tab_rects(&ui, id);
    assert_eq!(r[9], (302.0, 80.0));
    assert_eq!(r[10..13], [(382.0, 6.0), (388.0, 6.0), (394.0, 6.0)]);
    assert_eq!(r[2..5], [(0.0, 6.0), (6.0, 6.0), (12.0, 6.0)]);
    assert!(r[..2].iter().all(|r| *r == (0.0, 0.0)), "{r:?}");
    // The strips are lines in the title colour, three on each side.
    let lines = rects(&mut ui).iter().filter(|(r, _)| r.w == 1.0).count();
    assert_eq!(lines, 6);
    // The tabs always fill the bar without a gap.
    for (a, b) in r.iter().zip(&r[1..]) {
        assert_eq!(a.0 + a.1, b.0, "{r:?}");
    }

    // A strip can't be closed by a click, only selected; then it is in view.
    let a = click(&mut ui, 397.0);
    assert_eq!(cmds(&a), [("select_tab".to_string(), json!({"id": 13}))]);
    ui.paint();
    assert_eq!(tab_rects(&ui, id)[12].1, MIN_W);
}

#[test]
fn the_wheel_may_move_the_selected_tab_into_a_stack() {
    let mut tabs: Vec<Tab> = (1..=20).map(|i| Tab::new(i, format!("t{i}"))).collect();
    tabs[0].selected = true;
    let (mut ui, id) = setup(tabs);
    ui.paint();
    ui.dispatch(&Event::Scroll {
        pos: Point::new(100.0, Y),
        delta: Point::new(500.0, 0.0),
    });
    ui.paint();
    assert_eq!(bar(&ui, id).scroll_offset(), 500.0);
    // Selecting brings it back.
    ui.widget_mut::<TabBar>(id).unwrap().select(2);
    relayout(&mut ui, 400.0, &Style);
    ui.paint();
    assert_eq!(tab_rects(&ui, id)[1], (6.0, MIN_W));
}

#[test]
fn a_tab_can_be_dragged_along_a_full_bar() {
    let tabs: Vec<Tab> = (1..=20).map(|i| Tab::new(i, format!("t{i}"))).collect();
    let (mut ui, _id) = setup(tabs);
    down(&mut ui, 40.0, MouseButton::Left, 1);
    move_to(&mut ui, 210.0);
    ui.paint();
    let a = up(&mut ui, 210.0, MouseButton::Left);
    assert_eq!(
        cmds(&a)[1],
        ("move_tab".to_string(), json!({"id": 1, "index": 2}))
    );
}
