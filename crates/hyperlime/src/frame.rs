//! Pure frame building: turns view state plus scroll and measurements into a
//! [`TextViewFrame`]. Nothing here touches the GPU or the window.

use std::ops::Range;
use std::rc::Rc;

use hl_render::{
    Decoration, FoldButton, FontConfig, FrameLine, GutterIcon, RegionDraw, TextViewFrame,
    TextViewRenderer, WrapRows,
};
use hl_style::{FontStyle, Rgba, Style, StyledSpan, ViewColors};
use hl_view::{DisplayLine, Piece, View};

use crate::phantoms::PhantomExtras;

/// Everything besides the document needed to build a frame.
#[derive(Clone, Debug)]
pub struct Viewport<'a> {
    /// View size in physical pixels.
    pub size_px: (u32, u32),
    /// Device pixel ratio.
    pub scale_factor: f32,
    /// Font selection.
    pub font: &'a FontConfig,
    /// View colours.
    pub colors: &'a ViewColors,
    /// `(horizontal, vertical)` scroll in physical pixels; vertical is the
    /// absolute offset from the top of the document.
    pub scroll_px: (f32, f32),
    /// Show line numbers.
    pub gutter: bool,
    /// IME composition text to draw at every caret.
    pub preedit: Option<&'a Preedit>,
    /// Reserve the gutter fold column and set the fold arrows.
    pub fold_buttons: bool,
    /// The pointer is over the gutter (open-fold arrows show).
    pub fold_hover: bool,
    /// Extra vertical space reserved below visible rows (phantoms), in
    /// physical pixels, per display-line index.
    pub extras: crate::phantoms::PhantomExtras,
}

/// IME composition ("preedit", "marked") text, drawn inline at every caret
/// without touching the buffer.
///
/// # Mapping
///
/// All columns are char offsets from the start of the buffer line. For a line
/// whose carets sit at the sorted, distinct columns `c0 < c1 < ...`, the
/// preedit (`p` chars) is spliced in at each of them, so an original column
/// `x` becomes `x + p * (number of carets before x)`, with these rules at a
/// caret exactly:
///
/// * a range *start* at a caret moves after the preedit (counts carets `<= x`);
/// * a range *end* at a caret stays before it (counts carets `< x`);
/// * a style span that strictly contains a caret is split around the preedit,
///   so token colours never leak into it.
///
/// The preedit chars get the view foreground plus an underline; the IME's
/// selected sub-range additionally gets a thick underline. The drawn caret
/// sits at `start + cursor` of each preedit when the IME gives an empty
/// cursor range, and is hidden otherwise (no range, or a selected clause).
/// Splicing happens before word wrapping, so wrapped rows are computed from
/// the text actually shown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Preedit {
    /// The composing text (no line breaks).
    pub text: String,
    /// The IME's cursor or selected range in chars of `text`, if any.
    pub cursor: Option<(usize, usize)>,
}

impl Preedit {
    /// Build from winit's `Ime::Preedit` payload, whose cursor range is in
    /// *bytes*. Empty text means "no preedit".
    pub fn from_ime(text: &str, cursor_bytes: Option<(usize, usize)>) -> Option<Self> {
        let text: String = text.chars().filter(|c| !matches!(c, '\n' | '\r')).collect();
        if text.is_empty() {
            return None;
        }
        let to_chars = |b: usize| {
            let mut b = b.min(text.len());
            while !text.is_char_boundary(b) {
                b -= 1;
            }
            text[..b].chars().count()
        };
        let cursor = cursor_bytes.map(|(a, b)| {
            let (a, b) = (to_chars(a), to_chars(b));
            (a.min(b), a.max(b))
        });
        Some(Self { text, cursor })
    }

    /// Number of chars.
    pub fn char_len(&self) -> usize {
        self.text.chars().count()
    }

    fn sorted(carets: &[usize]) -> Vec<usize> {
        let mut c = carets.to_vec();
        c.sort_unstable();
        c.dedup();
        c
    }

    fn map_start(&self, carets: &[usize], x: usize) -> usize {
        x + self.char_len() * carets.partition_point(|&c| c <= x)
    }

    fn map_end(&self, carets: &[usize], x: usize) -> usize {
        x + self.char_len() * carets.partition_point(|&c| c < x)
    }

    /// `text` with the preedit inserted at each of `carets`.
    pub fn splice_text(&self, text: &str, carets: &[usize]) -> String {
        let carets = Self::sorted(carets);
        let mut out = String::with_capacity(text.len() + self.text.len() * carets.len());
        let mut next = carets.iter().peekable();
        for (n, ch) in text.chars().enumerate() {
            while next.next_if(|&&c| c == n).is_some() {
                out.push_str(&self.text);
            }
            out.push(ch);
        }
        for _ in next {
            out.push_str(&self.text);
        }
        out
    }

    /// Where the caret is drawn (or, for scrolling and the IME window, would
    /// be) for the original caret column `col`, in spliced columns.
    pub fn caret_pos(&self, carets: &[usize], col: usize) -> usize {
        let carets = Self::sorted(carets);
        let before = carets.partition_point(|&c| c < col);
        col + self.char_len() * before + self.cursor.map_or(self.char_len(), |(_, b)| b)
    }

    /// Spliced columns of the carets to draw.
    pub fn caret_cols(&self, carets: &[usize]) -> Vec<usize> {
        match self.cursor {
            Some((a, b)) if a == b => {
                let carets = Self::sorted(carets);
                carets
                    .iter()
                    .enumerate()
                    .map(|(k, &c)| c + self.char_len() * k + a)
                    .collect()
            }
            _ => Vec::new(),
        }
    }

    /// Spliced ranges of the preedit text itself.
    pub fn ranges(&self, carets: &[usize]) -> Vec<(usize, usize)> {
        let carets = Self::sorted(carets);
        let p = self.char_len();
        carets
            .iter()
            .enumerate()
            .map(|(k, &c)| (c + p * k, c + p * k + p))
            .collect()
    }

    /// Spliced ranges of the IME's selected clause (thick underline).
    pub fn thick_ranges(&self, carets: &[usize]) -> Vec<(usize, usize)> {
        match self.cursor {
            Some((a, b)) if a < b => self
                .ranges(carets)
                .iter()
                .map(|&(s, _)| (s + a, s + b))
                .collect(),
            _ => Vec::new(),
        }
    }

    /// Spans of the spliced line: the originals shifted (and split around the
    /// preedit), plus an underlined `fg` span over each preedit.
    pub fn splice_spans(
        &self,
        spans: &[StyledSpan],
        carets: &[usize],
        fg: Rgba,
    ) -> Vec<StyledSpan> {
        let carets = Self::sorted(carets);
        let mut out = Vec::with_capacity(spans.len() + carets.len());
        for sp in spans {
            let mut s = sp.start;
            for &c in carets.iter().filter(|&&c| c > sp.start && c < sp.end) {
                out.push(StyledSpan {
                    start: self.map_start(&carets, s),
                    end: self.map_end(&carets, c),
                    style: sp.style,
                });
                s = c;
            }
            if sp.end > s {
                out.push(StyledSpan {
                    start: self.map_start(&carets, s),
                    end: self.map_end(&carets, sp.end),
                    style: sp.style,
                });
            }
        }
        let style = Style {
            foreground: fg,
            background: None,
            font_style: FontStyle {
                underline: true,
                ..FontStyle::default()
            },
            ..Style::default()
        };
        out.extend(
            self.ranges(&carets)
                .into_iter()
                .map(|(start, end)| StyledSpan { start, end, style }),
        );
        out.sort_by_key(|s| s.start);
        out
    }

    /// Selection ranges of the spliced line.
    pub fn splice_selections(
        &self,
        sels: &[(usize, usize)],
        carets: &[usize],
    ) -> Vec<(usize, usize)> {
        let carets = Self::sorted(carets);
        sels.iter()
            .map(|&(s, e)| (self.map_start(&carets, s), self.map_end(&carets, e)))
            .collect()
    }

    /// Transform one unwrapped [`FrameLine`] in place; its `carets` are the
    /// insertion points. Does nothing without carets.
    pub fn apply(&self, fl: &mut FrameLine, fg: Rgba) {
        if fl.carets.is_empty() {
            return;
        }
        let carets = Self::sorted(&fl.carets);
        fl.text = self.splice_text(&fl.text, &carets);
        fl.spans = self.splice_spans(&fl.spans, &carets, fg);
        fl.selections = self.splice_selections(&fl.selections, &carets);
        fl.thick_underlines = self.thick_ranges(&carets);
        fl.carets = self.caret_cols(&carets);
    }
}

/// Text measurement, implemented by the real renderer (and by fakes in tests).
pub trait Metrics {
    /// Physical x of the boundary before `col` in `line` (includes scroll).
    fn x_for_col(&mut self, frame: &TextViewFrame, line: &FrameLine, col: usize) -> f32;
    /// Gutter width in physical pixels.
    fn gutter_width_px(&mut self, frame: &TextViewFrame) -> f32;
    /// Visual rows of one buffer line wrapped to `width_px` (unstyled).
    fn wrap_rows(
        &mut self,
        font: &FontConfig,
        scale: f32,
        text: &str,
        width_px: f32,
    ) -> Rc<WrapRows>;
    /// Width available to wrapped text, or `wrap_cols` cells if narrower.
    fn wrap_width_px(&mut self, frame: &TextViewFrame, wrap_cols: usize) -> f32;
    /// X offsets of every char boundary of an unwrapped `text`.
    fn char_x_offsets(&mut self, font: &FontConfig, scale: f32, text: &str) -> Vec<f32>;
    /// `(index into frame.lines, column)` under a view-local point; `None`
    /// below the last line. Fakes without text shaping return `None`.
    fn hit_test(&mut self, _frame: &TextViewFrame, _x: f32, _y: f32) -> Option<(usize, usize)> {
        None
    }
}

impl Metrics for TextViewRenderer {
    fn x_for_col(&mut self, frame: &TextViewFrame, line: &FrameLine, col: usize) -> f32 {
        TextViewRenderer::x_for_col(self, frame, line, col)
    }
    fn gutter_width_px(&mut self, frame: &TextViewFrame) -> f32 {
        TextViewRenderer::gutter_width_px(self, frame)
    }
    fn wrap_rows(
        &mut self,
        font: &FontConfig,
        scale: f32,
        text: &str,
        width_px: f32,
    ) -> Rc<WrapRows> {
        TextViewRenderer::wrap_rows(self, font, scale, text, &[], width_px)
    }
    fn wrap_width_px(&mut self, frame: &TextViewFrame, wrap_cols: usize) -> f32 {
        TextViewRenderer::wrap_width_px(self, frame, wrap_cols)
    }
    fn char_x_offsets(&mut self, font: &FontConfig, scale: f32, text: &str) -> Vec<f32> {
        TextViewRenderer::char_x_offsets(self, font, scale, text)
    }
    fn hit_test(&mut self, frame: &TextViewFrame, x: f32, y: f32) -> Option<(usize, usize)> {
        TextViewRenderer::hit_test(self, frame, x, y)
    }
}

/// Index into `frame.lines` of the row a caret at (`line_no`, `col`) is drawn
/// on: of the rows of that buffer line, the last one starting at or before
/// `col` (a caret on a wrap boundary sits on the row that starts there).
pub fn caret_row(frame: &TextViewFrame, line_no: usize, col: usize) -> Option<usize> {
    let mut found = None;
    for (i, l) in frame.lines.iter().enumerate() {
        if l.number == line_no && l.row_start <= col {
            found = Some(i);
        }
    }
    found.or_else(|| frame.lines.iter().position(|l| l.number == line_no))
}

/// Line height in physical pixels.
pub fn line_height(font: &FontConfig, scale: f32) -> f32 {
    TextViewRenderer::line_height_px(font, scale)
}

/// The font scale of a line from its spans (the max `font_scale`), honouring
/// the `dynamic_font_sizing` setting: when off, every span's scale is
/// stripped to 1.0 and the line stays at the view's font size.
pub fn line_height_scale(spans: &mut [StyledSpan], enabled: bool) -> f32 {
    if !enabled {
        for s in spans.iter_mut() {
            s.style.font_scale = 1.0;
        }
        return 1.0;
    }
    spans
        .iter()
        .map(|s| s.style.font_scale)
        .fold(1.0f32, f32::max)
        .max(1.0)
}

/// Largest vertical scroll: the last line may scroll up to the window middle.
/// `ex` adds the phantom space reserved below lines (per visible row).
pub fn max_scroll_y(line_count: usize, lh: f32, height_px: f32, ex: &PhantomExtras) -> f32 {
    (ex.top_of(line_count.saturating_sub(1), lh) - height_px / 2.0).max(0.0)
}

/// Clamp a vertical scroll offset to the document.
pub fn clamp_scroll_y(
    y: f32,
    line_count: usize,
    lh: f32,
    height_px: f32,
    ex: &PhantomExtras,
) -> f32 {
    y.clamp(0.0, max_scroll_y(line_count, lh, height_px, ex))
}

/// The vertical scroll that makes `line` (including any phantom space
/// reserved below it) fully visible, changing `current` as little as
/// possible.
pub fn scroll_y_to_reveal(
    line: usize,
    current: f32,
    lh: f32,
    height_px: f32,
    ex: &PhantomExtras,
) -> f32 {
    let top = ex.top_of(line, lh);
    // Space reserved below the line counts only while it fits the view: a
    // phantom taller than the view (a Markdown preview is one block) would
    // otherwise pull the scroll to its end on every frame.
    let full = ex.height_of(line, lh);
    let bottom = top
        + if full > height_px {
            lh * ex.scale_of(line)
        } else {
            full
        };
    if top < current {
        top
    } else if bottom > current + height_px {
        (bottom - height_px).max(0.0)
    } else {
        current
    }
}

/// Horizontal margins (logical px) kept around the caret when scrolling.
const LEFT_MARGIN: f32 = 8.0;
const RIGHT_MARGIN: f32 = 24.0;

/// The horizontal scroll that makes the caret at (`line_no`, `col`) visible,
/// or `None` when it already is (or the line is not in the frame).
pub fn horizontal_scroll_for_caret(
    frame: &TextViewFrame,
    line_no: usize,
    col: usize,
    metrics: &mut dyn Metrics,
) -> Option<f32> {
    let line = &frame.lines[caret_row(frame, line_no, col)?];
    let x = metrics.x_for_col(frame, line, col);
    let gutter = metrics.gutter_width_px(frame);
    let left = gutter + LEFT_MARGIN * frame.scale_factor;
    let right = frame.size_px.0 as f32 - RIGHT_MARGIN * frame.scale_factor;
    let sx = frame.scroll_px.0;
    let new = if x < left {
        (sx + x - left).max(0.0)
    } else if x > right {
        sx + x - right
    } else {
        return None;
    };
    (new != sx).then_some(new)
}

/// Clamp horizontal scroll so the widest visible line can just reach the
/// right edge.
pub fn clamp_scroll_x(frame: &TextViewFrame, sx: f32, metrics: &mut dyn Metrics) -> f32 {
    sx.clamp(0.0, max_scroll_x(frame, metrics))
}

/// The largest horizontal scroll: the widest visible line just reaches the
/// right edge.
pub fn max_scroll_x(frame: &TextViewFrame, metrics: &mut dyn Metrics) -> f32 {
    let mut widest = 0.0f32;
    for l in &frame.lines {
        let end = metrics.x_for_col(frame, l, usize::MAX) + frame.scroll_px.0;
        widest = widest.max(end);
    }
    (widest - (frame.size_px.0 as f32 - RIGHT_MARGIN * frame.scale_factor)).max(0.0)
}

/// Lines searched above and below the visible ones for match outlines, so
/// scrolling by a few lines never shows an unfinished frame.
pub const OUTLINE_MARGIN_LINES: usize = 20;

/// The matches of `pattern` in the visible lines of `frame` (plus
/// [`OUTLINE_MARGIN_LINES`] either side), as buffer regions.
pub fn visible_matches(
    buf: &hl_buffer::Buffer,
    frame: &TextViewFrame,
    pattern: &str,
    opts: &hl_search::FindOptions,
) -> Vec<hl_text::Region> {
    let (Some(lo), Some(hi)) = (
        frame.lines.iter().map(|l| l.number).min(),
        frame.lines.iter().map(|l| l.number).max(),
    ) else {
        return Vec::new();
    };
    if pattern.is_empty() {
        return Vec::new();
    }
    let last = buf.line_count().saturating_sub(1);
    let a = buf.line_region(lo.saturating_sub(OUTLINE_MARGIN_LINES)).a;
    let b = buf.line_region((hi + OUTLINE_MARGIN_LINES).min(last)).b;
    hl_search::find::find_all(buf, pattern, opts, Some(&[hl_text::Region::new(a, b)]))
}

/// Sets `FrameLine::outlines` from the buffer-wide `matches`: each match is
/// clipped to every buffer line it touches (empty matches are skipped).
pub fn apply_outlines(
    frame: &mut TextViewFrame,
    buf: &hl_buffer::Buffer,
    matches: &[hl_text::Region],
) {
    for fl in &mut frame.lines {
        fl.outlines.clear();
        let lr = buf.line_region(fl.number);
        let first = matches.partition_point(|m| m.end() <= lr.a);
        for m in &matches[first..] {
            if m.begin() > lr.b {
                break;
            }
            let (s, e) = (m.begin().max(lr.a), m.end().min(lr.b));
            if e > s {
                let range = (s - lr.a, e - lr.a);
                if !fl.outlines.contains(&range) {
                    fl.outlines.push(range);
                }
            }
        }
    }
}

/// The `view.add_regions` flags, with the numeric values of
/// `plugin_host/sublime.py`.
pub mod region_flags {
    /// Draw empty regions as a small box.
    pub const DRAW_EMPTY: u32 = 1;
    /// Do not draw the regions on the minimap.
    pub const HIDE_ON_MINIMAP: u32 = 2;
    /// Draw empty regions as a filled block (with `DRAW_EMPTY`).
    pub const DRAW_EMPTY_AS_OVERWRITE: u32 = 4;
    /// Keep the regions across undo (accepted; regions live on the
    /// document, so they persist anyway).
    #[cfg_attr(not(test), allow(dead_code))]
    pub const PERSISTENT: u32 = 8;
    /// Do not fill the regions.
    pub const DRAW_NO_FILL: u32 = 16;
    /// Do not outline the regions.
    pub const DRAW_NO_OUTLINE: u32 = 32;
    /// Draw a solid underline instead of fill/outline.
    pub const DRAW_SOLID_UNDERLINE: u32 = 64;
    /// Draw a stippled underline.
    pub const DRAW_STIPPLED_UNDERLINE: u32 = 128;
    /// Draw a squiggly underline.
    pub const DRAW_SQUIGGLY_UNDERLINE: u32 = 256;
    /// Do not draw the regions at all (they stay in `get_regions`).
    pub const HIDDEN: u32 = 512;
    /// Do not record the regions in undo (accepted; plugin regions are not
    /// part of the undo history).
    #[cfg_attr(not(test), allow(dead_code))]
    pub const NO_UNDO: u32 = 1024;
}

use region_flags as rf;

/// How a region set with `flags` is drawn, or `None` when nothing is drawn
/// (`HIDDEN`, or both `DRAW_NO_FILL` and `DRAW_NO_OUTLINE`).
pub fn region_draw(flags: u32) -> Option<RegionDraw> {
    if flags & rf::HIDDEN != 0 {
        return None;
    }
    if flags & rf::DRAW_SOLID_UNDERLINE != 0 {
        return Some(RegionDraw::SolidUnderline);
    }
    if flags & rf::DRAW_STIPPLED_UNDERLINE != 0 {
        return Some(RegionDraw::StippledUnderline);
    }
    if flags & rf::DRAW_SQUIGGLY_UNDERLINE != 0 {
        return Some(RegionDraw::SquigglyUnderline);
    }
    match (
        flags & rf::DRAW_NO_FILL != 0,
        flags & rf::DRAW_NO_OUTLINE != 0,
    ) {
        (false, false) => Some(RegionDraw::FillOutline),
        (false, true) => Some(RegionDraw::Fill),
        (true, false) => Some(RegionDraw::Outline),
        (true, true) => None,
    }
}

/// The gutter icon named `icon` (`"dot"`, `"circle"`, `"bookmark"`,
/// `"cross"`, and Hyperlime's `"arrow"` for the debugger's current line);
/// unknown icon paths are ignored.
pub fn gutter_icon(icon: &str) -> Option<GutterIcon> {
    match icon {
        "dot" => Some(GutterIcon::Dot),
        "circle" => Some(GutterIcon::Circle),
        "bookmark" => Some(GutterIcon::Bookmark),
        "cross" => Some(GutterIcon::Cross),
        "arrow" => Some(GutterIcon::Arrow),
        _ => None,
    }
}

/// One plugin region (`view.add_regions`) mapped to the current text, ready
/// for the frame.
#[derive(Clone, Debug)]
pub struct PluginDeco {
    /// The buffer region.
    pub region: hl_text::Region,
    /// The region's `sublime.DRAW_*` flags.
    pub flags: u32,
    /// The colour from the region's scope in the active colour scheme.
    pub color: Rgba,
    /// The gutter icon, if any.
    pub icon: Option<GutterIcon>,
}

/// Adds plugin region decorations to the visible rows of `frame`, clipped
/// per displayed line like the selections in [`build_frame`]. Empty regions
/// are drawn only with `DRAW_EMPTY` (as a box, or a filled block with
/// `DRAW_EMPTY_AS_OVERWRITE`); an underline on an empty region underlines the
/// character at that point. Gutter icons sit on the first row of the line
/// holding the region's start, also for empty or undrawn (no fill, no
/// outline) regions; `HIDDEN` hides them too.
pub fn apply_plugin_decorations(frame: &mut TextViewFrame, view: &View, decos: &[PluginDeco]) {
    let buf = view.buffer();
    let idx = view.fold_index();
    for deco in decos {
        if deco.flags & rf::HIDDEN != 0 {
            continue;
        }
        let r = deco.region;
        // The icon shows whatever the region's own drawing (none for an
        // empty region without DRAW_EMPTY, e.g. a bookmark).
        if let Some(icon) = deco.icon {
            let line = buf.line_of(r.begin().min(buf.len()));
            let dl = idx.display_start(line);
            if let Some(fl) = frame
                .lines
                .iter_mut()
                .find(|l| l.number == dl && l.first_row)
            {
                fl.gutter_icon = Some((icon, deco.color));
            }
        }
        let Some(mut draw) = region_draw(deco.flags) else {
            continue;
        };
        let empty = r.is_empty();
        if empty {
            if deco.flags & rf::DRAW_EMPTY != 0 {
                draw = if deco.flags & rf::DRAW_EMPTY_AS_OVERWRITE != 0 {
                    RegionDraw::EmptyOverwrite
                } else {
                    RegionDraw::EmptyBox
                };
            } else if !matches!(
                draw,
                RegionDraw::SolidUnderline
                    | RegionDraw::StippledUnderline
                    | RegionDraw::SquigglyUnderline
            ) {
                continue;
            }
        }
        let underline = matches!(
            draw,
            RegionDraw::SolidUnderline
                | RegionDraw::StippledUnderline
                | RegionDraw::SquigglyUnderline
        );
        for fl in &mut frame.lines {
            let dl = view.display_line(fl.number);
            let (start, end) = (buf.line_region(dl.line).a, buf.line_region(dl.end_line).b);
            if r.end() < start || r.begin() > end {
                continue;
            }
            let overlaps = r.end() > start && r.begin() < end;
            let s = dl.col_of(r.begin().clamp(start, end));
            let mut e = dl.col_of(r.end().clamp(start, end));
            if e == s && (empty || (underline && overlaps)) {
                e = s + 1;
            }
            if e > s {
                fl.decorations.push(Decoration {
                    range: (s, e),
                    draw,
                    color: deco.color,
                });
            }
        }
    }
}

/// Fills each row's `white_space` ranges from the `draw_white_space`
/// setting: the spaces and tabs that get a mark.
pub fn apply_white_space(frame: &mut TextViewFrame, ws: hl_view::WhiteSpace) {
    if !ws.any() {
        return;
    }
    for fl in &mut frame.lines {
        let chars: Vec<char> = fl.text.chars().collect();
        let is_ws = |c: char| c == ' ' || c == '\t';
        let first = chars.iter().position(|&c| !is_ws(c)).unwrap_or(chars.len());
        let end = chars.iter().rposition(|&c| !is_ws(c)).map_or(0, |i| i + 1);
        let sel = |i: usize| {
            let col = fl.row_start + i;
            fl.selections
                .iter()
                .any(|&(a, b)| a.min(b) <= col && col < a.max(b))
        };
        let marks: Vec<bool> = chars
            .iter()
            .enumerate()
            .map(|(i, &c)| {
                if !is_ws(c) {
                    return false;
                }
                let under = sel(i);
                let base = ws.all
                    || (ws.leading && fl.row_start == 0 && i < first)
                    || (ws.trailing && fl.last_row && i >= end)
                    || (ws.isolated
                        && c == ' '
                        && i > 0
                        && chars.get(i + 1).is_some_and(|&n| !is_ws(n))
                        && !is_ws(chars[i - 1]));
                (base && !(ws.except_selection && under)) || (ws.selection && under)
            })
            .collect();
        let mut i = 0;
        while i < marks.len() {
            if marks[i] {
                let start = i;
                while i < marks.len() && marks[i] {
                    i += 1;
                }
                fl.white_space
                    .push((fl.row_start + start, fl.row_start + i));
            } else {
                i += 1;
            }
        }
    }
}

/// Build the frame for the visible lines. `spans` supplies styled spans for a
/// range of lines (one `Vec` per line). Folded regions collapse: each frame
/// line is a *displayed* line (see [`hl_view::DisplayLine`]), numbered by its
/// first buffer line, and scrolling counts displayed lines only.
pub fn build_frame(
    view: &View,
    vp: &Viewport<'_>,
    spans: &mut dyn FnMut(Range<usize>) -> Vec<Vec<StyledSpan>>,
) -> TextViewFrame {
    let buf = view.buffer();
    let n = buf.line_count();
    let idx = view.fold_index();
    let nvis = idx.visible_count(n);
    let lh = line_height(vp.font, vp.scale_factor);
    let ex = &vp.extras;
    let h = vp.size_px.1 as f32;
    let sy = clamp_scroll_y(vp.scroll_px.1, nvis, lh, h, ex);
    let first_v = ex.row_at_y(sy, lh, nvis);
    let off = (sy - ex.top_of(first_v, lh)).clamp(0.0, ex.height_of(first_v, lh) - 0.01);
    // Rows covering the viewport (a margin of one row, as before).
    let mut count = 0;
    let mut acc = 0.0f32;
    while first_v + count < nvis && acc < h + off {
        acc += ex.height_of(first_v + count, lh);
        count += 1;
    }
    count += 1;
    let last_v = (first_v + count).min(nvis);

    let dls: Vec<DisplayLine> = (first_v..last_v)
        .map(|v| view.display_line(idx.line_at_visible(v)))
        .collect();
    let first = dls.first().map_or(0, |d| d.line);
    let last = dls.last().map_or(first, |d| d.end_line) + 1;
    let line_spans = spans(first..last);
    let mut lines: Vec<FrameLine> = Vec::with_capacity(dls.len());
    for (i, dl) in dls.iter().enumerate() {
        let mut fl = if !dl.is_plain() {
            FrameLine::plain(dl.line, dl.text(buf))
        } else {
            FrameLine::plain(dl.line, buf.substr(buf.line_region(dl.line)))
        };
        fl.spans = display_spans(buf, dl, &line_spans, first, vp.colors.foreground);
        fl.height_scale = line_height_scale(&mut fl.spans, view.settings().dynamic_font_sizing);
        fl.fold_markers = dl.markers().iter().map(|&(c, _)| c).collect();
        // Phantom space reserved below this display line.
        fl.extra_height_px = ex.extra_of(first_v + i);
        lines.push(fl);
    }

    let n_lines = dls.len();
    let find = |line: usize| {
        let d = idx.display_start(line);
        dls.binary_search_by_key(&d, |dl| dl.line).ok()
    };
    for r in view.selection().iter() {
        if !r.is_empty() {
            for (dl, fl) in dls.iter().zip(&mut lines) {
                let (start, end) = (buf.line_region(dl.line).a, buf.line_region(dl.end_line).b);
                if r.begin() > end || r.end() <= start {
                    continue;
                }
                let s = dl.col_of(r.begin().max(start));
                let e = dl.col_of(r.end().min(end));
                if e > s {
                    fl.selections.push((s, e));
                }
                if r.end() > end && dl.end_line + 1 < n {
                    fl.selection_eol = true;
                }
            }
        }
        let c = r.b;
        if let Some(i) = find(buf.line_of(c)).filter(|&i| i < n_lines) {
            lines[i].carets.push(dls[i].col_of(c));
            lines[i].highlighted = true;
        }
    }

    if let Some(pe) = vp.preedit {
        for fl in &mut lines {
            pe.apply(fl, vp.colors.foreground);
        }
    }

    let mut frame = TextViewFrame {
        size_px: vp.size_px,
        scale_factor: vp.scale_factor,
        colors: *vp.colors,
        font: vp.font.clone(),
        scroll_px: (vp.scroll_px.0, off),
        gutter: vp.gutter,
        gutter_min_digits: 0,
        lines,
        fold_buttons: false,
        fold_hover: false,
        minimap: None,
        scrollbar: None,
        hscrollbar: None,
    };
    if vp.fold_buttons {
        apply_fold_buttons(view, &mut frame, vp.fold_hover);
    }
    frame
}

/// Styled spans of the displayed line `dl` in displayed columns: the spans
/// of each buffer piece shifted into place, and a muted span on markers.
/// `line_spans[i]` holds the spans of buffer line `first + i`.
pub fn display_spans(
    buf: &hl_buffer::Buffer,
    dl: &DisplayLine,
    line_spans: &[Vec<StyledSpan>],
    first: usize,
    fg: Rgba,
) -> Vec<StyledSpan> {
    let get = |l: usize| line_spans.get(l - first).map_or(&[][..], Vec::as_slice);
    if dl.is_plain() {
        return get(dl.line).to_vec();
    }
    let mut out = Vec::new();
    let mut off = 0;
    for p in &dl.pieces {
        match p {
            Piece::Text(r) => {
                let l = buf.line_of(r.begin());
                let ls = buf.line_region(l).a;
                let (a, b) = (r.begin() - ls, r.end() - ls);
                for sp in get(l) {
                    let (s, e) = (sp.start.max(a), sp.end.min(b));
                    if e > s {
                        out.push(StyledSpan {
                            start: off + s - a,
                            end: off + e - a,
                            style: sp.style,
                        });
                    }
                }
                off += r.size();
            }
            Piece::Marker(_) => {
                out.push(StyledSpan {
                    start: off,
                    end: off + 1,
                    style: Style {
                        foreground: fg.with_alpha(0xa0),
                        background: None,
                        font_style: FontStyle::default(),
                        ..Style::default()
                    },
                });
                off += 1;
            }
            // Blank inline phantom space: no span.
            Piece::Gap(g) => off += g.cells,
        }
    }
    out
}

/// Sets the gutter fold arrows of `frame` (and reserves the fold column).
pub fn apply_fold_buttons(view: &View, frame: &mut TextViewFrame, hover: bool) {
    frame.fold_buttons = true;
    frame.fold_hover = hover;
    let idx_marker = |fl: &FrameLine| !fl.fold_markers.is_empty();
    for fl in &mut frame.lines {
        if !fl.first_row {
            continue;
        }
        fl.fold_button = if idx_marker(fl) {
            FoldButton::Folded
        } else if view.is_foldable_line(fl.number) {
            FoldButton::Open
        } else {
            FoldButton::None
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hl_view::testing::view;

    fn vp<'a>(font: &'a FontConfig, colors: &'a ViewColors, h: u32, sy: f32) -> Viewport<'a> {
        Viewport {
            size_px: (800, h),
            scale_factor: 1.0,
            font,
            colors,
            scroll_px: (0.0, sy),
            gutter: true,
            preedit: None,
            fold_buttons: false,
            fold_hover: false,
            extras: PhantomExtras::default(),
        }
    }

    fn colors() -> ViewColors {
        hl_syntax::ColorScheme::default_dark().view_colors()
    }

    fn build(v: &View, h: u32, sy: f32) -> TextViewFrame {
        let (f, c) = (FontConfig::default(), colors());
        build_frame(v, &vp(&f, &c, h, sy), &mut |_| Vec::new())
    }

    #[test]
    fn build_frame_applies_scope_font_scale_unless_disabled() {
        let scaled = |r: Range<usize>| -> Vec<Vec<StyledSpan>> {
            (r.start..r.end)
                .map(|l| {
                    if l == 1 {
                        vec![StyledSpan {
                            start: 0,
                            end: 3,
                            style: Style {
                                foreground: Rgba::WHITE,
                                font_scale: 2.0,
                                ..Style::default()
                            },
                        }]
                    } else {
                        Vec::new()
                    }
                })
                .collect()
        };
        let (f, c) = (FontConfig::default(), colors());
        let v = view("aaa\nbbb\nccc\n");
        let fr = build_frame(&v, &vp(&f, &c, 400, 0.0), &mut |r| scaled(r));
        assert_eq!(fr.lines[0].height_scale, 1.0);
        assert_eq!(fr.lines[1].height_scale, 2.0);
        assert_eq!(fr.lines[2].height_scale, 1.0);
        // With dynamic_font_sizing off the spans are stripped to 1.0.
        let mut v2 = view("aaa\nbbb\nccc\n");
        v2.settings_mut().dynamic_font_sizing = false;
        let fr2 = build_frame(&v2, &vp(&f, &c, 400, 0.0), &mut |r| scaled(r));
        assert_eq!(fr2.lines[1].height_scale, 1.0);
        assert!(fr2.lines[1].spans.iter().all(|s| s.style.font_scale == 1.0));
    }

    #[test]
    fn outlines_cover_matches_in_visible_lines_only() {
        let text: String = (0..200).map(|i| format!("foo {i} foo\n")).collect();
        let v = view(&text);
        let (font, c) = (FontConfig::default(), colors());
        let lh = line_height(&font, 1.0);
        // Scrolled to line 100; ten lines visible.
        let mut f = build_frame(
            &v,
            &vp(&font, &c, (lh * 10.0) as u32, lh * 100.0),
            &mut |_| Vec::new(),
        );
        let m = visible_matches(v.buffer(), &f, "foo", &hl_search::FindOptions::default());
        // Visible lines 100..=111 plus the margin on both sides, 2 matches each.
        assert!(m.len() < 200 * 2, "limited to the visible range");
        assert!(m.len() >= 2 * (10 + 2 * OUTLINE_MARGIN_LINES) - 4);
        apply_outlines(&mut f, v.buffer(), &m);
        assert_eq!(f.lines[0].number, 100);
        assert_eq!(f.lines[0].outlines, vec![(0, 3), (8, 11)]);
        assert!(f.lines.iter().all(|l| l.outlines.len() == 2));
    }

    #[test]
    fn outlines_clip_multiline_matches_per_line() {
        let v = view("ab\ncd\nef");
        let mut f = build(&v, 400, 0.0);
        let opts = hl_search::FindOptions {
            regex: true,
            ..Default::default()
        };
        let m = visible_matches(v.buffer(), &f, "b\\nc", &opts);
        apply_outlines(&mut f, v.buffer(), &m);
        assert_eq!(f.lines[0].outlines, vec![(1, 2)]);
        assert_eq!(f.lines[1].outlines, vec![(0, 1)]);
        assert!(f.lines[2].outlines.is_empty());
        assert!(visible_matches(v.buffer(), &f, "", &opts).is_empty());
    }

    #[test]
    fn selection_is_clipped_per_line() {
        let v = view("ab[c\nde\nf|]gh");
        let f = build(&v, 400, 0.0);
        assert_eq!(f.lines[0].selections, vec![(2, 3)]);
        assert!(f.lines[0].selection_eol);
        assert_eq!(f.lines[1].selections, vec![(0, 2)]);
        assert!(f.lines[1].selection_eol);
        assert_eq!(f.lines[2].selections, vec![(0, 1)]);
        assert!(!f.lines[2].selection_eol);
        assert_eq!(f.lines[2].carets, vec![1]);
    }

    #[test]
    fn empty_line_inside_selection_has_eol_only() {
        let v = view("[a\n\nb|]");
        let f = build(&v, 400, 0.0);
        assert!(f.lines[1].selections.is_empty());
        assert!(f.lines[1].selection_eol);
    }

    #[test]
    fn carets_and_highlight() {
        let v = view("a|b\ncd\ne|f");
        let f = build(&v, 400, 0.0);
        assert_eq!(f.lines[0].carets, vec![1]);
        assert!(f.lines[0].highlighted);
        assert!(!f.lines[1].highlighted);
        assert!(f.lines[2].highlighted);
        assert!(f.lines[1].carets.is_empty());
    }

    #[test]
    fn reversed_region_caret_is_b_end() {
        let v = view("a[|bc]d");
        let f = build(&v, 400, 0.0);
        assert_eq!(f.lines[0].carets, vec![1]);
        assert_eq!(f.lines[0].selections, vec![(1, 3)]);
    }

    #[test]
    fn only_visible_lines_are_built() {
        let text: String = (0..1000).map(|i| format!("line {i}\n")).collect();
        let v = hl_view::View::with_text(&text);
        let lh = line_height(&FontConfig::default(), 1.0);
        let f = build(&v, 200, lh * 10.0 + 3.0);
        assert_eq!(f.lines[0].number, 10);
        assert!((f.scroll_px.1 - 3.0).abs() < 0.01);
        assert!(f.lines.len() < 20);
    }

    #[test]
    fn scroll_clamps_to_middle() {
        let lh = 10.0;
        assert_eq!(max_scroll_y(1, lh, 400.0, &PhantomExtras::default()), 0.0);
        assert_eq!(
            max_scroll_y(100, lh, 400.0, &PhantomExtras::default()),
            99.0 * 10.0 - 200.0
        );
        assert_eq!(
            clamp_scroll_y(-5.0, 100, lh, 400.0, &PhantomExtras::default()),
            0.0
        );
        assert_eq!(
            clamp_scroll_y(1e9, 100, lh, 400.0, &PhantomExtras::default()),
            790.0
        );
    }

    #[test]
    fn reveal_scrolls_minimally() {
        assert_eq!(
            scroll_y_to_reveal(5, 0.0, 10.0, 100.0, &PhantomExtras::default()),
            0.0
        );
        assert_eq!(
            scroll_y_to_reveal(20, 0.0, 10.0, 100.0, &PhantomExtras::default()),
            110.0
        );
        assert_eq!(
            scroll_y_to_reveal(2, 50.0, 10.0, 100.0, &PhantomExtras::default()),
            20.0
        );
    }

    fn sp(start: usize, end: usize, bold: bool) -> StyledSpan {
        StyledSpan {
            start,
            end,
            style: Style {
                foreground: Rgba::rgb(1, 2, 3),
                background: None,
                font_style: FontStyle {
                    bold,
                    ..FontStyle::default()
                },
                ..Style::default()
            },
        }
    }

    #[test]
    fn preedit_from_ime_converts_byte_offsets() {
        assert_eq!(Preedit::from_ime("", Some((0, 0))), None);
        // Each hiragana is 3 bytes.
        let p = Preedit::from_ime("にほんご", Some((3, 6))).unwrap();
        assert_eq!(p.char_len(), 4);
        assert_eq!(p.cursor, Some((1, 2)));
        // Off-boundary offsets floor; out-of-range clamps; newlines dropped.
        let p = Preedit::from_ime("a\nにb", Some((2, 99))).unwrap();
        assert_eq!(p.text, "aにb");
        assert_eq!(p.cursor, Some((1, 3)));
        assert_eq!(Preedit::from_ime("x", None).unwrap().cursor, None);
    }

    #[test]
    fn preedit_splices_text_at_every_caret() {
        let p = Preedit::from_ime("XY", Some((2, 2))).unwrap();
        assert_eq!(p.splice_text("abcd", &[1, 3]), "aXYbcXYd");
        assert_eq!(p.splice_text("abcd", &[0, 4]), "XYabcdXY");
        assert_eq!(p.splice_text("", &[0]), "XY");
        assert_eq!(p.caret_cols(&[1, 3]), vec![3, 7]);
        assert_eq!(p.ranges(&[1, 3]), vec![(1, 3), (5, 7)]);
        assert_eq!(p.caret_pos(&[1, 3], 3), 7);
    }

    #[test]
    fn preedit_caret_follows_ime_cursor_and_hides_for_clauses() {
        let p = Preedit::from_ime("abc", Some((1, 1))).unwrap();
        assert_eq!(p.caret_cols(&[2]), vec![3]);
        assert!(p.thick_ranges(&[2]).is_empty());
        let p = Preedit::from_ime("abc", Some((1, 3))).unwrap();
        assert!(p.caret_cols(&[2]).is_empty());
        assert_eq!(p.thick_ranges(&[2, 5]), vec![(3, 5), (9, 11)]);
        assert_eq!(p.caret_pos(&[2], 2), 5);
        let p = Preedit::from_ime("abc", None).unwrap();
        assert!(p.caret_cols(&[2]).is_empty());
        assert_eq!(p.caret_pos(&[2], 2), 5);
    }

    #[test]
    fn preedit_shifts_spans_and_selections_and_splits_around_it() {
        let p = Preedit::from_ime("XY", Some((2, 2))).unwrap();
        let fg = Rgba::rgb(9, 9, 9);
        // Carets at 2 and 6. Span 0..4 strictly contains 2: split.
        let out = p.splice_spans(&[sp(0, 4, true), sp(6, 8, false)], &[2, 6], fg);
        let got: Vec<(usize, usize)> = out.iter().map(|s| (s.start, s.end)).collect();
        // 0..2 | preedit 2..4 | 2..4 -> 4..6 | preedit 8..10 |
        // 6..8 -> 10..12
        assert_eq!(got, vec![(0, 2), (2, 4), (4, 6), (8, 10), (10, 12)]);
        let pre: Vec<_> = out.iter().filter(|s| s.style.foreground == fg).collect();
        assert_eq!(pre.len(), 2);
        assert!(pre.iter().all(|s| s.style.font_style.underline));
        // Selection starting at a caret moves after it; ending at one stays before.
        assert_eq!(
            p.splice_selections(&[(2, 5), (0, 2), (1, 7)], &[2, 6]),
            vec![(4, 7), (0, 2), (1, 11)]
        );
    }

    #[test]
    fn preedit_in_built_frame_two_cursors() {
        let v = view("ab|c\nde|f\nxyz");
        let (f, c) = (FontConfig::default(), colors());
        let pe = Preedit::from_ime("にほ", Some((3, 3))).unwrap();
        let mut vpt = vp(&f, &c, 400, 0.0);
        vpt.preedit = Some(&pe);
        let fr = build_frame(&v, &vpt, &mut |_| Vec::new());
        assert_eq!(fr.lines[0].text, "abにほc");
        assert_eq!(fr.lines[1].text, "deにほf");
        assert_eq!(fr.lines[2].text, "xyz");
        assert_eq!(fr.lines[0].carets, vec![3]);
        assert_eq!(fr.lines[1].carets, vec![3]);
        assert_eq!(fr.lines[0].spans.len(), 1);
        assert_eq!(fr.lines[0].spans[0].start, 2);
        assert!(fr.lines[2].spans.is_empty() && fr.lines[2].carets.is_empty());
        assert!(fr.lines[0].highlighted);
    }

    fn folded(text: &str) -> View {
        let mut v = hl_view::View::with_text(text);
        v.run_command("fold", &serde_json::Value::Null);
        v
    }

    #[test]
    fn folded_blocks_collapse_into_one_displayed_line() {
        let v = folded("fn a() {\n    x;\n    y;\n}\nlast");
        assert_eq!(v.folds().folded_regions().len(), 1);
        let f = build(&v, 400, 0.0);
        let rows: Vec<(usize, &str)> = f
            .lines
            .iter()
            .map(|l| (l.number, l.text.as_str()))
            .collect();
        assert_eq!(rows, vec![(0, "fn a() {\u{2026}"), (3, "}"), (4, "last")]);
        assert_eq!(f.lines[0].fold_markers, vec![8]);
        // Caret was on the first line: still drawn there, before the marker.
        assert_eq!(f.lines[0].carets, vec![0]);
    }

    #[test]
    fn spans_and_selections_map_through_folds() {
        let v = {
            let mut v = hl_view::View::with_text("ab\ncd\nef");
            v.fold_regions(vec![hl_text::Region::new(2, 7)]);
            v
        };
        let (font, c) = (FontConfig::default(), colors());
        let vpt = vp(&font, &c, 400, 0.0);
        // Spans: "ab" bold, "ef" bold; the tail "f" keeps its colour.
        let mut f = build_frame(&v, &vpt, &mut |_| {
            vec![vec![sp(0, 2, true)], vec![], vec![sp(0, 2, true)]]
        });
        assert_eq!(f.lines.len(), 1);
        assert_eq!(f.lines[0].text, "ab\u{2026}f");
        let got: Vec<(usize, usize)> = f.lines[0].spans.iter().map(|s| (s.start, s.end)).collect();
        // "ab", the muted marker, and the tail "f" (the end of "ef" after the fold).
        assert_eq!(got, vec![(0, 2), (2, 3), (3, 4)]);
        f.lines.clear();
        // Selecting the whole fold highlights the marker only.
        let mut v = v;
        v.run_command("select_all", &serde_json::Value::Null);
        let f = build_frame(&v, &vpt, &mut |_| Vec::new());
        assert_eq!(f.lines[0].selections, vec![(0, 4)]);
    }

    #[test]
    fn scrolling_counts_displayed_lines() {
        let text: String = (0..100).map(|i| format!("l{i}\n  c\n")).collect();
        let mut v = hl_view::View::with_text(&text);
        v.run_command("fold_by_level", &serde_json::json!({"level": 1}));
        // 100 displayed lines + the empty last line.
        let lh = line_height(&FontConfig::default(), 1.0);
        let f = build(&v, 200, lh * 10.0);
        assert_eq!(f.lines[0].number, 20);
        assert_eq!(f.lines[1].number, 22);
        let f = build(&v, 200, 1e9);
        assert!(f.lines[0].number > 150);
    }

    #[test]
    fn region_draw_from_flags_and_icon_names() {
        use super::region_flags as rf;
        assert_eq!(region_draw(0), Some(RegionDraw::FillOutline));
        assert_eq!(region_draw(rf::DRAW_NO_FILL), Some(RegionDraw::Outline));
        assert_eq!(region_draw(rf::DRAW_NO_OUTLINE), Some(RegionDraw::Fill));
        assert_eq!(region_draw(rf::DRAW_NO_FILL | rf::DRAW_NO_OUTLINE), None);
        assert_eq!(region_draw(rf::HIDDEN), None);
        assert_eq!(
            region_draw(rf::DRAW_SOLID_UNDERLINE),
            Some(RegionDraw::SolidUnderline)
        );
        assert_eq!(
            region_draw(rf::DRAW_STIPPLED_UNDERLINE),
            Some(RegionDraw::StippledUnderline)
        );
        assert_eq!(
            region_draw(rf::DRAW_SQUIGGLY_UNDERLINE),
            Some(RegionDraw::SquigglyUnderline)
        );
        // An underline flag wins over the fill/outline flags.
        assert_eq!(
            region_draw(rf::DRAW_SOLID_UNDERLINE | rf::DRAW_NO_FILL | rf::DRAW_NO_OUTLINE),
            Some(RegionDraw::SolidUnderline)
        );
        // PERSISTENT / NO_UNDO change nothing.
        assert_eq!(
            region_draw(rf::PERSISTENT | rf::NO_UNDO),
            Some(RegionDraw::FillOutline)
        );
        assert_eq!(gutter_icon("dot"), Some(GutterIcon::Dot));
        assert_eq!(gutter_icon("circle"), Some(GutterIcon::Circle));
        assert_eq!(gutter_icon("bookmark"), Some(GutterIcon::Bookmark));
        assert_eq!(gutter_icon("arrow"), Some(GutterIcon::Arrow));
        assert_eq!(gutter_icon("cross"), Some(GutterIcon::Cross));
        assert_eq!(gutter_icon(""), None);
        assert_eq!(gutter_icon("packages/Default/ bookmark.png"), None);
    }

    #[test]
    fn plugin_decorations_clip_per_line_with_icons_and_empty_boxes() {
        use super::region_flags as rf;
        let v = view("ab\ncd\nef");
        let (font, c) = (FontConfig::default(), colors());
        let mut f = build_frame(&v, &vp(&font, &c, 400, 0.0), &mut |_| Vec::new());
        let red = Rgba::rgb(255, 0, 0);
        let deco = |a: usize, b: usize, flags: u32, icon: Option<GutterIcon>| PluginDeco {
            region: hl_text::Region::new(a, b),
            flags,
            color: red,
            icon,
        };
        let decos = vec![
            deco(1, 5, 0, Some(GutterIcon::Dot)),
            deco(2, 2, rf::DRAW_EMPTY, None),
            deco(0, 1, rf::HIDDEN, None),
            deco(3, 4, rf::DRAW_SOLID_UNDERLINE, None),
            deco(9, 9, 0, None), // empty without DRAW_EMPTY: not drawn
            deco(8, 8, rf::DRAW_EMPTY | rf::DRAW_EMPTY_AS_OVERWRITE, None),
        ];
        apply_plugin_decorations(&mut f, &v, &decos);
        let draws = |l: usize| -> Vec<((usize, usize), RegionDraw)> {
            f.lines[l]
                .decorations
                .iter()
                .map(|d| (d.range, d.draw))
                .collect()
        };
        // Line 0 "ab" is [0, 2): the multi-line region clips to (1, 2), the
        // empty region at 2 becomes a one-cell box, HIDDEN draws nothing.
        assert_eq!(
            draws(0),
            vec![
                ((1, 2), RegionDraw::FillOutline),
                ((2, 3), RegionDraw::EmptyBox),
            ]
        );
        assert_eq!(f.lines[0].gutter_icon, Some((GutterIcon::Dot, red)));
        // Line 1 "cd" is [3, 5): the region continues as (0, 2), the
        // underline (3, 4) is (0, 1); no phantom underline at line 0's end.
        assert_eq!(
            draws(1),
            vec![
                ((0, 2), RegionDraw::FillOutline),
                ((0, 1), RegionDraw::SolidUnderline),
            ]
        );
        assert!(f.lines[1].gutter_icon.is_none());
        // Line 2 "ef" is [6, 8): only the overwrite box of the empty region.
        assert_eq!(draws(2), vec![((2, 3), RegionDraw::EmptyOverwrite)]);
        assert!(
            f.lines
                .iter()
                .all(|l| l.decorations.iter().all(|d| d.color == red))
        );

        // An empty, undrawn region (a bookmark) still shows its icon; a
        // HIDDEN one does not.
        let mut f = build_frame(&v, &vp(&font, &c, 400, 0.0), &mut |_| Vec::new());
        let undrawn = rf::DRAW_NO_FILL | rf::DRAW_NO_OUTLINE;
        apply_plugin_decorations(
            &mut f,
            &v,
            &[
                deco(4, 4, undrawn, Some(GutterIcon::Bookmark)),
                deco(7, 7, rf::HIDDEN, Some(GutterIcon::Cross)),
            ],
        );
        assert_eq!(f.lines[1].gutter_icon, Some((GutterIcon::Bookmark, red)));
        assert!(f.lines[1].decorations.is_empty());
        assert!(f.lines[2].gutter_icon.is_none());
    }

    struct Fake;
    impl Metrics for Fake {
        fn x_for_col(&mut self, f: &TextViewFrame, _l: &FrameLine, col: usize) -> f32 {
            50.0 + col.min(1000) as f32 * 8.0 - f.scroll_px.0
        }
        fn gutter_width_px(&mut self, _f: &TextViewFrame) -> f32 {
            40.0
        }
        fn wrap_rows(&mut self, _: &FontConfig, _: f32, _: &str, _: f32) -> Rc<WrapRows> {
            Rc::new(WrapRows::single())
        }
        fn wrap_width_px(&mut self, _: &TextViewFrame, _: usize) -> f32 {
            800.0
        }
        fn char_x_offsets(&mut self, _: &FontConfig, _: f32, text: &str) -> Vec<f32> {
            (0..=text.chars().count()).map(|i| i as f32 * 8.0).collect()
        }
    }

    #[test]
    fn horizontal_follow() {
        let v = view("x|");
        let mut f = build(&v, 400, 0.0);
        assert_eq!(horizontal_scroll_for_caret(&f, 0, 5, &mut Fake), None);
        let s = horizontal_scroll_for_caret(&f, 0, 200, &mut Fake).unwrap();
        assert!(s > 0.0);
        f.scroll_px.0 = s;
        assert_eq!(horizontal_scroll_for_caret(&f, 0, 200, &mut Fake), None);
        let back = horizontal_scroll_for_caret(&f, 0, 0, &mut Fake).unwrap();
        assert!(back <= 2.0);
    }

    #[test]
    fn white_space_ranges_follow_the_setting() {
        use hl_view::WhiteSpace;
        let ranges = |words: &[&str], sel: Option<(usize, usize)>| {
            let (font, c) = (FontConfig::default(), colors());
            let v = view("  a b  ");
            let mut f = build_frame(&v, &vp(&font, &c, 400, 0.0), &mut |_| Vec::new());
            f.lines[0].selections.clear();
            if let Some(s) = sel {
                f.lines[0].selections.push(s);
            }
            apply_white_space(&mut f, WhiteSpace::from_words(words.iter().copied()));
            f.lines[0].white_space.clone()
        };
        assert_eq!(ranges(&["none"], Some((0, 3))), vec![]);
        assert_eq!(ranges(&["selection"], Some((1, 4))), vec![(1, 2), (3, 4)]);
        assert_eq!(ranges(&["leading"], None), vec![(0, 2)]);
        assert_eq!(ranges(&["trailing"], None), vec![(5, 7)]);
        assert_eq!(ranges(&["isolated"], None), vec![(3, 4)]);
        assert_eq!(ranges(&["all"], None), vec![(0, 2), (3, 4), (5, 7)]);
        assert_eq!(
            ranges(&["all", "selection_none"], Some((0, 4))),
            vec![(5, 7)]
        );
    }
}
