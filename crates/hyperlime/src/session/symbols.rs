//! The window's side of the project symbol index (see
//! [`crate::symbol_index`]): keeping it pointed at the folders and
//! settings, re-indexing saved files, lookups that merge in the open files
//! (their current, possibly unsaved text wins over the index), and the
//! commands built on them: `goto_definition`, `goto_reference` and
//! `goto_symbol_in_project`. Several results open a quick panel (the
//! `show_locations` shell request); choosing one opens the file at the
//! symbol ([`Session::open_location`]).

use std::path::{Path, PathBuf};
use std::time::Duration;

use hl_selection::Selection;
use hl_text::Region;
use serde_json::{Value, json};

use super::Session;
use crate::highlight_worker::SYMBOL_TIMEOUT;
use crate::symbol_index::{self, Config, Location, SymbolIndex, Which};
use crate::window::DocId;

/// Rows per section of the definitions popup.
const MAX_HOVER_ROWS: usize = 10;

pub(crate) fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Where lookups look (`sublime.SymbolSource`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// The index and the open files.
    Any,
    /// The index only (open files as last saved).
    Index,
    /// The open files only.
    OpenFiles,
}

impl Session {
    /// Points the symbol index at the window's folders and the index
    /// settings (`index_files`, `index_exclude_patterns`, `index_cache`),
    /// starting or stopping it. Cheap unless the folders changed or `force`
    /// (after a settings reload).
    pub fn sync_symbol_index(&mut self, force: bool) {
        let folders = &self.window.folders;
        if !force && self.index_folders.as_ref() == Some(folders) {
            return;
        }
        self.index_folders = Some(folders.clone());
        let vs = self.store.view_settings(None);
        if folders.is_empty() || !vs.get_bool("index_files", true) {
            self.symbol_index = None;
            return;
        }
        let exclude: Vec<String> = match vs.get("index_exclude_patterns") {
            Some(Value::Array(a)) => a
                .iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect(),
            _ => vec!["*.log".to_owned()],
        };
        // Each folder's filter (a project folder adds its own exclude and
        // index_exclude_patterns) plus the global index_exclude_patterns.
        let filters: Vec<crate::files::FileFilter> = folders
            .iter()
            .map(|f| self.file_filter_for(f).extended(&[], &[], &exclude))
            .collect();
        let cache_file = vs
            .get_bool("index_cache", true)
            .then(|| symbol_index::cache_file_for(&self.dirs.cache(), folders));
        let config = Config {
            roots: folders.clone(),
            filters,
            cache_file,
        };
        let syntaxes = (*self.syntaxes).clone();
        let wake = self.wake.clone();
        self.symbol_index
            .get_or_insert_with(|| SymbolIndex::new(syntaxes, wake))
            .configure(config);
    }

    /// The window's symbol index, if it has folders and `index_files` is on.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn symbol_index(&self) -> Option<&SymbolIndex> {
        self.symbol_index.as_ref()
    }

    /// Tells the index a file was written.
    pub(super) fn index_saved(&mut self, path: Option<PathBuf>) {
        // The file's git status changed too.
        self.refresh_vcs();
        if let (Some(ix), Some(p)) = (self.symbol_index.as_mut(), path) {
            ix.saved(&p);
        }
    }

    /// The open tabs' definitions or references from their current text,
    /// with the (canonical) paths of the files that answered within
    /// `wait`: only those replace their project index entries.
    fn open_file_locations(
        &mut self,
        name: Option<&str>,
        which: Which,
        wait: Duration,
    ) -> (Vec<Location>, Vec<PathBuf>) {
        let mut out = Vec::new();
        let mut covered = Vec::new();
        for id in self.window.all_docs() {
            let Some(doc) = self.doc_mut(id) else {
                continue;
            };
            let path = doc.path().map(Path::to_path_buf).unwrap_or_default();
            let syntax = doc.syntax_name().to_owned();
            let Some((defs, refs)) = doc.index_lists_within(wait) else {
                continue;
            };
            if let Some(p) = doc.path() {
                covered.push(super::canon(p));
            }
            let list = match which {
                Which::Definitions => defs,
                Which::References => refs,
            };
            let buf = doc.view().buffer();
            for s in list {
                if name.is_some_and(|n| n != s.name) {
                    continue;
                }
                let (row, col) = buf.rowcol(s.region.start);
                out.push(Location {
                    path: path.clone(),
                    name: s.name,
                    row,
                    col,
                    kind: match which {
                        Which::Definitions => s.kind.map(|k| symbol_index::kind_name(k).to_owned()),
                        Which::References => None,
                    },
                    syntax: syntax.clone(),
                    doc: Some(id),
                });
            }
        }
        (out, covered)
    }

    /// Where `name` is defined or referenced. With [`Source::Any`], the
    /// open files (current text) replace their index entries; the active
    /// file's come first.
    pub fn symbol_locations(&mut self, name: &str, which: Which, source: Source) -> Vec<Location> {
        self.symbol_locations_within(name, which, source, SYMBOL_TIMEOUT)
    }

    /// Like [`symbol_locations`](Self::symbol_locations), waiting at most
    /// `wait` for each open file's symbols (files not ready are left out).
    fn symbol_locations_within(
        &mut self,
        name: &str,
        which: Which,
        source: Source,
        wait: Duration,
    ) -> Vec<Location> {
        let open = if source == Source::Index {
            (Vec::new(), Vec::new())
        } else {
            self.open_file_locations(Some(name), which, wait)
        };
        let indexed = match (&self.symbol_index, source) {
            (Some(ix), Source::Any | Source::Index) => ix.lookup(name, which),
            _ => Vec::new(),
        };
        self.merge_locations(open, indexed, source)
    }

    /// Every definition in the project and the open files (Goto Symbol in
    /// Project).
    pub fn project_symbols(&mut self) -> Vec<Location> {
        let open = self.open_file_locations(None, Which::Definitions, SYMBOL_TIMEOUT);
        let indexed = self
            .symbol_index
            .as_ref()
            .map(SymbolIndex::all_symbols)
            .unwrap_or_default();
        self.merge_locations(open, indexed, Source::Any)
    }

    fn merge_locations(
        &self,
        (mut open, covered): (Vec<Location>, Vec<PathBuf>),
        indexed: Vec<Location>,
        source: Source,
    ) -> Vec<Location> {
        let active = self.active_id;
        open.sort_by_key(|l| (l.doc != Some(active), l.path.clone(), l.row, l.col));
        if source == Source::OpenFiles {
            return open;
        }
        // Open files are covered by their current text, also when they
        // have no symbols of that name any more; ones whose symbols were
        // not ready keep their index entries.
        let open_docs: Vec<PathBuf> = if source == Source::Any {
            covered
        } else {
            Vec::new()
        };
        open.extend(
            indexed
                .into_iter()
                .filter(|l| !open_docs.contains(&super::canon(&l.path))),
        );
        open
    }

    /// `goto_definition` / `goto_reference`: the word at the caret (or the
    /// `symbol` argument) looked up in the open files and the index. One
    /// result opens it, several open a quick panel.
    pub(super) fn goto_symbol(&mut self, args: &Value, which: Which) {
        let word = args
            .get("symbol")
            .and_then(Value::as_str)
            .map_or_else(|| self.doc.word_at_caret(), str::to_owned);
        if word.is_empty() {
            self.messages.push(match which {
                Which::Definitions => "Definition not found".to_owned(),
                Which::References => "Reference not found".to_owned(),
            });
            return;
        }
        let mut found = self.symbol_locations(&word, which, Source::Any);
        if which == Which::References {
            // The caret's own occurrence is not a place to go.
            let caret = self
                .doc
                .view()
                .buffer()
                .rowcol(self.doc.view().selection().last().map_or(0, |r| r.begin()));
            found.retain(|l| {
                !(l.doc == Some(self.active_id)
                    && l.row == caret.0
                    && (l.col..=l.col + l.name.chars().count()).contains(&caret.1))
            });
        }
        match found.as_slice() {
            [] => self.messages.push(match which {
                Which::Definitions => format!("Definition of {word} not found"),
                Which::References => format!("Reference to {word} not found"),
            }),
            [one] => {
                let one = one.clone();
                self.open_location(&one);
            }
            _ => {
                let title = match which {
                    Which::Definitions => format!("Definitions of {word}"),
                    Which::References => format!("References to {word}"),
                };
                self.show_locations(&title, &found);
            }
        }
    }

    /// `goto_symbol_in_project`: a quick panel of every definition.
    pub(super) fn goto_symbol_in_project(&mut self) {
        let all = self.project_symbols();
        if all.is_empty() {
            self.messages.push(if self.symbol_index.is_some() {
                "No symbols indexed yet".to_owned()
            } else {
                "No symbols (add a folder to index the project)".to_owned()
            });
            return;
        }
        self.show_locations("Goto Symbol in Project", &all);
    }

    /// Asks the shell for a quick panel of `locs` (see
    /// `Shell::open_locations`).
    fn show_locations(&mut self, title: &str, locs: &[Location]) {
        let items: Vec<Value> = locs
            .iter()
            .map(|l| {
                json!({
                    "name": l.name,
                    "path": l.path,
                    "display": self.display_path(&l.path, l.doc),
                    "row": l.row,
                    "col": l.col,
                    "kind": l.kind,
                    "doc": l.doc,
                })
            })
            .collect();
        self.shell_requests.push((
            "show_locations".into(),
            json!({"title": title, "locations": items}),
        ));
    }

    /// `path` relative to the window's folder that holds it (else as is);
    /// an unsaved tab's name.
    pub fn display_path(&self, path: &Path, doc: Option<DocId>) -> String {
        if path.as_os_str().is_empty() {
            return doc
                .and_then(|d| self.doc_ref(d))
                .map_or_else(String::new, |d| d.name());
        }
        // The folders are canonical; a document opened through a symlinked
        // path (`/var` -> `/private/var` on macOS) is not.
        let canonical = super::canon(path);
        self.window
            .folders
            .iter()
            .find_map(|f| {
                path.strip_prefix(f)
                    .or_else(|_| canonical.strip_prefix(f))
                    .ok()
            })
            .map_or_else(
                || path.to_string_lossy().into_owned(),
                |r| r.to_string_lossy().into_owned(),
            )
    }

    /// The `show_definitions` hover popup: when the mouse rests on a word
    /// at `point` that has definitions (other than the hovered spot itself),
    /// shows a popup listing them and the word's references, as `file:line`
    /// links (`hl-loc:N`, see [`Self::hover_navigate`]). True if a popup was
    /// shown. Off with `show_definitions: false`.
    pub fn show_definitions_popup(&mut self, point: usize) -> bool {
        let on = self
            .doc
            .settings()
            .is_none_or(|s| s.get_bool("show_definitions", true));
        if !on {
            return false;
        }
        let (word, start) = self.doc.word_at(point);
        if word.is_empty() || word.chars().next().is_some_and(|c| c.is_ascii_digit()) {
            return false;
        }
        let here = self.doc.view().buffer().rowcol(start);
        // On hover (the main thread): never wait for a file's symbols;
        // ones still being parsed show up on a later hover.
        let defs =
            self.symbol_locations_within(&word, Which::Definitions, Source::Any, Duration::ZERO);
        let active = self.active_id;
        // The hovered spot itself, from the open file or (its symbols not
        // ready yet) from the index entry of the same file.
        let me = self.doc.path().map(super::canon);
        let at_itself = move |l: &Location| {
            (l.row, l.col) == here
                && (l.doc == Some(active)
                    || l.doc.is_none() && me.as_ref() == Some(&super::canon(&l.path)))
        };
        if defs.iter().all(&at_itself) {
            return false;
        }
        let mut refs =
            self.symbol_locations_within(&word, Which::References, Source::Any, Duration::ZERO);
        refs.retain(|l| !at_itself(l));
        let mut locs: Vec<Location> = Vec::new();
        let mut html = String::from(
            "<body id=\"show-definitions\"><style>h1 { font-size: 1.0rem; \
             font-weight: bold; margin: 0 0 0.25em 0; } div.refs { margin-top: 0.5em; }</style>",
        );
        for (title, list, class) in [("Definition:", defs, "defs"), ("References:", refs, "refs")] {
            if list.is_empty() {
                continue;
            }
            html.push_str(&format!("<div class=\"{class}\"><h1>{title}</h1>"));
            for l in list.iter().take(MAX_HOVER_ROWS) {
                let label = format!("{}:{}", self.display_path(&l.path, l.doc), l.row + 1);
                html.push_str(&format!(
                    "<div><a href=\"hl-loc:{}\">{}</a></div>",
                    locs.len(),
                    escape_html(&label)
                ));
                locs.push(l.clone());
            }
            if list.len() > MAX_HOVER_ROWS {
                html.push_str(&format!(
                    "<div>and {} more</div>",
                    list.len() - MAX_HOVER_ROWS
                ));
            }
            html.push_str("</div>");
        }
        html.push_str("</body>");
        let sel_at_show = self
            .doc
            .view()
            .selection()
            .iter()
            .map(|r| (r.a, r.b))
            .collect();
        self.doc.set_plugin_popup(crate::document::PluginPopup {
            content: html,
            flags: crate::plugins::POPUP_HIDE_ON_MOUSE_MOVE_AWAY,
            location: start as i64,
            max_width: 480.0,
            max_height: 320.0,
            navigate_token: None,
            copy_link: None,
            hide_token: None,
            sel_at_show,
            version: 0,
        });
        self.hover_locations = locs;
        true
    }

    /// A link click in the definitions popup: `hl-loc:N` opens the location
    /// and hides the popup. False for other links (a plugin's popup).
    pub fn hover_navigate(&mut self, href: &str) -> bool {
        // A built-in popup's copy link (`show_scope_name`'s "Copy").
        if let Some(text) = self
            .doc
            .plugin_popup()
            .and_then(|p| p.copy_link.as_ref())
            .filter(|(h, _)| h == href)
            .map(|(_, t)| t.clone())
        {
            self.clipboard_set(text);
            self.doc.hide_plugin_popup();
            self.messages.push("Copied scope to the clipboard".into());
            return true;
        }
        let Some(i) = href
            .strip_prefix("hl-loc:")
            .and_then(|n| n.parse::<usize>().ok())
        else {
            return false;
        };
        let Some(loc) = self.hover_locations.get(i).cloned() else {
            return false;
        };
        self.doc.hide_plugin_popup();
        self.hover_locations.clear();
        self.open_location(&loc);
        true
    }

    /// Opens `loc` (its tab, or its file) with the caret on the symbol.
    /// Closing a tab this leads to comes back to the current one.
    pub fn open_location(&mut self, loc: &Location) {
        let before = self.location();
        let f = self.begin_follow();
        self.show_location(loc);
        self.end_follow(f);
        // For `jump_back`, also when no command led here (a popup's link).
        self.after_navigation("open_location", before);
    }

    fn show_location(&mut self, loc: &Location) {
        let tab = loc.doc.filter(|&d| self.window.contains(d)).or_else(|| {
            (!loc.path.as_os_str().is_empty())
                .then(|| self.doc_for_path(&loc.path))
                .flatten()
        });
        match tab {
            Some(d) => {
                self.activate(d);
            }
            None if !loc.path.as_os_str().is_empty() => self.open_path(&loc.path),
            None => return,
        }
        let buf = self.doc.view().buffer();
        let row = loc.row.min(buf.line_count().saturating_sub(1));
        let line = buf.line_region(row);
        let pt = (line.a + loc.col).min(line.b);
        let end = (pt + loc.name.chars().count()).min(line.b);
        self.doc
            .view_mut()
            .set_selection(Selection::from_regions([Region::new(pt, end)]));
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use serde_json::{Value, json};

    use crate::paths::DataDirs;
    use crate::session::Session;
    use crate::symbol_index::Which;

    use super::Source;

    const A_RS: &str = "fn shared() {}\nfn only_a() {\n    shared();\n}\n";
    const B_RS: &str = "fn shared() {}\nfn only_b() {}\n";

    struct Fx {
        _t: tempfile::TempDir,
        root: std::path::PathBuf,
        data: std::path::PathBuf,
        s: Session,
    }

    /// A window on a folder with a.rs (open) and b.rs (not open), after the
    /// index has caught up. `prefs` are written as User Preferences first.
    fn fx(prefs: Option<&str>) -> Fx {
        let t = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(t.path()).unwrap().join("proj");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("a.rs"), A_RS).unwrap();
        std::fs::write(root.join("b.rs"), B_RS).unwrap();
        let data = t.path().join("data");
        let dirs = DataDirs::at(&data);
        if let Some(p) = prefs {
            std::fs::create_dir_all(dirs.user()).unwrap();
            std::fs::write(dirs.user_preferences(), p).unwrap();
        }
        let mut s = Session::with_args(
            dirs,
            &[root.join("a.rs")],
            std::slice::from_ref(&root),
            false,
        )
        .unwrap();
        s.sync_settings();
        if let Some(ix) = s.symbol_index() {
            assert!(ix.wait_idle(Duration::from_secs(120)));
        }
        Fx {
            _t: t,
            root,
            data,
            s,
        }
    }

    fn caret_on(f: &mut Fx, row: usize, col: usize) {
        let buf = f.s.doc.view().buffer();
        let pt = buf.line_region(row).a + col;
        f.s.doc
            .view_mut()
            .set_selection(hl_selection::Selection::from_regions([
                hl_text::Region::point(pt),
            ]));
    }

    fn locations_request(f: &mut Fx) -> Vec<Value> {
        let reqs = f.s.take_shell_requests();
        let (_, args) = reqs
            .iter()
            .find(|(n, _)| n == "show_locations")
            .expect("a quick panel of locations");
        args["locations"].as_array().unwrap().clone()
    }

    #[cfg(unix)]
    #[test]
    fn display_path_is_folder_relative_through_a_symlink() {
        let f = fx(None);
        // The folder is canonical; the same file named through a symlink
        // to it is still shown relative to the folder.
        let link = f.root.parent().unwrap().join("link");
        std::os::unix::fs::symlink(&f.root, &link).unwrap();
        assert_eq!(f.s.display_path(&f.root.join("b.rs"), None), "b.rs");
        assert_eq!(f.s.display_path(&link.join("b.rs"), None), "b.rs");
        let outside = f.root.parent().unwrap().join("data");
        assert!(f.s.display_path(&outside, None).ends_with("data"));
    }

    #[test]
    fn goto_definition_reference_and_symbol_in_project() {
        let mut f = fx(None);
        let a = f.root.join("a.rs");
        let b = f.root.join("b.rs");
        // One definition: jump to it (in the open file).
        caret_on(&mut f, 1, 5); // on `only_a`
        f.s.run_command("goto_definition", &Value::Null);
        assert_eq!(f.s.doc.path(), Some(a.as_path()));
        let sel = f.s.doc.view().selection().last().unwrap();
        assert_eq!((sel.begin(), sel.end()), (18, 24), "only_a selected");

        // Two definitions of `shared` (a.rs open, b.rs indexed): a panel,
        // the active file first.
        caret_on(&mut f, 2, 6);
        f.s.run_command("goto_definition", &Value::Null);
        let locs = locations_request(&mut f);
        let files: Vec<&str> = locs
            .iter()
            .map(|l| l["display"].as_str().unwrap())
            .collect();
        assert_eq!(files, ["a.rs", "b.rs"]);
        assert_eq!(locs[1]["row"], json!(0));
        assert_eq!(locs[0]["kind"], json!("function"));

        // Opening b.rs's location selects the name there.
        let loc =
            f.s.symbol_locations("shared", Which::Definitions, Source::Index);
        let in_b = loc.iter().find(|l| l.path == b).unwrap().clone();
        f.s.open_location(&in_b);
        assert_eq!(f.s.doc.path(), Some(b.as_path()));
        let sel = f.s.doc.view().selection().last().unwrap();
        assert_eq!((sel.begin(), sel.end()), (3, 9));

        // References: from b.rs's definition, the one call in a.rs.
        caret_on(&mut f, 0, 4);
        f.s.run_command("goto_reference", &Value::Null);
        assert_eq!(f.s.doc.path(), Some(a.as_path()));
        let sel = f.s.doc.view().selection().last().unwrap();
        assert_eq!(f.s.doc.view().buffer().rowcol(sel.begin()), (2, 4));

        // Goto Symbol in Project lists both files' definitions.
        f.s.run_command("goto_symbol_in_project", &Value::Null);
        let names: Vec<String> = locations_request(&mut f)
            .iter()
            .map(|l| {
                format!(
                    "{}@{}",
                    l["name"].as_str().unwrap(),
                    l["display"].as_str().unwrap()
                )
            })
            .collect();
        for want in ["shared@a.rs", "only_a@a.rs", "shared@b.rs", "only_b@b.rs"] {
            assert!(names.iter().any(|n| n == want), "{want} in {names:?}");
        }

        // Nothing found: a message.
        f.s.run_command("goto_definition", &json!({"symbol": "missing"}));
        assert!(
            f.s.take_messages()
                .iter()
                .any(|m| m == "Definition of missing not found")
        );
    }

    #[test]
    fn open_files_override_the_index_and_saves_reindex() {
        let mut f = fx(None);
        // An unsaved definition is found in the open file only.
        f.s.run_command("move_to", &json!({"to": "eof"}));
        f.s.run_command("insert", &json!({"characters": "fn fresh() {}\n"}));
        let any =
            f.s.symbol_locations("fresh", Which::Definitions, Source::Any);
        assert_eq!(any.len(), 1);
        assert_eq!(any[0].doc, Some(f.s.active_id()));
        assert!(
            f.s.symbol_locations("fresh", Which::Definitions, Source::Index)
                .is_empty()
        );
        // Saving re-indexes it.
        assert!(f.s.save());
        assert!(
            f.s.symbol_index()
                .unwrap()
                .wait_idle(Duration::from_secs(120))
        );
        assert_eq!(
            f.s.symbol_locations("fresh", Which::Definitions, Source::Index)
                .len(),
            1
        );
        // The index is cached under Cache/Symbol Index (index_cache is on).
        let dir = f.data.join("Cache").join("Symbol Index");
        let files: Vec<_> = std::fs::read_dir(&dir).unwrap().collect();
        assert_eq!(files.len(), 1, "{dir:?}");
    }

    #[test]
    fn hovering_a_symbol_shows_its_definitions_and_references() {
        let mut f = fx(None);
        let b = f.root.join("b.rs");
        // On the call `shared();` (row 2): both definitions; its own call
        // is not listed as a reference.
        let pt = f.s.doc.view().buffer().line_region(2).a + 6;
        assert!(f.s.show_definitions_popup(pt));
        let html = f.s.doc.plugin_popup().unwrap().content.clone();
        assert!(html.contains("Definition:"), "{html}");
        assert!(
            html.contains(">a.rs:1<") && html.contains(">b.rs:1<"),
            "{html}"
        );
        assert!(!html.contains("References:"), "{html}");
        // A link opens the location and hides the popup.
        let i =
            f.s.hover_locations
                .iter()
                .position(|l| l.path == b)
                .unwrap();
        assert!(f.s.hover_navigate(&format!("hl-loc:{i}")));
        assert_eq!(f.s.doc.path(), Some(b.as_path()));
        assert!(!f.s.doc.plugin_popup_visible());
        assert!(!f.s.hover_navigate("https://example.com"));
        // On b.rs's own definition of `shared`: a.rs's definition and the
        // reference in a.rs.
        assert!(f.s.show_definitions_popup(4));
        let html = f.s.doc.plugin_popup().unwrap().content.clone();
        assert!(
            html.contains("References:") && html.contains(">a.rs:3<"),
            "{html}"
        );
        f.s.doc.hide_plugin_popup();
        // On `only_b`, whose only definition is right there: nothing.
        let pt = f.s.doc.view().buffer().line_region(1).a + 4;
        assert!(!f.s.show_definitions_popup(pt));
        assert!(!f.s.doc.plugin_popup_visible());
        // Off with show_definitions: false.
        let mut f = fx(Some(r#"{"show_definitions": false}"#));
        let pt = f.s.doc.view().buffer().line_region(2).a + 6;
        assert!(!f.s.show_definitions_popup(pt));
    }

    #[test]
    fn indexing_progress_is_shown_in_the_status_bar() {
        let f = fx(None);
        let ix = f.s.symbol_index().unwrap();
        assert!(
            !f.s.status_info()
                .statuses
                .contains_key(crate::session::INDEX_STATUS_KEY)
        );
        ix.set_progress(Some((3, 40)));
        let st = f.s.status_info().statuses;
        assert_eq!(
            st.get(crate::session::INDEX_STATUS_KEY).map(String::as_str),
            Some("Indexing 3/40")
        );
        // It leads the plugin statuses.
        assert_eq!(
            st.keys().next().map(String::as_str),
            Some(crate::session::INDEX_STATUS_KEY)
        );
        ix.set_progress(None);
    }

    #[test]
    fn project_folders_add_their_own_index_exclude_patterns() {
        let t = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(t.path()).unwrap().join("proj");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("keep.rs"), "fn kept() {}\n").unwrap();
        std::fs::write(root.join("out.gen.rs"), "fn generated() {}\n").unwrap();
        let project = t.path().join("p.sublime-project");
        let spec = json!({"folders": [{"path": root, "index_exclude_patterns": ["*.gen.rs"]}]});
        std::fs::write(&project, spec.to_string()).unwrap();
        let mut s =
            Session::with_args(DataDirs::at(t.path().join("data")), &[], &[], false).unwrap();
        s.open_files(std::slice::from_ref(&project));
        s.sync_settings();
        let ix = s.symbol_index().expect("the project folder is indexed");
        assert!(ix.wait_idle(Duration::from_secs(120)));
        assert_eq!(
            s.symbol_locations("kept", Which::Definitions, Source::Index)
                .len(),
            1
        );
        assert!(
            s.symbol_locations("generated", Which::Definitions, Source::Index)
                .is_empty()
        );
    }

    #[test]
    fn index_settings() {
        // index_files off: no index, lookups see the open files only.
        let mut f = fx(Some(r#"{"index_files": false}"#));
        assert!(f.s.symbol_index().is_none());
        assert!(
            f.s.symbol_locations("only_b", Which::Definitions, Source::Any)
                .is_empty()
        );
        assert_eq!(
            f.s.symbol_locations("only_a", Which::Definitions, Source::Any)
                .len(),
            1
        );
        // index_cache off: indexed, nothing written.
        let f = fx(Some(r#"{"index_cache": false}"#));
        assert!(f.s.symbol_index().is_some());
        assert!(!f.data.join("Cache").join("Symbol Index").exists());
    }
}
