//! Edits made by plugins (Sublime's `Edit` object): any number of
//! insert/erase/replace calls between [`View::begin_edit`] and
//! [`View::end_edit`] form one undo step. The selection is mapped through
//! every edit (carets at an insertion point end up after the inserted text),
//! as plugins expect.

use hl_buffer::normalize_newlines;
use hl_text::{Bias, Region};
use hl_undo::Edit;

use crate::View;

impl View {
    /// Opens an undo group named `command` (a plugin text command). A group
    /// that is already open is kept, so nested commands join the outer one.
    pub fn begin_edit(&mut self, command: &str) {
        if self.history.in_transaction() {
            return;
        }
        let before = self.regions();
        let now = self.clock.now();
        self.history.begin(command, before, now);
    }

    /// True while an edit group is open.
    pub fn in_edit(&self) -> bool {
        self.history.in_transaction()
    }

    /// Replaces `region` (clamped to the buffer) with `text` and maps the
    /// selection through the change. Outside a group the edit is its own
    /// undo step. Returns the number of characters inserted.
    pub fn edit_replace(&mut self, region: Region, text: &str) -> usize {
        let own_group = !self.history.in_transaction();
        if own_group {
            self.begin_edit("plugin_edit");
        }
        let len = self.buffer.len();
        let b = region.begin().min(len);
        let e = region.end().min(len);
        let r = Region::new(b, e);
        let text = normalize_newlines(text);
        let removed = self.buffer.substr(r);
        let change = self.buffer.replace(r, &text);
        self.history.record(Edit::new(b, removed, text.to_string()));
        let sel = Self::map_regions(&self.regions(), &[change], Bias::After);
        // An edit after `sel().clear()` does not bring a caret back.
        let none = self.no_selection;
        self.set_regions(sel);
        self.no_selection = none;
        self.snippet_after_edit(&[change]);
        if own_group {
            self.end_edit();
        }
        text.chars().count()
    }

    /// Closes the edit group (an empty group leaves no undo step).
    pub fn end_edit(&mut self) {
        let after = self.regions();
        self.history.commit(after);
        self.sync_folds();
    }
}

#[cfg(test)]
mod tests {
    use hl_text::Region;

    use std::time::Duration;

    use crate::View;
    use crate::testing::view_with_clock;

    fn view(text: &str) -> View {
        view_with_clock(text).0
    }

    fn sel(v: &View) -> Vec<(usize, usize)> {
        v.selection()
            .regions()
            .iter()
            .map(|s| (s.region.a, s.region.b))
            .collect()
    }

    #[test]
    fn a_group_is_one_undo_step() {
        let mut v = view("abc");
        v.begin_edit("my_command");
        assert!(v.in_edit());
        v.edit_replace(Region::point(0), "X");
        v.edit_replace(Region::new(2, 3), "");
        v.edit_replace(Region::point(3), "!\r\n");
        v.end_edit();
        assert!(!v.in_edit());
        assert_eq!(v.buffer().text(), "Xac!\n");
        assert!(v.is_dirty());
        v.run_command("undo", &serde_json::Value::Null);
        assert_eq!(v.buffer().text(), "abc");
    }

    #[test]
    fn carets_move_past_inserted_text() {
        let mut v = view("hello");
        v.set_selection(hl_selection::Selection::from_regions([
            Region::point(0),
            Region::new(1, 3),
            Region::point(5),
        ]));
        v.begin_edit("cmd");
        assert_eq!(v.edit_replace(Region::point(0), ">>"), 2);
        v.end_edit();
        assert_eq!(sel(&v), [(2, 2), (3, 5), (7, 7)]);
    }

    #[test]
    fn edits_outside_a_group_are_separate_steps_and_clamped() {
        let (mut v, clock) = view_with_clock("ab");
        v.edit_replace(Region::point(99), "c");
        clock.advance(Duration::from_secs(10));
        v.edit_replace(Region::new(0, 1), "");
        assert_eq!(v.buffer().text(), "bc");
        v.run_command("undo", &serde_json::Value::Null);
        assert_eq!(v.buffer().text(), "abc");
    }

    #[test]
    fn an_empty_group_leaves_no_undo_step() {
        let mut v = view("ab");
        v.begin_edit("noop");
        v.end_edit();
        assert!(!v.history().can_undo());
        assert!(!v.is_dirty());
    }
}
