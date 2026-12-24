use hl_style::Rgba;
use hl_ui::widgets::{Button, Container, Label};
use hl_ui::*;
use serde_json::json;

/// A resolver with fixed margins per class, recording nothing else.
struct TestStyle;

impl StyleResolver for TestStyle {
    fn resolve(&self, path: &[ElementRef<'_>]) -> ElementStyle {
        let el = path.last().unwrap();
        let mut s = ElementStyle {
            fg: Some(Rgba::WHITE),
            ..ElementStyle::default()
        };
        match el.class {
            "padded" => s.content_margin = Insets::all(10.0),
            "tab_control" => {
                s.content_margin = Insets::hv(4.0, 2.0);
                if el.attrs.has("selected") {
                    s.layers.push(Layer {
                        tint: Some(Rgba::rgb(1, 2, 3)),
                        ..Layer::default()
                    });
                }
                // Parent-dependent rule, like a theme's `parents` match.
                if path.len() >= 2 && path[path.len() - 2].attrs.has("hover") {
                    s.font_bold = true;
                }
            }
            _ => {}
        }
        s
    }
}

fn layout(ui: &mut Ui, w: f32, h: f32, scale: f32) {
    ui.set_viewport(Size::new(w, h), scale, 10.0);
    let mut text = MonoMeasure;
    ui.layout(&mut LayoutEnv {
        styles: &TestStyle,
        text: &mut text,
    });
}

fn fixed(w: f32, h: f32) -> LayoutStyle {
    LayoutStyle {
        width: Length::Fixed(w),
        height: Length::Fixed(h),
        ..LayoutStyle::default()
    }
}

fn down(x: f32, y: f32) -> Event {
    Event::PointerDown {
        pos: Point::new(x, y),
        button: MouseButton::Left,
        clicks: 1,
        mods: Mods::default(),
    }
}

fn up(x: f32, y: f32) -> Event {
    Event::PointerUp {
        pos: Point::new(x, y),
        button: MouseButton::Left,
        mods: Mods::default(),
    }
}

#[test]
fn stack_layout_fixed_fit_fill_and_gap() {
    let mut ui = Ui::new("window", Container);
    let root = ui.root();
    ui.layout_mut(root).unwrap().axis = Axis::Horizontal;
    ui.layout_mut(root).unwrap().gap = 5.0;
    let a = ui.add(root, "a", fixed(100.0, 20.0), Container).unwrap();
    let b = ui
        .add(root, "b", LayoutStyle::default(), Label::new("abcd"))
        .unwrap();
    let c = ui
        .add(
            root,
            "c",
            LayoutStyle {
                width: Length::Fill(1.0),
                height: Length::Fill(1.0),
                ..LayoutStyle::default()
            },
            Container,
        )
        .unwrap();
    let d = ui
        .add(
            root,
            "d",
            LayoutStyle {
                width: Length::Fill(3.0),
                ..LayoutStyle::default()
            },
            Container,
        )
        .unwrap();
    layout(&mut ui, 600.0, 300.0, 1.0);
    // Label "abcd": 4 chars * 10px * 0.6 = 24 wide, 12.5 tall.
    assert_eq!(ui.rect(a).unwrap(), Rect::new(0.0, 0.0, 100.0, 20.0));
    assert_eq!(ui.rect(b).unwrap(), Rect::new(105.0, 0.0, 24.0, 12.5));
    // Remaining 600 - 100 - 24 - 3*5 = 461, split 1:3.
    let rc = ui.rect(c).unwrap();
    let rd = ui.rect(d).unwrap();
    assert!((rc.w - 115.25).abs() < 0.01 && (rd.w - 345.75).abs() < 0.01);
    assert_eq!(rc.x, 134.0);
    assert_eq!(rc.h, 300.0, "Fill on the cross axis takes the full height");
    assert_eq!(rd.h, 0.0, "Fit with no content on the cross axis is empty");
}

#[test]
fn margins_scale_and_hidden_children_take_no_space() {
    let mut ui = Ui::new("padded", Container);
    let root = ui.root();
    ui.layout_mut(root).unwrap().axis = Axis::Vertical;
    let a = ui.add(root, "a", fixed(50.0, 10.0), Container).unwrap();
    let hidden = ui
        .add(
            root,
            "h",
            LayoutStyle {
                hidden: true,
                ..fixed(50.0, 99.0)
            },
            Container,
        )
        .unwrap();
    let b = ui.add(root, "b", fixed(50.0, 10.0), Container).unwrap();
    layout(&mut ui, 400.0, 400.0, 2.0);
    // content_margin 10 logical = 20 physical; sizes scale too.
    assert_eq!(ui.rect(a).unwrap(), Rect::new(20.0, 20.0, 100.0, 20.0));
    assert_eq!(ui.rect(b).unwrap(), Rect::new(20.0, 40.0, 100.0, 20.0));
    assert_eq!(ui.rect(hidden).unwrap().h, 0.0);
    assert_eq!(ui.hit_test(Point::new(25.0, 45.0)), Some(b));
}

#[test]
fn absolute_overlays_are_hit_and_painted_on_top() {
    let mut ui = Ui::new("window", Container);
    let root = ui.root();
    let under = ui
        .add(root, "under", LayoutStyle::fill(Axis::Vertical), Container)
        .unwrap();
    let overlay = ui
        .add(
            root,
            "overlay",
            LayoutStyle {
                position: Position::Absolute(Rect::new(10.0, 10.0, 50.0, 50.0)),
                ..LayoutStyle::default()
            },
            Label::new("top"),
        )
        .unwrap();
    // The overlay is added after `under` but must stay on top even when
    // more flow children follow.
    ui.add(root, "later", fixed(10.0, 10.0), Container).unwrap();
    layout(&mut ui, 200.0, 200.0, 1.0);
    assert_eq!(ui.hit_test(Point::new(20.0, 20.0)), Some(overlay));
    assert_eq!(ui.hit_test(Point::new(150.0, 150.0)), Some(under));
    let list = ui.paint();
    let last_text = list
        .cmds
        .iter()
        .rposition(|c| matches!(c, DrawCmd::Text { text, .. } if text == "top"));
    assert_eq!(last_text, Some(list.cmds.len() - 1));
}

#[test]
fn hover_is_set_on_target_and_ancestors() {
    let mut ui = Ui::new("window", Container);
    let root = ui.root();
    let bar = ui
        .add(root, "tabset", fixed(200.0, 30.0), Container)
        .unwrap();
    let tab = ui
        .add(bar, "tab_control", fixed(80.0, 30.0), Container)
        .unwrap();
    layout(&mut ui, 400.0, 400.0, 1.0);
    ui.dispatch(&Event::PointerMove(Point::new(10.0, 10.0)));
    assert!(ui.attrs(tab).unwrap().has("hover"));
    assert!(ui.attrs(bar).unwrap().has("hover"));
    ui.dispatch(&Event::PointerMove(Point::new(150.0, 10.0)));
    assert!(!ui.attrs(tab).unwrap().has("hover"));
    assert!(ui.attrs(bar).unwrap().has("hover"));
    ui.dispatch(&Event::PointerLeave);
    assert!(!ui.attrs(bar).unwrap().has("hover"));
}

#[test]
fn style_sees_attributes_and_parent_path() {
    let mut ui = Ui::new("window", Container);
    let root = ui.root();
    let bar = ui
        .add(root, "tabset", fixed(200.0, 30.0), Container)
        .unwrap();
    let tab = ui
        .add(bar, "tab_control", LayoutStyle::default(), Label::new("x"))
        .unwrap();
    ui.set_attr(tab, "selected", true);
    layout(&mut ui, 400.0, 400.0, 1.0);
    let list = ui.paint();
    assert!(
        list.cmds
            .iter()
            .any(|c| matches!(c, DrawCmd::Rect { color, .. } if *color == Rgba::rgb(1, 2, 3)))
    );
    // Content margin 4,2 → label text starts at (4, 2).
    assert!(list.cmds.iter().any(|c| matches!(c,
        DrawCmd::Text { origin, style, .. } if *origin == Point::new(4.0, 2.0) && !style.bold)));
    // Hovering the parent makes the tab bold (parent-dependent rule).
    ui.dispatch(&Event::PointerMove(Point::new(150.0, 10.0)));
    assert!(ui.needs_layout());
    layout(&mut ui, 400.0, 400.0, 1.0);
    let list = ui.paint();
    assert!(
        list.cmds
            .iter()
            .any(|c| matches!(c, DrawCmd::Text { style, .. } if style.bold))
    );
}

#[test]
fn button_click_emits_action_only_when_released_inside() {
    let mut ui = Ui::new("window", Container);
    let root = ui.root();
    let btn = ui
        .add(
            root,
            "button_control",
            fixed(80.0, 20.0),
            Button::new("Go", "select_by_index", json!({"index": 2})),
        )
        .unwrap();
    layout(&mut ui, 400.0, 400.0, 1.0);
    assert!(ui.dispatch(&down(10.0, 10.0)));
    assert!(ui.attrs(btn).unwrap().has("pressed"));
    assert_eq!(
        ui.focused(),
        Some(btn),
        "clicking focuses a focusable widget"
    );
    // Released outside: captured, but no action.
    assert!(ui.dispatch(&up(300.0, 300.0)));
    assert!(!ui.attrs(btn).unwrap().has("pressed"));
    assert!(ui.take_actions().is_empty());
    ui.dispatch(&down(10.0, 10.0));
    ui.dispatch(&up(12.0, 12.0));
    let actions = ui.take_actions();
    assert_eq!(actions.len(), 1);
    assert_eq!(actions[0].command, "select_by_index");
    assert_eq!(actions[0].args, json!({"index": 2}));
    assert_eq!(actions[0].source, btn);
}

#[test]
fn keys_go_to_focus_and_tab_cycles_focus() {
    let mut ui = Ui::new("window", Container);
    let root = ui.root();
    let a = ui
        .add(
            root,
            "button_control",
            fixed(50.0, 20.0),
            Button::new("A", "a", json!(null)),
        )
        .unwrap();
    let _label = ui
        .add(
            root,
            "label",
            fixed(50.0, 20.0),
            Label::new("not focusable"),
        )
        .unwrap();
    let b = ui
        .add(
            root,
            "button_control",
            fixed(50.0, 20.0),
            Button::new("B", "b", json!(null)),
        )
        .unwrap();
    layout(&mut ui, 400.0, 400.0, 1.0);
    let key = |code| {
        Event::Key(KeyInput {
            code,
            mods: Mods::default(),
        })
    };
    assert!(
        !ui.dispatch(&key(KeyCode::Enter)),
        "no focus, nothing handles keys"
    );
    ui.set_focus(Some(a));
    assert!(ui.attrs(a).unwrap().has("focused"));
    assert!(ui.dispatch(&key(KeyCode::Tab)));
    assert_eq!(ui.focused(), Some(b));
    assert!(!ui.attrs(a).unwrap().has("focused"));
    ui.dispatch(&key(KeyCode::Tab));
    assert_eq!(ui.focused(), Some(a), "focus wraps");
    ui.dispatch(&Event::Key(KeyInput {
        code: KeyCode::Tab,
        mods: Mods {
            shift: true,
            ..Mods::default()
        },
    }));
    assert_eq!(ui.focused(), Some(b), "shift+tab goes back");
    ui.dispatch(&key(KeyCode::Enter));
    assert_eq!(ui.take_actions()[0].command, "b");
    // Unhandled keys bubble and are reported as unhandled.
    assert!(!ui.dispatch(&key(KeyCode::Left)));
}

#[test]
fn removed_nodes_invalidate_handles_and_clear_focus() {
    let mut ui = Ui::new("window", Container);
    let root = ui.root();
    let group = ui
        .add(root, "group", fixed(100.0, 100.0), Container)
        .unwrap();
    let btn = ui
        .add(
            group,
            "button_control",
            fixed(50.0, 20.0),
            Button::new("A", "a", json!(null)),
        )
        .unwrap();
    ui.set_focus(Some(btn));
    ui.remove(group);
    assert!(!ui.contains(group) && !ui.contains(btn));
    assert_eq!(ui.focused(), None);
    assert!(ui.children(root).is_empty());
    // A new node may reuse the slot but not the handle.
    let fresh = ui.add(root, "fresh", fixed(1.0, 1.0), Container).unwrap();
    assert_ne!(fresh, btn);
    assert!(ui.widget::<Container>(btn).is_none());
    assert!(ui.widget::<Container>(fresh).is_some());
}

#[test]
fn widget_mut_downcasts_and_marks_layout() {
    let mut ui = Ui::new("window", Container);
    let root = ui.root();
    let l = ui
        .add(root, "label", LayoutStyle::default(), Label::new("ab"))
        .unwrap();
    layout(&mut ui, 100.0, 100.0, 1.0);
    assert_eq!(ui.rect(l).unwrap().w, 12.0);
    ui.widget_mut::<Label>(l).unwrap().text = "abcd".into();
    assert!(ui.needs_layout());
    layout(&mut ui, 100.0, 100.0, 1.0);
    assert_eq!(ui.rect(l).unwrap().w, 24.0);
    assert!(ui.widget_mut::<Button>(l).is_none(), "wrong type");
}

#[derive(Debug, Default)]
struct Probe {
    left: usize,
    child_events: Vec<(String, serde_json::Value)>,
    font_px: f32,
}

impl Widget for Probe {
    fn event(&mut self, cx: &mut EventCx<'_>, ev: &Event) -> Handled {
        self.font_px = cx.text_style().size_px;
        match ev {
            Event::PointerLeave => {
                self.left += 1;
                Handled::Yes
            }
            Event::Child { name, args, .. } => {
                self.child_events.push((name.clone(), args.clone()));
                Handled::Yes
            }
            Event::Key(_) => {
                cx.notify_parent("pinged", json!({"n": 1}));
                Handled::Yes
            }
            _ => Handled::No,
        }
    }
    fn focusable(&self) -> bool {
        true
    }
    hl_ui::widget_any!();
}

#[test]
fn pointer_leave_child_notify_and_event_style() {
    let mut ui = Ui::new("window", Container);
    let root = ui.root();
    let parent = ui
        .add(root, "group", fixed(100.0, 100.0), Probe::default())
        .unwrap();
    let child = ui
        .add(parent, "item", fixed(50.0, 50.0), Probe::default())
        .unwrap();
    layout(&mut ui, 400.0, 400.0, 2.0);
    ui.dispatch(&Event::PointerMove(Point::new(10.0, 10.0)));
    ui.dispatch(&Event::PointerMove(Point::new(150.0, 150.0)));
    assert_eq!(
        ui.widget::<Probe>(child).unwrap().left,
        1,
        "child got PointerLeave"
    );
    assert_eq!(
        ui.widget::<Probe>(parent).unwrap().left,
        0,
        "parent still hovered"
    );
    ui.dispatch(&Event::PointerLeave);
    assert_eq!(ui.widget::<Probe>(parent).unwrap().left, 1);
    // Child → parent notification.
    ui.set_focus(Some(child));
    ui.dispatch(&Event::Key(KeyInput {
        code: KeyCode::Char('x'),
        mods: Mods::default(),
    }));
    let p = ui.widget::<Probe>(parent).unwrap();
    assert_eq!(
        p.child_events,
        vec![("pinged".to_string(), json!({"n": 1}))]
    );
    // EventCx exposes the text style: ui font 10pt at scale 2.
    assert_eq!(ui.widget::<Probe>(child).unwrap().font_px, 20.0);
}

#[test]
fn absolute_zero_size_fits_content_and_ui_emit() {
    let mut ui = Ui::new("window", Container);
    let root = ui.root();
    let pop = ui
        .add(
            root,
            "popup",
            LayoutStyle {
                position: Position::Absolute(Rect::new(5.0, 5.0, 0.0, 0.0)),
                ..LayoutStyle::default()
            },
            Label::new("abcd"),
        )
        .unwrap();
    layout(&mut ui, 400.0, 400.0, 1.0);
    assert_eq!(ui.rect(pop).unwrap(), Rect::new(5.0, 5.0, 24.0, 12.5));
    assert_eq!(ui.scale(), 1.0);
    ui.emit(pop, "close_popup", json!({}));
    assert_eq!(ui.take_actions()[0].command, "close_popup");
}

#[test]
fn splitter_paints_a_fallback_line_only_without_theme_layers() {
    use hl_ui::widgets::{Container, Splitter};
    let mut ui = Ui::new("window", Container);
    let root = ui.root();
    let n = ui
        .add(
            root,
            "splitter_control",
            LayoutStyle {
                width: Length::Fixed(1.0),
                height: Length::Fixed(50.0),
                ..LayoutStyle::default()
            },
            Splitter,
        )
        .unwrap();
    ui.set_viewport(Size::new(100.0, 100.0), 1.0, 10.0);
    let mut text = MonoMeasure;
    ui.layout(&mut LayoutEnv {
        styles: &PlainStyle::default(),
        text: &mut text,
    });
    let rects = |ui: &mut Ui| {
        ui.paint()
            .cmds
            .iter()
            .filter_map(|c| match c {
                DrawCmd::Rect { rect, color, .. } if rect.w == 1.0 => Some(*color),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let idle = rects(&mut ui);
    assert_eq!(idle.len(), 1, "{idle:?}");
    assert_eq!(idle[0].a, 51);
    ui.set_attr(n, "hover", true);
    assert_eq!(rects(&mut ui)[0].a, 100);
    ui.set_attr(n, "pressed", true);
    assert_eq!(rects(&mut ui)[0].a, 160);
}

/// A box added late still goes under the floating nodes, over the docked ones.
#[test]
fn send_below_floats_keeps_popups_on_top() {
    let mut ui = Ui::new("root", Container);
    let root = ui.root();
    let float = || LayoutStyle {
        position: Position::Absolute(Rect::new(0.0, 0.0, 10.0, 10.0)),
        ..LayoutStyle::default()
    };
    let docked = ui.add(root, "a", fixed(50.0, 10.0), Container).unwrap();
    let popup = ui.add(root, "popup", float(), Container).unwrap();
    let note = ui.add(root, "note", float(), Container).unwrap();
    ui.send_below_floats(note);
    assert_eq!(ui.children(root), [docked, note, popup]);
}
