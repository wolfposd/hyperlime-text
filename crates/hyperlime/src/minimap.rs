//! The minimap: geometry, scroll mapping and frame building.
//!
//! The minimap draws every *displayed* buffer line as a row of tiny coloured
//! blocks (one rectangle per styled run of non-blank characters, no text
//! shaping). Folded lines are hidden like in the editor. With word wrap on it
//! still shows buffer lines, not wrapped rows, so the viewport box covers as
//! many lines as the editor shows (not rows).
//!
//! # Scrolling
//!
//! When the lines are taller than the view (`total * row_px > height`) the
//! minimap scrolls itself, proportionally to the editor: at the top of the
//! document it shows its first line at the top, at the bottom its last line at
//! the bottom ([`Layout::offset_px`]). The viewport box sits where the
//! editor's visible lines are within that. Clicking or dragging centres the
//! editor on the clicked line ([`Layout::top_for_y`]).
//!
//! Colours come from spans the highlight worker already delivered
//! (unhighlighted lines are drawn in the plain foreground); the minimap never
//! asks the worker for anything.

use hl_buffer::Buffer;
use hl_render::{MinimapFrame, MinimapRow};
use hl_style::{Rgba, StyledSpan, ViewColors};
use hl_view::FoldIndex;

/// Width of the minimap in logical pixels.
pub const WIDTH: f32 = 90.0;
/// Width of one character column in logical pixels.
const CHAR: f32 = 1.0;
/// Pitch of one line in logical pixels.
const ROW: f32 = 2.0;

/// Pixel sizes of the minimap at a device scale.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Geometry {
    /// Column width.
    pub width_px: f32,
    /// One character column.
    pub char_px: f32,
    /// One line.
    pub row_px: f32,
}

impl Geometry {
    /// The geometry at `scale` (physical pixels per logical pixel).
    pub fn new(scale: f32) -> Self {
        Self {
            width_px: (WIDTH * scale).round(),
            char_px: (CHAR * scale).round().max(1.0),
            row_px: (ROW * scale).round().max(2.0),
        }
    }

    /// Number of character columns shown.
    pub fn columns(&self) -> usize {
        (self.width_px / self.char_px) as usize
    }
}

/// Where the minimap's content and the viewport box are for one editor
/// position. All values in physical pixels, y relative to the view top.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Layout {
    /// Sizes.
    pub geom: Geometry,
    /// Number of displayed (visible) lines.
    pub total: usize,
    /// Height of the view.
    pub height_px: f32,
    /// How far the minimap content is scrolled up.
    pub offset_px: f32,
    /// Top of the viewport box.
    pub viewport_top: f32,
    /// Height of the viewport box.
    pub viewport_h: f32,
    /// Displayed lines the editor shows.
    pub view_lines: f32,
}

impl Layout {
    /// Lay out for `total` displayed lines when the editor's top is at
    /// displayed line `top` (fractional) and shows `view_lines` of them.
    pub fn new(geom: Geometry, total: usize, top: f32, view_lines: f32, height_px: f32) -> Self {
        let content = total as f32 * geom.row_px;
        let max_top = (total as f32 - view_lines).max(0.0);
        let f = if max_top > 0.0 {
            (top / max_top).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let offset_px = f * (content - height_px).max(0.0);
        Self {
            geom,
            total,
            height_px,
            offset_px,
            viewport_top: top * geom.row_px - offset_px,
            viewport_h: (view_lines * geom.row_px).max(2.0),
            view_lines,
        }
    }

    /// The displayed line (fractional) at view y `y`.
    pub fn line_at_y(&self, y: f32) -> f32 {
        (y + self.offset_px) / self.geom.row_px
    }

    /// The editor top (displayed line, fractional) that centres the viewport
    /// on view y `y`; never before the first line.
    pub fn top_for_y(&self, y: f32) -> f32 {
        let max = (self.total as f32 - 1.0).max(0.0);
        (self.line_at_y(y).clamp(0.0, max) - self.view_lines / 2.0).max(0.0)
    }

    /// Range of displayed lines overlapping the view.
    pub fn visible_range(&self) -> std::ops::Range<usize> {
        let first = (self.offset_px / self.geom.row_px).floor().max(0.0) as usize;
        let last = ((self.offset_px + self.height_px) / self.geom.row_px).ceil() as usize + 1;
        first.min(self.total)..last.min(self.total)
    }
}

/// Coloured runs of non-blank characters of `text` in columns (tabs advance
/// to `tab`-column stops), at most `max_cols` columns.
pub fn runs_of(
    text: &str,
    spans: &[StyledSpan],
    fg: Rgba,
    tab: usize,
    max_cols: usize,
) -> Vec<(u32, u32, Rgba)> {
    let tab = tab.max(1);
    let mut out: Vec<(u32, u32, Rgba)> = Vec::new();
    let mut col = 0usize;
    let mut si = 0usize;
    for (i, c) in text.chars().enumerate() {
        if col >= max_cols {
            break;
        }
        let w = if c == '\t' { tab - col % tab } else { 1 };
        if !c.is_whitespace() {
            while si < spans.len() && spans[si].end <= i {
                si += 1;
            }
            let color = spans
                .get(si)
                .filter(|s| s.start <= i)
                .map_or(fg, |s| s.style.foreground);
            match out.last_mut() {
                Some(last) if last.1 as usize == col && last.2 == color => last.1 += 1,
                _ => out.push((col as u32, col as u32 + 1, color)),
            }
        }
        col += w;
    }
    out
}

/// The minimap column range `(start, end)` of the char range `[a, b)` of
/// `text`, with tabs advancing to `tab` stops and both ends capped at
/// `max_cols`. An empty range takes one column at `a`. `None` when the
/// range starts past the shown columns.
fn cols_of_range(
    text: &str,
    a: usize,
    b: usize,
    tab: usize,
    max_cols: usize,
) -> Option<(u32, u32)> {
    let tab = tab.max(1);
    let chars: Vec<char> = text.chars().collect();
    let n = chars.len();
    let (a, b) = (a.min(n), b.min(n));
    if a > b {
        return None;
    }
    // Column of every char boundary; a tab advances to the next tab stop.
    let mut cols = Vec::with_capacity(n + 1);
    let mut col = 0usize;
    cols.push(col);
    for c in &chars {
        col += if *c == '\t' { tab - col % tab } else { 1 };
        cols.push(col);
    }
    let end = if b == a { a + 1 } else { b };
    let start_col = cols[a].min(max_cols);
    let end_col = cols.get(end).copied().unwrap_or(col).min(max_cols);
    (end_col > start_col).then_some((start_col as u32, end_col as u32))
}

/// Build the minimap frame for `layout`. `spans(line)` returns the cached
/// styled spans of a buffer line (empty if not highlighted yet);
/// `decos` are plugin regions (`view.add_regions`, already filtered of
/// `HIDE_ON_MINIMAP`) drawn as coloured blocks over the text runs.
pub fn build<'a>(
    buf: &Buffer,
    idx: &FoldIndex,
    layout: &Layout,
    colors: &ViewColors,
    tab: usize,
    spans: impl Fn(usize) -> &'a [StyledSpan],
    decos: &[(hl_text::Region, Rgba)],
) -> MinimapFrame {
    let geom = layout.geom;
    let range = layout.visible_range();
    let first = range.start;
    let rows = range
        .map(|v| {
            let l = idx.line_at_visible(v);
            let lr = buf.line_region(l);
            let text = buf.substr(lr);
            let mut row_decos = Vec::new();
            for (r, c) in decos {
                if r.end() < lr.a || r.begin() > lr.b {
                    continue;
                }
                let a = r.begin().saturating_sub(lr.a);
                let b = r.end().saturating_sub(lr.a);
                if let Some((c0, c1)) = cols_of_range(&text, a, b, tab, geom.columns())
                    && c1 > c0
                {
                    row_decos.push((c0, c1, *c));
                }
            }
            MinimapRow {
                runs: runs_of(&text, spans(l), colors.foreground, tab, geom.columns()),
                decos: row_decos,
            }
        })
        .collect();
    let fg = colors.foreground;
    MinimapFrame {
        width_px: geom.width_px,
        char_px: geom.char_px,
        row_px: geom.row_px,
        top_px: first as f32 * geom.row_px - layout.offset_px,
        rows,
        viewport: (layout.viewport_top, layout.viewport_h),
        background: Some(colors.background),
        viewport_fill: fg.with_alpha(0x1c),
        viewport_border: fg.with_alpha(0x40),
        run_alpha: 0xa0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hl_style::{FontStyle, Style};

    fn g() -> Geometry {
        Geometry::new(1.0)
    }

    #[test]
    fn short_documents_do_not_scroll() {
        let l = Layout::new(g(), 10, 2.0, 5.0, 400.0);
        assert_eq!(l.offset_px, 0.0);
        assert_eq!(l.viewport_top, 4.0);
        assert_eq!(l.viewport_h, 10.0);
        assert_eq!(l.visible_range(), 0..10);
    }

    #[test]
    fn long_documents_scroll_proportionally() {
        // 1000 lines * 2px = 2000px content in a 400px view; the editor
        // shows 20 lines.
        let top = Layout::new(g(), 1000, 0.0, 20.0, 400.0);
        assert_eq!(top.offset_px, 0.0);
        assert_eq!(top.viewport_top, 0.0);
        let bottom = Layout::new(g(), 1000, 980.0, 20.0, 400.0);
        assert_eq!(bottom.offset_px, 1600.0);
        // The last line is at the bottom edge of the view.
        assert_eq!(1000.0 * 2.0 - bottom.offset_px, 400.0);
        assert_eq!(bottom.viewport_top + bottom.viewport_h, 400.0);
        let mid = Layout::new(g(), 1000, 490.0, 20.0, 400.0);
        assert_eq!(mid.offset_px, 800.0);
        assert!(mid.viewport_top > 0.0 && mid.viewport_top < 400.0);
        let r = mid.visible_range();
        assert_eq!(r.start, 400);
        assert!(r.end >= 600 && r.end <= 602);
    }

    #[test]
    fn click_centres_the_viewport() {
        let l = Layout::new(g(), 1000, 490.0, 20.0, 400.0);
        // The viewport's own centre maps back to the current top.
        let centre = l.viewport_top + l.viewport_h / 2.0;
        assert!((l.top_for_y(centre) - 490.0).abs() < 0.01);
        assert_eq!(l.top_for_y(-l.offset_px), 0.0);
        let short = Layout::new(g(), 10, 0.0, 5.0, 400.0);
        assert_eq!(short.top_for_y(8.0), 0.0 + (4.0f32 - 2.5).max(0.0));
    }

    #[test]
    fn runs_merge_by_colour_and_skip_blanks() {
        let red = Rgba::rgb(200, 0, 0);
        let fg = Rgba::rgb(10, 10, 10);
        let span = StyledSpan {
            start: 0,
            end: 2,
            style: Style {
                foreground: red,
                background: None,
                font_style: FontStyle::default(),
                ..Style::default()
            },
        };
        let r = runs_of("ab cd", &[span], fg, 4, 100);
        assert_eq!(r, vec![(0, 2, red), (3, 5, fg)]);
        let r = runs_of("\tx", &[], fg, 4, 100);
        assert_eq!(r, vec![(4, 5, fg)]);
        assert_eq!(runs_of("abcdef", &[], fg, 4, 3), vec![(0, 3, fg)]);
    }

    #[test]
    fn build_skips_folded_lines() {
        let buf = Buffer::from_str("a\n  b\n  c\nd\n");
        let mut folds = hl_view::Folds::new();
        folds.fold([hl_text::Region::new(1, 9)]);
        let idx = FoldIndex::new(&buf, &folds);
        let layout = Layout::new(g(), idx.visible_count(5), 0.0, 3.0, 100.0);
        let colors = ViewColors::default();
        let f = build(&buf, &idx, &layout, &colors, 4, |_| &[], &[]);
        // Displayed lines: "a", "d", "" (the empty last line).
        assert_eq!(f.rows.len(), 3);
        assert_eq!(f.rows[0].runs.len(), 1);
        assert_eq!(f.rows[1].runs.len(), 1);
        assert!(f.rows[2].runs.is_empty());
        assert_eq!(f.top_px, 0.0);
    }

    #[test]
    fn plugin_regions_become_minimap_blocks() {
        let buf = Buffer::from_str("ab\tcd\nef\n");
        let idx = FoldIndex::new(&buf, &hl_view::Folds::new());
        let layout = Layout::new(g(), 3, 0.0, 3.0, 100.0);
        let colors = ViewColors::default();
        let red = Rgba::rgb(200, 0, 0);
        // "ab\t" is columns 0..4 (the tab at column 2 advances to 4).
        let f = build(
            &buf,
            &idx,
            &layout,
            &colors,
            4,
            |_| &[],
            &[(hl_text::Region::new(0, 3), red)],
        );
        assert_eq!(f.rows[0].decos, vec![(0, 4, red)]);
        assert!(f.rows[1].decos.is_empty() && f.rows[2].decos.is_empty());
        // An empty region takes one column (char 3 is "c", at column 4);
        // one past the end takes none.
        let f = build(
            &buf,
            &idx,
            &layout,
            &colors,
            4,
            |_| &[],
            &[(hl_text::Region::new(3, 3), red)],
        );
        assert_eq!(f.rows[0].decos, vec![(4, 5, red)]);
        let f = build(
            &buf,
            &idx,
            &layout,
            &colors,
            4,
            |_| &[],
            &[(hl_text::Region::new(9, 9), red)],
        );
        assert!(f.rows.iter().all(|r| r.decos.is_empty()));
        // A region past the shown width is clipped to the minimap columns.
        let long = Buffer::from_str(&"x".repeat(100));
        let idx = FoldIndex::new(&long, &hl_view::Folds::new());
        let layout = Layout::new(g(), 1, 0.0, 1.0, 100.0);
        let f = build(
            &long,
            &idx,
            &layout,
            &colors,
            4,
            |_| &[],
            &[(hl_text::Region::new(0, 100), red)],
        );
        assert_eq!(f.rows[0].decos, vec![(0, 90, red)]);
    }
}
