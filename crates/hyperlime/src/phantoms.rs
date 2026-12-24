//! Plugin phantoms and region annotations (`view.add_phantom`,
//! `sublime.PhantomSet`, `view.add_regions(..., annotations=...)`).
//!
//! Phantoms are blocks of minihtml anchored to a region, rendered by
//! `hl-minihtml` (like plugin popups, see [`crate::html_popup`]) and drawn by
//! the window as [`HtmlBox`] widgets over the text view. `LAYOUT_BELOW` and
//! `LAYOUT_BLOCK` phantoms reserve vertical space below their line
//! ([`PhantomExtras`], carried by the frame as
//! [`hl_render::FrameLine::extra_height_px`], so wrap, scrolling and the
//! caret-to-y mapping all account for them). `LAYOUT_INLINE` phantoms take
//! horizontal space instead: the view shows blank gap columns at the
//! region's start ([`hl_view::Gap`], spliced into the displayed line like a
//! fold marker, so carets, selections, wrapping and clicks shift past it)
//! and the box is drawn over the gap, centred on its row (content taller
//! than the line makes the row taller, like BELOW space). A caret
//! at the phantom's position is drawn before it, since text typed there
//! goes before the phantom. Region annotations are drawn right-aligned
//! at the end of their region's last line, with a left border in
//! `annotation_color`.
//!
//! Link clicks in a phantom or annotation fire the `on_navigate(href)`
//! callback token, like popups.

use hl_render::TextViewFrame;
use hl_style::Rgba;
use hl_ui::paint::DrawCmd;
use hl_ui::{
    Event, Handled, MeasureCx, PaintCx, Point, Rect, Size, TextMeasure, Widget, widget_any,
};
use serde_json::json;

/// `sublime.LAYOUT_INLINE`: in the line, at the region's start.
pub const LAYOUT_INLINE: u32 = 0;
/// `sublime.LAYOUT_BELOW`: below the line, at the region's start column.
#[cfg_attr(not(test), allow(dead_code))]
pub const LAYOUT_BELOW: u32 = 1;
/// `sublime.LAYOUT_BLOCK`: below the line, at the left edge of the text.
pub const LAYOUT_BLOCK: u32 = 2;

/// Padding around a phantom/annotation box, in physical pixels. Counted in
/// the reserved extra height.
pub const BOX_PAD: f32 = 4.0;

/// Horizontal padding between the gutter and the text, in physical pixels
/// (the renderer's `TEXT_PAD`).
pub const TEXT_PAD: f32 = 4.0;

/// Extra vertical space phantoms reserve below their line, per visible row
/// (display-line index), in physical pixels. Sorted by row; several phantoms
/// on one line stack, so their heights are summed.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PhantomExtras {
    /// `(visible row, extra px below that row)`, sorted by row.
    rows: Vec<(usize, f32)>,
    /// `(visible row, font scale of that row)`, sorted by row; rows not
    /// listed have scale 1.0. Driven by scope `font_size` rules, not by
    /// phantoms; carried here so the scroll math sees the real row heights.
    scales: Vec<(usize, f32)>,
    /// `scale_prefix[i]` = sum of `scales[j].1 - 1.0` for `j <= i`, so the
    /// extra height contributed by scales above a row is one lookup.
    scale_prefix: Vec<f32>,
}

impl PhantomExtras {
    /// Builds from `(row, extra)` pairs (sorted, duplicates summed).
    pub fn new(mut rows: Vec<(usize, f32)>) -> PhantomExtras {
        rows.retain(|(_, e)| *e > 0.0);
        rows.sort_by_key(|&(r, _)| r);
        let mut merged: Vec<(usize, f32)> = Vec::with_capacity(rows.len());
        for (r, e) in rows {
            if let Some(last) = merged.last_mut()
                && last.0 == r
            {
                last.1 += e;
            } else {
                merged.push((r, e));
            }
        }
        PhantomExtras {
            rows: merged,
            scales: Vec::new(),
            scale_prefix: Vec::new(),
        }
    }

    /// Sets the per-visible-row font scales (`(row, scale)`, need not be
    /// sorted; rows with scale 1.0 are dropped).
    pub fn set_scales(&mut self, mut scales: Vec<(usize, f32)>) {
        scales.retain(|&(_, s)| (s - 1.0).abs() > f32::EPSILON);
        scales.sort_by_key(|&(r, _)| r);
        scales.dedup_by_key(|&mut (r, _)| r);
        let mut prefix = Vec::with_capacity(scales.len());
        let mut acc = 0.0;
        for &(_, s) in &scales {
            acc += s - 1.0;
            prefix.push(acc);
        }
        self.scales = scales;
        self.scale_prefix = prefix;
    }

    /// The scale-driven extra height (`lh * Σ(scale-1)`) of all rows above
    /// `v`.
    fn scale_extra_above(&self, v: usize, lh: f32) -> f32 {
        let i = self.scales.partition_point(|&(r, _)| r < v);
        if i == 0 {
            0.0
        } else {
            lh * self.scale_prefix[i - 1]
        }
    }

    /// The font scale of visible row `v` (1.0 when not listed).
    pub fn scale_of(&self, v: usize) -> f32 {
        self.scales
            .binary_search_by_key(&v, |&(r, _)| r)
            .map_or(1.0, |i| self.scales[i].1)
    }

    /// True when no row has extra height.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// The extra height below visible row `v`.
    pub fn extra_of(&self, v: usize) -> f32 {
        self.rows
            .binary_search_by_key(&v, |&(r, _)| r)
            .map_or(0.0, |i| self.rows[i].1)
    }

    /// The sum of the extras of all rows above `v`.
    pub fn above(&self, v: usize) -> f32 {
        self.rows
            .partition_point(|&(r, _)| r < v)
            .checked_sub(1)
            .map_or(0.0, |i| {
                self.rows[..=i].iter().map(|&(_, e)| e).sum::<f32>()
            })
    }

    /// The total height of `nvis` rows (line heights at their font scales
    /// plus reserved extra space).
    pub fn total(&self, lh: f32, nvis: usize) -> f32 {
        nvis as f32 * lh
            + self.scale_extra_above(nvis, lh)
            + self.rows.iter().map(|&(_, e)| e).sum::<f32>()
    }

    /// Content y (physical px, scroll not applied) of the top of row `v`.
    pub fn top_of(&self, v: usize, lh: f32) -> f32 {
        v as f32 * lh + self.scale_extra_above(v, lh) + self.above(v)
    }

    /// The height of row `v` including its font scale and reserved extra
    /// space.
    pub fn height_of(&self, v: usize, lh: f32) -> f32 {
        lh * self.scale_of(v) + self.extra_of(v)
    }

    /// The visible row whose `[top, top + height)` contains `y` (content
    /// coordinates), clamped to `[0, nvis)`.
    pub fn row_at_y(&self, y: f32, lh: f32, nvis: usize) -> usize {
        let mut v = (y / lh).floor().max(0.0) as usize;
        while v > 0 && self.top_of(v, lh) > y {
            v -= 1;
        }
        while v + 1 < nvis && self.top_of(v + 1, lh) <= y {
            v += 1;
        }
        v.min(nvis.saturating_sub(1))
    }
}

/// One phantom's placement input: where its anchor sits and how big the
/// rendered content is.
#[derive(Clone, Debug)]
pub struct PhantomPlace {
    /// The phantom id.
    pub id: u64,
    /// The buffer line (display start) the region begins on.
    pub line: usize,
    /// The column of the region's begin in that line.
    pub col: usize,
    /// The `sublime.LAYOUT_*` value.
    pub layout: u32,
    /// The rendered size of the content (physical px, without padding).
    pub size: Size,
}

/// The view-local rect (physical px, scroll applied) of each phantom.
/// `frame` is the built frame (its rows carry the reserved extras);
/// `x_of(line, col)` maps an anchor (displayed column) to a view-local x
/// (gutter included, scroll applied); `text_left` is the view-local x of
/// the text area's left edge. BELOW / BLOCK boxes are clamped to the
/// frame's width and stack below their line in `places` order; INLINE boxes
/// sit on the row of their gap, vertically centred on it.
pub fn phantom_rects(
    frame: &TextViewFrame,
    places: &[PhantomPlace],
    x_of: &mut dyn FnMut(usize, usize) -> f32,
    text_left: f32,
) -> Vec<(u64, Rect)> {
    let lh = hl_render::TextViewRenderer::line_height_px(&frame.font, frame.scale_factor);
    let tops = frame.row_tops();
    let w = frame.size_px.0 as f32;
    // Last frame row of each buffer line.
    let last_row_of = |line: usize| -> Option<usize> {
        frame
            .lines
            .iter()
            .enumerate()
            .rev()
            .find(|(_, l)| l.number == line)
            .map(|(i, _)| i)
    };
    let mut out = Vec::with_capacity(places.len());
    let mut stacked: std::collections::HashMap<usize, f32> = std::collections::HashMap::new();
    // How far the tallest INLINE box of each line reaches below the line:
    // BELOW / BLOCK boxes stack after it.
    for p in places
        .iter()
        .filter(|p| p.layout == LAYOUT_INLINE && p.size.h > lh + 0.5)
    {
        let over = (p.size.h + 2.0 * BOX_PAD - lh).max(0.0);
        let e = stacked.entry(p.line).or_insert(0.0);
        *e = e.max(over);
    }
    for p in places {
        if p.layout == LAYOUT_INLINE {
            let Some(row) = crate::frame::caret_row(frame, p.line, p.col)
                .filter(|&r| frame.lines[r].number == p.line)
            else {
                continue;
            };
            // Centred on the row, so content one line high lines up with
            // the text (the padding may stick out above and below); taller
            // content starts at the row's top and uses the extra height the
            // row reserved for it.
            let x = x_of(p.line, p.col);
            let (bw, bh) = (p.size.w + 2.0 * BOX_PAD, p.size.h + 2.0 * BOX_PAD);
            let y = if p.size.h > lh + 0.5 {
                tops[row] - frame.scroll_px.1
            } else {
                tops[row] - frame.scroll_px.1 + (lh - bh) / 2.0
            };
            out.push((p.id, Rect::new(x, y, bw, bh)));
            continue;
        }
        let Some(row) = last_row_of(p.line) else {
            continue;
        };
        let bw = (p.size.w + 2.0 * BOX_PAD).min(w.max(1.0));
        let bh = p.size.h + 2.0 * BOX_PAD;
        let x = match p.layout {
            LAYOUT_BLOCK => text_left,
            _ => x_of(p.line, p.col),
        };
        let x = x.clamp(text_left, (w - bw).max(text_left));
        let stack = stacked.entry(p.line).or_insert(0.0);
        let y = tops[row] + lh - frame.scroll_px.1 + *stack;
        *stack += bh;
        out.push((p.id, Rect::new(x, y, bw, bh)));
    }
    out
}

/// What a phantom/annotation box is anchored to (for the navigate action).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum BoxAnchor {
    /// A phantom, by id.
    Phantom(u64),
    /// A region annotation: the `add_regions` key and the region index.
    Annotation(String, usize),
}

/// An [`HtmlBox`] widget: a rendered minihtml box drawn over the text view
/// (a phantom below its line, or a region annotation at the right edge),
/// clipped to the view's rectangle. Link clicks emit `html_box_navigate`.
#[derive(Debug)]
pub struct HtmlBox {
    layout: Option<std::rc::Rc<hl_minihtml::Layout>>,
    /// Left border colour (region annotations' `annotation_color`).
    pub border: Option<Rgba>,
    /// Fill behind the content (annotations lie over the text).
    pub background: Option<Rgba>,
    /// The view's rectangle in the same (window) coordinates as the node's
    /// rect; painting and hit-testing are clipped to it.
    pub clip: Rect,
    /// What this box is (phantom id / annotation), echoed in the action.
    pub anchor: BoxAnchor,
}

impl HtmlBox {
    /// A box with `anchor` and no border, clipped to `clip`.
    pub fn new(anchor: BoxAnchor, clip: Rect) -> HtmlBox {
        HtmlBox {
            layout: None,
            border: None,
            background: None,
            clip,
            anchor,
        }
    }

    /// Replaces the rendered content.
    pub fn set_layout(&mut self, layout: hl_minihtml::Layout) {
        self.layout = Some(std::rc::Rc::new(layout));
    }

    /// The rendered content, if any.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn layout(&self) -> Option<&hl_minihtml::Layout> {
        self.layout.as_deref()
    }

    /// The size the box wants, in physical pixels (content + padding).
    pub fn wanted_size(&self) -> Size {
        match &self.layout {
            Some(l) => Size::new(l.size.w + 2.0 * BOX_PAD, l.size.h + 2.0 * BOX_PAD),
            None => Size::new(2.0 * BOX_PAD, 2.0 * BOX_PAD),
        }
    }
}

/// Intersection of two rects (empty when they do not overlap).
fn intersect(a: Rect, b: Rect) -> Rect {
    let x = a.x.max(b.x);
    let y = a.y.max(b.y);
    Rect::new(
        x,
        y,
        (a.right().min(b.right()) - x).max(0.0),
        (a.bottom().min(b.bottom()) - y).max(0.0),
    )
}

impl Widget for HtmlBox {
    fn measure(&mut self, cx: &mut MeasureCx<'_>, _max: Size) -> Size {
        let s = self.wanted_size();
        Size::new(s.w / cx.scale, s.h / cx.scale)
    }

    fn paint(&self, cx: &mut PaintCx<'_>) {
        let r = cx.rect;
        if r.w <= 0.0 || r.h <= 0.0 {
            return;
        }
        if let Some(c) = self.background {
            cx.list.push(DrawCmd::Rect {
                rect: intersect(r, self.clip),
                color: c,
                radius: 0.0,
            });
        }
        if let Some(c) = self.border {
            let b = (2.0 * cx.scale).round().max(1.0);
            cx.list.push(DrawCmd::Rect {
                rect: Rect::new(r.x, r.y, b.min(r.w), r.h),
                color: c,
                radius: 0.0,
            });
        }
        let Some(l) = &self.layout else { return };
        let clip = intersect(r, self.clip);
        if clip.w <= 0.0 || clip.h <= 0.0 {
            return;
        }
        let ox = r.x + BOX_PAD;
        let oy = r.y + BOX_PAD;
        cx.list.push(DrawCmd::PushClip(clip));
        for cmd in &l.cmds {
            cx.list.push(cmd.translated(ox, oy));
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
                let local = Point::new(pos.x - cx.rect.x - BOX_PAD, pos.y - cx.rect.y - BOX_PAD);
                let hit = self
                    .layout
                    .as_ref()
                    .and_then(|l| l.link_at(local).map(str::to_owned));
                if let Some(href) = hit {
                    let args = match &self.anchor {
                        BoxAnchor::Phantom(id) => {
                            json!({"kind": "phantom", "id": id, "href": href})
                        }
                        BoxAnchor::Annotation(key, index) => {
                            json!({"kind": "annotation", "key": key, "index": index, "href": href})
                        }
                    };
                    cx.emit("html_box_navigate", args);
                }
                Handled::Yes
            }
            // A press stays on the box; the wheel goes on to the view under
            // it, so a phantom as tall as the view (a Markdown preview is
            // one) still scrolls.
            Event::PointerDown { .. } => Handled::Yes,
            _ => Handled::No,
        }
    }

    widget_any!();
}

/// Renders minihtml `content` into a [`hl_minihtml::Layout`] at physical
/// scale (same as [`crate::html_popup::render_popup`]).
pub fn render_html(
    content: &str,
    max_width_px: f32,
    font_size_px: f32,
    scale: f32,
    variables: std::collections::HashMap<String, String>,
    m: &mut dyn TextMeasure,
) -> hl_minihtml::Layout {
    let opts = hl_minihtml::RenderOpts {
        max_width: max_width_px,
        font_size: font_size_px,
        scale,
        variables,
    };
    hl_minihtml::render(content, &opts, m)
}

#[cfg(test)]
mod tests {
    use super::*;
    use hl_render::{FontConfig, FrameLine};
    use hl_style::ViewColors;
    use hl_ui::MonoMeasure;

    fn frame(lines: &[&str], extras: &[(usize, f32)]) -> TextViewFrame {
        let fls: Vec<FrameLine> = lines
            .iter()
            .enumerate()
            .map(|(i, t)| {
                let mut fl = FrameLine::plain(i, *t);
                fl.extra_height_px = extras
                    .iter()
                    .find(|&&(r, _)| r == i)
                    .map_or(0.0, |&(_, e)| e);
                fl
            })
            .collect();
        TextViewFrame {
            size_px: (800, 600),
            scale_factor: 1.0,
            colors: ViewColors::default(),
            font: FontConfig::default(),
            scroll_px: (0.0, 0.0),
            gutter: true,
            gutter_min_digits: 0,
            lines: fls,
            fold_buttons: false,
            fold_hover: false,
            minimap: None,
            scrollbar: None,
            hscrollbar: None,
        }
    }

    #[test]
    fn extras_math() {
        let ex = PhantomExtras::new(vec![(2, 30.0), (0, 10.0), (2, 5.0)]);
        assert_eq!(ex.extra_of(0), 10.0);
        assert_eq!(ex.extra_of(2), 35.0);
        assert_eq!(ex.extra_of(1), 0.0);
        assert_eq!(ex.above(0), 0.0);
        assert_eq!(ex.above(2), 10.0);
        assert_eq!(ex.above(3), 45.0);
        let lh = 10.0;
        assert_eq!(ex.total(lh, 10), 145.0);
        assert_eq!(ex.top_of(0, lh), 0.0);
        assert_eq!(ex.top_of(1, lh), 20.0); // pushed down by row 0's extra
        assert_eq!(ex.top_of(2, lh), 30.0); // 2*10 + above(2)=10
        assert_eq!(ex.top_of(3, lh), 75.0); // 3*10 + 45
        assert_eq!(ex.height_of(2, lh), 45.0);
        // row_at_y inverts top_of, including inside the extra space.
        assert_eq!(ex.row_at_y(0.0, lh, 10), 0);
        assert_eq!(ex.row_at_y(9.9, lh, 10), 0);
        assert_eq!(ex.row_at_y(10.0, lh, 10), 0); // inside row 0's extra
        assert_eq!(ex.row_at_y(19.9, lh, 10), 0);
        assert_eq!(ex.row_at_y(20.0, lh, 10), 1);
        assert_eq!(ex.row_at_y(29.9, lh, 10), 1);
        assert_eq!(ex.row_at_y(30.0, lh, 10), 2);
        assert_eq!(ex.row_at_y(74.9, lh, 10), 2); // inside row 2's extra
        assert_eq!(ex.row_at_y(75.0, lh, 10), 3);
        assert!(PhantomExtras::default().is_empty());
        assert_eq!(PhantomExtras::new(vec![]).top_of(5, lh), 50.0);
    }

    #[test]
    fn extras_math_with_font_scales() {
        let lh = 10.0;
        let mut ex = PhantomExtras::new(vec![(2, 30.0)]);
        ex.set_scales(vec![(1, 2.0), (3, 1.5), (4, 1.0)]); // row 4 dropped
        assert_eq!(ex.scale_of(0), 1.0);
        assert_eq!(ex.scale_of(1), 2.0);
        assert_eq!(ex.scale_of(3), 1.5);
        // Row heights: row 1 is double, row 3 is 1.5x.
        assert_eq!(ex.height_of(1, lh), 20.0);
        assert_eq!(ex.height_of(2, lh), 40.0); // 10 + 30 extra
        assert_eq!(ex.height_of(3, lh), 15.0);
        // Tops accumulate the scaled heights.
        assert_eq!(ex.top_of(0, lh), 0.0);
        assert_eq!(ex.top_of(1, lh), 10.0);
        assert_eq!(ex.top_of(2, lh), 30.0);
        assert_eq!(ex.top_of(3, lh), 70.0);
        assert_eq!(ex.top_of(4, lh), 85.0);
        assert_eq!(ex.total(lh, 5), 10.0 + 20.0 + 40.0 + 15.0 + 10.0);
        assert_eq!(ex.row_at_y(30.0, lh, 10), 2);
        assert_eq!(ex.row_at_y(69.9, lh, 10), 2);
        assert_eq!(ex.row_at_y(70.0, lh, 10), 3);
        assert_eq!(ex.row_at_y(84.9, lh, 10), 3);
    }

    /// Renders minihtml with the deterministic measurer and returns the
    /// layout plus its padded box height.
    fn render(content: &str, max_w: f32) -> (hl_minihtml::Layout, f32) {
        let mut m = MonoMeasure;
        let l = render_html(content, max_w, 12.0, 1.0, Default::default(), &mut m);
        let h = l.size.h + 2.0 * BOX_PAD;
        (l, h)
    }

    #[test]
    fn phantom_positions_below_block_and_stacking() {
        // Three lines; a phantom reserves 20px below line 0 and another 20px
        // below line 2.
        let f = frame(&["aa", "bb", "cc", "dd"], &[(0, 20.0), (2, 20.0)]);
        let lh = hl_render::TextViewRenderer::line_height_px(&f.font, f.scale_factor);
        let tops = f.row_tops();
        assert_eq!(tops[0], 0.0);
        assert_eq!(tops[1], lh + 20.0);
        assert_eq!(tops[2], 2.0 * lh + 20.0);
        assert_eq!(tops[3], 3.0 * lh + 40.0);

        let (_, h0) = render("<p>one</p>", 800.0);
        let (_, h2) = render("<p>two<br>lines</p>", 800.0);
        let places = vec![
            PhantomPlace {
                id: 1,
                line: 0,
                col: 1,
                layout: LAYOUT_BELOW,
                size: Size::new(50.0, h0 - 2.0 * BOX_PAD),
            },
            PhantomPlace {
                id: 2,
                line: 0,
                col: 0,
                layout: LAYOUT_BLOCK,
                size: Size::new(30.0, h0 - 2.0 * BOX_PAD),
            },
            PhantomPlace {
                id: 3,
                line: 2,
                col: 2,
                layout: LAYOUT_INLINE,
                size: Size::new(40.0, h2 - 2.0 * BOX_PAD),
            },
        ];
        // x_of: 40px gutter + 8px per column.
        let x_of = |_line: usize, col: usize| 40.0 + col as f32 * 8.0;
        let mut x_of = x_of;
        let rects = phantom_rects(&f, &places, &mut x_of, 40.0);
        let get = |id: u64| rects.iter().find(|(i, _)| *i == id).unwrap().1;
        // BELOW at the region's column, just under its line.
        let r1 = get(1);
        assert_eq!((r1.x, r1.y), (48.0, lh));
        assert!((r1.h - h0).abs() < 0.01);
        // BLOCK at the left edge, stacked under the first phantom.
        let r2 = get(2);
        assert_eq!((r2.x, r2.y), (40.0, lh + h0));
        // INLINE on line 2's row at its gap column, not stacked with the
        // others; two lines of content are taller than the row, so the box
        // starts at the row's top (the row reserves the rest).
        let r3 = get(3);
        assert_eq!(r3.x, 56.0);
        assert!((r3.y - tops[2]).abs() < 0.01, "{r3:?}");
        assert!((r3.h - h2).abs() < 0.01);
        // Scrolling moves the boxes up.
        let mut f2 = frame(&["aa", "bb", "cc", "dd"], &[(0, 20.0), (2, 20.0)]);
        f2.scroll_px.1 = lh;
        let rects2 = phantom_rects(&f2, &places, &mut x_of, 40.0);
        let s1 = rects2.iter().find(|(i, _)| *i == 1).unwrap().1;
        assert_eq!(s1.y, 0.0);
    }

    #[test]
    fn phantom_link_hit_testing_through_the_widget() {
        let mut m = MonoMeasure;
        let l = render_html(
            "<p>go <a href=\"subl:x\">link</a></p>",
            400.0,
            12.0,
            1.0,
            Default::default(),
            &mut m,
        );
        // The link rect is hit, far outside is not.
        let (lr, href) = l.links[0].clone();
        assert_eq!(href, "subl:x");
        assert_eq!(
            l.link_at(Point::new(lr.x + 1.0, lr.y + 1.0)),
            Some("subl:x")
        );
        assert_eq!(l.link_at(Point::new(9999.0, 9999.0)), None);

        // Painted through the widget, the cmds are translated into the
        // node rect and clipped to the view.
        use hl_ui::widgets::Container;
        use hl_ui::{LayoutEnv, LayoutStyle, PlainStyle, Position, Ui};
        let mut w = HtmlBox::new(BoxAnchor::Phantom(7), Rect::new(0.0, 0.0, 500.0, 500.0));
        w.set_layout(l.clone());
        let want = w.wanted_size();
        let mut ui = Ui::new("window", Container);
        let node = ui
            .add(
                ui.root(),
                "box",
                LayoutStyle {
                    position: Position::Absolute(Rect::new(100.0, 50.0, want.w, want.h)),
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
                    assert!(origin.x >= 100.0 + BOX_PAD && origin.y >= 50.0 + BOX_PAD);
                    Some(text.as_str())
                }
                _ => None,
            })
            .collect();
        assert!(
            texts.contains(&"go") && texts.contains(&"link"),
            "{texts:?}"
        );
        // The link is clickable through the widget's own layout.
        let l2 = ui.widget::<HtmlBox>(node).unwrap().layout().unwrap();
        assert!(l2.link_at(Point::new(lr.x + 1.0, lr.y + 1.0)).is_some());
    }
}
