//! A single-line text input (Sublime's `text_line_control`).
//!
//! Used by the quick panel, the find panel and the input panel. The widget
//! owns a small model (a `String`, a character-offset caret and a selection
//! anchor) and handles plain editing itself. Everything that is the *parent's*
//! business bubbles: `Enter`, `Escape`, `Up`, `Down`, `PageUp`, `PageDown`,
//! `Tab` and unknown shortcuts return [`Handled::No`].
//!
//! # Keys
//!
//! `Left`/`Right` (+`shift` extends, +`alt` by word, +primary to line
//! start/end), `Home`/`End`, `Backspace`/`Delete` (+`alt` by word, +primary to
//! line start/end), primary+`A` select all. Pointer: click places the caret,
//! drag selects, double click selects a word, triple click everything.
//!
//! # Clipboard
//!
//! The clipboard is app-level. Primary+`C` / primary+`X` emit the actions
//! `copy` / `cut` with `{"text": <selected text>}` (`cut` also deletes the
//! selection); nothing happens without a selection. Primary+`V` is not
//! handled (bubbles); the app reads the clipboard and calls
//! [`TextLine::insert_text`].
//!
//! # Change tracking
//!
//! [`TextLine::generation`] increases on every text change (including
//! [`set_text`](TextLine::set_text) and [`insert_text`](TextLine::insert_text));
//! [`take_changed`](TextLine::take_changed) is a poll-and-clear flag. If
//! [`on_change`](TextLine::with_on_change) is set, edits made by *events* also
//! emit that command with `{"text": …}` (programmatic changes never emit).
//!
//! # Measuring and scrolling
//!
//! `paint` has no text measurer, so [`measure`](Widget::measure) caches the x
//! offset of every character boundary. The cache is keyed on the text
//! generation and font size; after an edit the widget requests layout, which
//! refreshes it. Until then (or if the tree was never laid out) paint falls
//! back to `0.6 × size` per character. The horizontal scroll offset is
//! updated during `paint` (through a `Cell`) so the caret stays visible.

use std::cell::Cell;

use hl_style::Rgba;
use serde_json::json;

use crate::event::{Button as MouseButton, Event, Handled, KeyCode, KeyInput};
use crate::geom::{Point, Rect, Size};
use crate::style::ElementStyle;
use crate::tree::{EventCx, MeasureCx, PaintCx, Widget};

/// Reads a `#rrggbb[aa]` colour from a style's `extra` properties.
pub(crate) fn extra_color(style: &ElementStyle, key: &str) -> Option<Rgba> {
    style
        .extra
        .get(key)
        .and_then(|v| v.as_str())
        .and_then(Rgba::from_hex)
}

/// A single-line text input.
#[derive(Debug)]
pub struct TextLine {
    text: String,
    caret: usize,
    anchor: usize,
    placeholder: String,
    on_change: Option<String>,
    generation: u64,
    changed: bool,
    /// x offsets of every char boundary (len = chars + 1) from `measure`.
    offsets: Vec<f32>,
    offsets_gen: Option<u64>,
    size_px: f32,
    line_h: f32,
    scroll: Cell<f32>,
}

impl Default for TextLine {
    fn default() -> Self {
        Self::new()
    }
}

fn class(c: char) -> u8 {
    if c.is_whitespace() {
        0
    } else if c.is_alphanumeric() || c == '_' {
        1
    } else {
        2
    }
}

fn word_left(chars: &[char], mut i: usize) -> usize {
    while i > 0 && class(chars[i - 1]) == 0 {
        i -= 1;
    }
    if i > 0 {
        let k = class(chars[i - 1]);
        while i > 0 && class(chars[i - 1]) == k {
            i -= 1;
        }
    }
    i
}

fn word_right(chars: &[char], mut i: usize) -> usize {
    let n = chars.len();
    while i < n && class(chars[i]) == 0 {
        i += 1;
    }
    if i < n {
        let k = class(chars[i]);
        while i < n && class(chars[i]) == k {
            i += 1;
        }
    }
    i
}

impl TextLine {
    /// An empty input.
    pub fn new() -> Self {
        Self {
            text: String::new(),
            caret: 0,
            anchor: 0,
            placeholder: String::new(),
            on_change: None,
            generation: 0,
            changed: false,
            offsets: Vec::new(),
            offsets_gen: None,
            size_px: 13.0,
            line_h: 0.0,
            scroll: Cell::new(0.0),
        }
    }

    /// Dim text shown while the input is empty.
    pub fn with_placeholder(mut self, text: impl Into<String>) -> Self {
        self.placeholder = text.into();
        self
    }

    /// Emit `command` with `{"text": …}` after every event-driven edit.
    pub fn with_on_change(mut self, command: impl Into<String>) -> Self {
        self.on_change = Some(command.into());
        self
    }

    /// Initial text (caret at the end).
    pub fn with_text(mut self, text: impl Into<String>) -> Self {
        self.set_text(text);
        self.changed = false;
        self
    }

    /// The current text.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The placeholder text.
    pub fn placeholder(&self) -> &str {
        &self.placeholder
    }

    /// Replace the placeholder text (shown while the input is empty).
    pub fn set_placeholder(&mut self, text: impl Into<String>) {
        self.placeholder = text.into();
    }

    /// Replace the text; the caret goes to the end and the selection clears.
    /// Bumps the generation but never emits `on_change`.
    pub fn set_text(&mut self, text: impl Into<String>) {
        self.text = text.into();
        self.text.retain(|c| !c.is_control());
        self.caret = self.len();
        self.anchor = self.caret;
        self.bump();
    }

    /// Insert `s` at the caret, replacing the selection (control characters
    /// are dropped). Use for clipboard paste. Never emits `on_change`.
    pub fn insert_text(&mut self, s: &str) {
        let s: String = s.chars().filter(|c| !c.is_control()).collect();
        if s.is_empty() {
            return;
        }
        let (lo, hi) = self.sel_range();
        self.replace(lo, hi, &s);
    }

    /// Text generation: increases on every text change.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// True if the text changed since the last call; clears the flag.
    pub fn take_changed(&mut self) -> bool {
        std::mem::take(&mut self.changed)
    }

    /// Caret position as a character offset.
    pub fn caret(&self) -> usize {
        self.caret
    }

    /// Move the caret to character offset `pos` (clamped), clearing the selection.
    pub fn set_caret(&mut self, pos: usize) {
        self.caret = pos.min(self.len());
        self.anchor = self.caret;
    }

    /// The selection as an ordered character range, if non-empty.
    pub fn selection(&self) -> Option<(usize, usize)> {
        (self.caret != self.anchor).then(|| self.sel_range())
    }

    /// Select `[anchor, caret)` (clamped); the caret ends at `caret`.
    pub fn select(&mut self, anchor: usize, caret: usize) {
        self.anchor = anchor.min(self.len());
        self.caret = caret.min(self.len());
    }

    /// Select everything.
    pub fn select_all(&mut self) {
        self.select(0, self.len());
    }

    /// The selected text, if any.
    pub fn selected_text(&self) -> Option<String> {
        let (lo, hi) = self.selection()?;
        Some(self.text.chars().skip(lo).take(hi - lo).collect())
    }

    fn len(&self) -> usize {
        self.text.chars().count()
    }

    fn sel_range(&self) -> (usize, usize) {
        (self.caret.min(self.anchor), self.caret.max(self.anchor))
    }

    fn byte(&self, ch: usize) -> usize {
        self.text
            .char_indices()
            .nth(ch)
            .map_or(self.text.len(), |(b, _)| b)
    }

    fn bump(&mut self) {
        self.generation += 1;
        self.changed = true;
    }

    fn replace(&mut self, lo: usize, hi: usize, s: &str) {
        let (bl, bh) = (self.byte(lo), self.byte(hi));
        self.text.replace_range(bl..bh, s);
        self.caret = lo + s.chars().count();
        self.anchor = self.caret;
        self.bump();
    }

    fn move_to(&mut self, pos: usize, extend: bool) {
        self.caret = pos.min(self.len());
        if !extend {
            self.anchor = self.caret;
        }
    }

    fn x_of(&self, i: usize, size_px: f32) -> f32 {
        if self.offsets_gen == Some(self.generation) && self.offsets.len() == self.len() + 1 {
            self.offsets[i.min(self.offsets.len() - 1)]
        } else {
            i as f32 * size_px * 0.6
        }
    }

    fn index_at(&self, x: f32, size_px: f32) -> usize {
        let mut best = (0, f32::MAX);
        for i in 0..=self.len() {
            let d = (self.x_of(i, size_px) - x).abs();
            if d < best.1 {
                best = (i, d);
            }
        }
        best.0
    }

    fn chars(&self) -> Vec<char> {
        self.text.chars().collect()
    }

    /// Run `edit`; if the text changed, emit `on_change` and request layout.
    fn edited(&mut self, cx: &mut EventCx<'_>, before: u64) {
        if self.generation != before {
            if let Some(cmd) = &self.on_change {
                cx.emit(cmd.clone(), json!({ "text": self.text }));
            }
            // Containers (quick panel, find panel) can react without polling.
            cx.notify_parent("text_changed", json!({ "text": self.text }));
            cx.request_layout();
        }
        cx.request_paint();
    }

    fn key(&mut self, cx: &mut EventCx<'_>, k: KeyInput) -> Handled {
        let m = k.mods;
        let (extend, word, line) = (m.shift, m.alt, m.primary());
        let before = self.generation;
        let n = self.len();
        match k.code {
            KeyCode::Left => {
                if let (Some((lo, _)), false, false, false) = (self.selection(), extend, word, line)
                {
                    self.move_to(lo, false);
                } else {
                    let t = if line {
                        0
                    } else if word {
                        word_left(&self.chars(), self.caret)
                    } else {
                        self.caret.saturating_sub(1)
                    };
                    self.move_to(t, extend);
                }
            }
            KeyCode::Right => {
                if let (Some((_, hi)), false, false, false) = (self.selection(), extend, word, line)
                {
                    self.move_to(hi, false);
                } else {
                    let t = if line {
                        n
                    } else if word {
                        word_right(&self.chars(), self.caret)
                    } else {
                        self.caret + 1
                    };
                    self.move_to(t, extend);
                }
            }
            KeyCode::Home => self.move_to(0, extend),
            KeyCode::End => self.move_to(n, extend),
            KeyCode::Backspace | KeyCode::Delete => {
                let back = k.code == KeyCode::Backspace;
                if let Some((lo, hi)) = self.selection() {
                    self.replace(lo, hi, "");
                } else {
                    let c = self.caret;
                    let (lo, hi) = match (back, line, word) {
                        (true, true, _) => (0, c),
                        (true, false, true) => (word_left(&self.chars(), c), c),
                        (true, false, false) => (c.saturating_sub(1), c),
                        (false, true, _) => (c, n),
                        (false, false, true) => (c, word_right(&self.chars(), c)),
                        (false, false, false) => (c, (c + 1).min(n)),
                    };
                    if lo < hi {
                        self.replace(lo, hi, "");
                    }
                }
            }
            KeyCode::Char(c) if line && !word => match c.to_ascii_lowercase() {
                'a' => self.select_all(),
                'c' | 'x' => {
                    let Some(text) = self.selected_text() else {
                        return Handled::No;
                    };
                    let cut = c.eq_ignore_ascii_case(&'x');
                    cx.emit(if cut { "cut" } else { "copy" }, json!({ "text": text }));
                    if cut {
                        let (lo, hi) = self.sel_range();
                        self.replace(lo, hi, "");
                    }
                }
                _ => return Handled::No,
            },
            _ => return Handled::No,
        }
        self.edited(cx, before);
        Handled::Yes
    }
}

impl Widget for TextLine {
    fn measure(&mut self, cx: &mut MeasureCx<'_>, _max: Size) -> Size {
        let style = cx.text_style();
        self.size_px = style.size_px;
        let chars = self.chars();
        let n = chars.len();
        let mut offsets = Vec::with_capacity(n + 1);
        offsets.push(0.0);
        if n <= 400 {
            let mut prefix = String::new();
            for ch in &chars {
                prefix.push(*ch);
                offsets.push(cx.text.measure(&prefix, &style).w);
            }
        } else {
            let mut x = 0.0;
            let mut buf = [0u8; 4];
            for ch in &chars {
                x += cx.text.measure(ch.encode_utf8(&mut buf), &style).w;
                offsets.push(x);
            }
        }
        self.offsets = offsets;
        self.offsets_gen = Some(self.generation);
        let probe = cx.text.measure("Ag", &style);
        self.line_h = probe.h;
        let w = if n == 0 {
            cx.text.measure(&self.placeholder, &style).w
        } else {
            self.offsets[n]
        };
        Size::new(w, probe.h)
    }

    fn paint(&self, cx: &mut PaintCx<'_>) {
        let style = cx.text_style();
        let size = style.size_px;
        let c = cx.content;
        let line_h = if self.line_h > 0.0 && size == self.size_px {
            self.line_h
        } else {
            size * 1.25
        };
        let y = c.y + (c.h - line_h) / 2.0;
        let total = self.x_of(self.len(), size);
        let caret_x = self.x_of(self.caret, size);
        // Keep the caret visible.
        let mut s = self.scroll.get();
        if total <= c.w {
            s = 0.0;
        } else {
            s = s.clamp(caret_x - c.w + 1.0, caret_x).max(0.0);
        }
        self.scroll.set(s);
        let ox = c.x - s;
        let fg = style.color;
        cx.list.push(crate::paint::DrawCmd::PushClip(c));
        if let Some((lo, hi)) = self.selection() {
            let mut sel = extra_color(cx.style, "selection_bg")
                .unwrap_or(Rgba::rgb(0x3a, 0x6f, 0xb0).with_alpha(170));
            if !cx.focused {
                sel = sel.with_alpha(sel.a / 2);
            }
            let (x0, x1) = (ox + self.x_of(lo, size), ox + self.x_of(hi, size));
            cx.list.rect(Rect::new(x0, y, x1 - x0, line_h), sel);
        }
        if self.text.is_empty() {
            let dim = fg.with_alpha((fg.a as f32 * 0.45) as u8);
            let mut ps = style.clone();
            ps.color = dim;
            cx.list
                .text(Point::new(c.x, y), self.placeholder.clone(), ps);
        } else {
            cx.list.text(Point::new(ox, y), self.text.clone(), style);
        }
        if cx.focused {
            let w = cx.scale.max(1.0);
            cx.list.rect(Rect::new(ox + caret_x, y, w, line_h), fg);
        }
        cx.list.push(crate::paint::DrawCmd::PopClip);
    }

    fn event(&mut self, cx: &mut EventCx<'_>, ev: &Event) -> Handled {
        match ev {
            Event::Key(k) => self.key(cx, *k),
            Event::Text(s) => {
                let before = self.generation;
                self.insert_text(s);
                if self.generation == before {
                    return Handled::No;
                }
                self.edited(cx, before);
                Handled::Yes
            }
            Event::PointerDown {
                pos,
                button: MouseButton::Left,
                clicks,
                mods,
            } => {
                let i = self.index_at(pos.x - cx.content.x + self.scroll.get(), self.size_px);
                match clicks {
                    1 => self.move_to(i, mods.shift),
                    2 => {
                        let chars = self.chars();
                        let n = chars.len();
                        let probe = i.min(n.saturating_sub(1));
                        if n > 0 {
                            let k = class(chars[probe]);
                            let (mut lo, mut hi) = (probe, probe + 1);
                            while lo > 0 && class(chars[lo - 1]) == k {
                                lo -= 1;
                            }
                            while hi < n && class(chars[hi]) == k {
                                hi += 1;
                            }
                            self.select(lo, hi);
                        }
                    }
                    _ => self.select_all(),
                }
                cx.request_paint();
                Handled::Yes
            }
            Event::PointerMove(pos) if cx.attrs.has("pressed") => {
                let i = self.index_at(pos.x - cx.content.x + self.scroll.get(), self.size_px);
                self.move_to(i, true);
                cx.request_paint();
                Handled::Yes
            }
            Event::PointerUp {
                button: MouseButton::Left,
                ..
            } => Handled::Yes,
            Event::FocusIn | Event::FocusOut => {
                cx.request_paint();
                Handled::Yes
            }
            _ => Handled::No,
        }
    }

    fn focusable(&self) -> bool {
        true
    }

    crate::widget_any!();
}
