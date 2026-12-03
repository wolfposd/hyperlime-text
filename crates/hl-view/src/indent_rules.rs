//! Indentation rules (tmPreferences-style) and
//! `expand_selection {"to": "indentation"}`.
//!
//! The rule engine is driven by two optional regex patterns in
//! [`ViewSettings`](crate::ViewSettings) (syntax of the `regex` crate, like
//! tmPreferences' `increaseIndentPattern` / `decreaseIndentPattern`):
//!
//! - `insert "\n"` with `auto_indent` copies the current line's indentation
//!   (up to the caret column) and adds one indent level when the line **up
//!   to the caret** matches `increase_indent_pattern`.
//! - Inserting a **single character** that makes the current line up to the
//!   caret match `decrease_indent_pattern` (e.g. a closing `}`) dedents that
//!   line by one level in the same undo step. The dedent only happens when
//!   the caret is past the line's indentation and at most once per line per
//!   insert, so multi-cursor edits stay non-overlapping.
//!
//! Patterns are matched up to the caret (not against the whole line) and an
//! invalid pattern simply never matches. When the fields are `None` the
//! behaviour of `insert` is unchanged.

use hl_text::Region;
use regex::Regex;

use crate::commands::Item;
use crate::motion;
use crate::{View, ViewSettings};

/// The string one indentation level inserts (a tab, or `tab` spaces when
/// `translate_tabs_to_spaces` is on) — the same unit the `indent` command
/// uses.
pub(crate) fn indent_unit(settings: &ViewSettings, tab: usize) -> String {
    if settings.translate_tabs_to_spaces {
        " ".repeat(tab)
    } else {
        "\t".to_string()
    }
}

/// Compile `pattern`, treating invalid patterns as "never matches". An
/// empty (or all white space) pattern also never matches: tmPreferences use
/// `<string></string>` to switch an inherited rule off (Markdown clears
/// HTML's), while the empty regex would match every line.
fn compile(pattern: &str) -> Option<Regex> {
    if pattern.trim().is_empty() {
        return None;
    }
    Regex::new(pattern).ok()
}

/// True if `line_upto_caret` matches `increase_indent_pattern`.
pub(crate) fn increase_indent(settings: &ViewSettings, line_upto_caret: &str) -> bool {
    settings
        .increase_indent_pattern
        .as_deref()
        .and_then(compile)
        .is_some_and(|re| re.is_match(line_upto_caret))
}

/// True if `line_upto_caret` (after the inserted char) matches
/// `decrease_indent_pattern`.
pub(crate) fn decrease_indent(settings: &ViewSettings, line_upto_caret: &str) -> bool {
    settings
        .decrease_indent_pattern
        .as_deref()
        .and_then(compile)
        .is_some_and(|re| re.is_match(line_upto_caret))
}

/// How many chars one dedent level removes from the start of `line` (one tab,
/// or up to `tab` spaces), like `unindent`.
pub(crate) fn dedent_len(line: &str, tab: usize) -> usize {
    if line.starts_with('\t') {
        1
    } else {
        line.chars().take(tab).take_while(|c| *c == ' ').count()
    }
}

/// Visual width of `line`'s leading white space (tabs to `tab` stops).
fn indent_width(line: &str, tab: usize) -> usize {
    let mut w = 0;
    for c in line.chars() {
        match c {
            ' ' => w += 1,
            '\t' => w += tab - w % tab,
            _ => break,
        }
    }
    w
}

impl View {
    /// `reindent`: re-indents the lines of each selection (an empty one:
    /// its line) from the syntax's rules. Each line gets the indentation
    /// level of the previous non-blank line, one more if that line matches
    /// `increase_indent_pattern`, one less if this line matches
    /// `decrease_indent_pattern`; blank lines lose their white space. One
    /// undo step; carets keep their place relative to the line's text.
    pub(crate) fn cmd_reindent(&mut self) {
        let tab = self.tab();
        let unit = indent_unit(&self.settings, tab);
        let mut lines: Vec<usize> = Vec::new();
        for r in self.regions() {
            let l1 = self.buffer.line_of(r.begin());
            let mut l2 = self.buffer.line_of(r.end());
            if l2 > l1 && self.buffer.line_region(l2).a == r.end() {
                l2 -= 1;
            }
            lines.extend(l1..=l2);
        }
        lines.sort_unstable();
        lines.dedup();
        // New texts, computed top-down so a re-indented line is the base of
        // the next one.
        let mut new_text: std::collections::HashMap<usize, String> = Default::default();
        let text_of = |me: &View, nt: &std::collections::HashMap<usize, String>, l: usize| {
            nt.get(&l)
                .cloned()
                .unwrap_or_else(|| me.buffer.substr(me.buffer.line_region(l)))
        };
        for &l in &lines {
            let cur = text_of(self, &new_text, l);
            let body = cur.trim_start_matches([' ', '\t']);
            if body.is_empty() {
                new_text.insert(l, String::new());
                continue;
            }
            let prev = (0..l)
                .rev()
                .map(|p| text_of(self, &new_text, p))
                .find(|t| !t.trim().is_empty());
            let mut level = prev.as_ref().map_or(0, |p| indent_width(p, tab) / tab);
            if prev
                .as_ref()
                .is_some_and(|p| increase_indent(&self.settings, p))
            {
                level += 1;
            }
            if decrease_indent(&self.settings, body) {
                level = level.saturating_sub(1);
            }
            new_text.insert(l, format!("{}{body}", unit.repeat(level)));
        }
        let before = self.regions();
        let specs: Vec<(Region, String)> = lines
            .iter()
            .map(|&l| (self.buffer.line_region(l), new_text[&l].clone()))
            .filter(|(r, t)| self.buffer.substr(*r) != *t)
            .collect();
        if specs.is_empty() {
            return;
        }
        // Where each old position lands: chars before the line's text keep
        // their distance from the text start.
        let old: Vec<(Region, String)> = specs
            .iter()
            .map(|(r, _)| (*r, self.buffer.substr(*r)))
            .collect();
        let map_point = |p: usize| -> usize {
            let mut shift: isize = 0;
            for ((r, old_t), (_, new_t)) in old.iter().zip(&specs) {
                let old_ws = old_t
                    .chars()
                    .take_while(|c| *c == ' ' || *c == '\t')
                    .count();
                let new_ws = new_t
                    .chars()
                    .take_while(|c| *c == ' ' || *c == '\t')
                    .count();
                let delta = new_t.chars().count() as isize - old_t.chars().count() as isize;
                if p > r.end() {
                    shift += delta;
                } else if p >= r.begin() {
                    let col = p - r.begin();
                    let in_text = col.saturating_sub(old_ws);
                    let new_col = (new_ws + in_text).min(new_t.chars().count());
                    return (r.begin() as isize + shift) as usize + new_col;
                }
            }
            (p as isize + shift).max(0) as usize
        };
        let mapped: Vec<Region> = before
            .iter()
            .map(|r| Region::new(map_point(r.a), map_point(r.b)))
            .collect();
        self.edit("reindent", specs, |_, _| {
            mapped.into_iter().map(|r| (r, None)).collect()
        });
    }

    /// `expand_selection {"to": "indentation"}`: select the block of lines
    /// around each caret that have the same or deeper indentation than the
    /// caret's line. Blank lines do not end the block (they are included),
    /// except trailing blank lines, which are trimmed. Already covering
    /// exactly that block is a no-op.
    pub(crate) fn cmd_expand_indentation(&mut self) {
        let regs = self.regions();
        let count = self.buffer.line_count();
        let indent_of =
            |l: usize| motion::indent_end(&self.buffer, l) - self.buffer.line_region(l).a;
        let blank = |l: usize| {
            self.buffer
                .substr(self.buffer.line_region(l))
                .trim()
                .is_empty()
        };
        let out: Vec<Item> = regs
            .into_iter()
            .map(|r| {
                let line = self.buffer.line_of(r.begin());
                let base = indent_of(line);
                let mut first = line;
                while first > 0 && (blank(first - 1) || indent_of(first - 1) >= base) {
                    first -= 1;
                }
                let mut last = line;
                while last + 1 < count && (blank(last + 1) || indent_of(last + 1) >= base) {
                    last += 1;
                }
                while last > first && blank(last) {
                    last -= 1;
                }
                let a = self.buffer.line_region(first).a;
                let b = self.buffer.line_region(last).b;
                if r.begin() == a && r.end() == b {
                    (r, None)
                } else {
                    (Region::new(a, b), None)
                }
            })
            .collect();
        self.set_regions(out);
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use crate::testing::{assert_view, view};
    use crate::{CommandResult, View};

    fn run(v: &mut View, cmd: &str, args: Value) -> CommandResult {
        v.run_command(cmd, &args)
    }

    fn insert(v: &mut View, c: &str) {
        run(v, "insert", json!({"characters": c}));
    }

    fn rules_view(s: &str) -> View {
        let mut v = view(s);
        v.settings_mut().increase_indent_pattern = Some(r"\{\s*$".to_string());
        v.settings_mut().decrease_indent_pattern = Some(r"^\s*[}\])]".to_string());
        v
    }

    // ---- increase rule ----------------------------------------------------

    #[test]
    fn increase_indent_after_open_brace() {
        let mut v = rules_view("if (x) {|");
        insert(&mut v, "\n");
        assert_view(&v, "if (x) {\n\t|");
        // No match: plain auto-indent.
        let mut v = rules_view("if (x)|");
        insert(&mut v, "\n");
        assert_view(&v, "if (x)\n|");
    }

    #[test]
    fn increase_indent_stacks_on_existing_indent() {
        let mut v = rules_view("    if (x) {|");
        insert(&mut v, "\n");
        assert_view(&v, "    if (x) {\n    \t|");
    }

    #[test]
    fn increase_indent_uses_spaces_when_translating() {
        let mut v = rules_view("if (x) {|");
        v.settings_mut().translate_tabs_to_spaces = true;
        insert(&mut v, "\n");
        assert_view(&v, "if (x) {\n    |");
    }

    #[test]
    fn increase_indent_matches_up_to_caret_only() {
        // The `{` is after the caret, so the pattern must not match.
        let mut v = rules_view("if |(x) {");
        insert(&mut v, "\n");
        assert_view(&v, "if \n|(x) {");
    }

    #[test]
    fn increase_indent_needs_auto_indent() {
        let mut v = rules_view("if (x) {|");
        v.settings_mut().auto_indent = false;
        insert(&mut v, "\n");
        assert_view(&v, "if (x) {\n|");
    }

    #[test]
    fn no_patterns_keeps_behaviour() {
        let mut v = view("if (x) {|");
        insert(&mut v, "\n");
        assert_view(&v, "if (x) {\n|");
        let mut v = view("    |");
        insert(&mut v, "}");
        assert_view(&v, "    }|");
    }

    #[test]
    fn invalid_pattern_never_matches() {
        let mut v = view("if (x) {|");
        v.settings_mut().increase_indent_pattern = Some("(".into());
        v.settings_mut().decrease_indent_pattern = Some("(".into());
        insert(&mut v, "\n");
        assert_view(&v, "if (x) {\n|");
        insert(&mut v, "}");
        assert_view(&v, "if (x) {\n}|");
    }

    #[test]
    fn empty_pattern_disables_the_rule() {
        // Markdown clears HTML's rules with empty strings: Enter must not
        // indent, and typing must not dedent.
        let mut v = view("text|");
        v.settings_mut().increase_indent_pattern = Some(String::new());
        v.settings_mut().decrease_indent_pattern = Some(String::new());
        insert(&mut v, "\n");
        assert_view(&v, "text\n|");
        insert(&mut v, "a");
        assert_view(&v, "text\na|");
        let mut v = view("    |");
        v.settings_mut().decrease_indent_pattern = Some(" ".into());
        insert(&mut v, "x");
        assert_view(&v, "    x|");
    }

    // ---- decrease rule ----------------------------------------------------

    #[test]
    fn decrease_indent_on_closing_brace() {
        let mut v = rules_view("if (x) {\n    |");
        insert(&mut v, "}");
        // The line dedents one level; the caret ends after the typed '}'.
        assert_view(&v, "if (x) {\n}|");
    }

    #[test]
    fn decrease_indent_removes_one_tab() {
        let mut v = rules_view("if (x) {\n\t|");
        insert(&mut v, "}");
        assert_view(&v, "if (x) {\n}|");
    }

    #[test]
    fn decrease_indent_partial_spaces() {
        let mut v = rules_view("if (x) {\n      |");
        insert(&mut v, "}");
        // 6 spaces of indentation, one level is 4: two remain.
        assert_view(&v, "if (x) {\n  }|");
    }

    #[test]
    fn decrease_indent_needs_pattern_match() {
        let mut v = rules_view("if (x) {\n    |");
        insert(&mut v, "x");
        assert_view(&v, "if (x) {\n    x|");
    }

    #[test]
    fn decrease_indent_multi_cursor_one_undo_step() {
        let mut v = rules_view("{\n  |\n  |");
        insert(&mut v, "}");
        assert_view(&v, "{\n}|\n}|");
        run(&mut v, "undo", Value::Null);
        assert_view(&v, "{\n  |\n  |");
    }

    #[test]
    fn decrease_indent_only_past_indentation() {
        // Caret inside the leading whitespace: no dedent (would overlap).
        let mut v = rules_view("if (x) {\n  |  ");
        insert(&mut v, "}");
        assert_view(&v, "if (x) {\n  }|  ");
    }

    #[test]
    fn decrease_indent_with_selection_replacement() {
        let mut v = rules_view("if (x) {\n    [ |]");
        insert(&mut v, "}");
        // The selection is replaced by '}' first; the line then matches.
        assert_view(&v, "if (x) {\n}|");
    }

    #[test]
    fn multi_char_insert_skips_decrease_rule() {
        let mut v = rules_view("if (x) {\n    |");
        insert(&mut v, "}}");
        assert_view(&v, "if (x) {\n    }}|");
    }

    // ---- expand_selection to indentation ----------------------------------

    #[test]
    fn expand_indentation_block() {
        let mut v = view("a\n  |b\n    c\n  d\ne\n  f");
        run(&mut v, "expand_selection", json!({"to": "indentation"}));
        assert_view(&v, "a\n[  b\n    c\n  d|]\ne\n  f");
    }

    #[test]
    fn expand_indentation_deeper_line_selects_itself() {
        let mut v = view("a\n  b\n    |c\n  d\ne");
        run(&mut v, "expand_selection", json!({"to": "indentation"}));
        assert_view(&v, "a\n  b\n[    c|]\n  d\ne");
    }

    #[test]
    fn expand_indentation_includes_blank_lines() {
        let mut v = view("a\n  b\n\n  c\n  |d");
        run(&mut v, "expand_selection", json!({"to": "indentation"}));
        assert_view(&v, "a\n[  b\n\n  c\n  d|]");
    }

    #[test]
    fn expand_indentation_trims_trailing_blanks_and_is_idempotent() {
        let mut v = view("  a\n  b\n\n|");
        run(&mut v, "expand_selection", json!({"to": "indentation"}));
        assert_view(&v, "[  a\n  b|]\n\n");
        // Already the block: no change.
        run(&mut v, "expand_selection", json!({"to": "indentation"}));
        assert_view(&v, "[  a\n  b|]\n\n");
    }

    #[test]
    fn expand_indentation_multi_cursor() {
        let mut v = view("a\n  b|\nc\n    d|");
        run(&mut v, "expand_selection", json!({"to": "indentation"}));
        assert_view(&v, "a\n[  b|]\nc\n[    d|]");
    }

    #[test]
    fn expand_selection_scope_is_an_error() {
        let mut v = view("a|b");
        assert!(matches!(
            run(&mut v, "expand_selection", json!({"to": "scope"})),
            CommandResult::Error(_)
        ));
        assert_view(&v, "a|b");
    }
}

#[cfg(test)]
mod reindent_tests {
    use crate::testing::{assert_view, view};
    use serde_json::json;

    fn rules(s: &str) -> crate::View {
        let mut v = view(s);
        v.settings_mut().increase_indent_pattern = Some(r"\{\s*$".to_string());
        v.settings_mut().decrease_indent_pattern = Some(r"^\s*[}\])]".to_string());
        v
    }

    #[test]
    fn reindent_follows_the_rules() {
        let mut v = rules("[fn f() {\n      a();\nif x {\nb();\n    }\n   \n }|]");
        v.run_command("reindent", &json!({}));
        assert_eq!(
            v.buffer().text(),
            "fn f() {\n\ta();\n\tif x {\n\t\tb();\n\t}\n\n}"
        );
        v.run_command("undo", &json!({}));
        assert_eq!(
            v.buffer().text(),
            "fn f() {\n      a();\nif x {\nb();\n    }\n   \n }"
        );
        // An empty caret re-indents its line and keeps its place in the text.
        let mut v = rules("fn f() {\nab|c();\n}");
        v.settings_mut().translate_tabs_to_spaces = true;
        v.run_command("reindent", &json!({}));
        assert_view(&v, "fn f() {\n    ab|c();\n}");
        // Already right: nothing happens (no undo step).
        let mut v = rules("a\n|b");
        v.run_command("reindent", &json!({}));
        assert_view(&v, "a\n|b");
    }
}
