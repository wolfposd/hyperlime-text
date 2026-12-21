//! The incremental, per-buffer highlighter.
//!
//! # Design
//!
//! The parser and highlight state *at the start of a line* is cached as a
//! checkpoint, but only for every [`CHECKPOINT_INTERVAL`]th line (plus line
//! 0): a full state clone per line costs far more memory than the up-to-31
//! lines of re-parsing it saves, and highlighting a viewport only ever needs
//! the nearest checkpoint before it.
//!
//! After an edit, checkpoints after the edited line are kept as *stale
//! candidates* (shifted by the change in line count) rather than dropped.
//! `clean_until` says up to which line checkpoints are trusted. While parsing
//! forward through the stale zone, each candidate is compared with the state
//! we actually arrive at; when they are equal (and no edit happened at or
//! after that line, tracked by `barrier`) every later checkpoint is still
//! valid and parsing can stop. That is the convergence rule: editing inside
//! a function re-parses a few lines, opening a block comment re-parses to
//! the end of the file.
//!
//! # Branch points
//!
//! Lines are parsed with [`ParseState::parse_line_deferred`], so a `fail`
//! can rewind to a `branch_point` on an earlier line, as in Sublime. While a
//! branch point could still rewind, the parser holds lines back (at most
//! [`MAX_BACKTRACK_LINES`]) and returns their scope operations once they are
//! final. A checkpoint at line `N` therefore pairs the parse state after
//! feeding lines `< N` (held-back lines included) with the highlight state
//! at the first line *not yet returned*; resuming from it returns lines from
//! there on. At the end of the buffer the held-back lines are flushed with
//! [`ParseState::finish`]. Because of rewinds, an edit can change the
//! highlighting of up to [`MAX_BACKTRACK_LINES`] lines *before* it (callers
//! caching spans should treat those as stale, see
//! [`Highlighter::first_affected_line`]).

use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::Arc;

use hl_buffer::LineSource;
use hl_style::{Rgba, StyledSpan};
use hl_text::Change;
use syntect::highlighting as sh;
use syntect::parsing::{LineOps, MAX_BACKTRACK_LINES, ParseState, Scope, ScopeStack};

use crate::scheme::{ColorScheme, convert_style};
use crate::selector::Selector;
use crate::syntaxes::{SyntaxId, Syntaxes};

/// Checkpoints are stored for lines that are multiples of roughly this many
/// lines apart.
const CHECKPOINT_INTERVAL: usize = 32;

#[derive(Clone, PartialEq, Eq)]
struct Checkpoint {
    parse: ParseState,
    hl: sh::HighlightState,
}

/// Outcome of [`Highlighter::revalidate`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Revalidation {
    /// Lines that had to be parsed.
    pub lines_parsed: usize,
    /// True if parsing stopped early because the state converged with the
    /// previously cached one (everything after is unchanged); false if it
    /// ran to the end of the buffer or there was nothing to do.
    pub converged: bool,
}

/// Incremental syntax highlighter for one buffer (any [`LineSource`]).
/// `Send` with the default `fancy` regex engine, so it can be moved to a
/// worker thread; with `onig` it is not (create it on the thread that uses it).
pub struct Highlighter {
    syntaxes: Syntaxes,
    syntax: SyntaxId,
    theme: Arc<sh::Theme>,
    view_bg: Rgba,
    /// `(selector, font_scale)` rules from the scheme (syntect styles
    /// cannot carry a font size, so it is resolved per scope stack).
    size_rules: Vec<(Selector, f32)>,
    checkpoints: BTreeMap<usize, Checkpoint>,
    /// Checkpoints with key <= this reflect the current text.
    clean_until: usize,
    /// Lines <= this were edited since the stale candidates were computed.
    barrier: usize,
    line_count: Option<usize>,
    lines_parsed: u64,
}

impl std::fmt::Debug for Highlighter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Highlighter")
            .field("syntax", &self.syntaxes.name(self.syntax))
            .field("checkpoints", &self.checkpoints.len())
            .field("clean_until", &self.clean_until)
            .finish()
    }
}

impl Highlighter {
    /// A highlighter for `syntax` with `scheme`'s colours.
    pub fn new(syntaxes: &Syntaxes, syntax: SyntaxId, scheme: &ColorScheme) -> Highlighter {
        let mut h = Highlighter {
            syntaxes: syntaxes.clone(),
            syntax,
            theme: scheme.theme().clone(),
            view_bg: scheme.view_colors().background,
            size_rules: scheme.size_rules().to_vec(),
            checkpoints: BTreeMap::new(),
            clean_until: 0,
            barrier: 0,
            line_count: None,
            lines_parsed: 0,
        };
        h.reset();
        h
    }

    fn reset(&mut self) {
        self.checkpoints.clear();
        self.clean_until = 0;
        self.barrier = 0;
        let hl = sh::Highlighter::new(&self.theme);
        let parse = ParseState::new(self.syntaxes.reference(self.syntax));
        let hs = sh::HighlightState::new(&hl, ScopeStack::new());
        self.checkpoints.insert(0, Checkpoint { parse, hl: hs });
    }

    /// Switches syntax; discards all cached state.
    pub fn set_syntax(&mut self, syntaxes: &Syntaxes, syntax: SyntaxId) {
        self.syntaxes = syntaxes.clone();
        self.syntax = syntax;
        self.reset();
    }

    /// Switches colour scheme; discards all cached state.
    pub fn set_scheme(&mut self, scheme: &ColorScheme) {
        self.theme = scheme.theme().clone();
        self.view_bg = scheme.view_colors().background;
        self.size_rules = scheme.size_rules().to_vec();
        self.reset();
    }

    /// The syntax in use.
    pub fn syntax(&self) -> SyntaxId {
        self.syntax
    }

    /// Total number of lines parsed so far (for tests and diagnostics).
    pub fn lines_parsed(&self) -> u64 {
        self.lines_parsed
    }

    /// Lines before this are known to have a trusted start state, i.e.
    /// parsing has been carried that far (or, after an edit converged, as far
    /// as the last cached checkpoint). Useful to pace background work.
    pub fn frontier(&self) -> usize {
        if self.clean_until == usize::MAX {
            self.checkpoints.keys().next_back().copied().unwrap_or(0)
        } else {
            self.clean_until
        }
    }

    /// Discards everything cached.
    pub fn invalidate_all(&mut self) {
        self.reset();
    }

    /// Informs the highlighter of one edit, `buffer` being the text *after*
    /// it. Call once per [`Change`], in order, before asking for spans again.
    pub fn edit(&mut self, change: &Change, buffer: &dyn LineSource) {
        let line = buffer.line_of(change.pos);
        let new_count = buffer.line_count();
        let delta = new_count as isize - self.line_count.unwrap_or(new_count) as isize;
        self.line_count = Some(new_count);
        self.invalidate_from_line(line, delta);
    }

    /// Discards trusted state from `line` on. `line` is the first line whose
    /// text changed (its own start state stays valid); `line_delta` is the
    /// change in line count caused by the edit.
    pub fn invalidate_from_line(&mut self, line: usize, line_delta: isize) {
        let mut tail = self.checkpoints.split_off(&(line + 1));
        if line_delta < 0 {
            // The line starts in (line, line + |delta|] no longer exist.
            let gone = line + line_delta.unsigned_abs();
            tail = tail.split_off(&(gone + 1));
        }
        for (k, v) in tail {
            self.checkpoints
                .insert(k.checked_add_signed(line_delta).unwrap_or(line + 1), v);
        }
        let shifted_barrier = if self.barrier > line {
            self.barrier.saturating_add_signed(line_delta).max(line)
        } else {
            self.barrier
        };
        self.barrier = shifted_barrier.max(line + line_delta.max(0) as usize);
        self.clean_until = self.clean_until.min(line);
    }

    /// Parses forward from the trusted state until the cached states
    /// converge with the new ones or the buffer ends, so every checkpoint is
    /// trusted again. Optional: [`highlight_lines`](Self::highlight_lines)
    /// does only the work its range needs.
    pub fn revalidate(&mut self, buffer: &dyn LineSource) -> Revalidation {
        let before = self.lines_parsed;
        let n = buffer.line_count();
        self.line_count = Some(n);
        if self.clean_until == usize::MAX {
            return Revalidation {
                lines_parsed: 0,
                converged: false,
            };
        }
        let begin = self.clean_until;
        let converged = self.drive(buffer, begin..begin, n, true).1;
        Revalidation {
            lines_parsed: (self.lines_parsed - before) as usize,
            converged,
        }
    }

    /// Spans for each line in `lines` (clamped to the buffer). Offsets are
    /// chars relative to the line start; the spans of a line tile it exactly
    /// (an empty line yields no spans) and adjacent equal styles are merged.
    pub fn highlight_lines(
        &mut self,
        buffer: &dyn LineSource,
        lines: Range<usize>,
    ) -> Vec<Vec<StyledSpan>> {
        let n = buffer.line_count();
        self.line_count = Some(n);
        let end = lines.end.min(n);
        let start = lines.start.min(end);
        self.drive(buffer, start..end, end, false).0
    }

    /// Core loop: feed lines from the nearest trusted checkpoint up to `end`
    /// (exclusive) and on until every line of `collect` was returned, and
    /// collect the spans of the lines in `collect`. Returns the spans and
    /// whether it stopped on convergence.
    fn drive(
        &mut self,
        buf: &dyn LineSource,
        collect: Range<usize>,
        end: usize,
        stop_when_clean: bool,
    ) -> (Vec<Vec<StyledSpan>>, bool) {
        let theme = self.theme.clone();
        let syntaxes = self.syntaxes.clone();
        let hl = sh::Highlighter::new(&theme);
        let n = buf.line_count();
        let mut out = Vec::with_capacity(collect.len());

        let (mut last_key, cp) = self.nearest(collect.start.min(self.clean_until));
        let (mut parse, mut hs) = (cp.parse.clone(), cp.hl.clone());
        // `line`: the next line to feed; `next_out`: the next line the
        // parser will return (`line` minus the lines held back).
        let mut line = last_key;
        let mut next_out = line - parse.pending_lines();
        let mut converged = false;

        // Hands the returned lines' ops to the highlight state, keeping the
        // spans of the lines in `collect`.
        let emit = |this: &Self,
                    ready: Vec<LineOps>,
                    next_out: &mut usize,
                    hs: &mut sh::HighlightState,
                    out: &mut Vec<Vec<StyledSpan>>| {
            for ops in ready {
                let l = *next_out;
                let text = line_text(buf, l);
                if collect.contains(&l) {
                    out.push(this.spans_for(&text, &ops, hs, &hl));
                } else {
                    for _ in sh::RangedHighlightIterator::new(hs, &ops, &text, &hl) {}
                }
                *next_out += 1;
            }
        };

        while line < n && (line < end || next_out < collect.end) {
            let text = line_text(buf, line);
            let ready = feed(&mut parse, &text, syntaxes.set(), line + 1 - next_out);
            self.lines_parsed += 1;
            emit(self, ready, &mut next_out, &mut hs, &mut out);
            line += 1;

            // `line` now has a known start state; update checkpoints.
            if line > self.clean_until {
                match self.checkpoints.get(&line) {
                    Some(old) => {
                        let equal = old.parse == parse && old.hl == hs;
                        if equal && line > self.barrier {
                            self.clean_until = usize::MAX;
                            last_key = line;
                            if stop_when_clean {
                                converged = true;
                                break;
                            }
                            if line < collect.start {
                                // Everything is trusted again: skip ahead.
                                let (k, cp) = self.nearest(collect.start);
                                parse = cp.parse.clone();
                                hs = cp.hl.clone();
                                line = k;
                                last_key = k;
                                next_out = k - parse.pending_lines();
                            }
                            continue;
                        }
                        if !equal {
                            self.checkpoints.insert(
                                line,
                                Checkpoint {
                                    parse: parse.clone(),
                                    hl: hs.clone(),
                                },
                            );
                        }
                        last_key = line;
                        self.clean_until = line;
                    }
                    None => {
                        if line - last_key >= CHECKPOINT_INTERVAL {
                            self.checkpoints.insert(
                                line,
                                Checkpoint {
                                    parse: parse.clone(),
                                    hl: hs.clone(),
                                },
                            );
                            last_key = line;
                        }
                        self.clean_until = line;
                    }
                }
            } else {
                use std::collections::btree_map::Entry;
                match self.checkpoints.entry(line) {
                    Entry::Occupied(_) => last_key = line,
                    Entry::Vacant(v) if line - last_key >= CHECKPOINT_INTERVAL => {
                        v.insert(Checkpoint {
                            parse: parse.clone(),
                            hl: hs.clone(),
                        });
                        last_key = line;
                    }
                    Entry::Vacant(_) => {}
                }
            }
        }
        // End of the buffer: the held-back lines are final as they are.
        if line >= n && next_out < collect.end && !converged {
            let held = parse.clone().finish();
            emit(self, held, &mut next_out, &mut hs, &mut out);
        }
        (out, converged)
    }

    /// The first line whose highlighting an edit of `line` may change: a
    /// `fail` on the edited line can rewind to a branch point up to
    /// [`MAX_BACKTRACK_LINES`] lines earlier. Callers that cache spans
    /// should refresh from here (the highlighter's own checkpoints need
    /// nothing).
    pub fn first_affected_line(line: usize) -> usize {
        line.saturating_sub(MAX_BACKTRACK_LINES)
    }

    /// Feeds lines from the trusted checkpoint before `lines.start` and calls
    /// `f(line, text, ops, path)` for each line of `lines` (clamped to the
    /// buffer) once its ops are final, in order; `path` is the scope stack
    /// at the line's start. Nothing is cached.
    pub(crate) fn replay(
        &self,
        buf: &dyn LineSource,
        lines: Range<usize>,
        mut f: impl FnMut(usize, &str, &LineOps, &ScopeStack),
    ) {
        let n = buf.line_count();
        let end = lines.end.min(n);
        if lines.start >= end {
            return;
        }
        let (key, cp) = self.nearest(lines.start.min(self.clean_until));
        let mut parse = cp.parse.clone();
        let mut path = cp.hl.path.clone();
        let mut line = key;
        let mut next_out = line - parse.pending_lines();
        let mut give = |ready: Vec<LineOps>, next_out: &mut usize, path: &mut ScopeStack| {
            for ops in ready {
                let l = *next_out;
                if l >= lines.start && l < end {
                    f(l, &line_text(buf, l), &ops, path);
                }
                for (_, op) in &ops {
                    let _ = path.apply(op);
                }
                *next_out += 1;
            }
        };
        while next_out < end && line < n {
            let text = line_text(buf, line);
            let ready = feed(&mut parse, &text, self.syntaxes.set(), line + 1 - next_out);
            give(ready, &mut next_out, &mut path);
            line += 1;
        }
        if next_out < end {
            give(parse.finish(), &mut next_out, &mut path);
        }
    }

    /// Streams the scope segments of `lines` (clamped to the buffer):
    /// `f(line, text_with_newline, byte_range, scope_stack)` for each
    /// non-empty segment, in order. The newline is part of the text.
    pub(crate) fn scan(
        &self,
        buf: &dyn LineSource,
        lines: Range<usize>,
        mut f: impl FnMut(usize, &str, Range<usize>, &ScopeStack),
    ) {
        self.replay(buf, lines, |line, text, ops, start| {
            let mut path = start.clone();
            let mut prev = 0;
            for (idx, op) in ops {
                if *idx > prev {
                    f(line, text, prev..*idx, &path);
                    prev = *idx;
                }
                let _ = path.apply(op);
            }
            if prev < text.len() {
                f(line, text, prev..text.len(), &path);
            }
        });
    }

    /// The scope of the character at `point`, as Sublime's space-separated
    /// name with a trailing space, e.g.
    /// `"source.rust meta.function.rust string.quoted.double.rust "`. The
    /// end-of-line position reports the newline's scope. `None` past the end
    /// of the buffer. Parses from the nearest cached checkpoint to the line
    /// only (no state is stored).
    pub fn scope_at(&self, buf: &dyn LineSource, point: usize) -> Option<String> {
        let line = buf.line_of(point);
        let col = point.checked_sub(buf.full_line_region(line).begin())?;
        let text = line_text(buf, line);
        let chars = text.chars().count();
        // `text` always ends in a (possibly virtual) newline, so the caret
        // position at the very end of the buffer is still valid.
        if col >= chars {
            return None;
        }
        let byte = text.char_indices().nth(col).map_or(text.len(), |(b, _)| b);
        let mut scope = None;
        self.replay(buf, line..line + 1, |_, _, ops, start| {
            let mut path = start.clone();
            for (idx, op) in ops {
                if *idx > byte {
                    break;
                }
                let _ = path.apply(op);
            }
            scope = Some(scope_string(&path));
        });
        scope
    }

    /// The scopes of `line` as `(char range relative to the line start, scope
    /// string)`, tiling the line's text (without its newline); adjacent
    /// ranges with equal scopes are merged. An empty line yields nothing.
    /// Meant for `extract_scope`-style features.
    pub fn scope_ranges_for_line(
        &self,
        buf: &dyn LineSource,
        line: usize,
    ) -> Vec<(Range<usize>, String)> {
        self.scope_ranges(buf, line..line + 1)
            .into_iter()
            .map(|(_, range, scope)| (range, scope))
            .collect()
    }

    /// The scopes of `lines` (clamped to the buffer) in one pass, as
    /// `(line, char range relative to the line start, scope string)`; each
    /// line's text (without its newline) is tiled and adjacent segments with
    /// equal scopes are merged per line. An empty line yields nothing.
    /// Meant for `find_by_selector`-style whole-buffer scans.
    pub fn scope_ranges(
        &self,
        buf: &dyn LineSource,
        lines: Range<usize>,
    ) -> Vec<(usize, Range<usize>, String)> {
        let mut out: Vec<(usize, Range<usize>, String)> = Vec::new();
        self.scan(buf, lines, |line, text, bytes, path| {
            let content = text.strip_suffix('\n').unwrap_or(text);
            if bytes.start >= content.len() {
                return;
            }
            let b_end = bytes.end.min(content.len());
            let a = content[..bytes.start].chars().count();
            let b = a + content[bytes.start..b_end].chars().count();
            let sc = scope_string(path);
            match out.last_mut() {
                Some(last) if last.0 == line && last.2 == sc && last.1.end == a => last.1.end = b,
                _ => out.push((line, a..b, sc)),
            }
        });
        out
    }

    /// The checkpoint with the largest key <= `line`.
    fn nearest(&self, line: usize) -> (usize, &Checkpoint) {
        self.checkpoints
            .range(..=line)
            .next_back()
            .map(|(k, v)| (*k, v))
            .expect("line 0 always has a checkpoint")
    }

    fn spans_for(
        &self,
        text: &str,
        ops: &[(usize, syntect::parsing::ScopeStackOp)],
        hs: &mut sh::HighlightState,
        hl: &sh::Highlighter<'_>,
    ) -> Vec<StyledSpan> {
        let line_chars = text.chars().count() - 1; // minus the '\n'
        let mut spans: Vec<StyledSpan> = Vec::new();
        let mut pos = 0usize;
        // Track the scope stack alongside the iterator (which applies each
        // op after yielding the piece it ends) to resolve `font_size` rules.
        let mut stack = hs.path.clone();
        let mut op_idx = 0usize;
        for (style, piece, range) in sh::RangedHighlightIterator::new(hs, ops, text, hl) {
            while op_idx < ops.len() && ops[op_idx].0 <= range.start {
                let _ = stack.apply(&ops[op_idx].1);
                op_idx += 1;
            }
            let start = pos;
            pos += piece.chars().count();
            let end = pos.min(line_chars);
            if start >= end {
                continue;
            }
            let mut style = convert_style(style, self.view_bg);
            if !self.size_rules.is_empty() {
                style.font_scale = font_scale_for(&self.size_rules, &stack);
            }
            match spans.last_mut() {
                Some(last) if last.style == style && last.end == start => last.end = end,
                _ => spans.push(StyledSpan { start, end, style }),
            }
        }
        spans
    }
}

/// Line `line` with a trailing `\n` (added if the buffer's last line has none).
/// Feeds `text` to `parse` and returns the lines that became final. On a
/// parse error (a broken syntax) every held-back line is given up as it is,
/// padded with empty ops to the `unreturned` lines fed so far (this one
/// included), so line numbering stays in step.
fn feed(
    parse: &mut ParseState,
    text: &str,
    set: &syntect::parsing::SyntaxSet,
    unreturned: usize,
) -> Vec<LineOps> {
    match parse.parse_line_deferred(text, set) {
        Ok(ready) => ready,
        Err(_) => {
            let mut held = parse.finish();
            held.resize(unreturned, Vec::new());
            held
        }
    }
}

pub(crate) fn line_text(buf: &dyn LineSource, line: usize) -> String {
    let mut t = buf.substr(buf.full_line_region(line));
    if !t.ends_with('\n') {
        t.push('\n');
    }
    t
}

/// Sublime-style scope name: elements separated by spaces, trailing space.
pub(crate) fn scope_string(path: &ScopeStack) -> String {
    scopes_string(path.as_slice())
}

/// [`scope_string`] for a plain slice of scopes.
pub(crate) fn scopes_string(scopes: &[Scope]) -> String {
    let mut s = String::new();
    for sc in scopes {
        s.push_str(&sc.build_string());
        s.push(' ');
    }
    s
}

/// The `font_scale` of the best-matching size rule for `stack` (1.0 when no
/// rule matches); on equal scores the last rule wins, like colour rules.
fn font_scale_for(rules: &[(Selector, f32)], stack: &ScopeStack) -> f32 {
    let names: Vec<String> = stack.as_slice().iter().map(|s| s.build_string()).collect();
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let mut best = 0u32;
    let mut scale = 1.0;
    for (sel, s) in rules {
        let score = sel.score_stack(&refs);
        if score > 0 && score >= best {
            best = score;
            scale = *s;
        }
    }
    scale
}

#[cfg(test)]
mod send_check {
    fn assert_send<T: Send>() {}
    #[test]
    #[cfg(not(feature = "onig"))]
    fn highlighter_is_send() {
        assert_send::<super::Highlighter>();
    }
    #[test]
    fn registry_and_scheme_are_send() {
        assert_send::<crate::Syntaxes>();
        assert_send::<crate::ColorScheme>();
    }
}

#[cfg(test)]
mod font_scale_tests {
    use super::*;
    use crate::scheme::ColorScheme;

    const TEST_SYNTAX: &str = r#"
%YAML 1.2
---
name: TestMd
file_extensions: [md]
scope: source.testmd
contexts:
  main:
    - match: '^#\s.*$'
      scope: markup.heading.1.testmd
    - match: '\w+'
      scope: text.testmd
"#;

    fn highlighter() -> (Highlighter, hl_buffer::Buffer) {
        let mut syntaxes = crate::Syntaxes::empty();
        let syntax = syntaxes
            .add_sublime_syntax(TEST_SYNTAX, "TestMd.sublime-syntax")
            .unwrap();
        let scheme = ColorScheme::from_sublime_color_scheme(
            r##"{
                "globals": { "background": "#000000", "foreground": "#ffffff" },
                "rules": [
                    { "scope": "markup.heading", "foreground": "#ff8800", "font_size": 1.4 },
                    { "scope": "markup.heading.1", "font_size": 2.0 }
                ]
            }"##,
        )
        .unwrap();
        let buf = hl_buffer::Buffer::from_str("# Title\nplain\n");
        (Highlighter::new(&syntaxes, syntax, &scheme), buf)
    }

    #[test]
    fn heading_spans_carry_font_scale() {
        let (mut hl, buf) = highlighter();
        let spans = hl.highlight_lines(&buf, 0..2);
        assert_eq!(spans.len(), 2);
        let heading = &spans[0];
        assert!(
            heading.iter().all(|s| s.style.font_scale == 2.0),
            "heading spans: {heading:?}"
        );
        assert!(
            spans[1].iter().all(|s| s.style.font_scale == 1.0),
            "plain line spans: {:?}",
            spans[1]
        );
    }
}

/// The scopes of one line, as computed by [`scope_stacks_for_text`].
#[derive(Debug, Clone, Default)]
pub(crate) struct LineScopes {
    /// The line text including its `'\n'`.
    text: String,
    /// `(byte offset, scope string)` changes, in order; the scope at a byte
    /// is that of the last change at or before it.
    changes: Vec<(usize, String)>,
}

impl LineScopes {
    /// The scope string at char column `col` (the newline's scope at or
    /// past the end of the line).
    /// The line's length in characters, its newline included.
    pub(crate) fn char_len(&self) -> usize {
        self.text.chars().count()
    }

    pub(crate) fn scope_at_char(&self, col: usize) -> String {
        // past the end of the line: the state after the line
        let byte = self
            .text
            .char_indices()
            .nth(col)
            .map_or(usize::MAX, |(b, _)| b);
        self.changes
            .iter()
            .take_while(|(b, _)| *b <= byte)
            .last()
            .map(|(_, s)| s.clone())
            .unwrap_or_default()
    }
}

/// Parses the whole of `text` with `syntax` from scratch and returns the
/// scopes of every line (for syntax tests and other batch tools).
pub(crate) fn scope_stacks_for_text(
    syntaxes: &Syntaxes,
    syntax: SyntaxId,
    text: &str,
) -> Vec<LineScopes> {
    let mut parse = ParseState::new(syntaxes.reference(syntax));
    let mut path = ScopeStack::new();
    let lines: Vec<String> = text
        .split_inclusive('\n')
        .map(|l| {
            if l.ends_with('\n') {
                l.to_owned()
            } else {
                format!("{l}\n")
            }
        })
        .collect();
    let mut out: Vec<LineScopes> = Vec::with_capacity(lines.len());
    let mut finish = |done: Vec<syntect::parsing::LineOps>, out: &mut Vec<LineScopes>| {
        for ops in done {
            let line = lines[out.len()].clone();
            let mut changes = vec![(0, scope_string(&path))];
            for (idx, op) in ops {
                let _ = path.apply(&op);
                let s = scope_string(&path);
                match changes.last_mut() {
                    Some(last) if last.0 == idx => last.1 = s,
                    _ => changes.push((idx, s)),
                }
            }
            out.push(LineScopes {
                text: line,
                changes,
            });
        }
    };
    for line in &lines {
        match parse.parse_line_deferred(line, syntaxes.set()) {
            Ok(done) => finish(done, &mut out),
            Err(_) => break,
        }
    }
    let rest = parse.finish();
    finish(rest, &mut out);
    while out.len() < lines.len() {
        out.push(LineScopes {
            text: lines[out.len()].clone(),
            changes: Vec::new(),
        });
    }
    out
}
