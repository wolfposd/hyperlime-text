use hl_style::Rgba;
use hl_ui::widgets::Container;
use hl_ui::widgets::text_line::TextLine;
use hl_ui::*;

struct Style;
impl StyleResolver for Style {
    fn resolve(&self, _: &[ElementRef<'_>]) -> ElementStyle {
        ElementStyle {
            fg: Some(Rgba::WHITE),
            ..ElementStyle::default()
        }
    }
}

fn setup(tl: TextLine) -> (Ui, NodeId) {
    let mut ui = Ui::new("window", Container);
    let root = ui.root();
    let id = ui
        .add(
            root,
            "text_line_control",
            LayoutStyle {
                width: Length::Fixed(100.0),
                height: Length::Fixed(20.0),
                ..LayoutStyle::default()
            },
            tl,
        )
        .unwrap();
    ui.set_focus(Some(id));
    relayout(&mut ui);
    (ui, id)
}

fn relayout(ui: &mut Ui) {
    ui.set_viewport(Size::new(400.0, 300.0), 1.0, 10.0);
    let mut text = MonoMeasure;
    ui.layout(&mut LayoutEnv {
        styles: &Style,
        text: &mut text,
    });
}

fn key(code: KeyCode, mods: Mods) -> Event {
    Event::Key(KeyInput { code, mods })
}

fn plain(code: KeyCode) -> Event {
    key(code, Mods::default())
}

fn shift() -> Mods {
    Mods {
        shift: true,
        ..Mods::default()
    }
}

fn alt() -> Mods {
    Mods {
        alt: true,
        ..Mods::default()
    }
}

fn primary() -> Mods {
    if cfg!(target_os = "macos") {
        Mods {
            super_: true,
            ..Mods::default()
        }
    } else {
        Mods {
            ctrl: true,
            ..Mods::default()
        }
    }
}

fn typed(ui: &mut Ui, s: &str) {
    assert!(ui.dispatch(&Event::Text(s.into())));
}

fn tl(ui: &Ui, id: NodeId) -> &TextLine {
    ui.widget::<TextLine>(id).unwrap()
}

#[test]
fn typing_and_backspace_with_multibyte() {
    let (mut ui, id) = setup(TextLine::new());
    typed(&mut ui, "héllo");
    typed(&mut ui, "😀");
    assert_eq!(tl(&ui, id).text(), "héllo😀");
    assert_eq!(tl(&ui, id).caret(), 6);
    ui.dispatch(&plain(KeyCode::Backspace));
    assert_eq!(tl(&ui, id).text(), "héllo");
    ui.dispatch(&plain(KeyCode::Left));
    ui.dispatch(&plain(KeyCode::Left));
    ui.dispatch(&plain(KeyCode::Left));
    ui.dispatch(&plain(KeyCode::Left));
    assert_eq!(tl(&ui, id).caret(), 1);
    ui.dispatch(&plain(KeyCode::Delete));
    assert_eq!(tl(&ui, id).text(), "hllo");
    ui.dispatch(&plain(KeyCode::Backspace));
    ui.dispatch(&plain(KeyCode::Backspace)); // at start: no-op
    assert_eq!(tl(&ui, id).text(), "llo");
    ui.dispatch(&plain(KeyCode::End));
    ui.dispatch(&plain(KeyCode::Delete)); // at end: no-op
    assert_eq!(tl(&ui, id).text(), "llo");
}

#[test]
fn control_characters_are_dropped() {
    let (mut ui, id) = setup(TextLine::new());
    typed(&mut ui, "a\nb\tc");
    assert_eq!(tl(&ui, id).text(), "abc");
    assert!(!ui.dispatch(&Event::Text("\n".into())));
}

#[test]
fn selection_replace_and_collapse() {
    let (mut ui, id) = setup(TextLine::new().with_text("hello world"));
    ui.dispatch(&key(KeyCode::Left, shift()));
    ui.dispatch(&key(KeyCode::Left, shift()));
    assert_eq!(tl(&ui, id).selected_text().as_deref(), Some("ld"));
    assert_eq!(tl(&ui, id).selection(), Some((9, 11)));
    // Left without shift collapses to the start.
    ui.dispatch(&plain(KeyCode::Left));
    assert_eq!(tl(&ui, id).caret(), 9);
    assert_eq!(tl(&ui, id).selection(), None);
    ui.dispatch(&key(KeyCode::Right, shift()));
    typed(&mut ui, "L");
    assert_eq!(tl(&ui, id).text(), "hello worLd");
    ui.dispatch(&key(KeyCode::Char('a'), primary()));
    assert_eq!(tl(&ui, id).selection(), Some((0, 11)));
    ui.dispatch(&plain(KeyCode::Backspace));
    assert_eq!(tl(&ui, id).text(), "");
}

#[test]
fn word_and_line_moves() {
    let (mut ui, id) = setup(TextLine::new().with_text("foo bar_baz  (qux)"));
    ui.dispatch(&key(KeyCode::Left, alt()));
    assert_eq!(tl(&ui, id).caret(), 17); // before ")"
    ui.dispatch(&key(KeyCode::Left, alt()));
    assert_eq!(tl(&ui, id).caret(), 14); // before "qux"
    ui.dispatch(&key(KeyCode::Left, alt()));
    assert_eq!(tl(&ui, id).caret(), 13); // before "("
    ui.dispatch(&key(KeyCode::Left, alt()));
    assert_eq!(tl(&ui, id).caret(), 4); // before "bar_baz"
    ui.dispatch(&key(KeyCode::Right, alt()));
    assert_eq!(tl(&ui, id).caret(), 11);
    ui.dispatch(&key(KeyCode::Left, primary()));
    assert_eq!(tl(&ui, id).caret(), 0);
    ui.dispatch(&key(
        KeyCode::Right,
        Mods {
            shift: true,
            ..primary()
        },
    ));
    assert_eq!(tl(&ui, id).selection(), Some((0, 18)));
    ui.dispatch(&plain(KeyCode::Home));
    ui.dispatch(&key(KeyCode::Delete, alt()));
    assert_eq!(tl(&ui, id).text(), " bar_baz  (qux)");
    ui.dispatch(&plain(KeyCode::End));
    ui.dispatch(&key(KeyCode::Backspace, alt()));
    assert_eq!(tl(&ui, id).text(), " bar_baz  (qux");
    ui.dispatch(&key(KeyCode::Backspace, primary()));
    assert_eq!(tl(&ui, id).text(), "");
}

#[test]
fn enter_escape_arrows_bubble() {
    let (mut ui, _) = setup(TextLine::new().with_text("x"));
    for code in [
        KeyCode::Enter,
        KeyCode::Escape,
        KeyCode::Up,
        KeyCode::Down,
        KeyCode::PageUp,
        KeyCode::PageDown,
    ] {
        assert!(!ui.dispatch(&plain(code)), "{code:?} must bubble");
    }
    // Unknown shortcuts and paste bubble too.
    assert!(!ui.dispatch(&key(KeyCode::Char('v'), primary())));
}

#[test]
fn clipboard_actions() {
    let (mut ui, id) = setup(TextLine::new().with_text("hello"));
    // No selection: nothing to copy, bubbles.
    assert!(!ui.dispatch(&key(KeyCode::Char('c'), primary())));
    ui.dispatch(&key(KeyCode::Char('a'), primary()));
    assert!(ui.dispatch(&key(KeyCode::Char('c'), primary())));
    let a = ui.take_actions();
    assert_eq!(a.len(), 1);
    assert_eq!(a[0].command, "copy");
    assert_eq!(a[0].args["text"], "hello");
    assert_eq!(tl(&ui, id).text(), "hello");
    ui.dispatch(&key(KeyCode::Char('x'), primary()));
    let a = ui.take_actions();
    assert_eq!(a[0].command, "cut");
    assert_eq!(a[0].args["text"], "hello");
    assert_eq!(tl(&ui, id).text(), "");
    ui.widget_mut::<TextLine>(id).unwrap().insert_text("päste");
    assert_eq!(tl(&ui, id).text(), "päste");
}

#[test]
fn change_tracking_and_on_change() {
    let (mut ui, id) = setup(TextLine::new().with_on_change("filter_changed"));
    let g0 = tl(&ui, id).generation();
    assert!(!ui.widget_mut::<TextLine>(id).unwrap().take_changed());
    typed(&mut ui, "ab");
    assert!(tl(&ui, id).generation() > g0);
    let acts = ui.take_actions();
    assert_eq!(acts.len(), 1);
    assert_eq!(acts[0].command, "filter_changed");
    assert_eq!(acts[0].args["text"], "ab");
    assert_eq!(acts[0].source, id);
    assert!(ui.widget_mut::<TextLine>(id).unwrap().take_changed());
    assert!(!ui.widget_mut::<TextLine>(id).unwrap().take_changed());
    // Cursor movement does not change the generation.
    let g = tl(&ui, id).generation();
    ui.dispatch(&plain(KeyCode::Left));
    assert_eq!(tl(&ui, id).generation(), g);
    // Programmatic set_text bumps but does not emit.
    ui.widget_mut::<TextLine>(id).unwrap().set_text("zz");
    assert!(tl(&ui, id).generation() > g);
    assert!(ui.take_actions().is_empty());
    assert_eq!(tl(&ui, id).caret(), 2);
}

fn texts(list: &DisplayList) -> Vec<(String, Point, Rgba)> {
    list.cmds
        .iter()
        .filter_map(|c| match c {
            DrawCmd::Text {
                text,
                origin,
                style,
            } => Some((text.clone(), *origin, style.color)),
            _ => None,
        })
        .collect()
}

#[test]
fn placeholder_is_dim_and_only_when_empty() {
    let (mut ui, id) = setup(TextLine::new().with_placeholder("Search"));
    let t = texts(&ui.paint());
    assert_eq!(t.len(), 1);
    assert_eq!(t[0].0, "Search");
    assert!(t[0].2.a < 255, "placeholder is dim");
    typed(&mut ui, "x");
    relayout(&mut ui);
    let t = texts(&ui.paint());
    assert_eq!(t.len(), 1);
    assert_eq!(t[0].0, "x");
    assert_eq!(t[0].2, Rgba::WHITE);
    assert_eq!(tl(&ui, id).placeholder(), "Search");
}

#[test]
fn paints_selection_and_caret_only_when_focused() {
    let (mut ui, id) = setup(TextLine::new().with_text("abcd"));
    ui.dispatch(&key(KeyCode::Left, shift()));
    ui.dispatch(&key(KeyCode::Left, shift()));
    let rects = |l: &DisplayList| {
        l.cmds
            .iter()
            .filter_map(|c| match c {
                DrawCmd::Rect { rect, color, .. } => Some((*rect, *color)),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    // MonoMeasure: 6 px per char at 10 px font.
    let r = rects(&ui.paint());
    assert_eq!(r.len(), 2);
    assert_eq!((r[0].0.x, r[0].0.w), (12.0, 12.0)); // selection chars 2..4
    assert_eq!(r[1].0.x, 12.0); // caret at char 2
    ui.set_focus(None);
    let r = rects(&ui.paint());
    assert_eq!(r.len(), 1, "no caret when unfocused");
    let _ = id;
}

#[test]
fn scrolls_to_keep_caret_visible() {
    let long = "x".repeat(60); // 360 px wide in a 100 px field
    let (mut ui, _) = setup(TextLine::new().with_text(long));
    let l = ui.paint();
    let (_, origin, _) = texts(&l).remove(0);
    assert!(origin.x < 0.0, "text scrolled left, got {}", origin.x);
    // The caret (end of text) is inside the 100 px field.
    let caret = l
        .cmds
        .iter()
        .filter_map(|c| match c {
            DrawCmd::Rect { rect, .. } => Some(*rect),
            _ => None,
        })
        .next_back()
        .unwrap();
    assert!(caret.x >= 0.0 && caret.x <= 100.0);
    ui.dispatch(&plain(KeyCode::Home));
    let (_, origin, _) = texts(&ui.paint()).remove(0);
    assert_eq!(origin.x, 0.0);
}

#[test]
fn click_and_drag_place_caret() {
    let (mut ui, id) = setup(TextLine::new().with_text("hello world"));
    let down = |x: f32, clicks: u8| Event::PointerDown {
        pos: Point::new(x, 10.0),
        button: MouseButton::Left,
        clicks,
        mods: Mods::default(),
    };
    ui.dispatch(&down(13.0, 1)); // nearest boundary: 2 (x=12)
    assert_eq!(tl(&ui, id).caret(), 2);
    ui.dispatch(&Event::PointerMove(Point::new(37.0, 10.0))); // boundary 6
    assert_eq!(tl(&ui, id).selection(), Some((2, 6)));
    ui.dispatch(&Event::PointerUp {
        pos: Point::new(37.0, 10.0),
        button: MouseButton::Left,
        mods: Mods::default(),
    });
    ui.dispatch(&down(40.0, 2));
    assert_eq!(tl(&ui, id).selected_text().as_deref(), Some("world"));
    ui.dispatch(&down(40.0, 3));
    assert_eq!(tl(&ui, id).selection(), Some((0, 11)));
}
