//! The build output panel: a read-only, scrollable list of text lines that
//! follows the end of the output while a build runs.
//!
//! This is a dedicated `hl-ui` widget rather than a second embedded editor
//! view. An embedded `Document` would need a second embed in the window
//! renderer, the snapshot path and the input routing (each assumes exactly one
//! editor); the widget is one self-contained file and reuses the UI display
//! list. What it gives up: text selection and clipboard copy of the output.
//!
//! # Actions
//!
//! * `output_open_line {"line"}`: a double click on output line `line`
//!   (0-based); the shell opens the error that line holds, if any.

use std::cell::Cell;
use std::collections::HashSet;

use hl_style::Rgba;
use hl_ui::{
    DrawCmd, Event, EventCx, Handled, MouseButton, PaintCx, Point, Rect, TextStyle, Widget,
};
use serde_json::json;

/// Logical padding around the text.
const PAD: f32 = 8.0;
/// Row height as a multiple of the font size.
const LINE_HEIGHT: f32 = 1.35;

/// The widget. See the [module docs](self).
#[derive(Debug)]
pub struct OutputView {
    lines: Vec<String>,
    errors: HashSet<usize>,
    selected: Option<usize>,
    /// Scroll offset in physical px; clamped when painting.
    scroll: Cell<f32>,
    /// Stick to the end while output arrives.
    follow: Cell<bool>,
    row_h: Cell<f32>,
    viewport_h: Cell<f32>,
    bg: Rgba,
    fg: Rgba,
    error_fg: Rgba,
    family: Option<String>,
    /// Logical font size.
    font_size: f32,
}

impl Default for OutputView {
    fn default() -> Self {
        Self {
            lines: Vec::new(),
            errors: HashSet::new(),
            selected: None,
            scroll: Cell::new(0.0),
            follow: Cell::new(true),
            row_h: Cell::new(0.0),
            viewport_h: Cell::new(0.0),
            bg: Rgba::BLACK,
            fg: Rgba::WHITE,
            error_fg: Rgba::rgb(0x8e, 0xc8, 0xff),
            family: None,
            font_size: 12.0,
        }
    }
}

impl OutputView {
    /// An empty view.
    pub fn new() -> Self {
        Self::default()
    }

    /// Replaces the shown lines; the view follows the end unless the user
    /// scrolled away from it.
    pub fn set_lines(&mut self, lines: Vec<String>) {
        if lines.len() < self.lines.len() {
            // A new build started: show it from the top, following again.
            self.follow.set(true);
            self.selected = None;
        }
        self.lines = lines;
    }

    /// Number of lines shown.
    #[cfg(test)]
    pub fn line_count(&self) -> usize {
        self.lines.len()
    }

    /// The lines shown (tests).
    #[cfg(test)]
    pub fn lines(&self) -> &[String] {
        &self.lines
    }

    /// Marks the output lines that hold a clickable error.
    pub fn set_error_lines(&mut self, lines: impl IntoIterator<Item = usize>) {
        self.errors = lines.into_iter().collect();
    }

    /// Colours and font, from the editor's.
    pub fn set_look(&mut self, bg: Rgba, fg: Rgba, family: Option<String>, font_size: f32) {
        self.bg = bg;
        self.fg = fg;
        self.family = family;
        self.font_size = font_size;
    }

    fn max_scroll(&self) -> f32 {
        let content = self.lines.len() as f32 * self.row_h.get();
        (content - self.viewport_h.get()).max(0.0)
    }

    fn row_at(&self, y: f32, content: Rect) -> Option<usize> {
        let rh = self.row_h.get();
        if rh <= 0.0 || y < content.y {
            return None;
        }
        let row = ((y - content.y + self.scroll.get()) / rh).floor() as usize;
        (row < self.lines.len()).then_some(row)
    }
}

impl Widget for OutputView {
    fn paint(&self, cx: &mut PaintCx<'_>) {
        let size = self.font_size * cx.scale;
        let rh = (size * LINE_HEIGHT).round().max(1.0);
        self.row_h.set(rh);
        let pad = PAD * cx.scale;
        let content = Rect::new(
            cx.rect.x + pad,
            cx.rect.y + pad * 0.5,
            (cx.rect.w - 2.0 * pad).max(0.0),
            (cx.rect.h - pad).max(0.0),
        );
        self.viewport_h.set(content.h);
        let max = self.max_scroll();
        if self.follow.get() {
            self.scroll.set(max);
        } else {
            self.scroll.set(self.scroll.get().clamp(0.0, max));
        }
        let scroll = self.scroll.get();
        cx.list.rect(cx.rect, self.bg);
        // A hairline separating the panel from the editor above it.
        cx.list.rect(
            Rect::new(cx.rect.x, cx.rect.y, cx.rect.w, 1.0f32.max(cx.scale * 0.5)),
            self.fg.with_alpha(40),
        );
        cx.list.push(DrawCmd::PushClip(content));
        let first = (scroll / rh).floor() as usize;
        let count = (content.h / rh).ceil() as usize + 1;
        let style = TextStyle {
            color: self.fg,
            size_px: size,
            family: self.family.clone(),
            bold: false,
            italic: false,
        };
        for row in first..(first + count).min(self.lines.len()) {
            let y = content.y + row as f32 * rh - scroll;
            let is_error = self.errors.contains(&row);
            if self.selected == Some(row) {
                cx.list.rect(
                    Rect::new(content.x - pad * 0.5, y, content.w + pad, rh),
                    self.fg.with_alpha(28),
                );
            }
            let mut s = style.clone();
            if is_error {
                s.color = self.error_fg;
            }
            cx.list.text(
                Point::new(content.x, y + (rh - size) / 2.0 - size * 0.08),
                self.lines[row].as_str(),
                s,
            );
        }
        cx.list.push(DrawCmd::PopClip);
    }

    fn event(&mut self, cx: &mut EventCx<'_>, ev: &Event) -> Handled {
        match ev {
            Event::Scroll { delta, .. } => {
                self.viewport_h.set(cx.content.h);
                let max = self.max_scroll();
                let new = (self.scroll.get() + delta.y).clamp(0.0, max);
                self.scroll.set(new);
                self.follow.set(new >= max - 1.0);
                cx.request_paint();
                Handled::Yes
            }
            Event::PointerDown {
                pos,
                button: MouseButton::Left,
                clicks,
                ..
            } => {
                let pad = PAD * cx.scale;
                let content = Rect::new(
                    cx.rect.x + pad,
                    cx.rect.y + pad * 0.5,
                    (cx.rect.w - 2.0 * pad).max(0.0),
                    (cx.rect.h - pad).max(0.0),
                );
                if let Some(row) = self.row_at(pos.y, content) {
                    self.selected = Some(row);
                    if *clicks >= 2 {
                        cx.emit("output_open_line", json!({ "line": row }));
                    }
                    cx.request_paint();
                }
                Handled::Yes
            }
            Event::PointerUp { .. } => Handled::Yes,
            _ => Handled::No,
        }
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}
