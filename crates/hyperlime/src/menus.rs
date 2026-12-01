//! The native menu bar.
//!
//! macOS only: the bar is built with the `muda` crate from the menu model
//! ([`crate::menu_model::Entry`]) and installed with the safe
//! `Menu::init_for_nsapp`. On Windows and Linux there is no native bar
//! (muda's Windows and GTK entry points are `unsafe` or need a GTK main
//! loop, and this crate forbids `unsafe`), so [`MenuBar`] does nothing there;
//! every command is still reachable through the command palette, key
//! bindings and the in-window context menus.
//!
//! # Shortcuts
//!
//! muda would install shortcuts as Cocoa key equivalents. Cocoa runs those
//! before the key event reaches the window, so the menu would fire the
//! command *instead of* the keymap, bypassing contexts, chords and the
//! focused text field. The bar therefore has no accelerators: the shortcut
//! text of the first key binding is appended to the caption
//! ([`Entry::caption_with_shortcut`]) and key presses keep going through
//! the keymap only. The app menu's Hide / Hide Others / Show All are the
//! standard predefined items and keep their system shortcuts.
//!
//! # Updating
//!
//! muda has no "menu is about to open" hook, so the app calls
//! [`MenuBar::sync`] after input that can change a state (keys, clicks,
//! focus changes). `sync` rebuilds the bar only when its structure changed
//! (captions, separators, submenus, dynamic Build System list); otherwise it
//! just updates the enabled and checked states.

use serde_json::Value;

use crate::menu_model::Entry;

/// The menu bar of the process. See the [module docs](self).
#[derive(Debug)]
pub struct MenuBar {
    #[cfg(target_os = "macos")]
    imp: mac::Bar,
}

impl MenuBar {
    /// Creates the bar. `on_item` is called (from the menu event handler)
    /// with the id of a chosen item; pass the id to [`MenuBar::action`].
    #[cfg(target_os = "macos")]
    pub fn new(on_item: impl Fn(String) + Send + Sync + 'static) -> MenuBar {
        MenuBar {
            imp: mac::Bar::new(on_item),
        }
    }

    /// Creates the bar (a no-op off macOS).
    #[cfg(not(target_os = "macos"))]
    pub fn new(_on_item: impl Fn(String) + Send + Sync + 'static) -> MenuBar {
        MenuBar {}
    }

    /// Shows `entries` (the top-level submenus) and updates the states.
    pub fn sync(&mut self, entries: &[Entry]) {
        #[cfg(target_os = "macos")]
        self.imp.sync(entries);
        #[cfg(not(target_os = "macos"))]
        let _ = entries;
    }

    /// The command (and arguments) a chosen item id stands for.
    pub fn action(&self, id: &str) -> Option<(String, Value)> {
        #[cfg(target_os = "macos")]
        {
            self.imp.action(id)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = id;
            None
        }
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use std::collections::HashMap;

    use muda::{
        AboutMetadata, CheckMenuItem, IsMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem,
        Submenu,
    };
    use serde_json::{Value, json};

    use crate::menu_model::Entry;

    /// A leaf item whose state can change.
    enum Handle {
        Plain(MenuItem),
        Check(CheckMenuItem),
    }

    pub struct Bar {
        menu: Option<Menu>,
        actions: HashMap<String, (String, Value)>,
        handles: Vec<Handle>,
        signature: Vec<String>,
    }

    impl std::fmt::Debug for Bar {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("Bar").finish_non_exhaustive()
        }
    }

    const APP_PREFERENCES: &str = "app:preferences";
    const APP_QUIT: &str = "app:quit";

    impl Bar {
        pub fn new(on_item: impl Fn(String) + Send + Sync + 'static) -> Bar {
            MenuEvent::set_event_handler(Some(move |e: MenuEvent| on_item(e.id.0.clone())));
            Bar {
                menu: None,
                actions: HashMap::new(),
                handles: Vec::new(),
                signature: Vec::new(),
            }
        }

        pub fn action(&self, id: &str) -> Option<(String, Value)> {
            self.actions.get(id).cloned()
        }

        pub fn sync(&mut self, entries: &[Entry]) {
            let mut sig = Vec::new();
            signature(entries, 0, &mut sig);
            if self.menu.is_some() && sig == self.signature {
                let mut leaves = Vec::new();
                for e in entries.iter().filter(|e| e.is_submenu()) {
                    leaf_entries(&e.children, &mut leaves);
                }
                for (h, e) in self.handles.iter().zip(leaves) {
                    match h {
                        Handle::Plain(i) => i.set_enabled(e.enabled),
                        Handle::Check(i) => {
                            i.set_enabled(e.enabled);
                            i.set_checked(e.checked);
                        }
                    }
                }
                return;
            }
            self.rebuild(entries);
            self.signature = sig;
        }

        fn rebuild(&mut self, entries: &[Entry]) {
            let menu = Menu::new();
            self.actions.clear();
            self.handles.clear();
            self.actions
                .insert(APP_PREFERENCES.into(), ("edit_settings".into(), json!({})));
            self.actions
                .insert(APP_QUIT.into(), ("exit".into(), json!({})));
            let app = Submenu::new("Hyperlime", true);
            let about = PredefinedMenuItem::about(
                Some("About Hyperlime"),
                Some(AboutMetadata {
                    name: Some("Hyperlime".into()),
                    version: Some(env!("CARGO_PKG_VERSION").into()),
                    copyright: Some("MIT licensed".into()),
                    ..AboutMetadata::default()
                }),
            );
            let prefs = MenuItem::with_id(APP_PREFERENCES, "Preferences\u{2026}", true, None);
            let quit = MenuItem::with_id(APP_QUIT, "Quit Hyperlime", true, None);
            let sep = PredefinedMenuItem::separator;
            let _ = app.append_items(&[
                &about,
                &sep(),
                &prefs,
                &sep(),
                &PredefinedMenuItem::hide(None),
                &PredefinedMenuItem::hide_others(None),
                &PredefinedMenuItem::show_all(None),
                &sep(),
                &quit,
            ]);
            let _ = menu.append(&app);
            for (i, e) in entries.iter().enumerate() {
                if !e.is_submenu() {
                    continue;
                }
                let sub = self.build_submenu(e, &format!("m:{i}"));
                let _ = menu.append(&sub);
            }
            menu.init_for_nsapp();
            if let Some(old) = self.menu.replace(menu) {
                // Installing the new bar replaced the old one; drop it.
                drop(old);
            }
        }

        fn build_submenu(&mut self, e: &Entry, id: &str) -> Submenu {
            let sub = Submenu::new(&e.caption, e.enabled);
            for (i, c) in e.children.iter().enumerate() {
                let cid = format!("{id}.{i}");
                if c.separator {
                    let _ = sub.append(&PredefinedMenuItem::separator());
                } else if c.is_submenu() {
                    let s = self.build_submenu(c, &cid);
                    let _ = sub.append(&s);
                } else {
                    let item = self.build_leaf(c, &cid);
                    let _ = sub.append(item.as_ref());
                }
            }
            sub
        }

        fn build_leaf(&mut self, e: &Entry, id: &str) -> Box<dyn IsMenuItem> {
            if let Some(cmd) = &e.command {
                self.actions
                    .insert(id.to_string(), (cmd.clone(), e.args.clone()));
            }
            let text = e.caption_with_shortcut();
            let enabled = e.enabled && e.command.is_some();
            if e.checkbox {
                let item = CheckMenuItem::with_id(id, &text, enabled, e.checked, None);
                self.handles.push(Handle::Check(item.clone()));
                Box::new(item)
            } else {
                let item = MenuItem::with_id(id, &text, enabled, None);
                self.handles.push(Handle::Plain(item.clone()));
                Box::new(item)
            }
        }
    }

    /// A description of the structure that decides whether the bar must be
    /// rebuilt.
    fn signature(entries: &[Entry], depth: usize, out: &mut Vec<String>) {
        for e in entries {
            let kind = if e.separator {
                "sep"
            } else if e.is_submenu() {
                "sub"
            } else if e.checkbox {
                "check"
            } else {
                "item"
            };
            out.push(format!("{depth}:{kind}:{}", e.caption_with_shortcut()));
            signature(&e.children, depth + 1, out);
        }
    }

    /// The leaf items in menu order (what `handles` lines up with).
    fn leaf_entries<'a>(entries: &'a [Entry], out: &mut Vec<&'a Entry>) {
        for e in entries {
            if e.separator {
                continue;
            }
            if e.is_submenu() {
                leaf_entries(&e.children, out);
            } else if e.children.is_empty() {
                out.push(e);
            }
        }
    }
}
