//! Command implementations.

use std::collections::BTreeSet;

use hl_buffer::normalize_newlines;
use hl_text::{Bias, Change, Point, Region, map_point_through};
use hl_undo::{Edit, UndoStep};
use serde_json::Value;

use crate::motion::{self, is_word_at};
use crate::wrap::{self, LineRows, WrapLayout};
use crate::{CommandResult, FindState, View};

pub(crate) type Item = (Region, Option<f32>);

/// The outcome of applying a batch of edits: where everything ended up.
pub(crate) struct Applied {
    /// Forward-ordered changes (each position valid after the earlier ones).
    pub(crate) changes: Vec<Change>,
    /// New start of each spec's inserted text.
    pub(crate) starts: Vec<Point>,
    /// Inserted length of each spec, in chars.
    pub(crate) lens: Vec<usize>,
}

fn arg_bool(args: &Value, key: &str, default: bool) -> bool {
    args.get(key).and_then(Value::as_bool).unwrap_or(default)
}

fn arg_str<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str)
}

pub(crate) fn plain(r: Region) -> Item {
    (r, None)
}

pub(crate) fn caret(p: Point) -> Item {
    (Region::point(p), None)
}

/// A region from `a` to `b` taking the direction of `like`.
pub(crate) fn directed(like: Region, begin: Point, end: Point) -> Region {
    if like.is_reversed() {
        Region::new(end, begin)
    } else {
        Region::new(begin, end)
    }
}

impl View {
    // ---- plumbing -------------------------------------------------------

    pub(crate) fn regions(&self) -> Vec<Region> {
        self.selection.iter().collect()
    }

    pub(crate) fn set_regions(&mut self, items: impl IntoIterator<Item = Item>) {
        let len = self.buffer.len();
        let mut sel = hl_selection::Selection::new();
        for (r, x) in items {
            sel.add_with_xpos(Region::new(r.a.min(len), r.b.min(len)), x);
        }
        if sel.is_empty() {
            sel.set_single(Region::point(0));
        }
        self.selection = sel;
        self.no_selection = false;
    }

    pub(crate) fn seps(&self) -> &str {
        &self.settings.word_separators
    }

    pub(crate) fn tab(&self) -> usize {
        self.settings.tab_size.max(1)
    }

    fn line_start(&self, pt: Point) -> Point {
        self.buffer.line_region(self.buffer.line_of(pt)).a
    }

    /// Lines touched by the regions; a non-empty region ending at a line
    /// start does not touch that last line.
    pub(crate) fn lines_of(&self, regs: &[Region]) -> BTreeSet<usize> {
        let mut out = BTreeSet::new();
        for r in regs {
            let l1 = self.buffer.line_of(r.begin());
            let mut l2 = self.buffer.line_of(r.end());
            if !r.is_empty() && l2 > l1 && self.buffer.line_region(l2).a == r.end() {
                l2 -= 1;
            }
            out.extend(l1..=l2);
        }
        out
    }

    /// Apply `specs` (ascending, non-overlapping regions of the current text
    /// and their replacement text) as one undo transaction, then set the
    /// selection from `sel`.
    pub(crate) fn edit(
        &mut self,
        command: &str,
        mut specs: Vec<(Region, String)>,
        sel: impl FnOnce(&Applied, &[Region]) -> Vec<Item>,
    ) {
        let len = self.buffer.len();
        let mut prev_end = 0;
        for (r, t) in &mut specs {
            let b = r.begin().max(prev_end).min(len);
            let e = r.end().max(b).min(len);
            *r = Region::new(b, e);
            prev_end = e;
            if let std::borrow::Cow::Owned(n) = normalize_newlines(t) {
                *t = n;
            }
        }
        let before = self.regions();
        let now = self.clock.now();
        self.history.begin(command, before, now);
        for (r, t) in specs.iter().rev() {
            let removed = self.buffer.substr(*r);
            self.buffer.replace(*r, t);
            self.history
                .record(Edit::new(r.begin(), removed, t.clone()));
        }
        let mut applied = Applied {
            changes: Vec::new(),
            starts: Vec::new(),
            lens: Vec::new(),
        };
        let mut shift: isize = 0;
        for (r, t) in &specs {
            let n = t.chars().count();
            let start = (r.begin() as isize + shift) as usize;
            applied.changes.push(Change::replace(start, r.size(), n));
            applied.starts.push(start);
            applied.lens.push(n);
            shift += n as isize - r.size() as isize;
        }
        let orig: Vec<Region> = specs.iter().map(|(r, _)| *r).collect();
        let items = sel(&applied, &orig);
        self.set_regions(items);
        self.snippet_after_edit(&applied.changes);
        let after = self.regions();
        self.history.commit(after);
    }

    /// Apply replacements `(region, text)` as ONE undo transaction named
    /// `command`. The regions refer to the current text, must be ascending
    /// and non-overlapping (overlaps are clipped). Afterwards the inserted
    /// texts are selected (`select == true`) or carets sit after them.
    /// Used by Find panel replace commands.
    pub fn apply_replacements(
        &mut self,
        command: &str,
        specs: Vec<(Region, String)>,
        select: bool,
    ) {
        if specs.is_empty() {
            return;
        }
        self.edit(command, specs, |a, _| {
            a.starts
                .iter()
                .zip(&a.lens)
                .map(|(&s, &n)| {
                    if select {
                        plain(Region::new(s, s + n))
                    } else {
                        caret(s + n)
                    }
                })
                .collect()
        });
        self.sync_folds();
        self.unfold_selection_hits();
    }

    /// Map regions through forward changes. Non-empty regions keep their
    /// text; cursors use `cursor_bias`.
    pub(crate) fn map_regions(regs: &[Region], changes: &[Change], cursor_bias: Bias) -> Vec<Item> {
        regs.iter()
            .map(|r| {
                if r.is_empty() {
                    caret(map_point_through(r.a, changes, cursor_bias))
                } else {
                    let b = map_point_through(r.begin(), changes, Bias::Before);
                    let e = map_point_through(r.end(), changes, Bias::After).max(b);
                    plain(directed(*r, b, e))
                }
            })
            .collect()
    }

    fn note_selection_change(&mut self, before: Vec<Region>, after: Vec<Region>) {
        if self.history.can_soft_redo() {
            // Keep the redo branch alive.
            self.history.break_coalescing();
        } else {
            self.history.record_selection_change(before, after);
        }
    }

    // ---- dispatch -------------------------------------------------------

    /// Run a command by its Sublime name with JSON arguments (use
    /// `Value::Null` for none). See the crate docs for the supported set.
    pub fn run_command(&mut self, name: &str, args: &Value) -> CommandResult {
        self.run_command_inner(name, args, None)
    }

    /// Like [`run_command`](Self::run_command), but with a layout that tells
    /// the view how lines wrap. When `word_wrap` is on, vertical and
    /// line-end motion then follows visual rows (see the crate docs);
    /// otherwise the layout is ignored.
    pub fn run_command_with_layout(
        &mut self,
        name: &str,
        args: &Value,
        layout: &mut dyn WrapLayout,
    ) -> CommandResult {
        self.run_command_inner(name, args, Some(layout))
    }

    fn run_command_inner(
        &mut self,
        name: &str,
        args: &Value,
        layout: Option<&mut dyn WrapLayout>,
    ) -> CommandResult {
        let layout = if self.settings.word_wrap {
            layout
        } else {
            None
        };
        let before = self.regions();
        let count = self.buffer.change_count();
        let mut fold_cmd = false;
        let res = match name {
            "insert" => match arg_str(args, "characters") {
                Some(c) => {
                    self.cmd_insert(c);
                    CommandResult::Handled
                }
                None => CommandResult::Error("insert needs \"characters\"".into()),
            },
            // Sublime's `append`: text at the end of the buffer as one undo
            // step (output panels). Carets at the end move along; `force`
            // and `scroll_to_end` are accepted (there is no read-only mode
            // and scrolling follows the caret).
            "append" => match arg_str(args, "characters") {
                Some(c) => {
                    let end = self.buffer().len();
                    self.edit_replace(Region::point(end), c);
                    CommandResult::Handled
                }
                None => CommandResult::Error("append needs \"characters\"".into()),
            },
            "left_delete" => {
                self.cmd_delete(false);
                CommandResult::Handled
            }
            "right_delete" => {
                self.cmd_delete(true);
                CommandResult::Handled
            }
            "delete_word" => {
                self.cmd_delete_word(
                    arg_bool(args, "forward", true),
                    arg_bool(args, "sub_words", false),
                );
                CommandResult::Handled
            }
            "move" => self.cmd_move(args, layout),
            "move_to" => self.cmd_move_to(args, layout),
            "toggle_setting" => self.cmd_toggle_setting(args),
            "set_setting" => self.cmd_set_setting(args),
            "select_all" => {
                let len = self.buffer.len();
                self.set_regions([plain(Region::new(0, len))]);
                CommandResult::Handled
            }
            "single_selection" => {
                if let Some(first) = self.selection.first() {
                    self.set_regions([plain(first)]);
                }
                CommandResult::Handled
            }
            "split_selection_into_lines" => {
                self.cmd_split_lines();
                CommandResult::Handled
            }
            "select_lines" => {
                self.cmd_select_lines(arg_bool(args, "forward", true));
                CommandResult::Handled
            }
            "expand_selection" => match arg_str(args, "to") {
                Some("line") => {
                    self.cmd_expand_line();
                    CommandResult::Handled
                }
                Some("word") => {
                    self.cmd_expand_word();
                    CommandResult::Handled
                }
                Some("brackets") => {
                    self.cmd_expand_brackets();
                    CommandResult::Handled
                }
                Some("indentation") => {
                    self.cmd_expand_indentation();
                    CommandResult::Handled
                }
                Some("scope") => CommandResult::Error(
                    "expand_selection to scope needs syntax highlighting".into(),
                ),
                other => CommandResult::Error(format!("expand_selection: bad \"to\": {other:?}")),
            },
            "find_under_expand" => {
                self.cmd_find_under_expand(false);
                CommandResult::Handled
            }
            "find_under_expand_skip" => {
                self.cmd_find_under_expand(true);
                CommandResult::Handled
            }
            "delete_line" => {
                self.cmd_delete_line();
                CommandResult::Handled
            }
            "close_tag" => self.cmd_close_tag(arg_bool(args, "insert_slash", false)),
            "insert_line_after" => {
                self.cmd_insert_line(true);
                CommandResult::Handled
            }
            "insert_line_before" => {
                self.cmd_insert_line(false);
                CommandResult::Handled
            }
            "sort_lines" => {
                let case = arg_bool(args, "case_sensitive", false);
                let reverse = arg_bool(args, "reverse", false);
                self.cmd_reorder_lines(name, |lines| {
                    if case {
                        lines.sort();
                    } else {
                        lines.sort_by_key(|s| s.to_lowercase());
                    }
                    if reverse {
                        lines.reverse();
                    }
                });
                CommandResult::Handled
            }
            "insert_snippet" => self.cmd_insert_snippet(args),
            "next_field" => self.cmd_next_field(true),
            "prev_field" => self.cmd_next_field(false),
            "clear_fields" => {
                self.snippet = None;
                CommandResult::Handled
            }
            "commit_completion" => self.cmd_commit_completion(args),
            "undo" => self.history_step(|h| h.undo()),
            "redo" => self.history_step(|h| h.redo()),
            "soft_undo" => self.history_step(|h| h.soft_undo()),
            "soft_redo" => self.history_step(|h| h.soft_redo()),
            "copy" => CommandResult::Clipboard(self.cmd_copy(false)),
            "cut" => CommandResult::Clipboard(self.cmd_copy(true)),
            "paste" => match arg_str(args, "text") {
                Some(t) => {
                    self.cmd_paste(t);
                    CommandResult::Handled
                }
                None => CommandResult::Error("paste needs \"text\"".into()),
            },
            "indent" => {
                self.cmd_indent();
                CommandResult::Handled
            }
            "unindent" => {
                self.cmd_unindent();
                CommandResult::Handled
            }
            "duplicate_line" => {
                self.cmd_duplicate();
                CommandResult::Handled
            }
            "swap_line_up" => {
                self.cmd_swap_lines(true);
                CommandResult::Handled
            }
            "swap_line_down" => {
                self.cmd_swap_lines(false);
                CommandResult::Handled
            }
            "join_lines" => {
                self.cmd_join_lines();
                CommandResult::Handled
            }
            "upper_case" => {
                self.cmd_transform(name, str::to_uppercase);
                CommandResult::Handled
            }
            "lower_case" => {
                self.cmd_transform(name, str::to_lowercase);
                CommandResult::Handled
            }
            "title_case" => {
                self.cmd_transform(name, crate::transform::title_case);
                CommandResult::Handled
            }
            "swap_case" => {
                self.cmd_transform(name, crate::transform::swap_case);
                CommandResult::Handled
            }
            "permute_lines" => self.cmd_permute_lines(arg_str(args, "operation").unwrap_or("")),
            "permute_selection" => {
                self.cmd_permute_selection(arg_str(args, "operation").unwrap_or(""))
            }
            "reindent" => {
                self.cmd_reindent();
                CommandResult::Handled
            }
            "wrap_lines" => {
                let width = args
                    .get("width")
                    .and_then(Value::as_u64)
                    .map(|w| w as usize)
                    .filter(|w| *w > 0)
                    .unwrap_or(if self.settings.wrap_width > 0 {
                        self.settings.wrap_width
                    } else {
                        78
                    });
                self.cmd_wrap_lines(width);
                CommandResult::Handled
            }
            "trim_trailing_white_space" => {
                self.cmd_trim_trailing_white_space(arg_bool(args, "not_on_caret", false));
                CommandResult::Handled
            }
            "toggle_comment" => self.cmd_toggle_comment(arg_bool(args, "block", false)),
            "transpose" => {
                self.cmd_transpose();
                CommandResult::Handled
            }
            _ => match self.fold_command(name, args) {
                Some(r) => {
                    fold_cmd = true;
                    r
                }
                None => return CommandResult::Unknown,
            },
        };
        self.sync_folds();
        if !fold_cmd {
            self.unfold_selection_hits();
        }
        self.snippet_validate(name);
        let history_cmd = matches!(name, "undo" | "redo" | "soft_undo" | "soft_redo");
        if !history_cmd && self.buffer.change_count() == count {
            let after = self.regions();
            if after != before {
                self.note_selection_change(before, after);
            }
        }
        res
    }

    fn history_step(
        &mut self,
        f: impl FnOnce(&mut hl_undo::UndoHistory) -> Option<UndoStep>,
    ) -> CommandResult {
        let Some(step) = f(&mut self.history) else {
            return CommandResult::Handled;
        };
        let count = self.buffer.change_count();
        for e in &step.edits {
            let n = e.removed.chars().count();
            let r = Region::new(e.pos, e.pos + n);
            self.buffer.replace(r, &e.inserted);
        }
        if step.selection.is_empty() {
            let changes = self.buffer.changes_since(count).to_vec();
            let mut sel = self.selection.clone();
            sel.map_through(&changes);
            self.selection = sel;
        } else {
            self.set_regions(step.selection.iter().map(|r| plain(*r)));
        }
        CommandResult::Handled
    }

    // ---- insertion & deletion ------------------------------------------

    fn cmd_insert(&mut self, chars: &str) {
        let regs = self.regions();
        let tab = self.tab();
        let newline = chars == "\n";
        // The decrease-indent rule only applies to single inserted chars.
        let single = !newline && chars.chars().count() == 1;
        let mut specs: Vec<(Region, String)> = Vec::with_capacity(regs.len() * 2);
        let mut insert_idx: Vec<usize> = Vec::with_capacity(regs.len());
        let mut dedented: BTreeSet<usize> = BTreeSet::new();
        for r in &regs {
            let b = r.begin();
            let text = if newline && self.settings.auto_indent {
                let line = self.buffer.line_of(b);
                let col = b - self.buffer.line_region(line).a;
                let ws: String = motion::leading_ws(&self.buffer, line)
                    .chars()
                    .take(col)
                    .collect();
                let mut t = format!("\n{ws}");
                let lr = self.buffer.line_region(line);
                let upto = self.buffer.substr(Region::new(lr.a, b));
                if crate::indent_rules::increase_indent(&self.settings, &upto) {
                    t.push_str(&crate::indent_rules::indent_unit(&self.settings, tab));
                }
                t
            } else if chars == "\t" && self.settings.translate_tabs_to_spaces {
                // Always a full tab_size, not up to the next tab stop.
                " ".repeat(tab)
            } else {
                chars.to_string()
            };
            if single {
                // Typing e.g. a closing brace may dedent the current line;
                // at most once per line, and only when the insert cannot
                // overlap the dedent region at the line start.
                let line = self.buffer.line_of(b);
                let lr = self.buffer.line_region(line);
                let n = crate::indent_rules::dedent_len(&self.buffer.substr(lr), tab);
                if n > 0 && b >= lr.a + n && dedented.insert(line) {
                    let upto = format!("{}{}", self.buffer.substr(Region::new(lr.a, b)), text);
                    if crate::indent_rules::decrease_indent(&self.settings, &upto) {
                        specs.push((Region::new(lr.a, lr.a + n), String::new()));
                    }
                }
            }
            insert_idx.push(specs.len());
            // Overwrite mode: a single typed character at an empty caret
            // replaces the character after it (never a line break).
            let target = if self.overwrite && single && r.is_empty() && r.a < self.buffer.len() {
                let next = self.buffer.substr(Region::new(r.a, r.a + 1));
                if next == "\n" || next == "\r" {
                    *r
                } else {
                    Region::new(r.a, r.a + 1)
                }
            } else {
                *r
            };
            specs.push((target, text));
        }
        self.edit("insert", specs, |ap, _| {
            insert_idx
                .iter()
                .map(|&i| caret(ap.starts[i] + ap.lens[i]))
                .collect()
        });
    }

    fn cmd_delete(&mut self, forward: bool) {
        let regs = self.regions();
        let len = self.buffer.len();
        let tab = self.tab();
        let specs: Vec<(Region, String)> = regs
            .iter()
            .map(|r| {
                if !r.is_empty() {
                    return (*r, String::new());
                }
                let p = r.a;
                let del = if forward {
                    Region::new(p, (p + 1).min(len))
                } else if p == 0 {
                    Region::point(0)
                } else {
                    let ls = self.line_start(p);
                    let col = p - ls;
                    let all_spaces = col > 0
                        && self.settings.translate_tabs_to_spaces
                        && self
                            .buffer
                            .substr(Region::new(ls, p))
                            .chars()
                            .all(|c| c == ' ');
                    let n = if all_spaces {
                        match col % tab {
                            0 => tab,
                            m => m,
                        }
                    } else {
                        1
                    };
                    Region::new(p - n.min(col.max(1)), p)
                };
                (del, String::new())
            })
            .collect();
        let name = if forward {
            "right_delete"
        } else {
            "left_delete"
        };
        self.edit(name, specs, |ap, _| {
            ap.starts.iter().map(|s| caret(*s)).collect()
        });
    }

    fn cmd_delete_word(&mut self, forward: bool, sub_words: bool) {
        let regs = self.regions();
        let specs: Vec<(Region, String)> = regs
            .iter()
            .map(|r| {
                if !r.is_empty() {
                    return (*r, String::new());
                }
                let p = r.a;
                let del = match (forward, sub_words) {
                    (true, false) => {
                        Region::new(p, motion::word_end_forward(&self.buffer, self.seps(), p))
                    }
                    (true, true) => {
                        Region::new(p, motion::subword_end_forward(&self.buffer, self.seps(), p))
                    }
                    (false, false) => {
                        Region::new(motion::words_backward(&self.buffer, self.seps(), p), p)
                    }
                    (false, true) => {
                        Region::new(motion::subwords_backward(&self.buffer, self.seps(), p), p)
                    }
                };
                (del, String::new())
            })
            .collect();
        self.edit("delete_word", specs, |ap, _| {
            ap.starts.iter().map(|s| caret(*s)).collect()
        });
    }

    // ---- movement -------------------------------------------------------

    fn cmd_move(&mut self, args: &Value, mut layout: Option<&mut dyn WrapLayout>) -> CommandResult {
        let forward = arg_bool(args, "forward", true);
        let extend = arg_bool(args, "extend", false);
        let by = arg_str(args, "by").unwrap_or("characters");
        let len = self.buffer.len();
        let sels: Vec<_> = self.selection.regions().to_vec();
        let mut out: Vec<Item> = Vec::with_capacity(sels.len());
        for s in sels {
            let r = s.region;
            let item = match by {
                "characters" | "words" | "word_ends" | "subwords" | "subword_ends" => {
                    if !extend && !r.is_empty() && by == "characters" {
                        caret(if forward { r.end() } else { r.begin() })
                    } else {
                        let p = r.b;
                        let np = match (by, forward) {
                            ("characters", true) => (p + 1).min(len),
                            ("characters", false) => p.saturating_sub(1),
                            ("words", true) => motion::words_forward(&self.buffer, self.seps(), p),
                            ("word_ends", true) => {
                                motion::word_end_forward(&self.buffer, self.seps(), p)
                            }
                            ("subword_ends" | "subwords", true) => {
                                motion::subword_end_forward(&self.buffer, self.seps(), p)
                            }
                            ("subwords" | "subword_ends", false) => {
                                motion::subwords_backward(&self.buffer, self.seps(), p)
                            }
                            _ => motion::words_backward(&self.buffer, self.seps(), p),
                        };
                        let np = self.out_of_fold(np, forward);
                        (
                            if extend {
                                Region::new(r.a, np)
                            } else {
                                Region::point(np)
                            },
                            None,
                        )
                    }
                }
                "lines" | "pages" => {
                    let n = if by == "pages" {
                        self.settings.viewport_lines.max(1)
                    } else {
                        1
                    };
                    if let Some(layout) = layout.as_deref_mut() {
                        let (np, x, at_edge) = wrap::move_rows(
                            &self.buffer,
                            layout,
                            &self.fold_index(),
                            r.b,
                            s.xpos,
                            forward,
                            n,
                        );
                        let np = self.out_of_fold(np, false);
                        let reg = if extend {
                            Region::new(r.a, np)
                        } else {
                            Region::point(np)
                        };
                        out.push((reg, (!at_edge).then_some(x)));
                        continue;
                    }
                    let tab = self.tab();
                    let x = s
                        .xpos
                        .unwrap_or_else(|| motion::visual_col(&self.buffer, tab, r.b) as f32);
                    let idx = self.fold_index();
                    let vis = idx.visible_count(self.buffer.line_count());
                    let cur = idx.visible_index(self.buffer.line_of(r.b));
                    let at_edge = if forward { cur + 1 >= vis } else { cur == 0 };
                    let np = if at_edge {
                        if forward { len } else { 0 }
                    } else {
                        let v = if forward {
                            (cur + n).min(vis - 1)
                        } else {
                            cur.saturating_sub(n)
                        };
                        let p = motion::point_at_col(&self.buffer, tab, idx.line_at_visible(v), x);
                        self.out_of_fold(p, false)
                    };
                    let reg = if extend {
                        Region::new(r.a, np)
                    } else {
                        Region::point(np)
                    };
                    // Jumping to the buffer edge forgets the remembered column.
                    (reg, (!at_edge).then_some(x))
                }
                other => return CommandResult::Error(format!("move: bad \"by\": {other}")),
            };
            out.push(item);
        }
        self.set_regions(out);
        CommandResult::Handled
    }

    fn cmd_move_to(
        &mut self,
        args: &Value,
        mut layout: Option<&mut dyn WrapLayout>,
    ) -> CommandResult {
        let extend = arg_bool(args, "extend", false);
        let to = arg_str(args, "to").unwrap_or("");
        let len = self.buffer.len();
        let mut out: Vec<Item> = Vec::new();
        let idx = self.fold_index();
        for r in self.regions() {
            let p = r.b;
            let line = self.buffer.line_of(p);
            let lr = self.buffer.line_region(line);
            let hard_start = self.buffer.line_region(idx.display_start(line)).a;
            let hard_end = self.buffer.line_region(idx.display_end(line)).b;
            let np = match to {
                "bof" => 0,
                "eof" => len,
                "hardbol" => hard_start,
                "hardeol" => hard_end,
                "brackets" => crate::brackets::jump_target(&self.buffer, p).unwrap_or(p),
                "bol" | "eol" if layout.is_some() => {
                    let rows = LineRows::new(&self.buffer, line, layout.as_deref_mut().unwrap());
                    let row = rows.row_of(p);
                    if to == "eol" {
                        // End of the visual row; again: end of the line.
                        let last = rows.row_last(row);
                        if p == last { lr.b } else { last }
                    } else if row > 0 && p != rows.start + rows.starts[row] {
                        rows.start + rows.starts[row]
                    } else {
                        let ie = motion::indent_end(&self.buffer, line);
                        if p == ie { lr.a } else { ie }
                    }
                }
                "eol" => hard_end,
                "bol" => {
                    let ie = motion::indent_end(&self.buffer, line);
                    if p == ie { lr.a } else { ie }
                }
                other => return CommandResult::Error(format!("move_to: bad \"to\": {other}")),
            };
            out.push(plain(if extend {
                Region::new(r.a, np)
            } else {
                Region::point(np)
            }));
        }
        self.set_regions(out);
        CommandResult::Handled
    }

    // ---- settings ---------------------------------------------------------

    /// Forget remembered columns (their unit changes with the wrap mode).
    fn clear_xpos(&mut self) {
        let items: Vec<Item> = self.regions().into_iter().map(plain).collect();
        self.set_regions(items);
    }

    fn bool_setting(&mut self, name: &str) -> Option<&mut bool> {
        match name {
            "word_wrap" => Some(&mut self.settings.word_wrap),
            "translate_tabs_to_spaces" => Some(&mut self.settings.translate_tabs_to_spaces),
            "auto_indent" => Some(&mut self.settings.auto_indent),
            _ => None,
        }
    }

    fn cmd_toggle_setting(&mut self, args: &Value) -> CommandResult {
        let Some(name) = arg_str(args, "setting") else {
            return CommandResult::Error("toggle_setting needs \"setting\"".into());
        };
        match self.bool_setting(name) {
            Some(v) => *v = !*v,
            None => return CommandResult::Error(format!("not a boolean setting: {name}")),
        }
        if name == "word_wrap" {
            self.clear_xpos();
        }
        CommandResult::Handled
    }

    fn cmd_set_setting(&mut self, args: &Value) -> CommandResult {
        let Some(name) = arg_str(args, "setting") else {
            return CommandResult::Error("set_setting needs \"setting\"".into());
        };
        let Some(value) = args.get("value") else {
            return CommandResult::Error("set_setting needs \"value\"".into());
        };
        let number = value.as_u64().map(|n| n as usize);
        match (name, value.as_bool(), number) {
            ("wrap_width", _, Some(n)) => self.settings.wrap_width = n,
            ("tab_size", _, Some(n)) if n > 0 => self.settings.tab_size = n,
            (_, Some(b), _) if self.bool_setting(name).is_some() => {
                if let Some(v) = self.bool_setting(name) {
                    *v = b;
                }
            }
            _ => return CommandResult::Error(format!("bad setting or value: {name}")),
        }
        if name == "word_wrap" {
            self.clear_xpos();
        }
        CommandResult::Handled
    }

    // ---- selection commands --------------------------------------------

    fn cmd_split_lines(&mut self) {
        let mut out: Vec<Item> = Vec::new();
        for r in self.regions() {
            let (b, e) = (r.begin(), r.end());
            let l1 = self.buffer.line_of(b);
            let mut l2 = self.buffer.line_of(e);
            if r.is_empty() || l1 == l2 {
                out.push(plain(r));
                continue;
            }
            if self.buffer.line_region(l2).a == e {
                l2 -= 1;
            }
            for l in l1..=l2 {
                out.push(caret(self.buffer.line_region(l).b.min(e)));
            }
        }
        self.set_regions(out);
    }

    fn cmd_select_lines(&mut self, forward: bool) {
        let tab = self.tab();
        let mut out: Vec<Item> = self
            .selection
            .regions()
            .iter()
            .map(|s| (s.region, s.xpos))
            .collect();
        let sels: Vec<_> = self.selection.regions().to_vec();
        for s in sels {
            let r = s.region;
            let x = s
                .xpos
                .unwrap_or_else(|| motion::visual_col(&self.buffer, tab, r.b) as f32);
            let line = if forward {
                self.buffer.line_of(r.end()) + 1
            } else {
                match self.buffer.line_of(r.begin()).checked_sub(1) {
                    Some(l) => l,
                    None => continue,
                }
            };
            if line >= self.buffer.line_count() {
                continue;
            }
            out.push((
                Region::point(motion::point_at_col(&self.buffer, tab, line, x)),
                Some(x),
            ));
        }
        self.set_regions(out);
    }

    fn cmd_expand_line(&mut self) {
        let len = self.buffer.len();
        let mut out: Vec<Item> = Vec::new();
        for r in self.regions() {
            let (b, e) = (r.begin(), r.end());
            let s = self.buffer.full_line_region(self.buffer.line_of(b)).a;
            let el = self.buffer.line_of(e);
            let mut end = if !r.is_empty() && self.buffer.line_region(el).a == e && el > 0 {
                e
            } else {
                self.buffer.full_line_region(el).b
            };
            if (s, end) == (b, e) && end < len {
                end = self.buffer.full_line_region(self.buffer.line_of(end)).b;
            }
            out.push(plain(Region::new(s, end)));
        }
        self.set_regions(out);
    }

    fn cmd_expand_word(&mut self) {
        let len = self.buffer.len();
        let mut out: Vec<Item> = Vec::new();
        for r in self.regions() {
            let seps = self.seps().to_string();
            if r.is_empty() {
                out.push(plain(
                    motion::word_at(&self.buffer, &seps, r.a).unwrap_or(r),
                ));
                continue;
            }
            let (mut b, mut e) = (r.begin(), r.end());
            while b > 0
                && is_word_at(&self.buffer, &seps, b - 1)
                && is_word_at(&self.buffer, &seps, b)
            {
                b -= 1;
            }
            while e < len
                && is_word_at(&self.buffer, &seps, e)
                && is_word_at(&self.buffer, &seps, e - 1)
            {
                e += 1;
            }
            out.push(plain(directed(r, b, e)));
        }
        self.set_regions(out);
    }

    fn cmd_find_under_expand(&mut self, skip: bool) {
        let seps = self.seps().to_string();
        if !self.selection.has_non_empty_region() {
            let out: Vec<Item> = self
                .regions()
                .into_iter()
                .map(|r| plain(motion::word_at(&self.buffer, &seps, r.a).unwrap_or(r)))
                .collect();
            self.set_regions(out);
            self.find_state = Some(FindState {
                regions: self.regions(),
                whole_word: true,
            });
            return;
        }
        let whole_word = self
            .find_state
            .as_ref()
            .is_some_and(|f| f.whole_word && f.regions == self.regions());
        let Some(last) = self.selection.iter().rev().find(|r| !r.is_empty()) else {
            return;
        };
        let needle = self.buffer.substr(last);
        let text = self.buffer.text();
        let byte_of = |p: Point| text.char_indices().nth(p).map_or(text.len(), |(i, _)| i);
        let from = byte_of(last.end());
        let ok = |start_b: usize| -> bool {
            if !whole_word {
                return true;
            }
            let before = text[..start_b].chars().next_back();
            let after = text[start_b + needle.len()..].chars().next();
            let is_w = |c: char| motion::class_of(c, &seps) == motion::Class::Word;
            !before.is_some_and(is_w) && !after.is_some_and(is_w)
        };
        let search = |lo: usize, hi: usize| -> Option<usize> {
            let mut at = lo;
            while at <= hi {
                let i = at + text[at..].find(&needle)?;
                if i > hi {
                    return None;
                }
                if ok(i) {
                    return Some(i);
                }
                at = i + text[i..].chars().next().map_or(1, char::len_utf8);
            }
            None
        };
        let hit = search(from, text.len()).or_else(|| search(0, from));
        if let Some(i) = hit {
            let start = text[..i].chars().count();
            let r = Region::new(start, start + needle.chars().count());
            if !self.selection.contains(r) {
                let mut sel = self.selection.clone();
                if skip {
                    sel.subtract(last);
                }
                sel.add(if last.is_reversed() {
                    Region::new(r.b, r.a)
                } else {
                    r
                });
                self.selection = sel;
                self.no_selection = false;
            }
        }
        self.find_state = Some(FindState {
            regions: self.regions(),
            whole_word,
        });
    }

    // ---- clipboard ------------------------------------------------------

    fn cmd_copy(&mut self, cut: bool) -> String {
        let regs = self.regions();
        let any = regs.iter().any(|r| !r.is_empty());
        let mut parts: Vec<String> = Vec::new();
        let mut specs: Vec<(Region, String)> = Vec::new();
        let mut last_line: Option<usize> = None;
        let mut line_mode = false;
        for r in &regs {
            if any {
                if r.is_empty() {
                    specs.push((*r, String::new()));
                } else {
                    parts.push(self.buffer.substr(*r));
                    specs.push((*r, String::new()));
                }
            } else {
                line_mode = true;
                let l = self.buffer.line_of(r.a);
                let full = self.buffer.full_line_region(l);
                if last_line == Some(l) {
                    specs.push((Region::point(full.b), String::new()));
                } else {
                    parts.push(self.buffer.substr(full));
                    specs.push((full, String::new()));
                    last_line = Some(l);
                }
            }
        }
        let text = if line_mode {
            parts.concat()
        } else {
            parts.join("\n")
        };
        self.line_clip = (line_mode && !text.is_empty()).then(|| text.clone());
        if cut {
            self.edit("cut", specs, |ap, _| {
                ap.starts.iter().map(|s| caret(*s)).collect()
            });
        }
        text
    }

    fn cmd_paste(&mut self, text: &str) {
        let text = normalize_newlines(text).into_owned();
        let regs = self.regions();
        let n = regs.len();
        let parts: Vec<&str> = text.split('\n').collect();
        if n > 1 && parts.len() == n {
            let specs = regs
                .iter()
                .zip(&parts)
                .map(|(r, p)| (*r, (*p).to_string()))
                .collect();
            self.edit("paste", specs, |ap, _| {
                (0..n).map(|i| caret(ap.starts[i] + ap.lens[i])).collect()
            });
            return;
        }
        let line_mode = self.line_clip.as_deref() == Some(text.as_str())
            && text.ends_with('\n')
            && regs.iter().all(|r| r.is_empty());
        if line_mode {
            let mut keys: Vec<Point> = regs.iter().map(|r| self.line_start(r.a)).collect();
            keys.dedup();
            let specs = keys
                .iter()
                .map(|p| (Region::point(*p), text.clone()))
                .collect();
            let own: Vec<Point> = regs.iter().map(|r| self.line_start(r.a)).collect();
            self.edit("paste", specs, |ap, _| {
                regs.iter()
                    .zip(&own)
                    .map(|(r, ls)| {
                        let i = keys.binary_search(ls).unwrap_or(0);
                        caret(r.a + (ap.starts[i] - ls) + ap.lens[i])
                    })
                    .collect()
            });
            return;
        }
        let specs = regs.iter().map(|r| (*r, text.clone())).collect();
        self.edit("paste", specs, |ap, _| {
            (0..n).map(|i| caret(ap.starts[i] + ap.lens[i])).collect()
        });
    }

    // ---- line commands --------------------------------------------------

    fn cmd_indent(&mut self) {
        let regs = self.regions();
        let lines = self.lines_of(&regs);
        let tab = self.tab();
        let unit = if self.settings.translate_tabs_to_spaces {
            " ".repeat(tab)
        } else {
            "\t".to_string()
        };
        let multi = lines.len() > 1;
        let specs: Vec<(Region, String)> = lines
            .iter()
            .filter(|l| !multi || self.buffer.line_region(**l).size() > 0)
            .map(|l| (Region::point(self.buffer.line_region(*l).a), unit.clone()))
            .collect();
        self.edit("indent", specs, |ap, _| {
            Self::map_regions(&regs, &ap.changes, Bias::After)
        });
    }

    fn cmd_unindent(&mut self) {
        let regs = self.regions();
        let lines = self.lines_of(&regs);
        let tab = self.tab();
        let specs: Vec<(Region, String)> = lines
            .iter()
            .filter_map(|l| {
                let lr = self.buffer.line_region(*l);
                let text = self.buffer.substr(lr);
                let n = if text.starts_with('\t') {
                    1
                } else {
                    text.chars().take(tab).take_while(|c| *c == ' ').count()
                };
                (n > 0).then(|| (Region::new(lr.a, lr.a + n), String::new()))
            })
            .collect();
        self.edit("unindent", specs, |ap, _| {
            Self::map_regions(&regs, &ap.changes, Bias::Before)
        });
    }

    fn cmd_duplicate(&mut self) {
        let regs = self.regions();
        let keys: Vec<(Point, String)> = regs
            .iter()
            .map(|r| {
                if r.is_empty() {
                    let l = self.buffer.line_of(r.a);
                    let full = self.buffer.full_line_region(l);
                    let t = self.buffer.substr(full);
                    if t.ends_with('\n') {
                        (full.b, t)
                    } else {
                        (full.b, format!("\n{t}"))
                    }
                } else {
                    (r.end(), self.buffer.substr(*r))
                }
            })
            .collect();
        let mut uniq = keys.clone();
        uniq.sort();
        uniq.dedup();
        let specs = uniq
            .iter()
            .map(|(p, t)| (Region::point(*p), t.clone()))
            .collect();
        self.edit("duplicate_line", specs, |ap, _| {
            regs.iter()
                .zip(&keys)
                .map(|(r, k)| {
                    let i = uniq.binary_search(k).unwrap_or(0);
                    let start = ap.starts[i];
                    let len = ap.lens[i];
                    if r.is_empty() {
                        caret(r.a + (start - k.0) + len)
                    } else {
                        plain(directed(*r, start, start + len))
                    }
                })
                .collect()
        });
    }

    fn cmd_swap_lines(&mut self, up: bool) {
        let regs = self.regions();
        let lines: Vec<usize> = self.lines_of(&regs).into_iter().collect();
        // Blocks of consecutive lines: (first, last, delta if movable).
        let mut blocks: Vec<(usize, usize, Option<isize>)> = Vec::new();
        for l in lines {
            match blocks.last_mut() {
                Some(b) if b.1 + 1 == l => b.1 = l,
                _ => blocks.push((l, l, None)),
            }
        }
        let count = self.buffer.line_count();
        let mut specs: Vec<(Region, String)> = Vec::new();
        for b in &mut blocks {
            let (l1, l2) = (b.0, b.1);
            let blk = Region::new(self.buffer.line_region(l1).a, self.buffer.line_region(l2).b);
            let body = self.buffer.substr(blk);
            if up && l1 > 0 {
                let pl = self.buffer.line_region(l1 - 1);
                let prev = self.buffer.substr(pl);
                specs.push((Region::new(pl.a, blk.b), format!("{body}\n{prev}")));
                b.2 = Some(-(pl.size() as isize + 1));
            } else if !up && l2 + 1 < count {
                let nl = self.buffer.line_region(l2 + 1);
                let next = self.buffer.substr(nl);
                specs.push((Region::new(blk.a, nl.b), format!("{next}\n{body}")));
                b.2 = Some(nl.size() as isize + 1);
            }
        }
        let line_of: Vec<usize> = regs
            .iter()
            .map(|r| self.buffer.line_of(r.begin()))
            .collect();
        self.edit("swap_line", specs, |_, _| {
            regs.iter()
                .zip(&line_of)
                .map(|(r, line)| {
                    let delta = blocks
                        .iter()
                        .find(|b| b.0 <= *line && *line <= b.1)
                        .and_then(|b| b.2)
                        .unwrap_or(0);
                    let mv = |p: Point| (p as isize + delta) as usize;
                    plain(Region::new(mv(r.a), mv(r.b)))
                })
                .collect()
        });
    }

    fn cmd_join_lines(&mut self) {
        let regs = self.regions();
        let mut joins = BTreeSet::new();
        for r in &regs {
            let l1 = self.buffer.line_of(r.begin());
            let l2 = self.buffer.line_of(r.end()).max(l1 + 1);
            joins.extend(l1..l2);
        }
        let count = self.buffer.line_count();
        let specs: Vec<(Region, String)> = joins
            .into_iter()
            .filter(|l| l + 1 < count)
            .map(|l| {
                let cur = self.buffer.line_region(l);
                let next = self.buffer.line_region(l + 1);
                let ie = motion::indent_end(&self.buffer, l + 1);
                let sep = if ie == next.b || cur.size() == 0 {
                    ""
                } else {
                    " "
                };
                (Region::new(cur.b, ie), sep.to_string())
            })
            .collect();
        self.edit("join_lines", specs, |ap, _| {
            Self::map_regions(&regs, &ap.changes, Bias::Before)
        });
    }

    /// Replaces the text of every non-empty selection by `f(text)`, keeping
    /// the selections around the results (`upper_case`, `title_case`, ...).
    pub(crate) fn cmd_transform(&mut self, name: &str, f: impl Fn(&str) -> String) {
        let regs = self.regions();
        let specs: Vec<(Region, String)> = regs
            .iter()
            .map(|r| {
                if r.is_empty() {
                    (*r, String::new())
                } else {
                    (*r, f(&self.buffer.substr(*r)))
                }
            })
            .collect();
        self.edit(name, specs, |ap, orig| {
            regs.iter()
                .enumerate()
                .map(|(i, r)| {
                    if orig[i].is_empty() {
                        caret(ap.starts[i])
                    } else {
                        plain(directed(*r, ap.starts[i], ap.starts[i] + ap.lens[i]))
                    }
                })
                .collect()
        });
    }
}
