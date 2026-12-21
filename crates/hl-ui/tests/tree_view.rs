use hl_style::Rgba;
use hl_ui::widgets::Container;
use hl_ui::widgets::tree_view::{Entry, EntryKind, TreeView};
use hl_ui::*;
use serde_json::json;

struct Style;

impl StyleResolver for Style {
    fn resolve(&self, _path: &[ElementRef<'_>]) -> ElementStyle {
        ElementStyle {
            fg: Some(Rgba::WHITE),
            ..ElementStyle::default()
        }
    }
}

/// Row height with the 10px test font: text 12.5 + 2 * 4 padding.
const ROW: f32 = 20.5;

fn sample() -> Vec<Entry> {
    vec![
        Entry::folder(1, "proj").with_children(vec![
            Entry::folder(2, "src"),
            Entry::file(3, "a.rs").with_path("/p/a.rs"),
            Entry::file(4, "b.rs").with_attr("ignored"),
            Entry::folder(5, "docs").with_children(vec![Entry::file(6, "x.md")]),
        ]),
        Entry::folder(10, "other").with_children(vec![]),
    ]
}

fn setup(height: f32, roots: Vec<Entry>) -> (Ui, NodeId) {
    let mut ui = Ui::new("window", Container);
    let root = ui.root();
    let tree = ui
        .add(
            root,
            "sidebar_tree",
            LayoutStyle {
                width: Length::Fixed(200.0),
                height: Length::Fixed(height),
                clip: true,
                ..LayoutStyle::default()
            },
            TreeView::new(),
        )
        .unwrap();
    ui.widget_mut::<TreeView>(tree).unwrap().set_roots(roots);
    relayout(&mut ui);
    (ui, tree)
}

fn relayout(ui: &mut Ui) {
    ui.set_viewport(Size::new(400.0, 400.0), 1.0, 10.0);
    let mut text = MonoMeasure;
    ui.layout(&mut LayoutEnv {
        styles: &Style,
        text: &mut text,
    });
}

fn tv(ui: &mut Ui, id: NodeId) -> &mut TreeView {
    ui.widget_mut::<TreeView>(id).unwrap()
}

fn click(ui: &mut Ui, x: f32, y: f32, clicks: u8, button: MouseButton) {
    let pos = Point::new(x, y);
    ui.dispatch(&Event::PointerDown {
        pos,
        button,
        clicks,
        mods: Mods::default(),
    });
    ui.dispatch(&Event::PointerUp {
        pos,
        button,
        mods: Mods::default(),
    });
}

fn row_y(row: usize) -> f32 {
    row as f32 * ROW + 5.0
}

fn key(ui: &mut Ui, code: KeyCode) {
    ui.dispatch(&Event::Key(KeyInput {
        code,
        mods: Mods::default(),
    }));
}

fn ids(ui: &Ui, id: NodeId) -> Vec<u64> {
    ui.widget::<TreeView>(id)
        .unwrap()
        .visible_rows()
        .iter()
        .map(|r| r.0)
        .collect()
}

fn texts(ui: &mut Ui) -> Vec<String> {
    ui.paint()
        .cmds
        .iter()
        .filter_map(|c| match c {
            DrawCmd::Text { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn flattening_follows_expansion() {
    let (mut ui, t) = setup(300.0, sample());
    assert_eq!(ids(&ui, t), [1, 10]);
    assert!(!tv(&mut ui, t).expand(1), "root is loaded");
    assert_eq!(ids(&ui, t), [1, 2, 3, 4, 5, 10]);
    tv(&mut ui, t).expand(5);
    assert_eq!(ids(&ui, t), [1, 2, 3, 4, 5, 6, 10]);
    let depths: Vec<usize> = tv(&mut ui, t).visible_rows().iter().map(|r| r.1).collect();
    assert_eq!(depths, [0, 1, 1, 1, 1, 2, 0]);
    tv(&mut ui, t).collapse(1);
    assert_eq!(ids(&ui, t), [1, 10]);
    // Expansion is remembered across collapse.
    tv(&mut ui, t).expand(1);
    assert_eq!(ids(&ui, t), [1, 2, 3, 4, 5, 6, 10]);
    assert_eq!(tv(&mut ui, t).node(3).unwrap().entry.kind, EntryKind::File);
    assert!(!tv(&mut ui, t).expand(3), "files do not expand");
}

#[test]
fn merge_children_keeps_expanded_subfolders() {
    let (mut ui, t) = setup(300.0, sample());
    tv(&mut ui, t).expand(1);
    tv(&mut ui, t).expand(5);
    assert_eq!(ids(&ui, t), [1, 2, 3, 4, 5, 6, 10]);
    // b.rs gone, n.rs new; docs keeps its loaded, expanded children.
    assert!(tv(&mut ui, t).merge_children(
        1,
        vec![
            Entry::folder(2, "src"),
            Entry::file(3, "a.rs"),
            Entry::folder(5, "docs"),
            Entry::file(20, "n.rs"),
        ],
    ));
    assert_eq!(ids(&ui, t), [1, 2, 3, 5, 6, 20, 10]);
    assert!(tv(&mut ui, t).node(4).is_none());
    assert!(tv(&mut ui, t).is_expanded(5));
    assert!(!tv(&mut ui, t).merge_children(3, vec![]), "not a folder");
}

#[test]
fn multiple_roots_and_lazy_set_children() {
    let (mut ui, t) = setup(300.0, vec![Entry::folder(1, "a"), Entry::folder(2, "b")]);
    assert!(tv(&mut ui, t).expand(1), "unloaded folder needs loading");
    assert_eq!(ids(&ui, t), [1, 2]);
    assert!(tv(&mut ui, t).set_children(1, vec![Entry::file(7, "f")]));
    assert_eq!(ids(&ui, t), [1, 7, 2]);
    assert!(tv(&mut ui, t).node(1).unwrap().loaded);
    // Replacing drops old descendants; selection on a removed entry clears.
    tv(&mut ui, t).select(Some(7));
    tv(&mut ui, t).set_children(1, vec![Entry::file(8, "g")]);
    assert_eq!(ids(&ui, t), [1, 8, 2]);
    assert_eq!(tv(&mut ui, t).selected(), None);
    assert!(tv(&mut ui, t).node(7).is_none());
    assert!(!tv(&mut ui, t).set_children(8, vec![]), "not a folder");
    assert!(!tv(&mut ui, t).set_children(99, vec![]));
}

#[test]
fn virtualization_paints_only_visible_rows() {
    let files: Vec<Entry> = (0..100_000u64)
        .map(|i| Entry::file(i + 2, format!("f{i}")))
        .collect();
    let (mut ui, t) = setup(100.0, vec![Entry::folder(1, "big").with_children(files)]);
    tv(&mut ui, t).expand(1);
    assert_eq!(tv(&mut ui, t).visible_rows().len(), 100_001);
    let list = texts(&mut ui);
    // 100 / 20.5 -> 5 rows visible (row 0's chevron is an image).
    assert_eq!(list.len(), 5);
    assert_eq!(list[0], "big");
    assert_eq!(list[1], "f0");
    // Scroll far down: still just a few rows, different ones.
    tv(&mut ui, t).set_scroll_offset(50_000.0 * ROW);
    let list = texts(&mut ui);
    assert!(list.len() <= 6 && list.len() >= 5);
    assert!(list.iter().any(|s| s == "f49999"));
    // Painting is clipped to the node.
    let cmds = ui.paint().cmds;
    assert!(
        cmds.iter()
            .any(|c| matches!(c, DrawCmd::PushClip(r) if r.w == 200.0 && r.h == 100.0))
    );
}

#[test]
fn scroll_events_clamp() {
    let (mut ui, t) = setup(100.0, sample());
    tv(&mut ui, t).expand(1);
    tv(&mut ui, t).expand(5);
    ui.paint();
    let total = 7.0 * ROW;
    let max = total - 100.0;
    ui.dispatch(&Event::Scroll {
        pos: Point::new(10.0, 10.0),
        delta: Point::new(0.0, 30.0),
    });
    assert_eq!(tv(&mut ui, t).scroll_offset(), 30.0);
    ui.dispatch(&Event::Scroll {
        pos: Point::new(10.0, 10.0),
        delta: Point::new(0.0, 10_000.0),
    });
    assert_eq!(tv(&mut ui, t).scroll_offset(), max);
    ui.dispatch(&Event::Scroll {
        pos: Point::new(10.0, 10.0),
        delta: Point::new(0.0, -10_000.0),
    });
    assert_eq!(tv(&mut ui, t).scroll_offset(), 0.0);
    // Content shorter than the viewport never scrolls.
    let (mut ui2, t2) = setup(300.0, sample());
    ui2.dispatch(&Event::Scroll {
        pos: Point::new(10.0, 10.0),
        delta: Point::new(0.0, 50.0),
    });
    assert_eq!(tv(&mut ui2, t2).scroll_offset(), 0.0);
}

#[test]
fn scroll_clamps_when_content_shrinks() {
    let (mut ui, t) = setup(100.0, sample());
    tv(&mut ui, t).expand(1);
    ui.paint();
    tv(&mut ui, t).set_scroll_offset(1000.0);
    let before = tv(&mut ui, t).scroll_offset();
    assert!(before > 0.0);
    tv(&mut ui, t).collapse(1);
    assert_eq!(tv(&mut ui, t).scroll_offset(), 0.0);
}

#[test]
fn hit_row_accounts_for_scroll() {
    let (mut ui, t) = setup(100.0, sample());
    tv(&mut ui, t).expand(1);
    let content = ui.content_rect(t).unwrap();
    let w = ui.widget::<TreeView>(t).unwrap();
    assert_eq!(w.hit_row(Point::new(5.0, 1.0), content), Some(0));
    assert_eq!(w.hit_row(Point::new(5.0, ROW + 1.0), content), Some(1));
    assert_eq!(
        w.hit_row(Point::new(5.0, 3.0 * ROW + 1.0), content),
        Some(3)
    );
    assert_eq!(w.hit_row(Point::new(500.0, 1.0), content), None, "outside");
    tv(&mut ui, t).set_scroll_offset(ROW);
    let w = ui.widget::<TreeView>(t).unwrap();
    assert_eq!(w.hit_row(Point::new(5.0, 1.0), content), Some(1));
    // Below the last row (6 rows, viewport 100 px tall, offset 1 row).
    let (ui3, t3) = setup(300.0, sample());
    let c3 = ui3.content_rect(t3).unwrap();
    let w3 = ui3.widget::<TreeView>(t3).unwrap();
    assert_eq!(w3.hit_row(Point::new(5.0, 2.0 * ROW + 1.0), c3), None);
}

#[test]
fn click_selects_and_single_click_file_opens_transient() {
    let (mut ui, t) = setup(300.0, sample());
    tv(&mut ui, t).expand(1);
    // Row 2 = a.rs (id 3), depth 1.
    click(&mut ui, 60.0, row_y(2), 1, MouseButton::Left);
    assert_eq!(tv(&mut ui, t).selected(), Some(3));
    assert_eq!(ui.focused(), Some(t), "tree takes focus");
    let a = ui.take_actions();
    assert_eq!(a.len(), 1);
    assert_eq!(a[0].command, "open_file");
    assert_eq!(
        a[0].args,
        json!({"id": 3, "path": "/p/a.rs", "transient": true})
    );
    // Entry without a path.
    click(&mut ui, 60.0, row_y(3), 1, MouseButton::Left);
    assert_eq!(
        ui.take_actions()[0].args,
        json!({"id": 4, "transient": true})
    );
}

#[test]
fn double_click_file_opens_permanently() {
    let (mut ui, t) = setup(300.0, sample());
    tv(&mut ui, t).expand(1);
    click(&mut ui, 60.0, row_y(2), 2, MouseButton::Left);
    let a = ui.take_actions();
    assert_eq!(a[0].command, "open_file");
    assert_eq!(a[0].args, json!({"id": 3, "path": "/p/a.rs"}));
}

#[test]
fn folder_single_click_anywhere_toggles_double_click_does_not_undo() {
    let (mut ui, t) = setup(300.0, sample());
    // Single click on the label of folder 1 expands it (Sublime behaviour).
    click(&mut ui, 60.0, row_y(0), 1, MouseButton::Left);
    assert_eq!(tv(&mut ui, t).selected(), Some(1));
    assert!(tv(&mut ui, t).is_expanded(1));
    assert_eq!(ids(&ui, t), [1, 2, 3, 4, 5, 10]);
    assert!(ui.take_actions().is_empty(), "loaded: no load_folder");
    // The triangle works too, and toggles back.
    click(&mut ui, 4.0, row_y(0), 1, MouseButton::Left);
    assert!(!tv(&mut ui, t).is_expanded(1));
    // A double click is first click (toggle) + second click (no-op),
    // so it ends expanded rather than flipping twice.
    click(&mut ui, 60.0, row_y(0), 1, MouseButton::Left);
    click(&mut ui, 60.0, row_y(0), 2, MouseButton::Left);
    assert!(tv(&mut ui, t).is_expanded(1));
    // A depth-1 folder (docs, row 4) toggles from anywhere on its row.
    click(&mut ui, 150.0, row_y(4), 1, MouseButton::Left);
    assert!(tv(&mut ui, t).is_expanded(5));
}

#[test]
fn chevron_toggle_mode_opens_folder_rows_and_toggles_only_on_the_chevron() {
    let (mut ui, t) = setup(300.0, sample());
    let tree = std::mem::take(tv(&mut ui, t)).with_chevron_toggle();
    *tv(&mut ui, t) = tree;
    tv(&mut ui, t).set_roots(sample());
    relayout(&mut ui);
    // A click on the label selects and opens the folder row, transiently,
    // without toggling it.
    click(&mut ui, 60.0, row_y(0), 1, MouseButton::Left);
    assert_eq!(tv(&mut ui, t).selected(), Some(1));
    assert!(!tv(&mut ui, t).is_expanded(1));
    let a = ui.take_actions();
    assert_eq!(a[0].command, "open_file");
    assert_eq!(a[0].args, json!({"id": 1, "transient": true}));
    // A double click opens it for good, still without toggling.
    click(&mut ui, 60.0, row_y(0), 2, MouseButton::Left);
    assert!(!tv(&mut ui, t).is_expanded(1));
    assert_eq!(ui.take_actions()[0].args, json!({"id": 1}));
    // The chevron toggles on every click and emits nothing.
    click(&mut ui, 4.0, row_y(0), 1, MouseButton::Left);
    assert!(tv(&mut ui, t).is_expanded(1));
    click(&mut ui, 4.0, row_y(0), 2, MouseButton::Left);
    assert!(!tv(&mut ui, t).is_expanded(1));
    assert!(ui.take_actions().is_empty());
}

#[test]
fn expanding_unloaded_folder_emits_load_folder() {
    let (mut ui, t) = setup(300.0, sample());
    tv(&mut ui, t).expand(1);
    // Folder 2 (src) is unloaded: triangle click at depth 1.
    click(&mut ui, 15.0, row_y(1), 1, MouseButton::Left);
    assert!(tv(&mut ui, t).is_expanded(2));
    let a = ui.take_actions();
    assert_eq!(a.len(), 1);
    assert_eq!(a[0].command, "load_folder");
    assert_eq!(a[0].args, json!({"id": 2}));
    // App answers; the children appear.
    tv(&mut ui, t).set_children(2, vec![Entry::file(20, "m.rs")]);
    assert_eq!(ids(&ui, t), [1, 2, 20, 3, 4, 5, 10]);
    // Collapse and re-expand: loaded now, no second request.
    click(&mut ui, 15.0, row_y(1), 1, MouseButton::Left);
    click(&mut ui, 15.0, row_y(1), 1, MouseButton::Left);
    assert!(ui.take_actions().is_empty());
}

#[test]
fn right_click_emits_context_menu() {
    let (mut ui, t) = setup(300.0, sample());
    click(&mut ui, 60.0, row_y(1), 1, MouseButton::Right);
    let a = ui.take_actions();
    assert_eq!(a[0].command, "context_menu");
    assert_eq!(a[0].args["id"], 10);
    assert_eq!(a[0].args["x"], 60.0);
    assert_eq!(tv(&mut ui, t).selected(), Some(10));
}

#[test]
fn keyboard_up_down() {
    let (mut ui, t) = setup(300.0, sample());
    tv(&mut ui, t).expand(1);
    ui.set_focus(Some(t));
    key(&mut ui, KeyCode::Down);
    assert_eq!(tv(&mut ui, t).selected(), Some(1), "no selection -> first");
    key(&mut ui, KeyCode::Down);
    key(&mut ui, KeyCode::Down);
    assert_eq!(tv(&mut ui, t).selected(), Some(3));
    key(&mut ui, KeyCode::Up);
    assert_eq!(tv(&mut ui, t).selected(), Some(2));
    key(&mut ui, KeyCode::End);
    assert_eq!(tv(&mut ui, t).selected(), Some(10));
    key(&mut ui, KeyCode::Down);
    assert_eq!(tv(&mut ui, t).selected(), Some(10), "clamped at the end");
    key(&mut ui, KeyCode::Home);
    key(&mut ui, KeyCode::Up);
    assert_eq!(tv(&mut ui, t).selected(), Some(1), "clamped at the start");
}

#[test]
fn keyboard_up_with_no_selection_selects_last() {
    let (mut ui, t) = setup(300.0, sample());
    ui.set_focus(Some(t));
    key(&mut ui, KeyCode::Up);
    assert_eq!(tv(&mut ui, t).selected(), Some(10));
}

#[test]
fn keyboard_left_right() {
    let (mut ui, t) = setup(300.0, sample());
    ui.set_focus(Some(t));
    tv(&mut ui, t).select(Some(1));
    // Right expands (loaded: no action), Right again moves to first child.
    key(&mut ui, KeyCode::Right);
    assert!(tv(&mut ui, t).is_expanded(1));
    assert!(ui.take_actions().is_empty());
    key(&mut ui, KeyCode::Right);
    assert_eq!(tv(&mut ui, t).selected(), Some(2));
    // Right on an unloaded folder expands and requests loading.
    key(&mut ui, KeyCode::Right);
    assert!(tv(&mut ui, t).is_expanded(2));
    assert_eq!(ui.take_actions()[0].command, "load_folder");
    // Right on a file does nothing.
    tv(&mut ui, t).select(Some(3));
    key(&mut ui, KeyCode::Right);
    assert_eq!(tv(&mut ui, t).selected(), Some(3));
    // Left on a file moves to the parent; on an expanded folder collapses.
    key(&mut ui, KeyCode::Left);
    assert_eq!(tv(&mut ui, t).selected(), Some(1));
    key(&mut ui, KeyCode::Left);
    assert!(!tv(&mut ui, t).is_expanded(1));
    assert_eq!(tv(&mut ui, t).selected(), Some(1));
    // Left on a collapsed root: nothing to do.
    key(&mut ui, KeyCode::Left);
    assert_eq!(tv(&mut ui, t).selected(), Some(1));
}

#[test]
fn keyboard_enter_opens_file_or_toggles_folder() {
    let (mut ui, t) = setup(300.0, sample());
    tv(&mut ui, t).expand(1);
    ui.set_focus(Some(t));
    tv(&mut ui, t).select(Some(3));
    key(&mut ui, KeyCode::Enter);
    let a = ui.take_actions();
    assert_eq!(a[0].command, "open_file");
    assert_eq!(a[0].args, json!({"id": 3, "path": "/p/a.rs"}));
    tv(&mut ui, t).select(Some(5));
    key(&mut ui, KeyCode::Enter);
    assert!(tv(&mut ui, t).is_expanded(5));
    key(&mut ui, KeyCode::Enter);
    assert!(!tv(&mut ui, t).is_expanded(5));
    tv(&mut ui, t).select(Some(2));
    key(&mut ui, KeyCode::Enter);
    assert_eq!(ui.take_actions()[0].command, "load_folder");
    // Unhandled keys bubble.
    ui.take_actions();
    ui.dispatch(&Event::Key(KeyInput {
        code: KeyCode::Escape,
        mods: Mods::default(),
    }));
    assert!(ui.take_actions().is_empty());
}

#[test]
fn collapse_moves_hidden_selection_to_folder() {
    let (mut ui, t) = setup(300.0, sample());
    tv(&mut ui, t).expand(1);
    tv(&mut ui, t).select(Some(3));
    tv(&mut ui, t).collapse(1);
    assert_eq!(tv(&mut ui, t).selected(), Some(1));
}

#[test]
fn keyboard_navigation_scrolls_selection_into_view() {
    let (mut ui, t) = setup(100.0, sample());
    tv(&mut ui, t).expand(1);
    tv(&mut ui, t).expand(5);
    ui.paint();
    ui.set_focus(Some(t));
    tv(&mut ui, t).select(Some(1));
    for _ in 0..6 {
        key(&mut ui, KeyCode::Down);
    }
    assert_eq!(tv(&mut ui, t).selected(), Some(10));
    let w = ui.widget::<TreeView>(t).unwrap();
    // Last row's bottom aligns with the viewport bottom.
    assert!((w.scroll_offset() - (7.0 * ROW - 100.0)).abs() < 0.01);
}

#[test]
fn reveal_expands_ancestors_selects_and_scrolls() {
    let (mut ui, t) = setup(
        60.0,
        vec![Entry::folder(1, "r").with_children(vec![
            Entry::folder(2, "d1").with_children(vec![
                Entry::file(3, "a"),
                Entry::file(4, "b"),
                Entry::folder(5, "d2").with_children(vec![Entry::file(6, "deep")]),
            ]),
            Entry::file(7, "z"),
        ])],
    );
    ui.paint();
    let need = tv(&mut ui, t).reveal(6);
    assert!(need.is_empty());
    assert_eq!(ids(&ui, t), [1, 2, 3, 4, 5, 6, 7]);
    assert_eq!(tv(&mut ui, t).selected(), Some(6));
    let w = ui.widget::<TreeView>(t).unwrap();
    let row = w.row_of(6).unwrap() as f32;
    let off = w.scroll_offset();
    assert!(off <= row * ROW && (row + 1.0) * ROW <= off + 60.0 + 0.01);
    assert!(off > 0.0);
    // Unknown ids are ignored.
    assert!(tv(&mut ui, t).reveal(999).is_empty());
}

#[test]
fn reveal_reports_unloaded_ancestors() {
    let (mut ui, t) = setup(300.0, vec![Entry::folder(1, "r")]);
    assert!(!tv(&mut ui, t).is_expanded(1));
    // Reveal of the root itself needs nothing.
    assert!(tv(&mut ui, t).reveal(1).is_empty());
    let (mut ui, t) = setup(
        300.0,
        vec![Entry::folder(1, "r").with_children(vec![Entry::folder(2, "lazy")])],
    );
    tv(&mut ui, t).reveal(2);
    assert!(tv(&mut ui, t).is_expanded(1));
    assert!(!tv(&mut ui, t).is_expanded(2));
    assert_eq!(tv(&mut ui, t).reveal(2), Vec::<u64>::new());
}

#[test]
fn paint_draws_selection_hover_triangles_and_dims_ignored() {
    let (mut ui, t) = setup(300.0, sample());
    tv(&mut ui, t).expand(1);
    tv(&mut ui, t).select(Some(3));
    ui.dispatch(&Event::PointerMove(Point::new(60.0, row_y(1))));
    let cmds = ui.paint().cmds;
    // Row backgrounds span the tree's width (icons are rects too).
    let rects: Vec<&Rect> = cmds
        .iter()
        .filter_map(|c| match c {
            DrawCmd::Rect { rect, .. } if rect.w == 200.0 => Some(rect),
            _ => None,
        })
        .collect();
    assert_eq!(rects.len(), 2, "selected + hovered rows");
    assert!(
        (rects[0].y - ROW).abs() < 0.01,
        "hover row first (top to bottom)"
    );
    assert!((rects[1].y - 2.0 * ROW).abs() < 0.01 && rects[1].w == 200.0);
    // Pointer leaves: hover row disappears.
    ui.dispatch(&Event::PointerLeave);
    let n = ui
        .paint()
        .cmds
        .iter()
        .filter(|c| matches!(c, DrawCmd::Rect { rect, .. } if rect.w == 200.0))
        .count();
    assert_eq!(n, 1);
    // Triangles for folders, dimmed colour for "ignored".
    let cmds = ui.paint().cmds;
    let chevrons: Vec<(Rect, u64)> = cmds
        .iter()
        .filter_map(|c| match c {
            DrawCmd::Image { rect, image, .. } => Some((*rect, image.key)),
            _ => None,
        })
        .collect();
    assert_eq!(chevrons.len(), 4, "one per folder row");
    // The open folder's chevron differs from the closed ones'.
    assert_ne!(chevrons[0].1, chevrons[1].1);
    assert!(chevrons[1..].iter().all(|c| c.1 == chevrons[1].1));
    // Centred vertically in its row.
    for (rect, _) in &chevrons {
        let row_mid = ((rect.y + rect.h / 2.0) / ROW).fract();
        assert!((row_mid - 0.5).abs() < 0.1, "{rect:?}");
    }
    let dim = cmds.iter().find_map(|c| match c {
        DrawCmd::Text { text, style, .. } if text == "b.rs" => Some(style.color),
        _ => None,
    });
    assert!(dim.unwrap().a < 255);
    let normal = cmds.iter().find_map(|c| match c {
        DrawCmd::Text { text, style, .. } if text == "a.rs" => Some(style.color),
        _ => None,
    });
    assert_eq!(normal.unwrap().a, 255);
}

#[test]
fn style_extras_control_geometry_and_colours() {
    struct Extra;
    impl StyleResolver for Extra {
        fn resolve(&self, _p: &[ElementRef<'_>]) -> ElementStyle {
            let mut s = ElementStyle {
                fg: Some(Rgba::WHITE),
                ..ElementStyle::default()
            };
            s.extra.insert("row_padding".into(), json!(10));
            s.extra.insert("indent".into(), json!(20));
            s.extra.insert("selected_bg".into(), json!("#ff0000"));
            s
        }
    }
    let mut ui = Ui::new("window", Container);
    let root = ui.root();
    let t = ui
        .add(
            root,
            "sidebar_tree",
            LayoutStyle {
                width: Length::Fixed(200.0),
                height: Length::Fixed(200.0),
                clip: true,
                ..LayoutStyle::default()
            },
            TreeView::new(),
        )
        .unwrap();
    tv(&mut ui, t).set_roots(sample());
    tv(&mut ui, t).expand(1);
    tv(&mut ui, t).select(Some(3));
    ui.set_viewport(Size::new(400.0, 400.0), 1.0, 10.0);
    let mut text = MonoMeasure;
    ui.layout(&mut LayoutEnv {
        styles: &Extra,
        text: &mut text,
    });
    let row_h = 12.5 + 20.0;
    let cmds = ui.paint().cmds;
    let sel = cmds.iter().find_map(|c| match c {
        DrawCmd::Rect { rect, color, .. } if rect.w == 200.0 => Some((*rect, *color)),
        _ => None,
    });
    let (rect, color) = sel.unwrap();
    assert!((rect.y - 2.0 * row_h).abs() < 0.01);
    assert_eq!((color.r, color.g, color.b), (255, 0, 0));
    let x_of = |name: &str| {
        cmds.iter().find_map(|c| match c {
            DrawCmd::Text { text, origin, .. } if text == name => Some(origin.x),
            _ => None,
        })
    };
    let d = x_of("a.rs").unwrap() - x_of("proj").unwrap();
    assert!((d - 20.0).abs() < 0.01, "indent per level is 20");
}

#[test]
fn hidpi_scale_scales_row_height() {
    let mut ui = Ui::new("window", Container);
    let root = ui.root();
    let t = ui
        .add(
            root,
            "sidebar_tree",
            LayoutStyle {
                width: Length::Fixed(100.0),
                height: Length::Fixed(100.0),
                clip: true,
                ..LayoutStyle::default()
            },
            TreeView::new(),
        )
        .unwrap();
    tv(&mut ui, t).set_roots(sample());
    ui.set_viewport(Size::new(400.0, 400.0), 2.0, 10.0);
    let mut text = MonoMeasure;
    ui.layout(&mut LayoutEnv {
        styles: &Style,
        text: &mut text,
    });
    let content = ui.content_rect(t).unwrap();
    let w = ui.widget::<TreeView>(t).unwrap();
    // Row = 25 (text) + 16 (padding) = 41 physical px.
    assert_eq!(w.hit_row(Point::new(1.0, 40.0), content), Some(0));
    assert_eq!(w.hit_row(Point::new(1.0, 42.0), content), Some(1));
}

#[test]
fn set_roots_keeps_expansion_and_selection_for_surviving_ids() {
    let (mut ui, t) = setup(300.0, sample());
    tv(&mut ui, t).expand(1);
    tv(&mut ui, t).select(Some(3));
    tv(&mut ui, t).set_roots(sample());
    assert_eq!(ids(&ui, t), [1, 2, 3, 4, 5, 10]);
    assert_eq!(tv(&mut ui, t).selected(), Some(3));
    tv(&mut ui, t).set_roots(vec![Entry::folder(99, "new")]);
    assert_eq!(tv(&mut ui, t).selected(), None);
    assert_eq!(ids(&ui, t), [99]);
}

/// The icon rects painted in the row starting at `y` (narrower than the
/// tree, inside the row).
fn icon_rects(cmds: &[DrawCmd], y: f32) -> Vec<Rect> {
    cmds.iter()
        .filter_map(|c| match c {
            DrawCmd::Rect { rect, .. } if rect.w < 50.0 && rect.y >= y && rect.y < y + ROW => {
                Some(*rect)
            }
            _ => None,
        })
        .collect()
}

#[test]
fn rows_show_folder_and_file_icons_before_the_label() {
    let (mut ui, t) = setup(300.0, sample());
    tv(&mut ui, t).expand(1);
    let cmds = ui.paint().cmds;
    // Row 0: the open folder "proj"; row 1: a folder; then files.
    let open = icon_rects(&cmds, 0.0);
    let closed = icon_rects(&cmds, ROW);
    assert!(!open.is_empty() && !closed.is_empty());
    assert_ne!(open.len(), closed.len(), "open and closed folders differ");
    let x_of = |name: &str| {
        cmds.iter().find_map(|c| match c {
            DrawCmd::Text { text, origin, .. } if text == name => Some(origin.x),
            _ => None,
        })
    };
    let file_row = (0..6)
        .map(|r| r as f32 * ROW)
        .find(|&y| {
            cmds.iter().any(|c| {
                matches!(c, DrawCmd::Text { text, origin, .. }
                    if text == "a.rs" && (origin.y - y).abs() < ROW)
            })
        })
        .unwrap();
    let file = icon_rects(&cmds, file_row);
    assert!(file.len() > closed.len(), "a page with text lines");
    // Icons sit left of their labels, inside the row.
    for r in open.iter().chain(&closed).chain(&file) {
        assert!(r.h <= ROW);
    }
    let file_right = file.iter().map(|r| r.x + r.w).fold(0.0, f32::max);
    assert!(file_right < x_of("a.rs").unwrap(), "icon before the label");
}

#[test]
fn icons_can_be_turned_off_by_the_theme() {
    struct NoIcons;
    impl StyleResolver for NoIcons {
        fn resolve(&self, _p: &[ElementRef<'_>]) -> ElementStyle {
            let mut s = ElementStyle {
                fg: Some(Rgba::WHITE),
                ..ElementStyle::default()
            };
            s.extra.insert("icons".into(), json!(false));
            s
        }
    }
    let mut ui = Ui::new("window", Container);
    let root = ui.root();
    let t = ui
        .add(
            root,
            "sidebar_tree",
            LayoutStyle {
                width: Length::Fixed(200.0),
                height: Length::Fixed(200.0),
                clip: true,
                ..LayoutStyle::default()
            },
            TreeView::new(),
        )
        .unwrap();
    tv(&mut ui, t).set_roots(sample());
    tv(&mut ui, t).expand(1);
    ui.set_viewport(Size::new(400.0, 400.0), 1.0, 10.0);
    let mut text = MonoMeasure;
    ui.layout(&mut LayoutEnv {
        styles: &NoIcons,
        text: &mut text,
    });
    let n = ui
        .paint()
        .cmds
        .iter()
        .filter(|c| matches!(c, DrawCmd::Rect { .. }))
        .count();
    assert_eq!(n, 0, "no selection, no hover, no icons");
}

#[test]
fn a_header_with_icon_class_none_has_no_icon() {
    let roots = vec![
        Entry::folder(1, "OPEN FILES")
            .with_icon_class("none")
            .with_children(vec![]),
        Entry::folder(2, "proj").with_children(vec![]),
    ];
    let (mut ui, _t) = setup(300.0, roots);
    let cmds = ui.paint().cmds;
    assert!(icon_rects(&cmds, 0.0).is_empty(), "header: no icon");
    assert!(!icon_rects(&cmds, ROW).is_empty(), "folder: icon");
    let x_of = |name: &str| {
        cmds.iter().find_map(|c| match c {
            DrawCmd::Text { text, origin, .. } if text == name => Some(origin.x),
            _ => None,
        })
    };
    assert!(
        x_of("OPEN FILES").unwrap() < x_of("proj").unwrap(),
        "no gap for an icon"
    );
}

fn many(n: u64) -> Vec<Entry> {
    vec![
        Entry::folder(1, "proj").with_children(
            (0..n)
                .map(|i| Entry::file(100 + i, format!("file_{i}.rs")))
                .collect(),
        ),
    ]
}

fn scroll(ui: &mut Ui, dx: f32, dy: f32) {
    ui.dispatch(&Event::Scroll {
        pos: Point::new(50.0, 50.0),
        delta: Point::new(dx, dy),
    });
}

/// Thumb rects in a 200×100 tree: rounded, 7 px thick, 2 px from the
/// right or bottom edge.
fn thumbs(cmds: &[DrawCmd]) -> Vec<Rect> {
    cmds.iter()
        .filter_map(|c| match c {
            DrawCmd::Rect { rect, radius, .. }
                if *radius > 0.0
                    && ((rect.w == 7.0 && rect.x == 191.0)
                        || (rect.h == 7.0 && rect.y == 91.0)) =>
            {
                Some(*rect)
            }
            _ => None,
        })
        .collect()
}

#[test]
fn scroll_bars_show_while_scrolling_then_fade() {
    let (mut ui, t) = setup(100.0, many(50));
    tv(&mut ui, t).expand(1);
    relayout(&mut ui);
    assert_eq!(tv(&mut ui, t).scrollbar_alpha(), 0, "hidden until used");
    assert!(thumbs(&ui.paint().cmds).is_empty());
    scroll(&mut ui, 0.0, 40.0);
    let tree = ui.widget::<TreeView>(t).unwrap();
    assert_eq!(tree.scroll_offset(), 40.0);
    assert_eq!(tree.scrollbar_alpha(), scrollbar::ALPHA);
    let v = thumbs(&ui.paint().cmds);
    assert_eq!(v.len(), 1, "only the vertical bar: {v:?}");
    assert!(v[0].x + v[0].w <= 200.0 && v[0].h < 100.0, "{v:?}");
    // The app's timer fades it out like the editor's.
    let tree = ui.widget::<TreeView>(t).unwrap();
    let now = std::time::Instant::now();
    let (_, next) = tree.tick_scrollbars(now);
    assert!(next.is_some());
    let end = now + scrollbar::HOLD + scrollbar::FADE;
    assert_eq!(tree.tick_scrollbars(end), (true, None));
    assert_eq!(tree.scrollbar_alpha(), 0);
    assert!(thumbs(&ui.paint().cmds).is_empty());
}

#[test]
fn long_names_scroll_sideways_with_a_horizontal_bar() {
    let long = "a_really_long_file_name_that_does_not_fit_the_sidebar.rs";
    let roots = vec![Entry::folder(1, "proj").with_children(vec![Entry::file(2, long)])];
    let (mut ui, t) = setup(100.0, roots);
    tv(&mut ui, t).expand(1);
    relayout(&mut ui);
    let w = ui.widget::<TreeView>(t).unwrap().content_width();
    assert!(w > 200.0, "{w}");
    let x_of = |cmds: &[DrawCmd]| {
        cmds.iter().find_map(|c| match c {
            DrawCmd::Text { text, origin, .. } if text == long => Some(origin.x),
            _ => None,
        })
    };
    let x0 = x_of(&ui.paint().cmds).unwrap();
    scroll(&mut ui, 1e6, 0.0);
    let tree = ui.widget::<TreeView>(t).unwrap();
    assert_eq!(
        tree.scroll_offset_x(),
        w - 200.0,
        "clamped to the widest row"
    );
    let cmds = ui.paint().cmds;
    assert_eq!(x_of(&cmds).unwrap(), x0 - (w - 200.0));
    let h = thumbs(&cmds);
    assert_eq!(h.len(), 1, "only the horizontal bar: {h:?}");
    assert!(h[0].y + h[0].h <= 100.0 && h[0].w < 200.0);
    assert!(
        (h[0].x + h[0].w - 200.0).abs() < 1.0,
        "thumb at the right end: {h:?}"
    );
}

#[test]
fn expanding_a_folder_measures_the_new_rows() {
    let long = "a_really_long_file_name_that_does_not_fit_the_sidebar.rs";
    let roots = vec![Entry::folder(1, "proj").with_children(vec![Entry::file(2, long)])];
    let (mut ui, t) = setup(100.0, roots);
    let narrow = ui.widget::<TreeView>(t).unwrap().content_width();
    click(&mut ui, 20.0, 5.0, 1, MouseButton::Left);
    assert!(ui.needs_layout(), "rows changed");
    relayout(&mut ui);
    assert!(ui.widget::<TreeView>(t).unwrap().content_width() > narrow);
}

#[test]
fn dragging_the_thumb_scrolls_and_does_not_select() {
    let (mut ui, t) = setup(100.0, many(50));
    tv(&mut ui, t).expand(1);
    relayout(&mut ui);
    tv(&mut ui, t).select(None);
    let down = Point::new(196.0, 5.0);
    ui.dispatch(&Event::PointerMove(down));
    assert_eq!(
        ui.widget::<TreeView>(t).unwrap().scrollbar_alpha(),
        scrollbar::ALPHA,
        "shows under the pointer"
    );
    ui.dispatch(&Event::PointerDown {
        pos: down,
        button: MouseButton::Left,
        clicks: 1,
        mods: Mods::default(),
    });
    ui.dispatch(&Event::PointerMove(Point::new(196.0, 500.0)));
    let tree = ui.widget::<TreeView>(t).unwrap();
    assert_eq!(
        tree.scroll_offset(),
        tree.content_height() - 100.0,
        "at the end"
    );
    assert_eq!(tree.selected(), None, "no row picked");
    ui.dispatch(&Event::PointerUp {
        pos: Point::new(196.0, 500.0),
        button: MouseButton::Left,
        mods: Mods::default(),
    });
    assert!(ui.take_actions().is_empty());
}
