//! Hyperlime's embedded packages.
//!
//! * `Default`: `Preferences.sublime-settings`, the default keymaps (the
//!   files of `hl-keymap`), the command palette and menus (the files of
//!   `hl-commands`), the default colour scheme (from `hl-syntax`) and the
//!   macros the keymap refers to.
//! * `Hyperlime`: key binding and palette entries for commands that are
//!   Hyperlime's own (`edit_settings`).
//!
//! * `Hyperlime Snippets`: the bundled snippets of `hl-snippets`.
//! * `Hyperlime Agents`: the LLM chat's commands and settings (its Python
//!   lives in `plugin_host/Hyperlime Agents`).
//!
//! All are registered with the lowest precedence (see
//! [`PackageSet::add_embedded`]): a loose or zipped file with the same path
//! overrides them.

use hl_resources::PackageSet;

/// Embeds the packages into `set`.
pub fn register(set: &mut PackageSet) {
    set.add_embedded(
        "Default",
        &[
            (
                "Preferences.sublime-settings",
                include_bytes!("../assets/Default/Preferences.sublime-settings"),
            ),
            (
                "Default (OSX).sublime-keymap",
                include_bytes!("../../hl-keymap/assets/Default (OSX).sublime-keymap"),
            ),
            (
                "Default (Linux).sublime-keymap",
                include_bytes!("../../hl-keymap/assets/Default (Linux).sublime-keymap"),
            ),
            (
                "Default (Windows).sublime-keymap",
                include_bytes!("../../hl-keymap/assets/Default (Windows).sublime-keymap"),
            ),
            (
                "Default.sublime-commands",
                include_bytes!("../../hl-commands/assets/Default.sublime-commands"),
            ),
            (
                "Main.sublime-menu",
                include_bytes!("../../hl-commands/assets/Main.sublime-menu"),
            ),
            (
                "Context.sublime-menu",
                include_bytes!("../../hl-commands/assets/Context.sublime-menu"),
            ),
            (
                "Hyperlime Dark.sublime-color-scheme",
                include_bytes!("../../hl-syntax/assets/Hyperlime Dark.sublime-color-scheme"),
            ),
            (
                "Hyperlime Light.sublime-color-scheme",
                include_bytes!("../../hl-syntax/assets/Hyperlime Light.sublime-color-scheme"),
            ),
            (
                "Delete Left Right.sublime-macro",
                include_bytes!("../assets/Default/Delete Left Right.sublime-macro"),
            ),
            (
                "Add Line.sublime-macro",
                include_bytes!("../assets/Default/Add Line.sublime-macro"),
            ),
            (
                "Add Line in Braces.sublime-macro",
                include_bytes!("../assets/Default/Add Line in Braces.sublime-macro"),
            ),
            (
                "Add Line Before.sublime-macro",
                include_bytes!("../assets/Default/Add Line Before.sublime-macro"),
            ),
            (
                "Delete Line.sublime-macro",
                include_bytes!("../assets/Default/Delete Line.sublime-macro"),
            ),
            (
                "Delete to BOL.sublime-macro",
                include_bytes!("../assets/Default/Delete to BOL.sublime-macro"),
            ),
            (
                "Delete to EOL.sublime-macro",
                include_bytes!("../assets/Default/Delete to EOL.sublime-macro"),
            ),
            (
                "Delete to Hard BOL.sublime-macro",
                include_bytes!("../assets/Default/Delete to Hard BOL.sublime-macro"),
            ),
            (
                "Delete to Hard EOL.sublime-macro",
                include_bytes!("../assets/Default/Delete to Hard EOL.sublime-macro"),
            ),
        ],
    );
    set.add_embedded(
        "Hyperlime",
        &[
            (
                "Default.sublime-keymap",
                include_bytes!("../assets/Hyperlime/Default.sublime-keymap"),
            ),
            (
                "Default (late).sublime-keymap",
                include_bytes!("../assets/Hyperlime/Default (late).sublime-keymap"),
            ),
            (
                "Default (Linux).sublime-keymap",
                include_bytes!("../assets/Hyperlime/Default (Linux).sublime-keymap"),
            ),
            (
                "Default (Windows).sublime-keymap",
                include_bytes!("../assets/Hyperlime/Default (Windows).sublime-keymap"),
            ),
            (
                "Rust.sublime-build",
                include_bytes!("../../hl-build/assets/Rust.sublime-build"),
            ),
            (
                "Python.sublime-build",
                include_bytes!("../../hl-build/assets/Python.sublime-build"),
            ),
            (
                "Make.sublime-build",
                include_bytes!("../../hl-build/assets/Make.sublime-build"),
            ),
            (
                "Maven.sublime-build",
                include_bytes!("../../hl-build/assets/Maven.sublime-build"),
            ),
            (
                "Hyperlime.sublime-commands",
                include_bytes!("../assets/Hyperlime/Hyperlime.sublime-commands"),
            ),
            (
                "Context.sublime-menu",
                include_bytes!("../assets/Hyperlime/Context.sublime-menu"),
            ),
        ],
    );
    set.add_embedded("Hyperlime Snippets", hl_snippets::builtin_files());
    // The LLM chat's resources; its Python files ship with the plugin host
    // (see build.rs).
    set.add_embedded(
        "Hyperlime Agents",
        &[
            (
                "Default.sublime-commands",
                include_bytes!("../plugin_host/Hyperlime Agents/Default.sublime-commands"),
            ),
            (
                "Hyperlime Agents.sublime-settings",
                include_bytes!("../plugin_host/Hyperlime Agents/Hyperlime Agents.sublime-settings"),
            ),
        ],
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use hl_resources::{PackageRoots, Platform, merged_settings};

    fn set() -> PackageSet {
        let mut s = PackageSet::scan(&PackageRoots::default()).unwrap();
        register(&mut s);
        s
    }

    #[test]
    fn resources_resolve() {
        let s = set();
        for r in [
            "Packages/Default/Preferences.sublime-settings",
            "Packages/Default/Default (OSX).sublime-keymap",
            "Packages/Default/Default (Linux).sublime-keymap",
            "Packages/Default/Default (Windows).sublime-keymap",
            "Packages/Default/Default.sublime-commands",
            "Packages/Default/Main.sublime-menu",
            "Packages/Default/Context.sublime-menu",
            "Packages/Default/Hyperlime Dark.sublime-color-scheme",
            "Packages/Default/Hyperlime Light.sublime-color-scheme",
            "Packages/Default/Delete Left Right.sublime-macro",
            "Packages/Default/Add Line.sublime-macro",
            "Packages/Default/Add Line in Braces.sublime-macro",
            "Packages/Default/Add Line Before.sublime-macro",
            "Packages/Default/Delete Line.sublime-macro",
            "Packages/Default/Delete to BOL.sublime-macro",
            "Packages/Default/Delete to EOL.sublime-macro",
            "Packages/Default/Delete to Hard BOL.sublime-macro",
            "Packages/Default/Delete to Hard EOL.sublime-macro",
            "Packages/Hyperlime/Default.sublime-keymap",
            "Packages/Hyperlime Agents/Default.sublime-commands",
            "Packages/Hyperlime Agents/Hyperlime Agents.sublime-settings",
        ] {
            assert!(!s.load_resource(r).unwrap().is_empty(), "{r}");
        }
        assert_eq!(
            s.package_names().collect::<Vec<_>>(),
            [
                "Default",
                "Hyperlime",
                "Hyperlime Agents",
                "Hyperlime Snippets"
            ]
        );
    }

    #[test]
    fn preferences_parse_and_cover_documented_keys() {
        let m = merged_settings(&set(), "Preferences", Platform::Osx);
        assert!(
            m.errors.is_empty(),
            "{:?}",
            m.errors.first().map(|e| &e.error)
        );
        for k in [
            "font_size",
            "color_scheme",
            "theme",
            "highlight_line",
            "tab_size",
            "translate_tabs_to_spaces",
            "auto_indent",
            "word_wrap",
            "wrap_width",
            "scroll_past_end",
            "word_separators",
            "auto_match_enabled",
        ] {
            assert!(m.settings.contains_key(k), "missing {k}");
        }
        assert_eq!(
            m.settings["word_separators"],
            hl_view::ViewSettings::default().word_separators
        );
    }

    #[test]
    fn macro_parses() {
        let text = set()
            .load_resource("Packages/Default/Delete Left Right.sublime-macro")
            .unwrap();
        let m = hl_commands::Macro::parse(&text).unwrap();
        let names: Vec<_> = m.steps.iter().map(|s| s.command.as_str()).collect();
        assert_eq!(names, ["left_delete", "right_delete"]);
    }
}
