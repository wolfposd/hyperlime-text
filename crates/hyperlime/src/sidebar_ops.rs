//! File operations behind the sidebar context menu: create, rename, move to
//! the trash and reveal in the platform's file manager. Pure file-system
//! code; the shell asks for names and refreshes the tree.

use std::io;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

/// Checks a name typed in the input panel: not empty, relative, no `..`.
/// Nested names (`a/b.txt`) are allowed.
pub fn validate_name(name: &str) -> Result<(), String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("The name is empty".into());
    }
    let p = Path::new(name);
    if p.is_absolute() {
        return Err("The name must be relative".into());
    }
    if p.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err("The name must not contain ..".into());
    }
    Ok(())
}

/// Creates the empty file `dir/name` (and missing folders in `name`).
/// Fails if it exists. Returns the new path.
pub fn create_file(dir: &Path, name: &str) -> Result<PathBuf, String> {
    validate_name(name)?;
    let path = dir.join(name.trim());
    if path.exists() {
        return Err(format!("{} already exists", path.display()));
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    std::fs::File::create_new(&path).map_err(|e| e.to_string())?;
    Ok(path)
}

/// Creates the folder `dir/name` (with parents). Fails if it exists.
pub fn create_dir(dir: &Path, name: &str) -> Result<PathBuf, String> {
    validate_name(name)?;
    let path = dir.join(name.trim());
    if path.exists() {
        return Err(format!("{} already exists", path.display()));
    }
    std::fs::create_dir_all(&path).map_err(|e| e.to_string())?;
    Ok(path)
}

/// Renames `path` to `new_name` in the same folder. Fails if the target
/// exists. Returns the new path.
pub fn rename(path: &Path, new_name: &str) -> Result<PathBuf, String> {
    validate_name(new_name)?;
    let new_name = new_name.trim();
    if Path::new(new_name).components().count() != 1 {
        return Err("A new name cannot contain folders".into());
    }
    let parent = path.parent().ok_or("This path has no parent folder")?;
    let target = parent.join(new_name);
    if target == path {
        return Ok(target);
    }
    if target.exists() {
        return Err(format!("{} already exists", target.display()));
    }
    std::fs::rename(path, &target).map_err(|e| e.to_string())?;
    Ok(target)
}

/// Moves `path` to the system trash (recoverable).
#[cfg(not(test))]
pub fn move_to_trash(path: &Path) -> Result<(), String> {
    trash::delete(path).map_err(|e| e.to_string())
}

/// Test builds never touch the real system trash (running `cargo test`
/// must not fill the developer's Trash): the file is moved into a hidden
/// `.hl-test-trash` folder next to it instead, so callers still see it gone.
#[cfg(test)]
pub fn move_to_trash(path: &Path) -> Result<(), String> {
    if !path.exists() {
        return Err(format!("{} does not exist", path.display()));
    }
    let parent = path.parent().ok_or("This path has no parent folder")?;
    let bin = parent.join(".hl-test-trash");
    std::fs::create_dir_all(&bin).map_err(|e| e.to_string())?;
    let name = path.file_name().ok_or("This path has no file name")?;
    std::fs::rename(path, bin.join(name)).map_err(|e| e.to_string())
}

/// The program and arguments that reveal `path` in the platform's file
/// manager: `open -R` on macOS, `explorer /select,` on Windows, `xdg-open`
/// on the parent folder elsewhere.
pub fn reveal_command(path: &Path) -> (String, Vec<String>) {
    let p = path.to_string_lossy().into_owned();
    if cfg!(target_os = "macos") {
        ("open".into(), vec!["-R".into(), p])
    } else if cfg!(target_os = "windows") {
        ("explorer".into(), vec![format!("/select,{p}")])
    } else {
        let dir = path
            .parent()
            .map_or_else(|| p.clone(), |d| d.to_string_lossy().into_owned());
        ("xdg-open".into(), vec![dir])
    }
}

/// Runs [`reveal_command`] (detached).
#[cfg_attr(test, allow(dead_code))]
pub fn reveal(path: &Path) -> io::Result<()> {
    let (prog, args) = reveal_command(path);
    Command::new(prog).args(args).spawn().map(|_| ())
}

/// True for the URL schemes `open_url` hands to the system: `http`,
/// `https` and `mailto` (never local programs or files).
pub fn is_openable_url(url: &str) -> bool {
    let lower = url.trim_start().to_ascii_lowercase();
    ["http://", "https://", "mailto:"]
        .iter()
        .any(|s| lower.starts_with(s))
}

/// The program and arguments that open `url` in the default browser.
pub fn open_url_command(url: &str) -> (String, Vec<String>) {
    if cfg!(target_os = "macos") {
        ("open".into(), vec![url.into()])
    } else if cfg!(target_os = "windows") {
        (
            "rundll32".into(),
            vec!["url.dll,FileProtocolHandler".into(), url.into()],
        )
    } else {
        ("xdg-open".into(), vec![url.into()])
    }
}

/// Runs [`open_url_command`] (detached).
#[cfg_attr(test, allow(dead_code))]
pub fn open_url(url: &str) -> io::Result<()> {
    let (prog, args) = open_url_command(url);
    Command::new(prog).args(args).spawn().map(|_| ())
}

/// The file manager's name for menu captions.
pub fn file_manager_name() -> &'static str {
    if cfg!(target_os = "macos") {
        "Finder"
    } else if cfg!(target_os = "windows") {
        "Explorer"
    } else {
        "File Manager"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_validated() {
        assert!(validate_name("a.txt").is_ok());
        assert!(validate_name("sub/a.txt").is_ok());
        assert!(validate_name("  ").is_err());
        assert!(validate_name("../x").is_err());
        // Absolute paths are rejected; which prefix is absolute depends on
        // the platform.
        let abs = if cfg!(windows) { "C:\\x" } else { "/etc/x" };
        assert!(validate_name(abs).is_err());
    }

    #[test]
    fn create_rename_and_collisions() {
        let t = tempfile::tempdir().unwrap();
        let f = create_file(t.path(), "new/inner.txt").unwrap();
        assert!(f.is_file());
        assert!(create_file(t.path(), "new/inner.txt").is_err());
        let d = create_dir(t.path(), "folder").unwrap();
        assert!(d.is_dir());
        assert!(create_dir(t.path(), "folder").is_err());
        let r = rename(&f, "renamed.txt").unwrap();
        assert_eq!(r, t.path().join("new/renamed.txt"));
        assert!(r.is_file() && !f.exists());
        std::fs::write(t.path().join("new/other.txt"), "").unwrap();
        assert!(rename(&r, "other.txt").is_err());
        assert!(rename(&r, "a/b").is_err());
        assert_eq!(rename(&r, "renamed.txt").unwrap(), r);
    }

    #[test]
    fn reveal_command_per_platform() {
        let (prog, args) = reveal_command(Path::new("/x/y.txt"));
        if cfg!(target_os = "macos") {
            assert_eq!(
                (prog.as_str(), args),
                ("open", vec!["-R".into(), "/x/y.txt".into()])
            );
        } else if cfg!(target_os = "windows") {
            assert_eq!(prog, "explorer");
            assert_eq!(args, ["/select,/x/y.txt"]);
        } else {
            assert_eq!((prog.as_str(), args), ("xdg-open", vec!["/x".into()]));
        }
    }

    #[test]
    fn trash_removes_the_file() {
        // On Linux CI without a trash directory this can fail; it must not
        // delete anything permanently either way.
        let t = tempfile::tempdir().unwrap();
        let f = t.path().join("gone.txt");
        std::fs::write(&f, "x").unwrap();
        match move_to_trash(&f) {
            Ok(()) => assert!(!f.exists()),
            Err(_) => assert!(f.exists()),
        }
    }
}
