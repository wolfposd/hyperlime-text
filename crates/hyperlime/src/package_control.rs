//! "Install Package Control": downloads Package Control's
//! `.sublime-package` into `Installed Packages`, where the plugin host
//! loads it at the next start.
//!
//! Like the update check, the download goes through the `curl` program.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The latest release of Package Control (for Python 3.8 hosts, which
/// Hyperlime's plugin host emulates).
const RELEASE_API: &str = "https://api.github.com/repos/sublimehq/package_control/releases/latest";
/// The older package packagecontrol.io serves (Python 3.3 era: it needs
/// modules modern Pythons no longer have), used only if the release cannot
/// be found.
pub const FALLBACK_URL: &str = "https://packagecontrol.io/Package%20Control.sublime-package";
/// The package's file name inside `Installed Packages`.
pub const FILE: &str = "Package Control.sublime-package";
/// How long the download may take.
const TIMEOUT_SECS: u32 = 60;

/// Whether Package Control is already there, as a package or as a folder.
pub fn is_installed(installed: &Path, packages: &Path) -> bool {
    installed.join(FILE).exists() || packages.join("Package Control").is_dir()
}

/// A `.sublime-package` is a zip archive.
fn is_zip(bytes: &[u8]) -> bool {
    bytes.starts_with(b"PK\x03\x04")
}

/// Moves the downloaded `part` file to its final name if it is a zip;
/// otherwise removes it.
fn finish(part: &Path, target: &Path) -> Result<(), String> {
    let head = std::fs::read(part).map_err(|e| format!("cannot read the download: {e}"))?;
    if !is_zip(&head) {
        let _ = std::fs::remove_file(part);
        return Err("the download is not a package (a zip archive)".into());
    }
    std::fs::rename(part, target).map_err(|e| format!("cannot save {}: {e}", target.display()))
}

/// Downloads Package Control into `installed`; the path of the package.
pub fn install(installed: &Path) -> Result<PathBuf, String> {
    let url = release_asset_url().unwrap_or_else(|| FALLBACK_URL.to_string());
    install_from(&url, installed)
}

/// The download URL of the `.sublime-package` attached to the latest
/// release, if GitHub answers.
fn release_asset_url() -> Option<String> {
    let out = Command::new("curl")
        .args(["--silent", "--fail", "--location", "--max-time", "15"])
        .args(["--header", "Accept: application/vnd.github+json"])
        .args([
            "--user-agent",
            &format!("Hyperlime/{}", env!("CARGO_PKG_VERSION")),
        ])
        .arg(RELEASE_API)
        .stdin(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    asset_url(&String::from_utf8(out.stdout).ok()?)
}

/// The `.sublime-package` asset's URL in a GitHub release JSON.
fn asset_url(json: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    v.get("assets")?.as_array()?.iter().find_map(|a| {
        let name = a.get("name")?.as_str()?;
        name.ends_with(".sublime-package")
            .then(|| a.get("browser_download_url")?.as_str().map(str::to_owned))?
    })
}

fn install_from(url: &str, installed: &Path) -> Result<PathBuf, String> {
    std::fs::create_dir_all(installed)
        .map_err(|e| format!("cannot create {}: {e}", installed.display()))?;
    let target = installed.join(FILE);
    let part = installed.join(format!("{FILE}.part"));
    let out = Command::new("curl")
        .args(["--silent", "--show-error", "--fail", "--location"])
        .args(["--max-time", &TIMEOUT_SECS.to_string()])
        .args([
            "--user-agent",
            &format!("Hyperlime/{}", env!("CARGO_PKG_VERSION")),
        ])
        .arg("--output")
        .arg(&part)
        .arg(url)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("cannot run curl: {e}"))?;
    if !out.status.success() {
        let _ = std::fs::remove_file(&part);
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!("download failed: {}", err.trim()));
    }
    finish(&part, &target)?;
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("hl-pc-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn finish_keeps_zips_and_rejects_anything_else() {
        let d = tmp("finish");
        let (part, target) = (d.join("p.part"), d.join("p"));
        std::fs::write(&part, b"PK\x03\x04rest").unwrap();
        finish(&part, &target).unwrap();
        assert!(target.exists() && !part.exists());
        std::fs::write(&part, b"<html>not found</html>").unwrap();
        assert!(finish(&part, &d.join("q")).is_err());
        assert!(!part.exists() && !d.join("q").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn detects_an_existing_install() {
        let d = tmp("installed");
        let (inst, pk) = (d.join("Installed Packages"), d.join("Packages"));
        std::fs::create_dir_all(&inst).unwrap();
        std::fs::create_dir_all(&pk).unwrap();
        assert!(!is_installed(&inst, &pk));
        std::fs::write(inst.join(FILE), b"x").unwrap();
        assert!(is_installed(&inst, &pk));
        std::fs::remove_file(inst.join(FILE)).unwrap();
        std::fs::create_dir_all(pk.join("Package Control")).unwrap();
        assert!(is_installed(&inst, &pk));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn picks_the_package_asset_of_a_release() {
        let json = r#"{"tag_name":"4.2.8","assets":[
            {"name":"notes.txt","browser_download_url":"https://x/notes.txt"},
            {"name":"Package.Control.sublime-package","browser_download_url":"https://x/pc"}]}"#;
        assert_eq!(asset_url(json).as_deref(), Some("https://x/pc"));
        assert_eq!(asset_url(r#"{"assets":[]}"#), None);
        assert_eq!(asset_url("not json"), None);
    }

    #[test]
    fn a_failed_download_leaves_nothing_behind() {
        let d = tmp("fail");
        let r = install_from("file:///does/not/exist.sublime-package", &d);
        assert!(r.is_err());
        assert!(!d.join(FILE).exists() && !d.join(format!("{FILE}.part")).exists());
        let _ = std::fs::remove_dir_all(&d);
    }
}
