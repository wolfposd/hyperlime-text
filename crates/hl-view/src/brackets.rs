//! Bracket matching and the bracket selection commands:
//! `move_to {"to": "brackets"}` and `expand_selection {"to": "brackets"}`,
//! plus the public [`matching_bracket`] helper for pair highlighting.
//!
//! Brackets are `()`, `[]` and `{}`. Matching is a plain stack pass over the
//! whole buffer (mismatched types still pair up — a heuristic, not a parse).
//!
//! Quote heuristic (cheap, per line, documented here because scope-aware
//! skipping comes later): within one line, a `"` or `'` that occurs at least
//! twice on that line opens a quoted region that ends at the next
//! unescaped same quote; brackets inside a quoted region are ignored.
//! Requiring a second occurrence keeps apostrophes in prose and lifetimes
//! from masking the rest of the line. Multi-line strings are not handled.

use hl_buffer::Buffer;
use hl_text::{Point, Region};

use crate::View;
use crate::commands::{Item, directed, plain};

/// The opening bracket for a closing bracket char, if any.
fn close_open(c: char) -> Option<char> {
    match c {
        ')' => Some('('),
        ']' => Some('['),
        '}' => Some('{'),
        _ => None,
    }
}

/// The closing bracket for an opening bracket char, if any.
fn open_close(c: char) -> Option<char> {
    match c {
        '(' => Some(')'),
        '[' => Some(']'),
        '{' => Some('}'),
        _ => None,
    }
}

/// True if `c` is a bracket character.
fn is_bracket(c: char) -> bool {
    open_close(c).is_some() || close_open(c).is_some()
}

/// Per-line quote mask: `mask[i]` is true when char `i` sits inside a quoted
/// region under the heuristic described in the module docs.
fn quote_mask(line: &str) -> Vec<bool> {
    let chars: Vec<char> = line.chars().collect();
    let mut mask = vec![false; chars.len()];
    let dquotes = chars.iter().filter(|&&c| c == '"').count();
    let squotes = chars.iter().filter(|&&c| c == '\'').count();
    let mut in_str: Option<char> = None;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        match in_str {
            Some(q) => {
                mask[i] = true;
                if c == '\\' && i + 1 < chars.len() {
                    mask[i + 1] = true;
                    i += 2;
                    continue;
                }
                if c == q {
                    in_str = None;
                }
                i += 1;
            }
            None => {
                if (c == '"' && dquotes >= 2) || (c == '\'' && squotes >= 2) {
                    in_str = Some(c);
                    mask[i] = true;
                }
                i += 1;
            }
        }
    }
    mask
}

/// All bracket positions with their matching partner.
struct BracketMap {
    /// Bracket positions (outside same-line quotes) with their chars.
    pts: Vec<(Point, char)>,
    /// For each index into `pts`, the index of its matching bracket.
    mate: Vec<Option<usize>>,
}

/// Scan the whole buffer once and pair up brackets with a stack.
fn build_map(buf: &Buffer) -> BracketMap {
    build_map_lines(buf, 0..buf.line_count())
}

/// Like [`build_map`] but only over the buffer lines in `lines`.
fn build_map_lines(buf: &Buffer, lines: std::ops::Range<usize>) -> BracketMap {
    let mut pts: Vec<(Point, char)> = Vec::new();
    for line in lines {
        let lr = buf.line_region(line);
        let text = buf.substr(lr);
        let mask = quote_mask(&text);
        for (i, c) in text.chars().enumerate() {
            if !mask[i] && is_bracket(c) {
                pts.push((lr.a + i, c));
            }
        }
    }
    let mut mate = vec![None; pts.len()];
    let mut stack: Vec<usize> = Vec::new();
    for (i, &(_, c)) in pts.iter().enumerate() {
        if open_close(c).is_some() {
            stack.push(i);
        } else if let Some(j) = stack.pop() {
            mate[i] = Some(j);
            mate[j] = Some(i);
        }
    }
    BracketMap { pts, mate }
}

impl BracketMap {
    /// Index of the bracket at `p`, if any.
    fn idx_at(&self, p: Point) -> Option<usize> {
        self.pts.iter().position(|&(q, _)| q == p)
    }

    /// Index of the bracket next to `p`: at `p` itself, else at `p - 1`.
    fn idx_next_to(&self, p: Point) -> Option<usize> {
        self.idx_at(p)
            .or_else(|| p.checked_sub(1).and_then(|q| self.idx_at(q)))
    }

    /// The innermost matched pair strictly containing `p`, as bracket
    /// positions `(open, close)`.
    fn enclosing(&self, p: Point) -> Option<(Point, Point)> {
        let mut best: Option<(Point, Point)> = None;
        for (i, &(_, c)) in self.pts.iter().enumerate() {
            if open_close(c).is_some() {
                if let Some(j) = self.mate[i] {
                    let (o, c) = (self.pts[i].0, self.pts[j].0);
                    if o < p && p < c && best.is_none_or(|(bo, _)| o > bo) {
                        best = Some((o, c));
                    }
                }
            }
        }
        best
    }
}

/// The matching bracket pair for the bracket next to `point` (at `point`, or
/// at `point - 1`), as the positions of the two bracket characters
/// `(open, close)`. When no bracket is adjacent, the innermost pair
/// enclosing `point` is returned instead (for pair highlighting). `None`
/// when there is no such pair or the adjacent bracket is unmatched.
///
/// Brackets inside same-line quotes are ignored (see the module docs for
/// the heuristic). The scan is O(buffer); caching it per edit is a possible
/// later optimisation.
pub fn matching_bracket(buffer: &Buffer, point: Point) -> Option<(Point, Point)> {
    let map = build_map(buffer);
    if let Some(i) = map.idx_next_to(point) {
        return map.mate[i].map(|j| {
            let (a, b) = (map.pts[i].0, map.pts[j].0);
            (a.min(b), a.max(b))
        });
    }
    map.enclosing(point)
}

/// [`matching_bracket`] limited to the lines within `window` chars either
/// side of `point` (whole lines, so up to a line more at each end). For big
/// files the highlight must not cost O(buffer) per frame; pairs whose other
/// bracket lies outside the window are not found. Brackets inside the window
/// pair up as if the window were the whole buffer, so a closing bracket
/// whose opener is outside the window stays unmatched.
pub fn matching_bracket_bounded(
    buffer: &Buffer,
    point: Point,
    window: usize,
) -> Option<(Point, Point)> {
    let first = buffer.line_of(point.saturating_sub(window));
    let last = buffer.line_of((point + window).min(buffer.len()));
    let map = build_map_lines(buffer, first..last + 1);
    if let Some(i) = map.idx_next_to(point) {
        return map.mate[i].map(|j| {
            let (a, b) = (map.pts[i].0, map.pts[j].0);
            (a.min(b), a.max(b))
        });
    }
    map.enclosing(point)
}

/// Where `move_to {"to": "brackets"}` sends the caret at `p`: to the match
/// of the bracket next to the caret, or — when no bracket is adjacent — to
/// the opening bracket of the innermost enclosing pair. `None` when there is
/// nothing to jump to.
pub(crate) fn jump_target(buf: &Buffer, p: Point) -> Option<Point> {
    let map = build_map(buf);
    if let Some(i) = map.idx_next_to(p) {
        return map.mate[i].map(|j| map.pts[j].0);
    }
    map.enclosing(p).map(|(o, _)| o)
}

impl View {
    /// `expand_selection {"to": "brackets"}`: select the contents of the
    /// nearest enclosing pair; when the selection already is those contents,
    /// include the brackets; when it already includes them, step to the next
    /// enclosing pair. Selections not inside any pair are left alone.
    pub(crate) fn cmd_expand_brackets(&mut self) {
        let map = build_map(&self.buffer);
        let out: Vec<Item> = self
            .regions()
            .into_iter()
            .map(|r| match expand_bracket_region(&map, r) {
                Some((b, e)) => plain(directed(r, b, e)),
                None => plain(r),
            })
            .collect();
        self.set_regions(out);
    }
}

/// The next bracket region for `r`, as `(begin, end)`; `None` when `r` is
/// not inside any pair.
fn expand_bracket_region(map: &BracketMap, r: Region) -> Option<(Point, Point)> {
    // Pairs containing r, innermost (largest open) first.
    let mut containing: Vec<(Point, Point)> = Vec::new();
    for (i, &(_, c)) in map.pts.iter().enumerate() {
        if open_close(c).is_some() {
            if let Some(j) = map.mate[i] {
                let (o, c) = (map.pts[i].0, map.pts[j].0);
                // The pair's full span including both bracket chars is o..=c.
                if o <= r.begin() && r.end() <= c + 1 {
                    containing.push((o, c));
                }
            }
        }
    }
    containing.sort_by_key(|&(o, _)| std::cmp::Reverse(o));
    for (o, c) in containing {
        if r.begin() == o + 1 && r.end() == c {
            // Already the contents: include the brackets.
            return Some((o, c + 1));
        }
        if r.begin() == o && r.end() == c + 1 {
            // Already includes the brackets: step outward.
            continue;
        }
        // Strictly inside: select the contents.
        return Some((o + 1, c));
    }
    None
}

#[cfg(test)]
mod tests {
    use hl_buffer::Buffer;
    use serde_json::{Value, json};

    use super::{matching_bracket, matching_bracket_bounded};
    use crate::testing::{assert_view, view};
    use crate::{CommandResult, View};

    fn run(v: &mut View, cmd: &str, args: Value) -> CommandResult {
        v.run_command(cmd, &args)
    }

    fn buf(s: &str) -> Buffer {
        Buffer::from_str(s)
    }

    // ---- matching_bracket ------------------------------------------------

    #[test]
    fn matching_bracket_adjacent() {
        let b = buf("foo(bar)baz");
        assert_eq!(matching_bracket(&b, 3), Some((3, 7))); // on '('
        assert_eq!(matching_bracket(&b, 4), Some((3, 7))); // after '('
        assert_eq!(matching_bracket(&b, 7), Some((3, 7))); // on ')'
        assert_eq!(matching_bracket(&b, 6), Some((3, 7))); // before ')'
        // No adjacent bracket: enclosing pair.
        assert_eq!(matching_bracket(&b, 5), Some((3, 7)));
        assert_eq!(matching_bracket(&b, 0), None);
        assert_eq!(matching_bracket(&b, 10), None);
    }

    #[test]
    fn bounded_matches_inside_window_only() {
        let b = buf("foo(bar)baz");
        assert_eq!(matching_bracket_bounded(&b, 4, 100), Some((3, 7)));
        // A long text between the brackets: the window around the caret on
        // the opener cannot see the closer.
        let long = format!("(\n{}\n)", "x\n".repeat(500));
        let b = buf(&long);
        assert_eq!(matching_bracket(&b, 0), Some((0, long.chars().count() - 1)));
        assert_eq!(matching_bracket_bounded(&b, 0, 50), None);
        assert!(matching_bracket_bounded(&b, 0, 5000).is_some());
    }

    #[test]
    fn matching_bracket_nested_and_square() {
        let b = buf("f((x)) [y]");
        assert_eq!(matching_bracket(&b, 2), Some((2, 4))); // inner '('
        assert_eq!(matching_bracket(&b, 1), Some((1, 5))); // outer '('
        assert_eq!(matching_bracket(&b, 3), Some((2, 4))); // inside inner pair
        assert_eq!(matching_bracket(&b, 8), Some((7, 9))); // '['
        assert_eq!(matching_bracket(&b, 9), Some((7, 9))); // before ']'
    }

    #[test]
    fn matching_bracket_ignores_same_line_quotes() {
        let b = buf("f(\")\") g('}') h(x)");
        // The ')' inside the double-quoted string and the '}' inside the
        // single-quoted string are masked.
        assert_eq!(matching_bracket(&b, 1), Some((1, 5)));
        assert_eq!(matching_bracket(&b, 8), Some((8, 12)));
        assert_eq!(matching_bracket(&b, 15), Some((15, 17)));
        // With the only ')' hidden inside quotes, the '(' stays unmatched.
        let b = buf("s = \")\"; f( g(x)");
        assert_eq!(matching_bracket(&b, 10), None);
        assert_eq!(matching_bracket(&b, 13), Some((13, 15)));
    }

    #[test]
    fn matching_bracket_apostrophe_without_pair_is_not_a_quote() {
        // One apostrophe on the line: brackets after it still count.
        let b = buf("don't (x)");
        assert_eq!(matching_bracket(&b, 6), Some((6, 8)));
    }

    #[test]
    fn matching_bracket_unmatched() {
        let b = buf("a(b");
        assert_eq!(matching_bracket(&b, 1), None);
        let b = buf("a)b");
        assert_eq!(matching_bracket(&b, 1), None);
    }

    // ---- move_to brackets -------------------------------------------------

    #[test]
    fn move_to_brackets_match_and_back() {
        // The caret lands on the bracket position (just before its char).
        let mut v = view("foo(bar|)");
        run(&mut v, "move_to", json!({"to": "brackets"}));
        assert_view(&v, "foo|(bar)");
        run(&mut v, "move_to", json!({"to": "brackets"}));
        assert_view(&v, "foo(bar|)");
    }

    #[test]
    fn move_to_brackets_enclosing() {
        // No bracket adjacent: jump to the opening bracket of the
        // innermost enclosing pair.
        let mut v = view("foo(b|ar)");
        run(&mut v, "move_to", json!({"to": "brackets"}));
        assert_view(&v, "foo|(bar)");
        // Nested: from the ')' of the inner pair to the inner '('.
        let mut v = view("a(b(c|)d)e");
        run(&mut v, "move_to", json!({"to": "brackets"}));
        assert_view(&v, "a(b|(c)d)e");
    }

    #[test]
    fn move_to_brackets_extend_and_multi_cursor() {
        let mut v = view("foo(|bar)");
        run(&mut v, "move_to", json!({"to": "brackets", "extend": true}));
        assert_view(&v, "foo([bar|])");
        let mut v = view("a(b|) c(d|)");
        run(&mut v, "move_to", json!({"to": "brackets"}));
        assert_view(&v, "a|(b) c|(d)");
    }

    #[test]
    fn move_to_brackets_no_bracket_is_noop() {
        let mut v = view("abc|");
        assert_eq!(
            run(&mut v, "move_to", json!({"to": "brackets"})),
            CommandResult::Handled
        );
        assert_view(&v, "abc|");
    }

    // ---- expand_selection brackets ----------------------------------------

    #[test]
    fn expand_selection_brackets_contents_then_pair() {
        let mut v = view("foo(b|ar)");
        run(&mut v, "expand_selection", json!({"to": "brackets"}));
        assert_view(&v, "foo([bar|])");
        run(&mut v, "expand_selection", json!({"to": "brackets"}));
        assert_view(&v, "foo[(bar)|]");
    }

    #[test]
    fn expand_selection_brackets_steps_outward() {
        let mut v = view("a(b(c|)d)e");
        run(&mut v, "expand_selection", json!({"to": "brackets"}));
        assert_view(&v, "a(b([c|])d)e");
        run(&mut v, "expand_selection", json!({"to": "brackets"}));
        assert_view(&v, "a(b[(c)|]d)e");
        run(&mut v, "expand_selection", json!({"to": "brackets"}));
        assert_view(&v, "a([b(c)d|])e");
    }

    #[test]
    fn expand_selection_brackets_multi_cursor_and_outside() {
        let mut v = view("(a|) (b|) x|");
        run(&mut v, "expand_selection", json!({"to": "brackets"}));
        assert_view(&v, "([a|]) ([b|]) x|");
        // Not inside any pair: unchanged.
        let mut v = view("ab |cd");
        run(&mut v, "expand_selection", json!({"to": "brackets"}));
        assert_view(&v, "ab |cd");
    }

    #[test]
    fn expand_selection_brackets_ignores_quoted() {
        let mut v = view("f(\")|\")");
        // The quoted ')' is masked; the pair is the outer parens.
        run(&mut v, "expand_selection", json!({"to": "brackets"}));
        assert_view(&v, "f([\")\"|])");
    }
}
