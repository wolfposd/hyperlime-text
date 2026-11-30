//! A tiny DSL for describing and checking view state in tests.
//!
//! `|` is a caret, `[abc|]` a selection with the caret at its end and `[|abc]`
//! a reversed one. Text must not otherwise contain `[`, `]` or `|`.

use hl_selection::Selection;
use hl_text::Region;

use crate::{ManualClock, View};

fn parse(s: &str) -> (String, Vec<Region>) {
    let mut text = String::new();
    let mut n = 0usize;
    let mut regs = Vec::new();
    let mut open: Option<(usize, bool)> = None;
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '[' => {
                let rev = it.peek() == Some(&'|');
                if rev {
                    it.next();
                }
                open = Some((n, rev));
            }
            ']' => {
                if let Some((start, rev)) = open.take() {
                    regs.push(if rev {
                        Region::new(n, start)
                    } else {
                        Region::new(start, n)
                    });
                }
            }
            '|' => {
                if open.is_none() {
                    regs.push(Region::point(n));
                }
            }
            c => {
                text.push(c);
                n += 1;
            }
        }
    }
    (text, regs)
}

/// Build a view from DSL text, with a [`ManualClock`] that stays at zero.
pub fn view(s: &str) -> View {
    view_with_clock(s).0
}

/// Like [`view`], also returning the clock so tests can advance time.
pub fn view_with_clock(s: &str) -> (View, ManualClock) {
    let (text, regs) = parse(s);
    let clock = ManualClock::new();
    let mut v = View::with_text(&text);
    v.set_clock(Box::new(clock.clone()));
    let mut sel = Selection::new();
    for r in regs {
        sel.add(r);
    }
    if !sel.is_empty() {
        v.set_selection(sel);
    }
    (v, clock)
}

/// Render a view's text and selection in DSL form.
pub fn render(v: &View) -> String {
    let text = v.buffer().text();
    let mut marks: Vec<(usize, u8, &str)> = Vec::new();
    for r in v.selection().iter() {
        if r.is_empty() {
            marks.push((r.a, 1, "|"));
        } else if r.is_reversed() {
            marks.push((r.b, 0, "[|"));
            marks.push((r.a, 2, "]"));
        } else {
            marks.push((r.a, 0, "["));
            marks.push((r.b, 2, "|]"));
        }
    }
    marks.sort_by_key(|m| (m.0, m.1));
    let mut out = String::new();
    let mut mi = 0;
    for (i, c) in text.chars().enumerate() {
        while mi < marks.len() && marks[mi].0 == i {
            out.push_str(marks[mi].2);
            mi += 1;
        }
        out.push(c);
    }
    for m in &marks[mi..] {
        out.push_str(m.2);
    }
    out
}

/// Assert that the view renders as `expected`.
#[track_caller]
pub fn assert_view(v: &View, expected: &str) {
    assert_eq!(render(v), expected);
}
