//! The plugin host's Python files, embedded at build time (see `build.rs`)
//! and written out before the host starts.

use std::io;
use std::path::{Path, PathBuf};

/// `(relative path, contents)` of every `plugin_host/*.py` and
/// `plugin_host/Default/*.py`.
pub const HOST_FILES: &[(&str, &str)] = include!(concat!(env!("OUT_DIR"), "/plugin_host_files.rs"));

/// Writes the host files into `dir` (rewriting ones that differ) and returns
/// it.
pub fn install(dir: &Path) -> io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    for (name, text) in HOST_FILES {
        let p = dir.join(name);
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent)?;
        }
        if std::fs::read_to_string(&p).ok().as_deref() != Some(*text) {
            std::fs::write(&p, text)?;
        }
    }
    Ok(dir.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installs_every_embedded_file_once() {
        let t = tempfile::tempdir().unwrap();
        let dir = install(&t.path().join("host")).unwrap();
        for (n, text) in HOST_FILES {
            assert_eq!(std::fs::read_to_string(dir.join(n)).unwrap(), *text);
        }
        // Idempotent.
        install(&dir).unwrap();
    }
}
