//! The completion popup: a small list drawn at the caret.
//!
//! [`CompletionList`] is an `hl-ui` widget (class `quick_panel`, so it takes
//! the quick panel's look) without an input: the shell owns the state in the
//! [`Session`](crate::session::Session) and only feeds the rows and the
//! highlighted index in, and places the absolute node below (or above) the
//! caret. Matched characters of each trigger are drawn in the panel's
//! `match_fg`; the annotation (snippet description, kind) is right aligned.

use std::collections::HashMap;

use hl_snippets::Completion;
use hl_style::Rgba;
use hl_ui::widget_any;
use hl_ui::{MeasureCx, PaintCx, Point, Rect, Size, TextStyle, Widget};

/// Rows shown at once.
pub const MAX_ROWS: usize = 8;
/// Logical height of a row.
pub const ROW_HEIGHT: f32 = 22.0;
/// Logical padding inside the popup (the `quick_panel` content margin).
pub const CHROME: f32 = 12.0;

const MATCH_FG: Rgba = Rgba::rgb(0x61, 0xaf, 0xef);

#[derive(Clone, Debug, PartialEq, Eq)]
struct Row {
    trigger: String,
    annotation: String,
    indices: Vec<usize>,
}

/// The popup list widget. See the [module docs](self).
#[derive(Debug, Default)]
pub struct CompletionList {
    rows: Vec<Row>,
    selected: usize,
    scroll: usize,
    /// Measured x offset of each run start per row (from `measure`).
    run_x: HashMap<usize, Vec<f32>>,
    annotation_w: HashMap<usize, f32>,
}

/// `(start, end, matched)` runs of `text` for the matched char `indices`.
fn runs(text: &str, indices: &[usize]) -> Vec<(usize, usize, bool)> {
    let mut out: Vec<(usize, usize, bool)> = Vec::new();
    for i in 0..text.chars().count() {
        let m = indices.contains(&i);
        match out.last_mut() {
            Some(l) if l.2 == m => l.1 = i + 1,
            _ => out.push((i, i + 1, m)),
        }
    }
    out
}

fn slice(text: &str, s: usize, e: usize) -> String {
    text.chars().skip(s).take(e - s).collect()
}

impl CompletionList {
    /// Replaces the rows; true if anything changed.
    pub fn set(&mut self, items: &[Completion], selected: usize) -> bool {
        let rows: Vec<Row> = items
            .iter()
            .map(|c| Row {
                trigger: c.item.trigger.clone(),
                annotation: c.item.annotation.clone(),
                indices: c.indices.clone(),
            })
            .collect();
        let selected = selected.min(rows.len().saturating_sub(1));
        let changed = rows != self.rows || selected != self.selected;
        if rows != self.rows {
            self.scroll = 0;
        }
        self.rows = rows;
        self.selected = selected;
        if self.selected < self.scroll {
            self.scroll = self.selected;
        } else if self.selected >= self.scroll + MAX_ROWS {
            self.scroll = self.selected + 1 - MAX_ROWS;
        }
        changed
    }

    /// Rows currently drawn.
    pub fn visible_rows(&self) -> usize {
        self.rows.len().min(MAX_ROWS)
    }

    /// Logical size `(width, height)` the popup wants, estimated from the
    /// text lengths (the tree cannot size absolute nodes from content).
    pub fn wanted_size(&self, ui_font_size: f32) -> (f32, f32) {
        let chars = self
            .rows
            .iter()
            .map(|r| r.trigger.chars().count() + r.annotation.chars().count() + 3)
            .max()
            .unwrap_or(10);
        let w = (chars as f32 * ui_font_size * 0.62 + CHROME + 16.0).clamp(160.0, 460.0);
        (w, self.visible_rows() as f32 * ROW_HEIGHT + CHROME)
    }
}

impl Widget for CompletionList {
    fn measure(&mut self, cx: &mut MeasureCx<'_>, _max: Size) -> Size {
        let style = cx.text_style();
        self.run_x.clear();
        self.annotation_w.clear();
        let end = (self.scroll + MAX_ROWS).min(self.rows.len());
        for i in self.scroll..end {
            let r = &self.rows[i];
            let chars: Vec<char> = r.trigger.chars().collect();
            let xs = runs(&r.trigger, &r.indices)
                .iter()
                .map(|&(s, ..)| {
                    let prefix: String = chars[..s].iter().collect();
                    cx.text.measure(&prefix, &style).w
                })
                .collect();
            self.run_x.insert(i, xs);
            self.annotation_w
                .insert(i, cx.text.measure(&r.annotation, &style).w);
        }
        Size::new(0.0, self.visible_rows() as f32 * ROW_HEIGHT * cx.scale)
    }

    fn paint(&self, cx: &mut PaintCx<'_>) {
        let s = cx.scale;
        let ts = cx.text_style();
        let c = cx.content;
        let extra = |k: &str| {
            cx.style
                .extra
                .get(k)
                .and_then(|v| v.as_str())
                .and_then(Rgba::from_hex)
        };
        let match_fg = extra("match_fg").unwrap_or(MATCH_FG);
        let sel_bg = extra("selected_bg").unwrap_or(Rgba::rgb(0x3a, 0x6f, 0xb0).with_alpha(160));
        let annot_fg = extra("annotation_fg").unwrap_or(ts.color.with_alpha(150));
        let rh = ROW_HEIGHT * s;
        let line_h = ts.size_px * 1.25;
        let pad = 8.0 * s;
        let end = (self.scroll + MAX_ROWS).min(self.rows.len());
        for (vis, i) in (self.scroll..end).enumerate() {
            let r = &self.rows[i];
            let rect = Rect::new(c.x, c.y + vis as f32 * rh, c.w, rh);
            if i == self.selected {
                cx.list.rect(rect, sel_bg);
            }
            let y = rect.y + (rh - line_h) / 2.0;
            let rs = runs(&r.trigger, &r.indices);
            for (k, &(a, b, matched)) in rs.iter().enumerate() {
                let x = match self.run_x.get(&i).filter(|m| m.len() == rs.len()) {
                    Some(m) => m[k],
                    None => a as f32 * ts.size_px * 0.6,
                };
                let style = TextStyle {
                    color: if matched { match_fg } else { ts.color },
                    ..ts.clone()
                };
                cx.list.text(
                    Point::new(rect.x + pad + x, y),
                    slice(&r.trigger, a, b),
                    style,
                );
            }
            if !r.annotation.is_empty() {
                let w = self
                    .annotation_w
                    .get(&i)
                    .copied()
                    .unwrap_or(r.annotation.chars().count() as f32 * ts.size_px * 0.6);
                cx.list.text(
                    Point::new(rect.right() - pad - w, y),
                    r.annotation.clone(),
                    TextStyle {
                        color: annot_fg,
                        ..ts.clone()
                    },
                );
            }
        }
    }

    widget_any!();
}
