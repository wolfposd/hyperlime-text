//! `.sublime-menu` files: the menu model.
//!
//! # Merging rule
//!
//! Files are merged in the order given (package overlay order). Within a
//! sibling list, an item with an `id` merges into an earlier sibling with the
//! same `id`: children are merged recursively by the same rule (new children
//! are appended after existing ones), and scalar properties (caption, command,
//! args, mnemonic, checkbox) are kept from the earlier item, only filling in
//! those it lacks. Items without an `id`, and separators, are always
//! appended. Items whose `platform` does not match are dropped before merging.

use crate::{Env, Registry, platform_matches};
use hl_resources::format::parse_json;
use hl_resources::{PackageSet, Platform};
use serde_json::Value;

/// Hyperlime's main menu bar definition.
pub const MAIN_MENU: &str = include_str!("../assets/Main.sublime-menu");
/// Hyperlime's text-area context menu definition.
pub const CONTEXT_MENU: &str = include_str!("../assets/Context.sublime-menu");

/// Splits `&` mnemonic markers out of a caption.
///
/// `"&File"` gives `("File", Some('F'))`; `"&&"` is a literal ampersand; only
/// the first single `&` defines the mnemonic (later ones are dropped); a
/// trailing lone `&` is dropped.
pub fn parse_caption(raw: &str) -> (String, Option<char>) {
    let mut out = String::with_capacity(raw.len());
    let mut mnemonic = None;
    let mut it = raw.chars().peekable();
    while let Some(c) = it.next() {
        if c != '&' {
            out.push(c);
        } else if it.peek() == Some(&'&') {
            it.next();
            out.push('&');
        } else if let Some(&n) = it.peek()
            && mnemonic.is_none()
        {
            mnemonic = Some(n);
        }
    }
    (out, mnemonic)
}

/// A menu item as defined in files.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MenuItem {
    /// Merge key.
    pub id: Option<String>,
    /// Caption with mnemonic markers removed.
    pub caption: Option<String>,
    /// Mnemonic character (from `&` in the caption, or the `mnemonic` key).
    pub mnemonic: Option<char>,
    /// Command to run when chosen.
    pub command: Option<String>,
    /// Command arguments (an empty object when absent).
    pub args: Value,
    /// Whether the item shows a check mark driven by `is_checked`.
    pub checkbox: bool,
    /// True for `"-"` separators.
    pub separator: bool,
    /// Submenu items.
    pub children: Vec<MenuItem>,
}

impl MenuItem {
    fn parse(v: &Value, platform: Platform) -> Option<MenuItem> {
        let o = v.as_object()?;
        if !platform_matches(o.get("platform"), platform) {
            return None;
        }
        let raw = o.get("caption").and_then(Value::as_str);
        if raw == Some("-") {
            return Some(MenuItem {
                separator: true,
                args: Value::Null,
                ..Default::default()
            });
        }
        let (caption, caption_mnemonic) = raw.map(parse_caption).unzip();
        let mnemonic_key = o
            .get("mnemonic")
            .and_then(Value::as_str)
            .and_then(|s| s.chars().next());
        let mnemonic = mnemonic_key.or(caption_mnemonic.flatten());
        let mut item = MenuItem {
            id: o.get("id").and_then(Value::as_str).map(str::to_owned),
            caption,
            mnemonic,
            command: o.get("command").and_then(Value::as_str).map(str::to_owned),
            args: match o.get("args") {
                Some(a) if !a.is_null() => a.clone(),
                _ => Value::Object(Default::default()),
            },
            checkbox: o.get("checkbox").and_then(Value::as_bool).unwrap_or(false),
            separator: false,
            children: Vec::new(),
        };
        if let Some(Value::Array(ch)) = o.get("children") {
            for c in ch {
                if let Some(c) = MenuItem::parse(c, platform) {
                    merge_item(&mut item.children, c);
                }
            }
        }
        Some(item)
    }
}

fn merge_item(dest: &mut Vec<MenuItem>, src: MenuItem) {
    if !src.separator
        && let Some(id) = &src.id
        && let Some(existing) = dest
            .iter_mut()
            .find(|d| !d.separator && d.id.as_ref() == Some(id))
    {
        existing.caption = existing.caption.take().or(src.caption);
        existing.mnemonic = existing.mnemonic.or(src.mnemonic);
        existing.command = existing.command.take().or(src.command);
        if existing.command.is_none() && existing.args.as_object().is_some_and(|a| a.is_empty()) {
            existing.args = src.args;
        }
        existing.checkbox |= src.checkbox;
        for c in src.children {
            merge_item(&mut existing.children, c);
        }
    } else {
        dest.push(src);
    }
}

/// A merged menu (a menu bar's top-level items, or a context menu's items).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Menu {
    /// Top-level items.
    pub items: Vec<MenuItem>,
    /// Human-readable problems from files that failed to parse.
    pub errors: Vec<String>,
}

/// A menu item with its state resolved against a registry.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedItem {
    /// The item's merge `id`, if it has one.
    pub id: Option<String>,
    /// Caption (command `description` override applied); empty for separators.
    pub caption: String,
    /// Mnemonic character.
    pub mnemonic: Option<char>,
    /// Command, if the item runs one.
    pub command: Option<String>,
    /// Command arguments.
    pub args: Value,
    /// False if the command is disabled or not registered.
    pub enabled: bool,
    /// Whether the item has a check mark slot (`"checkbox": true`).
    pub checkbox: bool,
    /// Check mark state (only ever true for checkbox items).
    pub checked: bool,
    /// False if the command is hidden, a submenu has no visible children, or a
    /// separator is redundant (leading, trailing or doubled).
    pub visible: bool,
    /// True for separators.
    pub separator: bool,
    /// Submenu items.
    pub children: Vec<ResolvedItem>,
}

impl Menu {
    /// Merges `(label, text)` sources in order; see the module docs.
    pub fn from_sources<'a>(
        sources: impl IntoIterator<Item = (&'a str, &'a str)>,
        platform: Platform,
    ) -> Menu {
        let mut m = Menu::default();
        for (label, text) in sources {
            m.add_source(label, text, platform);
        }
        m
    }

    /// Parses and merges one file into this menu.
    pub fn add_source(&mut self, source: &str, text: &str, platform: Platform) {
        match parse_json(text) {
            Ok(Value::Array(a)) => {
                for v in &a {
                    if let Some(item) = MenuItem::parse(v, platform) {
                        merge_item(&mut self.items, item);
                    }
                }
            }
            Ok(_) => self.errors.push(format!("{source}: expected an array")),
            Err(e) => self.errors.push(format!("{source}: {e}")),
        }
    }

    /// Hyperlime's embedded main menu.
    pub fn builtin_main(platform: Platform) -> Menu {
        Self::from_sources([("Hyperlime/Main.sublime-menu", MAIN_MENU)], platform)
    }

    /// Hyperlime's embedded context menu.
    pub fn builtin_context(platform: Platform) -> Menu {
        Self::from_sources([("Hyperlime/Context.sublime-menu", CONTEXT_MENU)], platform)
    }

    /// Merges every `<name>.sublime-menu` resource (e.g. `"Main"`) of `set`
    /// into this menu, in package order. Call on [`builtin_main`](Self::builtin_main)
    /// to layer packages over the built-in menu.
    pub fn add_packages(&mut self, set: &PackageSet, name: &str, platform: Platform) {
        for res in set.find_resources(&format!("{name}.sublime-menu")) {
            match set.load_resource(&res) {
                Ok(text) => self.add_source(&res, &text, platform),
                Err(e) => self.errors.push(format!("{res}: {e}")),
            }
        }
    }

    /// Resolves every item's enabled/checked/visible state.
    ///
    /// Items whose command is not registered stay visible but disabled, so a
    /// menu can show features that are not implemented yet.
    pub fn resolve<A, W, T>(
        &self,
        registry: &Registry<A, W, T>,
        env: &Env<'_, A, W, T>,
    ) -> Vec<ResolvedItem> {
        resolve_list(&self.items, registry, env)
    }
}

fn resolve_list<A, W, T>(
    items: &[MenuItem],
    registry: &Registry<A, W, T>,
    env: &Env<'_, A, W, T>,
) -> Vec<ResolvedItem> {
    let mut out: Vec<ResolvedItem> = items
        .iter()
        .map(|it| {
            let children = resolve_list(&it.children, registry, env);
            let mut r = ResolvedItem {
                id: it.id.clone(),
                caption: it.caption.clone().unwrap_or_default(),
                mnemonic: it.mnemonic,
                command: it.command.clone(),
                args: it.args.clone(),
                enabled: true,
                checkbox: it.checkbox,
                checked: false,
                visible: true,
                separator: it.separator,
                children,
            };
            if let Some(cmd) = &it.command {
                match registry.query(env, cmd, &it.args) {
                    Some(st) => {
                        r.enabled = st.enabled;
                        r.visible = st.visible;
                        r.checked = it.checkbox && st.checked;
                        if let Some(d) = st.description.filter(|d| !d.is_empty()) {
                            r.caption = parse_caption(&d).0;
                        }
                    }
                    None => r.enabled = false,
                }
            } else if !it.children.is_empty() {
                r.visible = r.children.iter().any(|c| c.visible && !c.separator);
            }
            r
        })
        .collect();
    // A separator is visible only between two visible non-separators.
    let mut seen_item = false;
    let mut pending: Option<usize> = None;
    for i in 0..out.len() {
        if out[i].separator {
            out[i].visible = false;
            if seen_item && pending.is_none() {
                pending = Some(i);
            }
        } else if out[i].visible {
            if let Some(p) = pending.take() {
                out[p].visible = true;
            }
            seen_item = true;
        }
    }
    out
}
