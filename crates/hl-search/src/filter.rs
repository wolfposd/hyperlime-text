//! Sublime's "Where" filter for Find in Files.
//!
//! A filter is a comma-separated list of tokens:
//!
//! * `*.rs`, `Makefile` – a glob without `/` matches a file **name**.
//! * `src/*.rs`, `/abs/dir`, `**/gen/*.js` – a glob with `/` matches the
//!   **path**, and also anything below a matching directory. Relative path
//!   globs may match at any depth; `*` does not cross `/`, `**` does.
//! * `target/`, `-node_modules/` – a trailing `/` matches a **directory**
//!   anywhere on the path.
//! * a leading `-` excludes: `-*.min.js, -target/`.
//! * `<open files>`, `<open folders>`, `<project folders>` (and any other
//!   `<...>`) are *special* tokens the caller resolves (they are collected in
//!   [`WhereFilter::specials`] and otherwise ignored here).
//!
//! Relative patterns are matched against the path **relative to the search
//! root** the file was found under (forward slashes), so a project that lives
//! inside a directory called `target` is unaffected by `-target/`. Patterns
//! starting with `/` are matched against the absolute path.
//!
//! A file passes if it matches no exclude and, when there is at least one
//! include, matches at least one include.

use std::path::Path;

use globset::{Glob, GlobBuilder, GlobMatcher};

/// A `<...>` token the caller must resolve.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Special {
    /// `<open files>`
    OpenFiles,
    /// `<open folders>`
    OpenFolders,
    /// `<project folders>`
    ProjectFolders,
    /// Any other `<name>`.
    Other(String),
}

#[derive(Clone, Debug)]
enum Kind {
    /// Matches the file name only.
    Name,
    /// Matches the path or any ancestor.
    Path,
    /// Matches any ancestor directory (not the file itself).
    Dir,
}

#[derive(Clone, Debug)]
struct Matcher {
    kind: Kind,
    absolute: bool,
    glob: GlobMatcher,
}

impl Matcher {
    fn new(token: &str) -> Option<Matcher> {
        // Glob patterns and globset's candidate normalization use `/` on
        // every platform, so convert Windows separators in the token.
        #[cfg(not(unix))]
        let token: &str = &token.replace('\\', "/");
        let (body, dir) = match token.strip_suffix('/') {
            Some(b) if !b.is_empty() => (b, true),
            _ => (token, false),
        };
        // Absolute on the host platform: `/...` everywhere, plus `C:\...`,
        // `C:/...` and UNC paths on Windows.
        let absolute = body.starts_with('/') || Path::new(body).is_absolute();
        let has_slash = body.contains('/');
        let (kind, pattern) = if dir || has_slash {
            let abs = absolute || body.starts_with("**");
            let body = body.strip_prefix("./").unwrap_or(body);
            let p = if abs {
                body.to_string()
            } else {
                format!("**/{body}")
            };
            (if dir { Kind::Dir } else { Kind::Path }, p)
        } else {
            (Kind::Name, body.to_string())
        };
        let glob = GlobBuilder::new(&pattern)
            .literal_separator(true)
            .build()
            .or_else(|_| Glob::new(&globset::escape(&pattern)))
            .ok()?
            .compile_matcher();
        Some(Matcher {
            kind,
            absolute,
            glob,
        })
    }

    /// The path the glob is tested against.
    fn subject<'a>(&self, path: &'a Path, root: &Path) -> &'a Path {
        if self.absolute {
            return path;
        }
        match path.strip_prefix(root) {
            Ok(rel) if !rel.as_os_str().is_empty() => rel,
            // The root is the file itself (or unrelated): use the bare name.
            _ => path.file_name().map_or(path, Path::new),
        }
    }

    fn matches_file(&self, path: &Path, root: &Path) -> bool {
        let p = self.subject(path, root);
        match self.kind {
            Kind::Name => path
                .file_name()
                .is_some_and(|n| self.glob.is_match(Path::new(n))),
            Kind::Path => p.ancestors().any(|a| self.glob.is_match(a)),
            Kind::Dir => p.ancestors().skip(1).any(|a| self.glob.is_match(a)),
        }
    }

    fn matches_dir(&self, path: &Path, root: &Path) -> bool {
        match self.kind {
            Kind::Name => false,
            Kind::Path | Kind::Dir => self
                .subject(path, root)
                .ancestors()
                .any(|a| self.glob.is_match(a)),
        }
    }
}

/// A parsed "Where" filter.
#[derive(Clone, Debug, Default)]
pub struct WhereFilter {
    includes: Vec<Matcher>,
    excludes: Vec<Matcher>,
    /// `<...>` tokens as `(token, excluded)`, for the caller to resolve.
    pub specials: Vec<(Special, bool)>,
}

impl WhereFilter {
    /// Parse a "Where" string. Never fails; unusable tokens are dropped.
    pub fn parse(s: &str) -> WhereFilter {
        let mut f = WhereFilter::default();
        for tok in s.split(',').map(str::trim).filter(|t| !t.is_empty()) {
            let (exclude, tok) = match tok.strip_prefix('-') {
                Some(rest) if !rest.is_empty() => (true, rest.trim_start()),
                _ => (false, tok),
            };
            if let Some(inner) = tok.strip_prefix('<').and_then(|t| t.strip_suffix('>')) {
                let sp = match inner.trim().to_ascii_lowercase().as_str() {
                    "open files" => Special::OpenFiles,
                    "open folders" => Special::OpenFolders,
                    "project folders" => Special::ProjectFolders,
                    other => Special::Other(other.to_string()),
                };
                f.specials.push((sp, exclude));
                continue;
            }
            if let Some(m) = Matcher::new(tok) {
                if exclude {
                    f.excludes.push(m);
                } else {
                    f.includes.push(m);
                }
            }
        }
        f
    }

    /// Add exclude tokens (same syntax as after a leading `-`, for example
    /// `*.pyc` or `.git/`), e.g. from `file_exclude_patterns`.
    pub fn add_excludes<'a>(&mut self, tokens: impl IntoIterator<Item = &'a str>) {
        self.excludes
            .extend(tokens.into_iter().filter_map(|t| Matcher::new(t.trim())));
    }

    /// True if the file at `path`, found under search root `root`, passes the filter.
    pub fn allows_file(&self, path: &Path, root: &Path) -> bool {
        !self.excludes.iter().any(|m| m.matches_file(path, root))
            && (self.includes.is_empty()
                || self.includes.iter().any(|m| m.matches_file(path, root)))
    }

    /// True if the directory at `path` (under `root`) is excluded, so the walk can prune it.
    pub fn excludes_dir(&self, path: &Path, root: &Path) -> bool {
        self.excludes.iter().any(|m| m.matches_dir(path, root))
    }

    /// True if there are no include or exclude patterns.
    pub fn is_empty(&self) -> bool {
        self.includes.is_empty() && self.excludes.is_empty()
    }
}
