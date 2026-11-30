//! Folder access for the sidebar and Goto Anything.

use std::io;
use std::path::{Path, PathBuf};

use ignore::WalkBuilder;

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

/// Names never shown in the sidebar.
const HIDDEN: &[&str] = &[".git", ".DS_Store", ".hg", ".svn"];

/// The entries of `dir`: folders first, then files, each group sorted
/// case-insensitively by name.
pub fn read_dir_sorted(dir: &Path) -> io::Result<Vec<DirEntryInfo>> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir)? {
        let Ok(e) = e else { continue };
        let name = e.file_name().to_string_lossy().into_owned();
        if HIDDEN.contains(&name.as_str()) {
            continue;
        }
        let path = e.path();
        let is_dir = path.is_dir();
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
/// files), sorted by path, at most `cap` of them.
pub fn list_files(roots: &[PathBuf], cap: usize) -> Vec<PathBuf> {
    let mut out = Vec::new();
    'roots: for root in roots {
        let mut files: Vec<PathBuf> = Vec::new();
        for e in WalkBuilder::new(root).require_git(false).build() {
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
        let names: Vec<_> = read_dir_sorted(t.path())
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
        let all = list_files(&[t.path().to_path_buf()], 100);
        let rel: Vec<_> = all
            .iter()
            .map(|p| {
                p.strip_prefix(t.path())
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert_eq!(rel, ["a.txt", "sub/b.txt", "sub/c.txt"]);
        assert_eq!(list_files(&[t.path().to_path_buf()], 2).len(), 2);
    }
}
