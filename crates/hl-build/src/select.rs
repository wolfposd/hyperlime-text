//! Choosing a build system for the current file.
//!
//! A candidate applies when all of its constraints hold:
//!
//! * `selector` — the current syntax scope matches the selector. The app
//!   provides the scope-selector test as a callback ([`ScopeMatcher`]); with
//!   no scope there is no match.
//! * `file_patterns` — the current file matches at least one glob, either
//!   against its file name (`*.py`) or, for patterns containing `/`, against
//!   its full path (relative patterns also match at any depth).
//! * `keyfiles` — one of the keyfiles (globs matched against names) exists in
//!   the current file's directory or any ancestor.
//!
//! [`select_build_system`] returns the first candidate, in the order given,
//! that applies; a system with none of the three constraints matches
//! everything. Callers should order candidates from most to least specific.

use crate::system::BuildSystem;
use globset::{GlobBuilder, GlobMatcher};
use std::path::{Path, PathBuf};

/// Callback deciding whether a scope selector matches a scope: called as
/// `scope_matches(selector, scope)` and expected to return whether `scope`
/// (e.g. `"source.rust meta.function"`) matches `selector` (e.g.
/// `"source.rust"`).
pub type ScopeMatcher<'a> = dyn Fn(&str, &str) -> bool + 'a;

/// Picks the build system for the current file.
///
/// `candidates` are tried in order and the first one whose `selector`,
/// `file_patterns` and `keyfiles` all match is returned. `file` is the active
/// file and `scope` its syntax scope (e.g. `"source.rust"`); both may be
/// `None`. Returns `None` when nothing applies.
pub fn select_build_system<'a>(
    candidates: &'a [BuildSystem],
    file: Option<&Path>,
    scope: Option<&str>,
    scope_matches: &ScopeMatcher<'_>,
) -> Option<&'a BuildSystem> {
    candidates
        .iter()
        .find(|c| c.matches(file, scope, scope_matches))
}

impl BuildSystem {
    /// Whether this build system applies to `file` with syntax `scope`.
    /// See the module documentation for the rules.
    pub fn matches(
        &self,
        file: Option<&Path>,
        scope: Option<&str>,
        scope_matches: &ScopeMatcher<'_>,
    ) -> bool {
        if let Some(selector) = &self.selector {
            match scope {
                Some(s) if scope_matches(selector, s) => {}
                _ => return false,
            }
        }
        if !self.file_patterns.is_empty() {
            match file {
                Some(f) if matches_file_patterns(&self.file_patterns, f) => {}
                _ => return false,
            }
        }
        if !self.keyfiles.is_empty() {
            match file {
                Some(f) if keyfile_present(&self.keyfiles, f) => {}
                _ => return false,
            }
        }
        true
    }

    /// The folder to run in when the system names `keyfiles` but no
    /// `working_dir`: the outermost folder with a keyfile from `file` up to
    /// `folder` (the opened folder), so a project of several modules is built
    /// as a whole. If there is none, the nearest one above `folder`.
    pub fn keyfile_dir(&self, file: &Path, folder: Option<&Path>) -> Option<PathBuf> {
        let matchers = matchers(&self.keyfiles);
        let mut inside = None;
        for dir in file.ancestors().skip(1) {
            let is_inside = folder.is_some_and(|f| dir.starts_with(f));
            if !is_inside && inside.is_some() {
                break;
            }
            if has_match(&matchers, dir) {
                if !is_inside {
                    return Some(dir.to_path_buf());
                }
                inside = Some(dir.to_path_buf());
            }
        }
        inside
    }
}

/// Compiles one glob. `*` does not cross `/`.
fn matcher(pattern: &str) -> Option<GlobMatcher> {
    GlobBuilder::new(pattern)
        .literal_separator(true)
        .build()
        .ok()
        .map(|g| g.compile_matcher())
}

/// Matches `file` against the `file_patterns` globs.
fn matches_file_patterns(patterns: &[String], file: &Path) -> bool {
    let name = file.file_name().map(|n| n.to_string_lossy().into_owned());
    let full = file.to_string_lossy().replace('\\', "/");
    patterns.iter().any(|p| {
        let Some(m) = matcher(p) else {
            return false;
        };
        if let Some(n) = &name
            && m.is_match(n.as_str())
        {
            return true;
        }
        if p.contains('/') {
            if m.is_match(&full) {
                return true;
            }
            if !p.starts_with('/')
                && let Some(deep) = matcher(&format!("**/{p}"))
                && deep.is_match(&full)
            {
                return true;
            }
        }
        false
    })
}

/// Whether any keyfile glob matches a name in `file`'s directory or any
/// ancestor directory.
fn keyfile_present(keyfiles: &[String], file: &Path) -> bool {
    let matchers = matchers(keyfiles);
    file.ancestors().skip(1).any(|d| has_match(&matchers, d))
}

/// Compiles the globs, leaving out invalid ones.
fn matchers(patterns: &[String]) -> Vec<GlobMatcher> {
    patterns.iter().filter_map(|k| matcher(k)).collect()
}

/// Whether a name in `dir` matches one of `matchers`.
fn has_match(matchers: &[GlobMatcher], dir: &Path) -> bool {
    if matchers.is_empty() {
        return false;
    }
    std::fs::read_dir(dir).is_ok_and(|entries| {
        entries.filter_map(|e| e.ok()).any(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            matchers.iter().any(|m| m.is_match(&*name))
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn system(value: serde_json::Value) -> BuildSystem {
        BuildSystem::from_value(&value).unwrap()
    }

    /// A simple scope matcher: a selector matches a space-separated scope
    /// token when they are equal or one is a dot-prefix of the other.
    fn scope_matches(selector: &str, scope: &str) -> bool {
        scope.split(' ').any(|tok| {
            tok == selector
                || tok.starts_with(&format!("{selector}."))
                || selector.starts_with(&format!("{tok}."))
        })
    }

    fn matches(sel: &str, scope: &str) -> bool {
        scope_matches(sel, scope)
    }

    #[test]
    fn selector_decides() {
        let rust = system(json!({ "name": "Rust", "selector": "source.rust" }));
        let py = system(json!({ "name": "Python", "selector": "source.python" }));
        let all = [rust.clone(), py.clone()];
        let sel = |s: &str, c: &str| matches(s, c);

        let picked = select_build_system(&all, None, Some("source.rust"), &sel);
        assert_eq!(picked.unwrap().name.as_deref(), Some("Rust"));
        let picked = select_build_system(&all, None, Some("source.python.embedded"), &sel);
        assert_eq!(picked.unwrap().name.as_deref(), Some("Python"));
        // No scope: a selector-constrained system cannot match.
        assert!(select_build_system(&all, None, None, &sel).is_none());
        // Unknown scope: no match either.
        assert!(select_build_system(&all, None, Some("text.plain"), &sel).is_none());
    }

    #[test]
    fn file_patterns_match_name_and_path() {
        let sys = system(json!({ "file_patterns": ["*.py", "src/*.rs"] }));
        let sel = |_: &str, _: &str| false;
        assert!(sys.matches(Some(Path::new("/a/b/c/script.py")), None, &sel));
        assert!(!sys.matches(Some(Path::new("/a/b/c/main.rs")), None, &sel));
        assert!(sys.matches(Some(Path::new("/proj/src/main.rs")), None, &sel));
        // Relative path patterns match at any depth:
        assert!(sys.matches(Some(Path::new("/proj/nested/src/main.rs")), None, &sel));
        // No file: no match.
        assert!(!sys.matches(None, None, &sel));
    }

    #[test]
    fn keyfiles_look_up_the_hierarchy() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("Makefile"), "all:").unwrap();
        let src = root.join("src");
        std::fs::create_dir(&src).unwrap();
        let file = src.join("main.c");
        std::fs::write(&file, "int main(void){}").unwrap();

        let make = system(json!({ "keyfiles": ["Makefile", "*.mk"] }));
        let other = system(json!({ "keyfiles": ["Justfile"] }));
        let sel = |_: &str, _: &str| false;
        assert!(make.matches(Some(&file), None, &sel));
        assert!(!other.matches(Some(&file), None, &sel));
        // Outside the project tree nothing matches:
        assert!(!make.matches(Some(Path::new("/tmp/lonely.c")), None, &sel));
        // No file: keyfiles cannot be checked.
        assert!(!make.matches(None, None, &sel));
    }

    #[test]
    fn keyfile_dir_is_the_whole_project_inside_the_opened_folder() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let src = root.join("shop/core/src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(root.join("shop/pom.xml"), "").unwrap();
        std::fs::write(root.join("shop/core/pom.xml"), "").unwrap();
        let file = src.join("App.java");
        let maven = system(json!({ "keyfiles": ["pom.xml"] }));
        let at = |folder: &Path| maven.keyfile_dir(&file, Some(folder));
        // The folder above the project, the project, one module, its sources.
        assert_eq!(at(root), Some(root.join("shop")));
        assert_eq!(at(&root.join("shop")), Some(root.join("shop")));
        assert_eq!(at(&root.join("shop/core")), Some(root.join("shop/core")));
        assert_eq!(at(&src), Some(root.join("shop/core")));
        let none = system(json!({}));
        assert_eq!(none.keyfile_dir(&file, Some(root)), None);
    }

    #[test]
    fn constraints_combine_with_and_first_match_wins() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("run.py");
        std::fs::write(&file, "print(1)").unwrap();
        std::fs::write(dir.path().join("Makefile"), "all:").unwrap();

        let generic = system(json!({ "name": "Generic" }));
        let py_make = system(json!({
            "name": "Py+Make",
            "selector": "source.python",
            "file_patterns": ["*.py"],
            "keyfiles": ["Makefile"],
        }));
        let candidates = vec![py_make.clone(), generic.clone()];
        let sel = |s: &str, c: &str| matches(s, c);

        // All three constraints hold for run.py in a python scope:
        let picked = select_build_system(&candidates, Some(&file), Some("source.python"), &sel);
        assert_eq!(picked.unwrap().name.as_deref(), Some("Py+Make"));
        // The selector fails, so the generic fallback wins:
        let picked = select_build_system(&candidates, Some(&file), Some("text.plain"), &sel);
        assert_eq!(picked.unwrap().name.as_deref(), Some("Generic"));
        // No scope at all: still the generic one.
        let picked = select_build_system(&candidates, Some(&file), None, &sel);
        assert_eq!(picked.unwrap().name.as_deref(), Some("Generic"));

        // A system with no constraints matches anything, even without a file.
        assert!(generic.matches(None, None, &sel));
        assert_eq!(
            select_build_system(&[generic], None, None, &sel).map(|s| s.name.clone()),
            Some(Some("Generic".to_owned()))
        );
    }
}
