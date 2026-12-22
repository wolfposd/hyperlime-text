//! "Install Python": downloads a standalone CPython into the data folder,
//! where the plugin hosts pick it up (see
//! [`crate::plugins::choose_interpreters`]).
//!
//! Packages for Sublime Text target Python 3.8 (older ones, and everything
//! Package Control installs by default) or a current Python (packages with a
//! `.python-version` of 3.13 and up use syntax and modules 3.8 lacks). Each
//! runs on the Python it asks for: 3.8 here runs the packages for 3.8 and
//! older, 3.15 the packages for 3.9 and newer. The user chooses in the
//! command palette, so a machine with no Python, or the wrong one, can still
//! run plugins.
//!
//! The builds are [python-build-standalone](https://github.com/astral-sh/python-build-standalone)
//! `install_only_stripped` archives, the same family `scripts/fetch-python.sh`
//! bundles into the macOS app. Each (version, platform) pair is pinned to a
//! SHA-256, so a download is only unpacked if it is the file we tested.
//! Bump the pins together with `scripts/fetch-python.sh`.
//!
//! Like the update check, the download goes through the `curl` program.
//!
//! Layout, under `Local/Python/`:
//!
//! - `3.8/`, `3.15/`: one unpacked distribution each.

use std::fs::{self, File};
use std::io::{self, BufReader};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

use sha2::{Digest, Sha256};

/// Where the archives live; `HL_PYTHON_BASE_URL` replaces it (a mirror, or a
/// `file://` folder for tests; the SHA-256 pins still apply).
const RELEASES: &str = "https://github.com/astral-sh/python-build-standalone/releases/download";
/// Environment variable that replaces [`RELEASES`].
pub const BASE_URL_ENV: &str = "HL_PYTHON_BASE_URL";
/// How long a download may take (the archives are 15-30 MB).
const TIMEOUT_SECS: u32 = 900;

/// A Python the editor can install.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Version {
    /// 3.8: what Sublime Text 3 / 4 packages are written for.
    V3_8,
    /// 3.15: for packages that ask for a current Python.
    V3_15,
}

impl Version {
    /// Every installable version, oldest first.
    pub const ALL: [Version; 2] = [Version::V3_8, Version::V3_15];

    /// `3.8`: the folder name and the argument of `install_python`.
    pub fn id(self) -> &'static str {
        match self {
            Version::V3_8 => "3.8",
            Version::V3_15 => "3.15",
        }
    }

    /// The version with its patch level, as built.
    pub fn full(self) -> &'static str {
        match self {
            Version::V3_8 => "3.8.20",
            Version::V3_15 => "3.15.3",
        }
    }

    /// The python-build-standalone release the pin comes from.
    fn release(self) -> &'static str {
        match self {
            Version::V3_8 => "20241002",
            Version::V3_15 => "20261215",
        }
    }

    /// What the version is good for, for the picker.
    pub fn note(self) -> &'static str {
        match self {
            Version::V3_8 => "runs packages for Python 3.8 and older (end of life)",
            Version::V3_15 => "runs packages whose .python-version asks for 3.9 or newer",
        }
    }

    /// Parses `3.8` / `3.15`.
    pub fn parse(s: &str) -> Option<Version> {
        Version::ALL.into_iter().find(|v| v.id() == s.trim())
    }
}

/// The python-build-standalone target of an OS / CPU pair
/// (`std::env::consts::{OS, ARCH}`), if it builds one we pin.
pub fn triple(os: &str, arch: &str) -> Option<&'static str> {
    Some(match (os, arch) {
        ("macos", "aarch64") => "aarch64-apple-darwin",
        ("macos", "x86_64") => "x86_64-apple-darwin",
        ("windows", "x86_64") => "x86_64-pc-windows-msvc",
        ("windows", "aarch64") => "aarch64-pc-windows-msvc",
        ("linux", "x86_64") => "x86_64-unknown-linux-gnu",
        ("linux", "aarch64") => "aarch64-unknown-linux-gnu",
        _ => return None,
    })
}

/// The SHA-256 of `version`'s `install_only_stripped` archive for `triple`.
/// Taken from each release's `SHA256SUMS`.
fn sha256(version: Version, triple: &str) -> Option<&'static str> {
    Some(match (version, triple) {
        (Version::V3_8, "aarch64-apple-darwin") => {
            "30ba44af64e599bde7307908393374bdcd99e185bf9b3c9de3f697f3fbe6bf8f"
        }
        (Version::V3_8, "x86_64-apple-darwin") => {
            "375b6eead6c852cabbf3ccfd43dc4f6dd4c36381bf74c9a7910acb839fd5c57f"
        }
        (Version::V3_8, "x86_64-pc-windows-msvc") => {
            "ec2f723dcfbf09581578a716c05cc67823a43d77111e6dd9e0d1557ccc6dcbf3"
        }
        (Version::V3_8, "x86_64-unknown-linux-gnu") => {
            "a3a75094545912d4e9413673441b3f0d2e58ce9b264477f910800148801ccf11"
        }
        (Version::V3_8, "aarch64-unknown-linux-gnu") => {
            "75a187ebfab81096e3f3d91d70c1349e64defbdfb0e8a067cb5233d017655e31"
        }
        (Version::V3_15, "aarch64-apple-darwin") => {
            "84b278fa787bc1df60ca98b94e717170ac663718e63e0babaa5777d152578646"
        }
        (Version::V3_15, "x86_64-apple-darwin") => {
            "db6b7cd50c3ef04829f2d188d1ca78c4c3a5779f3dc9818229d83d08686ad198"
        }
        (Version::V3_15, "x86_64-pc-windows-msvc") => {
            "54093039080d089b12c3f769ce81cbe7f5b1508de1b228acd9f336d5d41d01ae"
        }
        (Version::V3_15, "aarch64-pc-windows-msvc") => {
            "a42d463c7183f29fcdcacae8ffec343afd54d2479e0e756e60dae9b54e223254"
        }
        (Version::V3_15, "x86_64-unknown-linux-gnu") => {
            "8b24d2ebd7326059c68fabc9101526523421fc54b3a56e89e77b113111677da5"
        }
        (Version::V3_15, "aarch64-unknown-linux-gnu") => {
            "f3cc37a6c2bc9e6e7b1dbae6c4b831a9c40721e06030b8421d0dc1669057e46d"
        }
        _ => return None,
    })
}

/// The archive's file name for `version` on `triple`.
fn archive_name(version: Version, triple: &str) -> String {
    format!(
        "cpython-{}+{}-{triple}-install_only_stripped.tar.gz",
        version.full(),
        version.release()
    )
}

/// The download URL of an archive; the `+` in its name must be escaped.
fn archive_url(base: &str, version: Version, triple: &str) -> String {
    format!(
        "{}/{}/{}",
        base.trim_end_matches('/'),
        version.release(),
        archive_name(version, triple).replace('+', "%2B")
    )
}

/// The URL and pinned checksum for this machine, or why there is none.
fn source(version: Version) -> Result<(String, &'static str), String> {
    let triple = triple(std::env::consts::OS, std::env::consts::ARCH).ok_or_else(|| {
        format!(
            "no Python build for {} / {}",
            std::env::consts::OS,
            std::env::consts::ARCH
        )
    })?;
    let sum = sha256(version, triple)
        .ok_or_else(|| format!("Python {} is not available for {triple}", version.id()))?;
    let base = std::env::var(BASE_URL_ENV)
        .ok()
        .filter(|b| !b.is_empty())
        .unwrap_or_else(|| RELEASES.to_owned());
    Ok((archive_url(&base, version, triple), sum))
}

/// The versions that exist for this machine (3.8 has no Windows on ARM
/// build, for example).
pub fn available() -> Vec<Version> {
    let Some(t) = triple(std::env::consts::OS, std::env::consts::ARCH) else {
        return Vec::new();
    };
    Version::ALL
        .into_iter()
        .filter(|v| sha256(*v, t).is_some())
        .collect()
}

/// `Local/Python`.
fn root(local: &Path) -> PathBuf {
    local.join("Python")
}

/// Where `version` is unpacked.
fn dir(local: &Path, version: Version) -> PathBuf {
    root(local).join(version.id())
}

/// The interpreter inside an unpacked distribution.
fn interpreter_in(dist: &Path, version: Version) -> PathBuf {
    if cfg!(windows) {
        dist.join("python.exe")
    } else {
        dist.join("bin").join(format!("python{}", version.id()))
    }
}

/// The interpreter of an installed `version`.
pub fn installed(local: &Path, version: Version) -> Option<PathBuf> {
    Some(interpreter_in(&dir(local, version), version)).filter(|p| p.is_file())
}

/// Installs `version` into `local` (when it is not there yet); the path of
/// its interpreter. Blocking: it downloads.
pub fn install(local: &Path, version: Version) -> Result<PathBuf, String> {
    if let Some(p) = installed(local, version) {
        return Ok(p);
    }
    let (url, sum) = source(version)?;
    install_from(local, version, &url, sum)
}

fn install_from(local: &Path, version: Version, url: &str, sum: &str) -> Result<PathBuf, String> {
    let r = root(local);
    fs::create_dir_all(&r).map_err(|e| format!("cannot create {}: {e}", r.display()))?;
    let id = version.id();
    let archive = r.join(format!("{id}.tar.gz.part"));
    let stage = r.join(format!("{id}.part"));
    let _ = fs::remove_dir_all(&stage);

    let result = download(url, &archive)
        .and_then(|()| verify(&archive, sum))
        .and_then(|()| unpack(&archive, &stage))
        .and_then(|()| check(&interpreter_in(&stage, version), version));
    let _ = fs::remove_file(&archive);
    if let Err(e) = result {
        let _ = fs::remove_dir_all(&stage);
        return Err(e);
    }

    let target = dir(local, version);
    let _ = fs::remove_dir_all(&target);
    if let Err(e) = fs::rename(&stage, &target) {
        let _ = fs::remove_dir_all(&stage);
        return Err(format!("cannot move Python into {}: {e}", target.display()));
    }
    Ok(interpreter_in(&target, version))
}

/// Downloads `url` to `part` with `curl`.
pub(crate) fn download(url: &str, part: &Path) -> Result<(), String> {
    let out = Command::new("curl")
        .args(["--silent", "--show-error", "--fail", "--location"])
        .args(["--max-time", &TIMEOUT_SECS.to_string()])
        .args([
            "--user-agent",
            &format!("Hyperlime/{}", env!("CARGO_PKG_VERSION")),
        ])
        .arg("--output")
        .arg(part)
        .arg(url)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("cannot run curl: {e}"))?;
    if !out.status.success() {
        let _ = fs::remove_file(part);
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!("download failed: {}", err.trim()));
    }
    Ok(())
}

/// Checks the file's SHA-256 against the pin.
pub(crate) fn verify(file: &Path, expected: &str) -> Result<(), String> {
    let mut f = File::open(file).map_err(|e| format!("cannot read the download: {e}"))?;
    let mut hash = Sha256::new();
    io::copy(&mut f, &mut hash).map_err(|e| format!("cannot read the download: {e}"))?;
    let got: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
    if got.eq_ignore_ascii_case(expected) {
        Ok(())
    } else {
        Err("the download does not match its checksum (not installed)".into())
    }
}

/// Unpacks a `.tar.gz` whose entries all live under one top-level folder
/// (`python/`) into `dest`, without that folder. Entries that would land
/// outside `dest` are refused.
pub(crate) fn unpack(archive: &Path, dest: &Path) -> Result<(), String> {
    let f = File::open(archive).map_err(|e| format!("cannot read the download: {e}"))?;
    let mut ar = tar::Archive::new(flate2::read::GzDecoder::new(BufReader::new(f)));
    ar.set_preserve_permissions(true);
    let bad = |e: io::Error| format!("cannot unpack the download: {e}");
    for entry in ar.entries().map_err(bad)? {
        let mut entry = entry.map_err(bad)?;
        let path = entry.path().map_err(bad)?.into_owned();
        let mut parts = path.components();
        if !matches!(parts.next(), Some(Component::Normal(_))) {
            return Err(format!("unsafe path in the download: {}", path.display()));
        }
        let rel: PathBuf = parts.collect();
        if rel.as_os_str().is_empty() {
            continue;
        }
        if rel.components().any(|c| !matches!(c, Component::Normal(_))) {
            return Err(format!("unsafe path in the download: {}", path.display()));
        }
        let kind = entry.header().entry_type();
        if !(kind.is_file() || kind.is_dir() || kind.is_symlink()) {
            return Err(format!(
                "unexpected entry in the download: {}",
                path.display()
            ));
        }
        let target = dest.join(&rel);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(bad)?;
        }
        entry.unpack(&target).map_err(bad)?;
    }
    Ok(())
}

/// Runs the unpacked interpreter once, to see that it starts and is the
/// version it should be.
fn check(python: &Path, version: Version) -> Result<(), String> {
    let out = Command::new(python)
        .arg("--version")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("the installed Python does not start: {e}"))?;
    let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
    // Python 3.8 and earlier print the version on stderr.
    text.push_str(&String::from_utf8_lossy(&out.stderr));
    let want = format!("Python {}", version.full());
    if out.status.success() && text.trim().starts_with(&want) {
        Ok(())
    } else {
        Err(format!(
            "the installed Python is not {want}: {}",
            text.trim()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_round_trip_through_their_ids() {
        for v in Version::ALL {
            assert_eq!(Version::parse(v.id()), Some(v));
            assert!(v.full().starts_with(v.id()));
        }
        assert_eq!(Version::parse(" 3.15\n"), Some(Version::V3_15));
        assert_eq!(Version::parse("3.9"), None);
        assert_eq!(Version::parse(""), None);
    }

    #[test]
    fn every_supported_platform_has_a_pin_except_3_8_on_windows_arm() {
        for (os, arch) in [
            ("macos", "aarch64"),
            ("macos", "x86_64"),
            ("windows", "x86_64"),
            ("linux", "x86_64"),
            ("linux", "aarch64"),
        ] {
            let t = triple(os, arch).unwrap();
            for v in Version::ALL {
                let sum = sha256(v, t).unwrap_or_else(|| panic!("no pin for {} on {t}", v.id()));
                assert_eq!(sum.len(), 64);
                assert!(sum.bytes().all(|b| b.is_ascii_hexdigit()));
            }
        }
        let arm = triple("windows", "aarch64").unwrap();
        assert!(sha256(Version::V3_8, arm).is_none());
        assert!(sha256(Version::V3_15, arm).is_some());
        assert_eq!(triple("freebsd", "x86_64"), None);
    }

    #[test]
    fn urls_escape_the_plus_in_the_file_name() {
        assert_eq!(
            archive_url("https://h/dl/", Version::V3_8, "aarch64-apple-darwin"),
            "https://h/dl/20241002/cpython-3.8.20%2B20241002-aarch64-apple-darwin-install_only_stripped.tar.gz"
        );
    }

    /// A distribution laid out like python-build-standalone's: everything
    /// under `python/`, the interpreter a script, `python3` a symlink.
    #[cfg(unix)]
    fn fake_archive(dir: &Path, version: Version, banner: &str) -> PathBuf {
        let file = dir.join("dist.tar.gz");
        let gz = flate2::write::GzEncoder::new(
            File::create(&file).unwrap(),
            flate2::Compression::fast(),
        );
        let mut b = tar::Builder::new(gz);
        let script = format!("#!/bin/sh\necho '{banner}'\n");
        let name = format!("python/bin/python{}", version.id());
        let mut h = tar::Header::new_gnu();
        h.set_size(script.len() as u64);
        h.set_mode(0o755);
        h.set_cksum();
        b.append_data(&mut h, &name, script.as_bytes()).unwrap();
        let mut l = tar::Header::new_gnu();
        l.set_entry_type(tar::EntryType::Symlink);
        l.set_size(0);
        l.set_mode(0o777);
        b.append_link(
            &mut l,
            "python/bin/python3",
            format!("python{}", version.id()),
        )
        .unwrap();
        let lib = b"print('hi')";
        let mut h = tar::Header::new_gnu();
        h.set_size(lib.len() as u64);
        h.set_mode(0o644);
        h.set_cksum();
        b.append_data(&mut h, "python/lib/site.py", &lib[..])
            .unwrap();
        b.into_inner().unwrap().finish().unwrap();
        file
    }

    #[cfg(unix)]
    fn sha_of(p: &Path) -> String {
        let mut hash = Sha256::new();
        io::copy(&mut File::open(p).unwrap(), &mut hash).unwrap();
        hash.finalize().iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn checksums_are_enforced() {
        let t = tempfile::tempdir().unwrap();
        let f = t.path().join("a");
        fs::write(&f, b"hello").unwrap();
        // sha256("hello")
        let hello = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";
        assert!(verify(&f, hello).is_ok());
        assert!(verify(&f, &hello.to_uppercase()).is_ok());
        assert!(verify(&f, &"0".repeat(64)).is_err());
        assert!(verify(&t.path().join("missing"), hello).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn installs_from_an_archive_next_to_the_other_version() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        let src = tempfile::tempdir().unwrap();
        let v = Version::V3_8;
        let archive = fake_archive(src.path(), v, &format!("Python {}", v.full()));
        let sum = sha_of(&archive);
        let url = format!("file://{}", archive.display());
        let local = t.path().join("Local");

        assert_eq!(installed(&local, v), None);
        let py = install_from(&local, v, &url, &sum).unwrap();
        assert_eq!(py, local.join("Python/3.8/bin/python3.8"));
        assert_eq!(installed(&local, v), Some(py.clone()));
        // Modes and links survive; the top-level folder is gone; no leftovers.
        assert_ne!(fs::metadata(&py).unwrap().permissions().mode() & 0o111, 0);
        assert!(local.join("Python/3.8/bin/python3").is_symlink());
        assert!(local.join("Python/3.8/lib/site.py").is_file());
        assert!(!local.join("Python/3.8/python").exists());
        let left: Vec<_> = fs::read_dir(local.join("Python"))
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(left, ["3.8"]);

        // The other version coexists; installing again downloads nothing.
        let w = Version::V3_15;
        let archive = fake_archive(src.path(), w, &format!("Python {}", w.full()));
        let url = format!("file://{}", archive.display());
        install_from(&local, w, &url, &sha_of(&archive)).unwrap();
        assert!(installed(&local, w).is_some() && installed(&local, v).is_some());
        assert_eq!(install(&local, v).unwrap(), py);
    }

    #[cfg(unix)]
    #[test]
    fn a_wrong_checksum_installs_nothing() {
        let t = tempfile::tempdir().unwrap();
        let src = tempfile::tempdir().unwrap();
        let v = Version::V3_8;
        let archive = fake_archive(src.path(), v, "Python 3.8.20");
        let url = format!("file://{}", archive.display());
        let local = t.path().join("Local");
        let err = install_from(&local, v, &url, &"0".repeat(64)).unwrap_err();
        assert!(err.contains("checksum"), "{err}");
        assert_eq!(installed(&local, v), None);
        assert_eq!(fs::read_dir(local.join("Python")).unwrap().count(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn an_interpreter_of_the_wrong_version_is_refused() {
        let t = tempfile::tempdir().unwrap();
        let src = tempfile::tempdir().unwrap();
        let v = Version::V3_8;
        let archive = fake_archive(src.path(), v, "Python 3.9.1");
        let sum = sha_of(&archive);
        let url = format!("file://{}", archive.display());
        let local = t.path().join("Local");
        let err = install_from(&local, v, &url, &sum).unwrap_err();
        assert!(err.contains("is not Python 3.8.20"), "{err}");
        assert_eq!(installed(&local, v), None);
        assert_eq!(fs::read_dir(local.join("Python")).unwrap().count(), 0);
    }

    #[test]
    fn archives_cannot_write_outside_the_target() {
        let t = tempfile::tempdir().unwrap();
        let file = t.path().join("evil.tar.gz");
        let gz = flate2::write::GzEncoder::new(
            File::create(&file).unwrap(),
            flate2::Compression::fast(),
        );
        let mut b = tar::Builder::new(gz);
        // `append_data` refuses `..`, so write the name into the header.
        let mut h = tar::Header::new_gnu();
        h.set_size(1);
        h.set_mode(0o644);
        h.as_old_mut().name[..16].copy_from_slice(b"python/../escape");
        h.set_cksum();
        b.append(&h, &b"x"[..]).unwrap();
        b.into_inner().unwrap().finish().unwrap();
        let dest = t.path().join("out");
        let err = unpack(&file, &dest).unwrap_err();
        assert!(err.contains("unsafe path"), "{err}");
        assert!(!t.path().join("escape").exists());
    }

    /// The real thing: downloads both Pythons from GitHub for this machine,
    /// unpacks them and runs them. Needs the network (`cargo test -p
    /// hyperlime -- --ignored real_pythons`).
    #[test]
    #[ignore]
    fn real_pythons_download_verify_and_run() {
        let t = tempfile::tempdir().unwrap();
        let local = t.path().join("Local");
        for v in available() {
            let py = install(&local, v).unwrap_or_else(|e| panic!("Python {}: {e}", v.id()));
            assert_eq!(installed(&local, v), Some(py.clone()));
            // The distribution is complete enough to run the plugin host's
            // imports.
            let ok = Command::new(&py)
                .args(["-c", "import ssl, json, zipimport, threading, sqlite3"])
                .status()
                .unwrap();
            assert!(ok.success(), "Python {} cannot import its stdlib", v.id());
        }
    }

    #[test]
    fn nothing_is_installed_in_an_empty_data_folder() {
        let t = tempfile::tempdir().unwrap();
        for v in Version::ALL {
            assert_eq!(installed(t.path(), v), None);
        }
    }
}
