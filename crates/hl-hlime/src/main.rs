//! `hlime`: the command-line launcher shipped next to Hyperlime.
//!
//! It runs the `hyperlime` program it was installed with, passing its
//! arguments, standard streams and exit code through. `hyperlime` sends
//! them to a running instance (opening files, `--wait`, `-`, ...); with
//! none running it starts the app as a separate process, because the
//! launcher waits for it (`HYPERLIME_CLI` tells it so). On Windows this is
//! the console program, `hyperlime.exe` being a GUI one that a terminal
//! would not wait for.
//!
//! Where `hyperlime` is looked for, in order: next to the launcher; the
//! macOS bundle layout (`Contents/SharedSupport/bin/hlime` →
//! `Contents/MacOS/hyperlime`); `../lib/hyperlime/` (Linux packages that
//! put the launcher in `bin/`); then `PATH`. `HYPERLIME_BIN` overrides it.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

/// The variable `hyperlime` checks to know a launcher waits for it.
const LAUNCHER_ENV: &str = "HYPERLIME_CLI";

fn exe_name() -> &'static str {
    if cfg!(windows) {
        "hyperlime.exe"
    } else {
        "hyperlime"
    }
}

/// The places `hyperlime` may be, relative to the launcher at `launcher`.
fn candidates(launcher: &Path) -> Vec<PathBuf> {
    let name = exe_name();
    let Some(dir) = launcher.parent() else {
        return Vec::new();
    };
    let mut out = vec![dir.join(name)];
    if let Some(contents) = dir.parent().and_then(Path::parent) {
        // Hyperlime.app/Contents/SharedSupport/bin/hlime
        out.push(contents.join("MacOS").join(name));
    }
    if let Some(prefix) = dir.parent() {
        // /usr/bin/hlime -> /usr/lib/hyperlime/hyperlime
        out.push(prefix.join("lib").join("hyperlime").join(name));
    }
    out
}

/// `hyperlime` on `path` (a `PATH`-style list).
fn on_path(path: &OsString) -> Option<PathBuf> {
    std::env::split_paths(path)
        .map(|d| d.join(exe_name()))
        .find(|p| p.is_file())
}

fn find_hyperlime() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("HYPERLIME_BIN") {
        return Some(PathBuf::from(p));
    }
    let launcher = std::env::current_exe().ok()?;
    // Follow a symlinked launcher (/usr/local/bin/hlime -> the bundle).
    let launcher = std::fs::canonicalize(&launcher).unwrap_or(launcher);
    candidates(&launcher)
        .into_iter()
        .find(|p| p.is_file())
        .or_else(|| on_path(&std::env::var_os("PATH")?))
}

fn main() -> ExitCode {
    let Some(exe) = find_hyperlime() else {
        eprintln!("subl: cannot find the hyperlime program (set HYPERLIME_BIN)");
        return ExitCode::from(127);
    };
    match Command::new(&exe)
        .args(std::env::args_os().skip(1))
        .env(LAUNCHER_ENV, "1")
        .status()
    {
        Ok(s) => match s.code() {
            Some(c) => ExitCode::from(u8::try_from(c).unwrap_or(1)),
            None => ExitCode::FAILURE,
        },
        Err(e) => {
            eprintln!("subl: cannot run {}: {e}", exe.display());
            ExitCode::from(126)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn looks_next_to_itself_then_in_the_bundle_and_lib_layouts() {
        let c = candidates(Path::new(
            "/A/Hyperlime.app/Contents/SharedSupport/bin/hlime",
        ));
        let n = exe_name();
        assert_eq!(
            c[0],
            Path::new("/A/Hyperlime.app/Contents/SharedSupport/bin").join(n)
        );
        assert_eq!(c[1], Path::new("/A/Hyperlime.app/Contents/MacOS").join(n));
        let c = candidates(Path::new("/usr/bin/hlime"));
        assert_eq!(c[0], Path::new("/usr/bin").join(n));
        assert!(c.contains(&Path::new("/usr/lib/hyperlime").join(n)));
    }

    #[test]
    fn finds_hyperlime_on_path() {
        let t = tempfile::tempdir().unwrap();
        let bin = t.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let path = std::env::join_paths([t.path().join("empty"), bin.clone()]).unwrap();
        assert_eq!(on_path(&path), None);
        std::fs::write(bin.join(exe_name()), "").unwrap();
        assert_eq!(on_path(&path), Some(bin.join(exe_name())));
    }
}
