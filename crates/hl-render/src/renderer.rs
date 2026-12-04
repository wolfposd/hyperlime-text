//! The GPU text view renderer.

use std::borrow::Cow;
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;

use glyphon::{
    Attrs, Buffer, Cache, Color, ColorMode, Family, FontSystem, Metrics, Resolution, Shaping,
    Style as GStyle, SwashCache, TextArea, TextAtlas, TextBounds, TextRenderer, Viewport, Weight,
    Wrap,
};
use hl_style::{Rgba, StyledSpan};

use crate::frame::{
    DiffMark, FoldButton, FontConfig, FrameLine, GutterIcon, RegionDraw, TextViewFrame,
};
use crate::rects::{RectInstance, RectPipeline};
use crate::wrap::{self, WrapRows};

/// Spaces per tab stop.
const TAB_WIDTH: u16 = 4;
/// Horizontal padding (logical px) between the gutter and the text.
const TEXT_PAD: f32 = 4.0;
/// Horizontal padding (logical px) on each side of the line numbers.
const GUTTER_PAD: f32 = 8.0;
/// Width (logical px) of the fold column at the right edge of the gutter.
pub const FOLD_COLUMN: f32 = 14.0;
/// Caret width in logical px.
const CARET_WIDTH: f32 = 2.0;
/// Minimum number of digits reserved in the gutter.
const MIN_GUTTER_DIGITS: usize = 3;
/// Alpha of a plugin region's fill (the outline keeps full alpha).
const DECO_FILL_ALPHA: u8 = 0x50;
/// Fonts preferred (in order) when `FontConfig::family` is `None`.
const PREFERRED_MONO: &[&str] = &[
    "SF Mono",
    "Menlo",
    "Consolas",
    "DejaVu Sans Mono",
    "Liberation Mono",
];

/// Shaped-line cache statistics, cumulative since the renderer was created.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CacheStats {
    /// Lines reused from the cache.
    pub hits: u64,
    /// Lines that had to be shaped.
    pub misses: u64,
    /// Entries currently cached.
    pub entries: usize,
}

struct ShapedLine {
    buffer: Buffer,
    /// X offset (relative to the line origin) of each character boundary;
    /// `chars + 1` entries.
    boundaries: Vec<f32>,
    /// Baseline offset from the line top.
    baseline: f32,
    last_used: u64,
}

#[derive(Clone, Copy, PartialEq)]
struct CharStyle {
    fg: Option<Rgba>,
    bold: bool,
    italic: bool,
    /// Font size multiplier of the char (1.0 = the view's font size).
    scale: f32,
}

impl Default for CharStyle {
    fn default() -> Self {
        CharStyle {
            fg: None,
            bold: false,
            italic: false,
            scale: 1.0,
        }
    }
}

struct Geometry {
    line_height: f32,
    font_px: f32,
    gutter_w: f32,
    /// Width of the fold column inside the gutter (0 without fold buttons).
    fold_w: f32,
    text_left: f32,
    /// The y (content coordinates) of each row's top; row `i` is
    /// `tops[i] .. tops[i] + line_height * lines[i].height_scale + lines[i].extra_height_px`.
    tops: Vec<f32>,
}

/// Draws a [`TextViewFrame`] with wgpu (rectangles) and glyphon (text).
///
/// Usage per frame: call [`prepare`](Self::prepare), begin a render pass whose
/// target has the format given to [`new`](Self::new) (clearing it with
/// [`clear_color`](Self::clear_color) or any colour you like), then call
/// [`render`](Self::render). The renderer never clears the target itself.
pub struct TextViewRenderer {
    font_system: FontSystem,
    swash: SwashCache,
    cache: Cache,
    format: wgpu::TextureFormat,
    atlas: TextAtlas,
    /// One prepared draw per embedded view (slot 0 is the default one).
    slots: Vec<Slot>,
    srgb: bool,
    default_family: Option<String>,
    lines: HashMap<u64, ShapedLine>,
    wraps: HashMap<u64, Rc<WrapRows>>,
    generation: u64,
    stats: CacheStats,
}

/// The GPU state of one prepared view: several views can be prepared and
/// then drawn in one pass (split layouts), sharing fonts, the shaped-line
/// cache and the glyph atlas.
struct Slot {
    viewport: Viewport,
    text_renderer: TextRenderer,
    rects: RectPipeline,
    n_under: u32,
    n_over: u32,
}

impl Slot {
    fn new(
        device: &wgpu::Device,
        cache: &Cache,
        atlas: &mut TextAtlas,
        format: wgpu::TextureFormat,
    ) -> Self {
        Slot {
            viewport: Viewport::new(device, cache),
            text_renderer: TextRenderer::new(
                atlas,
                device,
                wgpu::MultisampleState::default(),
                None,
            ),
            rects: RectPipeline::new(device, format),
            n_under: 0,
            n_over: 0,
        }
    }
}

impl std::fmt::Debug for TextViewRenderer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TextViewRenderer")
            .field("stats", &self.stats)
            .finish_non_exhaustive()
    }
}

impl TextViewRenderer {
    /// Create a renderer drawing into targets of `format`.
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue, format: wgpu::TextureFormat) -> Self {
        let mut font_system = FontSystem::new();
        let default_family = PREFERRED_MONO.iter().find_map(|want| {
            font_system
                .db()
                .faces()
                .flat_map(|f| f.families.iter())
                .find(|(name, _)| name == want)
                .map(|(name, _)| name.clone())
        });
        let srgb = format.is_srgb();
        let cache = Cache::new(device);
        let mode = if srgb {
            ColorMode::Accurate
        } else {
            ColorMode::Web
        };
        let mut atlas = TextAtlas::with_color_mode(device, queue, &cache, format, mode);
        let slot0 = Slot::new(device, &cache, &mut atlas, format);
        // Keep the font system's generic monospace alias in step with ours.
        if let Some(name) = &default_family {
            font_system.db_mut().set_monospace_family(name.clone());
        }
        Self {
            font_system,
            swash: SwashCache::new(),
            cache,
            format,
            atlas,
            slots: vec![slot0],
            srgb,
            default_family,
            lines: HashMap::new(),
            wraps: HashMap::new(),
            generation: 0,
            stats: CacheStats::default(),
        }
    }

    /// Cache statistics (see [`CacheStats`]).
    pub fn cache_stats(&self) -> CacheStats {
        CacheStats {
            entries: self.lines.len(),
            ..self.stats
        }
    }

    /// The colour to clear the render target with so the view background
    /// shows correctly (accounts for sRGB targets).
    pub fn clear_color(&self, colors: &hl_style::ViewColors) -> wgpu::Color {
        let c = self.target_color(colors.background);
        wgpu::Color {
            r: c[0] as f64,
            g: c[1] as f64,
            b: c[2] as f64,
            a: 1.0,
        }
    }

    /// Height of one line in physical pixels (rounded to whole pixels).
    pub fn line_height_px(font: &FontConfig, scale_factor: f32) -> f32 {
        (font.size_pt * scale_factor * font.line_height)
            .round()
            .max(1.0)
    }

    /// Width of the gutter in physical pixels for `frame` (0 without gutter).
    pub fn gutter_width_px(&mut self, frame: &TextViewFrame) -> f32 {
        self.geometry(frame).gutter_w
    }

    /// Physical x of the character boundary before `col` on `line`, in view
    /// coordinates (includes gutter, horizontal scroll and the row's wrap
    /// indent). `col` is a column in the buffer line; it is clamped to the
    /// row (`col` past the end gives the row's end position).
    pub fn x_for_col(&mut self, frame: &TextViewFrame, line: &FrameLine, col: usize) -> f32 {
        let g = self.geometry(frame);
        let key = self.shape_frame_line(frame, line);
        let b = &self.lines[&key].boundaries;
        g.text_left + line.indent_px + b[col.saturating_sub(line.row_start).min(b.len() - 1)]
    }

    /// Map a view-space point (physical pixels) to `(index into frame.lines,
    /// column in the buffer line)`, choosing the nearest caret position on the
    /// row under the point. Points left of the text give the row's first
    /// column, right of the end give its last (for a wrapped row that is
    /// before its final character, since the position after it is the start
    /// of the next row). Returns `None` above the first row or below the
    /// last.
    pub fn hit_test(&mut self, frame: &TextViewFrame, x: f32, y: f32) -> Option<(usize, usize)> {
        let g = self.geometry(frame);
        let rel = y + frame.scroll_px.1;
        if rel < 0.0 {
            return None;
        }
        // The row whose [top, top + height) contains `rel` (a click inside a
        // row's reserved phantom space still maps to that row).
        let idx = g.tops.partition_point(|&t| t <= rel).saturating_sub(1);
        let line = frame.lines.get(idx)?;
        if idx == frame.lines.len() - 1 {
            let bottom = g.tops[idx] + g.line_height * line.height_scale + line.extra_height_px;
            if rel >= bottom {
                return None;
            }
        }
        let key = self.shape_frame_line(frame, line);
        let b = &self.lines[&key].boundaries;
        let xx = x - g.text_left - line.indent_px;
        let last = if line.last_row {
            b.len() - 1
        } else {
            (b.len() - 1).saturating_sub(1)
        };
        let mut best = 0;
        let mut best_d = f32::INFINITY;
        for (i, &bx) in b.iter().enumerate().take(last + 1) {
            let d = (bx - xx).abs();
            if d < best_d {
                best = i;
                best_d = d;
            }
        }
        Some((idx, line.row_start + best))
    }

    /// Where the visual rows of one buffer line start when wrapped to
    /// `width_px` physical pixels. The line is measured with the same shaping
    /// as drawing (so `spans` should be the line's styled runs, or empty to
    /// measure unstyled), and the result is cached by text, style and width.
    /// See [`WrapRows`] and the [`wrap`](crate::wrap) module for the rules.
    pub fn wrap_rows(
        &mut self,
        font: &FontConfig,
        scale: f32,
        text: &str,
        spans: &[StyledSpan],
        width_px: f32,
    ) -> Rc<WrapRows> {
        let mut h = DefaultHasher::new();
        font.family.hash(&mut h);
        font.size_pt.to_bits().hash(&mut h);
        scale.to_bits().hash(&mut h);
        text.hash(&mut h);
        for s in spans {
            (s.start, s.end, s.style).hash(&mut h);
        }
        width_px.to_bits().hash(&mut h);
        let key = h.finish();
        if let Some(r) = self.wraps.get(&key) {
            return r.clone();
        }
        let chars: Vec<char> = text.chars().collect();
        let rows = if chars.is_empty() {
            WrapRows::single()
        } else {
            let sk = self.shape(font, scale, text, spans, None);
            let x = &self.lines[&sk].boundaries;
            let lead = wrap::leading_ws_chars(&chars);
            let mut indent = x[lead.min(chars.len())];
            if indent * 2.0 >= width_px {
                indent = 0.0;
            }
            WrapRows {
                starts: wrap::break_rows(&chars, x, width_px, indent),
                indent_px: indent,
            }
        };
        if self.wraps.len() > 16_384 {
            self.wraps.clear();
        }
        let rows = Rc::new(rows);
        self.wraps.insert(key, rows.clone());
        rows
    }

    /// X offsets (physical pixels, relative to the line's text origin) of
    /// every character boundary of `text` shaped on one unwrapped line:
    /// `chars + 1` entries. Wrap-aware motion uses these to turn columns into
    /// x positions.
    pub fn char_x_offsets(&mut self, font: &FontConfig, scale: f32, text: &str) -> Vec<f32> {
        let key = self.shape(font, scale, text, &[], None);
        self.lines[&key].boundaries.clone()
    }

    /// Width in physical pixels available to wrapped text in `frame`: the
    /// view width less the gutter and the text paddings, or `wrap_cols`
    /// character cells when that is non-zero and narrower.
    pub fn wrap_width_px(&mut self, frame: &TextViewFrame, wrap_cols: usize) -> f32 {
        let g = self.geometry(frame);
        let pad = (TEXT_PAD * frame.scale_factor).round();
        let cell = self.cell_width(&frame.font, frame.scale_factor);
        let window = (frame.size_px.0 as f32 - g.gutter_w - 2.0 * pad).max(cell);
        if wrap_cols == 0 {
            window
        } else {
            (wrap_cols as f32 * cell).min(window).max(cell)
        }
    }

    /// Upload everything needed to draw `frame`. Call once per frame before
    /// [`render`](Self::render).
    pub fn prepare(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, frame: &TextViewFrame) {
        self.prepare_slot(0, device, queue, frame);
    }

    /// Like [`prepare`](Self::prepare) for view `slot` (0, 1, 2, …): several
    /// views (editor groups) are prepared per frame, one slot each, then
    /// drawn with [`render_slot`](Self::render_slot). Prepare slot 0 first
    /// every frame; it starts the frame's cache bookkeeping.
    pub fn prepare_slot(
        &mut self,
        slot: usize,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        frame: &TextViewFrame,
    ) {
        while self.slots.len() <= slot {
            let s = Slot::new(device, &self.cache, &mut self.atlas, self.format);
            self.slots.push(s);
        }
        if slot == 0 {
            self.generation += 1;
            self.atlas.trim();
        }
        let (w, h) = frame.size_px;
        self.slots[slot].viewport.update(
            queue,
            Resolution {
                width: w,
                height: h,
            },
        );
        let g = self.geometry(frame);
        let colors = &frame.colors;
        let fg = colors.foreground;
        let scale = frame.scale_factor;

        let keys: Vec<u64> = frame
            .lines
            .iter()
            .map(|l| self.shape_frame_line(frame, l))
            .collect();
        // Only the first row of a buffer line carries a line number.
        let gutter_keys: Vec<Option<u64>> = if frame.gutter {
            frame
                .lines
                .iter()
                .map(|l| {
                    l.first_row.then(|| {
                        self.shape(&frame.font, scale, &(l.number + 1).to_string(), &[], None)
                    })
                })
                .collect()
        } else {
            Vec::new()
        };

        // ---- rectangles ----
        let sel_color = colors.selection.unwrap_or(fg.with_alpha(64));
        let hl_color = colors.line_highlight.unwrap_or(fg.with_alpha(20));
        let caret_color = colors.caret.unwrap_or(fg);
        let outline_color = fg.with_alpha(0x90);
        let caret_w = (CARET_WIDTH * scale).round().max(1.0);
        let underline_h = scale.round().max(1.0);
        let cell_w = self.cell_width(&frame.font, scale);
        let clip = g.gutter_w;
        let mut under: Vec<RectInstance> = Vec::new();
        let mut over: Vec<RectInstance> = Vec::new();
        let target = |c: Rgba| self.target_color(c);
        let push = |v: &mut Vec<RectInstance>, x0: f32, y0: f32, x1: f32, y1: f32, c: Rgba| {
            let (x0, x1) = (x0.round().max(clip), x1.round());
            let (y0, y1) = (y0.round(), y1.round());
            if x1 <= x0 || y1 <= y0 || c.a == 0 {
                return;
            }
            let t = target(c);
            v.push(RectInstance {
                pos: [x0, y0],
                size: [x1 - x0, y1 - y0],
                color: [t[0], t[1], t[2], c.a as f32 / 255.0],
            });
        };
        // Like `push` but not clipped to the text area (gutter and minimap).
        let raw = |v: &mut Vec<RectInstance>, x0: f32, y0: f32, x1: f32, y1: f32, c: Rgba| {
            let (x0, x1, y0, y1) = (x0.round(), x1.round(), y0.round(), y1.round());
            if x1 <= x0 || y1 <= y0 || c.a == 0 {
                return;
            }
            let t = target(c);
            v.push(RectInstance {
                pos: [x0, y0],
                size: [x1 - x0, y1 - y0],
                color: [t[0], t[1], t[2], c.a as f32 / 255.0],
            });
        };
        let gutter_fg = colors.gutter_foreground.unwrap_or(fg.with_alpha(128));
        let diff_added = colors
            .line_diff_added
            .unwrap_or(Rgba::rgb(0x6a, 0xb0, 0x5c));
        let diff_modified = colors
            .line_diff_modified
            .unwrap_or(Rgba::rgb(0xd8, 0x9a, 0x3c));
        let diff_deleted = colors
            .line_diff_deleted
            .unwrap_or(Rgba::rgb(0xd0, 0x55, 0x55));
        let mut arrows: Vec<RectInstance> = Vec::new();
        for (i, line) in frame.lines.iter().enumerate() {
            let top = g.tops[i] - frame.scroll_px.1;
            let row_h = g.line_height * line.height_scale;
            let line_font_px = g.font_px * line.height_scale;
            let bottom = top + row_h + line.extra_height_px;
            if bottom < 0.0 || top > h as f32 {
                continue;
            }
            if frame.fold_buttons && line.first_row {
                let show = match line.fold_button {
                    FoldButton::None => false,
                    FoldButton::Open => frame.fold_hover,
                    FoldButton::Folded => true,
                };
                if show {
                    let cx = g.gutter_w - g.fold_w / 2.0;
                    let cy = (top + bottom) / 2.0;
                    let half = (3.0 * scale).round().max(2.0);
                    let down = line.fold_button == FoldButton::Open;
                    arrow(&mut arrows, &raw, cx, cy, half, down, gutter_fg);
                }
            }
            if frame.gutter
                && line.first_row
                && let Some(mark) = line.diff_mark
            {
                // A thin bar at the gutter's left edge; removals are a
                // short tick on the boundary where the lines were.
                let (x0, x1) = (scale.round(), (3.0 * scale).round());
                let full = top + row_h;
                match mark {
                    DiffMark::Added => raw(&mut arrows, x0, top, x1, full, diff_added),
                    DiffMark::Modified => raw(&mut arrows, x0, top, x1, full, diff_modified),
                    DiffMark::DeletedAbove => {
                        let t = (2.0 * scale).round();
                        raw(
                            &mut arrows,
                            x0,
                            top - t / 2.0,
                            x1 + 2.0 * scale,
                            top + t / 2.0,
                            diff_deleted,
                        );
                    }
                    DiffMark::DeletedBelow => {
                        let t = (2.0 * scale).round();
                        raw(
                            &mut arrows,
                            x0,
                            full - t / 2.0,
                            x1 + 2.0 * scale,
                            full + t / 2.0,
                            diff_deleted,
                        );
                    }
                }
            }
            let sl = &self.lines[&keys[i]];
            let n = sl.boundaries.len() - 1;
            let rs = line.row_start;
            let re = rs + n;
            let ox = g.text_left + line.indent_px;
            // `c` is a column in the buffer line; clip it to this row.
            let bx = |c: usize| ox + sl.boundaries[c.clamp(rs, re) - rs];
            if line.highlighted {
                push(&mut under, 0.0, top, w as f32, bottom, hl_color);
            }
            for &c in &line.fold_markers {
                // A pill a little wider than the marker char, around the
                // baseline where the ellipsis dots sit.
                let (xa, xb) = (bx(c), bx(c + 1));
                let pad = ((xb - xa) * 0.18).round().max(1.0);
                marker_box(
                    &mut under,
                    &push,
                    (
                        xa - pad,
                        top + (row_h * 0.32).round(),
                        xb + pad,
                        bottom - (row_h * 0.12).round(),
                    ),
                    scale,
                    fg.with_alpha(0x40),
                );
            }
            for s in &line.spans {
                let (s0, s1) = (s.start.clamp(rs, re), s.end.clamp(rs, re));
                if s1 <= s0 {
                    continue;
                }
                if let Some(bg) = s.style.background {
                    push(&mut under, bx(s0), top, bx(s1), bottom, bg);
                }
                if s.style.font_style.underline {
                    let y = top + sl.baseline + (line_font_px * 0.1).round().max(1.0);
                    push(
                        &mut over,
                        bx(s0),
                        y,
                        bx(s1),
                        y + underline_h,
                        s.style.foreground,
                    );
                }
            }
            for &(a, b) in &line.thick_underlines {
                let (a, b) = (a.clamp(rs, re), b.clamp(rs, re));
                if b > a {
                    let y = top + sl.baseline + (line_font_px * 0.1).round().max(1.0);
                    push(&mut over, bx(a), y, bx(b), y + underline_h * 2.0, fg);
                }
            }
            for &(a, b) in &line.outlines {
                if b.min(re) <= a.max(rs) {
                    continue;
                }
                let (x0, x1) = (bx(a).round(), bx(b).round());
                let (y0, y1) = (top.round(), bottom.round());
                let t = underline_h;
                let c = outline_color;
                push(&mut over, x0, y0, x1, y0 + t, c);
                push(&mut over, x0, y1 - t, x1, y1, c);
                push(&mut over, x0, y0 + t, x0 + t, y1 - t, c);
                push(&mut over, x1 - t, y0 + t, x1, y1 - t, c);
            }
            for d in &line.decorations {
                let (a, b) = (d.range.0.clamp(rs, re), d.range.1.clamp(rs, re));
                let (x0, x1) = (bx(a), bx(b));
                match d.draw {
                    RegionDraw::FillOutline | RegionDraw::Fill => {
                        push(
                            &mut under,
                            x0,
                            top,
                            x1,
                            bottom,
                            d.color.with_alpha(DECO_FILL_ALPHA),
                        );
                    }
                    _ => {}
                }
                match d.draw {
                    RegionDraw::Fill => {}
                    RegionDraw::FillOutline | RegionDraw::Outline => {
                        let (y0, y1) = (top.round(), bottom.round());
                        let t = underline_h;
                        let c = d.color;
                        push(&mut over, x0, y0, x1, y0 + t, c);
                        push(&mut over, x0, y1 - t, x1, y1, c);
                        push(&mut over, x0, y0 + t, x0 + t, y1 - t, c);
                        push(&mut over, x1 - t, y0 + t, x1, y1 - t, c);
                    }
                    RegionDraw::SolidUnderline => {
                        let y = top + sl.baseline + (line_font_px * 0.1).round().max(1.0);
                        push(&mut over, x0, y, x1, y + underline_h, d.color);
                    }
                    RegionDraw::StippledUnderline => {
                        let y = top + sl.baseline + (line_font_px * 0.1).round().max(1.0);
                        let seg = (2.0 * scale).round().max(1.0);
                        let mut x = x0;
                        while x < x1 {
                            let e = (x + seg).min(x1);
                            push(&mut over, x, y, e, y + underline_h, d.color);
                            x = e + seg;
                        }
                    }
                    RegionDraw::SquigglyUnderline => {
                        // A zigzag of small rects under the baseline.
                        let y = top + sl.baseline + (line_font_px * 0.1).round().max(1.0);
                        let amp = scale.max(1.0);
                        let seg = (2.0 * scale).round().max(1.0);
                        let mut x = x0;
                        let mut k = 0;
                        while x < x1 {
                            let e = (x + seg).min(x1);
                            let (ya, yb) = if k % 2 == 0 {
                                (y, y + amp)
                            } else {
                                (y + amp, y)
                            };
                            push(&mut over, x, ya, e, yb + underline_h, d.color);
                            x = e;
                            k += 1;
                        }
                    }
                    RegionDraw::EmptyBox => {
                        // A one-cell outline box, inset vertically.
                        let (x1, y0, y1) = (
                            x0 + cell_w,
                            top + (row_h * 0.2).round(),
                            bottom - (row_h * 0.2).round(),
                        );
                        let t = underline_h;
                        let c = d.color;
                        push(&mut over, x0, y0, x1, y0 + t, c);
                        push(&mut over, x0, y1 - t, x1, y1, c);
                        push(&mut over, x0, y0 + t, x0 + t, y1 - t, c);
                        push(&mut over, x1 - t, y0 + t, x1, y1 - t, c);
                    }
                    RegionDraw::EmptyOverwrite => {
                        push(&mut over, x0, top, x0 + cell_w, bottom, d.color);
                    }
                }
            }
            if let Some((icon, c)) = line.gutter_icon {
                let cy = (top + bottom) / 2.0;
                let cx = (GUTTER_PAD * scale).round() + 3.0 * scale;
                gutter_icon(&mut over, &raw, icon, cx, cy, scale, c);
            }
            let eol_here = line.selection_eol && line.last_row;
            let mut tail_done = !eol_here;
            for &(a, b) in &line.selections {
                let (a, b) = (a.min(b), a.max(b));
                let mut x1 = bx(b);
                let reaches_end = b >= re;
                if eol_here && reaches_end {
                    x1 += cell_w;
                    tail_done = true;
                }
                if b.min(re) > a.max(rs) || (eol_here && reaches_end) {
                    push(&mut under, bx(a), top, x1, bottom, sel_color);
                }
            }
            if !tail_done {
                push(&mut under, bx(re), top, bx(re) + cell_w, bottom, sel_color);
            }
            // White space to mark: a faint centred dot for each space, a
            // dash stretched over the width of each tab.
            let mid = ((top + bottom) / 2.0).round();
            let dot = (1.5 * scale).round().max(1.0);
            let ws_color = fg.with_alpha(0x60);
            for &(a, b) in &line.white_space {
                let (a, b) = (a.min(b).max(rs), a.max(b).min(re));
                for (c, ch) in line
                    .text
                    .chars()
                    .enumerate()
                    .skip(a - rs)
                    .take(b.saturating_sub(a))
                {
                    let c = c + rs;
                    match ch {
                        ' ' => {
                            let cx = ((bx(c) + bx(c + 1)) / 2.0).round();
                            push(
                                &mut over,
                                cx - dot / 2.0,
                                mid - dot / 2.0,
                                cx - dot / 2.0 + dot,
                                mid - dot / 2.0 + dot,
                                ws_color,
                            );
                        }
                        '\t' => {
                            let inset = (cell_w * 0.2).round();
                            push(
                                &mut over,
                                bx(c) + inset,
                                mid,
                                bx(c + 1) - inset,
                                mid + underline_h,
                                ws_color,
                            );
                        }
                        _ => {}
                    }
                }
            }
            for &c in &line.carets {
                let x = bx(c).round();
                push(&mut over, x, top, x + caret_w, bottom, caret_color);
            }
        }
        if let Some(gc) = colors.gutter
            && frame.gutter
        {
            // Drawn last in the under-batch so it covers any selection spill.
            let t = self.target_color(gc);
            under.push(RectInstance {
                pos: [0.0, 0.0],
                size: [g.gutter_w, h as f32],
                color: [t[0], t[1], t[2], gc.a as f32 / 255.0],
            });
        }
        if let Some(m) = &frame.minimap {
            let left = w as f32 - m.width_px;
            if let Some(bg) = m.background {
                raw(&mut under, left, 0.0, w as f32, h as f32, bg);
            }
            let (vt, vh) = m.viewport;
            raw(&mut under, left, vt, w as f32, vt + vh, m.viewport_fill);
            let bh = ((m.row_px * 0.6).round()).max(1.0);
            for (i, row) in m.rows.iter().enumerate() {
                let y = m.top_px + i as f32 * m.row_px + ((m.row_px - bh) / 2.0).floor();
                if y + bh < 0.0 || y > h as f32 {
                    continue;
                }
                for &(a, b, c) in &row.runs {
                    let x0 = left + a as f32 * m.char_px;
                    let x1 = (left + b as f32 * m.char_px).min(w as f32);
                    raw(&mut over, x0, y, x1, y + bh, c.with_alpha(m.run_alpha));
                }
                for &(a, b, c) in &row.decos {
                    let x0 = left + a as f32 * m.char_px;
                    let x1 = (left + b as f32 * m.char_px).min(w as f32);
                    raw(&mut over, x0, y, x1, y + bh, c.with_alpha(m.run_alpha));
                }
            }
            let t = scale.round().max(1.0);
            let (x0, x1, y0, y1) = (left, w as f32, vt, vt + vh);
            let c = m.viewport_border;
            raw(&mut over, x0, y0, x1, y0 + t, c);
            raw(&mut over, x0, y1 - t, x1, y1, c);
            raw(&mut over, x0, y0, x0 + t, y1, c);
            raw(&mut over, x1 - t, y0, x1, y1, c);
        }
        if let Some(sb) = &frame.scrollbar {
            let (top, th) = sb.thumb;
            raw(&mut over, sb.x, top, sb.x + sb.width, top + th, sb.color);
        }
        if let Some(sb) = &frame.hscrollbar {
            let (left, tw) = sb.thumb;
            raw(&mut over, left, sb.y, left + tw, sb.y + sb.height, sb.color);
        }
        over.extend(arrows);
        self.slots[slot].n_under = under.len() as u32;
        self.slots[slot].n_over = over.len() as u32;
        under.extend(over);
        self.slots[slot].rects.upload(device, queue, (w, h), &under);

        // ---- text ----
        let pad = (GUTTER_PAD * scale).round();
        let mut areas: Vec<TextArea<'_>> = Vec::with_capacity(keys.len() * 2);
        let text_right = w as f32 - frame.minimap.as_ref().map_or(0.0, |m| m.width_px);
        let full = |left: f32, right: f32| TextBounds {
            left: left as i32,
            top: 0,
            right: right.ceil() as i32,
            bottom: h as i32,
        };
        for (i, key) in keys.iter().enumerate() {
            let top = g.tops[i] - frame.scroll_px.1;
            areas.push(TextArea {
                buffer: &self.lines[key].buffer,
                left: g.text_left + frame.lines[i].indent_px,
                top,
                scale: 1.0,
                bounds: full(g.gutter_w, text_right),
                default_color: to_glyphon(fg),
                custom_glyphs: &[],
            });
            if let Some(gk) = gutter_keys.get(i).copied().flatten() {
                let sl = &self.lines[&gk];
                let width = sl.boundaries.last().copied().unwrap_or(0.0);
                areas.push(TextArea {
                    buffer: &sl.buffer,
                    left: g.gutter_w - g.fold_w - pad - width,
                    top,
                    scale: 1.0,
                    bounds: full(0.0, g.gutter_w - g.fold_w),
                    default_color: to_glyphon(gutter_fg),
                    custom_glyphs: &[],
                });
            }
        }
        let sl = &mut self.slots[slot];
        if let Err(e) = sl.text_renderer.prepare(
            device,
            queue,
            &mut self.font_system,
            &mut self.atlas,
            &sl.viewport,
            areas,
            &mut self.swash,
        ) {
            eprintln!("hl-render: text prepare failed: {e}");
        }

        // ---- eviction ----
        let limit = (frame.lines.len() * 4).max(512);
        if self.lines.len() > limit {
            let gen_now = self.generation;
            self.lines.retain(|_, l| l.last_used + 1 >= gen_now);
        }
    }

    /// Draw the prepared frame into `pass`. The pass target must have the
    /// format passed to [`new`](Self::new). Draw order: backgrounds and
    /// selections, text, then underlines and carets.
    pub fn render(&self, pass: &mut wgpu::RenderPass<'_>) {
        self.render_slot(0, pass);
    }

    /// Draw the view prepared in `slot` (see
    /// [`prepare_slot`](Self::prepare_slot)); nothing if it was never
    /// prepared.
    pub fn render_slot(&self, slot: usize, pass: &mut wgpu::RenderPass<'_>) {
        let Some(s) = self.slots.get(slot) else {
            return;
        };
        s.rects.draw(pass, 0..s.n_under);
        if let Err(e) = s.text_renderer.render(&self.atlas, &s.viewport, pass) {
            eprintln!("hl-render: text render failed: {e}");
        }
        s.rects.draw(pass, s.n_under..s.n_under + s.n_over);
    }

    // ---- internals ----

    fn target_color(&self, c: Rgba) -> [f32; 3] {
        let f = c.to_f32();
        if self.srgb {
            let lin = |v: f32| {
                if v <= 0.04045 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            [lin(f[0]), lin(f[1]), lin(f[2])]
        } else {
            [f[0], f[1], f[2]]
        }
    }

    fn cell_width(&mut self, font: &FontConfig, scale: f32) -> f32 {
        let key = self.shape(font, scale, "0", &[], None);
        self.lines[&key].boundaries[1]
    }

    fn geometry(&mut self, frame: &TextViewFrame) -> Geometry {
        let scale = frame.scale_factor;
        let line_height = Self::line_height_px(&frame.font, scale);
        let font_px = frame.font.size_pt * scale;
        let fold_w = if frame.gutter && frame.fold_buttons {
            (FOLD_COLUMN * scale).round()
        } else {
            0.0
        };
        let gutter_w = if frame.gutter {
            let max = frame.lines.iter().map(|l| l.number + 1).max().unwrap_or(1);
            let min_digits = if frame.gutter_min_digits == 0 {
                MIN_GUTTER_DIGITS
            } else {
                frame.gutter_min_digits
            };
            let digits = max.to_string().len().max(min_digits);
            let cell = self.cell_width(&frame.font, scale);
            (cell * digits as f32 + 2.0 * (GUTTER_PAD * scale).round()).ceil() + fold_w
        } else {
            0.0
        };
        Geometry {
            line_height,
            font_px,
            gutter_w,
            fold_w,
            text_left: gutter_w + (TEXT_PAD * scale).round() - frame.scroll_px.0,
            tops: frame.row_tops(),
        }
    }

    /// Shape a row of `frame`. Spans and selections are given in buffer-line
    /// columns and are shifted to the row's text here.
    fn shape_frame_line(&mut self, frame: &TextViewFrame, line: &FrameLine) -> u64 {
        let rs = line.row_start;
        let n = line.row_len();
        let spans: Cow<'_, [StyledSpan]> = if rs == 0 {
            Cow::Borrowed(&line.spans)
        } else {
            Cow::Owned(
                line.spans
                    .iter()
                    .filter(|s| s.end > rs && s.start < rs + n)
                    .map(|s| StyledSpan {
                        start: s.start.saturating_sub(rs),
                        end: s.end - rs,
                        style: s.style,
                    })
                    .collect(),
            )
        };
        let sels: Cow<'_, [(usize, usize)]> = if rs == 0 {
            Cow::Borrowed(&line.selections)
        } else {
            Cow::Owned(
                line.selections
                    .iter()
                    .map(|&(a, b)| (a.min(b), a.max(b)))
                    .filter(|&(a, b)| b > rs && a < rs + n)
                    .map(|(a, b)| (a.saturating_sub(rs), b - rs))
                    .collect(),
            )
        };
        let sel = frame
            .colors
            .selection_foreground
            .filter(|_| !sels.is_empty())
            .map(|c| (c, &*sels));
        self.shape(&frame.font, frame.scale_factor, &line.text, &spans, sel)
    }

    /// Shape (or fetch from cache) one line; returns its cache key.
    fn shape(
        &mut self,
        font: &FontConfig,
        scale: f32,
        text: &str,
        spans: &[StyledSpan],
        sel: Option<(Rgba, &[(usize, usize)])>,
    ) -> u64 {
        let mut h = DefaultHasher::new();
        font.family.hash(&mut h);
        font.size_pt.to_bits().hash(&mut h);
        font.line_height.to_bits().hash(&mut h);
        scale.to_bits().hash(&mut h);
        text.hash(&mut h);
        for s in spans {
            (s.start, s.end, s.style).hash(&mut h);
        }
        if let Some((c, ranges)) = sel {
            c.hash(&mut h);
            ranges.hash(&mut h);
        }
        let key = h.finish();
        if let Some(l) = self.lines.get_mut(&key) {
            l.last_used = self.generation;
            self.stats.hits += 1;
            return key;
        }
        self.stats.misses += 1;

        let font_px = font.size_pt * scale;
        let line_h = Self::line_height_px(font, scale);
        // A line's height follows the largest font scale of its spans; the
        // buffer's default metrics use that scale and smaller runs override
        // theirs per run.
        let height_scale = spans
            .iter()
            .map(|s| s.style.font_scale)
            .fold(1.0f32, f32::max)
            .max(1.0);
        let metrics = Metrics::new(font_px * height_scale, line_h * height_scale);
        let mut buffer = Buffer::new(&mut self.font_system, metrics);
        buffer.set_wrap(Wrap::None);
        buffer.set_tab_width(TAB_WIDTH);

        let family_name = font.family.clone().or_else(|| self.default_family.clone());
        let family = match &family_name {
            Some(n) => Family::Name(n),
            None => Family::Monospace,
        };
        let base = Attrs::new().family(family);
        let styles = char_styles(text, spans, sel);
        let mut runs: Vec<(&str, Attrs<'_>)> = Vec::new();
        let mut start = 0;
        let mut iter = text.char_indices().zip(styles.iter()).peekable();
        while let Some((_, st)) = iter.next() {
            let end = match iter.peek() {
                Some((_, nst)) if *nst == st => continue,
                Some(((nbi, _), _)) => *nbi,
                None => text.len(),
            };
            let mut a = base.clone();
            if let Some(c) = st.fg {
                a = a.color(to_glyphon(c));
            }
            if st.bold {
                a = a.weight(Weight::BOLD);
            }
            if st.italic {
                a = a.style(GStyle::Italic);
            }
            if (st.scale - height_scale).abs() > f32::EPSILON {
                a = a.metrics(Metrics::new(font_px * st.scale, line_h * st.scale));
            }
            runs.push((&text[start..end], a));
            start = end;
        }
        buffer.set_rich_text(runs, &base, Shaping::Advanced, None);
        buffer.shape_until_scroll(&mut self.font_system, false);

        let (boundaries, baseline) = boundaries(&buffer, text);
        self.lines.insert(
            key,
            ShapedLine {
                buffer,
                boundaries,
                baseline,
                last_used: self.generation,
            },
        );
        key
    }
}

type Push<'a> = dyn Fn(&mut Vec<RectInstance>, f32, f32, f32, f32, Rgba) + 'a;

/// A triangle arrow made of 1px strips: pointing down (open) or right
/// (folded), centred on `(cx, cy)` with half-size `half`.
fn arrow(
    out: &mut Vec<RectInstance>,
    raw: &Push<'_>,
    cx: f32,
    cy: f32,
    half: f32,
    down: bool,
    c: Rgba,
) {
    let n = half as i32;
    for k in 0..=n {
        let span = (n - k) as f32;
        let off = k as f32 - half / 2.0;
        if down {
            raw(out, cx - span, cy + off, cx + span + 1.0, cy + off + 1.0, c);
        } else {
            raw(out, cx + off, cy - span, cx + off + 1.0, cy + span + 1.0, c);
        }
    }
}

/// A rounded box (corners cut in two steps) for fold markers.
fn marker_box(
    out: &mut Vec<RectInstance>,
    push: &Push<'_>,
    (x0, y0, x1, y1): (f32, f32, f32, f32),
    scale: f32,
    c: Rgba,
) {
    let r = (2.0 * scale).round().max(1.0);
    push(out, x0 + r, y0, x1 - r, y1, c);
    push(
        out,
        x0 + r / 2.0,
        y0 + r / 2.0,
        x1 - r / 2.0,
        y1 - r / 2.0,
        c,
    );
    push(out, x0, y0 + r, x1, y1 - r, c);
}

/// A plugin region's gutter icon, centred on `(cx, cy)` with half-size
/// `half = 3 * scale`: a filled dot, a ring, a bookmark ribbon (a filled box
/// with a notch at the bottom), a cross (a plus sign) or an arrow.
fn gutter_icon(
    out: &mut Vec<RectInstance>,
    raw: &Push<'_>,
    icon: GutterIcon,
    cx: f32,
    cy: f32,
    scale: f32,
    c: Rgba,
) {
    let half = (3.0 * scale).round().max(2.0);
    let t = scale.round().max(1.0);
    let (x0, x1) = (cx - half, cx + half + 1.0);
    let (y0, y1) = (cy - half, cy + half + 1.0);
    match icon {
        GutterIcon::Dot => raw(out, x0, y0, x1, y1, c),
        GutterIcon::Circle => {
            raw(out, x0, y0, x1, y0 + t, c);
            raw(out, x0, y1 - t, x1, y1, c);
            raw(out, x0, y0 + t, x0 + t, y1 - t, c);
            raw(out, x1 - t, y0 + t, x1, y1 - t, c);
        }
        GutterIcon::Bookmark => {
            // Filled box, with the bottom third split around a notch.
            let ny = y0 + 2.0 * (y1 - y0) / 3.0;
            raw(out, x0, y0, x1, ny, c);
            raw(out, x0, ny, (x0 + x1) / 2.0 - t / 2.0, y1, c);
            raw(out, (x0 + x1) / 2.0 + t / 2.0, ny, x1, y1, c);
        }
        GutterIcon::Cross => {
            raw(out, cx - t / 2.0, y0, cx + t / 2.0 + 1.0, y1, c);
            raw(out, x0, cy - t / 2.0, x1, cy + t / 2.0 + 1.0, c);
        }
        GutterIcon::Arrow => {
            // A right-pointing triangle from horizontal strips, widest in
            // the middle row.
            let half_h = (y1 - y0) / 2.0;
            let mut ya = y0;
            while ya < y1 {
                let yb = (ya + t).min(y1);
                let off = ((ya + yb) / 2.0 - (y0 + half_h)).abs();
                let frac = (1.0 - off / half_h).clamp(0.0, 1.0);
                let xb = (x0 + (x1 - x0) * frac).max(x0 + t);
                raw(out, x0, ya, xb, yb, c);
                ya = yb;
            }
        }
    }
}

fn to_glyphon(c: Rgba) -> Color {
    Color::rgba(c.r, c.g, c.b, c.a)
}

/// Per-character style resolved from spans and selection overrides.
fn char_styles(
    text: &str,
    spans: &[StyledSpan],
    sel: Option<(Rgba, &[(usize, usize)])>,
) -> Vec<CharStyle> {
    let n = text.chars().count();
    let mut out = vec![CharStyle::default(); n];
    for s in spans {
        for c in out.iter_mut().take(s.end.min(n)).skip(s.start) {
            *c = CharStyle {
                fg: Some(s.style.foreground),
                bold: s.style.font_style.bold,
                italic: s.style.font_style.italic,
                scale: s.style.font_scale,
            };
        }
    }
    if let Some((color, ranges)) = sel {
        for &(a, b) in ranges {
            let (a, b) = (a.min(b), a.max(b).min(n));
            for c in out.iter_mut().take(b).skip(a) {
                c.fg = Some(color);
            }
        }
    }
    out
}

/// Character-boundary x offsets and baseline from a shaped single-line buffer.
fn boundaries(buffer: &Buffer, text: &str) -> (Vec<f32>, f32) {
    let n = text.chars().count();
    let mut b = vec![f32::NAN; n + 1];
    // byte offset -> char index
    let mut char_of_byte = vec![0usize; text.len() + 1];
    for (ci, (bi, c)) in text.char_indices().enumerate() {
        for k in 0..c.len_utf8() {
            char_of_byte[bi + k] = ci;
        }
    }
    char_of_byte[text.len()] = n;
    let mut baseline = 0.0;
    let mut end_x: f32 = 0.0;
    let mut first = true;
    for run in buffer.layout_runs() {
        if first {
            baseline = run.line_y - run.line_top;
            first = false;
        }
        for g in run.glyphs {
            let c0 = char_of_byte[g.start.min(text.len())];
            let c1 = char_of_byte[g.end.min(text.len())].max(c0 + 1).min(n);
            if c1 <= c0 {
                continue;
            }
            let count = (c1 - c0) as f32;
            for k in 0..(c1 - c0) {
                if b[c0 + k].is_nan() {
                    b[c0 + k] = g.x + g.w * k as f32 / count;
                }
            }
            end_x = end_x.max(g.x + g.w);
        }
    }
    b[n] = end_x;
    // Forward-fill any characters that produced no glyph.
    let mut last = 0.0;
    for v in b.iter_mut() {
        if v.is_nan() {
            *v = last;
        } else {
            last = *v;
        }
    }
    (b, baseline)
}
