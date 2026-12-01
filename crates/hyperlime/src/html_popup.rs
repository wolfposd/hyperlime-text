//! The plugin HTML popup (`view.show_popup`): a floating box drawn over the
//! editor, rendered by `hl-minihtml` and clipped to the popup's rectangle.
//!
//! The widget owns the rendered [`hl_minihtml::Layout`] (in physical pixels,
//! at `(0,0)`) plus the chrome colours from the active colour scheme; the
//! shell positions the node absolutely near the caret or the anchor point
//! (see `Shell::sync_html_popup`). Clicks on links emit a `popup_navigate`
//! action with the `href`, which the shell forwards to the plugin host as
//! the `on_navigate` callback.

use hl_style::{Rgba, ViewColors};
use hl_ui::paint::DrawCmd;
use hl_ui::{
    Event, Handled, MeasureCx, PaintCx, Point, Rect, Size, TextMeasure, Widget, widget_any,
};
use serde_json::json;

/// Padding around the minihtml content, in physical pixels.
pub const POPUP_PAD: f32 = 8.0;
/// Corner radius of the popup box, in physical pixels.
pub const POPUP_RADIUS: f32 = 4.0;

/// The popup widget. See the [module docs](self).
#[derive(Debug)]
pub struct HtmlPopup {
    layout: Option<hl_minihtml::Layout>,
    bg: Rgba,
    border: Rgba,
}

impl HtmlPopup {
    /// A popup with the scheme's background/foreground as chrome.
    pub fn new(colors: ViewColors) -> HtmlPopup {
        HtmlPopup {
            layout: None,
            bg: colors.background,
            border: colors.foreground.with_alpha(90),
        }
    }

    /// Replaces the rendered content.
    pub fn set_layout(&mut self, layout: hl_minihtml::Layout) {
        self.layout = Some(layout);
    }

    /// The rendered content, if any.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn layout(&self) -> Option<&hl_minihtml::Layout> {
        self.layout.as_ref()
    }

    /// The size the popup wants, in physical pixels (content + padding).
    pub fn wanted_size(&self) -> Size {
        match &self.layout {
            Some(l) => Size::new(l.size.w + 2.0 * POPUP_PAD, l.size.h + 2.0 * POPUP_PAD),
            None => Size::new(2.0 * POPUP_PAD, 2.0 * POPUP_PAD),
        }
    }
}

impl Widget for HtmlPopup {
    fn measure(&mut self, cx: &mut MeasureCx<'_>, _max: Size) -> Size {
        let s = self.wanted_size();
        Size::new(s.w / cx.scale, s.h / cx.scale)
    }

    fn paint(&self, cx: &mut PaintCx<'_>) {
        let r = cx.rect;
        if r.w <= 0.0 || r.h <= 0.0 {
            return;
        }
        // Chrome: scheme background, thin border, rounded corners.
        cx.list.push(DrawCmd::Rect {
            rect: r,
            color: self.bg,
            radius: POPUP_RADIUS,
        });
        let b = 1.0f32.max(cx.scale * 0.5);
        let c = self.border;
        for rect in [
            Rect::new(r.x, r.y, r.w, b),
            Rect::new(r.x, r.bottom() - b, r.w, b),
            Rect::new(r.x, r.y, b, r.h),
            Rect::new(r.right() - b, r.y, b, r.h),
        ] {
            cx.list.push(DrawCmd::Rect {
                rect,
                color: c,
                radius: 0.0,
            });
        }
        // Content, translated to the padded origin and clipped to the box.
        let Some(l) = &self.layout else { return };
        let ox = r.x + POPUP_PAD;
        let oy = r.y + POPUP_PAD;
        cx.list.push(DrawCmd::PushClip(r));
        for cmd in &l.cmds {
            let cmd = match cmd {
                DrawCmd::Rect {
                    rect,
                    color,
                    radius,
                } => DrawCmd::Rect {
                    rect: Rect::new(rect.x + ox, rect.y + oy, rect.w, rect.h),
                    color: *color,
                    radius: *radius,
                },
                DrawCmd::Text {
                    origin,
                    text,
                    style,
                } => DrawCmd::Text {
                    origin: Point::new(origin.x + ox, origin.y + oy),
                    text: text.clone(),
                    style: style.clone(),
                },
                DrawCmd::PushClip(rect) => {
                    DrawCmd::PushClip(Rect::new(rect.x + ox, rect.y + oy, rect.w, rect.h))
                }
                DrawCmd::PopClip => DrawCmd::PopClip,
                other => other.clone(),
            };
            cx.list.push(cmd);
        }
        cx.list.push(DrawCmd::PopClip);
    }

    fn event(&mut self, cx: &mut hl_ui::EventCx<'_>, ev: &Event) -> Handled {
        match ev {
            Event::PointerUp {
                pos,
                button: hl_ui::MouseButton::Left,
                ..
            } => {
                let local = Point::new(pos.x - cx.rect.x, pos.y - cx.rect.y);
                let hit = self
                    .layout
                    .as_ref()
                    .and_then(|l| l.link_at(Point::new(local.x - POPUP_PAD, local.y - POPUP_PAD)))
                    .map(str::to_owned);
                if let Some(href) = hit {
                    cx.emit("popup_navigate", json!({ "href": href }));
                }
                Handled::Yes
            }
            Event::PointerDown { .. } | Event::Scroll { .. } => Handled::Yes,
            _ => Handled::No,
        }
    }

    widget_any!();
}

/// Renders `content` into a [`hl_minihtml::Layout`] at physical scale:
/// `max_width_dip` and the font size are DIPs, multiplied by `scale`.
pub fn render_popup(
    content: &str,
    max_width_dip: f32,
    font_size_dip: f32,
    scale: f32,
    variables: std::collections::HashMap<String, String>,
    m: &mut dyn TextMeasure,
) -> hl_minihtml::Layout {
    let opts = hl_minihtml::RenderOpts {
        max_width: max_width_dip * scale,
        font_size: font_size_dip * scale,
        variables,
    };
    hl_minihtml::render(content, &opts, m)
}

#[cfg(test)]
mod tests {
    use super::*;
    use hl_ui::widgets::Container;
    use hl_ui::{LayoutEnv, LayoutStyle, MonoMeasure, PlainStyle, Position, Ui};

    #[test]
    fn widget_paints_translated_cmds_in_a_tree() {
        let mut w = HtmlPopup::new(ViewColors::default());
        let mut m = MonoMeasure;
        let l = render_popup(
            "<p>hi <a href=\"subl:go\">go</a></p>",
            200.0,
            12.0,
            1.0,
            Default::default(),
            &mut m,
        );
        w.set_layout(l);
        let want = w.wanted_size();
        assert!(want.w > 2.0 * POPUP_PAD && want.h > 2.0 * POPUP_PAD);

        let mut ui = Ui::new("window", Container);
        let node = ui
            .add(
                ui.root(),
                "html_popup",
                LayoutStyle {
                    position: Position::Absolute(Rect::new(30.0, 40.0, want.w, want.h)),
                    clip: true,
                    ..LayoutStyle::default()
                },
                w,
            )
            .unwrap();
        ui.set_viewport(Size::new(1000.0, 700.0), 1.0, 12.0);
        let mut m2 = MonoMeasure;
        ui.layout(&mut LayoutEnv {
            styles: &PlainStyle::default(),
            text: &mut m2,
        });
        let list = ui.paint();
        let texts: Vec<&str> = list
            .cmds
            .iter()
            .filter_map(|c| match c {
                DrawCmd::Text { text, origin, .. } => {
                    // Content is translated to the padded origin (30+8, 40+8).
                    assert!(origin.x >= 38.0 && origin.y >= 48.0, "{origin:?}");
                    Some(text.as_str())
                }
                _ => None,
            })
            .collect();
        assert!(texts.contains(&"hi") && texts.contains(&"go"), "{texts:?}");
        // The link rect is in layout-local coordinates.
        let l = ui.widget::<HtmlPopup>(node).unwrap().layout().unwrap();
        let link = &l.links[0];
        assert_eq!(link.1, "subl:go");
        assert!(
            l.link_at(Point::new(link.0.x + 0.5, link.0.y + 0.5))
                .is_some()
        );
        assert!(l.link_at(Point::new(9999.0, 9999.0)).is_none());
        // The chrome (scheme background, rounded) is painted at the
        // node's position.
        let chrome = list
            .cmds
            .iter()
            .find_map(|c| match c {
                DrawCmd::Rect {
                    rect,
                    color,
                    radius,
                } if *color == ViewColors::default().background && *radius == POPUP_RADIUS => {
                    Some(*rect)
                }
                _ => None,
            })
            .expect("chrome rect");
        assert_eq!(chrome, Rect::new(30.0, 40.0, want.w, want.h));
    }
}
