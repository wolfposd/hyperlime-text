//! The session's side of the menu model: it knows the registry, the
//! packages, the keymap and the active document, and hands
//! [`menu_model`](crate::menu_model) entries to the presentation layers.

use std::collections::HashMap;

use hl_commands::Menu;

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

    fn resolve_menu(&self, name: &str, dynamic: &HashMap<&str, Vec<Entry>>) -> Vec<Entry> {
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
        let items = menu.resolve(&self.reg, &env);
        menu_model::from_resolved(&items, &self.shortcuts(), dynamic)
    }

    /// The menu bar's menus (File, Edit, …) from the `Main.sublime-menu`
    /// files of all packages, with Tools > Build System filled in.
    pub fn main_menu_entries(&self) -> Vec<Entry> {
        let (systems, current) = self.build_system_list();
        let mut dynamic = HashMap::new();
        dynamic.insert(
            "build_system",
            menu_model::build_system_entries(&systems, current.as_deref()),
        );
        self.resolve_menu("Main", &dynamic)
    }

    /// The editor's context menu from the `Context.sublime-menu` files.
    pub fn context_menu_entries(&self) -> Vec<Entry> {
        self.resolve_menu("Context", &HashMap::new())
    }

    /// The context menu of tab `id`.
    pub fn tab_menu_entries(&self, id: DocId) -> Vec<Entry> {
        let Some(g) = self.window.group_of(id) else {
            return Vec::new();
        };
        let sheets = &self.window.groups[g].sheets;
        let index = sheets.iter().position(|&s| s == id).unwrap_or(0);
        let has_path = self.doc_ref(id).is_some_and(|d| d.path().is_some());
        menu_model::tab_menu(
            &self.shortcuts(),
            id,
            index,
            sheets.len(),
            has_path,
            self.window.groups.len(),
            g,
        )
    }

    /// The context menu of a status bar segment.
    pub fn status_menu_entries(&self, segment: &str) -> Vec<Entry> {
        let s = self.doc.view().settings();
        let mut syntaxes: Vec<(String, String)> = self
            .syntaxes
            .ids()
            .map(|id| (self.syntaxes.name(id).to_string(), self.syntaxes.scope(id)))
            .collect();
        syntaxes.sort_by_key(|(n, _)| n.to_lowercase());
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
