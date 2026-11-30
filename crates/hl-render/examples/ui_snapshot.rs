//! Lay out and render a small `hl_ui` tree offscreen and save it as a PNG:
//! `cargo run -p hl-render --example ui_snapshot -- out.png`

use hl_render::headless::HeadlessUi;
use hl_style::Rgba;
use hl_ui::widgets::{Button, Container, Label};
use hl_ui::{
    Axis, ElementRef, ElementStyle, Insets, Layer, LayoutEnv, LayoutStyle, Length, PlainStyle,
    Position, Rect, Size, StyleResolver, Ui,
};

/// `PlainStyle` with a raised, rounded overlay panel and a rounder button.
struct DemoStyle(PlainStyle);

impl StyleResolver for DemoStyle {
    fn resolve(&self, path: &[ElementRef<'_>]) -> ElementStyle {
        let mut s = self.0.resolve(path);
        match path.last().map(|e| e.class) {
            Some("overlay_control") => {
                s.layers = vec![Layer {
                    tint: Some(Rgba::rgb(0x3b, 0x42, 0x52)),
                    radius: 8.0,
                    ..Layer::default()
                }];
            }
            Some("button_control") => {
                for l in &mut s.layers {
                    l.tint = Some(Rgba::rgb(0x3a, 0x6f, 0xb0));
                    l.radius = 10.0;
                }
            }
            _ => {}
        }
        s
    }
}

fn main() {
    let path = std::env::args().nth(1).unwrap_or("ui.png".into());
    let scale = 2.0;
    let (w, h) = (420u32, 220u32);
    let Some(mut head) = HeadlessUi::new() else {
        eprintln!("no GPU adapter available");
        std::process::exit(1);
    };

    let mut ui = Ui::new("window", Container);
    let root = ui.root();
    ui.layout_mut(root).expect("root").padding = Insets::all(10.0);
    ui.layout_mut(root).expect("root").gap = 12.0;

    let row = ui
        .add(root, "tabset_control", LayoutStyle::default(), Container)
        .expect("row");
    for (i, name) in ["main.rs", "lib.rs", "Cargo.toml"].iter().enumerate() {
        let tab = ui
            .add(
                row,
                "tab_control",
                LayoutStyle::default(),
                Label::new(*name),
            )
            .expect("tab");
        ui.set_attr(tab, "selected", i == 1);
    }
    ui.add(
        root,
        "button_control",
        LayoutStyle::default(),
        Button::new("Save All", "save_all", serde_json::Value::Null),
    )
    .expect("button");

    // An overlay panel with a long label, clipped to the panel.
    let overlay = ui
        .add(
            root,
            "overlay_control",
            LayoutStyle {
                axis: Axis::Vertical,
                position: Position::Absolute(Rect::new(120.0, 24.0, 150.0, 70.0)),
                width: Length::Fixed(150.0),
                height: Length::Fixed(70.0),
                padding: Insets::all(6.0),
                clip: true,
                ..LayoutStyle::default()
            },
            Container,
        )
        .expect("overlay");
    ui.add(
        overlay,
        "label_control",
        LayoutStyle::default(),
        Label::new("Overlay: this long label is clipped at the panel edge"),
    )
    .expect("label");

    let (pw, ph) = ((w as f32 * scale) as u32, (h as f32 * scale) as u32);
    ui.set_viewport(Size::new(pw as f32, ph as f32), scale, 13.0);
    let styles = DemoStyle(PlainStyle::default());
    ui.layout(&mut LayoutEnv {
        styles: &styles,
        text: head.ui(),
    });
    let list = ui.paint();
    let img = head.render(&list, (pw, ph), Rgba::TRANSPARENT);

    let file = std::io::BufWriter::new(std::fs::File::create(&path).expect("create output"));
    let mut enc = png::Encoder::new(file, img.width, img.height);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header()
        .and_then(|mut w| w.write_image_data(&img.data))
        .expect("write png");
    println!("wrote {path}");
}
