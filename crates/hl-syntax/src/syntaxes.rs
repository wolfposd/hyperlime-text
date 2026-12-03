//! The syntax registry.

use std::fmt;
use std::path::Path;
use std::sync::Arc;

use syntect::parsing::{Scope, SyntaxReference, SyntaxSet, SyntaxSetBuilder};

use crate::error::{Error, Result};
use crate::metadata::{Metadata, PrefSet, fallbacks, merge};

/// A cheap, copyable handle to a syntax inside a [`Syntaxes`] registry.
///
/// Ids are indices; they stay valid across [`Syntaxes::add_sublime_syntax`]
/// (new syntaxes are appended) but only make sense for the registry (or a
/// clone of it) that produced them.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct SyntaxId(pub(crate) usize);

/// A set of loaded syntaxes. Cloning is cheap (shared, immutable data);
/// adding a syntax produces a new internal set and leaves existing clones
/// (and the highlighters built from them) untouched.
#[derive(Clone)]
pub struct Syntaxes {
    set: Arc<SyntaxSet>,
    /// Whether the bundled defaults are the base of the set.
    defaults: bool,
    /// Added definitions in order, kept so the set can be rebuilt when the
    /// current one is shared and cannot be extended in place.
    extras: Vec<(String, String)>,
    /// Preference sets, lowest priority first.
    prefs: Arc<Vec<PrefSet>>,
}

impl fmt::Debug for Syntaxes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Syntaxes")
            .field("count", &self.set.syntaxes().len())
            .finish()
    }
}

fn plain_text_set() -> SyntaxSet {
    let mut b = syntect::parsing::SyntaxSetBuilder::new();
    b.add_plain_text_syntax();
    b.build()
}

/// The bundled syntaxes (vendored sublimehq/Packages), compiled by the
/// build script.
fn defaults_set() -> SyntaxSet {
    syntect::dumps::from_uncompressed_data(include_bytes!(concat!(
        env!("OUT_DIR"),
        "/defaults.packdump"
    )))
    .expect("the bundled syntax dump matches this build")
}

/// `(packages path, plist text)` of the bundled `.tmPreferences` files.
static TM_PREFERENCES: &[(&str, &str)] = include!(concat!(env!("OUT_DIR"), "/tm_preferences.rs"));

impl Syntaxes {
    /// Only Plain Text.
    pub fn empty() -> Syntaxes {
        Syntaxes {
            set: Arc::new(plain_text_set()),
            defaults: false,
            extras: Vec::new(),
            prefs: Arc::new(fallbacks()),
        }
    }

    /// The bundled default syntaxes (the permissively licensed
    /// sublimehq/Packages, vendored in `assets/Packages`) and their
    /// preferences, plus Plain Text.
    pub fn with_defaults() -> Syntaxes {
        let set = defaults_set();
        let mut prefs = fallbacks();
        for (_, text) in TM_PREFERENCES {
            if let Ok(p) = PrefSet::from_plist(text, prefs.len()) {
                prefs.push(p);
            }
        }
        Syntaxes {
            set: Arc::new(set),
            defaults: true,
            extras: Vec::new(),
            prefs: Arc::new(prefs),
        }
    }

    /// Adds a `.sublime-syntax` definition (YAML) and links it against the
    /// syntaxes already present (it may `include` / `embed` them by scope).
    /// A syntax with the same name or extensions added later takes precedence
    /// in lookups. `path_hint` (e.g. `Packages/Foo/Foo.sublime-syntax`) supplies
    /// the fallback name when the YAML has no `name:`.
    pub fn add_sublime_syntax(&mut self, yaml: &str, path_hint: &str) -> Result<SyntaxId> {
        let errors = self.add_sublime_syntaxes(&[(yaml.to_owned(), path_hint.to_owned())]);
        if let Some((_, e)) = errors.into_iter().next() {
            return Err(Error::Syntax(e));
        }
        Ok(SyntaxId(self.set.syntaxes().len() - 1))
    }

    /// A builder holding the current syntaxes, reusing the set when nothing
    /// else shares it.
    fn take_builder(&mut self) -> SyntaxSetBuilder {
        if Arc::strong_count(&self.set) == 1 {
            let old = std::mem::replace(&mut self.set, Arc::new(SyntaxSet::new()));
            match Arc::try_unwrap(old) {
                Ok(set) => return set.into_builder(),
                Err(_) => unreachable!("strong count was checked"),
            }
        }
        // Highlighters still share the old set: rebuild a private one.
        let mut b = if self.defaults {
            defaults_set().into_builder()
        } else {
            plain_text_set().into_builder()
        };
        for (y, h) in &self.extras {
            b.add_source(y.clone(), h.clone(), true);
        }
        let _ = b.compile_sources();
        b
    }

    /// Adds many `.sublime-syntax` definitions (`(yaml, path_hint)`) at once,
    /// building the set a single time. Definitions that fail to parse are
    /// skipped and returned with their error (path hint, message).
    pub fn add_sublime_syntaxes(&mut self, items: &[(String, String)]) -> Vec<(String, String)> {
        if items.is_empty() {
            return Vec::new();
        }
        let mut builder = self.take_builder();
        let before = builder.len();
        for (yaml, hint) in items {
            builder.add_source(yaml.clone(), hint.clone(), true);
        }
        let (set, errors) = builder.build_with_errors();
        // Keep the sources that compiled, in the order they were added
        // (`extras` must line up with the end of the set).
        let failed: std::collections::HashSet<&str> =
            errors.iter().map(|(h, _)| h.as_str()).collect();
        let mut added = 0;
        for (yaml, hint) in items {
            if !failed.contains(hint.as_str()) {
                self.extras.push((yaml.clone(), hint.clone()));
                added += 1;
            }
        }
        debug_assert_eq!(set.syntaxes().len(), before + added);
        self.set = Arc::new(set);
        errors
    }

    /// Adds a `.tmPreferences` file (XML plist text): comment tokens,
    /// indentation rules, symbol-list settings. It takes precedence over
    /// everything added before (and over the bundled metadata) when selector
    /// scores tie. See [`crate::metadata`].
    pub fn add_tmpreferences(&mut self, plist_text: &str) -> Result<()> {
        let prefs = Arc::make_mut(&mut self.prefs);
        let p = PrefSet::from_plist(plist_text, prefs.len())?;
        prefs.push(p);
        Ok(())
    }

    /// The merged metadata for `scope` (a syntax's base scope such as
    /// `source.rust`, or a space-separated scope stack): per key, the
    /// preference file with the best selector score wins. See
    /// [`crate::metadata`] for sources and fallbacks.
    pub fn metadata_for_scope(&self, scope: &str) -> Metadata {
        merge(&self.prefs, scope)
    }

    pub(crate) fn set(&self) -> &Arc<SyntaxSet> {
        &self.set
    }

    pub(crate) fn reference(&self, id: SyntaxId) -> &SyntaxReference {
        self.set
            .syntaxes()
            .get(id.0)
            .unwrap_or_else(|| self.set.find_syntax_plain_text())
    }

    fn id_of(&self, r: &SyntaxReference) -> Option<SyntaxId> {
        self.set
            .syntaxes()
            .iter()
            .position(|s| std::ptr::eq(s, r))
            .map(SyntaxId)
    }

    /// Looks a syntax up by file name (e.g. `Makefile`) and then by
    /// extension, case-insensitively. Later-added syntaxes win.
    pub fn for_path(&self, path: &Path) -> Option<SyntaxId> {
        let name = path.file_name().and_then(|n| n.to_str());
        let ext = path.extension().and_then(|n| n.to_str());
        [name, ext].into_iter().flatten().find_map(|key| {
            self.set
                .syntaxes()
                .iter()
                .rposition(|s| {
                    s.file_extensions
                        .iter()
                        .any(|e| e.eq_ignore_ascii_case(key))
                })
                .map(SyntaxId)
        })
    }

    /// Looks a syntax up from the first line of a file (shebangs, modelines,
    /// `<?xml`, ...).
    pub fn for_first_line(&self, line: &str) -> Option<SyntaxId> {
        self.set
            .find_syntax_by_first_line(line)
            .and_then(|r| self.id_of(r))
    }

    /// Looks a syntax up by its display name, e.g. `"Rust"`.
    pub fn by_name(&self, name: &str) -> Option<SyntaxId> {
        self.set
            .syntaxes()
            .iter()
            .rposition(|s| s.name == name)
            .map(SyntaxId)
    }

    /// Looks a syntax up by its base scope, e.g. `"source.rust"`.
    pub fn by_scope(&self, scope: &str) -> Option<SyntaxId> {
        let scope = Scope::new(scope).ok()?;
        self.set
            .syntaxes()
            .iter()
            .rposition(|s| s.scope == scope)
            .map(SyntaxId)
    }

    /// The Plain Text syntax (always present).
    pub fn plain_text(&self) -> SyntaxId {
        self.id_of(self.set.find_syntax_plain_text())
            .unwrap_or(SyntaxId(0))
    }

    /// Display name of a syntax.
    pub fn name(&self, id: SyntaxId) -> &str {
        &self.reference(id).name
    }

    /// Base scope of a syntax, e.g. `source.rust`.
    pub fn scope(&self, id: SyntaxId) -> String {
        self.reference(id).scope.build_string()
    }

    /// File extensions (or exact file names) the syntax declares.
    pub fn file_extensions(&self, id: SyntaxId) -> &[String] {
        &self.reference(id).file_extensions
    }

    /// Whether the syntax is hidden from the user (its `hidden:` flag).
    pub fn hidden(&self, id: SyntaxId) -> bool {
        self.reference(id).hidden
    }

    /// The packages path of the syntax (`Packages/Rust/Rust.sublime-syntax`),
    /// or "" when unknown (the bundled Plain Text syntax has none).
    ///
    /// Syntaxes added through [`add_sublime_syntax`](Self::add_sublime_syntax)
    /// report their `path_hint`; the bundled defaults carry the
    /// `Packages/<Name>/<Name>.sublime-syntax` path of the original dump.
    pub fn path(&self, id: SyntaxId) -> String {
        self.reference(id).path.clone().unwrap_or_default()
    }

    /// Looks a syntax up by its packages path, e.g.
    /// `Packages/Rust/Rust.sublime-syntax` (a bare file name matches the
    /// end of a path). Later-added syntaxes win.
    pub fn by_path(&self, path: &str) -> Option<SyntaxId> {
        let path = path.replace('\\', "/");
        let syntaxes = self.set.syntaxes();
        syntaxes
            .iter()
            .rposition(|s| s.path.as_deref().map(|p| p.replace('\\', "/")) == Some(path.clone()))
            .or_else(|| {
                // a bare file name matches the end of a path
                syntaxes.iter().rposition(|s| {
                    s.path.as_deref().is_some_and(|p| {
                        p.replace('\\', "/").rsplit('/').next() == Some(path.as_str())
                    })
                })
            })
            .map(SyntaxId)
    }

    /// All syntax ids, in registration order (hidden ones included).
    pub fn ids(&self) -> impl Iterator<Item = SyntaxId> + '_ {
        (0..self.set.syntaxes().len()).map(SyntaxId)
    }
}
