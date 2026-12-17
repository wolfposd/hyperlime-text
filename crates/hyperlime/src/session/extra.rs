//! More of Sublime's window and navigation commands: `chain`, `close_all`,
//! `new_pane`, `close_pane`, `move_to_neighboring_group`,
//! `next_modification` / `prev_modification`, `revert_hunk` and the
//! completion commands `insert_best_completion` /
//! `replace_completion_with_auto_complete`.
//!
//! Queued as `Request::Ext` like the commands in `ext.rs`.

use hl_text::Region;
use serde_json::{Value, json};

use super::Session;
use hl_selection::Selection;

/// How deep `chain` may nest (a chain that runs `chain`).
const MAX_CHAIN_DEPTH: usize = 8;

impl Session {
    /// Carries out the commands of this file; false for any other name.
    pub(super) fn extra_command(&mut self, name: &str, args: &Value) -> bool {
        match name {
            "chain" => self.chain(args),
            "close_all" => self.close_all(),
            "clone_file" => self.clone_file(),
            "new_pane" => self.new_pane(args),
            "close_pane" => self.close_pane(),
            "move_to_neighboring_group" => self.move_to_neighboring_group(args),
            "next_modification" => self.goto_modification(true),
            "prev_modification" => self.goto_modification(false),
            "revert_hunk" | "revert_modification" => self.run_ext("git_revert_hunk", &json!({})),
            "insert_best_completion" => self.insert_best_completion(args),
            "replace_completion_with_auto_complete" => {
                self.run_ext("auto_complete", &json!({}));
            }
            _ => return false,
        }
        true
    }

    fn run_ext(&mut self, name: &str, args: &Value) {
        self.run_command(name, args);
    }

    /// `chain`: runs `{"commands": [["name", {args}], "other", ...]}` in
    /// order. Commands that only the window shell can run (panels, sidebar,
    /// ...) are queued and run after the chain ends, still in their order.
    fn chain(&mut self, args: &Value) {
        if self.chain_depth >= MAX_CHAIN_DEPTH {
            self.messages.push("chain: nested too deeply".into());
            return;
        }
        let Some(list) = args.get("commands").and_then(Value::as_array) else {
            self.messages.push("chain needs \"commands\"".into());
            return;
        };
        self.chain_depth += 1;
        for item in list {
            let (name, a) = match item {
                Value::String(n) => (n.as_str(), Value::Null),
                Value::Array(v) => match v.first().and_then(Value::as_str) {
                    Some(n) => (n, v.get(1).cloned().unwrap_or(Value::Null)),
                    None => continue,
                },
                _ => continue,
            };
            self.run_command(name, &a);
        }
        self.chain_depth -= 1;
    }

    /// `close_all`: closes every tab of the window (each unsaved one asks
    /// first; Cancel stops).
    fn close_all(&mut self) {
        for id in self.window.all_docs() {
            if !self.close_tab(id) {
                break;
            }
        }
    }

    /// `new_pane`: splits the active group in two columns; the new group
    /// takes the active tab unless `{"move": false}`, and gets the focus.
    fn new_pane(&mut self, args: &Value) {
        let Some(layout) = self.window.layout.split_cell(self.window.active_group) else {
            return;
        };
        let carry = args.get("move").and_then(Value::as_bool).unwrap_or(true);
        let tab = self.active_id;
        let from = self.window.active_group;
        let group = self.window.add_group(layout);
        if carry && self.window.groups[from].sheets.len() > 1 {
            self.move_tab_to_group(tab, group, None);
        }
        self.close_popup();
    }

    /// `close_pane`: removes the active group; its tabs go to the group that
    /// takes over its area.
    fn close_pane(&mut self) {
        let g = self.window.active_group;
        let Some((layout, into)) = self.window.layout.without_cell(g) else {
            self.messages
                .push("close_pane: no other pane to take over".into());
            return;
        };
        // `into` is numbered without `g`.
        let target = if into >= g { into + 1 } else { into };
        let tabs = self.window.groups[g].sheets.clone();
        for id in tabs {
            self.window.move_sheet_to_group(id, target, None);
        }
        self.window.remove_group(g, layout, into);
        if let Some(a) = self.window.groups[self.window.active_group].active {
            self.activate(a);
        }
        self.close_popup();
    }

    /// `move_to_neighboring_group` (`forward`, default true): moves the
    /// active tab to the next or previous group, wrapping.
    fn move_to_neighboring_group(&mut self, args: &Value) {
        let n = self.window.groups.len();
        if n < 2 {
            return;
        }
        let cur = self.window.active_group;
        let forward = args.get("forward").and_then(Value::as_bool).unwrap_or(true);
        let to = if forward {
            (cur + 1) % n
        } else {
            (cur + n - 1) % n
        };
        self.move_to_group(to);
    }

    /// `next_modification` / `prev_modification`: the caret goes to the
    /// start of the next (previous) run of changed lines in the gutter's
    /// diff, wrapping around.
    fn goto_modification(&mut self, forward: bool) {
        let marks = self.doc.diff_marks();
        let mut lines: Vec<usize> = marks.iter().map(|&(l, _)| l).collect();
        lines.dedup();
        // The first line of each run of consecutive lines.
        let starts: Vec<usize> = lines
            .iter()
            .enumerate()
            .filter(|&(i, &l)| i == 0 || lines[i - 1] + 1 != l)
            .map(|(_, &l)| l)
            .collect();
        if starts.is_empty() {
            self.messages.push("No modifications".into());
            return;
        }
        let buf = self.doc.view().buffer();
        let here = self
            .doc
            .view()
            .selection()
            .last()
            .map_or(0, |r| buf.line_of(r.b));
        let to = if forward {
            starts
                .iter()
                .copied()
                .find(|&l| l > here)
                .unwrap_or(starts[0])
        } else {
            starts
                .iter()
                .rev()
                .copied()
                .find(|&l| l < here)
                .unwrap_or(starts[starts.len() - 1])
        };
        let buf = self.doc.view().buffer();
        let pt = buf
            .line_region(to.min(buf.line_count().saturating_sub(1)))
            .a;
        self.doc
            .view_mut()
            .set_selection(Selection::from_regions([Region::point(pt)]));
    }

    /// `insert_best_completion`: with one match for the word before the
    /// caret inserts it, with several inserts what they have in common
    /// (when that is more than is typed), else inserts `default` (for
    /// example a tab).
    fn insert_best_completion(&mut self, args: &Value) {
        let default = args.get("default").and_then(Value::as_str).unwrap_or("");
        let prefix = self.doc.view().completion_prefix();
        let popup = if prefix.is_empty() {
            None
        } else {
            self.compute_popup(1)
        };
        let triggers: Vec<String> = popup
            .as_ref()
            .map(|p| p.items.iter().map(|c| c.item.trigger.clone()).collect())
            .unwrap_or_default();
        let common = common_prefix(triggers.iter().filter(|t| t.starts_with(&prefix)));
        match popup {
            Some(p) if p.items.len() == 1 => {
                self.popup = Some(p);
                self.commit_popup();
            }
            Some(_) if common.chars().count() > prefix.chars().count() => {
                self.doc.run_command(
                    "commit_completion",
                    &json!({"prefix": prefix, "text": common}),
                );
            }
            _ if !default.is_empty() => {
                self.doc
                    .run_command("insert", &json!({"characters": default}));
            }
            _ => {}
        }
    }
}

/// The longest prefix all `items` share (empty for none).
fn common_prefix<'a>(items: impl Iterator<Item = &'a String>) -> String {
    let mut it = items;
    let Some(first) = it.next() else {
        return String::new();
    };
    let mut len = first.chars().count();
    for s in it {
        len = len.min(
            first
                .chars()
                .zip(s.chars())
                .take_while(|(a, b)| a == b)
                .count(),
        );
    }
    first.chars().take(len).collect()
}

#[cfg(test)]
mod tests {
    use super::common_prefix;

    #[test]
    fn the_common_prefix_of_some_words() {
        let words = |w: &[&str]| w.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            common_prefix(words(&["foobar", "foobaz", "foo"]).iter()),
            "foo"
        );
        assert_eq!(common_prefix(words(&["alpha"]).iter()), "alpha");
        assert_eq!(common_prefix(words(&["abc", "xyz"]).iter()), "");
        assert_eq!(common_prefix(words(&[]).iter()), "");
    }
}
