//! Where Hyperlime keeps its data: the `Packages` and `Installed Packages`
//! directories.
//!
//! | Platform | Data directory |
//! |---|---|
//! | macOS | `~/Library/Application Support/Hyperlime` |
//! | Linux and other Unix | `$XDG_CONFIG_HOME/hyperlime` (else `~/.config/hyperlime`) |
//! | Windows | `%APPDATA%\Hyperlime` |
//!
//! `HYPERLIME_DATA_DIR` overrides the whole directory (tests, snapshots and
//! portable setups). Inside it: `Packages/` (loose packages, with
//! `Packages/User` for the user's own settings, keymaps and macros) and
//! `Installed Packages/` (`.sublime-package` zips). `Local/` holds the hot exit
//! session (`Session.hyperlime_session`) and the recent projects list.

use std::path::PathBuf;

use hl_resources::PackageRoots;

/// Environment variable that overrides the data directory.
pub const DATA_DIR_ENV: &str = "HYPERLIME_DATA_DIR";

/// The data directory layout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataDirs {
    /// Root of the data directory.
    pub root: PathBuf,
}

impl DataDirs {
    /// Directories rooted at `root`.
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// The directory for this platform, honouring `HYPERLIME_DATA_DIR`.
    pub fn from_env() -> Self {
        let over = std::env::var_os(DATA_DIR_ENV).filter(|v| !v.is_empty());
        Self::at(resolve_root(over.map(PathBuf::from), dirs::config_dir()))
    }

    /// `Packages`: loose package folders.
    pub fn packages(&self) -> PathBuf {
        self.root.join("Packages")
    }

    /// `Installed Packages`: `.sublime-package` zips.
    pub fn installed(&self) -> PathBuf {
        self.root.join("Installed Packages")
    }

    /// `Packages/User`.
    pub fn user(&self) -> PathBuf {
        self.packages().join("User")
    }

    /// `Packages/User/Preferences.sublime-settings`.
    pub fn user_preferences(&self) -> PathBuf {
        self.user().join("Preferences.sublime-settings")
    }

    /// `Local`: state Hyperlime keeps for itself (session, recent list).
    pub fn local(&self) -> PathBuf {
        self.root.join("Local")
    }

    /// `Cache`: files Hyperlime can recreate at any time (the plugin host's
    /// Python files).
    pub fn cache(&self) -> PathBuf {
        self.root.join("Cache")
    }

    /// `Local/Session.hyperlime_session`: the hot exit state of all windows.
    pub fn session_file(&self) -> PathBuf {
        self.local().join("Session.hyperlime_session")
    }

    /// `Local/Recent.json`: recently opened projects and folders.
    pub fn recent_file(&self) -> PathBuf {
        self.local().join("Recent.json")
    }

    /// Creates `Packages/User` and `Installed Packages` if missing.
    pub fn ensure(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(self.user())?;
        std::fs::create_dir_all(self.installed())
    }

    /// The package roots to scan (no built-in zips: Hyperlime's own Default
    /// package is embedded, see `default_package`).
    pub fn roots(&self) -> PackageRoots {
        PackageRoots {
            builtin: None,
            installed: Some(self.installed()),
            packages: Some(self.packages()),
        }
    }

    /// Whether `p` lies inside the data directory.
    #[cfg(test)]
    pub fn contains(&self, p: &std::path::Path) -> bool {
        p.starts_with(&self.root)
    }
}

/// The root directory given the override and the platform config directory.
fn resolve_root(over: Option<PathBuf>, config: Option<PathBuf>) -> PathBuf {
    if let Some(o) = over {
        return o;
    }
    let name = if cfg!(any(target_os = "macos", target_os = "windows")) {
        "Hyperlime"
    } else {
        "hyperlime"
    };
    match config {
        Some(c) => c.join(name),
        // No home directory: stay out of the working directory.
        None => std::env::temp_dir().join(name),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn override_wins_and_layout() {
        let d = DataDirs::at(resolve_root(Some("/x/y".into()), Some("/cfg".into())));
        assert_eq!(d.root, std::path::Path::new("/x/y"));
        assert_eq!(d.packages(), Path::new("/x/y/Packages"));
        assert_eq!(d.installed(), Path::new("/x/y/Installed Packages"));
        assert_eq!(
            d.user_preferences(),
            Path::new("/x/y/Packages/User/Preferences.sublime-settings")
        );
        let roots = d.roots();
        assert_eq!(roots.packages.as_deref(), Some(d.packages().as_path()));
        assert!(roots.builtin.is_none());
    }

    #[test]
    fn platform_default_dir_name() {
        let r = resolve_root(None, Some("/cfg".into()));
        let expected = if cfg!(any(target_os = "macos", target_os = "windows")) {
            "/cfg/Hyperlime"
        } else {
            "/cfg/hyperlime"
        };
        assert_eq!(r, Path::new(expected));
    }

    #[test]
    fn ensure_creates_user_dir() {
        let t = tempfile::tempdir().unwrap();
        let d = DataDirs::at(t.path().join("data"));
        d.ensure().unwrap();
        assert!(d.user().is_dir() && d.installed().is_dir());
        assert!(d.contains(&d.user()));
        // Idempotent.
        d.ensure().unwrap();
    }
}
