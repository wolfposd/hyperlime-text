//! Match-highlight runs are positioned by measured prefix widths, also for
//! absolutely positioned (fixed-rect) panels.

use hl_style::Rgba;
use hl_ui::widgets::Container;
use hl_ui::widgets::quick_panel::{QuickPanel, QuickPanelItem};
use hl_ui::*;

struct Style;
impl StyleResolver for Style {
    fn resolve(&self, _path: &[ElementRef<'_>]) -> ElementStyle {
        ElementStyle {
            fg: Some(Rgba::WHITE),
            ..ElementStyle::default()
        }
    }
}

/// Half-size glyphs, so positions differ from any fixed fallback guess.
struct Half;
impl TextMeasure for Half {
    fn measure(&mut self, text: &str, style: &TextStyle) -> Size {
        Size::new(
            text.chars().count() as f32 * style.size_px * 0.5,
            style.size_px,
        )
    }
}

fn layout(ui: &mut Ui) {
    ui.set_viewport(Size::new(1000.0, 800.0), 1.0, 10.0);
    let mut text = Half;
    ui.layout(&mut LayoutEnv {
        styles: &Style,
        text: &mut text,
    });
}

#[test]
fn run_origins_are_monotonic_prefix_widths() {
    let mut ui = Ui::new("window", Container);
    let root = ui.root();
    let id = QuickPanel::build(
        &mut ui,
        root,
        Rect::new(100.0, 20.0, 600.0, 0.0),
        vec![QuickPanelItem::new("Line: Join")],
        "Go",
    );
    layout(&mut ui);
    QuickPanel::sync(&mut ui, id);
    assert!(ui.dispatch(&Event::Text("lj".into())));
    QuickPanel::sync(&mut ui, id);
    layout(&mut ui);
    let runs: Vec<(String, f32)> = ui
        .paint()
        .cmds
        .iter()
        .filter_map(|c| match c {
            DrawCmd::Text { text, origin, .. } if text != "Go" && text != "lj" => {
                Some((text.clone(), origin.x))
            }
            _ => None,
        })
        .collect();
    let names: Vec<&str> = runs.iter().map(|r| r.0.as_str()).collect();
    assert_eq!(names, ["L", "ine: ", "J", "oin"]);
    let x0 = runs[0].1;
    let (mut prefix, mut last) = (0usize, f32::MIN);
    for (text, x) in &runs {
        assert!(*x > last, "origins must be monotonic");
        last = *x;
        assert_eq!(x - x0, prefix as f32 * 10.0 * 0.5);
        prefix += text.chars().count();
    }
}
