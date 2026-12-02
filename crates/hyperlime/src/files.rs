//! Folder access for the sidebar and Goto Anything.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ignore::gitignore::{Gitignore, GitignoreBuilder};
use ignore::{Match, WalkBuilder};

/// One entry of a directory listing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirEntryInfo {
    /// File or folder name.
    pub name: String,
    /// Full path.
    pub path: PathBuf,
    /// True for folders (symlinks to folders count).
    pub is_dir: bool,
}

/// Default `folder_exclude_patterns`.
const DEFAULT_FOLDERS: &[&str] = &[".svn", ".git", ".hg", "CVS", ".Trash", ".Trash-*"];
/// Default `file_exclude_patterns`.
const DEFAULT_FILES: &[&str] = &[
    "*.pyc",
    "*.pyo",
    "*.exe",
    "*.dll",
    "*.obj",
    "*.o",
    "*.a",
    "*.lib",
    "*.so",
    "*.dylib",
    "*.ncb",
    "*.sdf",
    "*.suo",
    "*.pdb",
    "*.idb",
    ".DS_Store",
    ".directory",
    "desktop.ini",
    "*.class",
    "*.psd",
    "*.db",
    "*.sublime-workspace",
];
/// Default `binary_file_patterns`.
const DEFAULT_BINARY: &[&str] = &[
    "*.jpg", "*.jpeg", "*.png", "*.gif", "*.ttf", "*.tga", "*.dds", "*.ico", "*.eot", "*.pdf",
    "*.swf", "*.jar", "*.zip",
];

/// Which files the sidebar, Goto Anything and find in files skip: Sublime's
/// `folder_exclude_patterns`, `file_exclude_patterns` and
/// `binary_file_patterns`, plus Hyperlime's `sidebar_respect_gitignore`.
#[derive(Clone, Debug)]
pub struct FileFilter {
    /// Folder name globs (hidden everywhere).
    pub folders: Vec<String>,
    /// File name globs (hidden everywhere).
    pub files: Vec<String>,
    /// File name globs hidden from Goto Anything and find in files only.
    pub binary: Vec<String>,
    /// Hide gitignored entries in the sidebar.
    pub respect_gitignore: bool,
}

impl Default for FileFilter {
    fn default() -> Self {
        let own = |l: &[&str]| l.iter().map(|s| (*s).to_string()).collect();
        Self {
            folders: own(DEFAULT_FOLDERS),
            files: own(DEFAULT_FILES),
            binary: own(DEFAULT_BINARY),
            respect_gitignore: true,
        }
    }
}

impl FileFilter {
    /// Reads the settings (missing keys fall back to Sublime's defaults).
    pub fn from_settings(vs: &hl_settings::ViewSettings) -> Self {
        let list = |key: &str, default: &[&str]| -> Vec<String> {
            match vs.get(key) {
                Some(serde_json::Value::Array(a)) => a
                    .iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect(),
                _ => default.iter().map(|s| (*s).to_string()).collect(),
            }
        };
        Self {
            folders: list("folder_exclude_patterns", DEFAULT_FOLDERS),
            files: list("file_exclude_patterns", DEFAULT_FILES),
            binary: list("binary_file_patterns", DEFAULT_BINARY),
            respect_gitignore: vs.get_bool("sidebar_respect_gitignore", true),
        }
    }

    /// This filter plus a project folder's own patterns (`binary` also
    /// takes the folder's `index_exclude_patterns`).
    pub fn extended<'a>(
        &self,
        folders: &[String],
        files: &[String],
        binary: impl IntoIterator<Item = &'a String>,
    ) -> FileFilter {
        let mut f = self.clone();
        f.folders.extend(folders.iter().cloned());
        f.files.extend(files.iter().cloned());
        f.binary.extend(binary.into_iter().cloned());
        f
    }

    fn matcher(patterns: impl IntoIterator<Item = String>) -> Gitignore {
        let mut b = GitignoreBuilder::new("");
        for p in patterns {
            // A bad pattern only loses itself.
            let _ = b.add_line(None, &p);
        }
        b.build().unwrap_or_else(|_| Gitignore::empty())
    }

    fn name_matchers(&self) -> NameMatchers {
        NameMatchers {
            folders: Self::matcher(self.folders.iter().map(|p| format!("{p}/"))),
            files: Self::matcher(self.files.iter().cloned()),
            binary: Self::matcher(self.binary.iter().cloned()),
        }
    }

    /// True if [`list_files`] over `root` would list `path` (a file below
    /// `root`): no hidden component, no excluded folder on the way, the
    /// file name not excluded or binary, and no `.gitignore` ignoring it or
    /// a folder above it. For single paths reported by a file watcher.
    pub fn lists(&self, root: &Path, path: &Path) -> bool {
        let Ok(rel) = path.strip_prefix(root) else {
            return false;
        };
        let names = self.name_matchers();
        let comps: Vec<String> = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        let Some((file, dirs)) = comps.split_last() else {
            return false;
        };
        let mut dir = root.to_path_buf();
        for d in dirs {
            dir.push(d);
            if d.starts_with('.') || names.hidden(d, true) {
                return false;
            }
            // `list_files` always honours .gitignore (whatever the
            // sidebar's `sidebar_respect_gitignore` says).
            let stack = gitignore_stack(dir.parent().unwrap_or(root), root);
            if gitignored(&stack, &dir, true) {
                return false;
            }
        }
        if file.starts_with('.') || names.hidden(file, false) || names.binary(file) {
            return false;
        }
        let stack = gitignore_stack(path.parent().unwrap_or(root), root);
        !gitignored(&stack, path, false)
    }

    /// The patterns as "Where" exclude tokens for find in files
    /// (`folder/` for folders, plain globs for files), binary included.
    pub fn exclude_tokens(&self) -> Vec<String> {
        self.folders
            .iter()
            .map(|p| format!("{}/", p.trim_end_matches('/')))
            .chain(self.files.iter().cloned())
            .chain(self.binary.iter().cloned())
            .collect()
    }
}

struct NameMatchers {
    folders: Gitignore,
    files: Gitignore,
    binary: Gitignore,
}

impl NameMatchers {
    fn hidden(&self, name: &str, is_dir: bool) -> bool {
        let p = Path::new(name);
        if is_dir {
            self.folders.matched(p, true).is_ignore()
        } else {
            self.files.matched(p, false).is_ignore()
        }
    }

    fn binary(&self, name: &str) -> bool {
        self.binary.matched(Path::new(name), false).is_ignore()
    }
}

/// The `.gitignore` matchers that apply below `dir`: one per ancestor from
/// the repository root (the first ancestor holding a `.git` entry, else
/// `root`) down to `dir`, outermost first.
fn gitignore_stack(dir: &Path, root: &Path) -> Vec<Gitignore> {
    let mut levels: Vec<&Path> = Vec::new();
    for a in dir.ancestors() {
        levels.push(a);
        if a.join(".git").exists() || a == root {
            break;
        }
    }
    levels.reverse();
    levels
        .into_iter()
        .map(|d| Gitignore::new(d.join(".gitignore")).0)
        .collect()
}

/// True if the innermost `.gitignore` that has an opinion ignores `path`.
fn gitignored(stack: &[Gitignore], path: &Path, is_dir: bool) -> bool {
    for g in stack.iter().rev() {
        match g.matched(path, is_dir) {
            Match::None => {}
            m => return m.is_ignore(),
        }
    }
    false
}

/// The visible entries of `dir` (a folder at or below the sidebar folder
/// `root`): folders first, then files, each group sorted case-insensitively
/// by name. Applies the filter's exclude patterns and, when enabled,
/// `.gitignore`.
pub fn read_dir_sorted(
    dir: &Path,
    root: &Path,
    filter: &FileFilter,
) -> io::Result<Vec<DirEntryInfo>> {
    let names = filter.name_matchers();
    let stack = if filter.respect_gitignore {
        gitignore_stack(dir, root)
    } else {
        Vec::new()
    };
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir)? {
        let Ok(e) = e else { continue };
        let name = e.file_name().to_string_lossy().into_owned();
        let path = e.path();
        let is_dir = path.is_dir();
        if names.hidden(&name, is_dir) || gitignored(&stack, &path, is_dir) {
            continue;
        }
        out.push(DirEntryInfo { name, path, is_dir });
    }
    out.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.name.cmp(&b.name))
    });
    Ok(out)
}

/// Every file below `roots` (respecting `.gitignore`, skipping hidden
/// files and the filter's folder, file and binary patterns), sorted by path,
/// at most `cap` of them.
pub fn list_files(roots: &[PathBuf], cap: usize, filter: &FileFilter) -> Vec<PathBuf> {
    let names = Arc::new(filter.name_matchers());
    let mut out = Vec::new();
    'roots: for root in roots {
        let mut files: Vec<PathBuf> = Vec::new();
        let n = names.clone();
        let walk = WalkBuilder::new(root)
            .require_git(false)
            .filter_entry(move |e| {
                let name = e.file_name().to_string_lossy();
                let is_dir = e.file_type().is_some_and(|t| t.is_dir());
                e.depth() == 0 || !(n.hidden(&name, is_dir) || (!is_dir && n.binary(&name)))
            })
            .build();
        for e in walk {
            let Ok(e) = e else { continue };
            if e.file_type().is_some_and(|t| t.is_file()) {
                files.push(e.into_path());
                if out.len() + files.len() >= cap {
                    out.append(&mut files);
                    break 'roots;
                }
            }
        }
        files.sort();
        out.append(&mut files);
    }
    out.truncate(cap);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn touch(root: &Path, rels: &[&str]) {
        for r in rels {
            let p = root.join(r);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, "").unwrap();
        }
    }

    fn names(l: Vec<DirEntryInfo>) -> Vec<String> {
        l.into_iter().map(|e| e.name).collect()
    }

    fn no_git() -> FileFilter {
        FileFilter {
            respect_gitignore: false,
            ..FileFilter::default()
        }
    }

    #[test]
    fn dir_listing_folders_first_case_insensitive() {
        let t = tempfile::tempdir().unwrap();
        for d in ["beta", "Alpha"] {
            std::fs::create_dir(t.path().join(d)).unwrap();
        }
        for f in ["zed.txt", "Apple.txt", "banana.txt", ".DS_Store"] {
            std::fs::write(t.path().join(f), "").unwrap();
        }
        std::fs::create_dir(t.path().join(".git")).unwrap();
        let names: Vec<_> = read_dir_sorted(t.path(), t.path(), &FileFilter::default())
            .unwrap()
            .into_iter()
            .map(|e| (e.name, e.is_dir))
            .collect();
        assert_eq!(
            names,
            [
                ("Alpha".to_string(), true),
                ("beta".to_string(), true),
                ("Apple.txt".to_string(), false),
                ("banana.txt".to_string(), false),
                ("zed.txt".to_string(), false),
            ]
        );
    }

    #[test]
    fn file_walk_respects_gitignore_and_cap() {
        let t = tempfile::tempdir().unwrap();
        std::fs::create_dir(t.path().join("sub")).unwrap();
        std::fs::write(t.path().join(".gitignore"), "ignored.txt\n").unwrap();
        for f in ["a.txt", "ignored.txt", "sub/b.txt", "sub/c.txt"] {
            std::fs::write(t.path().join(f), "").unwrap();
        }
        let f = FileFilter::default();
        let all = list_files(&[t.path().to_path_buf()], 100, &f);
        let rel: Vec<_> = all
            .iter()
            .map(|p| {
                // Compare with `/` separators on every platform.
                p.strip_prefix(t.path())
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect();
        assert_eq!(rel, ["a.txt", "sub/b.txt", "sub/c.txt"]);
        assert_eq!(list_files(&[t.path().to_path_buf()], 2, &f).len(), 2);
    }

    #[test]
    fn sidebar_applies_exclude_patterns() {
        let t = tempfile::tempdir().unwrap();
        touch(
            t.path(),
            &[
                "a.rs",
                "b.pyc",
                "c.sublime-workspace",
                "d.db",
                ".Trash-1000/x",
                "CVS/y",
                ".hg/z",
                "keep/k.rs",
                ".hidden",
            ],
        );
        let l = names(read_dir_sorted(t.path(), t.path(), &no_git()).unwrap());
        assert_eq!(l, ["keep", ".hidden", "a.rs"]);
        // Custom patterns replace the defaults.
        let f = FileFilter {
            folders: vec!["keep".into()],
            files: vec!["*.rs".into()],
            ..no_git()
        };
        let l = names(read_dir_sorted(t.path(), t.path(), &f).unwrap());
        assert!(!l.contains(&"keep".to_string()) && !l.contains(&"a.rs".to_string()));
        assert!(l.contains(&"CVS".to_string()) && l.contains(&"b.pyc".to_string()));
    }

    #[test]
    fn sidebar_hides_gitignored_entries() {
        let t = tempfile::tempdir().unwrap();
        std::fs::create_dir(t.path().join(".git")).unwrap();
        std::fs::write(t.path().join(".gitignore"), "/target\n*.log\n!keep.log\n").unwrap();
        touch(
            t.path(),
            &[
                "target/x",
                "a.rs",
                "b.log",
                "keep.log",
                "sub/c.log",
                "sub/d.rs",
            ],
        );
        let f = FileFilter::default();
        let root = read_dir_sorted(t.path(), t.path(), &f).unwrap();
        assert_eq!(names(root), ["sub", ".gitignore", "a.rs", "keep.log"]);
        let sub = read_dir_sorted(&t.path().join("sub"), t.path(), &f).unwrap();
        assert_eq!(names(sub), ["d.rs"]);
        let root = names(read_dir_sorted(t.path(), t.path(), &no_git()).unwrap());
        assert!(root.contains(&"target".to_string()));
    }

    #[test]
    fn goto_walk_skips_excluded_and_binary() {
        let t = tempfile::tempdir().unwrap();
        touch(
            t.path(),
            &[
                "a.rs",
                "b.pyc",
                "img.png",
                "CVS/c.rs",
                "sub/d.rs",
                "sub/e.jpg",
            ],
        );
        let all = list_files(&[t.path().to_path_buf()], 100, &FileFilter::default());
        let rel: Vec<_> = all
            .iter()
            .map(|p| {
                p.strip_prefix(t.path())
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect();
        assert_eq!(rel, ["a.rs", "sub/d.rs"]);
    }

    #[test]
    fn exclude_tokens_cover_all_pattern_lists() {
        let t = FileFilter::default().exclude_tokens();
        assert!(t.contains(&".git/".to_string()));
        assert!(t.contains(&"*.pyc".to_string()));
        assert!(t.contains(&"*.png".to_string()));
    }
}
