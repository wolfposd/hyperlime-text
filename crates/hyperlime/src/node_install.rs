//! "Install Node.js": downloads the official Node.js build into the data
//! folder, for the coding agents the Hyperlime Agents package starts with
//! `npx` (Claude Code, Codex, Gemini: their ACP adapters are npm packages
//! that need Node.js 22 or newer).
//!
//! The package prefers a Node.js the user installed; this one is the
//! fallback for a machine without one, with an old one, or with one the
//! editor cannot find (nvm, a Finder launch without the shell's `PATH`).
//! Plugins ask for it with `app.node_path` (`hyperlime.node_path()`).
//!
//! The archives come from <https://nodejs.org/dist/>, each platform's
//! pinned to the SHA-256 of the release's `SHASUMS256.txt`, so a download is
//! only unpacked if it is the file we tested. One version is installed at a
//! time; installing a newer pin removes the older one.
//!
//! Layout, under `Local/Node/`:
//!
//! - `26.15.1/`: the unpacked distribution (`bin/node`, `bin/npx`; on
//!   Windows `node.exe`, `npx.cmd` at the top).
//! - `npm-cache/`: npm's cache for the agents' packages (see the Agents
//!   package), so they do not touch the user's own.

use std::fs::{self, File};
use std::io::{self, BufReader};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

use crate::python_install::{download, unpack, verify};

/// The pinned release (an LTS line).
pub const VERSION: &str = "26.15.1";
/// Where the archives live; `HL_NODE_BASE_URL` replaces it (a mirror, or a
/// `file://` folder for tests; the SHA-256 pins still apply).
const DIST: &str = "https://nodejs.org/dist";
/// Environment variable that replaces [`DIST`].
pub const BASE_URL_ENV: &str = "HL_NODE_BASE_URL";

/// The nodejs.org platform name of an OS / CPU pair
/// (`std::env::consts::{OS, ARCH}`), if we pin a build for it.
pub fn platform(os: &str, arch: &str) -> Option<&'static str> {
    Some(match (os, arch) {
        ("macos", "aarch64") => "darwin-arm64",
        ("macos", "x86_64") => "darwin-x64",
        ("linux", "x86_64") => "linux-x64",
        ("linux", "aarch64") => "linux-arm64",
        ("windows", "x86_64") => "win-x64",
        ("windows", "aarch64") => "win-arm64",
        _ => return None,
    })
}

/// The SHA-256 of the archive for `platform`, from the release's
/// `SHASUMS256.txt`.
fn sha256(platform: &str) -> Option<&'static str> {
    Some(match platform {
        "darwin-arm64" => "61736b6519adcc3142aba5a7cffe0763cd750f96b58a27ea4c95f109d9fe6515",
        "darwin-x64" => "e03baed9ebdf74d98987bff133984d3546458ace517fe6669c6e995ff0c61a32",
        "linux-arm64" => "445cbe20f8dd106dabd470c81bcb0f7758684dac81dc2b68dffcb8af6de927b5",
        "linux-x64" => "1866b4e5a0116e006cdffd40c32980429760613406df18fa5e8900efd0a662cd",
        "win-arm64" => "41319cc1ed09ff2ec785fcc23343867d03e9479c5ebed3546a7fa50fb220729a",
        "win-x64" => "d2547f11d5f9b9d227c73ae32ce7c47ea9acfdf1fe77421268909c5e0c37de1e",
        _ => return None,
    })
}

/// Windows builds are zip files, the others gzipped tarballs.
fn is_zip(platform: &str) -> bool {
    platform.starts_with("win-")
}

/// The archive's file name for `platform`.
fn archive_name(platform: &str) -> String {
    let ext = if is_zip(platform) { "zip" } else { "tar.gz" };
    format!("node-v{VERSION}-{platform}.{ext}")
}

/// The download URL of the archive for `platform`.
fn archive_url(base: &str, platform: &str) -> String {
    format!(
        "{}/v{VERSION}/{}",
        base.trim_end_matches('/'),
        archive_name(platform)
    )
}

/// This machine's platform name, if there is a build for it.
fn this_platform() -> Option<&'static str> {
    platform(std::env::consts::OS, std::env::consts::ARCH).filter(|p| sha256(p).is_some())
}

/// True if there is a Node.js download for this machine.
pub fn available() -> bool {
    this_platform().is_some()
}

/// `Local/Node`.
fn root(local: &Path) -> PathBuf {
    local.join("Node")
}

/// Where the pinned version is unpacked.
fn dir(local: &Path) -> PathBuf {
    root(local).join(VERSION)
}

/// The folder with `node` and `npx` in an unpacked distribution.
fn bin_in(dist: &Path) -> PathBuf {
    if cfg!(windows) {
        dist.to_path_buf()
    } else {
        dist.join("bin")
    }
}

/// The `node` program in a folder from [`bin_in`].
fn node_in(bin: &Path) -> PathBuf {
    bin.join(if cfg!(windows) { "node.exe" } else { "node" })
}

/// The `bin` folder of the installed Node.js (the one to put first on an
/// agent's `PATH`), if it is installed.
pub fn installed(local: &Path) -> Option<PathBuf> {
    let bin = bin_in(&dir(local));
    node_in(&bin).is_file().then_some(bin)
}

/// The folder npm should cache the agents' packages in.
pub fn npm_cache(local: &Path) -> PathBuf {
    root(local).join("npm-cache")
}

/// Installs the pinned Node.js into `local` (when it is not there yet); the
/// path of its `bin` folder. Blocking: it downloads about 50 MB.
pub fn install(local: &Path) -> Result<PathBuf, String> {
    if let Some(p) = installed(local) {
        return Ok(p);
    }
    let platform = this_platform().ok_or_else(|| {
        format!(
            "no Node.js build for {} / {}",
            std::env::consts::OS,
            std::env::consts::ARCH
        )
    })?;
    let sum = sha256(platform).expect("filtered by this_platform");
    let base = std::env::var(BASE_URL_ENV)
        .ok()
        .filter(|b| !b.is_empty())
        .unwrap_or_else(|| DIST.to_owned());
    install_from(local, &archive_url(&base, platform), sum, is_zip(platform))
}

fn install_from(local: &Path, url: &str, sum: &str, zip: bool) -> Result<PathBuf, String> {
    let r = root(local);
    fs::create_dir_all(&r).map_err(|e| format!("cannot create {}: {e}", r.display()))?;
    let archive = r.join(format!("{VERSION}.download.part"));
    let stage = r.join(format!("{VERSION}.part"));
    let _ = fs::remove_dir_all(&stage);

    let result = download(url, &archive)
        .and_then(|()| verify(&archive, sum))
        .and_then(|()| {
            if zip {
                unpack_zip(&archive, &stage)
            } else {
                unpack(&archive, &stage)
            }
        })
        .and_then(|()| check(&node_in(&bin_in(&stage))));
    let _ = fs::remove_file(&archive);
    if let Err(e) = result {
        let _ = fs::remove_dir_all(&stage);
        return Err(e);
    }

    let target = dir(local);
    let _ = fs::remove_dir_all(&target);
    if let Err(e) = fs::rename(&stage, &target) {
        let _ = fs::remove_dir_all(&stage);
        return Err(format!(
            "cannot move Node.js into {}: {e}",
            target.display()
        ));
    }
    remove_old_versions(&r);
    Ok(bin_in(&target))
}

/// Removes the versions other than [`VERSION`] (older pins), keeping the
/// npm cache.
fn remove_old_versions(root: &Path) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for e in entries.flatten() {
        let name = e.file_name();
        let name = name.to_string_lossy();
        let is_version = !name.is_empty() && name.chars().all(|c| c.is_ascii_digit() || c == '.');
        if is_version && name != VERSION {
            let _ = fs::remove_dir_all(e.path());
        }
    }
}

/// Unpacks a zip whose entries all live under one top-level folder into
/// `dest`, without that folder. Entries that would land outside `dest` are
/// refused.
fn unpack_zip(archive: &Path, dest: &Path) -> Result<(), String> {
    let bad = |e: &dyn std::fmt::Display| format!("cannot unpack the download: {e}");
    let f = File::open(archive).map_err(|e| bad(&e))?;
    let mut zip = zip::ZipArchive::new(BufReader::new(f)).map_err(|e| bad(&e))?;
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).map_err(|e| bad(&e))?;
        let name = entry.name().map_err(|e| bad(&e))?.into_owned();
        let path = Path::new(&name);
        let mut parts = path.components();
        if !matches!(parts.next(), Some(Component::Normal(_))) {
            return Err(format!("unsafe path in the download: {name}"));
        }
        let rel: PathBuf = parts.collect();
        if rel.as_os_str().is_empty() {
            continue;
        }
        if rel.components().any(|c| !matches!(c, Component::Normal(_))) {
            return Err(format!("unsafe path in the download: {name}"));
        }
        let target = dest.join(&rel);
        if entry.is_dir() {
            fs::create_dir_all(&target).map_err(|e| bad(&e))?;
            continue;
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|e| bad(&e))?;
        }
        let mut out = File::create(&target).map_err(|e| bad(&e))?;
        io::copy(&mut entry, &mut out).map_err(|e| bad(&e))?;
        #[cfg(unix)]
        if let Some(mode) = entry.unix_mode() {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&target, fs::Permissions::from_mode(mode & 0o777));
        }
    }
    Ok(())
}

/// Runs the unpacked `node` once, to see that it starts and is the pinned
/// version.
fn check(node: &Path) -> Result<(), String> {
    let out = Command::new(node)
        .arg("--version")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("the installed Node.js does not start: {e}"))?;
    let text = String::from_utf8_lossy(&out.stdout);
    let want = format!("v{VERSION}");
    if out.status.success() && text.trim() == want {
        Ok(())
    } else {
        Err(format!(
            "the installed Node.js is not {want}: {}",
            text.trim()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_supported_platform_has_a_pin() {
        for (os, arch) in [
            ("macos", "aarch64"),
            ("macos", "x86_64"),
            ("linux", "x86_64"),
            ("linux", "aarch64"),
            ("windows", "x86_64"),
            ("windows", "aarch64"),
        ] {
            let p = platform(os, arch).unwrap();
            let sum = sha256(p).unwrap_or_else(|| panic!("no pin for {p}"));
            assert_eq!(sum.len(), 64);
            assert!(sum.bytes().all(|b| b.is_ascii_hexdigit()));
        }
        assert_eq!(platform("freebsd", "x86_64"), None);
    }

    #[test]
    fn urls_name_the_release_and_the_archive_kind() {
        assert_eq!(
            archive_url("https://h/dist/", "darwin-arm64"),
            format!("https://h/dist/v{VERSION}/node-v{VERSION}-darwin-arm64.tar.gz")
        );
        assert_eq!(
            archive_url("https://h/dist", "win-x64"),
            format!("https://h/dist/v{VERSION}/node-v{VERSION}-win-x64.zip")
        );
    }

    #[cfg(unix)]
    fn sha_of(p: &Path) -> String {
        use sha2::{Digest, Sha256};
        let mut hash = Sha256::new();
        io::copy(&mut File::open(p).unwrap(), &mut hash).unwrap();
        hash.finalize().iter().map(|b| format!("{b:02x}")).collect()
    }

    /// The `node` of a fake distribution: a script printing `banner`.
    #[cfg(unix)]
    fn node_script(banner: &str) -> String {
        format!("#!/bin/sh\necho '{banner}'\n")
    }

    /// A distribution laid out like nodejs.org's tarballs: everything under
    /// `node-v…/`, `npx` a symlink.
    #[cfg(unix)]
    fn fake_tarball(dir: &Path, banner: &str) -> PathBuf {
        let file = dir.join("node.tar.gz");
        let gz = flate2::write::GzEncoder::new(
            File::create(&file).unwrap(),
            flate2::Compression::fast(),
        );
        let mut b = tar::Builder::new(gz);
        let top = format!("node-v{VERSION}-darwin-arm64");
        let script = node_script(banner);
        let mut h = tar::Header::new_gnu();
        h.set_size(script.len() as u64);
        h.set_mode(0o755);
        h.set_cksum();
        b.append_data(&mut h, format!("{top}/bin/node"), script.as_bytes())
            .unwrap();
        let mut l = tar::Header::new_gnu();
        l.set_entry_type(tar::EntryType::Symlink);
        l.set_size(0);
        l.set_mode(0o777);
        b.append_link(
            &mut l,
            format!("{top}/bin/npx"),
            "../lib/node_modules/npm/bin/npx-cli.js",
        )
        .unwrap();
        b.into_inner().unwrap().finish().unwrap();
        file
    }

    #[cfg(unix)]
    #[test]
    fn installs_from_a_tarball_and_replaces_an_older_version() {
        let t = tempfile::tempdir().unwrap();
        let src = tempfile::tempdir().unwrap();
        let local = t.path().join("Local");
        fs::create_dir_all(local.join("Node/24.1.0/bin")).unwrap();
        fs::create_dir_all(local.join("Node/npm-cache/_cacache")).unwrap();
        let archive = fake_tarball(src.path(), &format!("v{VERSION}"));
        let url = format!("file://{}", archive.display());

        assert_eq!(installed(&local), None);
        let bin = install_from(&local, &url, &sha_of(&archive), false).unwrap();
        assert_eq!(bin, local.join(format!("Node/{VERSION}/bin")));
        assert_eq!(installed(&local), Some(bin.clone()));
        assert!(bin.join("npx").is_symlink());
        let mut left: Vec<_> = fs::read_dir(local.join("Node"))
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(left, [VERSION, "npm-cache"]);
        assert_eq!(install(&local).unwrap(), bin); // no second download
    }

    #[cfg(unix)]
    #[test]
    fn installs_from_a_zip_with_its_modes() {
        use std::io::Write;
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        let src = tempfile::tempdir().unwrap();
        let file = src.path().join("node.zip");
        let mut w = zip::ZipWriter::new(File::create(&file).unwrap());
        let top = format!("node-v{VERSION}-win-x64");
        let opts = zip::write::SimpleFileOptions::default().unix_permissions(0o755);
        w.add_directory(format!("{top}/"), opts).unwrap();
        // The unix layout keeps `node` in `bin/`, as the tarballs do.
        w.start_file(format!("{top}/bin/node"), opts).unwrap();
        w.write_all(node_script(&format!("v{VERSION}")).as_bytes())
            .unwrap();
        w.finish().unwrap();
        let url = format!("file://{}", file.display());
        let local = t.path().join("Local");
        let bin = install_from(&local, &url, &sha_of(&file), true).unwrap();
        let node = node_in(&bin);
        assert_ne!(fs::metadata(&node).unwrap().permissions().mode() & 0o111, 0);
    }

    #[cfg(unix)]
    #[test]
    fn a_wrong_checksum_or_version_installs_nothing() {
        let t = tempfile::tempdir().unwrap();
        let src = tempfile::tempdir().unwrap();
        let local = t.path().join("Local");
        let archive = fake_tarball(src.path(), &format!("v{VERSION}"));
        let url = format!("file://{}", archive.display());
        let err = install_from(&local, &url, &"0".repeat(64), false).unwrap_err();
        assert!(err.contains("checksum"), "{err}");

        let old = fake_tarball(src.path(), "v20.0.0");
        let url = format!("file://{}", old.display());
        let err = install_from(&local, &url, &sha_of(&old), false).unwrap_err();
        assert!(err.contains("is not v"), "{err}");
        assert_eq!(installed(&local), None);
        assert_eq!(fs::read_dir(local.join("Node")).unwrap().count(), 0);
    }

    #[test]
    fn zips_cannot_write_outside_the_target() {
        use std::io::Write;
        let t = tempfile::tempdir().unwrap();
        let file = t.path().join("evil.zip");
        let mut w = zip::ZipWriter::new(File::create(&file).unwrap());
        w.start_file(
            "node/../../escape",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
        w.write_all(b"x").unwrap();
        w.finish().unwrap();
        let err = unpack_zip(&file, &t.path().join("out")).unwrap_err();
        assert!(err.contains("unsafe path"), "{err}");
        assert!(!t.path().join("escape").exists());
    }

    /// The real thing: downloads the pinned Node.js for this machine,
    /// verifies, unpacks and runs it, and runs its npx. Needs the network
    /// (`cargo test -p hyperlime -- --ignored real_node`).
    #[test]
    #[ignore]
    fn real_node_downloads_verifies_and_runs() {
        let t = tempfile::tempdir().unwrap();
        let local = t.path().join("Local");
        let bin = install(&local).unwrap();
        let npx = bin.join(if cfg!(windows) { "npx.cmd" } else { "npx" });
        let path = std::env::join_paths(std::iter::once(bin.clone()).chain(std::env::split_paths(
            &std::env::var_os("PATH").unwrap_or_default(),
        )))
        .unwrap();
        let out = Command::new(npx)
            .arg("--version")
            .env("PATH", path)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    }
}
