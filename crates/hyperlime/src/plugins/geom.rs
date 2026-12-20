//! Layout geometry for the plugin API (`view.*` viewport methods), in
//! device-independent pixels (DIPs), as the Sublime API uses.
//!
//! Coordinates: *layout* coordinates cover the whole document — `(0, 0)` is
//! the top-left corner of the gutter; the text starts at
//! `gutter + TEXT_PAD`. The *viewport position* is the scroll offset in layout
//! DIPs; *window* coordinates are layout minus viewport position plus the
//! view's origin in the window.
//!
//! Without a text measurer (headless windows, or a view whose window has no
//! frame yet) the monospace cell width is approximated as `0.6 * em` — the
//! same factor `hl-render` uses for caret width — and a viewport of unknown
//! height falls back to `viewport_lines * line_height` rows (see
//! [`viewport_extent`]). Vertical positions are always exact:
//! `visible row * line height`.

use hl_render::FontConfig;
use hl_text::Region;
use serde_json::{Value, json};

use crate::document::Document;
use crate::phantoms::PhantomExtras;

/// Horizontal padding between gutter and text, in DIPs (as `hl-render`).
const TEXT_PAD: f32 = 4.0;
/// Gutter padding, in DIPs (as `hl-render`).
const GUTTER_PAD: f32 = 8.0;
/// Minimum line-number digits reserved in the gutter (as `hl-render`).
const MIN_GUTTER_DIGITS: usize = 3;
/// Width of the fold-arrow column in the gutter, in DIPs (as `hl-render`).
const FOLD_COLUMN: f32 = 14.0;
/// Monospace advance width as a fraction of one em.
const CELL_EM: f32 = 0.6;
/// Lines shown around a `view.show` region when `show_surrounds` is set.
const SHOW_SURROUNDS_LINES: usize = 2;

/// The window-side layout state of one document's view. Sizes are physical
/// pixels where noted; the API converts to DIPs with `scale`.
#[derive(Clone, Debug)]
pub struct ViewGeom {
    /// Font selection.
    pub font: FontConfig,
    /// Device pixel ratio.
    pub scale: f32,
    /// The document's scroll offset `(x, y)` in physical pixels.
    pub scroll_px: (f32, f32),
    /// The editor's size in physical pixels; `(0, 0)` when the window has no
    /// layout yet.
    pub size_px: (u32, u32),
    /// The editor's origin in the window, in physical pixels.
    pub origin_px: (f32, f32),
    /// Line numbers are shown in the gutter.
    pub gutter: bool,
    /// Fold arrows are shown in the gutter.
    pub fold_buttons: bool,
    /// Extra vertical space reserved below visible rows (phantoms), per
    /// visible row, in physical pixels.
    pub extras: PhantomExtras,
}

impl ViewGeom {
    /// Line height in DIPs: the physical line height (rounded by the
    /// renderer) divided by the scale factor, so that layout coordinates and
    /// the scroll offset (`scroll_px / scale`) share one unit.
    pub fn line_height(&self) -> f32 {
        self.line_height_px() / self.scale
    }

    /// One em in DIPs (the font size in points, as in Sublime).
    pub fn em_width(&self) -> f32 {
        self.font.size_pt
    }

    /// Line height in physical pixels (the unit of `scroll_px`).
    pub fn line_height_px(&self) -> f32 {
        crate::frame::line_height(&self.font, self.scale)
    }

    /// Monospace cell width in DIPs.
    pub fn cell(&self) -> f32 {
        self.em_width() * CELL_EM
    }

    /// Gutter width in DIPs (`0.0` without line numbers).
    pub fn gutter_dip(&self, line_count: usize) -> f32 {
        if !self.gutter {
            return 0.0;
        }
        let digits = line_count.to_string().len().max(MIN_GUTTER_DIGITS);
        let fold = if self.fold_buttons { FOLD_COLUMN } else { 0.0 };
        self.cell() * digits as f32 + 2.0 * GUTTER_PAD + fold
    }
}

/// The geometry of `doc` without its window: default font (the window's when
/// it measured the document once), no scroll, no size. Used for API reads
/// made while the editor waits in `on_query_context`, where only the document
/// is at hand.
pub fn headless_geom(doc: &Document) -> ViewGeom {
    let font = doc
        .layout_env()
        .map_or_else(FontConfig::default, |e| e.font.clone());
    // Phantom heights need a width; without a window, approximate the text
    // width as 80 columns of the monospace cell.
    let mut m = hl_ui::MonoMeasure;
    let width = font.size_pt * CELL_EM * 80.0;
    let extras = doc.phantom_extras_ref(width, &font, 1.0, &mut m);
    ViewGeom {
        font,
        scale: 1.0,
        scroll_px: (0.0, 0.0),
        size_px: (0, 0),
        origin_px: (0.0, 0.0),
        gutter: doc.show_gutter(),
        fold_buttons: doc.fold_buttons(),
        extras,
    }
}

/// Layout x (DIP) of the char boundary at `pt`.
fn layout_x(doc: &Document, g: &ViewGeom, pt: usize) -> f32 {
    let buf = doc.view().buffer();
    let tab = doc.view().settings().tab_size;
    g.gutter_dip(buf.line_count()) + TEXT_PAD + hl_view::visual_col(buf, tab, pt) as f32 * g.cell()
}

/// The width of the whole layout in DIPs.
fn layout_width_dip(doc: &Document, g: &ViewGeom) -> f32 {
    let buf = doc.view().buffer();
    let tab = doc.view().settings().tab_size;
    let mut cols = 0usize;
    for l in 0..buf.line_count() {
        cols = cols.max(hl_view::visual_col(buf, tab, buf.line_region(l).b));
    }
    g.gutter_dip(buf.line_count()) + TEXT_PAD + cols as f32 * g.cell()
}

/// `(x, y)` in layout DIPs of the char boundary at `pt`.
pub fn text_to_layout(doc: &Document, g: &ViewGeom, pt: usize) -> (f32, f32) {
    let buf = doc.view().buffer();
    let pt = pt.min(buf.len());
    let idx = doc.view().fold_index();
    let row = idx.visible_index(buf.line_of(pt));
    let lh = g.line_height();
    (layout_x(doc, g, pt), g.extras.top_of(row, lh))
}

/// The char boundary nearest to layout `(x, y)` (DIPs).
pub fn layout_to_text(doc: &Document, g: &ViewGeom, xy: (f32, f32)) -> usize {
    let buf = doc.view().buffer();
    let n = buf.line_count();
    let idx = doc.view().fold_index();
    let nvis = idx.visible_count(n);
    let lh = g.line_height();
    let row = g.extras.row_at_y(xy.1.max(0.0), lh, nvis);
    let line = idx.line_at_visible(row);
    let col = ((xy.0 - g.gutter_dip(n) - TEXT_PAD) / g.cell())
        .round()
        .max(0.0) as usize;
    doc.view().display_line(line).pos_of(col)
}

/// The viewport offset `(x, y)` in layout DIPs.
pub fn viewport_position(g: &ViewGeom) -> (f32, f32) {
    (g.scroll_px.0 / g.scale, g.scroll_px.1 / g.scale)
}

/// The region of the buffer currently visible. Without a frame height, the
/// `viewport_lines` setting decides how many rows are visible.
pub fn visible_region(doc: &Document, g: &ViewGeom) -> Region {
    let buf = doc.view().buffer();
    let idx = doc.view().fold_index();
    let nvis = idx.visible_count(buf.line_count()).max(1);
    let lh = g.line_height_px();
    let h = g.size_px.1 as f32;
    let first = g.extras.row_at_y(g.scroll_px.1.max(0.0), lh, nvis);
    let rows = if h > 0.0 {
        let mut acc = 0.0f32;
        let mut rows = 0;
        while first + rows < nvis && acc < h {
            acc += g.extras.height_of(first + rows, lh);
            rows += 1;
        }
        rows + 1
    } else {
        doc.view().settings().viewport_lines.max(1)
    };
    let last = (first + rows).min(nvis);
    Region::new(
        buf.line_region(idx.line_at_visible(first)).a,
        buf.full_line_region(idx.line_at_visible(last - 1)).b,
    )
}

/// The size of the visible text area in DIPs. Without a frame, the height is
/// `viewport_lines * line_height` and the width `0.0` (unknown).
///
/// The width is in the units HTML boxes are drawn in: a zoom (`font.zoom`)
/// makes their `px` sizes larger, so the same room holds fewer of them. A
/// plugin that fits text to the width (MarkdownGlance sizes a table in
/// monospace columns from it) then still fits when the editor is zoomed. The
/// height stays in plain DIPs, like the layout extent and scroll offset it is
/// compared with.
pub fn viewport_extent(doc: &Document, g: &ViewGeom) -> (f32, f32) {
    if g.size_px.0 > 0 && g.size_px.1 > 0 {
        let area = doc.text_area(g.size_px, g.scale);
        (
            area.0 as f32 / (g.scale * g.font.zoom.max(0.1)),
            area.1 as f32 / g.scale,
        )
    } else {
        (
            0.0,
            doc.view().settings().viewport_lines.max(1) as f32 * g.line_height(),
        )
    }
}

/// The size of the whole layout in DIPs.
pub fn layout_extent(doc: &Document, g: &ViewGeom) -> (f32, f32) {
    let buf = doc.view().buffer();
    let nvis = doc.view().fold_index().visible_count(buf.line_count());
    let h = g.extras.total(g.line_height(), nvis);
    (layout_width_dip(doc, g), h)
}

/// `(x, y)` in window DIPs of the char boundary at `pt`.
pub fn text_to_window(doc: &Document, g: &ViewGeom, pt: usize) -> (f32, f32) {
    let (tx, ty) = text_to_layout(doc, g, pt);
    let (vx, vy) = viewport_position(g);
    (
        tx - vx + g.origin_px.0 / g.scale,
        ty - vy + g.origin_px.1 / g.scale,
    )
}

/// The char boundary nearest to window `(x, y)` (DIPs).
pub fn window_to_text(doc: &Document, g: &ViewGeom, xy: (f32, f32)) -> usize {
    let (vx, vy) = viewport_position(g);
    layout_to_text(
        doc,
        g,
        (
            xy.0 + vx - g.origin_px.0 / g.scale,
            xy.1 + vy - g.origin_px.1 / g.scale,
        ),
    )
}

/// Clamp a viewport position in DIPs to the document; returns physical px.
pub fn clamp_viewport_scroll(doc: &Document, g: &ViewGeom, xy: (f32, f32)) -> (f32, f32) {
    let buf = doc.view().buffer();
    let nvis = doc.view().fold_index().visible_count(buf.line_count());
    let lh = g.line_height_px();
    let h = g.size_px.1 as f32;
    let x = xy.0.max(0.0) * g.scale;
    let y = crate::frame::clamp_scroll_y(xy.1.max(0.0) * g.scale, nvis, lh, h, &g.extras);
    (x, y)
}

/// The scroll (physical px) that reveals `region` with as little movement as
/// possible; `show_surrounds` adds a margin of lines, `keep_to_left` puts the
/// region's start at the left edge of the text area.
pub fn scroll_to_reveal(
    doc: &Document,
    g: &ViewGeom,
    region: Region,
    show_surrounds: bool,
    keep_to_left: bool,
) -> (f32, f32) {
    let buf = doc.view().buffer();
    let len = buf.len();
    let r = Region::new(region.begin().min(len), region.end().min(len));
    let idx = doc.view().fold_index();
    let n = buf.line_count();
    let nvis = idx.visible_count(n).max(1);
    let lh = g.line_height_px();
    let h = g.size_px.1 as f32;
    let tab = doc.view().settings().tab_size;
    let l1 = buf.line_of(r.begin());
    let l2 = if r.is_empty() {
        l1
    } else {
        buf.line_of(r.end() - 1)
    };
    let m = if show_surrounds {
        SHOW_SURROUNDS_LINES
    } else {
        0
    };
    let v1 = idx.visible_index(l1).saturating_sub(m);
    let v2 = (idx.visible_index(l2) + m).min(nvis - 1);
    let mut y = crate::frame::scroll_y_to_reveal(v1, g.scroll_px.1, lh, h, &g.extras);
    y = crate::frame::scroll_y_to_reveal(v2, y, lh, h, &g.extras);
    y = crate::frame::clamp_scroll_y(y, nvis, lh, h, &g.extras);
    // Horizontal: reveal the region's span in the text area.
    let text_left = (g.gutter_dip(n) + TEXT_PAD) * g.scale;
    let w_text = if g.size_px.0 > 0 {
        doc.text_area(g.size_px, g.scale).0 as f32
    } else {
        0.0
    };
    let cell = g.cell() * g.scale;
    let x1 = text_left + hl_view::visual_col(buf, tab, r.begin()) as f32 * cell;
    let x2 = text_left + hl_view::visual_col(buf, tab, r.end()) as f32 * cell;
    let max_x = (layout_width_dip(doc, g) * g.scale - w_text).max(0.0);
    let mut x = g.scroll_px.0;
    if keep_to_left {
        x = (x1 - text_left).clamp(0.0, max_x);
    } else if x1 < x {
        x = x1.min(max_x);
    } else if w_text > 0.0 && x2 > x + w_text {
        x = (x2 - w_text).clamp(0.0, max_x);
    }
    (x, y)
}

/// The scroll (physical px) that centers `region` in the viewport.
pub fn scroll_to_center(doc: &Document, g: &ViewGeom, region: Region) -> (f32, f32) {
    let buf = doc.view().buffer();
    let len = buf.len();
    let r = Region::new(region.begin().min(len), region.end().min(len));
    let idx = doc.view().fold_index();
    let n = buf.line_count();
    let nvis = idx.visible_count(n).max(1);
    let lh = g.line_height_px();
    let h = g.size_px.1 as f32;
    let tab = doc.view().settings().tab_size;
    let v = idx.visible_index(buf.line_of(r.begin()));
    let y = crate::frame::clamp_scroll_y(
        g.extras.top_of(v, lh) + g.extras.height_of(v, lh) / 2.0 - h / 2.0,
        nvis,
        lh,
        h,
        &g.extras,
    );
    let w_text = if g.size_px.0 > 0 {
        doc.text_area(g.size_px, g.scale).0 as f32
    } else {
        0.0
    };
    let max_x = (layout_width_dip(doc, g) * g.scale - w_text).max(0.0);
    let xmid =
        (g.gutter_dip(n) + TEXT_PAD + hl_view::visual_col(buf, tab, r.begin()) as f32 * g.cell())
            * g.scale;
    let x = (xmid - w_text / 2.0).clamp(0.0, max_x);
    (x, y)
}

/// Answers a read-only viewport/geometry API call (`m`) on `doc` with the
/// window's geometry `g`. Used by the shell-backed path; the document-only
/// path uses [`headless_geom`].
pub fn serve_read(doc: &Document, g: &ViewGeom, m: &str, p: &Value) -> Result<Value, String> {
    match m {
        "view.line_height" => Ok(json!(g.line_height())),
        "view.em_width" => Ok(json!(g.em_width())),
        "view.viewport_position" => {
            let (x, y) = viewport_position(g);
            Ok(json!([x, y]))
        }
        "view.visible_region" => {
            let r = visible_region(doc, g);
            Ok(json!([r.a, r.b]))
        }
        "view.viewport_extent" => {
            let (w, h) = viewport_extent(doc, g);
            Ok(json!([w, h]))
        }
        "view.layout_extent" => {
            let (w, h) = layout_extent(doc, g);
            Ok(json!([w, h]))
        }
        "view.text_to_layout" => {
            let pt = super::api::point_param(p, "point")?;
            let (x, y) = text_to_layout(doc, g, pt);
            Ok(json!([x, y]))
        }
        "view.layout_to_text" => {
            let xy = super::api::xy_param(p, "xy")?;
            Ok(json!(layout_to_text(doc, g, xy)))
        }
        "view.text_to_window" => {
            let pt = super::api::point_param(p, "point")?;
            let (x, y) = text_to_window(doc, g, pt);
            Ok(json!([x, y]))
        }
        "view.window_to_text" => {
            let xy = super::api::xy_param(p, "xy")?;
            Ok(json!(window_to_text(doc, g, xy)))
        }
        _ => Err(format!("not a geometry method: {m}")),
    }
}
