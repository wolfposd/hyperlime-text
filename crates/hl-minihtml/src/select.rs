//! Text selection over a rendered [`Layout`]: hit-testing a point to a
//! character position, word bounds, the selected text and the rectangles
//! to highlight.
//!
//! The layout draws each word as its own [`DrawCmd::Text`]; [`text_runs`]
//! collects them, in document order, with the x offset of every character
//! boundary (measured with the same [`TextMeasure`] as the layout). A
//! [`TextPos`] is a run index plus a character offset in that run, so
//! positions order the way the text reads. Copied text joins runs on one
//! line with a space and starts a new line when a run begins left of, or
//! below, the previous one.

use hl_ui::{DrawCmd, Point, Rect, TextMeasure};

use crate::layout::Layout;

/// Words longer than this are measured char by char (summing advances)
/// rather than by prefix, to keep measuring linear.
const PREFIX_LIMIT: usize = 64;

/// One drawn word of text.
#[derive(Clone, Debug, PartialEq)]
pub struct TextRun {
    /// Where the word is drawn (layout coordinates).
    pub rect: Rect,
    /// The word.
    pub text: String,
    /// X offset (from `rect.x`) of each character boundary: `chars + 1`
    /// entries, the first 0 and the last the word's width.
    pub bounds: Vec<f32>,
}

impl TextRun {
    /// Number of characters.
    pub fn len(&self) -> usize {
        self.bounds.len().saturating_sub(1)
    }

    /// True for an empty word.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The character boundary nearest to `x` (layout coordinates).
    fn nearest(&self, x: f32) -> usize {
        let local = x - self.rect.x;
        let mut best = 0;
        let mut dist = f32::INFINITY;
        for (i, b) in self.bounds.iter().enumerate() {
            let d = (b - local).abs();
            if d < dist {
                dist = d;
                best = i;
            }
        }
        best
    }
}

/// A position in a layout's text: run index and character offset in it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TextPos {
    /// Index into [`Layout::texts`].
    pub run: usize,
    /// Character offset within the run (`0..=len`).
    pub ch: usize,
}

impl TextPos {
    /// A position.
    pub fn new(run: usize, ch: usize) -> TextPos {
        TextPos { run, ch }
    }
}

/// The text runs of `cmds`, in order, measured with `m`.
pub fn text_runs(cmds: &[DrawCmd], m: &mut dyn TextMeasure) -> Vec<TextRun> {
    let mut out = Vec::new();
    for c in cmds {
        let DrawCmd::Text {
            origin,
            text,
            style,
        } = c
        else {
            continue;
        };
        let size = m.measure(text, style);
        let n = text.chars().count();
        let mut bounds = Vec::with_capacity(n + 1);
        bounds.push(0.0);
        if n <= PREFIX_LIMIT {
            for (i, _) in text.char_indices().skip(1) {
                bounds.push(m.measure(&text[..i], style).w);
            }
        } else {
            let mut x = 0.0;
            let mut buf = [0u8; 4];
            for ch in text.chars().take(n - 1) {
                x += m.measure(ch.encode_utf8(&mut buf), style).w;
                bounds.push(x);
            }
        }
        if n > 0 {
            bounds.push(size.w);
        }
        out.push(TextRun {
            rect: Rect::new(origin.x, origin.y, size.w, size.h),
            text: text.clone(),
            bounds,
        });
    }
    out
}

/// True when run `b` starts a new line after run `a`.
fn new_line(a: &TextRun, b: &TextRun) -> bool {
    b.rect.x < a.rect.x || b.rect.y >= a.rect.y + a.rect.h * 0.5
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

impl Layout {
    /// The text position nearest to `p` (layout coordinates): the run on
    /// the closest line, then the closest character boundary. `None` when
    /// the layout has no text.
    pub fn hit_text(&self, p: Point) -> Option<TextPos> {
        let dist = |r: &Rect| {
            let dy = if p.y < r.y {
                r.y - p.y
            } else if p.y >= r.bottom() {
                p.y - r.bottom()
            } else {
                0.0
            };
            let dx = if p.x < r.x {
                r.x - p.x
            } else if p.x > r.right() {
                p.x - r.right()
            } else {
                0.0
            };
            (dy, dx)
        };
        let (run, _) = self
            .texts
            .iter()
            .enumerate()
            .map(|(i, t)| (i, dist(&t.rect)))
            .min_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal))?;
        Some(TextPos::new(run, self.texts[run].nearest(p.x)))
    }

    /// The start of the text.
    pub fn text_start(&self) -> Option<TextPos> {
        (!self.texts.is_empty()).then(TextPos::default)
    }

    /// The end of the text.
    pub fn text_end(&self) -> Option<TextPos> {
        let last = self.texts.len().checked_sub(1)?;
        Some(TextPos::new(last, self.texts[last].len()))
    }

    /// The word around `pos` (a run of letters, digits and `_`); the whole
    /// run when `pos` is not next to a word character.
    pub fn word_at(&self, pos: TextPos) -> Option<(TextPos, TextPos)> {
        let run = self.texts.get(pos.run)?;
        let chars: Vec<char> = run.text.chars().collect();
        let at = pos.ch.min(chars.len());
        let on_word = chars.get(at).is_some_and(|&c| is_word_char(c))
            || at > 0 && is_word_char(chars[at - 1]);
        if !on_word {
            return Some((TextPos::new(pos.run, 0), TextPos::new(pos.run, chars.len())));
        }
        let mut a = at;
        while a > 0 && is_word_char(chars[a - 1]) {
            a -= 1;
        }
        let mut b = at;
        while b < chars.len() && is_word_char(chars[b]) {
            b += 1;
        }
        Some((TextPos::new(pos.run, a), TextPos::new(pos.run, b)))
    }

    /// The text between `a` and `b` (either order): runs on one line joined
    /// by a space, lines by `\n`.
    pub fn text_between(&self, a: TextPos, b: TextPos) -> String {
        let (a, b) = if a <= b { (a, b) } else { (b, a) };
        let mut out = String::new();
        for i in a.run..=b.run.min(self.texts.len().saturating_sub(1)) {
            let Some(run) = self.texts.get(i) else { break };
            if i > a.run {
                out.push(if new_line(&self.texts[i - 1], run) {
                    '\n'
                } else {
                    ' '
                });
            }
            let from = if i == a.run { a.ch } else { 0 };
            let to = if i == b.run { b.ch } else { run.len() };
            out.extend(run.text.chars().skip(from).take(to.saturating_sub(from)));
        }
        out
    }

    /// The rectangles to highlight for the selection `a..b` (either order):
    /// one per run, widened over the space to the next run on the same
    /// line.
    pub fn selection_rects(&self, a: TextPos, b: TextPos) -> Vec<Rect> {
        let (a, b) = if a <= b { (a, b) } else { (b, a) };
        let mut out = Vec::new();
        if a == b {
            return out;
        }
        for i in a.run..=b.run {
            let Some(run) = self.texts.get(i) else { break };
            let from = if i == a.run { a.ch } else { 0 };
            let to = if i == b.run { b.ch } else { run.len() };
            let x0 = run.rect.x + run.bounds.get(from).copied().unwrap_or(0.0);
            let mut x1 = run.rect.x + run.bounds.get(to).copied().unwrap_or(run.rect.w);
            if i < b.run
                && let Some(next) = self.texts.get(i + 1)
                && !new_line(run, next)
            {
                x1 = x1.max(next.rect.x);
            }
            if x1 > x0 {
                out.push(Rect::new(x0, run.rect.y, x1 - x0, run.rect.h));
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::{RenderOpts, render};
    use hl_ui::MonoMeasure;

    // MonoMeasure at the default 14 px: 8.4 px per char, 17.5 px lines.
    fn page(src: &str) -> Layout {
        render(
            src,
            &RenderOpts {
                max_width: 1000.0,
                ..RenderOpts::default()
            },
            &mut MonoMeasure,
        )
    }

    #[test]
    fn runs_have_char_bounds() {
        let l = page("<div>ab cde</div>");
        assert_eq!(l.texts.len(), 2);
        assert_eq!(l.texts[0].text, "ab");
        assert_eq!(l.texts[0].len(), 2);
        let b = &l.texts[1].bounds;
        assert_eq!(b.len(), 4);
        assert!((b[1] - 8.4).abs() < 1e-3 && (b[3] - 25.2).abs() < 1e-3);
    }

    #[test]
    fn hit_test_picks_line_then_char() {
        let l = page("<div>ab cde</div><div>xyz</div>");
        let second = l.texts[1].rect;
        let p = l.hit_text(Point::new(second.x + 9.0, second.y + 2.0));
        assert_eq!(p, Some(TextPos::new(1, 1)));
        // Below everything: the last line; far right: its end.
        let p = l.hit_text(Point::new(500.0, 500.0)).unwrap();
        assert_eq!(p, TextPos::new(2, 3));
        // Left of a line: its start.
        let third = l.texts[2].rect;
        let p = l.hit_text(Point::new(-5.0, third.y + 1.0)).unwrap();
        assert_eq!(p, TextPos::new(2, 0));
        assert_eq!(page("").hit_text(Point::new(0.0, 0.0)), None);
    }

    #[test]
    fn text_between_joins_words_and_lines() {
        let l = page("<div>ab cde</div><div>xyz</div>");
        let all = l.text_between(l.text_start().unwrap(), l.text_end().unwrap());
        assert_eq!(all, "ab cde\nxyz");
        assert_eq!(
            l.text_between(TextPos::new(1, 2), TextPos::new(0, 1)),
            "b cd",
            "either order"
        );
        assert_eq!(l.text_between(TextPos::new(2, 1), TextPos::new(2, 2)), "y");
    }

    #[test]
    fn word_at_selects_word_chars() {
        let l = page("<div>(foo_bar), x</div>");
        assert_eq!(l.texts[0].text, "(foo_bar),");
        let (a, b) = l.word_at(TextPos::new(0, 3)).unwrap();
        assert_eq!((a, b), (TextPos::new(0, 1), TextPos::new(0, 8)));
        assert_eq!(l.text_between(a, b), "foo_bar");
        // On punctuation only: the whole run.
        let l = page("<div>--</div>");
        let (a, b) = l.word_at(TextPos::new(0, 1)).unwrap();
        assert_eq!((a.ch, b.ch), (0, 2));
    }

    #[test]
    fn selection_rects_cover_spaces_on_a_line() {
        let l = page("<div>ab cde</div><div>xyz</div>");
        let r = l.selection_rects(TextPos::new(0, 1), TextPos::new(2, 1));
        assert_eq!(r.len(), 3);
        // First run: from char 1 to the start of "cde" (covering the space).
        assert!((r[0].x - (l.texts[0].rect.x + 8.4)).abs() < 1e-3);
        assert!((r[0].right() - l.texts[1].rect.x).abs() < 1e-3);
        // Last line: one char.
        assert!((r[2].w - 8.4).abs() < 1e-3);
        assert!(
            l.selection_rects(TextPos::new(1, 1), TextPos::new(1, 1))
                .is_empty()
        );
    }
}
