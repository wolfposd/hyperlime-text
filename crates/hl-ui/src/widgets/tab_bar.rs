//! [`TabBar`]: the tab strip above an editor group (Sublime's
//! `tabset_control` with its `tab_control`, `tab_label` and
//! `tab_close_button` sub-elements).
//!
//! The whole strip is **one self-painted node** (class `tabset_control`):
//! tabs are not child nodes, so a group with hundreds of tabs costs one
//! node and only the visible tabs produce draw commands. Each tab is painted
//! as a rounded-top rectangle sized to its title, with the close-button hit
//! area on its right edge.
//!
//! # Setup
//!
//! ```ignore
//! let bar = ui.add(group, "tabset_control",
//!     LayoutStyle { width: Length::Fill(1.0), height: Length::Fit, clip: true, ..LayoutStyle::default() },
//!     TabBar::new())?;
//! ui.widget_mut::<TabBar>(bar).unwrap().set_tabs(tabs);
//! ```
//!
//! # Model
//!
//! [`TabBar::set_tabs`] replaces the tabs; at most one is `selected`
//! (if several arrive selected, the first wins). [`TabBar::select`]
//! changes the selection programmatically and scrolls the tab into view.
//! A `transient` tab (a preview) is drawn italic. Tabs flagged
//! `also_selected` (Sublime 4 multi-select) are painted with the selected
//! background too.
//!
//! # Style
//!
//! Colours come from the node's resolved [`ElementStyle`]: `fg` for the
//! title and the `×` glyph, and the `extra` keys `selected_bg`, `hover_bg`
//! and `dirty_color` (via [`ElementStyle::extra_color`]; fallbacks are
//! derived from `fg`). Numeric `extra` keys, in logical px:
//! `tab_min_width` (default 80), `tab_max_width` (default 240),
//! `tab_stack_width` (one strip of a stack, default 6), `tab_padding` (horizontal title padding, default 10),
//! `tab_padding_v` (vertical padding, default 6), `close_width` (close hit
//! area width, default 18) and `tab_radius` (corner radius, default 6).
//!
//! # Widths
//!
//! A tab is as wide as its title, between `tab_min_width` and
//! `tab_max_width`. When the tabs don't fit, the widest shrink first, down to
//! the minimum. When even that isn't enough, the tabs that find no room are
//! stacked at the left and right end: the nearest [`STACKED`] of each side
//! show as thin strips, the rest is hidden behind them. Widths are measured
//! in [`Widget::measure`] and cached, so events and paint agree; a title too
//! wide for its tab is truncated with "…" at measure time.
//!
//! # Actions
//!
//! - `select_tab {"id"}` — left press on a tab (also updates the widget's
//!   own selection; a drag that starts on a tab still selects it first).
//! - `toggle_tab_selection {"id"}` — left press with the primary modifier
//!   (Cmd on macOS, Ctrl elsewhere): add the tab to the multi-selection or
//!   remove it. The widget's own selection is left to the app.
//! - `close_tab {"id"}` — left click on the close area, or middle click.
//! - `new_file {}` — double click on the empty area right of the tabs.
//! - `tab_context_menu {"id", "x", "y"}` — right click on a tab (physical px).
//! - `move_tab {"id", "index"}` — a tab dragged horizontally and released
//!   past the midpoint of a neighbour; `index` is the tab's new position.
//!   Nothing is emitted when it is released well outside the strip.
//! - `drag_tab_start {"id"}` — a press on a tab turned into a drag (once per
//!   drag). The pointer stays captured by the strip, so the app can follow
//!   the drag (e.g. to drop the tab into another group) with its own pointer
//!   tracking; [`TabBar::insertion_index`] and [`TabBar::boundary_x`] map
//!   a pointer position to an insertion point and back.
//!
//! # Mouse and scrolling
//!
//! Hovering a tab paints `hover_bg` and the `×` glyph; a dirty tab shows a
//! `●` dot instead, unless hovered. [`Event::PointerLeave`] clears the
//! hover. The wheel moves tabs out of one stack and into the other
//! (`Event::Scroll`'s `delta.x`, or `delta.y` for a plain wheel); the offset
//! is clamped to the overflow. Selecting a tab, by a click on its strip too,
//! brings it into view.

use std::cell::Cell;

use serde_json::json;

use crate::event::{Button as MouseButton, Event, Handled};
use crate::geom::{Point, Rect, Size};
use crate::paint::{DrawCmd, TextMeasure, TextStyle};
use crate::tree::{EventCx, MeasureCx, PaintCx, Widget};
use crate::widget_any;

/// A tab in the strip.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tab {
    /// Stable, caller-chosen identity.
    pub id: u64,
    /// The title drawn in the tab (truncated with "…" when too long).
    pub title: String,
    /// Tooltip the app can show on hover.
    pub tooltip: Option<String>,
    /// Unsaved changes: a `●` dot is drawn in place of the close button.
    pub dirty: bool,
    /// Preview tab: the title is drawn italic.
    pub transient: bool,
    /// The selected tab; at most one tab is selected.
    pub selected: bool,
    /// Selected along with the selected tab (multi-select).
    pub also_selected: bool,
    /// No close button: the tab cannot be closed by its close area (a
    /// built-in tab of the right panel).
    pub no_close: bool,
}

impl Tab {
    /// A tab showing `title`.
    pub fn new(id: u64, title: impl Into<String>) -> Self {
        Self {
            id,
            title: title.into(),
            ..Self::default()
        }
    }

    /// Set the tooltip.
    pub fn with_tooltip(mut self, tooltip: impl Into<String>) -> Self {
        self.tooltip = Some(tooltip.into());
        self
    }

    /// Set the dirty flag.
    pub fn with_dirty(mut self, dirty: bool) -> Self {
        self.dirty = dirty;
        self
    }

    /// Set the transient (preview) flag.
    pub fn with_transient(mut self, transient: bool) -> Self {
        self.transient = transient;
        self
    }

    /// Set the selected flag.
    pub fn with_selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    /// Set the multi-selection flag.
    pub fn with_also_selected(mut self, also: bool) -> Self {
        self.also_selected = also;
        self
    }

    /// Hides the close button (the tab cannot be closed from the strip).
    pub fn with_no_close(mut self, no_close: bool) -> Self {
        self.no_close = no_close;
        self
    }
}

/// Where a pointer hit lands inside a tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabHit {
    /// The tab body (title area).
    Tab(usize),
    /// The close-button area on the tab's right edge.
    Close(usize),
}

/// An in-progress tab drag.
#[derive(Clone, Copy, Debug)]
struct Drag {
    /// The dragged tab's id (the index is re-resolved when the tabs are
    /// replaced mid-drag).
    id: u64,
    index: usize,
    start_x: f32,
    x: f32,
    /// Last pointer y (a drag far above or below the strip is not a reorder).
    y: f32,
    active: bool,
}

/// Horizontal distance in logical px before a press becomes a drag.
const DRAG_THRESHOLD: f32 = 4.0;

/// How many tabs of a stack show as a strip.
pub const STACKED: usize = 3;

/// The tab strip. See the [module docs](self).
#[derive(Debug)]
pub struct TabBar {
    tabs: Vec<Tab>,
    hover: Option<usize>,
    pending_close: Option<usize>,
    drag: Option<Drag>,
    // Geometry cached by `measure` (physical px); events and paint reuse it.
    widths: Vec<f32>,
    titles: Vec<String>,
    text_h: f32,
    tab_h: f32,
    pad_x: f32,
    close_w: f32,
    min_w: f32,
    max_w: f32,
    stack_w: f32,
    radius: f32,
    cross_w: f32,
    dot_w: f32,
    scale: f32,
    scroll: Cell<f32>,
    viewport_w: Cell<f32>,
    /// What [`ensure_visible`](TabBar::ensure_visible) last acted on: the
    /// selected tab, its index, the number of tabs and the viewport width.
    followed: Cell<Option<(u64, usize, usize, f32)>>,
}

impl Default for TabBar {
    fn default() -> Self {
        Self::new()
    }
}

/// Longest `prefix + "…"` of `text` that fits in `avail` physical px.
fn truncate(text: &mut dyn TextMeasure, s: &str, style: &TextStyle, avail: f32) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut lo = 0usize;
    let mut hi = chars.len();
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let mut t: String = chars[..mid].iter().collect();
        t.push('…');
        if text.measure(&t, style).w <= avail {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    let mut t: String = chars[..lo].iter().collect();
    t.push('…');
    t
}

/// The width that no tab may exceed so that tabs which would like to be
/// `wanted` wide fit into `avail`, but at least `min`.
fn width_cap(wanted: &[f32], avail: f32, min: f32) -> f32 {
    let mut sorted = wanted.to_vec();
    sorted.sort_by(f32::total_cmp);
    let mut left = avail;
    for (i, w) in sorted.iter().enumerate() {
        let share = left / (sorted.len() - i) as f32;
        if *w > share {
            return share.max(min);
        }
        left -= w;
    }
    f32::INFINITY
}

/// The tabs between boundaries `b` as rectangles inside `content`.
fn to_rects(b: &[f32], content: Rect) -> Vec<Rect> {
    b.windows(2)
        .map(|w| Rect::new(content.x + w[0], content.y, w[1] - w[0], content.h))
        .collect()
}

impl TabBar {
    /// An empty tab strip.
    pub fn new() -> Self {
        Self {
            tabs: Vec::new(),
            hover: None,
            pending_close: None,
            drag: None,
            widths: Vec::new(),
            titles: Vec::new(),
            text_h: 0.0,
            tab_h: 24.0,
            pad_x: 10.0,
            close_w: 18.0,
            min_w: 80.0,
            max_w: 240.0,
            stack_w: 6.0,
            radius: 6.0,
            cross_w: 6.0,
            dot_w: 6.0,
            scale: 1.0,
            scroll: Cell::new(0.0),
            viewport_w: Cell::new(0.0),
            followed: Cell::new(None),
        }
    }

    // ---- model ----

    /// Replace the tabs. At most one stays selected (the first, if several
    /// arrive selected); a selection whose id is gone is cleared.
    pub fn set_tabs(&mut self, tabs: Vec<Tab>) {
        let mut seen_selected = false;
        self.tabs = tabs
            .into_iter()
            .map(|mut t| {
                if t.selected && !seen_selected {
                    seen_selected = true;
                } else {
                    t.selected = false;
                }
                t
            })
            .collect();
        self.hover = None;
        self.pending_close = None;
        // An app typically re-syncs the tabs right after `select_tab`, while
        // the button is still down: the drag survives as long as its tab does.
        self.drag = self.drag.and_then(|d| {
            let index = self.tabs.iter().position(|t| t.id == d.id)?;
            Some(Drag { index, ..d })
        });
        self.set_scroll_offset(self.scroll_offset());
    }

    /// The tabs, in order.
    pub fn tabs(&self) -> &[Tab] {
        &self.tabs
    }

    /// The tab ids, in order.
    pub fn tab_ids(&self) -> Vec<u64> {
        self.tabs.iter().map(|t| t.id).collect()
    }

    /// Select `id` (unknown ids are ignored) and scroll it into view.
    pub fn select(&mut self, id: u64) {
        if self.tabs.iter().any(|t| t.id == id) {
            for t in &mut self.tabs {
                t.selected = t.id == id;
            }
            self.ensure_visible();
        }
    }

    /// The selected tab's id, if any.
    pub fn selected(&self) -> Option<u64> {
        self.tabs.iter().find(|t| t.selected).map(|t| t.id)
    }

    fn select_index(&mut self, index: usize) {
        for (i, t) in self.tabs.iter_mut().enumerate() {
            t.selected = i == index;
        }
        self.ensure_visible();
    }

    // ---- geometry ----

    /// Cached width of tab `index` in physical px (fallback before the
    /// first measure pass).
    fn width(&self, index: usize) -> f32 {
        self.widths
            .get(index)
            .copied()
            .unwrap_or(self.min_w * self.scale)
    }

    /// Total width of all tabs in physical px.
    pub fn content_width(&self) -> f32 {
        (0..self.tabs.len()).map(|i| self.width(i)).sum()
    }

    /// True if `(x, y)` is too far from the strip for a drag to be a
    /// reorder (the app may move the tab to another group or window).
    fn outside(&self, x: f32, y: f32, content: Rect) -> bool {
        let tol = content.h;
        y < content.y - tol || y > content.bottom() + tol || x < content.x || x > content.right()
    }

    /// The boundaries between tabs `widths` wide in a strip `avail` wide:
    /// tab `i` goes from the `i`th to the next one. Tabs that find no room
    /// are a strip of a stack, or have no width at all.
    fn boundaries(&self, widths: impl Iterator<Item = f32>, avail: f32) -> Vec<f32> {
        let mut b = vec![0.0];
        let mut x = 0.0;
        for w in widths {
            x += w;
            b.push(x);
        }
        if x <= avail + 0.5 {
            return b;
        }
        let scroll = self.scroll.get().clamp(0.0, x - avail);
        let n = b.len() - 1;
        let k = self.stack(avail);
        let strips = |tabs: usize| k * tabs.min(STACKED) as f32;
        let end = |i: usize| avail - strips(n - i);
        for x in &mut b {
            *x -= scroll;
        }
        // Tabs 0..left are in the left stack, right.. in the right one.
        let left = (1..=n).take_while(|&i| b[i] <= strips(i)).count();
        let right = (0..n).rev().take_while(|&i| b[i] >= end(i)).last();
        let right = right.unwrap_or(n);
        for (i, x) in b.iter_mut().enumerate() {
            *x = if i < left {
                strips((i + STACKED).saturating_sub(left.max(STACKED)))
            } else if i > right {
                avail - strips((right + STACKED).min(n) - i.min((right + STACKED).min(n)))
            } else {
                x.clamp(strips(i), end(i))
            };
        }
        b
    }

    /// The width of one strip of a stack in a bar `avail` wide.
    fn stack(&self, avail: f32) -> f32 {
        self.stack_w.min(avail / (2 * STACKED + 2) as f32)
    }

    fn all_widths(&self) -> impl Iterator<Item = f32> + '_ {
        (0..self.tabs.len()).map(|i| self.width(i))
    }

    /// The rectangles of all tabs inside `content`.
    fn rects(&self, content: Rect) -> Vec<Rect> {
        to_rects(&self.boundaries(self.all_widths(), content.w), content)
    }

    /// Where tab `dragged` lands when released at `x`: the number of other
    /// tabs whose midpoint is left of the pointer.
    fn reorder_index(&self, dragged: usize, x: f32, content: Rect) -> usize {
        self.rects(content)
            .iter()
            .enumerate()
            .filter(|(i, r)| *i != dragged && r.x + r.w / 2.0 < x)
            .count()
    }

    /// While a drag reorders: the dragged tab's index, its rectangle under
    /// the pointer, and where every tab is drawn meanwhile (the others
    /// shifted to open a gap at the insertion point).
    fn reorder_preview(&self, content: Rect) -> Option<(usize, Rect, Vec<Rect>)> {
        let d = self.drag.filter(|d| d.active)?;
        if d.index >= self.tabs.len() || self.outside(d.x, d.y, content) {
            return None;
        }
        let target = self.reorder_index(d.index, d.x, content);
        let dw = self.width(d.index);
        let mut order: Vec<usize> = (0..self.tabs.len()).filter(|&i| i != d.index).collect();
        order.insert(target, d.index);
        let b = self.boundaries(order.iter().map(|&i| self.width(i)), content.w);
        let mut rects = vec![Rect::default(); self.tabs.len()];
        for (i, r) in order.into_iter().zip(to_rects(&b, content)) {
            rects[i] = r;
        }
        // The dragged tab keeps the offset at which it was grabbed.
        let orig = self.tab_rect(d.index, content)?;
        let x = (orig.x + d.x - d.start_x).clamp(content.x, (content.right() - dw).max(content.x));
        let dragged = Rect::new(x, content.y, dw, content.h);
        rects[d.index] = dragged;
        Some((d.index, dragged, rects))
    }

    /// The rectangle of tab `index` inside `content`: a thin strip, or
    /// without width, when the tab is in a stack.
    pub fn tab_rect(&self, index: usize, content: Rect) -> Option<Rect> {
        self.rects(content).get(index).copied()
    }

    /// True if tab `index` has less room than it needs, in `rect`.
    fn squeezed(&self, index: usize, rect: Rect) -> bool {
        rect.w < self.width(index) - 0.5
    }

    /// What `pos` hits inside `content`: a tab body, a close area, or nothing.
    pub fn hit(&self, pos: Point, content: Rect) -> Option<TabHit> {
        if !content.contains(pos) {
            return None;
        }
        let rects = self.rects(content);
        let i = rects
            .iter()
            .position(|r| pos.x >= r.x && pos.x < r.right())?;
        let r = rects[i];
        Some(
            if pos.x >= r.right() - self.close_w && !self.tabs[i].no_close && !self.squeezed(i, r) {
                TabHit::Close(i)
            } else {
                TabHit::Tab(i)
            },
        )
    }

    /// The position a tab dropped at window x `x` would take among all the
    /// tabs: the number of tabs whose midpoint is left of `x`.
    pub fn insertion_index(&self, x: f32, content: Rect) -> usize {
        self.reorder_index(usize::MAX, x, content)
    }

    /// The window x of the boundary before tab `index` (`index == len` is the
    /// right end of the last tab), given the strip's `content` rectangle.
    pub fn boundary_x(&self, index: usize, content: Rect) -> f32 {
        let b = self.boundaries(self.all_widths(), content.w);
        (content.x + b[index.min(self.tabs.len())]).min(content.right())
    }

    // ---- scrolling ----

    fn max_scroll(&self) -> f32 {
        (self.content_width() - self.viewport_w.get()).max(0.0)
    }

    /// Current horizontal scroll offset in physical px, clamped.
    pub fn scroll_offset(&self) -> f32 {
        self.scroll.get().clamp(0.0, self.max_scroll())
    }

    /// Set the scroll offset (clamped to the content overflow).
    pub fn set_scroll_offset(&mut self, x: f32) {
        self.scroll.set(x.clamp(0.0, self.max_scroll()));
    }

    /// Scroll so the selected tab is fully visible (no-op before layout), if
    /// it is another one or the strip changed: the wheel may move it away.
    fn ensure_visible(&self) {
        let Some(sel) = self.tabs.iter().position(|t| t.selected) else {
            return;
        };
        let vw = self.viewport_w.get();
        if vw <= 0.0 || self.widths.len() != self.tabs.len() {
            return;
        }
        let now = Some((self.tabs[sel].id, sel, self.tabs.len(), vw));
        if self.followed.replace(now) == now {
            return;
        }
        // Next to the stacks, not under them.
        let strips = |tabs: usize| self.stack(vw) * tabs.min(STACKED) as f32;
        let left: f32 = self.all_widths().take(sel).sum();
        let right = left + self.width(sel) + strips(self.tabs.len() - 1 - sel);
        let left = left - strips(sel);
        let mut s = self.scroll.get();
        if left < s {
            s = left;
        } else if right > s + vw {
            s = right - vw;
        }
        self.scroll.set(s.clamp(0.0, self.max_scroll()));
    }
}

impl Widget for TabBar {
    fn measure(&mut self, cx: &mut MeasureCx<'_>, max: Size) -> Size {
        self.scale = cx.scale;
        self.viewport_w.set(max.w.max(0.0));
        let s = cx.scale;
        let style = cx.text_style();
        self.pad_x = cx.style.extra_f32("tab_padding").unwrap_or(10.0) * s;
        let pad_v = cx.style.extra_f32("tab_padding_v").unwrap_or(6.0) * s;
        self.close_w = cx.style.extra_f32("close_width").unwrap_or(18.0) * s;
        self.min_w = cx.style.extra_f32("tab_min_width").unwrap_or(80.0) * s;
        self.max_w = cx.style.extra_f32("tab_max_width").unwrap_or(240.0) * s;
        self.stack_w = cx.style.extra_f32("tab_stack_width").unwrap_or(6.0) * s;
        self.radius = cx.style.extra_f32("tab_radius").unwrap_or(6.0) * s;
        let probe = cx.text.measure("Ag", &style);
        self.text_h = probe.h;
        self.tab_h = probe.h + 2.0 * pad_v;
        let chrome = 2.0 * self.pad_x + self.close_w;
        let desired: Vec<f32> = self
            .tabs
            .iter()
            .map(|t| cx.text.measure(&t.title, &style).w + chrome)
            .collect();
        self.widths = desired
            .iter()
            .map(|w| w.min(self.max_w).max(self.min_w))
            .collect();
        let cap = width_cap(&self.widths, max.w, self.min_w);
        self.titles.clear();
        for ((t, w), desired) in self.tabs.iter().zip(&mut self.widths).zip(desired) {
            *w = w.min(cap);
            let title = if desired <= *w {
                t.title.clone()
            } else {
                truncate(cx.text, &t.title, &style, *w - chrome)
            };
            self.titles.push(title);
        }
        self.cross_w = cx.text.measure("×", &style).w;
        self.dot_w = cx.text.measure("●", &style).w;
        Size::new(self.content_width().min(max.w.max(0.0)), self.tab_h)
    }

    fn paint(&self, cx: &mut PaintCx<'_>) {
        self.viewport_w.set(cx.content.w);
        self.ensure_visible();
        let c = cx.content;
        let st = cx.text_style();
        let fg = st.color;
        let text_h = if self.text_h > 0.0 {
            self.text_h
        } else {
            st.size_px * 1.25
        };
        let sel_bg = cx
            .style
            .extra_color("selected_bg")
            .unwrap_or(fg.with_alpha(64));
        let hover_bg = cx
            .style
            .extra_color("hover_bg")
            .unwrap_or(fg.with_alpha(20));
        let dirty_fg = cx
            .style
            .extra_color("dirty_color")
            .unwrap_or(fg.with_alpha(200));
        let node_hover = cx.attrs.has("hover");
        cx.list.push(DrawCmd::PushClip(c));
        // While reordering, the others make room and the dragged tab follows
        // the pointer (painted last, on top).
        let preview = self.reorder_preview(c);
        let normal = match preview {
            Some(_) => Vec::new(),
            None => self.rects(c),
        };
        let mut order: Vec<usize> = (0..self.tabs.len()).collect();
        if let Some((d, ..)) = preview {
            order.retain(|&i| i != d);
            order.push(d);
        }
        for i in order {
            let rect = match &preview {
                Some((_, _, rects)) => rects[i],
                None => normal[i],
            };
            if rect.w < 0.5 {
                continue;
            }
            let dragging = preview.as_ref().is_some_and(|(d, ..)| *d == i);
            let selected = self.tabs[i].selected || self.tabs[i].also_selected || dragging;
            let hovered = node_hover && self.hover == Some(i) && preview.is_none();
            if selected || hovered {
                // Rounded-top rectangle: a rounded rect extended below the
                // tab and clipped to the tab's own rectangle.
                let r = self.radius.min(rect.w / 2.0).min(rect.h / 2.0);
                let bg = if selected { sel_bg } else { hover_bg };
                cx.list.push(DrawCmd::PushClip(rect));
                cx.list.push(DrawCmd::Rect {
                    rect: Rect::new(rect.x, rect.y, rect.w, rect.h + r),
                    color: bg,
                    radius: r,
                });
                cx.list.push(DrawCmd::PopClip);
            }
            let squeezed = self.squeezed(i, rect);
            if squeezed && rect.w <= self.stack(c.w) + 0.5 {
                // In a stack: just a line.
                let line = self.scale.max(1.0).round();
                let x = rect.x + ((rect.w - line) / 2.0).round();
                let inset = (rect.h * 0.2).round();
                cx.list.push(DrawCmd::Rect {
                    rect: Rect::new(x, rect.y + inset, line, rect.h - 2.0 * inset),
                    color: if self.tabs[i].dirty {
                        dirty_fg
                    } else {
                        fg.with_alpha(110)
                    },
                    radius: 0.0,
                });
                continue;
            }
            if squeezed {
                cx.list.push(DrawCmd::PushClip(rect));
            }
            let mut ts = st.clone();
            if self.tabs[i].transient {
                ts.italic = true;
            }
            let ty = rect.y + (rect.h - text_h) / 2.0;
            if let Some(title) = self.titles.get(i) {
                cx.list
                    .text(Point::new(rect.x + self.pad_x, ty), title.clone(), ts);
            }
            if squeezed {
                cx.list.push(DrawCmd::PopClip);
                continue;
            }
            let glyph = if hovered && !self.tabs[i].no_close {
                Some(("×", self.cross_w, fg))
            } else if self.tabs[i].dirty {
                Some(("●", self.dot_w, dirty_fg))
            } else {
                None
            };
            if let Some((g, gw, color)) = glyph {
                let gx = rect.right() - self.close_w + (self.close_w - gw) / 2.0;
                cx.list.text(
                    Point::new(gx, ty),
                    g,
                    TextStyle {
                        color,
                        ..st.clone()
                    },
                );
            }
        }
        cx.list.push(DrawCmd::PopClip);
    }

    fn event(&mut self, cx: &mut EventCx<'_>, ev: &Event) -> Handled {
        self.scale = cx.scale;
        self.viewport_w.set(cx.content.w);
        self.ensure_visible();
        let content = cx.content;
        match ev {
            Event::PointerMove(p) => {
                let hit = self.hit(*p, content);
                self.hover = match hit {
                    Some(TabHit::Tab(i)) | Some(TabHit::Close(i)) => Some(i),
                    None => None,
                };
                let mut started = None;
                if let Some(d) = &mut self.drag {
                    d.x = p.x;
                    d.y = p.y;
                    if !d.active && (d.x - d.start_x).abs() > DRAG_THRESHOLD * cx.scale {
                        d.active = true;
                        started = Some(d.id);
                    }
                }
                if let Some(id) = started {
                    cx.emit("drag_tab_start", json!({ "id": id }));
                }
                cx.request_paint();
                if hit.is_some() || self.drag.is_some() {
                    Handled::Yes
                } else {
                    Handled::No
                }
            }
            Event::PointerLeave => {
                if self.hover.is_some() {
                    self.hover = None;
                    cx.request_paint();
                }
                Handled::No
            }
            Event::PointerDown {
                pos,
                button,
                clicks,
                mods,
            } => {
                let hit = self.hit(*pos, content);
                self.hover = match hit {
                    Some(TabHit::Tab(i)) | Some(TabHit::Close(i)) => Some(i),
                    None => None,
                };
                let handled = match button {
                    MouseButton::Left => {
                        match hit {
                            Some(TabHit::Close(i)) => {
                                self.pending_close = Some(i);
                            }
                            Some(TabHit::Tab(i)) if mods.primary() => {
                                let id = self.tabs[i].id;
                                cx.emit("toggle_tab_selection", json!({ "id": id }));
                            }
                            Some(TabHit::Tab(i)) => {
                                self.select_index(i);
                                let id = self.tabs[i].id;
                                cx.emit("select_tab", json!({ "id": id }));
                                self.drag = Some(Drag {
                                    id,
                                    index: i,
                                    start_x: pos.x,
                                    x: pos.x,
                                    y: pos.y,
                                    active: false,
                                });
                            }
                            None => {
                                if content.contains(*pos) && *clicks >= 2 {
                                    cx.emit("new_file", json!({}));
                                }
                            }
                        }
                        true
                    }
                    MouseButton::Middle => match hit {
                        Some(TabHit::Tab(i)) | Some(TabHit::Close(i)) => {
                            let id = self.tabs[i].id;
                            cx.emit("close_tab", json!({ "id": id }));
                            true
                        }
                        None => false,
                    },
                    MouseButton::Right => match hit {
                        Some(TabHit::Tab(i)) | Some(TabHit::Close(i)) => {
                            cx.emit(
                                "tab_context_menu",
                                json!({ "id": self.tabs[i].id, "x": pos.x, "y": pos.y }),
                            );
                            true
                        }
                        None => false,
                    },
                };
                cx.request_paint();
                if handled { Handled::Yes } else { Handled::No }
            }
            Event::PointerUp {
                pos,
                button: MouseButton::Left,
                ..
            } => {
                if let Some(pc) = self.pending_close.take() {
                    if self.hit(*pos, content) == Some(TabHit::Close(pc)) {
                        let id = self.tabs[pc].id;
                        cx.emit("close_tab", json!({ "id": id }));
                    }
                    cx.request_paint();
                    return Handled::Yes;
                }
                if let Some(d) = self.drag.take() {
                    // Released well outside the strip (the app may drop the
                    // tab into another group): no reorder.
                    if d.active && !self.outside(pos.x, pos.y, content) {
                        let new_index = self.reorder_index(d.index, pos.x, content);
                        if new_index != d.index {
                            let id = self.tabs[d.index].id;
                            cx.emit("move_tab", json!({ "id": id, "index": new_index }));
                        }
                    }
                    cx.request_paint();
                    return Handled::Yes;
                }
                Handled::Yes
            }
            Event::Scroll { pos, delta } => {
                if !content.contains(*pos) {
                    return Handled::No;
                }
                // Horizontal trackpad scroll uses delta.x, a wheel delta.y.
                let d = if delta.x != 0.0 { delta.x } else { delta.y };
                if d != 0.0 {
                    let old = self.scroll_offset();
                    self.set_scroll_offset(old + d);
                    if self.scroll_offset() != old {
                        cx.request_paint();
                    }
                }
                Handled::Yes
            }
            _ => Handled::No,
        }
    }

    widget_any!();
}

/// The app creates the strip node with this element class.
pub const TABSET_CLASS: &str = "tabset_control";
