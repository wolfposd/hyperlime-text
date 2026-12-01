//! Package discovery and the virtual resource overlay.
//!
//! Resources are addressed by virtual paths of the form
//! `Packages/<PackageName>/<relative/path>` with forward slashes.
//!
//! # Override rules
//!
//! * A zip in `installed` named like a zip in `builtin` (`Foo.sublime-package`)
//!   **replaces** the builtin one entirely.
//! * A loose file `packages/<Pkg>/<path>` **overrides** the same path inside the
//!   package's zip; the zip's other files stay visible.
//! * A loose folder without a zip is a package of its own.
//!
//! # Ordering
//!
//! Packages are ordered `Default` first, then all others sorted
//! case-insensitively by name (ties broken by exact name), then `User` last.
//! Inside a package, resources are ordered by relative path (byte order).

use crate::{Error, Result, format};
use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

/// Directories that are scanned for packages. Missing directories are ignored.
#[derive(Debug, Clone, Default)]
pub struct PackageRoots {
    /// Directory of bundled `.sublime-package` zips.
    pub builtin: Option<PathBuf>,
    /// The "Installed Packages" directory of `.sublime-package` zips.
    pub installed: Option<PathBuf>,
    /// The "Packages" directory of loose package folders.
    pub packages: Option<PathBuf>,
}

#[derive(Debug, Clone)]
enum Source {
    Zip { archive: PathBuf, entry: String },
    File(PathBuf),
    Embedded(&'static [u8]),
}

#[derive(Debug, Clone)]
struct Package {
    name: String,
    files: BTreeMap<String, Source>,
}

/// A scanned, merged view of all packages.
#[derive(Debug, Default)]
pub struct PackageSet {
    roots: PackageRoots,
    packages: Vec<Package>,
    scan_errors: Vec<Error>,
    embedded: Vec<EmbeddedPackage>,
}

/// An in-memory package registered with [`PackageSet::add_embedded`].
#[derive(Debug, Clone)]
struct EmbeddedPackage {
    name: String,
    files: Vec<(String, &'static [u8])>,
}

const EXT: &str = ".sublime-package";

fn io_err(path: &Path, source: std::io::Error) -> Error {
    Error::Io {
        path: path.to_owned(),
        source,
    }
}

/// Lists directory entries; a missing directory yields an empty list.
fn read_dir_sorted(dir: &Path) -> Result<Vec<PathBuf>> {
    let rd = match fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(io_err(dir, e)),
    };
    let mut v = Vec::new();
    for e in rd {
        v.push(e.map_err(|e| io_err(dir, e))?.path());
    }
    v.sort();
    Ok(v)
}

fn zips_in(dir: &Option<PathBuf>) -> Result<BTreeMap<String, PathBuf>> {
    let mut m = BTreeMap::new();
    if let Some(dir) = dir {
        for p in read_dir_sorted(dir)? {
            let Some(fname) = p.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if let Some(name) = fname.strip_suffix(EXT).filter(|n| !n.is_empty()) {
                if p.is_file() {
                    m.insert(name.to_owned(), p);
                }
            }
        }
    }
    Ok(m)
}

fn zip_files(path: &Path) -> std::result::Result<BTreeMap<String, Source>, Error> {
    let zerr = |m: String| Error::Zip {
        path: path.to_owned(),
        message: m,
    };
    let f = fs::File::open(path).map_err(|e| io_err(path, e))?;
    let mut za = zip::ZipArchive::new(f).map_err(|e| zerr(e.to_string()))?;
    let mut files = BTreeMap::new();
    for i in 0..za.len() {
        let entry = za.by_index_raw(i).map_err(|e| zerr(e.to_string()))?;
        if entry.is_dir() {
            continue;
        }
        let name = entry.name().map_err(|e| zerr(e.to_string()))?;
        let raw = name.replace('\\', "/");
        let rel = raw.trim_start_matches('/').to_owned();
        if rel.is_empty() || rel.split('/').any(|c| c == "..") {
            continue;
        }
        files.insert(
            rel,
            Source::Zip {
                archive: path.to_owned(),
                entry: name.into_owned(),
            },
        );
    }
    Ok(files)
}

fn walk(dir: &Path, prefix: &str, out: &mut BTreeMap<String, Source>) -> Result<()> {
    for p in read_dir_sorted(dir)? {
        let Some(name) = p.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let rel = if prefix.is_empty() {
            name.to_owned()
        } else {
            format!("{prefix}/{name}")
        };
        if p.is_dir() {
            walk(&p, &rel, out)?;
        } else if p.is_file() {
            out.insert(rel, Source::File(p));
        }
    }
    Ok(())
}

fn order_key(name: &str) -> (u8, String, String) {
    let rank = match name {
        "Default" => 0,
        "User" => 2,
        _ => 1,
    };
    (rank, name.to_lowercase(), name.to_owned())
}

/// Adds the files of `pkg` that no existing package file already provides,
/// then restores the package order.
fn merge_embedded(packages: &mut Vec<Package>, pkg: &EmbeddedPackage) {
    let idx = match packages.iter().position(|p| p.name == pkg.name) {
        Some(i) => i,
        None => {
            packages.push(Package {
                name: pkg.name.clone(),
                files: BTreeMap::new(),
            });
            packages.len() - 1
        }
    };
    for (path, bytes) in &pkg.files {
        packages[idx]
            .files
            .entry(path.clone())
            .or_insert(Source::Embedded(bytes));
    }
    packages.sort_by_key(|p| order_key(&p.name));
}

impl PackageSet {
    /// Scans the given roots and builds the overlay.
    ///
    /// Missing directories are skipped. A corrupt zip does not abort the
    /// scan: the package is skipped and the problem is available through
    /// [`PackageSet::scan_errors`]. Other I/O failures are returned.
    pub fn scan(roots: &PackageRoots) -> Result<PackageSet> {
        let mut scan_errors = Vec::new();
        let mut zips = zips_in(&roots.builtin)?;
        zips.extend(zips_in(&roots.installed)?); // installed replaces builtin
        let mut pkgs: BTreeMap<String, BTreeMap<String, Source>> = BTreeMap::new();
        for (name, path) in zips {
            match zip_files(&path) {
                Ok(f) => {
                    pkgs.insert(name, f);
                }
                Err(e) => scan_errors.push(e),
            }
        }
        if let Some(dir) = &roots.packages {
            for p in read_dir_sorted(dir)? {
                let Some(name) = p.file_name().and_then(|s| s.to_str()) else {
                    continue;
                };
                if !p.is_dir() {
                    continue;
                }
                walk(&p, "", pkgs.entry(name.to_owned()).or_default())?;
            }
        }
        let mut packages: Vec<Package> = pkgs
            .into_iter()
            .filter(|(_, f)| !f.is_empty())
            .map(|(name, files)| Package { name, files })
            .collect();
        packages.sort_by_key(|p| order_key(&p.name));
        Ok(PackageSet {
            roots: roots.clone(),
            packages,
            scan_errors,
            embedded: Vec::new(),
        })
    }

    /// Registers an in-memory package (for example one compiled into the
    /// application with `include_bytes!`). `files` are `(relative path,
    /// contents)` pairs with forward slashes.
    ///
    /// Embedded files have the **lowest precedence**: a zip or loose file with
    /// the same virtual path hides them, while embedded files at other paths
    /// stay visible. Registering the same package name twice keeps the first
    /// contents for a path. Embedded packages survive [`rescan`](Self::rescan)
    /// and are ordered like any other package (`Default` first, `User` last).
    pub fn add_embedded(&mut self, name: &str, files: &[(&str, &'static [u8])]) {
        self.embedded.push(EmbeddedPackage {
            name: name.to_owned(),
            files: files.iter().map(|(p, b)| ((*p).to_owned(), *b)).collect(),
        });
        let last = self.embedded.len() - 1;
        let pkg = self.embedded[last].clone();
        merge_embedded(&mut self.packages, &pkg);
    }

    /// Re-scans the same roots, replacing the contents. Embedded packages
    /// are kept.
    pub fn rescan(&mut self) -> Result<()> {
        let mut fresh = PackageSet::scan(&self.roots.clone())?;
        for pkg in &self.embedded {
            merge_embedded(&mut fresh.packages, pkg);
        }
        fresh.embedded = std::mem::take(&mut self.embedded);
        *self = fresh;
        Ok(())
    }

    /// Non-fatal problems met during the last scan (e.g. corrupt zips).
    pub fn scan_errors(&self) -> &[Error] {
        &self.scan_errors
    }

    /// Package names in overlay order.
    pub fn package_names(&self) -> impl Iterator<Item = &str> {
        self.packages.iter().map(|p| p.name.as_str())
    }

    /// Relative paths of a package's files, in path order.
    pub(crate) fn package_files<'a>(&'a self, name: &str) -> Option<impl Iterator<Item = &'a str>> {
        self.packages
            .iter()
            .find(|p| p.name == name)
            .map(|p| p.files.keys().map(String::as_str))
    }

    /// All resources as virtual paths, in package order then path order.
    pub fn list_resources(&self) -> Vec<String> {
        self.collect(|_| true)
    }

    /// Resources whose **file name** matches the glob `pattern`
    /// (`*`, `?` and `[...]` classes; case-sensitive), in package order then
    /// path order.
    pub fn find_resources(&self, pattern: &str) -> Vec<String> {
        self.collect(|rel| glob_match(pattern, rel.rsplit('/').next().unwrap_or(rel)))
    }

    fn collect(&self, keep: impl Fn(&str) -> bool) -> Vec<String> {
        let mut out = Vec::new();
        for p in &self.packages {
            for rel in p.files.keys().filter(|r| keep(r)) {
                out.push(format!("Packages/{}/{}", p.name, rel));
            }
        }
        out
    }

    fn lookup(&self, virtual_path: &str) -> Option<&Source> {
        let rest = virtual_path.strip_prefix("Packages/")?;
        let (pkg, rel) = rest.split_once('/')?;
        self.packages.iter().find(|p| p.name == pkg)?.files.get(rel)
    }

    /// Reads a resource as UTF-8 text, stripping a leading BOM.
    pub fn load_resource(&self, virtual_path: &str) -> Result<String> {
        let bytes = self.load_binary_resource(virtual_path)?;
        String::from_utf8(bytes)
            .map(|s| format::strip_bom(&s).to_owned())
            .map_err(|_| Error::Utf8(virtual_path.to_owned()))
    }

    /// Reads a resource's raw bytes.
    pub fn load_binary_resource(&self, virtual_path: &str) -> Result<Vec<u8>> {
        match self.lookup(virtual_path) {
            None => Err(Error::NotFound(virtual_path.to_owned())),
            Some(Source::File(p)) => fs::read(p).map_err(|e| io_err(p, e)),
            Some(Source::Embedded(b)) => Ok(b.to_vec()),
            Some(Source::Zip { archive, entry }) => {
                let f = fs::File::open(archive).map_err(|e| io_err(archive, e))?;
                let zerr = |m: String| Error::Zip {
                    path: archive.clone(),
                    message: m,
                };
                let mut za = zip::ZipArchive::new(f).map_err(|e| zerr(e.to_string()))?;
                let mut e = za.by_name(entry).map_err(|e| zerr(e.to_string()))?;
                let mut buf = Vec::new();
                e.read_to_end(&mut buf).map_err(|e| io_err(archive, e))?;
                Ok(buf)
            }
        }
    }
}

/// Minimal glob: `*` any run, `?` one char, `[abc]`/`[a-z]`/`[!x]` classes.
pub(crate) fn glob_match(pat: &str, text: &str) -> bool {
    fn go(p: &[char], t: &[char]) -> bool {
        match p.first() {
            None => t.is_empty(),
            Some('*') => (0..=t.len()).any(|i| go(&p[1..], &t[i..])),
            Some('?') => !t.is_empty() && go(&p[1..], &t[1..]),
            Some('[') => {
                let Some(end) = p.iter().skip(2).position(|&c| c == ']').map(|i| i + 2) else {
                    return !t.is_empty() && t[0] == '[' && go(&p[1..], &t[1..]);
                };
                let Some(&c) = t.first() else { return false };
                let (neg, set) = match p[1] {
                    '!' | '^' => (true, &p[2..end]),
                    _ => (false, &p[1..end]),
                };
                let mut hit = false;
                let mut i = 0;
                while i < set.len() {
                    if i + 2 < set.len() && set[i + 1] == '-' {
                        hit |= (set[i]..=set[i + 2]).contains(&c);
                        i += 3;
                    } else {
                        hit |= set[i] == c;
                        i += 1;
                    }
                }
                hit != neg && go(&p[end + 1..], &t[1..])
            }
            Some(&c) => t.first() == Some(&c) && go(&p[1..], &t[1..]),
        }
    }
    let p: Vec<char> = pat.chars().collect();
    let t: Vec<char> = text.chars().collect();
    go(&p, &t)
}
