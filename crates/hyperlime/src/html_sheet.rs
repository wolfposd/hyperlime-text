//! The content area of an HTML sheet (`window.new_html_sheet`) or an image
//! sheet (an image file opened in a tab): a scrollable page of rendered
//! minihtml laid over the group's editor view.
//!
//! The widget owns the rendered [`hl_minihtml::Layout`] (physical pixels, at
//! `(0, 0)`) and a vertical scroll offset. Link clicks emit an
//! `html_sheet_navigate` action with the `href`; the shell runs `subl:`
//! links as commands (see [`parse_subl_href`]) and opens `http(s)` links.
//!
//! Text can be selected: a press and drag selects from the press point, a
//! double click selects the word, shift+click extends. The keyboard reaches
//! the page through [`HtmlSheetView::key`] (the shell forwards keys while
//! the sheet is the active tab): arrows, Page Up/Down, space / shift+space
//! and Home/End (or primary+Up/Down) scroll; primary+A selects everything
//! and primary+C copies the selection (returned as [`SheetKey::Copy`]).
//!
//! An image sheet's page is built by [`render_image`]: the picture centred
//! in the view, scaled down (never up) to fit.

use std::path::Path;

use hl_minihtml::TextPos;
use hl_style::Rgba;
use hl_ui::paint::DrawCmd;
use hl_ui::{
    Event, Handled, KeyCode, KeyInput, MeasureCx, PaintCx, Point, Rect, Size, TextMeasure, Widget,
    widget_any,
};
use serde_json::{Value, json};

/// Padding around the page, in DIPs.
pub const SHEET_PAD: f32 = 8.0;

/// Scroll step of the Up/Down arrows, in DIPs.
pub const LINE_STEP: f32 = 20.0;

/// What a key did to the sheet (see [`HtmlSheetView::key`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SheetKey {
    /// Not a sheet key: the caller handles it.
    Ignored,
    /// Handled (scrolled, selected).
    Handled,
    /// Copy this text to the clipboard.
    Copy(String),
}

/// The sheet widget. See the [module docs](self).
#[derive(Debug)]
pub struct HtmlSheetView {
    layout: Option<hl_minihtml::Layout>,
    bg: Rgba,
    /// Selection highlight colour.
    sel_color: Rgba,
    /// Scroll offset in physical pixels.
    scroll: f32,
    /// Padding in physical pixels (`SHEET_PAD` times the scale).
    pad: f32,
    /// The selection: anchor and head.
    sel: Option<(TextPos, TextPos)>,
    /// A left-button drag is selecting text.
    dragging: bool,
    /// The keyboard can focus the page (the right panel's pages; group
    /// sheets are not focused by the pointer).
    focusable: bool,
}

impl HtmlSheetView {
    /// An empty sheet with the scheme background.
    pub fn new(bg: Rgba) -> HtmlSheetView {
        HtmlSheetView {
            layout: None,
            bg,
            sel_color: Rgba::new(0x44, 0x88, 0xff, 0x60),
            scroll: 0.0,
            pad: SHEET_PAD,
            sel: None,
            dragging: false,
            focusable: false,
        }
    }

    /// Lets the keyboard focus the page (see [`focusable`](Self::focusable)).
    pub fn with_focusable(mut self, on: bool) -> Self {
        self.focusable = on;
        self
    }

    /// Replaces the rendered page and the chrome; the scroll offset is kept
    /// (and clamped when painting). The selection is kept if the text up to
    /// its end is the same (a transcript that grew), else dropped: its
    /// positions belong to the old page.
    pub fn set_layout(&mut self, layout: hl_minihtml::Layout, bg: Rgba, pad: f32) {
        let kept = self.sel.filter(|&(a, b)| {
            let (start, end) = (TextPos::default(), a.max(b));
            self.layout
                .as_ref()
                .is_some_and(|old| old.text_between(start, end) == layout.text_between(start, end))
        });
        if kept.is_none() {
            self.dragging = false;
        }
        self.sel = kept;
        self.layout = Some(layout);
        self.bg = bg;
        self.pad = pad;
    }

    /// The colour the selection is highlighted with.
    pub fn set_selection_color(&mut self, color: Rgba) {
        self.sel_color = color;
    }

    /// The selected text (empty without a selection).
    pub fn selected_text(&self) -> String {
        match (&self.layout, self.sel) {
            (Some(l), Some((a, b))) => l.text_between(a, b),
            _ => String::new(),
        }
    }

    /// True when the page is scrolled to its end (or fits the view `view_h`
    /// physical px tall).
    pub fn at_bottom(&self, view_h: f32) -> bool {
        self.clamped_scroll(view_h) >= self.max_scroll(view_h) - 0.5
    }

    /// Scrolls to the end of the page (`view_h` physical px tall).
    pub fn scroll_to_bottom(&mut self, view_h: f32) {
        self.scroll = self.max_scroll(view_h);
    }

    fn max_scroll(&self, view_h: f32) -> f32 {
        let content = self.layout.as_ref().map_or(0.0, |l| l.size.h) + 2.0 * self.pad;
        (content - view_h).max(0.0)
    }

    /// The scroll offset clamped for a view `view_h` tall.
    fn clamped_scroll(&self, view_h: f32) -> f32 {
        self.scroll.min(self.max_scroll(view_h))
    }

    /// `pos` (window px) in page coordinates for the view `rect`.
    fn to_page(&self, rect: Rect, pos: Point) -> Point {
        Point::new(
            pos.x - rect.x - self.pad,
            pos.y - rect.y - self.pad + self.clamped_scroll(rect.h),
        )
    }

    /// Handles a key while the sheet has the keyboard; `view_h` is the
    /// sheet's height in physical px.
    pub fn key(&mut self, k: KeyInput, view_h: f32) -> SheetKey {
        let line = LINE_STEP * self.pad / SHEET_PAD;
        let page = (view_h - line).max(line);
        let max = self.max_scroll(view_h);
        let primary = k.mods.primary();
        let target = match k.code {
            KeyCode::Char(c) if primary && c.eq_ignore_ascii_case(&'c') => {
                return SheetKey::Copy(self.selected_text());
            }
            KeyCode::Char(c) if primary && c.eq_ignore_ascii_case(&'a') => {
                if let Some(l) = &self.layout {
                    self.sel = l.text_start().zip(l.text_end());
                }
                return SheetKey::Handled;
            }
            KeyCode::Up if primary => 0.0,
            KeyCode::Down if primary => max,
            KeyCode::Up => self.scroll - line,
            KeyCode::Down => self.scroll + line,
            KeyCode::PageUp => self.scroll - page,
            KeyCode::PageDown => self.scroll + page,
            KeyCode::Char(' ') if k.mods.shift => self.scroll - page,
            KeyCode::Char(' ') if !primary && !k.mods.alt => self.scroll + page,
            KeyCode::Home => 0.0,
            KeyCode::End => max,
            _ => return SheetKey::Ignored,
        };
        self.scroll = target.clamp(0.0, max);
        SheetKey::Handled
    }
}

impl Widget for HtmlSheetView {
    fn focusable(&self) -> bool {
        self.focusable
    }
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
        let scroll = self.clamped_scroll(r.h);
        let (ox, oy) = (r.x + self.pad, r.y + self.pad - scroll);
        cx.list.push(DrawCmd::PushClip(r));
        for cmd in &l.cmds {
            cx.list.push(cmd.translated(ox, oy));
        }
        if let Some((a, b)) = self.sel {
            for s in l.selection_rects(a, b) {
                cx.list.push(DrawCmd::Rect {
                    rect: Rect::new(s.x + ox, s.y + oy, s.w, s.h),
                    color: self.sel_color,
                    radius: 0.0,
                });
            }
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
            Event::PointerDown {
                pos,
                button: hl_ui::MouseButton::Left,
                clicks,
                mods,
            } => {
                let local = self.to_page(cx.rect, *pos);
                let hit = self.layout.as_ref().and_then(|l| l.hit_text(local));
                if let Some(p) = hit {
                    // Quick clicks on a link follow it each time.
                    let link = self.layout.as_ref().and_then(|l| l.link_at(local));
                    self.sel = if *clicks >= 2 && link.is_none() {
                        self.layout.as_ref().and_then(|l| l.word_at(p))
                    } else if mods.shift
                        && let Some((anchor, _)) = self.sel
                    {
                        Some((anchor, p))
                    } else {
                        Some((p, p))
                    };
                    self.dragging = *clicks < 2;
                } else {
                    self.sel = None;
                }
                cx.request_paint();
                Handled::Yes
            }
            Event::PointerMove(pos) if self.dragging => {
                let local = self.to_page(cx.rect, *pos);
                if let (Some(l), Some((anchor, head))) = (&self.layout, self.sel)
                    && let Some(p) = l.hit_text(local)
                    && p != head
                {
                    self.sel = Some((anchor, p));
                    cx.request_paint();
                }
                Handled::Yes
            }
            Event::PointerUp {
                pos,
                button: hl_ui::MouseButton::Left,
                ..
            } => {
                self.dragging = false;
                // A click (no text selected) on a link follows it.
                if self.sel.is_some_and(|(a, b)| a != b) {
                    return Handled::Yes;
                }
                let local = self.to_page(cx.rect, *pos);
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

/// The used size of an image `image_w` x `image_h` (image pixels) shown at
/// `scale` (one image pixel per DIP) in a box `avail_w` x `avail_h`
/// (physical px): scaled down to fit, keeping the aspect ratio, never up.
pub fn fit_image(image_w: f32, image_h: f32, scale: f32, avail_w: f32, avail_h: f32) -> Size {
    let (w, h) = (image_w * scale, image_h * scale);
    if w <= 0.0 || h <= 0.0 {
        return Size::default();
    }
    let k = (avail_w.max(1.0) / w).min(avail_h.max(1.0) / h).min(1.0);
    Size::new((w * k).max(1.0), (h * k).max(1.0))
}

/// The page of an image sheet showing the file at `path` in a view of
/// `view_w` x `view_h` physical px (without padding): the picture centred
/// and scaled down to fit (see [`fit_image`]). A file that cannot be read
/// or decoded shows a message instead.
pub fn render_image(
    path: &Path,
    view_w: f32,
    view_h: f32,
    font_size_px: f32,
    scale: f32,
    variables: std::collections::HashMap<String, String>,
    m: &mut dyn TextMeasure,
) -> hl_minihtml::Layout {
    let source = std::fs::read(path)
        .ok()
        .and_then(|b| hl_minihtml::images::decode_bytes(&b));
    let Some(source) = source else {
        let msg = format!(
            "<p>Unable to display the image {}</p>",
            html_escape(&path.display().to_string())
        );
        return render_sheet(&msg, view_w, font_size_px, scale, variables, m);
    };
    let (iw, ih) = source.intrinsic_size();
    let size = fit_image(iw, ih, scale, view_w, view_h);
    let image = match &source {
        hl_minihtml::images::ImageSource::Pixels(p) => Some(p.clone()),
        hl_minihtml::images::ImageSource::Svg(s) => {
            s.rasterize(size.w, size.h).map(std::sync::Arc::new)
        }
    };
    let mut layout = hl_minihtml::Layout {
        size: Size::new(view_w.max(size.w), view_h.max(size.h)),
        ..hl_minihtml::Layout::default()
    };
    if let Some(image) = image {
        let x = ((view_w - size.w) / 2.0).max(0.0).round();
        let y = ((view_h - size.h) / 2.0).max(0.0).round();
        layout.cmds.push(DrawCmd::Image {
            rect: Rect::new(x, y, size.w, size.h),
            image,
            opacity: 1.0,
        });
    }
    layout
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Replaces the `%XX` escapes of `s`.
fn percent_decode(s: &str) -> String {
    let mut out = Vec::with_capacity(s.len());
    let mut rest = s.as_bytes();
    while let Some((&b, tail)) = rest.split_first() {
        let hex = |i: usize| tail.get(i).and_then(|c| char::from(*c).to_digit(16));
        if b == b'%'
            && let (Some(hi), Some(lo)) = (hex(0), hex(1))
        {
            out.push((hi * 16 + lo) as u8);
            rest = &tail[2..];
        } else {
            out.push(b);
            rest = tail;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Splits a `subl:command_name {json args}` link into the command and its
/// arguments (`null` when absent or not valid JSON). The link may be percent
/// encoded as a whole, as `sublime.command_url` does. `None` for any other
/// scheme.
pub fn parse_subl_href(href: &str) -> Option<(String, Value)> {
    let rest = href.strip_prefix("subl:")?.trim();
    // An encoded link has no spaces; in any other a `%` is just a `%`.
    let decoded = (!rest.contains(char::is_whitespace)).then(|| percent_decode(rest));
    let rest = decoded.as_deref().unwrap_or(rest);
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

    fn page(src: &str) -> hl_minihtml::Layout {
        render_sheet(
            src,
            300.0,
            14.0,
            1.0,
            Default::default(),
            &mut hl_ui::MonoMeasure,
        )
    }

    #[test]
    fn keys_scroll_and_clamp() {
        let lines: String = (0..100).map(|i| format!("<p>l{i}</p>")).collect();
        let mut v = HtmlSheetView::new(Rgba::BLACK);
        v.set_layout(page(&lines), Rgba::BLACK, SHEET_PAD);
        let key = |code, mods| KeyInput { code, mods };
        let none = hl_ui::Mods::default();
        let shift = hl_ui::Mods {
            shift: true,
            ..none
        };
        assert_eq!(v.key(key(KeyCode::Down, none), 200.0), SheetKey::Handled);
        assert_eq!(v.scroll, LINE_STEP);
        v.key(key(KeyCode::PageDown, none), 200.0);
        assert_eq!(v.scroll, LINE_STEP + 200.0 - LINE_STEP);
        v.key(key(KeyCode::Char(' '), shift), 200.0);
        assert_eq!(v.scroll, LINE_STEP);
        v.key(key(KeyCode::Char(' '), none), 200.0);
        assert_eq!(v.scroll, 200.0);
        v.key(key(KeyCode::End, none), 200.0);
        let max = v.max_scroll(200.0);
        assert!(max > 1000.0);
        assert_eq!(v.scroll, max);
        v.key(key(KeyCode::Down, none), 200.0);
        assert_eq!(v.scroll, max, "clamped at the bottom");
        v.key(key(KeyCode::Home, none), 200.0);
        assert_eq!(v.scroll, 0.0);
        v.key(key(KeyCode::Up, none), 200.0);
        assert_eq!(v.scroll, 0.0, "clamped at the top");
        assert_eq!(v.key(key(KeyCode::Left, none), 200.0), SheetKey::Ignored);
        assert_eq!(
            v.key(key(KeyCode::Char('x'), none), 200.0),
            SheetKey::Ignored
        );
    }

    #[test]
    fn a_selection_survives_a_page_that_only_changed_after_it() {
        let mut v = HtmlSheetView::new(Rgba::BLACK);
        let set = |v: &mut HtmlSheetView, src| v.set_layout(page(src), Rgba::BLACK, SHEET_PAD);
        set(&mut v, "<p>one two</p><p>1s</p>");
        // The second word, dragged backwards.
        v.sel = Some((TextPos::new(1, 3), TextPos::new(1, 0)));
        v.dragging = true;
        set(&mut v, "<p>one two</p><p>2s</p><p>more</p>");
        assert_eq!(v.selected_text(), "two");
        assert!(v.dragging, "a drag goes on");
        set(&mut v, "<p>new</p><p>one two</p>");
        assert_eq!(v.selected_text(), "", "the text before it changed");
        assert!(!v.dragging);
    }

    #[test]
    fn select_all_and_copy() {
        let mut v = HtmlSheetView::new(Rgba::BLACK);
        v.set_layout(page("<h1>Title</h1><p>one two</p>"), Rgba::BLACK, SHEET_PAD);
        let primary = if cfg!(target_os = "macos") {
            hl_ui::Mods {
                super_: true,
                ..Default::default()
            }
        } else {
            hl_ui::Mods {
                ctrl: true,
                ..Default::default()
            }
        };
        let k = |c| KeyInput {
            code: KeyCode::Char(c),
            mods: primary,
        };
        assert_eq!(v.key(k('c'), 100.0), SheetKey::Copy(String::new()));
        assert_eq!(v.key(k('a'), 100.0), SheetKey::Handled);
        assert_eq!(
            v.key(k('c'), 100.0),
            SheetKey::Copy("Title\none two".into())
        );
        // New content drops the selection.
        v.set_layout(page("<p>x</p>"), Rgba::BLACK, SHEET_PAD);
        assert_eq!(v.selected_text(), "");
    }

    #[test]
    fn images_fit_without_upscaling() {
        assert_eq!(
            fit_image(100.0, 50.0, 1.0, 400.0, 400.0),
            Size::new(100.0, 50.0)
        );
        assert_eq!(
            fit_image(100.0, 50.0, 2.0, 400.0, 400.0),
            Size::new(200.0, 100.0)
        );
        assert_eq!(
            fit_image(800.0, 400.0, 1.0, 400.0, 400.0),
            Size::new(400.0, 200.0)
        );
        assert_eq!(
            fit_image(100.0, 400.0, 1.0, 400.0, 200.0),
            Size::new(50.0, 200.0)
        );
        assert_eq!(fit_image(0.0, 4.0, 1.0, 10.0, 10.0), Size::default());
    }

    #[test]
    fn image_page_is_centred_or_a_message() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.png");
        let mut png = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut png, 20, 10);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            let mut w = enc.write_header().unwrap();
            w.write_image_data(&[200; 20 * 10 * 4]).unwrap();
        }
        std::fs::write(&path, &png).unwrap();
        let m = &mut hl_ui::MonoMeasure;
        let l = render_image(&path, 100.0, 60.0, 14.0, 2.0, Default::default(), m);
        let rects: Vec<Rect> = l
            .cmds
            .iter()
            .filter_map(|c| match c {
                DrawCmd::Image { rect, .. } => Some(*rect),
                _ => None,
            })
            .collect();
        assert_eq!(rects, [Rect::new(30.0, 20.0, 40.0, 20.0)]);
        assert_eq!(l.size, Size::new(100.0, 60.0));
        let missing = render_image(
            &dir.path().join("nope.png"),
            100.0,
            60.0,
            14.0,
            1.0,
            Default::default(),
            m,
        );
        assert!(missing.texts.iter().any(|t| t.text == "Unable"));
    }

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
        // What `sublime.command_url` makes.
        assert_eq!(
            parse_subl_href("subl:go%20%7B%22to%22%3A%22%C3%BC%205%25%22%7D"),
            Some(("go".into(), json!({"to": "ü 5%"})))
        );
        assert_eq!(parse_subl_href("https://example.com"), None);
        assert_eq!(parse_subl_href("subl:"), None);
    }
}
