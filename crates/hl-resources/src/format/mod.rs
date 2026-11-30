//! Parsers for the resource file formats.

mod jsonc;
mod plist_xml;
mod yaml;

pub use jsonc::parse_json;
pub use plist_xml::parse_plist;
pub use yaml::parse_yaml;

use crate::{Error, Result};
use serde_json::Value;

/// Strips a leading UTF-8 byte order mark.
pub(crate) fn strip_bom(s: &str) -> &str {
    s.strip_prefix('\u{feff}').unwrap_or(s)
}

pub(crate) fn utf8(name: &str, bytes: &[u8]) -> Result<String> {
    std::str::from_utf8(bytes)
        .map(|s| strip_bom(s).to_owned())
        .map_err(|_| Error::Utf8(name.to_owned()))
}

/// Parses `bytes` according to the extension of `path_or_name`.
///
/// * `.sublime-*` (settings, keymap, mousemap, commands, menu, macro, project,
///   workspace, build, color-scheme, theme, completions) → [`parse_json`]
/// * `.tmTheme`, `.tmPreferences`, `.tmLanguage`, `.hidden-tmLanguage`,
///   `.hidden-tmTheme` → [`parse_plist`]
/// * `.sublime-syntax` → [`parse_yaml`]
/// * `.sublime-snippet` → the raw text as a `Value::String` (not parsed).
///
/// Extensions are matched case-insensitively. Anything else yields
/// [`Error::UnknownFormat`].
pub fn load_value(path_or_name: &str, bytes: &[u8]) -> Result<Value> {
    let file = path_or_name
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(path_or_name);
    let ext = file
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "sublime-syntax" => parse_yaml(&utf8(path_or_name, bytes)?),
        "sublime-snippet" => Ok(Value::String(utf8(path_or_name, bytes)?)),
        "tmtheme" | "tmpreferences" | "tmlanguage" | "hidden-tmlanguage" | "hidden-tmtheme" => {
            parse_plist(&utf8(path_or_name, bytes)?)
        }
        "sublime-settings"
        | "sublime-keymap"
        | "sublime-mousemap"
        | "sublime-commands"
        | "sublime-menu"
        | "sublime-macro"
        | "sublime-project"
        | "sublime-workspace"
        | "sublime-build"
        | "sublime-color-scheme"
        | "hidden-color-scheme"
        | "sublime-theme"
        | "sublime-completions" => parse_json(&utf8(path_or_name, bytes)?),
        _ => Err(Error::UnknownFormat(path_or_name.to_owned())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dispatch() {
        assert_eq!(
            load_value("Packages/X/a.sublime-settings", b"{\"a\":1,}").unwrap()["a"],
            1
        );
        assert_eq!(load_value("S.SUBLIME-SYNTAX", b"a: 1").unwrap()["a"], 1);
        assert!(
            load_value("x.tmTheme", b"<plist version=\"1.0\"><dict/></plist>")
                .unwrap()
                .is_object()
        );
        assert_eq!(
            load_value("a.sublime-snippet", b"<snippet/>").unwrap(),
            "<snippet/>"
        );
        assert!(matches!(
            load_value("a.txt", b""),
            Err(Error::UnknownFormat(_))
        ));
        assert!(matches!(
            load_value("a.sublime-menu", &[0xff]),
            Err(Error::Utf8(_))
        ));
    }
}
