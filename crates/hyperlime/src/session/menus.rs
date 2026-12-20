//! The session's side of the menu model: it knows the registry, the
//! packages, the keymap and the active document, and hands
//! [`menu_model`](crate::menu_model) entries to the presentation layers.

use std::collections::HashMap;

use hl_commands::Menu;
use serde_json::Value;

use super::Session;
use crate::file_format::encoding_label;
use crate::menu_model::{self, Entry, Shortcuts, StatusMenuState};
use crate::window::DocId;

#[cfg(test)]
#[path = "menus_tests.rs"]
mod tests;

impl Session {
    fn shortcuts(&self) -> Shortcuts<'_> {
        Shortcuts::new(&self.keymap, self.platform)
    }

    fn resolve_menu(&mut self, name: &str, dynamic: &HashMap<&str, Vec<Entry>>) -> Vec<Entry> {
        self.sync_git_flags();
        self.sync_install_flags();
        let mut menu = Menu::default();
        menu.add_packages(&self.packages, name, self.platform);
        for e in &menu.errors {
            crate::app_event::log(&format!("menu problem: {e}"));
        }
        let env = hl_commands::Env {
            app: &(),
            window: &self.win,
            view: Some(&self.doc),
        };
        let mut items = menu.resolve(&self.reg, &env);
        // Entries naming plugin commands: ask the host (command.query),
        // cached for this resolve.
        let mut cache = HashMap::new();
        self.apply_plugin_states(&mut items, &mut cache);
        menu_model::from_resolved(&items, &self.shortcuts(), dynamic)
    }

    /// Re-resolves the items whose command the registry doesn't know
    /// (plugin commands) against the host, then recomputes submenu
    /// visibility.
    fn apply_plugin_states(
        &mut self,
        items: &mut [hl_commands::menu::ResolvedItem],
        cache: &mut HashMap<(String, Value), Option<hl_commands::CommandState>>,
    ) {
        for it in items.iter_mut() {
            self.apply_plugin_states(&mut it.children, cache);
            if let Some(cmd) = &it.command
                && !self.reg.contains(cmd)
                && let Some(st) = self.plugin_command_state(cache, cmd, &it.args)
            {
                it.enabled = st.enabled;
                it.visible = st.visible;
                it.checked = it.checkbox && st.checked;
                if let Some(d) = st.description.filter(|d| !d.is_empty()) {
                    it.caption = hl_commands::menu::parse_caption(&d).0;
                }
            } else if it.command.is_none() && !it.children.is_empty() {
                it.visible = it.children.iter().any(|c| c.visible && !c.separator);
            }
        }
    }

    /// The menu bar's menus (File, Edit, …) from the `Main.sublime-menu`
    /// files of all packages, with Tools > Build System filled in.
    pub fn main_menu_entries(&mut self) -> Vec<Entry> {
        let (systems, current) = self.build_system_list();
        let mut dynamic = HashMap::new();
        dynamic.insert(
            "build_system",
            menu_model::build_system_entries(&systems, current.as_deref()),
        );
        self.resolve_menu("Main", &dynamic)
    }

    /// The editor's context menu from the `Context.sublime-menu` files.
    pub fn context_menu_entries(&mut self) -> Vec<Entry> {
        self.resolve_menu("Context", &HashMap::new())
    }

    /// The editor's context menu for a right click at buffer position
    /// `point`: on a word marked misspelled, the spelling entries
    /// ([`Session::spelling_menu_entries`]) come first.
    pub fn context_menu_entries_at(&mut self, point: Option<usize>) -> Vec<Entry> {
        let mut entries = point.map_or_else(Vec::new, |p| self.spelling_menu_entries(p));
        entries.extend(self.context_menu_entries());
        entries
    }

    /// The context menu of tab `id`.
    pub fn tab_menu_entries(&self, id: DocId) -> Vec<Entry> {
        let Some(g) = self.window.group_of(id) else {
            return Vec::new();
        };
        let sheets = &self.window.groups[g].sheets;
        let index = sheets.iter().position(|&s| s == id).unwrap_or(0);
        let path = self.doc_ref(id).and_then(|d| d.path());
        let mut entries = menu_model::tab_menu(
            &self.shortcuts(),
            id,
            index,
            sheets.len(),
            path.is_some(),
            self.window.groups.len(),
            g,
        );
        if path.and_then(crate::git::find_repo).is_some() {
            entries.extend(menu_model::git_tab_entries(id));
        }
        entries
    }

    /// The syntaxes a user can pick (Set Syntax), as `(name, argument)`
    /// pairs sorted by name; hidden syntaxes are left out. The argument is
    /// what `set_file_type` takes: the syntax's packages path when it
    /// resolves back to the same syntax, else its name.
    pub(crate) fn syntax_choices(&self) -> Vec<(String, String)> {
        let syn = &self.syntaxes;
        let mut out: Vec<(String, String)> = syn
            .ids()
            .filter(|&id| !syn.hidden(id))
            .map(|id| {
                let name = syn.name(id).to_string();
                let path = syn.path(id);
                let arg = if !path.is_empty() && self.resolve_syntax(&path) == Some(id) {
                    path
                } else {
                    name.clone()
                };
                (name, arg)
            })
            .collect();
        out.sort_by(|a, b| {
            a.0.to_lowercase()
                .cmp(&b.0.to_lowercase())
                .then(a.0.cmp(&b.0))
        });
        out
    }

    /// The context menu of a status bar segment.
    pub fn status_menu_entries(&self, segment: &str) -> Vec<Entry> {
        let s = self.doc.view().settings();
        let syntaxes = self.syntax_choices();
        let state = StatusMenuState {
            translate_tabs: s.translate_tabs_to_spaces,
            tab_size: s.tab_size.max(1),
            line_ending: self.doc.format().line_ending,
            encoding: encoding_label(self.doc.format()),
            syntax: self.doc.syntax_name().to_string(),
            syntaxes,
            can_reopen: self.doc.path().is_some(),
        };
        menu_model::status_menu(segment, &state)
    }
}
