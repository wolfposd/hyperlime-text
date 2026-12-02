//! Snippets and completions for Hyperlime.
//!
//! - [`Snippet`] parses a TextMate/Sublime snippet body and
//!   [`expands`](Snippet::expand) it into text plus field ranges
//!   ([`Expansion`]). The syntax is documented in the [`syntax`] module and
//!   regex transformations in [`transform`].
//! - [`files`] parses `.sublime-snippet` and `.sublime-completions` files and
//!   collects them from a [`hl_resources::PackageSet`] into a [`Library`].
//! - [`completions`] ranks completion candidates ([`compute`]) from
//!   [`CompletionSource`]s: buffer words and the library.
//! - [`builtin_files`] / [`builtin_library`] provide Hyperlime's own small
//!   snippet set.
//!
//! The editor-side snippet session (field navigation, mirror updates) lives
//! in `hl-view`.

#![warn(missing_docs)]

pub mod completions;
pub mod files;
pub mod syntax;
pub mod transform;

pub use completions::{
    BufferWords, Completion, CompletionItem, CompletionSource, Insert, KIND_CATEGORIES, Kind,
    LibrarySource, compute, prefix_at,
};
pub use files::{
    CompletionEntry, CompletionsFile, Library, SnippetFile, parse_completions, parse_snippet_xml,
};
pub use syntax::{Expansion, Field, Mirror, ParseError, Snippet, SnippetContext};
pub use transform::Transform;

macro_rules! asset {
    ($name:literal) => {
        ($name, include_str!(concat!("../assets/", $name)).as_bytes())
    };
}

/// Hyperlime's bundled snippets as `(relative path, contents)` pairs, for
/// `PackageSet::add_embedded("Hyperlime Snippets", builtin_files())`.
pub fn builtin_files() -> &'static [(&'static str, &'static [u8])] {
    const FILES: &[(&str, &[u8])] = &[
        asset!("rust-fn.sublime-snippet"),
        asset!("rust-impl.sublime-snippet"),
        asset!("rust-test.sublime-snippet"),
        asset!("python-def.sublime-snippet"),
        asset!("python-class.sublime-snippet"),
    ];
    FILES
}

/// A [`Library`] with only the bundled snippets.
pub fn builtin_library() -> Library {
    let mut lib = Library::default();
    for (path, bytes) in builtin_files() {
        let text = String::from_utf8_lossy(bytes);
        match parse_snippet_xml(&text) {
            Ok(mut s) => {
                s.path = format!("Packages/Hyperlime Snippets/{path}");
                lib.snippets.push(s);
            }
            Err(e) => lib.errors.push(((*path).to_string(), e)),
        }
    }
    lib
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_snippets_parse_and_expand() {
        let lib = builtin_library();
        assert!(lib.errors.is_empty(), "{:?}", lib.errors);
        assert_eq!(lib.snippets.len(), 5);
        for s in &lib.snippets {
            assert!(s.tab_trigger.is_some() && s.scope.is_some());
            let e = Snippet::parse(&s.content)
                .unwrap()
                .expand(&SnippetContext::default());
            assert!(!e.fields.is_empty(), "{}", s.path);
        }
    }
}
