//! The quick panel: command palette, Goto Anything and every "pick one from a
//! filtered list" overlay (Sublime's `quick_panel` / `quick_panel_row`).
//!
//! # Structure
//!
//! [`QuickPanel::build`] creates a panel node (class `quick_panel`) with one
//! child: a [`TextLine`] (class `text_line_control`, fixed height
//! [`input_height`](QuickPanel::input_height)) that holds the filter query and
//! has keyboard focus. The list itself is painted by the panel widget (rows
//! are *not* nodes), so only the visible rows cost anything. Because rows
//! are not nodes, their colours come from the panel's style `extra`
//! properties (all `#rrggbb[aa]` strings): `match_fg` (matched characters;
//! default a light blue), `selected_bg`, `hover_bg`, `detail_fg`,
//! `annotation_fg`. The panel's own `fg` is the row text colour. The
//! `quick_panel_row` class is therefore informational only.
//!
//! # Placement
//!
//! The panel is meant to be an absolutely positioned overlay: the caller
//! passes a logical rectangle relative to `parent`'s content box, typically
//! top centre, width about 60% of the window capped (see
//! [`QuickPanel::top_centre`]). The overlay's height is **managed by the
//! panel**: [`QuickPanel::sync`] rewrites the `Position::Absolute` height to
//! fit the input plus the visible rows (the tree cannot size absolute nodes
//! from their content).
//!
//! # Frame loop integration
//!
//! A child cannot notify its parent in `hl-ui`, so the panel *polls* its
//! input: after every `Ui::dispatch` (and after `set_items`) the app calls
//! [`QuickPanel::sync`]. It re-filters when the query changed, refits the
//! height, and returns the pending `quick_panel_highlight` [`Action`] (if the
//! highlighted item changed) for the app to run along with
//! `Ui::take_actions`.
//!
//! # Actions
//!
//! - `quick_panel_select {"index": n}` — Enter or click; `n` is the index into
//!   the original item list.
//! - `quick_panel_cancel {}` — Escape.
//! - `quick_panel_highlight {"index": n}` — the highlighted item changed
//!   (also once for the initial item, from the first `sync`).
//!
//! # Keys and mouse
//!
//! Keys the [`TextLine`] does not consume bubble to the panel: `Up`/`Down`
//! move (wrapping), `PageUp`/`PageDown` move by a page (clamped), `Enter`
//! selects, `Escape` cancels. The mouse wheel scrolls; hovering a row
//! highlights it; pressing a row highlights it and releasing on the same row
//! selects it.
//!
//! # Text metrics
//!
//! `paint` has no measurer, so `measure` caches the x offset of each
//! match-highlight run and each annotation width for the *visible* rows.
//! Every change that moves the window requests layout. Without a cache
//! entry, paint estimates `0.6 × size` per character.

use std::collections::HashMap;

use hl_fuzzy::Matcher;
use hl_style::Rgba;
use serde_json::json;

use super::text_line::{TextLine, extra_color};
use crate::event::{Button as MouseButton, Event, Handled, KeyCode};
use crate::geom::{Axis, Point, Rect, Size};
use crate::paint::{DrawCmd, TextStyle};
use crate::tree::{
    Action, EventCx, LayoutStyle, Length, MeasureCx, NodeId, PaintCx, Position, Ui, Widget,
};

/// One row of a quick panel (Sublime's `QuickPanelItem`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct QuickPanelItem {
    /// The main text; this is what the filter matches.
    pub trigger: String,
    /// Secondary lines drawn under the trigger.
    pub details: Vec<String>,
    /// Right-aligned text, e.g. a key binding.
    pub annotation: String,
    /// Optional `(letter, name)` kind badge.
    pub kind: Option<(String, String)>,
    /// The badge colour (`None`: the detail colour, no fill).
    pub kind_color: Option<Rgba>,
}

impl QuickPanelItem {
    /// An item with only a trigger.
    pub fn new(trigger: impl Into<String>) -> Self {
        Self {
            trigger: trigger.into(),
            ..Self::default()
        }
    }

    /// Set the detail lines.
    pub fn with_details<I, S>(mut self, details: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.details = details.into_iter().map(Into::into).collect();
        self
    }

    /// Set the right-aligned annotation.
    pub fn with_annotation(mut self, annotation: impl Into<String>) -> Self {
        self.annotation = annotation.into();
        self
    }

    /// Set the kind badge.
    pub fn with_kind(mut self, letter: impl Into<String>, name: impl Into<String>) -> Self {
        self.kind = Some((letter.into(), name.into()));
        self
    }

    /// Set the kind badge's colour.
    pub fn with_kind_color(mut self, color: Rgba) -> Self {
        self.kind_color = Some(color);
        self
    }
}

/// Paints a kind badge: a tinted square of side `side` at `(x, y)` with
/// `letter` centred in `color` (with no colour, only the letter in
/// `fallback`). Shared by the quick panel and the completion popup.
#[allow(clippy::too_many_arguments)]
pub fn paint_kind_badge(
    list: &mut crate::DisplayList,
    x: f32,
    y: f32,
    side: f32,
    letter: &str,
    color: Option<Rgba>,
    fallback: Rgba,
    style: &TextStyle,
) {
    if let Some(c) = color {
        list.rect(Rect::new(x, y, side, side), c.with_alpha(56));
    }
    let n = letter.chars().count().max(1) as f32;
    let size = style.size_px * 0.85;
    let w = n * size * 0.6;
    list.text(
        Point::new(x + (side - w) / 2.0, y + (side - size * 1.25) / 2.0),
        letter.to_owned(),
        TextStyle {
            color: color.unwrap_or(fallback),
            size_px: size,
            ..style.clone()
        },
    );
}

#[derive(Debug)]
struct Row {
    index: usize,
    indices: Vec<usize>,
}

#[derive(Debug, Default)]
struct RowMetrics {
    run_x: Vec<f32>,
    annotation_w: f32,
}

/// The list part of a quick panel. See the [module docs](self).
#[derive(Debug)]
pub struct QuickPanel {
    items: Vec<QuickPanelItem>,
    matcher: Matcher,
    use_paths: bool,
    /// When false, the query does not filter the rows (a command input
    /// handler's free-text step shows one live preview row instead).
    filter: bool,
    query: String,
    filtered: Vec<Row>,
    selected: usize,
    scroll: usize,
    hover: Option<usize>,
    pressed: Option<usize>,
    max_rows: usize,
    input: Option<NodeId>,
    input_height: f32,
    /// A breadcrumb line painted between the input and the rows (a command
    /// input handler's `description()`); height 0 hides it.
    breadcrumb: String,
    breadcrumb_h: f32,
    row_height: f32,
    detail_height: f32,
    max_details: usize,
    has_kinds: bool,
    seen_generation: u64,
    dirty: bool,
    /// Rows changed in place: refit the height without refiltering.
    needs_fit: bool,
    last_highlight: Option<usize>,
    /// Keep the bottom edge here (logical px) as the height changes: the
    /// panel grows upward, like a menu opened above its anchor.
    bottom: Option<f32>,
    scroll_acc: f32,
    scale: f32,
    metrics: HashMap<usize, RowMetrics>,
}

/// Default highlight colour for matched characters.
const MATCH_FG: Rgba = Rgba::rgb(0x61, 0xaf, 0xef);

/// Contiguous `(start, end, matched)` runs of `text` given matched char indices.
fn runs(text: &str, indices: &[usize]) -> Vec<(usize, usize, bool)> {
    let n = text.chars().count();
    let mut out: Vec<(usize, usize, bool)> = Vec::new();
    let mut it = indices.iter().copied().peekable();
    for i in 0..n {
        let m = it.peek() == Some(&i);
        if m {
            it.next();
        }
        match out.last_mut() {
            Some(last) if last.2 == m => last.1 = i + 1,
            _ => out.push((i, i + 1, m)),
        }
    }
    out
}

/// X offset of each [`runs`] run: the measured width of the whole prefix up to
/// the run's first char, so runs drawn separately sit exactly where the full
/// text would put them.
fn run_offsets(
    text: &str,
    indices: &[usize],
    measure: &mut dyn crate::TextMeasure,
    style: &crate::TextStyle,
) -> Vec<f32> {
    let chars: Vec<char> = text.chars().collect();
    runs(text, indices)
        .iter()
        .map(|&(s, ..)| {
            let prefix: String = chars[..s].iter().collect();
            measure.measure(&prefix, style).w
        })
        .collect()
}

fn slice(text: &str, s: usize, e: usize) -> String {
    text.chars().skip(s).take(e - s).collect()
}

impl QuickPanel {
    /// A panel over `items` with default metrics (12 rows, 28 px input,
    /// 26 px rows, 18 px per detail line).
    pub fn new(items: Vec<QuickPanelItem>) -> Self {
        let mut p = Self {
            items: Vec::new(),
            matcher: Matcher::for_text(),
            use_paths: false,
            filter: true,
            query: String::new(),
            filtered: Vec::new(),
            selected: 0,
            scroll: 0,
            hover: None,
            pressed: None,
            max_rows: 12,
            input: None,
            input_height: 28.0,
            breadcrumb: String::new(),
            breadcrumb_h: 0.0,
            row_height: 26.0,
            detail_height: 18.0,
            max_details: 0,
            has_kinds: false,
            seen_generation: 0,
            dirty: true,
            needs_fit: false,
            last_highlight: None,
            bottom: None,
            scroll_acc: 0.0,
            scale: 1.0,
            metrics: HashMap::new(),
        };
        p.set_items(items);
        p
    }

    /// Keep the panel's bottom edge at `y` (logical px, in its parent): it
    /// opens above `y` and grows and shrinks upward (never above 0).
    pub fn with_bottom_at(mut self, y: f32) -> Self {
        self.bottom = Some(y);
        self
    }

    /// Show at most `n` rows (at least 1).
    pub fn with_max_rows(mut self, n: usize) -> Self {
        self.max_rows = n.max(1);
        self
    }

    /// Match with path scoring (`Matcher::for_paths`) instead of caption scoring.
    pub fn with_path_matching(mut self, paths: bool) -> Self {
        self.use_paths = paths;
        self.matcher = if paths {
            Matcher::for_paths()
        } else {
            Matcher::for_text()
        };
        self.refilter();
        self
    }

    /// Height of the filter input and of one trigger line, in logical px.
    pub fn with_metrics(mut self, input_height: f32, row_height: f32, detail_height: f32) -> Self {
        self.input_height = input_height;
        self.row_height = row_height;
        self.detail_height = detail_height;
        self
    }

    /// Reserve a breadcrumb line of `h` logical px between the input and the
    /// rows (a command input handler's description).
    pub fn with_breadcrumb(mut self, h: f32) -> Self {
        self.breadcrumb_h = h.max(0.0);
        self
    }

    /// Set the breadcrumb text (empty hides the line's text).
    pub fn set_breadcrumb(&mut self, text: impl Into<String>) {
        self.breadcrumb = text.into();
        self.needs_fit = true;
    }

    /// Whether the query filters the rows (default true; a free-text input
    /// step turns it off and shows one live row instead).
    pub fn with_filtering(mut self, on: bool) -> Self {
        self.filter = on;
        self.dirty = true;
        self
    }

    /// Turn filtering on/off now (keeps the current rows and query).
    pub fn set_filtering(&mut self, on: bool) {
        self.filter = on;
        self.dirty = true;
    }

    /// Replace one item in place (a live preview row or preview details),
    /// keeping the filter and the selection. Call [`QuickPanel::sync`]
    /// afterwards to refit the height.
    pub fn set_item(&mut self, index: usize, item: QuickPanelItem) {
        if index >= self.items.len() {
            return;
        }
        self.items[index] = item;
        self.max_details = self
            .items
            .iter()
            .map(|i| i.details.len())
            .max()
            .unwrap_or(0);
        self.has_kinds = self.items.iter().any(|i| i.kind.is_some());
        self.metrics.remove(&index);
        self.needs_fit = true;
    }

    /// The breadcrumb text.
    pub fn breadcrumb(&self) -> &str {
        &self.breadcrumb
    }

    /// Replace the text of the filter input (keeps focus; the next
    /// [`sync`](Self::sync) re-reads it).
    pub fn set_input_text(ui: &mut Ui, panel: NodeId, text: &str) {
        if let Some(input) = ui.widget::<QuickPanel>(panel).and_then(|p| p.input)
            && let Some(tl) = ui.widget_mut::<TextLine>(input)
        {
            tl.set_text(text);
        }
    }

    /// Replace the placeholder of the filter input.
    pub fn set_input_placeholder(ui: &mut Ui, panel: NodeId, text: &str) {
        if let Some(input) = ui.widget::<QuickPanel>(panel).and_then(|p| p.input)
            && let Some(tl) = ui.widget_mut::<TextLine>(input)
        {
            tl.set_placeholder(text);
        }
    }

    /// Select `(a, b)` (character offsets) in the filter input — a text
    /// input handler's `initial_selection()`.
    pub fn select_input(ui: &mut Ui, panel: NodeId, a: usize, b: usize) {
        if let Some(input) = ui.widget::<QuickPanel>(panel).and_then(|p| p.input)
            && let Some(tl) = ui.widget_mut::<TextLine>(input)
        {
            tl.select(a, b);
        }
    }

    /// Logical height of the filter input.
    pub fn input_height(&self) -> f32 {
        self.input_height
    }

    /// Replace the items. Resets the selection to the first match and the
    /// scroll position; keeps the current query. Call [`QuickPanel::sync`]
    /// afterwards (it re-emits the highlight and refits the height).
    pub fn set_items(&mut self, items: Vec<QuickPanelItem>) {
        self.max_details = items.iter().map(|i| i.details.len()).max().unwrap_or(0);
        self.has_kinds = items.iter().any(|i| i.kind.is_some());
        self.items = items;
        self.last_highlight = None;
        self.dirty = true;
        self.refilter();
    }

    /// The items, in original order.
    pub fn items(&self) -> &[QuickPanelItem] {
        &self.items
    }

    /// The query as of the last [`sync`](Self::sync).
    pub fn query(&self) -> &str {
        &self.query
    }

    /// The selected item's index in the original item list.
    pub fn selected_index(&self) -> Option<usize> {
        self.filtered.get(self.selected).map(|r| r.index)
    }

    /// Original indices of the filtered rows, best first.
    pub fn filtered_indices(&self) -> Vec<usize> {
        self.filtered.iter().map(|r| r.index).collect()
    }

    /// Number of rows currently drawn.
    pub fn visible_rows(&self) -> usize {
        self.filtered.len().min(self.max_rows)
    }

    /// Index (into the filtered list) of the first drawn row.
    pub fn scroll_top(&self) -> usize {
        self.scroll
    }

    /// Highlights the row of the original item `index` (when it matches the
    /// current query): a panel's initial `selected_index`. The next
    /// [`sync`](Self::sync) emits the `quick_panel_highlight` for it.
    pub fn select_original(&mut self, index: usize) {
        if let Some(pos) = self.filtered.iter().position(|r| r.index == index) {
            self.selected = pos;
            self.ensure_visible();
        }
    }

    fn row_h(&self) -> f32 {
        self.row_height + self.max_details as f32 * self.detail_height
    }

    /// Logical height of the breadcrumb, input and visible rows (without
    /// theme margins).
    pub fn content_height(&self) -> f32 {
        self.breadcrumb_h + self.input_height + self.visible_rows() as f32 * self.row_h()
    }

    fn refilter(&mut self) {
        if !self.filter {
            // No filtering: every row stays, in original order.
            self.filtered = (0..self.items.len())
                .map(|index| Row {
                    index,
                    indices: Vec::new(),
                })
                .collect();
        } else {
            let keys: Vec<(usize, &str)> = self
                .items
                .iter()
                .enumerate()
                .map(|(i, it)| (i, it.trigger.as_str()))
                .collect();
            let ranked = self.matcher.rank(&self.query, &keys, |t| t.1, usize::MAX);
            self.filtered = ranked
                .into_iter()
                .map(|r| Row {
                    index: r.item.0,
                    indices: r.indices,
                })
                .collect();
        }
        self.selected = 0;
        self.scroll = 0;
        self.hover = None;
        self.pressed = None;
        self.metrics.clear();
    }

    fn apply(&mut self, query: &str, generation: u64) {
        self.seen_generation = generation;
        if query != self.query {
            self.query = query.to_string();
            self.refilter();
        } else if self.dirty {
            self.refilter();
        }
        self.dirty = false;
        self.needs_fit = false;
    }

    fn ensure_visible(&mut self) {
        if self.selected < self.scroll {
            self.scroll = self.selected;
        } else if self.selected >= self.scroll + self.max_rows {
            self.scroll = self.selected + 1 - self.max_rows;
        }
    }

    fn highlight_pending(&self) -> bool {
        match self.selected_index() {
            Some(i) => self.last_highlight != Some(i),
            None => self.last_highlight.is_some(),
        }
    }

    fn take_highlight(&mut self) -> Option<usize> {
        let sel = self.selected_index();
        if sel == self.last_highlight {
            return None;
        }
        self.last_highlight = sel;
        sel
    }

    fn emit_highlight(&mut self, cx: &mut EventCx<'_>) {
        if let Some(index) = self.take_highlight() {
            cx.emit("quick_panel_highlight", json!({ "index": index }));
        }
    }

    fn select_row(&mut self, row: usize) {
        self.selected = row.min(self.filtered.len().saturating_sub(1));
        self.ensure_visible();
    }

    fn row_at(&self, content: Rect, scale: f32, p: Point) -> Option<usize> {
        let top = content.y + (self.breadcrumb_h + self.input_height) * scale;
        let rh = self.row_h() * scale;
        let list = Rect::new(content.x, top, content.w, rh * self.visible_rows() as f32);
        if !list.contains(p) {
            return None;
        }
        let row = self.scroll + ((p.y - top) / rh) as usize;
        (row < self.filtered.len()).then_some(row)
    }

    /// Poll the input child and refresh. Call after every `Ui::dispatch` and
    /// after changing items. Re-filters when the query changed, resizes the
    /// overlay to fit, and returns the `quick_panel_highlight` action if the
    /// highlighted item changed. See the [module docs](self).
    pub fn sync(ui: &mut Ui, panel: NodeId) -> Option<Action> {
        let input = ui.widget::<QuickPanel>(panel)?.input?;
        let (text, generation) = {
            let tl = ui.widget::<TextLine>(input)?;
            (tl.text().to_string(), tl.generation())
        };
        let pending = {
            let p = ui.widget::<QuickPanel>(panel)?;
            p.dirty || p.needs_fit || p.seen_generation != generation || p.highlight_pending()
        };
        if !pending {
            return None;
        }
        let (content_h, scale, hl, bottom) = {
            let p = ui.widget_mut::<QuickPanel>(panel)?;
            p.apply(&text, generation);
            (p.content_height(), p.scale, p.take_highlight(), p.bottom)
        };
        let chrome = match (ui.rect(panel), ui.content_rect(panel)) {
            (Some(r), Some(c)) => (r.h - c.h) / scale,
            _ => 0.0,
        };
        let h = content_h + chrome;
        if let Some(l) = ui.layout_mut(panel)
            && let Position::Absolute(r) = &mut l.position
        {
            r.h = h;
            if let Some(b) = bottom {
                r.y = (b - h).max(0.0);
            }
        }
        hl.map(|index| Action {
            source: panel,
            command: "quick_panel_highlight".into(),
            args: json!({ "index": index }),
        })
    }

    /// A top-centre overlay rectangle for a window `window_w` logical px wide:
    /// 60% of the width capped at 700, 40 px from the top. The height is a
    /// placeholder that [`QuickPanel::sync`] replaces.
    pub fn top_centre(window_w: f32) -> Rect {
        let w = (window_w * 0.6).min(700.0);
        Rect::new((window_w - w) / 2.0, 40.0, w, 28.0)
    }

    /// Create the panel node under `parent` as an absolute overlay at `rect`
    /// (logical px, relative to `parent`'s content), with its filter input,
    /// and focus the input. Returns the panel node.
    pub fn build(
        ui: &mut Ui,
        parent: NodeId,
        rect: Rect,
        items: Vec<QuickPanelItem>,
        placeholder: &str,
    ) -> NodeId {
        Self::build_with(ui, parent, rect, QuickPanel::new(items), placeholder)
    }

    /// Like [`build`](Self::build) with a pre-configured panel.
    pub fn build_with(
        ui: &mut Ui,
        parent: NodeId,
        rect: Rect,
        panel: QuickPanel,
        placeholder: &str,
    ) -> NodeId {
        let rect = Rect::new(rect.x, rect.y, rect.w, panel.content_height());
        let input_h = panel.input_height;
        let node = ui
            .add(
                parent,
                "quick_panel",
                LayoutStyle {
                    axis: Axis::Vertical,
                    position: Position::Absolute(rect),
                    clip: true,
                    ..LayoutStyle::default()
                },
                panel,
            )
            .expect("quick panel parent must exist");
        let input = ui
            .add(
                node,
                "text_line_control",
                LayoutStyle {
                    width: Length::Fill(1.0),
                    height: Length::Fixed(input_h),
                    ..LayoutStyle::default()
                },
                TextLine::new().with_placeholder(placeholder),
            )
            .expect("panel exists");
        if let Some(p) = ui.widget_mut::<QuickPanel>(node) {
            p.input = Some(input);
        }
        ui.set_focus(Some(input));
        node
    }

    fn key(&mut self, cx: &mut EventCx<'_>, code: KeyCode) -> Handled {
        let n = self.filtered.len();
        match code {
            KeyCode::Down | KeyCode::Up if n > 0 => {
                self.selected = if code == KeyCode::Down {
                    (self.selected + 1) % n
                } else {
                    (self.selected + n - 1) % n
                };
            }
            KeyCode::PageDown if n > 0 => {
                self.selected = (self.selected + self.max_rows).min(n - 1)
            }
            KeyCode::PageUp if n > 0 => self.selected = self.selected.saturating_sub(self.max_rows),
            KeyCode::Down | KeyCode::Up | KeyCode::PageDown | KeyCode::PageUp => {
                return Handled::Yes;
            }
            KeyCode::Enter => {
                if let Some(index) = self.selected_index() {
                    cx.emit("quick_panel_select", json!({ "index": index }));
                }
                return Handled::Yes;
            }
            KeyCode::Escape => {
                cx.emit("quick_panel_cancel", json!({}));
                return Handled::Yes;
            }
            _ => return Handled::No,
        }
        self.ensure_visible();
        self.emit_highlight(cx);
        cx.request_layout();
        Handled::Yes
    }
}

impl Widget for QuickPanel {
    fn measure(&mut self, cx: &mut MeasureCx<'_>, _max: Size) -> Size {
        self.scale = cx.scale;
        let style = cx.text_style();
        let end = (self.scroll + self.max_rows).min(self.filtered.len());
        let mut metrics = HashMap::new();
        let mut widest = 0.0f32;
        for row in &self.filtered[self.scroll.min(end)..end] {
            let item = &self.items[row.index];
            let run_x = run_offsets(&item.trigger, &row.indices, cx.text, &style);
            let annotation_w = cx.text.measure(&item.annotation, &style).w;
            widest = widest.max(cx.text.measure(&item.trigger, &style).w + annotation_w);
            metrics.insert(
                row.index,
                RowMetrics {
                    run_x,
                    annotation_w,
                },
            );
        }
        self.metrics = metrics;
        Size::new(widest, self.content_height() * cx.scale)
    }

    fn paint(&self, cx: &mut PaintCx<'_>) {
        let s = cx.scale;
        let ts = cx.text_style();
        let size = ts.size_px;
        let c = cx.content;
        let rh = self.row_h() * s;
        let first_h = self.row_height * s;
        let pad = 8.0 * s;
        let match_fg = extra_color(cx.style, "match_fg").unwrap_or(MATCH_FG);
        let sel_bg = extra_color(cx.style, "selected_bg")
            .unwrap_or(Rgba::rgb(0x3a, 0x6f, 0xb0).with_alpha(160));
        let hover_bg = extra_color(cx.style, "hover_bg").unwrap_or(Rgba::WHITE.with_alpha(12));
        let detail_fg = extra_color(cx.style, "detail_fg")
            .unwrap_or(ts.color.with_alpha((ts.color.a as f32 * 0.6) as u8));
        let annot_fg = extra_color(cx.style, "annotation_fg").unwrap_or(detail_fg);
        let line_h = size * 1.25;
        let mut top = c.y + self.input_height * s;
        if self.breadcrumb_h > 0.0 && !self.breadcrumb.is_empty() {
            let bc_h = self.breadcrumb_h * s;
            cx.list.text(
                Point::new(c.x + pad, top + (bc_h - line_h) / 2.0),
                self.breadcrumb.clone(),
                TextStyle {
                    color: detail_fg,
                    size_px: size * 0.85,
                    ..ts.clone()
                },
            );
            top += bc_h;
        }
        let gutter = if self.has_kinds { size * 1.8 } else { 0.0 };
        let hovering = cx.attrs.has("hover");
        let end = (self.scroll + self.max_rows).min(self.filtered.len());
        cx.list.push(DrawCmd::PushClip(Rect::new(
            c.x,
            top,
            c.w,
            (c.bottom() - top).max(0.0),
        )));
        for (vis, fi) in (self.scroll..end).enumerate() {
            let row = &self.filtered[fi];
            let item = &self.items[row.index];
            let rect = Rect::new(c.x, top + vis as f32 * rh, c.w, rh);
            if fi == self.selected {
                cx.list.rect(rect, sel_bg);
            } else if hovering && self.hover == Some(fi) {
                cx.list.rect(rect, hover_bg);
            }
            let metrics = self.metrics.get(&row.index);
            let mut x0 = rect.x + pad;
            if let Some((letter, _)) = &item.kind {
                let y = rect.y + (first_h - line_h) / 2.0;
                paint_kind_badge(
                    cx.list,
                    x0,
                    y,
                    line_h,
                    letter,
                    item.kind_color,
                    detail_fg,
                    &ts,
                );
                x0 += gutter;
            }
            let y = rect.y + (first_h - line_h) / 2.0;
            let rs = runs(&item.trigger, &row.indices);
            for (k, &(a, b, matched)) in rs.iter().enumerate() {
                let x = match metrics.filter(|m| m.run_x.len() == rs.len()) {
                    Some(m) => m.run_x[k],
                    None => a as f32 * size * 0.6,
                };
                let style = TextStyle {
                    color: if matched { match_fg } else { ts.color },
                    ..ts.clone()
                };
                cx.list
                    .text(Point::new(x0 + x, y), slice(&item.trigger, a, b), style);
            }
            if !item.annotation.is_empty() {
                let w = metrics.map_or(item.annotation.chars().count() as f32 * size * 0.6, |m| {
                    m.annotation_w
                });
                cx.list.text(
                    Point::new(rect.right() - pad - w, y),
                    item.annotation.clone(),
                    TextStyle {
                        color: annot_fg,
                        ..ts.clone()
                    },
                );
            }
            let dh = self.detail_height * s;
            let dsize = size * 0.85;
            for (k, d) in item.details.iter().enumerate() {
                let dy = rect.y + first_h + k as f32 * dh + (dh - dsize * 1.25) / 2.0;
                cx.list.text(
                    Point::new(x0, dy),
                    d.clone(),
                    TextStyle {
                        color: detail_fg,
                        size_px: dsize,
                        ..ts.clone()
                    },
                );
            }
        }
        cx.list.push(DrawCmd::PopClip);
    }

    fn event(&mut self, cx: &mut EventCx<'_>, ev: &Event) -> Handled {
        let (content, scale) = (cx.content, cx.scale);
        self.scale = scale;
        match ev {
            Event::Key(k) => self.key(cx, k.code),
            Event::PointerMove(p) => {
                let row = self.row_at(content, scale, *p);
                if row != self.hover {
                    self.hover = row;
                    cx.request_paint();
                }
                if row.is_some() {
                    Handled::Yes
                } else {
                    Handled::No
                }
            }
            Event::PointerDown {
                pos,
                button: MouseButton::Left,
                ..
            } => {
                let Some(row) = self.row_at(content, scale, *pos) else {
                    return Handled::No;
                };
                self.pressed = Some(row);
                self.select_row(row);
                self.emit_highlight(cx);
                cx.request_paint();
                Handled::Yes
            }
            Event::PointerUp {
                pos,
                button: MouseButton::Left,
                ..
            } => {
                let pressed = self.pressed.take();
                let row = self.row_at(content, scale, *pos);
                match (pressed, row) {
                    (Some(a), Some(b)) if a == b => {
                        if let Some(index) = self.selected_index() {
                            cx.emit("quick_panel_select", json!({ "index": index }));
                        }
                        Handled::Yes
                    }
                    (Some(_), _) => Handled::Yes,
                    _ => Handled::No,
                }
            }
            Event::Scroll { pos, delta } => {
                if self.row_at(content, scale, *pos).is_none() {
                    return Handled::No;
                }
                self.scroll_acc += delta.y / (self.row_h() * scale);
                let rows = self.scroll_acc.trunc();
                self.scroll_acc -= rows;
                let max = self.filtered.len().saturating_sub(self.max_rows);
                let new = (self.scroll as f32 + rows).clamp(0.0, max as f32) as usize;
                if new != self.scroll {
                    self.scroll = new;
                    cx.request_layout();
                }
                Handled::Yes
            }
            _ => Handled::No,
        }
    }

    crate::widget_any!();
}
