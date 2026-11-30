//! Renders a small UI with each bundled theme headlessly and writes PNGs to
//! `$HL_THEME_OUT` (default: the system temp dir). Skipped without a GPU.

use hl_render::headless::HeadlessUi;
use hl_style::Rgba;
use hl_theme::{ThemeStyle, bundled};
use hl_ui::widgets::find_panel::{FindMode, FindPanel};
use hl_ui::widgets::quick_panel::{QuickPanel, QuickPanelItem};
use hl_ui::widgets::status_bar::StatusBar;
use hl_ui::widgets::tab_bar::{Tab, TabBar};
use hl_ui::widgets::tree_view::{Entry, TreeView};
use hl_ui::widgets::{Button, Container, Label};
use hl_ui::{Axis, Insets, LayoutEnv, LayoutStyle, Length, NodeId, Rect, Size, StyleResolver, Ui};
use serde_json::{Value, json};

fn build(ui: &mut Ui) -> (NodeId, NodeId) {
    let root = ui.root();
    ui.layout_mut(root).expect("root").axis = Axis::Horizontal;
    let sidebar = ui
        .add(
            root,
            "sidebar_container",
            LayoutStyle {
                axis: Axis::Vertical,
                width: Length::Fixed(190.0),
                height: Length::Fill(1.0),
                ..LayoutStyle::default()
            },
            Container,
        )
        .expect("sidebar");
    let tree = ui
        .add(
            sidebar,
            "sidebar_tree",
            LayoutStyle {
                clip: true,
                ..LayoutStyle::fill(Axis::Vertical)
            },
            TreeView::new(),
        )
        .expect("tree");
    {
        let t = ui.widget_mut::<TreeView>(tree).expect("tree widget");
        t.set_roots(vec![Entry::folder(1, "hyperlime").with_children(vec![
                Entry::folder(2, "crates").with_children(vec![
                    Entry::file(3, "lib.rs"),
                    Entry::file(4, "theme.rs"),
                ]),
                Entry::folder(5, "assets"),
                Entry::file(6, "Cargo.toml"),
                Entry::file(7, "README.md"),
            ])]);
        for id in [1, 2] {
            t.expand(id);
        }
        t.select(Some(4));
    }

    let main = ui
        .add(
            root,
            "editor_group",
            LayoutStyle {
                axis: Axis::Vertical,
                ..LayoutStyle::fill(Axis::Vertical)
            },
            Container,
        )
        .expect("main");
    let tabs = ui
        .add(
            main,
            "tabset_control",
            LayoutStyle {
                width: Length::Fill(1.0),
                clip: true,
                ..LayoutStyle::default()
            },
            TabBar::new(),
        )
        .expect("tabs");
    ui.widget_mut::<TabBar>(tabs)
        .expect("tab bar")
        .set_tabs(vec![
            Tab::new(1, "main.rs"),
            Tab::new(2, "theme.rs").with_selected(true).with_dirty(true),
            Tab::new(3, "Cargo.toml"),
            Tab::new(4, "README.md"),
        ]);

    // The editor area, with a row of every button state.
    let area = ui
        .add(
            main,
            "editor_area",
            LayoutStyle {
                axis: Axis::Vertical,
                gap: 12.0,
                padding: Insets::all(16.0),
                ..LayoutStyle::fill(Axis::Vertical)
            },
            Container,
        )
        .expect("area");
    ui.add(
        area,
        "label_control",
        LayoutStyle::default(),
        Label::new("Buttons: normal, hover, pressed, default, disabled"),
    );
    let row = ui
        .add(
            area,
            "button_row",
            LayoutStyle {
                gap: 10.0,
                ..LayoutStyle::default()
            },
            Container,
        )
        .expect("row");
    for (label, attrs) in [
        ("Cancel", &[][..]),
        ("Hover", &["hover"][..]),
        ("Pressed", &["pressed"][..]),
        ("Install", &["default"][..]),
        ("Disabled", &["disabled"][..]),
    ] {
        let b = ui
            .add(
                row,
                "button_control",
                LayoutStyle::default(),
                Button::new(label, "noop", Value::Null),
            )
            .expect("button");
        for a in attrs {
            ui.set_attr(b, a, true);
        }
    }

    let find = FindPanel::build(ui, main, FindMode::Replace);
    let _ = find;
    let status = StatusBar::build(ui, main);
    {
        let s = ui.widget_mut::<StatusBar>(status).expect("status");
        s.set_position("Line 42, Column 7");
        s.set_indentation("Spaces: 4");
        s.set_line_endings("Unix");
        s.set_encoding("UTF-8");
        s.set_syntax("Rust");
        s.set_status("git", "main*");
    }

    let items = vec![
        QuickPanelItem::new("Preferences: Select UI Theme")
            .with_details(["Switch between the bundled themes"]),
        QuickPanelItem::new("File: Save All"),
        QuickPanelItem::new("Edit: Select All"),
        QuickPanelItem::new("View: Toggle Side Bar"),
    ];
    let qp = QuickPanel::build(
        ui,
        root,
        Rect::new(260.0, 140.0, 440.0, 0.0),
        items,
        "Command Palette",
    );
    let input = ui.children(qp)[0];
    ui.set_focus(Some(input));
    (root, qp)
}

fn render(head: &mut HeadlessUi, styles: &dyn StyleResolver, bg: Rgba, path: &str) {
    let scale = 2.0;
    let (w, h) = (900u32, 520u32);
    let mut ui = Ui::new("window", Container);
    build(&mut ui);
    ui.set_viewport(Size::new(w as f32 * scale, h as f32 * scale), scale, 13.0);
    ui.layout(&mut LayoutEnv {
        styles,
        text: head.ui(),
    });
    let list = ui.paint();
    let img = head.render(
        &list,
        ((w as f32 * scale) as u32, (h as f32 * scale) as u32),
        bg,
    );
    let file = std::io::BufWriter::new(std::fs::File::create(path).expect("create png"));
    let mut enc = png::Encoder::new(file, img.width, img.height);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header()
        .and_then(|mut w| w.write_image_data(&img.data))
        .expect("write png");
}

#[test]
fn render_bundled_themes() {
    let Some(mut head) = HeadlessUi::new() else {
        eprintln!("no GPU adapter; skipping");
        return;
    };
    let dir = std::env::var("HL_THEME_OUT")
        .unwrap_or_else(|_| std::env::temp_dir().display().to_string());
    std::fs::create_dir_all(&dir).expect("out dir");

    for (name, file) in [
        ("Hyperlime Dark", "theme-dark"),
        ("Hyperlime Light", "theme-light"),
        ("Hyperlime Adaptive", "theme-adaptive-default"),
    ] {
        let style = bundled::style(name).expect("bundled theme");
        render(&mut head, &style, Rgba::BLACK, &format!("{dir}/{file}.png"));
    }

    for (bg, fg, file) in [
        ("#272822", "#f8f8f2", "theme-adaptive-monokai"),
        ("#fdf6e3", "#586e75", "theme-adaptive-solarized-light"),
    ] {
        let mut style = bundled::style("Hyperlime Adaptive").expect("adaptive");
        let mut vars = serde_json::Map::new();
        vars.insert("--background".into(), json!(bg));
        vars.insert("--foreground".into(), json!(fg));
        style.set_variables(vars);
        render(&mut head, &style, Rgba::BLACK, &format!("{dir}/{file}.png"));
    }
}

#[allow(dead_code)]
fn _assert_style_is_resolver(s: &ThemeStyle) -> &dyn StyleResolver {
    s
}
