//! The syntax registry.

use std::fmt;
use std::path::Path;
use std::sync::Arc;

use syntect::parsing::{Scope, SyntaxDefinition, SyntaxReference, SyntaxSet};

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

fn parse_def(yaml: &str, path_hint: &str) -> Result<SyntaxDefinition> {
    let stem = Path::new(path_hint)
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty());
    SyntaxDefinition::load_from_str(yaml, true, stem).map_err(|e| Error::Syntax(e.to_string()))
}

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

    /// The bundled default syntaxes (derived from the permissively licensed
    /// sublimehq/Packages, as packaged by syntect), including Plain Text.
    pub fn with_defaults() -> Syntaxes {
        let set = SyntaxSet::load_defaults_newlines();
        let mut prefs = fallbacks();
        prefs.extend(
            set.metadata()
                .scoped_metadata
                .iter()
                .map(PrefSet::from_syntect),
        );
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
        let def = parse_def(yaml, path_hint)?;
        let mut builder = if Arc::strong_count(&self.set) == 1 {
            let old = std::mem::replace(&mut self.set, Arc::new(SyntaxSet::new()));
            match Arc::try_unwrap(old) {
                Ok(set) => set.into_builder(),
                Err(_) => unreachable!("strong count was checked"),
            }
        } else {
            // Highlighters still share the old set: rebuild a private one.
            let mut b = if self.defaults {
                SyntaxSet::load_defaults_newlines().into_builder()
            } else {
                plain_text_set().into_builder()
            };
            for (y, h) in &self.extras {
                b.add(parse_def(y, h)?);
            }
            b
        };
        builder.add(def);
        let id = SyntaxId(builder.syntaxes().len() - 1);
        self.set = Arc::new(builder.build());
        self.extras.push((yaml.to_owned(), path_hint.to_owned()));
        Ok(id)
    }

    /// Adds many `.sublime-syntax` definitions (`(yaml, path_hint)`) at once,
    /// building the set a single time. Definitions that fail to parse are
    /// skipped and returned with their error (path hint, message).
    pub fn add_sublime_syntaxes(&mut self, items: &[(String, String)]) -> Vec<(String, String)> {
        let mut errors = Vec::new();
        let mut defs = Vec::new();
        for (yaml, hint) in items {
            match parse_def(yaml, hint) {
                Ok(d) => defs.push((d, yaml, hint)),
                Err(e) => errors.push((hint.clone(), e.to_string())),
            }
        }
        if defs.is_empty() {
            return errors;
        }
        let mut builder = if Arc::strong_count(&self.set) == 1 {
            let old = std::mem::replace(&mut self.set, Arc::new(SyntaxSet::new()));
            match Arc::try_unwrap(old) {
                Ok(set) => set.into_builder(),
                Err(_) => unreachable!("strong count was checked"),
            }
        } else {
            let mut b = if self.defaults {
                SyntaxSet::load_defaults_newlines().into_builder()
            } else {
                plain_text_set().into_builder()
            };
            for (y, h) in &self.extras {
                if let Ok(d) = parse_def(y, h) {
                    b.add(d);
                }
            }
            b
        };
        for (d, yaml, hint) in defs {
            builder.add(d);
            self.extras.push((yaml.clone(), hint.clone()));
        }
        self.set = Arc::new(builder.build());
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
        let n = self.set.syntaxes().len();
        let base = n - self.extras.len();
        if id.0 >= base && id.0 < n {
            return self.extras[id.0 - base].1.clone();
        }
        let name = self.name(id);
        let cand = format!("Packages/{name}/{name}.sublime-syntax");
        match self.set.find_syntax_by_path(&cand) {
            Some(r) if std::ptr::eq(r, self.reference(id)) => cand,
            _ => String::new(),
        }
    }

    /// Looks a syntax up by its packages path, e.g.
    /// `Packages/Rust/Rust.sublime-syntax` (a bare file name matches the
    /// end of a path). Later-added syntaxes win.
    pub fn by_path(&self, path: &str) -> Option<SyntaxId> {
        let path = path.replace('\\', "/");
        self.set
            .find_syntax_by_path(&path)
            .and_then(|r| self.id_of(r))
            .or_else(|| {
                // Syntaxes added through add_sublime_syntax are not in the
                // set's path index: match their hint (also by file name).
                let n = self.set.syntaxes().len();
                let base = n - self.extras.len();
                self.extras
                    .iter()
                    .enumerate()
                    .rev()
                    .find(|(_, (_, hint))| {
                        hint.replace('\\', "/") == path
                            || hint.replace('\\', "/").rsplit('/').next() == Some(path.as_str())
                    })
                    .map(|(i, _)| SyntaxId(base + i))
            })
    }

    /// All syntax ids, in registration order (hidden ones included).
    pub fn ids(&self) -> impl Iterator<Item = SyntaxId> + '_ {
        (0..self.set.syntaxes().len()).map(SyntaxId)
    }
}
