//! The content area of an HTML sheet (`window.new_html_sheet`): a scrollable
//! page of rendered minihtml laid over the group's editor view.
//!
//! The widget owns the rendered [`hl_minihtml::Layout`] (physical pixels, at
//! `(0, 0)`) and a vertical scroll offset. Link clicks emit an
//! `html_sheet_navigate` action with the `href`; the shell runs `subl:`
//! links as commands (see [`parse_subl_href`]) and opens `http(s)` links.

use hl_style::Rgba;
use hl_ui::paint::DrawCmd;
use hl_ui::{Event, Handled, MeasureCx, PaintCx, Point, Size, TextMeasure, Widget, widget_any};
use serde_json::{Value, json};

/// Padding around the page, in DIPs.
pub const SHEET_PAD: f32 = 8.0;

/// The sheet widget. See the [module docs](self).
#[derive(Debug)]
pub struct HtmlSheetView {
    layout: Option<hl_minihtml::Layout>,
    bg: Rgba,
    /// Scroll offset in physical pixels.
    scroll: f32,
    /// Padding in physical pixels (`SHEET_PAD` times the scale).
    pad: f32,
}

impl HtmlSheetView {
    /// An empty sheet with the scheme background.
    pub fn new(bg: Rgba) -> HtmlSheetView {
        HtmlSheetView {
            layout: None,
            bg,
            scroll: 0.0,
            pad: SHEET_PAD,
        }
    }

    /// Replaces the rendered page and the chrome; the scroll offset is kept
    /// (and clamped when painting).
    pub fn set_layout(&mut self, layout: hl_minihtml::Layout, bg: Rgba, pad: f32) {
        self.layout = Some(layout);
        self.bg = bg;
        self.pad = pad;
    }

    fn max_scroll(&self, view_h: f32) -> f32 {
        let content = self.layout.as_ref().map_or(0.0, |l| l.size.h) + 2.0 * self.pad;
        (content - view_h).max(0.0)
    }
}

impl Widget for HtmlSheetView {
    fn measure(&mut self, _cx: &mut MeasureCx<'_>, _max: Size) -> Size {
        Size::default()
    }

    fn paint(&self, cx: &mut PaintCx<'_>) {
        let r = cx.rect;
        if r.w <= 0.0 || r.h <= 0.0 {
            return;
        }
        cx.list.push(DrawCmd::Rect {
            rect: r,
            color: self.bg,
            radius: 0.0,
        });
        let Some(l) = &self.layout else { return };
        let scroll = self.scroll.min(self.max_scroll(r.h));
        let (ox, oy) = (r.x + self.pad, r.y + self.pad - scroll);
        cx.list.push(DrawCmd::PushClip(r));
        for cmd in &l.cmds {
            cx.list.push(cmd.translated(ox, oy));
        }
        cx.list.push(DrawCmd::PopClip);
    }

    fn event(&mut self, cx: &mut hl_ui::EventCx<'_>, ev: &Event) -> Handled {
        match ev {
            Event::Scroll { delta, .. } => {
                let old = self.scroll;
                self.scroll = (self.scroll + delta.y).clamp(0.0, self.max_scroll(cx.rect.h));
                if self.scroll != old {
                    cx.request_paint();
                }
                Handled::Yes
            }
            Event::PointerUp {
                pos,
                button: hl_ui::MouseButton::Left,
                ..
            } => {
                let scroll = self.scroll.min(self.max_scroll(cx.rect.h));
                let local = Point::new(
                    pos.x - cx.rect.x - self.pad,
                    pos.y - cx.rect.y - self.pad + scroll,
                );
                let hit = self
                    .layout
                    .as_ref()
                    .and_then(|l| l.link_at(local))
                    .map(str::to_owned);
                if let Some(href) = hit {
                    cx.emit("html_sheet_navigate", json!({ "href": href }));
                }
                Handled::Yes
            }
            Event::PointerDown { .. } => Handled::Yes,
            _ => Handled::No,
        }
    }

    widget_any!();
}

/// Renders `content` at physical scale: `width_px` is the page width
/// without padding.
pub fn render_sheet(
    content: &str,
    width_px: f32,
    font_size_px: f32,
    scale: f32,
    variables: std::collections::HashMap<String, String>,
    m: &mut dyn TextMeasure,
) -> hl_minihtml::Layout {
    let opts = hl_minihtml::RenderOpts {
        max_width: width_px.max(1.0),
        font_size: font_size_px,
        scale,
        variables,
    };
    hl_minihtml::render(content, &opts, m)
}

/// Splits a `subl:command_name {json args}` link into the command and its
/// arguments (`null` when absent or not valid JSON). `None` for any other
/// scheme.
pub fn parse_subl_href(href: &str) -> Option<(String, Value)> {
    let rest = href.strip_prefix("subl:")?.trim();
    let (name, args) = match rest.split_once(char::is_whitespace) {
        Some((n, a)) => (n, a.trim()),
        None => (rest, ""),
    };
    if name.is_empty() {
        return None;
    }
    let args = if args.is_empty() {
        Value::Null
    } else {
        serde_json::from_str(args).unwrap_or(Value::Null)
    };
    Some((name.to_owned(), args))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subl_links_parse() {
        assert_eq!(
            parse_subl_href("subl:save"),
            Some(("save".into(), Value::Null))
        );
        assert_eq!(
            parse_subl_href("subl:open_url {\"url\": \"https://x.y\"}"),
            Some(("open_url".into(), json!({"url": "https://x.y"})))
        );
        assert_eq!(
            parse_subl_href("subl:x {broken"),
            Some(("x".into(), Value::Null))
        );
        assert_eq!(parse_subl_href("https://example.com"), None);
        assert_eq!(parse_subl_href("subl:"), None);
    }
}
