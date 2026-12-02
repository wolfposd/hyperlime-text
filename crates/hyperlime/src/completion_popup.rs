//! The completion popup: a small list drawn at the caret.
//!
//! [`CompletionList`] is an `hl-ui` widget (class `quick_panel`, so it takes
//! the quick panel's look) without an input: the shell owns the state in the
//! [`Session`](crate::session::Session) and only feeds the rows and the
//! highlighted index in, and places the absolute node below (or above) the
//! caret. Matched characters of each trigger are drawn in the panel's
//! `match_fg`; the annotation (snippet description, kind) is right aligned.
//! Items with a kind get a coloured badge (see [`kind_color`]); when any
//! item has `details`, a footer line shows the highlighted item's (as plain
//! text: minihtml tags are dropped).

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
    /// Badge letter and colour.
    kind: Option<(String, Option<Rgba>)>,
    /// Plain-text details.
    details: String,
}

/// The badge colour of a kind category (`function`, `keyword`, ... or one
/// of the `*ish` colours); `None` for `ambiguous` and unknown ones.
pub fn kind_color(category: &str) -> Option<Rgba> {
    Some(match category {
        "keyword" | "pinkish" => Rgba::rgb(0xe0, 0x6c, 0xa6),
        "type" | "purplish" => Rgba::rgb(0xb4, 0x8e, 0xf0),
        "function" | "redish" => Rgba::rgb(0xec, 0x6a, 0x5e),
        "namespace" | "bluish" => Rgba::rgb(0x5c, 0x9c, 0xf5),
        "navigation" | "yellowish" => Rgba::rgb(0xe5, 0xc0, 0x5c),
        "markup" | "orangish" => Rgba::rgb(0xf0, 0x9a, 0x4a),
        "variable" | "cyanish" => Rgba::rgb(0x4f, 0xc1, 0xc9),
        "snippet" | "greenish" => Rgba::rgb(0x8c, 0xc2, 0x65),
        "dark" => Rgba::rgb(0x50, 0x50, 0x58),
        "light" => Rgba::rgb(0xd8, 0xd8, 0xdc),
        _ => return None,
    })
}

/// `html` as one line of plain text: tags dropped, the common entities
/// decoded, whitespace collapsed.
pub fn html_to_text(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut in_tag = false;
    for c in html.chars() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => {
                in_tag = false;
                out.push(' ');
            }
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    let out = out
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ")
        .replace("&amp;", "&");
    let words: Vec<&str> = out.split_whitespace().collect();
    // Tags inside words ("<b>x</b>:") leave a space before punctuation.
    let mut s = words.join(" ");
    for p in [" ,", " .", " :", " ;", " )"] {
        s = s.replace(p, &p[1..]);
    }
    s.replace("( ", "(")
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
    /// Some row has a kind (draws the badge column).
    has_kinds: bool,
    /// Some row has details (draws the footer).
    has_details: bool,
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
                kind: c
                    .item
                    .kind
                    .as_ref()
                    .filter(|k| !k.letter.is_empty())
                    .map(|k| (k.letter.clone(), kind_color(&k.category))),
                details: html_to_text(&c.item.details),
            })
            .collect();
        self.has_kinds = rows.iter().any(|r| r.kind.is_some());
        self.has_details = rows.iter().any(|r| !r.details.is_empty());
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

    /// Logical height of the rows plus the details footer.
    fn content_height(&self) -> f32 {
        let footer = if self.has_details { ROW_HEIGHT } else { 0.0 };
        self.visible_rows() as f32 * ROW_HEIGHT + footer
    }

    /// Logical width of the badge column.
    fn gutter(&self, size: f32) -> f32 {
        if self.has_kinds { size * 1.8 } else { 0.0 }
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
        let w = (chars as f32 * ui_font_size * 0.62 + self.gutter(ui_font_size) + CHROME + 16.0)
            .clamp(160.0, 460.0);
        (w, self.content_height() + CHROME)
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
        Size::new(0.0, self.content_height() * cx.scale)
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
        let gutter = self.gutter(ts.size_px);
        let end = (self.scroll + MAX_ROWS).min(self.rows.len());
        for (vis, i) in (self.scroll..end).enumerate() {
            let r = &self.rows[i];
            let rect = Rect::new(c.x, c.y + vis as f32 * rh, c.w, rh);
            if i == self.selected {
                cx.list.rect(rect, sel_bg);
            }
            let y = rect.y + (rh - line_h) / 2.0;
            if let Some((letter, color)) = &r.kind {
                hl_ui::widgets::quick_panel::paint_kind_badge(
                    cx.list,
                    rect.x + pad,
                    y,
                    line_h,
                    letter,
                    *color,
                    annot_fg,
                    &ts,
                );
            }
            let x0 = rect.x + pad + gutter;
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
                cx.list
                    .text(Point::new(x0 + x, y), slice(&r.trigger, a, b), style);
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
        if self.has_details {
            let details = self
                .rows
                .get(self.selected)
                .map_or("", |r| r.details.as_str());
            let fy = c.y + (end - self.scroll) as f32 * rh;
            cx.list.rect(
                Rect::new(c.x, fy, c.w, 1.0_f32.max(s)),
                annot_fg.with_alpha(40),
            );
            if !details.is_empty() {
                let size = ts.size_px * 0.85;
                cx.list.text(
                    Point::new(c.x + pad, fy + (rh - size * 1.25) / 2.0),
                    details.to_owned(),
                    TextStyle {
                        color: annot_fg,
                        size_px: size,
                        ..ts.clone()
                    },
                );
            }
        }
    }

    widget_any!();
}

#[cfg(test)]
mod tests {
    use super::*;
    use hl_snippets::{CompletionItem, Insert, Kind};

    fn item(trigger: &str, kind: Option<Kind>, details: &str) -> Completion {
        Completion {
            item: CompletionItem {
                trigger: trigger.into(),
                annotation: String::new(),
                kind,
                details: details.into(),
                insert: Insert::Text(trigger.into()),
                keep_prefix: false,
            },
            score: 0,
            indices: Vec::new(),
        }
    }

    #[test]
    fn html_details_become_plain_text() {
        assert_eq!(
            html_to_text("<b>fn</b> foo(<i>x</i>: i32) &amp;&lt;T&gt;"),
            "fn foo(x: i32) &<T>"
        );
        assert_eq!(html_to_text("  a\n  b "), "a b");
        assert_eq!(html_to_text(""), "");
    }

    #[test]
    fn kinds_and_details_size_the_popup() {
        let mut plain = CompletionList::default();
        plain.set(&[item("alphabetical_ordering", None, "")], 0);
        let (w0, h0) = plain.wanted_size(13.0);

        let mut rich = CompletionList::default();
        rich.set(
            &[
                item(
                    "alphabetical_ordering",
                    Some(Kind::named("function")),
                    "<b>doc</b>",
                ),
                item("beta", Some(Kind::named("ambiguous")), ""),
            ],
            0,
        );
        assert!(rich.has_kinds && rich.has_details);
        assert_eq!(
            rich.rows[0].kind,
            Some(("f".into(), kind_color("function")))
        );
        // An ambiguous kind has no letter: no badge.
        assert_eq!(rich.rows[1].kind, None);
        assert_eq!(rich.rows[0].details, "doc");
        let (w1, h1) = rich.wanted_size(13.0);
        assert!(w1 > w0, "badge column widens the popup");
        // Two rows plus the footer.
        assert_eq!(h1 - h0, 2.0 * ROW_HEIGHT);
    }

    #[test]
    fn every_named_kind_has_a_colour() {
        for c in &hl_snippets::KIND_CATEGORIES[1..] {
            assert!(kind_color(c).is_some(), "{c}");
        }
        assert_eq!(kind_color("ambiguous"), None);
    }
}
