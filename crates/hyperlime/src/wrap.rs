//! Soft word wrap: layout, scrolling and frame building in visual rows.
//!
//! With `word_wrap` on, the viewport is measured in *visual rows* of wrapped
//! buffer lines. Scrolling is anchored to a buffer line plus a pixel offset
//! inside it ([`Anchor`]) rather than an absolute pixel position, so a
//! million-line file never has to be wrapped as a whole: only the lines near
//! the viewport are measured (and the renderer caches each line's wrapping).
//! Horizontal scrolling is disabled.
//!
//! While wrapped, the app's `scroll.1` is a *pending delta* (mouse wheel input
//! accumulates there): [`layout`] folds it into the anchor and resets it to
//! zero.

use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;

use hl_buffer::Buffer;
use hl_render::{FontConfig, FrameLine, TextViewFrame, WrapRows};
use hl_style::{StyledSpan, ViewColors};
use hl_view::{DisplayLine, FoldIndex, View, WrapLayout};

use crate::frame::{
    Metrics, Preedit, apply_fold_buttons, display_spans, line_height, line_height_scale,
};
use crate::phantoms::PhantomExtras;

/// Minimum digits reserved in the gutter (matches the renderer's default).
const MIN_DIGITS: usize = 3;

/// The top of the viewport while wrapped: `y` pixels below the top of buffer
/// line `line`'s first row. After normalisation `0 <= y < height of line`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Anchor {
    /// Buffer line at (or containing) the top of the viewport.
    pub line: usize,
    /// Pixels from the top of that line to the top of the viewport.
    pub y: f32,
}

/// Fixed inputs of a wrapped layout.
#[derive(Clone, Copy)]
pub struct Params<'a> {
    /// View size in physical pixels.
    pub size_px: (u32, u32),
    /// Device pixel ratio.
    pub scale: f32,
    /// Font.
    pub font: &'a FontConfig,
    /// View colours.
    pub colors: &'a ViewColors,
    /// `wrap_width` setting (0 = window width).
    pub wrap_cols: usize,
    /// IME composition text, spliced in before wrapping (see [`Preedit`]).
    pub preedit: Option<&'a Preedit>,
    /// Reserve the gutter fold column and set the fold arrows.
    pub fold_buttons: bool,
    /// Show the gutter (line numbers); off for `gutter`/`line_numbers`
    /// false (chat inputs, panels).
    pub gutter: bool,
    /// The pointer is over the gutter (open-fold arrows show).
    pub fold_hover: bool,
    /// Extra vertical space reserved below visible lines (phantoms), per
    /// visible row, in physical pixels.
    pub extras: &'a PhantomExtras,
}

fn gutter_digits(line_count: usize) -> usize {
    line_count.to_string().len().max(MIN_DIGITS)
}

/// The width in pixels lines wrap at.
#[allow(clippy::too_many_arguments)]
pub fn wrap_width_px(
    metrics: &mut dyn Metrics,
    font: &FontConfig,
    size_px: (u32, u32),
    scale: f32,
    line_count: usize,
    wrap_cols: usize,
    fold_buttons: bool,
    gutter: bool,
) -> f32 {
    let probe = TextViewFrame {
        size_px,
        scale_factor: scale,
        colors: ViewColors::default(),
        font: font.clone(),
        scroll_px: (0.0, 0.0),
        gutter,
        gutter_min_digits: gutter_digits(line_count),
        lines: vec![FrameLine::plain(line_count.saturating_sub(1), "")],
        fold_buttons,
        fold_hover: false,
        minimap: None,
        scrollbar: None,
        hscrollbar: None,
    };
    metrics.wrap_width_px(&probe, wrap_cols)
}

/// A [`WrapLayout`] backed by the real text measurement.
pub struct RendererLayout<'a> {
    metrics: &'a mut dyn Metrics,
    font: &'a FontConfig,
    scale: f32,
    width_px: f32,
}

impl<'a> RendererLayout<'a> {
    /// A layout for a view of `size_px` showing `line_count` lines.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        metrics: &'a mut dyn Metrics,
        font: &'a FontConfig,
        size_px: (u32, u32),
        scale: f32,
        line_count: usize,
        wrap_cols: usize,
        fold_buttons: bool,
        gutter: bool,
    ) -> Self {
        let width_px = wrap_width_px(
            metrics,
            font,
            size_px,
            scale,
            line_count,
            wrap_cols,
            fold_buttons,
            gutter,
        );
        Self {
            metrics,
            font,
            scale,
            width_px,
        }
    }

    fn rows(&mut self, text: &str) -> Rc<WrapRows> {
        self.metrics
            .wrap_rows(self.font, self.scale, text, self.width_px)
    }
}

impl WrapLayout for RendererLayout<'_> {
    fn row_starts(&mut self, text: &str) -> Vec<usize> {
        self.rows(text).starts.clone()
    }

    fn x_of(&mut self, text: &str, col: usize) -> f32 {
        let rows = self.rows(text);
        let b = self.metrics.char_x_offsets(self.font, self.scale, text);
        let col = col.min(b.len() - 1);
        let row = rows.row_of(col);
        let indent = if row > 0 { rows.indent_px } else { 0.0 };
        b[col] - b[rows.starts[row]] + indent
    }

    fn col_at_x(&mut self, text: &str, row: usize, x: f32) -> usize {
        let rows = self.rows(text);
        let b = self.metrics.char_x_offsets(self.font, self.scale, text);
        let row = row.min(rows.len() - 1);
        let (s, e) = rows.range(row, b.len() - 1);
        let indent = if row > 0 { rows.indent_px } else { 0.0 };
        let mut best = s;
        for i in s..=e {
            let d = (b[i] - b[s] + indent - x).abs();
            if d < (b[best] - b[s] + indent - x).abs() {
                best = i;
            }
        }
        best
    }
}

struct Ctx<'a> {
    view: &'a View,
    idx: FoldIndex,
    buf: &'a Buffer,
    metrics: &'a mut dyn Metrics,
    p: Params<'a>,
    width: f32,
    lh: f32,
    /// With a preedit: the sorted, distinct caret columns of each line that
    /// has a caret.
    carets: HashMap<usize, Vec<usize>>,
}

impl Ctx<'_> {
    /// Caret columns of `line` (empty without a preedit).
    fn carets_of(&self, line: usize) -> &[usize] {
        self.carets.get(&line).map_or(&[], Vec::as_slice)
    }

    /// The displayed line starting at `line` (fold markers included).
    fn display(&self, line: usize) -> DisplayLine {
        self.view.display_line(line)
    }

    /// The text shown for the displayed line starting at `line`: the buffer
    /// text (folds collapsed) with the preedit spliced in.
    fn text(&self, line: usize) -> String {
        let text = if self.idx.is_empty() && self.view.inline_gaps().is_empty() {
            self.buf.substr(self.buf.line_region(line))
        } else {
            self.display(line).text(self.buf)
        };
        match self.p.preedit {
            Some(pe) if self.carets.contains_key(&line) => {
                pe.splice_text(&text, self.carets_of(line))
            }
            _ => text,
        }
    }

    fn rows(&mut self, line: usize) -> Rc<WrapRows> {
        let text = self.text(line);
        self.metrics
            .wrap_rows(self.p.font, self.p.scale, &text, self.width)
    }

    /// The height of the displayed line starting at `line`: its wrapped
    /// rows plus any phantom space reserved below it.
    fn height(&mut self, line: usize) -> f32 {
        let rows = self.rows(line).len();
        let sc = self.p.extras.scale_of(self.idx.visible_index(line));
        rows as f32 * self.lh * sc + self.p.extras.extra_of(self.idx.visible_index(line))
    }

    /// Move the anchor by `dy` pixels (positive scrolls down), staying in the
    /// document.
    fn shift(&mut self, a: &mut Anchor, dy: f32) {
        let n = self.buf.line_count();
        a.y += dy;
        while a.y < 0.0 {
            if a.line == 0 {
                a.y = 0.0;
                break;
            }
            a.line = self.idx.display_start(a.line - 1);
            a.y += self.height(a.line);
        }
        loop {
            let h = self.height(a.line);
            if a.y < h {
                break;
            }
            let next = self.idx.display_end(a.line) + 1;
            if next >= n {
                a.y = (h - self.lh).max(0.0);
                break;
            }
            a.y -= h;
            a.line = next;
        }
    }

    /// Keep at least half a window of content below the anchor (the last row
    /// may scroll up to the middle of the window, like the unwrapped view).
    fn clamp_bottom(&mut self, a: &mut Anchor) {
        let want = self.p.size_px.1 as f32 / 2.0;
        let n = self.buf.line_count();
        let mut rem = self.height(a.line) - a.y;
        let mut l = self.idx.display_end(a.line) + 1;
        while rem < want && l < n {
            rem += self.height(l);
            l = self.idx.display_end(l) + 1;
        }
        if rem < want {
            self.shift(a, rem - want);
        }
    }

    /// Scroll minimally so the row holding the caret is fully visible.
    fn reveal(&mut self, a: &mut Anchor, caret: usize) {
        let h = self.p.size_px.1 as f32;
        let cl = self.idx.display_start(self.buf.line_of(caret));
        let mut col = self.display(cl).col_of(caret);
        if let Some(pe) = self.p.preedit {
            col = pe.caret_pos(self.carets_of(cl), col);
        }
        let row = self.rows(cl).row_of(col);
        let top_in_line = row as f32 * self.lh;
        if cl < a.line || (cl == a.line && top_in_line < a.y) {
            *a = Anchor {
                line: cl,
                y: top_in_line,
            };
            return;
        }
        let mut dist = -a.y;
        let mut l = a.line;
        while l < cl && dist <= h {
            dist += self.height(l);
            l = self.idx.display_end(l) + 1;
        }
        if l < cl || dist + top_in_line + self.lh > h {
            let mut na = Anchor {
                line: cl,
                y: top_in_line + self.lh - h,
            };
            self.shift(&mut na, 0.0);
            *a = na;
        }
    }
}

/// Lay out the wrapped view: fold the pending scroll into `anchor`, optionally
/// reveal the caret, and build the frame. `scroll` is the app's scroll state
/// (see the module docs); it is reset to `(0, 0)`.
pub fn layout(
    view: &View,
    spans: &mut dyn FnMut(Range<usize>) -> Vec<Vec<StyledSpan>>,
    anchor: &mut Option<Anchor>,
    p: Params<'_>,
    scroll: &mut (f32, f32),
    follow_caret: bool,
    metrics: &mut dyn Metrics,
) -> TextViewFrame {
    let buf = view.buffer();
    let n = buf.line_count();
    let lh = line_height(p.font, p.scale);
    let width = wrap_width_px(
        metrics,
        p.font,
        p.size_px,
        p.scale,
        n,
        p.wrap_cols,
        p.fold_buttons,
        p.gutter,
    );
    let idx = view.fold_index();
    let mut ctx = Ctx {
        view,
        idx,
        buf,
        metrics,
        p,
        width,
        lh,
        carets: HashMap::new(),
    };
    if p.preedit.is_some() {
        for r in view.selection().iter() {
            let l = ctx.idx.display_start(buf.line_of(r.b));
            let col = ctx.display(l).col_of(r.b);
            ctx.carets.entry(l).or_default().push(col);
        }
        for v in ctx.carets.values_mut() {
            v.sort_unstable();
            v.dedup();
        }
    }

    let (mut a, delta) = match anchor.take() {
        Some(a) => (a, scroll.1),
        None => (
            Anchor {
                line: ctx.idx.line_at_visible(
                    ((scroll.1.max(0.0) / lh) as usize).min(ctx.idx.visible_count(n) - 1),
                ),
                y: 0.0,
            },
            0.0,
        ),
    };
    *scroll = (0.0, 0.0);
    ctx.shift(&mut a, delta);
    ctx.clamp_bottom(&mut a);
    if follow_caret {
        let caret = view.selection().last().map_or(0, |r| r.b);
        ctx.reveal(&mut a, caret);
    }
    *anchor = Some(a);

    build(view, &mut ctx, a, spans)
}

/// One displayed line's share of a wrapped frame.
struct Emitted {
    dl: DisplayLine,
    /// Buffer range the displayed line covers.
    start: usize,
    end: usize,
    /// Displayed caret columns of the line (only with a preedit).
    carets: Vec<usize>,
    rows: Rc<WrapRows>,
    /// Index in the frame's `lines` of the first emitted row...
    first_idx: usize,
    /// ...which is row number `first_row` of the displayed line.
    first_row: usize,
    count: usize,
}

fn build(
    view: &View,
    ctx: &mut Ctx<'_>,
    a: Anchor,
    spans: &mut dyn FnMut(Range<usize>) -> Vec<Vec<StyledSpan>>,
) -> TextViewFrame {
    let buf = ctx.buf;
    let n = buf.line_count();
    let lh = ctx.lh;
    // The anchor may lie below the first line's last row, in the space a
    // phantom reserves there (a Markdown preview is one block as tall as the
    // document): then that row is the first, scrolled up by more than its
    // height.
    let first_rows = ctx.rows(a.line).len();
    let top_row = ((a.y / lh).floor() as usize).min(first_rows.saturating_sub(1));
    let off = (a.y - top_row as f32 * lh).max(0.0);
    let h = ctx.p.size_px.1 as f32;
    let wanted = ((h + off) / lh).ceil() as usize + 1; // an upper bound of rows
    let hi = ctx
        .idx
        .line_at_visible(ctx.idx.visible_index(a.line) + wanted)
        .min(n);
    let line_spans = spans(a.line..hi);

    let mut lines: Vec<FrameLine> = Vec::with_capacity(wanted);
    let mut emitted: Vec<Emitted> = Vec::new();
    // Emit rows until the viewport (plus the scroll offset inside the first
    // row) is covered, counting the phantom space reserved below lines.
    let need = h + off;
    let mut px = 0.0f32;
    let mut l = a.line;
    while l < n && px < need {
        let dl = ctx.display(l);
        let (start, end) = (buf.line_region(l).a, buf.line_region(dl.end_line).b);
        let text = ctx.text(l);
        let rows = ctx.rows(l);
        let chars: Vec<char> = text.chars().collect();
        let carets = ctx.carets_of(l).to_vec();
        let mut line_sp = display_spans(buf, &dl, &line_spans, a.line, ctx.p.colors.foreground);
        let mut thick = Vec::new();
        if let Some(pe) = ctx.p.preedit.filter(|_| !carets.is_empty()) {
            line_sp = pe.splice_spans(&line_sp, &carets, ctx.p.colors.foreground);
            thick = pe.thick_ranges(&carets);
        }
        let hs = line_height_scale(&mut line_sp, view.settings().dynamic_font_sizing);
        let markers: Vec<usize> = dl.markers().iter().map(|&(c, _)| c).collect();
        let r0 = if l == a.line { top_row } else { 0 };
        let first_idx = lines.len();
        let mut count = 0;
        for row in r0..rows.len() {
            if px >= need {
                break;
            }
            let (s, e) = rows.range(row, chars.len());
            let mut fl = FrameLine::plain(l, chars[s..e].iter().collect::<String>());
            fl.row_start = s;
            fl.first_row = row == 0;
            fl.last_row = row + 1 == rows.len();
            fl.indent_px = if row == 0 { 0.0 } else { rows.indent_px };
            fl.thick_underlines = thick.clone();
            fl.fold_markers = markers
                .iter()
                .copied()
                .filter(|&c| c >= s && c < e)
                .collect();
            fl.spans = line_sp
                .iter()
                .filter(|sp| sp.end > s && sp.start < e)
                .copied()
                .collect();
            fl.height_scale = hs;
            lines.push(fl);
            px += lh * hs;
            count += 1;
        }
        if count > 0 && r0 + count == rows.len() {
            // The line's last row is emitted: reserve the phantom space
            // below the line on that row.
            let e = ctx.p.extras.extra_of(ctx.idx.visible_index(l));
            if e > 0.0 {
                if let Some(fl) = lines.last_mut() {
                    fl.extra_height_px = e;
                }
                px += e;
            }
        }
        let next = dl.end_line + 1;
        emitted.push(Emitted {
            dl,
            start,
            end,
            carets,
            rows,
            first_idx,
            first_row: r0,
            count,
        });
        l = next;
    }

    for r in view.selection().iter() {
        if !r.is_empty() {
            for em in &emitted {
                if !(r.begin() <= em.end && r.end() > em.start) {
                    continue;
                }
                let mut s = em.dl.col_of(r.begin().max(em.start));
                let mut e = em.dl.col_of(r.end().min(em.end));
                if let Some(pe) = ctx.p.preedit.filter(|_| !em.carets.is_empty()) {
                    let m = pe.splice_selections(&[(s, e)], &em.carets)[0];
                    (s, e) = m;
                }
                let eol = r.end() > em.end && em.dl.end_line + 1 < n;
                for fl in &mut lines[em.first_idx..em.first_idx + em.count] {
                    let (rs, re) = (fl.row_start, fl.row_start + fl.row_len());
                    if e > s && s < re && e > rs {
                        fl.selections.push((s, e));
                    }
                    if eol {
                        fl.selection_eol = true;
                    }
                }
            }
        }
        let c = r.b;
        let cl = ctx.idx.display_start(buf.line_of(c));
        if let Some(em) = emitted.iter().find(|em| em.dl.line == cl) {
            let mut col = em.dl.col_of(c);
            for fl in &mut lines[em.first_idx..em.first_idx + em.count] {
                fl.highlighted = true;
            }
            let mut draw = true;
            if let Some(pe) = ctx.p.preedit {
                // The caret goes where the IME's cursor is; with a selected
                // clause (or no cursor) it is hidden but the row still counts.
                let pos = pe.caret_pos(&em.carets, col);
                draw = pe.caret_cols(&em.carets).contains(&pos);
                col = pos;
            }
            let row = em.rows.row_of(col);
            if draw && row >= em.first_row && row < em.first_row + em.count {
                lines[em.first_idx + row - em.first_row].carets.push(col);
            }
        }
    }

    let mut frame = TextViewFrame {
        size_px: ctx.p.size_px,
        scale_factor: ctx.p.scale,
        colors: *ctx.p.colors,
        font: ctx.p.font.clone(),
        scroll_px: (0.0, off),
        gutter: ctx.p.gutter,
        gutter_min_digits: gutter_digits(n),
        lines,
        fold_buttons: false,
        fold_hover: false,
        minimap: None,
        scrollbar: None,
        hscrollbar: None,
    };
    if ctx.p.fold_buttons {
        apply_fold_buttons(view, &mut frame, ctx.p.fold_hover);
    }
    frame
}

#[cfg(test)]
mod tests {
    use super::*;
    use hl_render::wrap::break_rows;
    use hl_view::testing::view;

    /// Metrics with 8px cells and an 8-cell... configurable wrap width.
    struct Mono {
        cols: usize,
    }

    impl Metrics for Mono {
        fn x_for_col(&mut self, _f: &TextViewFrame, l: &FrameLine, col: usize) -> f32 {
            40.0 + l.indent_px
                + (col.clamp(l.row_start, l.row_start + l.row_len()) - l.row_start) as f32 * 8.0
        }
        fn gutter_width_px(&mut self, _f: &TextViewFrame) -> f32 {
            40.0
        }
        fn wrap_rows(&mut self, _: &FontConfig, _: f32, text: &str, _: f32) -> Rc<WrapRows> {
            let chars: Vec<char> = text.chars().collect();
            let x: Vec<f32> = (0..=chars.len()).map(|i| i as f32 * 8.0).collect();
            let starts = if chars.is_empty() {
                vec![0]
            } else {
                break_rows(&chars, &x, self.cols as f32 * 8.0, 0.0)
            };
            Rc::new(WrapRows {
                starts,
                indent_px: 0.0,
            })
        }
        fn wrap_width_px(&mut self, _: &TextViewFrame, _: usize) -> f32 {
            self.cols as f32 * 8.0
        }
        fn char_x_offsets(&mut self, _: &FontConfig, _: f32, text: &str) -> Vec<f32> {
            (0..=text.chars().count()).map(|i| i as f32 * 8.0).collect()
        }
    }

    const TEXT: &str = "aaaa bbbb cccc dddd";

    struct Setup {
        font: FontConfig,
        colors: ViewColors,
        anchor: Option<Anchor>,
        scroll: (f32, f32),
        preedit: Option<Preedit>,
        fold_buttons: bool,
        extras: PhantomExtras,
    }

    impl Setup {
        fn new() -> Self {
            Self {
                font: FontConfig::default(),
                colors: ViewColors::default(),
                anchor: None,
                scroll: (0.0, 0.0),
                preedit: None,
                fold_buttons: false,
                extras: PhantomExtras::default(),
            }
        }

        fn lay(&mut self, v: &View, h: u32, follow: bool) -> TextViewFrame {
            let p = Params {
                size_px: (400, h),
                scale: 1.0,
                font: &self.font,
                colors: &self.colors,
                wrap_cols: 0,
                preedit: self.preedit.as_ref(),
                fold_buttons: self.fold_buttons,
                gutter: true,
                fold_hover: false,
                extras: &self.extras,
            };
            layout(
                v,
                &mut |_| Vec::new(),
                &mut self.anchor,
                p,
                &mut self.scroll,
                follow,
                &mut Mono { cols: 10 },
            )
        }

        fn lh(&self) -> f32 {
            line_height(&self.font, 1.0)
        }
    }

    fn wrapped_view(s: &str) -> View {
        let mut v = view(s);
        v.settings_mut().word_wrap = true;
        v
    }

    fn texts(f: &TextViewFrame) -> Vec<(usize, String)> {
        f.lines.iter().map(|l| (l.number, l.text.clone())).collect()
    }

    #[test]
    fn rows_become_frame_lines() {
        let v = wrapped_view(&format!("{TEXT}\nshort\n\n{TEXT}"));
        let f = Setup::new().lay(&v, 600, false);
        assert_eq!(
            texts(&f),
            vec![
                (0, "aaaa bbbb ".into()),
                (0, "cccc dddd".into()),
                (1, "short".into()),
                (2, "".into()),
                (3, "aaaa bbbb ".into()),
                (3, "cccc dddd".into()),
            ]
        );
        let firsts: Vec<bool> = f.lines.iter().map(|l| l.first_row).collect();
        assert_eq!(firsts, vec![true, false, true, true, true, false]);
        let lasts: Vec<bool> = f.lines.iter().map(|l| l.last_row).collect();
        assert_eq!(lasts, vec![false, true, true, true, false, true]);
        assert_eq!(f.lines[1].row_start, 10);
        assert!(f.gutter);
        assert_eq!(f.gutter_min_digits, 3);
        assert_eq!(f.scroll_px, (0.0, 0.0));
    }

    #[test]
    fn selection_spanning_rows_and_lines() {
        let v = wrapped_view("aaaa b[bbb cccc dddd\nxy\nzz|]z");
        let f = Setup::new().lay(&v, 600, false);
        // Line 0: selected from col 6 to the end; both rows get the range
        // (the renderer clips), the end-of-line tail is flagged.
        assert_eq!(f.lines[0].selections, vec![(6, 19)]);
        assert_eq!(f.lines[1].selections, vec![(6, 19)]);
        assert!(f.lines[0].selection_eol && f.lines[1].selection_eol);
        assert_eq!(f.lines[2].selections, vec![(0, 2)]);
        assert!(f.lines[2].selection_eol);
        assert_eq!(f.lines[3].selections, vec![(0, 2)]);
        assert!(!f.lines[3].selection_eol);
        // The caret (selection end) is on line 2 only.
        assert_eq!(f.lines[3].carets, vec![2]);
        assert!(f.lines.iter().take(3).all(|l| l.carets.is_empty()));
    }

    #[test]
    fn selection_confined_to_one_row_is_not_given_to_the_other() {
        let v = wrapped_view("a[aa]a bbbb cccc dddd");
        let f = Setup::new().lay(&v, 600, false);
        assert_eq!(f.lines[0].selections, vec![(1, 3)]);
        assert!(f.lines[1].selections.is_empty());
    }

    #[test]
    fn preedit_is_spliced_before_wrapping() {
        let pe = Preedit::from_ime("XXXXXX", Some((6, 6))).unwrap();
        let mut s = Setup::new();
        s.preedit = Some(pe);
        // "aaaa bbbb cccc" with the caret after "aaaa " and six chars spliced
        // in: "aaaa XXXXXXbbbb cccc" wraps at 10 cells differently from the
        // buffer text.
        let v = wrapped_view("aaaa |bbbb cccc");
        let f = s.lay(&v, 600, false);
        let rows: Vec<&str> = f.lines.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(rows.concat(), "aaaa XXXXXXbbbb cccc");
        assert!(rows.len() >= 2);
        // The caret sits after the preedit: spliced column 11.
        let (idx, l) = f
            .lines
            .iter()
            .enumerate()
            .find(|(_, l)| !l.carets.is_empty())
            .unwrap();
        assert_eq!(l.carets, vec![11]);
        assert!(
            l.row_start <= 11 && 11 <= l.row_start + l.row_len(),
            "row {idx}"
        );
        // The preedit chars are underlined on every row they touch.
        assert!(
            f.lines
                .iter()
                .any(|l| l.spans.iter().any(|sp| sp.style.font_style.underline))
        );
        // Selected clause: thick underline, no caret.
        s.preedit = Preedit::from_ime("XXXXXX", Some((2, 4)));
        let f = s.lay(&v, 600, false);
        assert!(f.lines.iter().all(|l| l.carets.is_empty()));
        assert!(f.lines.iter().all(|l| l.thick_underlines == vec![(7, 9)]));
    }

    #[test]
    fn inline_gaps_are_wrapped_with_the_text() {
        let mut v = wrapped_view("aaaa bbbb| cccc");
        v.set_inline_gaps(vec![hl_view::Gap { at: 5, cells: 3 }]);
        let f = Setup::new().lay(&v, 600, false);
        let g = hl_view::GAP_CHAR;
        let rows: Vec<&str> = f.lines.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(rows.concat(), format!("aaaa {g}{g}{g}bbbb cccc"));
        assert!(rows.len() >= 2, "{rows:?}");
        // The caret after "bbbb" (buffer 9) is drawn at displayed column 12.
        let l = f.lines.iter().find(|l| !l.carets.is_empty()).unwrap();
        assert_eq!(l.carets, vec![12]);
    }

    #[test]
    fn caret_on_continuation_row_and_boundary() {
        let v = wrapped_view("aaaa bbbb cccc d|ddd");
        let f = Setup::new().lay(&v, 600, false);
        assert!(f.lines[0].carets.is_empty());
        assert_eq!(f.lines[1].carets, vec![16]);
        // Both rows of the line with the caret get the line highlight.
        assert!(f.lines[0].highlighted && f.lines[1].highlighted);
        // A caret exactly on the boundary is drawn on the second row.
        let v = wrapped_view("aaaa bbbb |cccc dddd");
        let f = Setup::new().lay(&v, 600, false);
        assert!(f.lines[0].carets.is_empty());
        assert_eq!(f.lines[1].carets, vec![10]);
        // At the end of the last row.
        let v = wrapped_view("aaaa bbbb cccc dddd|");
        let f = Setup::new().lay(&v, 600, false);
        assert_eq!(f.lines[1].carets, vec![19]);
        // caret_row agrees.
        assert_eq!(crate::frame::caret_row(&f, 0, 19), Some(1));
        assert_eq!(crate::frame::caret_row(&f, 0, 3), Some(0));
        assert_eq!(crate::frame::caret_row(&f, 0, 10), Some(1));
    }

    #[test]
    fn only_visible_rows_are_built_and_partial_first_row() {
        let text: String = (0..200).map(|_| format!("{TEXT}\n")).collect();
        let v = wrapped_view(&text);
        let mut s = Setup::new();
        let lh = s.lh();
        s.scroll.1 = 0.0;
        let _ = s.lay(&v, 100, false);
        // Scroll 5 rows (2 per line: 2 lines + 1 row) and a bit.
        s.scroll.1 = 5.0 * lh + 3.0;
        let f = s.lay(&v, 100, false);
        assert_eq!(s.anchor.unwrap().line, 2);
        assert!((f.scroll_px.1 - 3.0).abs() < 0.01);
        // First row shown is line 2's second row.
        assert_eq!(f.lines[0].number, 2);
        assert_eq!(f.lines[0].row_start, 10);
        assert!(f.lines.len() < 12);
        // Pending scroll was folded in.
        assert_eq!(s.scroll, (0.0, 0.0));
        // Scrolling back up past the top clamps.
        s.scroll.1 = -1000.0 * lh;
        let f = s.lay(&v, 100, false);
        assert_eq!(f.lines[0].number, 0);
        assert_eq!(f.scroll_px.1, 0.0);
    }

    #[test]
    fn scroll_clamps_at_the_bottom() {
        let v = wrapped_view(&format!("{TEXT}\n{TEXT}\n{TEXT}"));
        let mut s = Setup::new();
        let _ = s.lay(&v, 200, false);
        s.scroll.1 = 1.0e6;
        let f = s.lay(&v, 200, false);
        // Half a window of content remains: the last rows are visible.
        let last = f.lines.last().unwrap();
        assert_eq!((last.number, last.last_row), (2, true));
        let rows_shown = f.lines.len() as f32 * s.lh();
        assert!(rows_shown <= 200.0 / 2.0 + 2.0 * s.lh());
    }

    #[test]
    fn reveal_caret_on_wrapped_rows() {
        // 30 lines of two rows each; caret on the second row of line 20.
        let mut text = String::new();
        for i in 0..30 {
            if i == 20 {
                text.push_str("aaaa bbbb cc|cc dddd\n");
            } else {
                text.push_str(&format!("{TEXT}\n"));
            }
        }
        let v = wrapped_view(&text);
        let mut s = Setup::new();
        let lh = s.lh();
        let h = (10.0 * lh) as u32;
        let f = s.lay(&v, h, true);
        // The caret row is the last fully visible row.
        let idx = f
            .lines
            .iter()
            .position(|l| !l.carets.is_empty())
            .expect("caret row in frame");
        assert_eq!(f.lines[idx].number, 20);
        assert!(!f.lines[idx].first_row);
        let bottom = (idx + 1) as f32 * lh - f.scroll_px.1;
        assert!(
            bottom <= h as f32 + 0.01 && bottom > h as f32 - lh,
            "{bottom}"
        );
        // Moving the caret up out of view scrolls back minimally.
        let v2 = wrapped_view(&text.replace('|', "").replacen("aaaa bbbb", "aa|aa bbbb", 1));
        let f = s.lay(&v2, h, true);
        assert_eq!(f.lines[0].number, 0);
        assert!(f.lines[0].carets == vec![2]);
        assert_eq!(f.scroll_px.1, 0.0);
    }

    #[test]
    fn tall_wrapped_line_caret_reveal() {
        // One 60-row line: a caret deep inside must still be revealed.
        let text = "x ".repeat(300);
        let mut v = wrapped_view(&text);
        v.run_command("move_to", &serde_json::json!({"to": "eof"}));
        let mut s = Setup::new();
        let f = s.lay(&v, 100, true);
        assert!(f.lines.iter().any(|l| !l.carets.is_empty()));
    }

    #[test]
    fn phantom_extras_shift_wrapped_rows() {
        // A phantom below line 0 reserves 25px under its last wrapped row.
        let v = wrapped_view("aaaa bbbb cccc dddd\nsecond line here\nthird\n");
        let mut st = Setup::new();
        st.extras = PhantomExtras::new(vec![(0, 25.0)]);
        let f = st.lay(&v, 200, false);
        let lh = st.lh();
        let rows0 = f.lines.iter().filter(|l| l.number == 0).count();
        assert!(rows0 > 1, "line 0 wraps");
        let last0 = f.lines.iter().rfind(|l| l.number == 0).unwrap();
        assert_eq!(last0.extra_height_px, 25.0);
        assert_eq!(
            f.lines
                .iter()
                .find(|l| l.number == 0)
                .unwrap()
                .extra_height_px,
            0.0
        );
        // Line 1's first row sits below line 0's rows plus the phantom space.
        let tops = f.row_tops();
        let first1 = f.lines.iter().position(|l| l.number == 1).unwrap();
        assert!((tops[first1] - (rows0 as f32 * lh + 25.0)).abs() < 0.01);
        // Scrolling past line 0 and its phantom lands on line 1 (in a tall
        // document, where the bottom clamp does not pull back to the top).
        let text: String = std::iter::once("aaaa bbbb cccc dddd".to_string())
            .chain((0..50).map(|i| format!("line {i}")))
            .collect::<Vec<_>>()
            .join("\n");
        let v2 = wrapped_view(&text);
        let mut st2 = Setup::new();
        st2.extras = PhantomExtras::new(vec![(0, 25.0)]);
        let _ = st2.lay(&v2, 200, false);
        st2.scroll.1 = rows0 as f32 * lh + 25.0; // exactly line 0's height incl. the phantom
        let f2 = st2.lay(&v2, 200, false);
        assert_eq!(
            f2.lines[0].number, 1,
            "scrolled past line 0 and its phantom"
        );
    }

    #[test]
    fn pending_scroll_folds_into_the_anchor() {
        let text: String = (0..50).map(|_| format!("{TEXT}\n")).collect();
        let v = wrapped_view(&text);
        let mut s = Setup::new();
        let _ = s.lay(&v, 200, false);
        s.scroll.1 = 5.0 * s.lh();
        let _ = s.lay(&v, 200, false);
        assert_eq!(s.anchor.map(|a| a.line), Some(2));
    }

    #[test]
    fn folded_lines_are_skipped_when_wrapped() {
        let mut v = wrapped_view("fn a() {\n    aaaa bbbb cccc dddd\n    x\n}\nlast");
        v.run_command("fold", &serde_json::Value::Null);
        assert_eq!(v.folds().folded_regions().len(), 1);
        let mut st = Setup::new();
        st.fold_buttons = true;
        let f = st.lay(&v, 600, false);
        let nums: Vec<usize> = f.lines.iter().map(|l| l.number).collect();
        assert_eq!(nums, vec![0, 3, 4]);
        assert_eq!(f.lines[0].text, "fn a() {\u{2026}");
        assert_eq!(f.lines[0].fold_markers, vec![8]);
        assert!(f.fold_buttons);
        assert_eq!(f.lines[0].fold_button, hl_render::FoldButton::Folded);
        assert_eq!(f.lines[1].fold_button, hl_render::FoldButton::None);
    }

    #[test]
    fn wrapped_scroll_counts_visible_lines() {
        let mut v = wrapped_view("a\n  b\n  c\n  d\ne\nf");
        v.run_command("fold", &serde_json::Value::Null);
        let mut st = Setup::new();
        let lh = st.lh();
        let f = st.lay(&v, (lh * 2.0) as u32, false);
        assert_eq!(f.lines[0].number, 0);
        // Scroll down one displayed line: lands on line 4, not line 1.
        st.scroll = (0.0, lh);
        let f = st.lay(&v, (lh * 2.0) as u32, false);
        assert_eq!(f.lines[0].number, 4);
    }
}
