//! The completions model: sources, ranking and prefix helpers.
//!
//! The app supplies the scope test (`matches_selector`) as a callback, builds
//! the sources for the current caret, calls [`compute`] and shows the result
//! in a popup. Committing an item is `View::commit_completion` in `hl-view`.

use std::collections::HashSet;

use hl_fuzzy::Matcher;

use crate::files::Library;

/// What committing a completion inserts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Insert {
    /// Literal text.
    Text(String),
    /// A snippet body (expanded with fields).
    Snippet(String),
    /// A command to run instead of inserting text: the command name, a
    /// space and its JSON arguments (`"insert {\"characters\": \"x\"}"`,
    /// Sublime's `COMPLETION_FORMAT_COMMAND`). The prefix is removed first
    /// unless the item keeps it.
    Command(String),
}

/// The kind of a completion: a category (`function`, `keyword`, ... the
/// names of Sublime's `KIND_ID_*`, which pick the badge colour) plus the
/// badge letter and a name shown on hover / in details.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Kind {
    /// `ambiguous`, `keyword`, `type`, `function`, `namespace`,
    /// `navigation`, `markup`, `variable`, `snippet`, or a colour
    /// (`redish`, ..., `dark`, `light`).
    pub category: String,
    /// The badge letter (may be empty).
    pub letter: String,
    /// The long name (may be empty).
    pub name: String,
}

/// The categories in `KIND_ID_*` order (index = id).
pub const KIND_CATEGORIES: [&str; 19] = [
    "ambiguous",
    "keyword",
    "type",
    "function",
    "namespace",
    "navigation",
    "markup",
    "variable",
    "snippet",
    "redish",
    "orangish",
    "yellowish",
    "greenish",
    "cyanish",
    "bluish",
    "purplish",
    "pinkish",
    "dark",
    "light",
];

impl Kind {
    /// A kind of `category` with its default letter and name (`function`
    /// → `f` / `Function`); unknown categories get neither.
    pub fn named(category: &str) -> Kind {
        let (letter, name) = match category {
            "keyword" => ("k", "Keyword"),
            "type" => ("t", "Type"),
            "function" => ("f", "Function"),
            "namespace" => ("a", "Namespace"),
            "navigation" => ("n", "Navigation"),
            "markup" => ("m", "Markup"),
            "variable" => ("v", "Variable"),
            "snippet" => ("s", "Snippet"),
            _ => ("", ""),
        };
        Kind {
            category: category.to_owned(),
            letter: letter.to_owned(),
            name: name.to_owned(),
        }
    }

    /// A kind from its `KIND_ID_*` number and explicit letter and name
    /// (empty ones fall back to the category's defaults).
    pub fn from_id(id: usize, letter: &str, name: &str) -> Kind {
        let mut k = Kind::named(KIND_CATEGORIES.get(id).copied().unwrap_or("ambiguous"));
        if !letter.is_empty() {
            k.letter = letter.to_owned();
        }
        if !name.is_empty() {
            k.name = name.to_owned();
        }
        k
    }

    /// The `KIND_ID_*` number of the category (0 if unknown).
    pub fn id(&self) -> usize {
        KIND_CATEGORIES
            .iter()
            .position(|c| *c == self.category)
            .unwrap_or(0)
    }
}

/// One candidate for the completion popup.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompletionItem {
    /// The text matched against the typed prefix.
    pub trigger: String,
    /// Short text shown to the right of the trigger.
    pub annotation: String,
    /// The kind badge, if any.
    pub kind: Option<Kind>,
    /// Longer description (HTML in Sublime).
    pub details: String,
    /// What to insert.
    pub insert: Insert,
    /// Leave the typed prefix in place when committing (Sublime's
    /// `COMPLETION_FLAG_KEEP_PREFIX`); the insert goes after it.
    pub keep_prefix: bool,
}

/// A ranked completion with the matched trigger characters.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Completion {
    /// The item.
    pub item: CompletionItem,
    /// Fuzzy score; higher is better.
    pub score: u32,
    /// Char indices of `item.trigger` that matched (for highlighting).
    pub indices: Vec<usize>,
}

/// A provider of completion candidates.
pub trait CompletionSource {
    /// All candidates that may match `prefix`, best-first among equals (the
    /// order breaks ties between equal fuzzy scores). Sources may return more
    /// than match; [`compute`] filters.
    fn candidates(&self, prefix: &str) -> Vec<CompletionItem>;
}

/// Words of the buffer, nearest to the caret first.
#[derive(Clone, Debug)]
pub struct BufferWords {
    words: Vec<String>,
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

impl BufferWords {
    /// Collect words (alphanumerics and `_`) of at least `min_len` chars from
    /// `text`. The word touching char offset `caret` (the one being typed) is
    /// left out unless it also occurs elsewhere. Words are unique and ordered
    /// by distance from the caret.
    pub fn new(text: &str, caret: usize, min_len: usize) -> BufferWords {
        let chars: Vec<char> = text.chars().collect();
        let mut found: Vec<(usize, String)> = Vec::new();
        let mut i = 0;
        while i < chars.len() {
            if !is_word_char(chars[i]) {
                i += 1;
                continue;
            }
            let start = i;
            while i < chars.len() && is_word_char(chars[i]) {
                i += 1;
            }
            let end = i;
            if end - start < min_len || (start <= caret && caret <= end) {
                continue;
            }
            let dist = if caret < start {
                start - caret
            } else {
                caret - end
            };
            found.push((dist, chars[start..end].iter().collect()));
        }
        found.sort_by_key(|(d, _)| *d);
        let mut seen = HashSet::new();
        let words = found
            .into_iter()
            .map(|(_, w)| w)
            .filter(|w| seen.insert(w.clone()))
            .collect();
        BufferWords { words }
    }

    /// The words, nearest first.
    pub fn words(&self) -> &[String] {
        &self.words
    }
}

impl CompletionSource for BufferWords {
    fn candidates(&self, prefix: &str) -> Vec<CompletionItem> {
        self.words
            .iter()
            .filter(|w| w.as_str() != prefix)
            .map(|w| CompletionItem {
                trigger: w.clone(),
                annotation: String::new(),
                kind: None,
                details: String::new(),
                insert: Insert::Text(w.clone()),
                keep_prefix: false,
            })
            .collect()
    }
}

/// Snippets and `.sublime-completions` entries of a [`Library`], limited to
/// those whose scope selector `matches` the caret's scope.
pub struct LibrarySource<'a> {
    library: &'a Library,
    matches: &'a dyn Fn(&str) -> bool,
}

impl std::fmt::Debug for LibrarySource<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LibrarySource").finish_non_exhaustive()
    }
}

impl<'a> LibrarySource<'a> {
    /// `matches(selector)` tells whether a scope selector applies at the
    /// caret; entries without a scope always apply.
    pub fn new(library: &'a Library, matches: &'a dyn Fn(&str) -> bool) -> Self {
        LibrarySource { library, matches }
    }

    fn applies(&self, scope: Option<&str>) -> bool {
        scope.is_none_or(|s| (self.matches)(s))
    }
}

impl CompletionSource for LibrarySource<'_> {
    fn candidates(&self, _prefix: &str) -> Vec<CompletionItem> {
        let mut out = Vec::new();
        for s in &self.library.snippets {
            if self.applies(s.scope.as_deref())
                && let Some(item) = s.to_item()
            {
                out.push(item);
            }
        }
        for file in &self.library.completions {
            if self.applies(file.scope.as_deref()) {
                out.extend(file.completions.iter().map(|c| c.to_item()));
            }
        }
        out
    }
}

/// Collect candidates from `sources` (earlier sources win when two items have
/// the same trigger), keep those matching `prefix` fuzzily and return the
/// best `limit`, best first.
pub fn compute(prefix: &str, sources: &[&dyn CompletionSource], limit: usize) -> Vec<Completion> {
    let mut seen = HashSet::new();
    let mut items = Vec::new();
    for s in sources {
        for item in s.candidates(prefix) {
            if seen.insert(item.trigger.clone()) {
                items.push(item);
            }
        }
    }
    let mut matcher = Matcher::for_text();
    matcher
        .rank(prefix, &items, |i| i.trigger.as_str(), limit)
        .into_iter()
        .map(|r| Completion {
            item: r.item.clone(),
            score: r.score,
            indices: r.indices,
        })
        .collect()
}

/// The identifier characters directly before char offset `caret` in `text`:
/// the prefix to complete.
pub fn prefix_at(text: &str, caret: usize) -> String {
    let before: Vec<char> = text.chars().take(caret).collect();
    let n = before
        .iter()
        .rev()
        .take_while(|c| is_word_char(**c))
        .count();
    before[before.len() - n..].iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::{CompletionsFile, SnippetFile, parse_completions};

    fn lib() -> Library {
        Library {
            snippets: vec![
                SnippetFile {
                    path: "Packages/X/fn.sublime-snippet".into(),
                    content: "fn ${1:name}() {}".into(),
                    tab_trigger: Some("fn".into()),
                    scope: Some("source.rust".into()),
                    description: Some("function".into()),
                },
                SnippetFile {
                    path: "Packages/X/def.sublime-snippet".into(),
                    content: "def $1():".into(),
                    tab_trigger: Some("def".into()),
                    scope: Some("source.python".into()),
                    description: None,
                },
                SnippetFile {
                    path: String::new(),
                    content: "no trigger".into(),
                    tab_trigger: None,
                    scope: None,
                    description: None,
                },
            ],
            completions: vec![
                parse_completions(r#"{"scope":"source.rust","completions":["format!","fnord"]}"#)
                    .unwrap(),
                CompletionsFile {
                    path: String::new(),
                    scope: None,
                    completions: parse_completions(r#"{"completions":["anywhere"]}"#)
                        .unwrap()
                        .completions,
                },
            ],
            errors: vec![],
        }
    }

    #[test]
    fn words_exclude_caret_word_and_short_ones() {
        let text = "alpha be beta alpha_long gamma";
        // Typing "al" at the end of the first word.
        let w = BufferWords::new(text, 5, 3);
        assert_eq!(w.words(), ["beta", "alpha_long", "gamma"]);
        // Nearest first.
        let w = BufferWords::new("far1 xx near2 mid3", 13, 3);
        assert_eq!(w.words(), ["mid3", "far1"]);
        // A word that also occurs elsewhere is kept.
        let w = BufferWords::new("foo foo", 3, 3);
        assert_eq!(w.words(), ["foo"]);
    }

    #[test]
    fn words_complete_prefix() {
        let w = BufferWords::new("hello help world he", 19, 3);
        let r = compute("he", &[&w], 10);
        let t: Vec<_> = r.iter().map(|c| c.item.trigger.as_str()).collect();
        assert_eq!(t, ["help", "hello"]);
        assert_eq!(r[0].item.insert, Insert::Text("help".into()));
        assert!(!r[0].indices.is_empty());
    }

    #[test]
    fn nearer_word_wins_on_equal_score() {
        let w = BufferWords::new("fooA xxxxxxxxxxxxx fooB zz fo", 29, 4);
        let r = compute("fo", &[&w], 10);
        assert_eq!(r[0].item.trigger, "fooB");
    }

    #[test]
    fn scope_filtering() {
        let lib = lib();
        let rust = |s: &str| s == "source.rust";
        let src = LibrarySource::new(&lib, &rust);
        let r = compute("f", &[&src], 10);
        let t: Vec<_> = r.iter().map(|c| c.item.trigger.as_str()).collect();
        assert!(t.contains(&"fn") && t.contains(&"format!") && t.contains(&"fnord"));
        assert!(!t.contains(&"def"));
        let r = compute("any", &[&src], 10);
        assert_eq!(r[0].item.trigger, "anywhere");
        let py = |s: &str| s == "source.python";
        let src = LibrarySource::new(&lib, &py);
        let r = compute("d", &[&src], 10);
        assert_eq!(r[0].item.trigger, "def");
        assert!(matches!(r[0].item.insert, Insert::Snippet(_)));
        assert_eq!(r[0].item.kind, Some(Kind::named("snippet")));
        // Nothing matches no scope but the unscoped entry.
        let none = |_: &str| false;
        let src = LibrarySource::new(&lib, &none);
        assert_eq!(compute("", &[&src], 10).len(), 1);
    }

    #[test]
    fn earlier_source_wins_and_limit() {
        let lib = lib();
        let all = |_: &str| true;
        let src = LibrarySource::new(&lib, &all);
        let w = BufferWords::new("fn_word fnord more", 18, 3);
        let r = compute("fn", &[&src, &w], 10);
        let fnord = r.iter().find(|c| c.item.trigger == "fnord").unwrap();
        assert_eq!(fnord.item.annotation, ""); // from the library entry
        assert_eq!(
            r.iter().filter(|c| c.item.trigger == "fnord").count(),
            1,
            "deduplicated"
        );
        assert_eq!(compute("fn", &[&src, &w], 2).len(), 2);
        // The better (shorter exact) match comes first.
        assert_eq!(r[0].item.trigger, "fn");
    }

    #[test]
    fn prefix_helper() {
        assert_eq!(prefix_at("let foo_b", 9), "foo_b");
        assert_eq!(prefix_at("a.b", 2), "");
        assert_eq!(prefix_at("héllo wörld", 11), "wörld");
    }
}
