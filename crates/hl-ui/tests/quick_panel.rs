use hl_style::Rgba;
use hl_ui::widgets::Container;
use hl_ui::widgets::quick_panel::{QuickPanel, QuickPanelItem};
use hl_ui::widgets::text_line::TextLine;
use hl_ui::*;
use serde_json::json;

const MATCH: Rgba = Rgba::rgb(255, 0, 0);

struct Style;
impl StyleResolver for Style {
    fn resolve(&self, path: &[ElementRef<'_>]) -> ElementStyle {
        let mut s = ElementStyle {
            fg: Some(Rgba::WHITE),
            ..ElementStyle::default()
        };
        if path.last().unwrap().class == "quick_panel" {
            s.extra.insert("match_fg".into(), json!("#ff0000"));
        }
        s
    }
}

fn relayout(ui: &mut Ui) {
    ui.set_viewport(Size::new(1000.0, 800.0), 1.0, 10.0);
    let mut text = MonoMeasure;
    ui.layout(&mut LayoutEnv {
        styles: &Style,
        text: &mut text,
    });
}

fn items(names: &[&str]) -> Vec<QuickPanelItem> {
    names.iter().map(|n| QuickPanelItem::new(*n)).collect()
}

/// Panel at x=100, y=20, width 600; input 28 px; rows 26 px.
fn setup(items: Vec<QuickPanelItem>) -> (Ui, NodeId) {
    setup_with(QuickPanel::new(items))
}

fn setup_with(panel: QuickPanel) -> (Ui, NodeId) {
    let mut ui = Ui::new("window", Container);
    let root = ui.root();
    let id = QuickPanel::build_with(
        &mut ui,
        root,
        Rect::new(100.0, 20.0, 600.0, 0.0),
        panel,
        "Go",
    );
    sync(&mut ui, id);
    (ui, id)
}

/// Sync and relayout; returns all actions (including the highlight from sync).
fn sync(ui: &mut Ui, id: NodeId) -> Vec<Action> {
    let mut acts = ui.take_actions();
    acts.extend(QuickPanel::sync(ui, id));
    relayout(ui);
    acts
}

fn type_text(ui: &mut Ui, id: NodeId, s: &str) -> Vec<Action> {
    assert!(ui.dispatch(&Event::Text(s.into())));
    sync(ui, id)
}

fn press(ui: &mut Ui, id: NodeId, code: KeyCode) -> Vec<Action> {
    ui.dispatch(&Event::Key(KeyInput {
        code,
        mods: Mods::default(),
    }));
    sync(ui, id)
}

fn panel(ui: &Ui, id: NodeId) -> &QuickPanel {
    ui.widget::<QuickPanel>(id).unwrap()
}

fn cmds(acts: &[Action]) -> Vec<(String, serde_json::Value)> {
    acts.iter()
        .map(|a| (a.command.clone(), a.args.clone()))
        .collect()
}

fn texts(ui: &mut Ui) -> Vec<(String, Point, Rgba)> {
    ui.paint()
        .cmds
        .iter()
        .filter_map(|c| match c {
            DrawCmd::Text {
                text,
                origin,
                style,
            } if text != "Go" => Some((text.clone(), *origin, style.color)),
            _ => None,
        })
        .collect()
}

fn row_centre(i: usize) -> Point {
    Point::new(300.0, 20.0 + 28.0 + 26.0 * i as f32 + 13.0)
}

#[test]
fn build_creates_panel_and_focused_input() {
    let (ui, id) = setup(items(&["a", "b"]));
    let kids = ui.children(id);
    assert_eq!(kids.len(), 1);
    assert_eq!(ui.class(id), Some("quick_panel"));
    assert_eq!(ui.class(kids[0]), Some("text_line_control"));
    assert_eq!(ui.focused(), Some(kids[0]));
    assert!(ui.widget::<TextLine>(kids[0]).is_some());
    // Fitted height: input + 2 rows.
    assert_eq!(
        ui.rect(id).unwrap(),
        Rect::new(100.0, 20.0, 600.0, 28.0 + 52.0)
    );
}

#[test]
fn empty_query_keeps_original_order_and_first_highlight() {
    let (mut ui, id) = setup(items(&["zeta", "alpha", "mid"]));
    assert_eq!(panel(&ui, id).filtered_indices(), [0, 1, 2]);
    assert_eq!(panel(&ui, id).selected_index(), Some(0));
    // The first sync already ran in setup; its highlight was consumed there.
    assert!(sync(&mut ui, id).is_empty());
    let t: Vec<_> = texts(&mut ui).into_iter().map(|t| t.0).collect();
    assert_eq!(t, ["zeta", "alpha", "mid"]);
}

#[test]
fn initial_highlight_is_emitted_once() {
    let mut ui = Ui::new("window", Container);
    let root = ui.root();
    let id = QuickPanel::build(
        &mut ui,
        root,
        Rect::new(0.0, 0.0, 300.0, 0.0),
        items(&["a", "b"]),
        "",
    );
    let first = QuickPanel::sync(&mut ui, id).unwrap();
    assert_eq!(first.command, "quick_panel_highlight");
    assert_eq!(first.args, json!({"index": 0}));
    assert!(QuickPanel::sync(&mut ui, id).is_none());
}

#[test]
fn filtering_ranks_and_emits_highlight_with_original_index() {
    let (mut ui, id) = setup(items(&["Toggle Comment", "Git Graph", "Grep", "xyz"]));
    let acts = type_text(&mut ui, id, "gr");
    assert_eq!(panel(&ui, id).query(), "gr");
    let order = panel(&ui, id).filtered_indices();
    assert!(!order.contains(&3), "xyz filtered out: {order:?}");
    assert_eq!(
        order[0], 2,
        "Grep (short prefix match) ranks first: {order:?}"
    );
    assert_eq!(
        cmds(&acts),
        [("quick_panel_highlight".to_string(), json!({"index": 2}))]
    );
    assert_eq!(panel(&ui, id).selected_index(), Some(2));
    // Same query again does not re-emit.
    assert!(sync(&mut ui, id).is_empty());
}

#[test]
fn matched_characters_are_painted_in_match_colour() {
    let (mut ui, id) = setup(items(&["Grep", "xyz"]));
    type_text(&mut ui, id, "gp");
    let t = texts(&mut ui);
    let rows: Vec<_> = t.iter().filter(|t| t.0 != "xyz").collect();
    // "G" "re" "p"? query gp matches G (0) and p (3): runs G | re | p.
    let matched: Vec<&str> = rows
        .iter()
        .filter(|t| t.2 == MATCH)
        .map(|t| t.0.as_str())
        .collect();
    assert_eq!(matched, ["G", "p"]);
    let plain: Vec<&str> = rows
        .iter()
        .filter(|t| t.2 == Rgba::WHITE && !t.0.is_empty())
        .map(|t| t.0.as_str())
        .collect();
    assert!(plain.contains(&"re"));
    assert!(!t.iter().any(|t| t.0 == "xyz"));
    // Runs are positioned by measured prefix widths: "re" starts after "G".
    let g = rows.iter().find(|t| t.0 == "G").unwrap();
    let re = rows.iter().find(|t| t.0 == "re").unwrap();
    let p = rows.iter().find(|t| t.0 == "p").unwrap();
    assert_eq!(re.1.x - g.1.x, 6.0);
    assert_eq!(p.1.x - g.1.x, 18.0);
}

#[test]
fn navigation_wraps_and_pages() {
    let names: Vec<String> = (0..30).map(|i| format!("item{i:02}")).collect();
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let (mut ui, id) = setup(items(&refs));
    let acts = press(&mut ui, id, KeyCode::Up);
    assert_eq!(panel(&ui, id).selected_index(), Some(29));
    assert_eq!(
        cmds(&acts),
        [("quick_panel_highlight".to_string(), json!({"index": 29}))]
    );
    assert_eq!(
        panel(&ui, id).scroll_top(),
        18,
        "selected row scrolled into view"
    );
    press(&mut ui, id, KeyCode::Down);
    assert_eq!(panel(&ui, id).selected_index(), Some(0));
    assert_eq!(panel(&ui, id).scroll_top(), 0);
    press(&mut ui, id, KeyCode::Down);
    assert_eq!(panel(&ui, id).selected_index(), Some(1));
    press(&mut ui, id, KeyCode::PageDown);
    assert_eq!(panel(&ui, id).selected_index(), Some(13));
    press(&mut ui, id, KeyCode::PageDown);
    press(&mut ui, id, KeyCode::PageDown);
    assert_eq!(panel(&ui, id).selected_index(), Some(29), "page clamps");
    press(&mut ui, id, KeyCode::PageUp);
    assert_eq!(panel(&ui, id).selected_index(), Some(17));
    for _ in 0..10 {
        press(&mut ui, id, KeyCode::PageUp);
    }
    assert_eq!(panel(&ui, id).selected_index(), Some(0));
}

#[test]
fn enter_and_escape_emit_original_indices() {
    let (mut ui, id) = setup(items(&["alpha", "beta", "gamma"]));
    type_text(&mut ui, id, "gam");
    ui.take_actions();
    assert!(ui.dispatch(&Event::Key(KeyInput {
        code: KeyCode::Enter,
        mods: Mods::default()
    })));
    assert_eq!(
        cmds(&ui.take_actions()),
        [("quick_panel_select".to_string(), json!({"index": 2}))]
    );
    assert!(ui.dispatch(&Event::Key(KeyInput {
        code: KeyCode::Escape,
        mods: Mods::default()
    })));
    assert_eq!(
        cmds(&ui.take_actions()),
        [("quick_panel_cancel".to_string(), json!({}))]
    );
    // No matches: Enter does nothing, Escape still cancels.
    type_text(&mut ui, id, "qqqq");
    assert_eq!(panel(&ui, id).selected_index(), None);
    ui.take_actions();
    ui.dispatch(&Event::Key(KeyInput {
        code: KeyCode::Enter,
        mods: Mods::default(),
    }));
    assert!(ui.take_actions().is_empty());
    // Arrow keys on an empty list are consumed without panicking.
    assert!(ui.dispatch(&Event::Key(KeyInput {
        code: KeyCode::Down,
        mods: Mods::default()
    })));
}

#[test]
fn text_editing_keys_stay_in_the_input() {
    let (mut ui, id) = setup(items(&["alpha"]));
    type_text(&mut ui, id, "al");
    ui.dispatch(&Event::Key(KeyInput {
        code: KeyCode::Backspace,
        mods: Mods::default(),
    }));
    sync(&mut ui, id);
    assert_eq!(panel(&ui, id).query(), "a");
    assert!(ui.take_actions().is_empty());
}

#[test]
fn hover_and_click_select() {
    let (mut ui, id) = setup(items(&["alpha", "beta", "gamma"]));
    ui.take_actions();
    let sel_rects = |ui: &mut Ui| -> Vec<Rect> {
        ui.paint()
            .cmds
            .iter()
            .filter_map(|c| match c {
                DrawCmd::Rect { rect, color, .. } if rect.w == 600.0 && color.a != 255 => {
                    Some(*rect)
                }
                _ => None,
            })
            .collect()
    };
    // Selected row only (row 0).
    assert_eq!(sel_rects(&mut ui).len(), 1);
    ui.dispatch(&Event::PointerMove(row_centre(2)));
    let rects = sel_rects(&mut ui);
    assert_eq!(rects.len(), 2, "selected + hovered");
    assert!(rects.iter().any(|r| r.y == 48.0 + 52.0));
    // Hover alone never emits.
    assert!(ui.take_actions().is_empty());
    // Moving off the panel clears the hover paint.
    ui.dispatch(&Event::PointerMove(Point::new(900.0, 700.0)));
    assert_eq!(sel_rects(&mut ui).len(), 1);

    let down = Event::PointerDown {
        pos: row_centre(1),
        button: MouseButton::Left,
        clicks: 1,
        mods: Mods::default(),
    };
    let up = Event::PointerUp {
        pos: row_centre(1),
        button: MouseButton::Left,
        mods: Mods::default(),
    };
    assert!(ui.dispatch(&down));
    assert_eq!(ui.focused(), Some(ui.children(id)[0]), "input keeps focus");
    assert!(ui.dispatch(&up));
    assert_eq!(
        cmds(&ui.take_actions()),
        [
            ("quick_panel_highlight".to_string(), json!({"index": 1})),
            ("quick_panel_select".to_string(), json!({"index": 1})),
        ]
    );
    assert_eq!(panel(&ui, id).selected_index(), Some(1));

    // Press on one row, release on another: no select.
    ui.dispatch(&Event::PointerDown {
        pos: row_centre(0),
        button: MouseButton::Left,
        clicks: 1,
        mods: Mods::default(),
    });
    ui.dispatch(&Event::PointerUp {
        pos: row_centre(2),
        button: MouseButton::Left,
        mods: Mods::default(),
    });
    let acts = cmds(&ui.take_actions());
    assert_eq!(
        acts,
        [("quick_panel_highlight".to_string(), json!({"index": 0}))]
    );
}

#[test]
fn click_uses_original_index_when_filtered() {
    let (mut ui, id) = setup(items(&["alpha", "beta", "gamma", "delta"]));
    type_text(&mut ui, id, "ta");
    let order = panel(&ui, id).filtered_indices();
    assert_eq!(order.len(), 2); // beta, delta
    ui.take_actions();
    let pos = row_centre(1);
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
    let acts = ui.take_actions();
    let select = acts
        .iter()
        .find(|a| a.command == "quick_panel_select")
        .unwrap();
    assert_eq!(select.args["index"], order[1]);
}

#[test]
fn only_visible_rows_are_painted_and_wheel_scrolls() {
    let names: Vec<String> = (0..100).map(|i| format!("row{i:03}")).collect();
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let (mut ui, id) = setup_with(QuickPanel::new(items(&refs)).with_max_rows(5));
    let t: Vec<String> = texts(&mut ui).into_iter().map(|t| t.0).collect();
    assert_eq!(t, ["row000", "row001", "row002", "row003", "row004"]);
    assert_eq!(ui.rect(id).unwrap().h, 28.0 + 5.0 * 26.0);
    // Scroll by two rows (52 px).
    ui.dispatch(&Event::Scroll {
        pos: row_centre(1),
        delta: Point::new(0.0, 52.0),
    });
    relayout(&mut ui);
    let t: Vec<String> = texts(&mut ui).into_iter().map(|t| t.0).collect();
    assert_eq!(t, ["row002", "row003", "row004", "row005", "row006"]);
    // The selection (row 0) is off-screen; no selected rect is painted.
    // Scrolling cannot go past the end.
    for _ in 0..200 {
        ui.dispatch(&Event::Scroll {
            pos: row_centre(1),
            delta: Point::new(0.0, 100.0),
        });
    }
    assert_eq!(panel(&ui, id).scroll_top(), 95);
    // Scroll over the input is not handled.
    assert!(!ui.dispatch(&Event::Scroll {
        pos: Point::new(300.0, 30.0),
        delta: Point::new(0.0, 10.0),
    }));
}

#[test]
fn set_items_resets_selection_and_keeps_query() {
    let (mut ui, id) = setup(items(&["alpha", "beta", "gamma"]));
    press(&mut ui, id, KeyCode::Down);
    press(&mut ui, id, KeyCode::Down);
    assert_eq!(panel(&ui, id).selected_index(), Some(2));
    ui.widget_mut::<QuickPanel>(id)
        .unwrap()
        .set_items(items(&["one", "two"]));
    let acts = sync(&mut ui, id);
    assert_eq!(panel(&ui, id).selected_index(), Some(0));
    assert_eq!(panel(&ui, id).filtered_indices(), [0, 1]);
    assert_eq!(
        cmds(&acts),
        [("quick_panel_highlight".to_string(), json!({"index": 0}))]
    );
    assert_eq!(ui.rect(id).unwrap().h, 28.0 + 2.0 * 26.0);
    // With a query in place, new items are filtered by it.
    type_text(&mut ui, id, "tw");
    ui.widget_mut::<QuickPanel>(id)
        .unwrap()
        .set_items(items(&["twelve", "two", "three", "tw"]));
    sync(&mut ui, id);
    assert_eq!(panel(&ui, id).query(), "tw");
    assert!(!panel(&ui, id).filtered_indices().contains(&2));
    assert_eq!(
        panel(&ui, id).selected_index(),
        Some(panel(&ui, id).filtered_indices()[0])
    );
}

#[test]
fn height_fits_rows_and_details() {
    let list = vec![
        QuickPanelItem::new("one")
            .with_details(["detail a", "detail b"])
            .with_annotation("⌘P")
            .with_kind("f", "Function"),
        QuickPanelItem::new("two"),
    ];
    let (mut ui, id) = setup(list);
    // 28 input + 2 rows × (26 + 2 × 18).
    assert_eq!(ui.rect(id).unwrap().h, 28.0 + 2.0 * 62.0);
    let t = texts(&mut ui);
    let names: Vec<&str> = t.iter().map(|t| t.0.as_str()).collect();
    assert!(names.contains(&"detail a") && names.contains(&"detail b"));
    assert!(names.contains(&"f"), "kind letter");
    // Annotation is right-aligned: its right edge is 8 px inside the panel.
    let a = t.iter().find(|t| t.0 == "⌘P").unwrap();
    assert_eq!(a.1.x + 2.0 * 6.0, 100.0 + 600.0 - 8.0);
    type_text(&mut ui, id, "zzz");
    assert_eq!(ui.rect(id).unwrap().h, 28.0, "no matches: input only");
}

#[test]
fn path_matching_option() {
    let list = items(&["src/main.rs", "docs/main_guide.md", "README.md"]);
    let (mut ui, id) = setup_with(QuickPanel::new(list).with_path_matching(true));
    type_text(&mut ui, id, "main");
    let order = panel(&ui, id).filtered_indices();
    assert_eq!(order.len(), 2);
    assert!(order.contains(&0) && order.contains(&1));
}

#[test]
fn top_centre_placement() {
    let r = QuickPanel::top_centre(1000.0);
    assert_eq!((r.x, r.w), (200.0, 600.0));
    let r = QuickPanel::top_centre(2000.0);
    assert_eq!(r.w, 700.0);
    assert_eq!(r.x, 650.0);
}
