//! Command registry, macros, command-palette and menu models.
//!
//! This crate is deliberately independent of the application: everything is
//! generic over the *context* types a command runs against (`A` for the
//! application, `W` for a window, `T` for a text view).
//!
//! * [`Registry`] holds commands in three [`Scope`]s and dispatches by name,
//!   with [`CommandListener`] hooks, `last_command` tracking and macro
//!   recording.
//! * [`macros`] parses and plays `.sublime-macro` files.
//! * [`palette`] models `.sublime-commands` files.
//! * [`menu`] models `.sublime-menu` files.
//! * [`command_name_from_class`] converts class names to command names.

pub mod macros;
pub mod menu;
mod name;
pub mod palette;
mod registry;

pub use macros::{Macro, MacroError, MacroStep};
pub use menu::{Menu, MenuItem, ResolvedItem};
pub use name::command_name_from_class;
pub use palette::{Palette, PaletteEntry};
pub use registry::{
    ApplicationCommand, Command, CommandListener, CommandOutcome, CommandState, Ctx, Dispatch, Env,
    FnCommand, Hook, Registry, Scope, TextCommand, WindowCommand,
};

/// Returns true if a `platform` restriction (`"OSX"`, `"!Windows"`, or an
/// array of such strings) admits `platform`. `None`/null admits everything.
///
/// A positive name matches only that platform; a `!name` matches every other
/// platform. For an array, any element matching admits the item.
pub(crate) fn platform_matches(
    spec: Option<&serde_json::Value>,
    platform: hl_resources::Platform,
) -> bool {
    use serde_json::Value;
    fn one(s: &str, platform: hl_resources::Platform) -> bool {
        match s.strip_prefix('!') {
            Some(neg) => !neg.eq_ignore_ascii_case(platform.name()),
            None => s.eq_ignore_ascii_case(platform.name()),
        }
    }
    match spec {
        None | Some(Value::Null) => true,
        Some(Value::String(s)) => one(s, platform),
        Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).any(|s| one(s, platform)),
        Some(_) => true,
    }
}

#[cfg(test)]
mod tests;
