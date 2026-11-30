//! `.sublime-commands` files: the command palette model.

use crate::{Env, Registry, platform_matches};
use hl_resources::format::parse_json;
use hl_resources::{PackageSet, Platform};
use serde_json::Value;

/// Hyperlime's built-in palette file.
pub const DEFAULT_COMMANDS: &str = include_str!("../assets/Default.sublime-commands");

/// One palette entry as written in a file.
#[derive(Debug, Clone, PartialEq)]
pub struct PaletteEntry {
    /// Text shown in the palette.
    pub caption: String,
    /// Command to run.
    pub command: String,
    /// Arguments (an empty object when absent).
    pub args: Value,
    /// Where the entry came from (virtual path or caller-supplied label).
    pub source: String,
}

/// Merged palette entries plus any load problems.
#[derive(Debug, Clone, Default)]
pub struct Palette {
    /// Entries in load order: packages in overlay order, file order within.
    pub entries: Vec<PaletteEntry>,
    /// Human-readable problems from files that failed to parse.
    pub errors: Vec<String>,
}

impl Palette {
    /// Parses one file and appends its entries, dropping those whose
    /// `platform` does not match. A file that fails to parse is reported in
    /// [`errors`](Self::errors); malformed entries inside a good file are
    /// skipped and reported.
    pub fn add_source(&mut self, source: &str, text: &str, platform: Platform) {
        let items = match parse_json(text) {
            Ok(Value::Array(a)) => a,
            Ok(_) => {
                self.errors.push(format!("{source}: expected an array"));
                return;
            }
            Err(e) => {
                self.errors.push(format!("{source}: {e}"));
                return;
            }
        };
        for (i, item) in items.iter().enumerate() {
            if !platform_matches(item.get("platform"), platform) {
                continue;
            }
            let (Some(caption), Some(command)) = (
                item.get("caption").and_then(Value::as_str),
                item.get("command").and_then(Value::as_str),
            ) else {
                self.errors
                    .push(format!("{source}: entry {i} needs caption and command"));
                continue;
            };
            let args = match item.get("args") {
                Some(a) if !a.is_null() => a.clone(),
                _ => Value::Object(Default::default()),
            };
            self.entries.push(PaletteEntry {
                caption: caption.to_owned(),
                command: command.to_owned(),
                args,
                source: source.to_owned(),
            });
        }
    }

    /// Merges `(label, text)` sources in order.
    pub fn from_sources<'a>(
        sources: impl IntoIterator<Item = (&'a str, &'a str)>,
        platform: Platform,
    ) -> Palette {
        let mut p = Palette::default();
        for (label, text) in sources {
            p.add_source(label, text, platform);
        }
        p
    }

    /// Only Hyperlime's embedded default palette.
    pub fn builtin(platform: Platform) -> Palette {
        Self::from_sources(
            [("Hyperlime/Default.sublime-commands", DEFAULT_COMMANDS)],
            platform,
        )
    }

    /// Loads every `*.sublime-commands` resource of `set`, in package order
    /// then path order. The embedded default is *not* included; start from
    /// [`builtin`](Self::builtin) and call [`extend`](Self::extend) for that.
    pub fn from_packages(set: &PackageSet, platform: Platform) -> Palette {
        let mut p = Palette::default();
        for res in set.find_resources("*.sublime-commands") {
            match set.load_resource(&res) {
                Ok(text) => p.add_source(&res, &text, platform),
                Err(e) => p.errors.push(format!("{res}: {e}")),
            }
        }
        p
    }

    /// Appends another palette's entries and errors.
    pub fn extend(&mut self, other: Palette) {
        self.entries.extend(other.entries);
        self.errors.extend(other.errors);
    }

    /// Entries to show now, in order.
    ///
    /// An entry is dropped if its command is not registered, not visible or
    /// not enabled (Sublime's palette also hides disabled commands). The
    /// caption is replaced by the command's `description` when it returns a
    /// non-empty one.
    pub fn visible<A, W, T>(
        &self,
        registry: &Registry<A, W, T>,
        env: &Env<'_, A, W, T>,
    ) -> Vec<PaletteEntry> {
        self.entries
            .iter()
            .filter_map(|e| {
                let st = registry.query(env, &e.command, &e.args)?;
                if !st.visible || !st.enabled {
                    return None;
                }
                let mut out = e.clone();
                if let Some(d) = st.description.filter(|d| !d.is_empty()) {
                    out.caption = d;
                }
                Some(out)
            })
            .collect()
    }
}
