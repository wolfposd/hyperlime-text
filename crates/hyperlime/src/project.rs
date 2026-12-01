//! `.sublime-project` files and the recent projects list.
//!
//! A project is a JSON file (comments allowed) with, among others:
//!
//! * `folders`: `[{path, name, folder_exclude_patterns, file_exclude_patterns,
//!   binary_file_patterns, index_exclude_patterns, follow_symlinks}]`; `path`
//!   is relative to the project file (or absolute / `~/…`);
//! * `settings`: the project layer of the settings (applied through
//!   `SettingsStore`);
//! * `build_systems`: inline build systems, added to the build list;
//! * anything else (`debugger`, `SublimeLinter`, …): kept untouched when the
//!   project is written back.
//!
//! Saving a project rewrites the file as plain JSON (comments are lost).
//! The window state of a project lives next to it in
//! `<name>.sublime-workspace` (see [`crate::workspace`]).

use std::io;
use std::path::{Component, Path, PathBuf};

use serde_json::{Map, Value};

use crate::session::canon;

/// Extension of project files.
pub const PROJECT_EXT: &str = "sublime-project";
/// Extension of workspace files.
pub const WORKSPACE_EXT: &str = "sublime-workspace";
/// Most entries the recent list keeps.
pub const MAX_RECENT: usize = 20;

/// Commands (window scope) the session carries out for projects.
pub const COMMANDS: &[&str] = &[
    "prompt_open_project_or_workspace",
    "open_project_or_workspace",
    "prompt_select_workspace",
    "save_project_and_workspace",
    "save_project_as",
    "close_project",
    "add_folder_to_project",
    "remove_folder",
    "edit_project",
];

/// True if `p` names a `.sublime-project` file.
pub fn is_project_file(p: &Path) -> bool {
    p.extension().is_some_and(|e| e == PROJECT_EXT)
}

/// One entry of a project's `folders`.
#[derive(Clone, Debug, PartialEq)]
pub struct FolderSpec {
    /// The folder, absolute and symlink-free where possible.
    pub path: PathBuf,
    /// Name shown in the sidebar instead of the folder name.
    pub name: Option<String>,
    /// Extra folder name globs hidden everywhere.
    pub folder_exclude_patterns: Vec<String>,
    /// Extra file name globs hidden everywhere.
    pub file_exclude_patterns: Vec<String>,
    /// Extra file globs left out of Goto Anything and find in files.
    pub binary_file_patterns: Vec<String>,
    /// Extra globs left out of the index (Goto Anything, find in files).
    pub index_exclude_patterns: Vec<String>,
    /// Follow symlinks while walking the folder (kept, not acted on yet).
    pub follow_symlinks: bool,
    /// The entry as it was in the file (written back unchanged).
    raw: Value,
}

impl FolderSpec {
    /// A folder with no options.
    pub fn plain(path: PathBuf) -> FolderSpec {
        FolderSpec {
            path,
            name: None,
            folder_exclude_patterns: Vec::new(),
            file_exclude_patterns: Vec::new(),
            binary_file_patterns: Vec::new(),
            index_exclude_patterns: Vec::new(),
            follow_symlinks: false,
            raw: Value::Null,
        }
    }

    fn from_json(entry: &Value, dir: &Path) -> Option<FolderSpec> {
        let path = entry.get("path").and_then(Value::as_str)?;
        let list = |key: &str| -> Vec<String> {
            entry
                .get(key)
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default()
        };
        Some(FolderSpec {
            path: canon(&resolve(path, dir)),
            name: entry
                .get("name")
                .and_then(Value::as_str)
                .filter(|n| !n.is_empty())
                .map(str::to_owned),
            folder_exclude_patterns: list("folder_exclude_patterns"),
            file_exclude_patterns: list("file_exclude_patterns"),
            binary_file_patterns: list("binary_file_patterns"),
            index_exclude_patterns: list("index_exclude_patterns"),
            follow_symlinks: entry
                .get("follow_symlinks")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            raw: entry.clone(),
        })
    }
}

/// A parsed `.sublime-project`.
#[derive(Clone, Debug, PartialEq)]
pub struct Project {
    /// The project file.
    pub file: PathBuf,
    /// Every top-level key of the file (`folders` is regenerated on write).
    pub raw: Map<String, Value>,
    /// The folders.
    pub folders: Vec<FolderSpec>,
}

impl Project {
    /// A project with no folders that will be saved to `file`.
    pub fn empty(file: &Path) -> Project {
        Project {
            file: std::path::absolute(file).unwrap_or_else(|_| file.to_path_buf()),
            raw: Map::new(),
            folders: Vec::new(),
        }
    }

    /// Parses `text` (JSON with comments) as the project stored in `file`.
    pub fn parse(text: &str, file: &Path) -> Result<Project, String> {
        let file = std::path::absolute(file).unwrap_or_else(|_| file.to_path_buf());
        let dir = file.parent().unwrap_or(Path::new(".")).to_path_buf();
        let value = hl_resources::format::parse_json(text).map_err(|e| e.to_string())?;
        let Value::Object(raw) = value else {
            return Err("a project must be a JSON object".into());
        };
        let folders = raw
            .get("folders")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|e| FolderSpec::from_json(e, &dir))
                    .collect()
            })
            .unwrap_or_default();
        Ok(Project { file, raw, folders })
    }

    /// Reads and parses `file`.
    pub fn load(file: &Path) -> Result<Project, String> {
        let text = std::fs::read_to_string(file)
            .map_err(|e| format!("cannot read {}: {e}", file.display()))?;
        Self::parse(&text, file).map_err(|e| format!("{}: {e}", file.display()))
    }

    /// The directory holding the project file.
    pub fn dir(&self) -> &Path {
        self.file.parent().unwrap_or(Path::new("."))
    }

    /// The project's name: the file name without extension.
    pub fn name(&self) -> String {
        self.file
            .file_stem()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned())
    }

    /// `<name>.sublime-workspace` next to the project file.
    pub fn workspace_file(&self) -> PathBuf {
        self.file.with_extension(WORKSPACE_EXT)
    }

    /// The whole project as a value (what the settings store reads its
    /// `"settings"` layer from).
    pub fn as_value(&self) -> Value {
        Value::Object(self.raw.clone())
    }

    /// The inline build systems, each with its display name.
    pub fn build_systems(&self) -> Vec<hl_build::BuildSystem> {
        let Some(list) = self.raw.get("build_systems").and_then(Value::as_array) else {
            return Vec::new();
        };
        list.iter()
            .filter_map(|v| {
                let mut s = hl_build::BuildSystem::parse(&v.to_string()).ok()?;
                if s.name.is_none() {
                    s.name = Some("Project Build".into());
                }
                Some(s)
            })
            .collect()
    }

    /// The spec of the folder `path` (compared symlink-free).
    pub fn folder(&self, path: &Path) -> Option<&FolderSpec> {
        let want = canon(path);
        self.folders.iter().find(|f| f.path == want)
    }

    /// Makes the folder list `paths`: known folders keep their options, new
    /// ones get none.
    pub fn set_folders(&mut self, paths: &[PathBuf]) {
        let old = std::mem::take(&mut self.folders);
        for p in paths {
            let spec = old
                .iter()
                .find(|f| f.path == *p)
                .cloned()
                .unwrap_or_else(|| FolderSpec::plain(p.clone()));
            self.folders.push(spec);
        }
    }

    /// The file's text: pretty JSON, `folders` written relative to the
    /// project file where possible.
    pub fn to_json_text(&self) -> String {
        let dir = self.dir().to_path_buf();
        let folders: Vec<Value> = self
            .folders
            .iter()
            .map(|f| {
                if let Value::Object(_) = f.raw {
                    // Unchanged entries keep their spelling.
                    let mut raw = f.raw.clone();
                    let was = raw.get("path").and_then(Value::as_str).unwrap_or("");
                    if canon(&resolve(was, &dir)) != f.path {
                        raw["path"] = Value::String(relative(&dir, &f.path));
                    }
                    raw
                } else {
                    let mut m = Map::new();
                    m.insert("path".into(), Value::String(relative(&dir, &f.path)));
                    Value::Object(m)
                }
            })
            .collect();
        let mut out = self.raw.clone();
        out.insert("folders".into(), Value::Array(folders));
        let mut text = serde_json::to_string_pretty(&Value::Object(out)).unwrap_or_default();
        text.push('\n');
        text
    }

    /// Writes the project file (atomically).
    pub fn save(&self) -> io::Result<()> {
        if let Some(d) = self.file.parent() {
            std::fs::create_dir_all(d)?;
        }
        crate::document::atomic_write(&self.file, self.to_json_text().as_bytes())
    }
}

/// `path` as written in a project: `~/` expanded, relative ones against
/// `dir`.
fn resolve(path: &str, dir: &Path) -> PathBuf {
    let p = if let Some(rest) = path.strip_prefix("~/")
        && let Some(home) = dirs::home_dir()
    {
        home.join(rest)
    } else {
        PathBuf::from(path)
    };
    if p.is_absolute() { p } else { dir.join(p) }
}

/// `target` relative to `base` with `/` separators (`.` for the same
/// directory); absolute when they share no root.
fn relative(base: &Path, target: &Path) -> String {
    let b: Vec<Component> = base.components().collect();
    let t: Vec<Component> = target.components().collect();
    let common = b.iter().zip(&t).take_while(|(x, y)| x == y).count();
    if common == 0 {
        return target.to_string_lossy().replace('\\', "/");
    }
    let mut parts: Vec<String> = Vec::new();
    for _ in common..b.len() {
        parts.push("..".into());
    }
    for c in &t[common..] {
        parts.push(c.as_os_str().to_string_lossy().into_owned());
    }
    if parts.is_empty() {
        ".".into()
    } else {
        parts.join("/")
    }
}

// ---- recent list ---------------------------------------------------------

/// What a recent entry opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecentKind {
    /// A `.sublime-project` file.
    Project,
    /// A plain folder.
    Folder,
}

/// One recently opened project or folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recent {
    /// What it is.
    pub kind: RecentKind,
    /// Its path.
    pub path: PathBuf,
}

impl Recent {
    /// The label shown in Quick Switch Project: the name and where it is.
    pub fn label(&self) -> String {
        let name = match self.kind {
            RecentKind::Project => self.path.file_stem(),
            RecentKind::Folder => self.path.file_name(),
        }
        .map_or_else(
            || self.path.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        );
        let parent = self.path.parent().map_or_else(String::new, |p| {
            let s = p.to_string_lossy().into_owned();
            match dirs::home_dir().and_then(|h| p.strip_prefix(h).ok().map(Path::to_path_buf)) {
                Some(rel) => format!("~/{}", rel.to_string_lossy()),
                None => s,
            }
        });
        match self.kind {
            RecentKind::Project => format!("{name}  ({parent})"),
            RecentKind::Folder => format!("{name}/  ({parent})"),
        }
    }
}

/// The recent projects and folders, most recent first, at most
/// [`MAX_RECENT`], kept in `Local/Recent.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Recents {
    items: Vec<Recent>,
}

impl Recents {
    /// Reads the list; a missing or broken file gives an empty one.
    pub fn load(file: &Path) -> Recents {
        let Ok(text) = std::fs::read_to_string(file) else {
            return Recents::default();
        };
        let Ok(v) = serde_json::from_str::<Value>(&text) else {
            return Recents::default();
        };
        let items = v
            .get("recent")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|e| {
                        let path = PathBuf::from(e.get("path")?.as_str()?);
                        let kind = match e.get("kind")?.as_str()? {
                            "project" => RecentKind::Project,
                            "folder" => RecentKind::Folder,
                            _ => return None,
                        };
                        Some(Recent { kind, path })
                    })
                    .take(MAX_RECENT)
                    .collect()
            })
            .unwrap_or_default();
        Recents { items }
    }

    /// Writes the list (atomically).
    pub fn save(&self, file: &Path) -> io::Result<()> {
        let items: Vec<Value> = self
            .items
            .iter()
            .map(|r| {
                serde_json::json!({
                    "kind": match r.kind { RecentKind::Project => "project", RecentKind::Folder => "folder" },
                    "path": r.path.to_string_lossy(),
                })
            })
            .collect();
        if let Some(d) = file.parent() {
            std::fs::create_dir_all(d)?;
        }
        let text = serde_json::to_string_pretty(&serde_json::json!({ "recent": items }))
            .unwrap_or_default();
        crate::document::atomic_write(file, text.as_bytes())
    }

    /// Moves (or adds) `path` to the front.
    pub fn touch(&mut self, kind: RecentKind, path: &Path) {
        let r = Recent {
            kind,
            path: path.to_path_buf(),
        };
        self.items.retain(|x| *x != r);
        self.items.insert(0, r);
        self.items.truncate(MAX_RECENT);
    }

    /// The entries, most recent first.
    pub fn items(&self) -> &[Recent] {
        &self.items
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: &str = r#"
    // a project
    {
        "folders": [
            { "path": "src", "name": "Source",
              "folder_exclude_patterns": ["target", "node_modules"],
              "file_exclude_patterns": ["*.log"], /* block */
              "binary_file_patterns": ["*.bin"],
              "index_exclude_patterns": ["*.map"],
              "follow_symlinks": true },
            { "path": "." },
            { "path": "../other" },
            { "name": "no path" }
        ],
        "settings": { "tab_size": 2, },
        "build_systems": [
            { "name": "Mk", "cmd": ["make", "$project_name"] },
            { "cmd": ["true"] }
        ],
        "debugger": { "x": 1 },
    }
    "#;

    #[test]
    fn parses_comments_relative_paths_names_and_excludes() {
        let t = tempfile::tempdir().unwrap();
        let dir = canon(t.path());
        std::fs::create_dir_all(dir.join("src")).unwrap();
        let file = dir.join("app.sublime-project");
        let p = Project::parse(TEXT, &file).unwrap();
        assert_eq!(p.name(), "app");
        assert_eq!(p.workspace_file(), dir.join("app.sublime-workspace"));
        assert_eq!(p.folders.len(), 3, "entries without a path are skipped");
        let f = &p.folders[0];
        assert_eq!(f.path, dir.join("src"));
        assert_eq!(f.name.as_deref(), Some("Source"));
        assert_eq!(f.folder_exclude_patterns, ["target", "node_modules"]);
        assert_eq!(f.file_exclude_patterns, ["*.log"]);
        assert_eq!(f.binary_file_patterns, ["*.bin"]);
        assert_eq!(f.index_exclude_patterns, ["*.map"]);
        assert!(f.follow_symlinks);
        assert_eq!(p.folders[1].path, dir);
        assert!(p.folders[2].path.ends_with("other"));
        assert_eq!(
            p.folder(&dir.join("src")).map(|f| f.name.clone()),
            Some(f.name.clone())
        );
        assert!(p.raw.contains_key("debugger"));
        let bs = p.build_systems();
        assert_eq!(bs.len(), 2);
        assert_eq!(bs[0].name.as_deref(), Some("Mk"));
        assert_eq!(bs[1].name.as_deref(), Some("Project Build"));
    }

    #[test]
    fn rejects_non_objects_and_bad_json() {
        let f = Path::new("/x/a.sublime-project");
        assert!(Project::parse("[1]", f).is_err());
        assert!(Project::parse("{", f).is_err());
        assert!(Project::parse("{}", f).unwrap().folders.is_empty());
    }

    #[test]
    fn write_back_keeps_unknown_keys_and_relative_paths() {
        let t = tempfile::tempdir().unwrap();
        let dir = canon(t.path());
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::create_dir_all(dir.join("lib")).unwrap();
        let file = dir.join("app.sublime-project");
        let mut p = Project::parse(TEXT, &file).unwrap();
        p.set_folders(&[dir.join("src"), dir.join("lib")]);
        p.save().unwrap();
        let back = Project::load(&file).unwrap();
        assert_eq!(back.folders.len(), 2);
        assert_eq!(back.folders[0].name.as_deref(), Some("Source"));
        assert_eq!(back.folders[1].path, dir.join("lib"));
        assert_eq!(back.raw["debugger"], serde_json::json!({"x": 1}));
        assert_eq!(back.raw["settings"]["tab_size"], 2);
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains("\"path\": \"lib\""), "{text}");
    }

    #[test]
    fn relative_paths() {
        let b = Path::new("/a/b");
        assert_eq!(relative(b, Path::new("/a/b")), ".");
        assert_eq!(relative(b, Path::new("/a/b/c/d")), "c/d");
        assert_eq!(relative(b, Path::new("/a/x")), "../x");
    }

    #[test]
    fn recents_are_most_recent_first_unique_and_capped() {
        let t = tempfile::tempdir().unwrap();
        let file = t.path().join("Local/Recent.json");
        let mut r = Recents::load(&file);
        assert!(r.items().is_empty());
        for i in 0..25 {
            r.touch(RecentKind::Folder, Path::new(&format!("/f/{i}")));
        }
        r.touch(RecentKind::Project, Path::new("/p/a.sublime-project"));
        r.touch(RecentKind::Folder, Path::new("/f/20"));
        assert_eq!(r.items().len(), MAX_RECENT);
        assert_eq!(r.items()[0].path, Path::new("/f/20"));
        assert_eq!(r.items()[1].kind, RecentKind::Project);
        assert_eq!(
            r.items()
                .iter()
                .filter(|x| x.path == Path::new("/f/20"))
                .count(),
            1
        );
        r.save(&file).unwrap();
        assert_eq!(Recents::load(&file), r);
        assert!(r.items()[1].label().starts_with("a  ("));
    }
}
