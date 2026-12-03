//! Watches a window's folders so the sidebar shows files created, deleted
//! or renamed on disk: by the editor itself (Save As, a build), a terminal or
//! git. The watcher only collects the folders whose listing may have changed
//! and wakes the event loop; the shell re-reads those of them it shows.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use notify::{EventKind, RecursiveMode, Watcher as _};

/// The wake-up callback of the event loop.
pub type Wake = Arc<dyn Fn() + Send + Sync>;

/// A recursive watch of some folders.
pub struct FolderWatch {
    roots: Vec<PathBuf>,
    changed: Arc<Mutex<HashSet<PathBuf>>>,
    _watcher: notify::RecommendedWatcher,
}

impl std::fmt::Debug for FolderWatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FolderWatch")
            .field("roots", &self.roots)
            .finish_non_exhaustive()
    }
}

impl FolderWatch {
    /// Watches `roots` recursively, calling `wake` after each batch of
    /// changes. `None` (logged) if the platform's watcher fails.
    pub fn new(roots: &[PathBuf], wake: Option<Wake>) -> Option<Self> {
        let changed: Arc<Mutex<HashSet<PathBuf>>> = Arc::default();
        // Events may name paths through the canonical form of a root
        // (macOS reports `/private/var/...` for `/var/...`): map them back.
        let pairs: Vec<(PathBuf, PathBuf)> = roots
            .iter()
            .map(|r| {
                (
                    r.clone(),
                    std::fs::canonicalize(r).unwrap_or_else(|_| r.clone()),
                )
            })
            .collect();
        let sink = changed.clone();
        let made = notify::recommended_watcher(move |ev: notify::Result<notify::Event>| {
            let Ok(ev) = ev else { return };
            // Only listings matter: content and metadata changes do not
            // add, remove or rename entries.
            let relevant = matches!(
                ev.kind,
                EventKind::Create(_)
                    | EventKind::Remove(_)
                    | EventKind::Any
                    | EventKind::Modify(
                        notify::event::ModifyKind::Name(_) | notify::event::ModifyKind::Any
                    )
            );
            if !relevant {
                return;
            }
            let mut any = false;
            if let Ok(mut set) = sink.lock() {
                for p in &ev.paths {
                    let p = rebase(p, &pairs);
                    if let Some(parent) = p.parent() {
                        any |= set.insert(parent.to_path_buf());
                    }
                }
            }
            if any && let Some(w) = &wake {
                w();
            }
        });
        let mut w = match made {
            Ok(w) => w,
            Err(e) => {
                crate::app_event::log(&format!("sidebar: cannot watch folders: {e}"));
                return None;
            }
        };
        for r in roots {
            if let Err(e) = w.watch(r, RecursiveMode::Recursive) {
                crate::app_event::log(&format!("sidebar: cannot watch {}: {e}", r.display()));
            }
        }
        Some(Self {
            roots: roots.to_vec(),
            changed,
            _watcher: w,
        })
    }

    /// The watched folders.
    pub fn roots(&self) -> &[PathBuf] {
        &self.roots
    }

    /// The folders whose listing may have changed since the last call.
    pub fn take_changed(&self) -> Vec<PathBuf> {
        self.changed
            .lock()
            .map(|mut s| s.drain().collect())
            .unwrap_or_default()
    }
}

/// `p` with a canonical root prefix replaced by the root as given.
fn rebase(p: &Path, pairs: &[(PathBuf, PathBuf)]) -> PathBuf {
    for (root, canon) in pairs {
        if !p.starts_with(root)
            && let Ok(rest) = p.strip_prefix(canon)
        {
            return root.join(rest);
        }
    }
    p.to_path_buf()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rebases_canonical_paths() {
        let pairs = vec![(PathBuf::from("/var/x"), PathBuf::from("/private/var/x"))];
        assert_eq!(
            rebase(Path::new("/private/var/x/a/b.txt"), &pairs),
            PathBuf::from("/var/x/a/b.txt")
        );
        assert_eq!(
            rebase(Path::new("/var/x/c"), &pairs),
            PathBuf::from("/var/x/c")
        );
        assert_eq!(
            rebase(Path::new("/elsewhere"), &pairs),
            PathBuf::from("/elsewhere")
        );
    }
}
