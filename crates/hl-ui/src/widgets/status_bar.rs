//! The status bar (Sublime's `status_bar`): one self-painted node at the
//! bottom of the window, no children.
//!
//! # Model
//!
//! The **left side** shows, in order: an optional transient *message*
//! ([`StatusBar::set_message`]; the app expires it by passing the current
//! time to [`StatusBar::tick`]), the key/value *status* entries set by
//! plugins ([`StatusBar::set_status`] / [`StatusBar::erase_status`], shown
//! sorted by key like Sublime's `view.set_status`), and the caret *position*
//! text ([`StatusBar::set_position`], e.g. `"Line 12, Column 5"`).
//!
//! The **centre** shows an optional *warning* ([`StatusBar::set_warning`],
//! e.g. the app's memory warning), bold in the `warning_fg` `extra` colour
//! (fallback: red). It is centred in the bar and moved, if needed, into the
//! free space between the left and right items; it is hidden when it does
//! not fit there.
//!
//! The **right side** shows four clickable segments — indentation, line
//! endings, encoding, syntax — set with [`StatusBar::set_indentation`],
//! [`StatusBar::set_line_endings`], [`StatusBar::set_encoding`] and
//! [`StatusBar::set_syntax`]. An empty segment text hides the segment.
//!
//! # Painting
//!
//! Segments are text runs separated by the `segment_gap` `extra` style
//! property (logical px, default 16). Right segments are right-aligned, left
//! segments run from the left edge of the content box. When space is short,
//! left status entries are dropped first (highest key first), then the
//! message is truncated with `"…"`, and the message is dropped entirely if
//! even `"…"` does not fit; the position text is always kept. Hovering a
//! right segment paints the `hover_bg` `extra` colour behind it (fallback:
//! the text colour at low alpha).
//!
//! `paint` has no text measurer, so [`Widget::measure`] measures every
//! segment and caches the placed layout (for a `Fill`-width node the
//! measure-time max width is exactly the final content width); paint and
//! event hit-testing reuse that cache.
//!
//! # Actions
//!
//! Clicking (press + release inside) a right segment emits `status_bar_menu`
//! with `{"segment": "indentation" | "line_endings" | "encoding" | "syntax",
//! "x", "y"}` in physical px. [`Event::PointerLeave`] clears the hover.
//!
//! # Measure
//!
//! Preferred height is one text line (plus the theme's content margins,
//! which the tree adds); preferred width is the natural width of all
//! segments capped at the available width. The bar is normally `Fill` in
//! width — see [`StatusBar::build`].

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use serde_json::json;

use crate::event::{Button as MouseButton, Event, Handled};
use crate::geom::{Point, Rect, Size};
use crate::paint::{DrawCmd, TextStyle};
use crate::tree::{EventCx, LayoutStyle, Length, MeasureCx, NodeId, PaintCx, Ui, Widget};
use crate::widget_any;

/// Default gap between segments, in logical px.
const DEFAULT_SEGMENT_GAP: f32 = 16.0;

/// Alpha of the fallback hover background (the text colour at this alpha).
const HOVER_BG_ALPHA: u8 = 24;

/// The warning colour when the theme sets no `warning_fg`.
const WARNING_FG: hl_style::Rgba = hl_style::Rgba::rgb(0xe5, 0x48, 0x4d);

/// A clickable right-side segment of the status bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Segment {
    /// Indentation, e.g. `"Spaces: 4"`.
    Indentation,
    /// Line endings, e.g. `"Unix"`.
    LineEndings,
    /// Encoding, e.g. `"UTF-8"`.
    Encoding,
    /// Syntax name, e.g. `"Rust"`.
    Syntax,
}

impl Segment {
    /// All segments, in display order (left to right).
    pub const ALL: [Segment; 4] = [
        Segment::Indentation,
        Segment::LineEndings,
        Segment::Encoding,
        Segment::Syntax,
    ];

    /// The segment name used in the `status_bar_menu` action args.
    pub fn name(&self) -> &'static str {
        match self {
            Segment::Indentation => "indentation",
            Segment::LineEndings => "line_endings",
            Segment::Encoding => "encoding",
            Segment::Syntax => "syntax",
        }
    }
}

/// A line-ending flavour; Sublime shows these names in the status bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineEnding {
    /// `"Unix"` (`\n`).
    Unix,
    /// `"Windows"` (`\r\n`).
    Windows,
    /// `"Mac OS 9"` (`\r`).
    MacOs9,
}

impl LineEnding {
    /// The label shown in the status bar.
    pub fn label(&self) -> &'static str {
        match self {
            LineEnding::Unix => "Unix",
            LineEnding::Windows => "Windows",
            LineEnding::MacOs9 => "Mac OS 9",
        }
    }
}

/// The transient message and its expiry instant.
#[derive(Clone, Debug)]
struct Message {
    text: String,
    expires: Instant,
}

/// What a left-side item is, for the narrow-space dropping order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Message,
    Status,
    Position,
    Right,
}

/// A segment before placement.
#[derive(Clone, Debug)]
struct Raw {
    text: String,
    seg: Option<Segment>,
    kind: Kind,
}

/// A placed segment; `x` is relative to the content box's left edge.
#[derive(Clone, Debug)]
struct Placed {
    text: String,
    seg: Option<Segment>,
    x: f32,
    w: f32,
}

/// The layout cached by [`Widget::measure`] for paint and hit-testing.
#[derive(Debug, Default)]
struct CachedLayout {
    line_h: f32,
    items: Vec<Placed>,
    /// The warning and its `x` (relative to the content box), if it fits.
    warning: Option<(String, f32)>,
}

/// Where a warning `w` px wide goes in a bar `avail_w` px wide: centred,
/// then moved into the free space between the placed left items and the
/// placed right segments (keeping `gap` to each). `None` if it does not fit.
fn place_warning(placed: &[Placed], avail_w: f32, gap: f32, w: f32) -> Option<f32> {
    let left_end = placed
        .iter()
        .filter(|p| p.seg.is_none())
        .map(|p| p.x + p.w + gap)
        .fold(0.0, f32::max);
    let right_start = placed
        .iter()
        .filter(|p| p.seg.is_some())
        .map(|p| p.x - gap)
        .fold(avail_w, f32::min);
    if right_start - left_end < w {
        return None;
    }
    Some(((avail_w - w) / 2.0).clamp(left_end, right_start - w))
}

/// Lay out `items` within `avail_w` px: right segments right-aligned, left
/// segments from the left, `gap` between neighbours. When the left side does
/// not fit, status entries are dropped (highest key first), then the message
/// is truncated with `"…"` (dropped entirely if even `"…"` does not fit); the
/// position text is always kept. `width_of` measures text in physical px.
fn place(
    mut items: Vec<Raw>,
    avail_w: f32,
    gap: f32,
    width_of: &mut dyn FnMut(&str) -> f32,
) -> Vec<Placed> {
    let mut w: Vec<f32> = items.iter().map(|it| width_of(&it.text)).collect();
    let right: Vec<usize> = (0..items.len())
        .filter(|&i| items[i].seg.is_some())
        .collect();
    let mut left: Vec<usize> = (0..items.len())
        .filter(|&i| items[i].seg.is_none())
        .collect();
    let right_total =
        right.iter().map(|&i| w[i]).sum::<f32>() + gap * right.len().saturating_sub(1) as f32;
    let sep = if left.is_empty() || right.is_empty() {
        0.0
    } else {
        gap
    };
    let left_avail = (avail_w - right_total - sep).max(0.0);
    let total = |idx: &[usize], w: &[f32]| {
        idx.iter().map(|&i| w[i]).sum::<f32>() + gap * idx.len().saturating_sub(1) as f32
    };
    while total(&left, &w) > left_avail {
        match left.iter().rposition(|&i| items[i].kind == Kind::Status) {
            Some(p) => {
                left.remove(p);
            }
            None => break,
        }
    }
    if total(&left, &w) > left_avail
        && let Some(&mi) = left.iter().find(|&&i| items[i].kind == Kind::Message)
    {
        let msg_avail = left_avail - (total(&left, &w) - w[mi]);
        let chars: Vec<char> = items[mi].text.chars().collect();
        let mut truncated = None;
        for k in (0..chars.len()).rev() {
            let mut cand: String = chars[..k].iter().collect();
            cand.push('…');
            if width_of(&cand) <= msg_avail {
                truncated = Some(cand);
                break;
            }
        }
        match truncated {
            Some(cand) => {
                w[mi] = width_of(&cand);
                items[mi].text = cand;
            }
            None => {
                left.retain(|&i| i != mi);
            }
        }
    }
    let mut placed = Vec::with_capacity(items.len());
    let mut x = 0.0;
    for &i in &left {
        placed.push(Placed {
            text: items[i].text.clone(),
            seg: None,
            x,
            w: w[i],
        });
        x += w[i] + gap;
    }
    let mut x = avail_w;
    for &i in right.iter().rev() {
        x -= w[i];
        placed.push(Placed {
            text: items[i].text.clone(),
            seg: items[i].seg,
            x,
            w: w[i],
        });
        x -= gap;
    }
    placed
}

/// The status bar widget. See the [module docs](self).
#[derive(Debug)]
pub struct StatusBar {
    message: Option<Message>,
    statuses: BTreeMap<String, String>,
    position: String,
    indentation: String,
    line_endings: String,
    encoding: String,
    syntax: String,
    warning: String,
    hover: Option<Segment>,
    pressed: Option<Segment>,
    layout: RefCell<CachedLayout>,
}

impl Default for StatusBar {
    fn default() -> Self {
        Self::new()
    }
}

impl StatusBar {
    /// An empty status bar.
    pub fn new() -> Self {
        Self {
            message: None,
            statuses: BTreeMap::new(),
            position: String::new(),
            indentation: String::new(),
            line_endings: String::new(),
            encoding: String::new(),
            syntax: String::new(),
            warning: String::new(),
            hover: None,
            pressed: None,
            layout: RefCell::new(CachedLayout::default()),
        }
    }

    /// Add a status bar node (class `status_bar`, filling the parent's width
    /// and one line high) under `parent`. Returns the node.
    pub fn build(ui: &mut Ui, parent: NodeId) -> NodeId {
        ui.add(
            parent,
            "status_bar",
            LayoutStyle {
                width: Length::Fill(1.0),
                height: Length::Fit,
                clip: true,
                ..LayoutStyle::default()
            },
            Self::new(),
        )
        .expect("status bar parent must exist")
    }

    // ---- transient message ----

    /// Show a transient `message` for `duration`. It expires when
    /// [`tick`](Self::tick) is called with an instant at or past this call's
    /// time plus `duration`. An empty text clears the message.
    pub fn set_message(&mut self, text: impl Into<String>, duration: Duration) {
        let text = text.into();
        self.message = if text.is_empty() {
            None
        } else {
            Some(Message {
                text,
                expires: Instant::now() + duration,
            })
        };
    }

    /// Clear the transient message.
    pub fn clear_message(&mut self) {
        self.message = None;
    }

    /// The transient message, if one is showing.
    pub fn message(&self) -> Option<&str> {
        self.message.as_ref().map(|m| m.text.as_str())
    }

    /// Expire the message if `now` is at or past its deadline. Returns true
    /// if a message expired. The app calls this every frame with the current
    /// time (an [`Instant`]), which keeps the widget deterministic in tests.
    pub fn tick(&mut self, now: Instant) -> bool {
        if self.message.as_ref().is_some_and(|m| now >= m.expires) {
            self.message = None;
            true
        } else {
            false
        }
    }

    // ---- plugin status entries ----

    /// Set a status entry, shown sorted by `key` (like Sublime's
    /// `view.set_status`). An empty `text` erases the entry.
    pub fn set_status(&mut self, key: impl Into<String>, text: impl Into<String>) {
        let key = key.into();
        let text = text.into();
        if text.is_empty() {
            self.statuses.remove(&key);
        } else {
            self.statuses.insert(key, text);
        }
    }

    /// Erase the status entry `key`.
    pub fn erase_status(&mut self, key: &str) {
        self.statuses.remove(key);
    }

    /// The text of status entry `key`, if set.
    pub fn status(&self, key: &str) -> Option<&str> {
        self.statuses.get(key).map(String::as_str)
    }

    /// All status entries, sorted by key.
    pub fn statuses(&self) -> impl Iterator<Item = (&str, &str)> {
        self.statuses.iter().map(|(k, v)| (k.as_str(), v.as_str()))
    }

    /// The status entries map (sorted by key when shown).
    pub fn status_entries(&self) -> &BTreeMap<String, String> {
        &self.statuses
    }

    /// Replace all status entries at once (shown sorted by key), e.g. from
    /// the active view's `view.set_status` map.
    pub fn set_status_entries(&mut self, entries: &BTreeMap<String, String>) {
        self.statuses = entries.clone();
    }

    // ---- caret position ----

    /// Set the caret position text shown after the status entries, e.g.
    /// `"Line 12, Column 5"`.
    pub fn set_position(&mut self, text: impl Into<String>) {
        self.position = text.into();
    }

    /// The caret position text.
    pub fn position(&self) -> &str {
        &self.position
    }

    // ---- right segments ----

    /// Set the indentation segment text, e.g. `"Spaces: 4"`. Empty hides it.
    pub fn set_indentation(&mut self, text: impl Into<String>) {
        self.indentation = text.into();
    }

    /// The indentation segment text.
    pub fn indentation(&self) -> &str {
        &self.indentation
    }

    /// Show `"Spaces: {n}"` in the indentation segment.
    pub fn set_indentation_spaces(&mut self, n: u32) {
        self.indentation = format!("Spaces: {n}");
    }

    /// Show `"Tab Size: {n}"` in the indentation segment.
    pub fn set_tab_size(&mut self, n: u32) {
        self.indentation = format!("Tab Size: {n}");
    }

    /// Set the line-endings segment text, e.g. `"Unix"`. Empty hides it.
    pub fn set_line_endings(&mut self, text: impl Into<String>) {
        self.line_endings = text.into();
    }

    /// The line-endings segment text.
    pub fn line_endings(&self) -> &str {
        &self.line_endings
    }

    /// Set the line-endings segment from a [`LineEnding`] (Sublime's names).
    pub fn set_line_ending(&mut self, le: LineEnding) {
        self.line_endings = le.label().to_string();
    }

    /// Set the encoding segment text, e.g. `"UTF-8"`. Empty hides it.
    pub fn set_encoding(&mut self, text: impl Into<String>) {
        self.encoding = text.into();
    }

    /// The encoding segment text.
    pub fn encoding(&self) -> &str {
        &self.encoding
    }

    /// Set the syntax segment text, e.g. `"Rust"`. Empty hides it.
    pub fn set_syntax(&mut self, text: impl Into<String>) {
        self.syntax = text.into();
    }

    /// The syntax segment text.
    pub fn syntax(&self) -> &str {
        &self.syntax
    }

    // ---- centre warning ----

    /// Set the warning shown in the centre (in red). Empty hides it.
    pub fn set_warning(&mut self, text: impl Into<String>) {
        self.warning = text.into();
    }

    /// The warning text (empty when none shows).
    pub fn warning(&self) -> &str {
        &self.warning
    }

    // ---- geometry ----

    /// The right segment under `pos` (physical px), given the node's content
    /// rectangle from the last layout.
    pub fn segment_at(&self, pos: Point, content: Rect) -> Option<Segment> {
        let layout = self.layout.borrow();
        layout
            .items
            .iter()
            .filter(|p| p.seg.is_some())
            .find(|p| Rect::new(content.x + p.x, content.y, p.w, content.h).contains(pos))
            .and_then(|p| p.seg)
    }

    /// The currently hovered right segment, if any.
    pub fn hovered_segment(&self) -> Option<Segment> {
        self.hover
    }

    /// All segments as raw items: message, statuses (sorted), position, then
    /// the non-empty right segments in display order.
    fn raw_items(&self) -> Vec<Raw> {
        let mut items = Vec::new();
        if let Some(m) = &self.message {
            items.push(Raw {
                text: m.text.clone(),
                seg: None,
                kind: Kind::Message,
            });
        }
        for value in self.statuses.values() {
            items.push(Raw {
                text: value.clone(),
                seg: None,
                kind: Kind::Status,
            });
        }
        if !self.position.is_empty() {
            items.push(Raw {
                text: self.position.clone(),
                seg: None,
                kind: Kind::Position,
            });
        }
        for seg in Segment::ALL {
            let text = match seg {
                Segment::Indentation => &self.indentation,
                Segment::LineEndings => &self.line_endings,
                Segment::Encoding => &self.encoding,
                Segment::Syntax => &self.syntax,
            };
            if !text.is_empty() {
                items.push(Raw {
                    text: text.clone(),
                    seg: Some(seg),
                    kind: Kind::Right,
                });
            }
        }
        items
    }
}

impl Widget for StatusBar {
    fn measure(&mut self, cx: &mut MeasureCx<'_>, max: Size) -> Size {
        let ts = cx.text_style();
        let gap = cx
            .style
            .extra_f32("segment_gap")
            .unwrap_or(DEFAULT_SEGMENT_GAP)
            * cx.scale;
        let text = &mut *cx.text;
        let items = self.raw_items();
        let natural: f32 = items
            .iter()
            .map(|it| text.measure(&it.text, &ts).w)
            .sum::<f32>()
            + gap * items.len().saturating_sub(1) as f32;
        let avail = max.w.max(0.0);
        let line_h = text.measure("Ag", &ts).h;
        let placed = place(items, avail, gap, &mut |t| text.measure(t, &ts).w);
        let warning = (!self.warning.is_empty())
            .then(|| {
                let bold = TextStyle {
                    bold: true,
                    ..ts.clone()
                };
                let w = text.measure(&self.warning, &bold).w;
                place_warning(&placed, avail, gap, w).map(|x| (self.warning.clone(), x))
            })
            .flatten();
        *self.layout.borrow_mut() = CachedLayout {
            line_h,
            items: placed,
            warning,
        };
        Size::new(natural.min(avail), line_h)
    }

    fn paint(&self, cx: &mut PaintCx<'_>) {
        let ts = cx.text_style();
        let content = cx.content;
        let layout = self.layout.borrow();
        let line_h = if layout.line_h > 0.0 {
            layout.line_h
        } else {
            ts.size_px * 1.25
        };
        let y = content.y + (content.h - line_h) / 2.0;
        let hover_bg = cx
            .style
            .extra_color("hover_bg")
            .unwrap_or_else(|| ts.color.with_alpha(HOVER_BG_ALPHA));
        cx.list.push(DrawCmd::PushClip(content));
        for item in &layout.items {
            let x = content.x + item.x;
            if item.seg.is_some() && self.hover == item.seg {
                cx.list
                    .rect(Rect::new(x, content.y, item.w, content.h), hover_bg);
            }
            cx.list
                .text(Point::new(x, y), item.text.clone(), ts.clone());
        }
        if let Some((text, x)) = &layout.warning {
            let style = TextStyle {
                color: cx.style.extra_color("warning_fg").unwrap_or(WARNING_FG),
                bold: true,
                ..ts.clone()
            };
            cx.list
                .text(Point::new(content.x + x, y), text.clone(), style);
        }
        cx.list.push(DrawCmd::PopClip);
    }

    fn event(&mut self, cx: &mut EventCx<'_>, ev: &Event) -> Handled {
        match ev {
            Event::PointerMove(p) => {
                let seg = self.segment_at(*p, cx.content);
                if seg != self.hover {
                    self.hover = seg;
                    cx.request_paint();
                }
                Handled::No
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
                button: MouseButton::Left,
                ..
            } => {
                self.pressed = self.segment_at(*pos, cx.content);
                if self.pressed.is_some() {
                    Handled::Yes
                } else {
                    Handled::No
                }
            }
            Event::PointerUp {
                pos,
                button: MouseButton::Left,
                ..
            } => {
                let seg = self.segment_at(*pos, cx.content);
                match (self.pressed.take(), seg) {
                    (Some(a), Some(b)) if a == b => {
                        cx.emit(
                            "status_bar_menu",
                            json!({ "segment": b.name(), "x": pos.x, "y": pos.y }),
                        );
                        Handled::Yes
                    }
                    (Some(_), _) => Handled::Yes,
                    (None, _) => Handled::No,
                }
            }
            _ => Handled::No,
        }
    }

    widget_any!();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bar() -> StatusBar {
        let mut b = StatusBar::new();
        b.set_message("msg", Duration::from_secs(60));
        b.set_position("Line 1, Column 1");
        b.set_syntax("Rust");
        b
    }

    #[test]
    fn status_entries_are_shown_sorted_by_key_after_the_message() {
        let mut b = bar();
        let mut entries = BTreeMap::new();
        entries.insert("zz".to_string(), "last".to_string());
        entries.insert("aa".to_string(), "first".to_string());
        entries.insert("mm".to_string(), "mid".to_string());
        b.set_status_entries(&entries);
        assert_eq!(
            b.statuses().map(|(k, _)| k).collect::<Vec<_>>(),
            ["aa", "mm", "zz"]
        );
        let items = b.raw_items();
        let texts: Vec<&str> = items.iter().map(|r| r.text.as_str()).collect();
        // message, statuses (sorted), position, then the right segments.
        assert_eq!(
            texts,
            ["msg", "first", "mid", "last", "Line 1, Column 1", "Rust"]
        );
        // set_status still adds one entry (and erases on empty text).
        b.set_status("bb", "second");
        assert_eq!(b.status("bb"), Some("second"));
        b.set_status("bb", "");
        assert_eq!(b.status("bb"), None);
        // Replacing the entries drops the old ones.
        let mut one = BTreeMap::new();
        one.insert("aa".to_string(), "only".to_string());
        b.set_status_entries(&one);
        assert_eq!(b.statuses().collect::<Vec<_>>(), [("aa", "only")]);
    }

    fn placed(x: f32, w: f32, right: bool) -> Placed {
        Placed {
            text: String::new(),
            seg: right.then_some(Segment::Syntax),
            x,
            w,
        }
    }

    #[test]
    fn the_warning_is_centred_when_there_is_room() {
        // Left item 0..100, right item 900..1000, warning 200 wide.
        let items = [placed(0.0, 100.0, false), placed(900.0, 100.0, true)];
        assert_eq!(place_warning(&items, 1000.0, 10.0, 200.0), Some(400.0));
        assert_eq!(place_warning(&[], 1000.0, 10.0, 200.0), Some(400.0));
    }

    #[test]
    fn the_warning_moves_aside_for_long_left_text_or_hides() {
        // Left text up to 550: the warning starts after it and the gap.
        let items = [placed(0.0, 550.0, false), placed(900.0, 100.0, true)];
        assert_eq!(place_warning(&items, 1000.0, 10.0, 200.0), Some(560.0));
        // Right segments from 300: it ends before them.
        let items = [placed(300.0, 700.0, true)];
        assert_eq!(place_warning(&items, 1000.0, 10.0, 200.0), Some(90.0));
        // No room between them: hidden.
        let items = [placed(0.0, 500.0, false), placed(600.0, 400.0, true)];
        assert_eq!(place_warning(&items, 1000.0, 10.0, 200.0), None);
    }

    #[test]
    fn the_warning_is_set_and_cleared() {
        let mut b = StatusBar::new();
        assert_eq!(b.warning(), "");
        b.set_warning("Memory high");
        assert_eq!(b.warning(), "Memory high");
        b.set_warning("");
        assert_eq!(b.warning(), "");
    }

    #[test]
    fn narrow_bar_drops_status_entries_highest_key_first() {
        let mut b = StatusBar::new();
        b.set_status("a", "AAAA");
        b.set_status("b", "BBBB");
        b.set_position("P");
        let items = b.raw_items();
        // 10 px per char, 30 px available, 4 px gap: only "P" fits.
        let placed = place(items, 30.0, 4.0, &mut |t: &str| {
            t.chars().count() as f32 * 10.0
        });
        let texts: Vec<&str> = placed.iter().map(|p| p.text.as_str()).collect();
        assert_eq!(texts, ["P"]);
    }
}
