//! Find and replace on the active document, as driven by the Find panel
//! (`find_next`, `replace_all`, …). Nothing here touches the UI: every
//! function reads the document, runs `hl-search` and updates the selection;
//! replacements go through [`hl_view::View::apply_replacements`] so each
//! command is ONE undo transaction.

use hl_search::FindOptions;
use hl_search::find::{
    find_all, find_next as search_next, find_next_within, replace_all, replace_one,
};
use hl_selection::Selection;
use hl_text::Region;
use serde_json::Value;

use crate::document::Document;

/// The pattern, replacement and options of the last find command (what
/// `find_next` without arguments, Cmd+G, reuses).
#[derive(Clone, Debug, Default)]
pub struct FindState {
    /// The pattern.
    pub pattern: String,
    /// The replacement text.
    pub replacement: String,
    /// The options.
    pub opts: FindOptions,
}

impl FindState {
    /// This state with the fields present in `args` (`pattern`,
    /// `replacement` and the boolean options) replaced.
    pub fn merged(&self, args: &Value) -> FindState {
        let mut st = self.clone();
        if let Some(p) = args.get("pattern").and_then(Value::as_str) {
            st.pattern = p.to_string();
        }
        if let Some(r) = args.get("replacement").and_then(Value::as_str) {
            st.replacement = r.to_string();
        }
        let flag = |k: &str, dst: &mut bool| {
            if let Some(b) = args.get(k).and_then(Value::as_bool) {
                *dst = b;
            }
        };
        flag("regex", &mut st.opts.regex);
        flag("case_sensitive", &mut st.opts.case_sensitive);
        flag("whole_word", &mut st.opts.whole_word);
        flag("wrap", &mut st.opts.wrap);
        flag("in_selection", &mut st.opts.in_selection);
        flag("highlight_matches", &mut st.opts.highlight_matches);
        flag("preserve_case", &mut st.opts.preserve_case);
        st
    }
}

fn select(doc: &mut Document, r: Region) {
    doc.view_mut().set_selection(Selection::from_regions([r]));
}

/// Select the next (or previous) match starting from the last selection.
/// `within` restricts matches to those regions (Find in Selection).
pub fn find_next(
    doc: &mut Document,
    st: &FindState,
    reverse: bool,
    within: Option<&[Region]>,
) -> Option<Region> {
    if st.pattern.is_empty() {
        return None;
    }
    let found = {
        let view = doc.view();
        let buf = view.buffer();
        let last = view.selection().last()?;
        let from = if reverse { last.begin() } else { last.end() };
        let run = |from| match within {
            Some(w) => find_next_within(buf, &st.pattern, from, &st.opts, reverse, w),
            None => search_next(buf, &st.pattern, from, &st.opts, reverse),
        };
        let mut m = run(from);
        // An empty match right at the caret would make the search stand still.
        if let Some(r) = m
            && r.is_empty()
            && r.a == from
            && from < buf.len()
            && !reverse
        {
            m = run(from + 1);
        }
        m
    }?;
    select(doc, found);
    Some(found)
}

/// Select every match; returns how many.
pub fn find_all_matches(doc: &mut Document, st: &FindState, within: Option<&[Region]>) -> usize {
    if st.pattern.is_empty() {
        return 0;
    }
    let all = find_all(doc.view().buffer(), &st.pattern, &st.opts, within);
    let n = all.len();
    if n > 0 {
        doc.view_mut().set_selection(Selection::from_regions(all));
    }
    n
}

/// Replace the current match and select the next one. If the selection is
/// not a match yet, only select the next match. Returns `Some(true)` if text
/// was replaced, `Some(false)` if a match was only selected, `None` if there
/// is no match.
pub fn replace_next(doc: &mut Document, st: &FindState) -> Option<bool> {
    if st.pattern.is_empty() {
        return None;
    }
    let (edit, sel) = {
        let view = doc.view();
        let last = view.selection().last()?;
        let edit = replace_one(
            view.buffer(),
            &st.pattern,
            &st.replacement,
            &st.opts,
            last.begin(),
        )?;
        (edit, last)
    };
    if edit.region == Region::new(sel.begin(), sel.end()) {
        doc.view_mut()
            .apply_replacements("replace_next", vec![(edit.region, edit.text)], false);
        doc.sync_highlighter();
        find_next(doc, st, false, None);
        Some(true)
    } else {
        select(doc, edit.region);
        Some(false)
    }
}

/// Replace every match (optionally only inside `within`) in one undo step;
/// the replaced texts end up selected. Returns the count.
pub fn replace_all_matches(doc: &mut Document, st: &FindState, within: Option<&[Region]>) -> usize {
    if st.pattern.is_empty() {
        return 0;
    }
    let edits = replace_all(
        doc.view().buffer(),
        &st.pattern,
        &st.replacement,
        &st.opts,
        within,
    );
    let n = edits.len();
    if n > 0 {
        let specs = edits.into_iter().map(|e| (e.region, e.text)).collect();
        doc.view_mut()
            .apply_replacements("replace_all", specs, true);
        doc.sync_highlighter();
    }
    n
}

/// Incremental find: the first match at or after `origin`.
pub fn find_from(doc: &mut Document, st: &FindState, origin: usize) -> Option<Region> {
    if st.pattern.is_empty() {
        return None;
    }
    let m = search_next(doc.view().buffer(), &st.pattern, origin, &st.opts, false)?;
    select(doc, m);
    Some(m)
}

/// The text a find panel is prefilled with: the selection when it is a
/// single non-empty line, else the word under the last caret.
pub fn slurp(doc: &Document) -> String {
    let view = doc.view();
    let buf = view.buffer();
    let Some(last) = view.selection().last() else {
        return String::new();
    };
    if !last.is_empty() {
        let t = buf.substr(Region::new(last.begin(), last.end()));
        return if t.contains('\n') { String::new() } else { t };
    }
    let seps = &view.settings().word_separators;
    let is_word = |c: char| !c.is_whitespace() && !seps.contains(c);
    let line = buf.line_region(buf.line_of(last.b));
    let (mut a, mut b) = (last.b, last.b);
    while a > line.a && buf.char_at(a - 1).is_some_and(is_word) {
        a -= 1;
    }
    while b < line.b && buf.char_at(b).is_some_and(is_word) {
        b += 1;
    }
    buf.substr(Region::new(a, b))
}

#[cfg(test)]
mod tests {
    use super::*;
    use hl_buffer::Buffer;
    use hl_syntax::{ColorScheme, Syntaxes};
    use serde_json::json;
    use std::sync::Arc;

    fn doc(text: &str) -> Document {
        let mut d = Document::untitled(
            Arc::new(Syntaxes::with_defaults()),
            ColorScheme::default_dark(),
        );
        d.run_command("insert", &json!({"characters": text}));
        d.run_command("move_to", &json!({"to": "bof"}));
        d
    }

    fn st(p: &str, r: &str) -> FindState {
        FindState {
            pattern: p.into(),
            replacement: r.into(),
            opts: FindOptions::default(),
        }
    }

    fn sel(d: &Document) -> Vec<(usize, usize)> {
        d.view()
            .selection()
            .iter()
            .map(|r| (r.begin(), r.end()))
            .collect()
    }

    #[test]
    fn next_prev_and_wrap() {
        let mut d = doc("one two one two");
        let s = st("two", "");
        find_next(&mut d, &s, false, None);
        assert_eq!(sel(&d), [(4, 7)]);
        find_next(&mut d, &s, false, None);
        assert_eq!(sel(&d), [(12, 15)]);
        find_next(&mut d, &s, false, None); // wraps
        assert_eq!(sel(&d), [(4, 7)]);
        find_next(&mut d, &s, true, None); // previous wraps to the last
        assert_eq!(sel(&d), [(12, 15)]);
        let mut nowrap = s.clone();
        nowrap.opts.wrap = false;
        assert!(find_next(&mut d, &nowrap, false, None).is_none());
        assert_eq!(sel(&d), [(12, 15)]);
        assert!(find_next(&mut d, &st("zzz", ""), false, None).is_none());
    }

    #[test]
    fn find_all_selects_every_match() {
        let mut d = doc("a1 b2 a3");
        assert_eq!(find_all_matches(&mut d, &st("a", ""), None), 2);
        assert_eq!(sel(&d), [(0, 1), (6, 7)]);
    }

    #[test]
    fn replace_next_steps_through_matches() {
        let mut d = doc("foo foo foo");
        let s = st("foo", "X");
        // First call only selects the first match.
        assert_eq!(replace_next(&mut d, &s), Some(false));
        assert_eq!(sel(&d), [(0, 3)]);
        assert_eq!(replace_next(&mut d, &s), Some(true));
        assert_eq!(d.view().buffer().text(), "X foo foo");
        assert_eq!(sel(&d), [(2, 5)]);
        replace_next(&mut d, &s);
        replace_next(&mut d, &s);
        assert_eq!(d.view().buffer().text(), "X X X");
    }

    #[test]
    fn replace_all_is_one_undo_step() {
        let mut d = doc("cat cat cat");
        assert_eq!(replace_all_matches(&mut d, &st("cat", "dog"), None), 3);
        assert_eq!(d.view().buffer().text(), "dog dog dog");
        assert_eq!(sel(&d).len(), 3);
        d.run_command("undo", &Value::Null);
        assert_eq!(d.view().buffer().text(), "cat cat cat");
        d.run_command("redo", &Value::Null);
        assert_eq!(d.view().buffer().text(), "dog dog dog");
    }

    #[test]
    fn regex_replace_with_groups_and_in_selection() {
        let mut d = doc("a-1 b-2 c-3");
        let mut s = st(r"(\w)-(\d)", r"$2$1");
        s.opts.regex = true;
        assert_eq!(replace_all_matches(&mut d, &s, None), 3);
        assert_eq!(d.view().buffer().text(), "1a 2b 3c");
        let mut d = doc("x x x x");
        let within = [Region::new(2, 5)];
        assert_eq!(replace_all_matches(&mut d, &st("x", "y"), Some(&within)), 2);
        assert_eq!(d.view().buffer().text(), "x y y x");
    }

    #[test]
    fn slurp_selection_or_word() {
        let mut d = doc("hello world\nsecond");
        d.run_command("move_to", &json!({"to": "bof"}));
        assert_eq!(slurp(&d), "hello");
        d.run_command("select_all", &Value::Null);
        assert_eq!(slurp(&d), ""); // multi-line selection
        d.run_command("move_to", &json!({"to": "bof"}));
        d.run_command(
            "move",
            &json!({"by":"characters","forward":true,"extend":true}),
        );
        assert_eq!(slurp(&d), "h");
        let _ = Buffer::new();
    }

    #[test]
    fn merged_args_override_only_given_fields() {
        let base = st("a", "b");
        let m = base.merged(&json!({"pattern": "z", "regex": true}));
        assert_eq!((m.pattern.as_str(), m.replacement.as_str()), ("z", "b"));
        assert!(m.opts.regex && m.opts.wrap);
    }
}
