//! Session commands behind the menus: closing tabs in bulk, line endings,
//! encodings, syntax, indentation conversion, `about`, full screen, and the
//! bookkeeping after files were renamed or deleted from the sidebar.
//!
//! Every command here is queued as a `Request::Ext` by the registry
//! ([`crate::commands::EXT_COMMANDS`]) and carried out by
//! [`Session::ext_command`].

use std::path::Path;

use hl_syntax::SyntaxId;
use hl_text::Region;
use serde_json::{Value, json};

use super::{AppRequest, Session};
use crate::file_format::{parse_encoding, parse_line_ending};
use crate::window::DocId;

impl Session {
    /// Updates what the "Install ..." commands' visibility depends on (the
    /// window context's `package_control_installed` and
    /// `python_installable`, `node_installable`): a few `stat`s, so it runs per palette / menu.
    pub(super) fn sync_install_flags(&mut self) {
        use crate::python_install as py;
        let local = self.dirs.local();
        self.win.package_control_installed =
            crate::package_control::is_installed(&self.dirs.installed(), &self.dirs.packages());
        self.win.python_installable = py::available()
            .into_iter()
            .any(|v| py::installed(&local, v).is_none());
        self.win.node_installable =
            crate::node_install::available() && crate::node_install::installed(&local).is_none();
    }

    /// `install_python`: without `version`, a picker of the Pythons that can
    /// be downloaded; with `{"version": "3.8"}`, the download itself.
    fn install_python(&mut self, args: &Value) {
        use crate::python_install::{self as py, Version};
        let local = self.dirs.local();
        let offered = py::available();
        let Some(asked) = args.get("version").and_then(Value::as_str) else {
            // Only the ones still to download.
            let items: Vec<Value> = offered
                .iter()
                .filter(|v| py::installed(&local, **v).is_none())
                .map(|v| {
                    json!({"label": format!("Python {}", v.id()),
                           "detail": v.note(),
                           "command": "install_python", "args": {"version": v.id()}})
                })
                .collect();
            if items.is_empty() {
                self.messages.push(
                    if offered.is_empty() {
                        "There is no Python download for this system"
                    } else {
                        "Every Python is already installed"
                    }
                    .into(),
                );
                return;
            }
            self.shell_requests.push((
                "show_choices".into(),
                json!({"title": "Install Python", "items": items}),
            ));
            return;
        };
        match Version::parse(asked).filter(|v| offered.contains(v)) {
            Some(v) => self.app_requests.push(AppRequest::InstallPython(v)),
            None => self
                .messages
                .push(format!("Python {asked} is not available for this system")),
        }
    }

    /// Carries out one of [`EXT_COMMANDS`](crate::commands::EXT_COMMANDS).
    pub(super) fn ext_command(&mut self, name: &str, args: &Value) {
        match name {
            "close_others" => self.close_around(args, false),
            "close_to_right" => self.close_around(args, true),
            "close_others_by_index" | "close_to_right_by_index" => {
                let right = name == "close_to_right_by_index";
                if let Some(id) = self.tab_at(args) {
                    self.close_around(&json!({ "id": id }), right);
                }
            }
            "set_line_endings" | "set_line_ending" => self.set_line_endings(args),
            "set_encoding" => self.set_encoding(args),
            "reopen_with_encoding" => self.reopen_with_encoding(args),
            "set_file_type" => self.set_file_type(args),
            "expand_tabs" => self.convert_indentation(args, true),
            "unexpand_tabs" => self.convert_indentation(args, false),
            "toggle_full_screen" => self.app_requests.push(AppRequest::ToggleFullScreen),
            "detect_indentation" => {
                use hl_view::transform::Indentation;
                let msg = match self.doc.detect_indentation() {
                    Some(Indentation::Tabs) => "Indentation: tabs".to_owned(),
                    Some(Indentation::Spaces(n)) => format!("Indentation: {n} spaces"),
                    None => "No indentation found".to_owned(),
                };
                self.sync_settings();
                self.messages.push(msg);
            }
            "toggle_distraction_free" => {
                // Full screen without the sidebar, minimap and status bar;
                // toggling again restores what was shown.
                let w = &mut self.window;
                match w.distraction_free.take() {
                    Some((sidebar, minimap, right_panel)) => {
                        w.sidebar_visible = sidebar;
                        w.minimap = minimap;
                        w.right_panel.visible = right_panel;
                    }
                    None => {
                        w.distraction_free =
                            Some((w.sidebar_visible, w.minimap, w.right_panel.visible));
                        w.sidebar_visible = false;
                        w.minimap = Some(false);
                        w.right_panel.visible = false;
                    }
                }
                self.app_requests.push(AppRequest::ToggleFullScreen);
            }
            "check_for_updates" => self.app_requests.push(AppRequest::CheckForUpdates),
            "install_package_control" => {
                if crate::package_control::is_installed(
                    &self.dirs.installed(),
                    &self.dirs.packages(),
                ) {
                    self.messages
                        .push("Package Control is already installed".into());
                } else {
                    self.app_requests.push(AppRequest::InstallPackageControl);
                }
            }
            "install_python" => self.install_python(args),
            "install_node" => {
                use crate::node_install as node;
                if !node::available() {
                    self.messages
                        .push("There is no Node.js download for this system".into());
                } else if node::installed(&self.dirs.local()).is_some() {
                    self.messages
                        .push(format!("Node.js {} is already installed", node::VERSION));
                } else {
                    self.app_requests.push(AppRequest::InstallNode);
                }
            }
            "redo_or_repeat" => self.redo_or_repeat(),
            "toggle_overwrite" => {
                let on = !self.doc.view().overwrite();
                self.doc.view_mut().set_overwrite(on);
                self.messages
                    .push(format!("Overwrite mode {}", if on { "on" } else { "off" }));
            }
            "switch_file" => self.switch_file(args),
            "about" => self.messages.push(format!(
                "Hyperlime {} - an open-source, Sublime-compatible editor",
                env!("CARGO_PKG_VERSION")
            )),
            other if self.extra_command(other, args) => {}
            other if self.mark_command(other, args) => {}
            other if self.history_command(other, args) => {}
            other if self.spell_command(other, args) => {}
            other if self.vcs_command(other, args) => {}
            other if self.debug_command(other, args) => {}
            other => self.messages.push(format!("unhandled command {other}")),
        }
    }

    /// `redo_or_repeat`: redoes when there is something to redo, else runs
    /// the view's last text command again (not for movement or history).
    fn redo_or_repeat(&mut self) {
        if self.doc.view().history().can_redo() {
            self.run_command("redo", &Value::Null);
            return;
        }
        let Some((name, args)) = self
            .reg
            .last_command(self.active_id)
            .map(|(n, a)| (n.to_owned(), a.clone()))
        else {
            return;
        };
        if matches!(
            name.as_str(),
            "move"
                | "move_to"
                | "undo"
                | "redo"
                | "soft_undo"
                | "soft_redo"
                | "copy"
                | "select_all"
        ) {
            return;
        }
        self.run_command(&name, &args);
    }

    /// `switch_file`: opens the file next to the current one with the same
    /// name and another of `args.extensions` (header/implementation),
    /// cycling from the current extension.
    fn switch_file(&mut self, args: &Value) {
        let Some(path) = self.doc.path().map(Path::to_path_buf) else {
            return;
        };
        let exts: Vec<&str> = args
            .get("extensions")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        let cur = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        let Some(at) = exts.iter().position(|e| e.eq_ignore_ascii_case(cur)) else {
            return;
        };
        for i in 1..exts.len() {
            let cand = path.with_extension(exts[(at + i) % exts.len()]);
            if cand != path && cand.is_file() {
                self.open_files(&[cand]);
                return;
            }
        }
        self.messages.push("No file to switch to".to_owned());
    }

    /// The tab at `args.group` (default 0) / `args.index` (Sublime's
    /// `*_by_index` commands).
    fn tab_at(&self, args: &Value) -> Option<DocId> {
        let g = args.get("group").and_then(Value::as_u64).unwrap_or(0) as usize;
        let i = args.get("index").and_then(Value::as_u64)? as usize;
        self.window.groups.get(g)?.sheets.get(i).copied()
    }

    /// The tab a menu command refers to: `args.id`, else the active tab.
    fn target_tab(&self, args: &Value) -> DocId {
        args.get("id")
            .and_then(Value::as_u64)
            .filter(|id| self.window.contains(*id))
            .unwrap_or(self.active_id)
    }

    /// `close_others` (`right == false`) and `close_to_right`: closes the
    /// other tabs of the group of tab `id` (default the active one), or
    /// those right of it. Stops at the first tab the user refuses to close.
    fn close_around(&mut self, args: &Value, right: bool) {
        let keep = self.target_tab(args);
        let Some(g) = self.window.group_of(keep) else {
            return;
        };
        let sheets = self.window.groups[g].sheets.clone();
        let at = sheets.iter().position(|&s| s == keep).unwrap_or(0);
        let doomed: Vec<DocId> = if right {
            sheets[at + 1..].to_vec()
        } else {
            sheets.into_iter().filter(|&s| s != keep).collect()
        };
        for id in doomed {
            if !self.close_tab(id) {
                break;
            }
        }
        self.activate(keep);
    }

    fn set_line_endings(&mut self, args: &Value) {
        let Some(le) = args
            .get("type")
            .and_then(Value::as_str)
            .and_then(parse_line_ending)
        else {
            self.messages.push("set_line_endings: bad \"type\"".into());
            return;
        };
        let mut f = *self.doc.format();
        f.line_ending = le;
        self.doc.set_format(f);
    }

    fn set_encoding(&mut self, args: &Value) {
        let Some((encoding, bom)) = args
            .get("encoding")
            .and_then(Value::as_str)
            .and_then(parse_encoding)
        else {
            self.messages.push("set_encoding: unknown encoding".into());
            return;
        };
        let mut f = *self.doc.format();
        f.encoding = encoding;
        f.bom = bom;
        self.doc.set_format(f);
    }

    /// Re-reads the file of the active tab with another encoding. Refused
    /// for unsaved tabs and for tabs with unsaved changes.
    fn reopen_with_encoding(&mut self, args: &Value) {
        let Some((encoding, _)) = args
            .get("encoding")
            .and_then(Value::as_str)
            .and_then(parse_encoding)
        else {
            self.messages
                .push("reopen_with_encoding: unknown encoding".into());
            return;
        };
        let Some(path) = self.doc.path().map(Path::to_path_buf) else {
            self.messages.push("Save the file before reopening".into());
            return;
        };
        if self.doc.view().is_dirty() {
            self.messages
                .push("Save or revert the changes before reopening".into());
            return;
        }
        match self.doc.reopen_with_encoding(&path, encoding) {
            Ok(mut doc) => {
                if let Some(vs) = self.doc.settings().cloned() {
                    doc.attach_settings(vs);
                }
                doc.attach_library(self.library.clone());
                if let Some(w) = self.wake.clone() {
                    doc.set_highlight_wake(move || w());
                }
                self.doc = doc;
            }
            Err(e) => self.messages.push(format!("Reopen failed: {e}")),
        }
    }

    /// The syntax an argument names: a base scope (`scope:...` or a bare
    /// scope), a syntax name, or a path whose file stem is a syntax name
    /// (case-insensitive), or the syntax file's packages path — as
    /// `set_file_type` and `view.assign_syntax` accept.
    pub fn resolve_syntax(&self, s: &str) -> Option<SyntaxId> {
        let s = s.strip_prefix("scope:").unwrap_or(s);
        let syn = &self.syntaxes;
        if let Some(id) = syn.by_scope(s).or_else(|| syn.by_name(s)) {
            return Some(id);
        }
        if (s.ends_with(".sublime-syntax") || s.ends_with(".tmLanguage"))
            && let Some(id) = syn.by_path(s)
        {
            return Some(id);
        }
        let stem = Path::new(s).file_stem()?.to_string_lossy().to_lowercase();
        syn.ids().find(|&id| syn.name(id).to_lowercase() == stem)
    }

    fn set_file_type(&mut self, args: &Value) {
        let Some(s) = args.get("syntax").and_then(Value::as_str) else {
            self.messages.push("set_file_type needs \"syntax\"".into());
            return;
        };
        match self.resolve_syntax(s) {
            Some(id) => self.doc.set_syntax_id(id),
            None => self.messages.push(format!("No syntax {s}")),
        }
    }

    /// `expand_tabs` / `unexpand_tabs`: converts the leading whitespace of
    /// every line to spaces (`to_spaces`) or tabs, as one undo step. With
    /// `"set_translate_tabs": true` it also sets `translate_tabs_to_spaces`
    /// to match.
    fn convert_indentation(&mut self, args: &Value, to_spaces: bool) {
        let tab = self.doc.view().settings().tab_size.max(1);
        let specs = {
            let buf = self.doc.view().buffer();
            let mut specs: Vec<(Region, String)> = Vec::new();
            for line in 0..buf.line_count() {
                let r = buf.line_region(line);
                let text = buf.substr(r);
                let lead: String = text
                    .chars()
                    .take_while(|c| *c == ' ' || *c == '\t')
                    .collect();
                if lead.is_empty() {
                    continue;
                }
                let mut width = 0;
                for c in lead.chars() {
                    width = if c == '\t' {
                        (width / tab + 1) * tab
                    } else {
                        width + 1
                    };
                }
                let new = if to_spaces {
                    " ".repeat(width)
                } else {
                    format!("{}{}", "\t".repeat(width / tab), " ".repeat(width % tab))
                };
                if new != lead {
                    specs.push((Region::new(r.a, r.a + lead.chars().count()), new));
                }
            }
            specs
        };
        let name = if to_spaces {
            "expand_tabs"
        } else {
            "unexpand_tabs"
        };
        self.doc.view_mut().apply_replacements(name, specs, false);
        if args
            .get("set_translate_tabs")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            self.run_command(
                "set_setting",
                &json!({"setting": "translate_tabs_to_spaces", "value": to_spaces}),
            );
        }
    }

    /// Points open documents at the new location after `old` was renamed to
    /// `new` (a file, or a folder holding open files).
    pub fn path_renamed(&mut self, old: &Path, new: &Path) {
        for id in self.window.all_docs() {
            let Some(d) = self.doc_mut(id) else { continue };
            let Some(p) = d.path().map(Path::to_path_buf) else {
                continue;
            };
            if let Ok(rest) = p.strip_prefix(old) {
                d.set_path(if rest.as_os_str().is_empty() {
                    new.to_path_buf()
                } else {
                    new.join(rest)
                });
            }
        }
    }

    /// Closes the tabs of files at or under `path` (deleted from disk),
    /// without asking about unsaved changes.
    pub fn path_deleted(&mut self, path: &Path) {
        for id in self.window.all_docs() {
            let hit = self
                .doc_ref(id)
                .and_then(|d| d.path())
                .is_some_and(|p| p.starts_with(path));
            if hit {
                self.remove_tab(id);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::DataDirs;
    use std::path::PathBuf;

    struct Fx {
        t: tempfile::TempDir,
        s: Session,
    }

    fn fx(files: &[(&str, &[u8])]) -> Fx {
        let t = tempfile::tempdir().unwrap();
        let mut opened: Vec<PathBuf> = Vec::new();
        for (n, c) in files {
            let p = t.path().join(n);
            std::fs::write(&p, c).unwrap();
            opened.push(p);
        }
        let s =
            Session::with_args(DataDirs::at(t.path().join("data")), &opened, &[], false).unwrap();
        Fx { t, s }
    }

    fn titles(s: &Session) -> Vec<String> {
        s.sheet_infos().into_iter().map(|i| i.title).collect()
    }

    #[test]
    fn install_commands_hide_once_installed() {
        use crate::python_install as py;
        let mut f = fx(&[("a.txt", b"a")]);
        let shown =
            |s: &mut Session, cmd: &str| s.palette_entries().iter().any(|e| e.command == cmd);
        let offered = py::available();
        assert!(shown(&mut f.s, "install_package_control"));
        assert_eq!(shown(&mut f.s, "install_python"), !offered.is_empty());

        // Package Control in place: its command goes.
        let installed = f.s.dirs.installed();
        std::fs::create_dir_all(&installed).unwrap();
        std::fs::write(installed.join(crate::package_control::FILE), b"x").unwrap();
        assert!(!shown(&mut f.s, "install_package_control"));

        // One Python of two: the picker offers the other only.
        let local = f.s.dirs.local();
        let fake = |v: py::Version| {
            let exe = if cfg!(windows) {
                local.join("Python").join(v.id()).join("python.exe")
            } else {
                local
                    .join("Python")
                    .join(v.id())
                    .join("bin")
                    .join(format!("python{}", v.id()))
            };
            std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
            std::fs::write(exe, b"x").unwrap();
        };
        if let [first, second, ..] = offered[..] {
            fake(first);
            assert!(shown(&mut f.s, "install_python"));
            f.s.run_command("install_python", &Value::Null);
            let reqs = f.s.take_shell_requests();
            let (_, args) = reqs.iter().find(|(n, _)| n == "show_choices").unwrap();
            let items = args["items"].as_array().unwrap();
            assert_eq!(items.len(), 1);
            assert_eq!(items[0]["args"]["version"], second.id());
        }
        // Every Python in place: the command goes, and asking says why.
        for v in &offered {
            fake(*v);
        }
        assert!(!shown(&mut f.s, "install_python"));
        f.s.take_shell_requests();
        f.s.run_command("install_python", &Value::Null);
        assert!(
            f.s.take_shell_requests()
                .iter()
                .all(|(n, _)| n != "show_choices")
        );
    }

    #[test]
    fn install_node_shows_until_node_is_there_and_queues_the_download() {
        use crate::node_install as node;
        let mut f = fx(&[("a.txt", b"a")]);
        let shown =
            |s: &mut Session, cmd: &str| s.palette_entries().iter().any(|e| e.command == cmd);
        assert_eq!(shown(&mut f.s, "install_node"), node::available());
        f.s.run_command("install_node", &Value::Null);
        if node::available() {
            assert_eq!(f.s.take_app_requests(), [AppRequest::InstallNode]);
        }
        // Installed: the command hides and asks for nothing.
        let bin = f.s.dirs.local().join("Node").join(node::VERSION);
        let bin = if cfg!(windows) { bin } else { bin.join("bin") };
        std::fs::create_dir_all(&bin).unwrap();
        let exe = if cfg!(windows) { "node.exe" } else { "node" };
        std::fs::write(bin.join(exe), b"").unwrap();
        assert!(!shown(&mut f.s, "install_node"));
        f.s.run_command("install_node", &Value::Null);
        assert!(f.s.take_app_requests().is_empty());
    }

    #[test]
    fn install_python_offers_the_versions_and_queues_the_download() {
        use crate::python_install::Version;
        let mut f = fx(&[("a.txt", b"a")]);
        f.s.run_command("install_python", &Value::Null);
        let reqs = f.s.take_shell_requests();
        let (name, args) = reqs.iter().find(|(n, _)| n == "show_choices").unwrap();
        assert_eq!(name, "show_choices");
        let items = args["items"].as_array().unwrap();
        let labels: Vec<&str> = items.iter().map(|i| i["label"].as_str().unwrap()).collect();
        assert_eq!(labels, ["Python 3.8", "Python 3.15"]);
        // Choosing a row runs the command again with its version.
        assert_eq!(items[1]["command"], "install_python");
        assert_eq!(items[1]["args"], json!({"version": "3.15"}));
        assert!(f.s.take_app_requests().is_empty());

        f.s.run_command("install_python", &json!({"version": "3.8"}));
        assert_eq!(
            f.s.take_app_requests(),
            [AppRequest::InstallPython(Version::V3_8)]
        );
        f.s.run_command("install_python", &json!({"version": "2.7"}));
        assert!(f.s.take_app_requests().is_empty());
        assert!(
            f.s.take_messages()
                .iter()
                .any(|m| m.contains("2.7 is not available"))
        );
    }

    fn text(f: &Fx) -> String {
        f.s.doc.view().buffer().text()
    }

    fn caret_line(f: &Fx) -> usize {
        let v = f.s.doc.view();
        v.buffer().line_of(v.selection().last().unwrap().b)
    }

    #[test]
    fn chain_runs_its_commands_in_order() {
        let mut f = fx(&[("a.txt", b"abc")]);
        f.s.run_command(
            "chain",
            &json!({"commands": [
                ["move_to", {"to": "eof"}],
                ["insert", {"characters": "X"}],
                "select_all",
                ["insert", {"characters": "Y"}],
            ]}),
        );
        assert_eq!(text(&f), "Y");
    }

    #[test]
    fn chain_stops_nesting_too_deep_and_needs_commands() {
        let mut f = fx(&[("a.txt", b"abc")]);
        let mut nested = json!({"commands": [["insert", {"characters": "!"}]]});
        for _ in 0..12 {
            nested = json!({"commands": [["chain", nested]]});
        }
        f.s.run_command("chain", &nested);
        assert_eq!(text(&f), "abc", "the innermost insert is too deep to run");
        assert!(f.s.take_messages().iter().any(|m| m.contains("too deeply")));
        f.s.run_command("chain", &Value::Null);
        assert!(f.s.take_messages().iter().any(|m| m.contains("needs")));
    }

    #[test]
    fn set_line_ending_is_the_singular_name_of_set_line_endings() {
        let mut f = fx(&[("a.txt", b"one\ntwo\n")]);
        f.s.run_command("set_line_ending", &json!({"type": "windows"}));
        assert_eq!(f.s.status_info().line_endings, "Windows");
    }

    #[test]
    fn close_all_closes_every_tab() {
        let mut f = fx(&[("a.txt", b"a"), ("b.txt", b"b"), ("c.txt", b"c")]);
        f.s.run_command("close_all", &Value::Null);
        let left = titles(&f.s);
        assert!(!left.iter().any(|t| t.ends_with(".txt")), "{left:?}");
    }

    #[test]
    fn panes_split_close_and_move_tabs_between_groups() {
        let mut f = fx(&[("a.txt", b"a"), ("b.txt", b"b")]);
        let [a, b] = [f.s.doc_ids()[0], f.s.doc_ids()[1]];
        f.s.activate(b);
        f.s.run_command("new_pane", &Value::Null);
        assert_eq!(f.s.window().groups.len(), 2);
        assert_eq!(
            f.s.window().group_of(b),
            Some(1),
            "the active tab moved over"
        );
        assert_eq!(f.s.window().group_of(a), Some(0));
        assert_eq!(f.s.window().active_group, 1);
        assert_eq!(f.s.window().layout.cols, vec![0.0, 0.5, 1.0]);

        f.s.run_command("move_to_neighboring_group", &json!({"forward": false}));
        assert_eq!(f.s.window().group_of(b), Some(0));
        f.s.run_command("move_to_neighboring_group", &Value::Null);
        assert_eq!(f.s.window().group_of(b), Some(1));

        f.s.run_command("close_pane", &Value::Null);
        assert_eq!(f.s.window().groups.len(), 1);
        assert_eq!(f.s.window().layout, crate::window::Layout::single());
        assert_eq!(f.s.window().group_of(a), Some(0));
        assert_eq!(f.s.window().group_of(b), Some(0));
        assert_eq!(f.s.active_id(), b);

        f.s.run_command("close_pane", &Value::Null);
        assert!(f.s.take_messages().iter().any(|m| m.contains("close_pane")));
        assert_eq!(f.s.window().groups.len(), 1);
    }

    #[test]
    fn new_pane_without_move_leaves_the_tab_and_a_lone_tab_stays() {
        let mut f = fx(&[("a.txt", b"a"), ("b.txt", b"b")]);
        let b = f.s.doc_ids()[1];
        f.s.activate(b);
        f.s.run_command("new_pane", &json!({"move": false}));
        assert_eq!(f.s.window().groups.len(), 2);
        assert_eq!(f.s.window().group_of(b), Some(0));
        assert_eq!(
            f.s.window().active_group,
            1,
            "the empty new pane has the focus"
        );
    }

    #[test]
    fn modifications_are_found_by_the_gutter_diff_and_wrap() {
        let mut f = fx(&[("a.txt", b"a\nb\nc\nd\ne\n")]);
        f.s.run_command("next_modification", &Value::Null);
        assert!(
            f.s.take_messages()
                .iter()
                .any(|m| m.contains("No modifications"))
        );
        // Lines 1 and 3 differ from the base.
        f.s.doc.set_diff_base(Some("a\nB\nc\nD\ne\n".into()));
        assert_eq!(caret_line(&f), 0);
        f.s.run_command("next_modification", &Value::Null);
        assert_eq!(caret_line(&f), 1);
        f.s.run_command("next_modification", &Value::Null);
        assert_eq!(caret_line(&f), 3);
        f.s.run_command("next_modification", &Value::Null);
        assert_eq!(caret_line(&f), 1, "wraps around");
        f.s.run_command("prev_modification", &Value::Null);
        assert_eq!(caret_line(&f), 3, "wraps around backwards");
        f.s.run_command("prev_modification", &Value::Null);
        assert_eq!(caret_line(&f), 1);
    }

    #[test]
    fn revert_hunk_puts_the_base_text_back() {
        let mut f = fx(&[("a.txt", b"a\nX\nc\n")]);
        f.s.doc.set_diff_base(Some("a\nb\nc\n".into()));
        f.s.run_command("next_modification", &Value::Null);
        f.s.run_command("revert_hunk", &Value::Null);
        assert_eq!(text(&f), "a\nb\nc\n");
    }

    #[test]
    fn insert_best_completion_inserts_what_the_matches_share() {
        let mut f = fx(&[("a.txt", b"foobar foobaz foo")]);
        f.s.run_command("move_to", &json!({"to": "eof"}));
        f.s.run_command("insert_best_completion", &json!({"default": "\t"}));
        assert_eq!(text(&f), "foobar foobaz fooba");
        // No more in common now: the default is inserted instead.
        f.s.run_command("insert_best_completion", &json!({"default": "!"}));
        assert_eq!(text(&f), "foobar foobaz fooba!");
    }

    #[test]
    fn insert_best_completion_takes_a_single_match() {
        let mut f = fx(&[("a.txt", b"hippopotamus hip")]);
        f.s.run_command("move_to", &json!({"to": "eof"}));
        f.s.run_command("insert_best_completion", &Value::Null);
        assert_eq!(text(&f), "hippopotamus hippopotamus");
    }

    #[test]
    fn close_others_and_to_the_right() {
        let mut f = fx(&[
            ("a.txt", b"a"),
            ("b.txt", b"b"),
            ("c.txt", b"c"),
            ("d.txt", b"d"),
        ]);
        let ids = f.s.doc_ids();
        assert_eq!(ids.len(), 4);
        // Close the tabs right of b.
        f.s.run_command("close_to_right", &json!({ "id": ids[1] }));
        assert_eq!(titles(&f.s), ["a.txt", "b.txt"]);
        // Close the others of b (the active tab is d's neighbour now).
        f.s.run_command("close_others", &json!({ "id": ids[1] }));
        assert_eq!(titles(&f.s), ["b.txt"]);
        assert_eq!(f.s.active_id(), ids[1]);
        // Without an id the active tab is the reference.
        f.s.run_command("new_file", &Value::Null);
        f.s.run_command("close_others", &Value::Null);
        assert_eq!(f.s.sheet_infos().len(), 1);
    }

    #[test]
    fn set_line_endings_changes_what_save_writes() {
        let mut f = fx(&[("a.txt", b"one\ntwo\n")]);
        for (ty, bytes) in [
            ("windows", &b"one\r\ntwo\r\n"[..]),
            ("cr", b"one\rtwo\r"),
            ("unix", b"one\ntwo\n"),
        ] {
            f.s.run_command("set_line_endings", &json!({ "type": ty }));
            assert!(f.s.save());
            assert_eq!(std::fs::read(f.t.path().join("a.txt")).unwrap(), bytes);
        }
        assert_eq!(f.s.status_info().line_endings, "Unix");
        f.s.run_command("set_line_endings", &json!({ "type": "windows" }));
        assert_eq!(f.s.status_info().line_endings, "Windows");
    }

    #[test]
    fn set_encoding_changes_what_save_writes() {
        let mut f = fx(&[("a.txt", "h\u{e9}".as_bytes())]);
        let read = |f: &Fx| std::fs::read(f.t.path().join("a.txt")).unwrap();
        f.s.run_command("set_encoding", &json!({ "encoding": "UTF-8 with BOM" }));
        f.s.save();
        assert_eq!(read(&f), b"\xEF\xBB\xBFh\xC3\xA9");
        f.s.run_command("set_encoding", &json!({ "encoding": "UTF-16 LE" }));
        f.s.save();
        assert_eq!(read(&f), b"h\x00\xE9\x00");
        f.s.run_command(
            "set_encoding",
            &json!({ "encoding": "Western (Windows 1252)" }),
        );
        f.s.save();
        assert_eq!(read(&f), b"h\xE9");
        assert_eq!(f.s.status_info().encoding, "windows-1252");
        f.s.run_command("set_encoding", &json!({ "encoding": "bogus" }));
        assert_eq!(f.s.status_info().encoding, "windows-1252");
    }

    #[test]
    fn reopen_with_encoding_rereads_the_file() {
        let mut f = fx(&[("a.txt", b"caf\xE9\n")]);
        // Not valid UTF-8: opened as windows-1252 already; force UTF-16 LE
        // bytes to be read as windows-1252 instead.
        std::fs::write(f.t.path().join("a.txt"), b"h\x00i\x00").unwrap();
        f.s.run_command("reopen_with_encoding", &json!({ "encoding": "UTF-16 LE" }));
        assert_eq!(f.s.doc.view().buffer().text(), "hi");
        assert_eq!(f.s.status_info().encoding, "UTF-16LE");
        // Dirty documents are not reloaded.
        f.s.run_command("insert", &json!({ "characters": "x" }));
        f.s.run_command("reopen_with_encoding", &json!({ "encoding": "UTF-8" }));
        assert_eq!(f.s.doc.view().buffer().text(), "xhi");
        assert!(
            f.s.take_messages()
                .iter()
                .any(|m| m.contains("Save or revert"))
        );
    }

    #[test]
    fn set_file_type_by_scope_name_and_path() {
        let mut f = fx(&[("a.txt", b"fn main() {}\n")]);
        assert_eq!(f.s.status_info().syntax, "Plain Text");
        f.s.run_command("set_file_type", &json!({ "syntax": "source.rust" }));
        assert_eq!(f.s.status_info().syntax, "Rust");
        f.s.run_command("set_file_type", &json!({ "syntax": "Plain Text" }));
        assert_eq!(f.s.status_info().syntax, "Plain Text");
        f.s.run_command(
            "set_file_type",
            &json!({ "syntax": "Packages/Rust/Rust.sublime-syntax" }),
        );
        assert_eq!(f.s.status_info().syntax, "Rust");
        f.s.run_command("set_file_type", &json!({ "syntax": "Nope" }));
        assert_eq!(f.s.status_info().syntax, "Rust");
        assert!(f.s.take_messages().iter().any(|m| m.contains("No syntax")));
    }

    #[test]
    fn indentation_conversion_round_trips_and_is_one_undo_step() {
        let mut f = fx(&[("a.txt", b"\tone\n    two\n  \tthree\nx\ty\n")]);
        f.s.run_command("set_setting", &json!({"setting": "tab_size", "value": 4}));
        f.s.run_command("expand_tabs", &json!({ "set_translate_tabs": true }));
        assert_eq!(
            f.s.doc.view().buffer().text(),
            "    one\n    two\n    three\nx\ty\n"
        );
        assert!(f.s.status_info().indentation.starts_with("Spaces"));
        f.s.run_command("unexpand_tabs", &json!({ "set_translate_tabs": true }));
        assert_eq!(
            f.s.doc.view().buffer().text(),
            "\tone\n\ttwo\n\tthree\nx\ty\n"
        );
        assert!(f.s.status_info().indentation.starts_with("Tab Size"));
        f.s.run_command("undo", &Value::Null);
        assert_eq!(
            f.s.doc.view().buffer().text(),
            "    one\n    two\n    three\nx\ty\n"
        );
    }

    #[test]
    fn renamed_and_deleted_paths_update_open_tabs() {
        let mut f = fx(&[("a.txt", b"a"), ("b.txt", b"b")]);
        let a = f.t.path().join("a.txt");
        let renamed = f.t.path().join("z.txt");
        f.s.path_renamed(&a, &renamed);
        assert_eq!(titles(&f.s), ["z.txt", "b.txt"]);
        let z = f.s.doc_ids()[0];
        assert_eq!(f.s.document(z).unwrap().path(), Some(renamed.as_path()));
        f.s.path_deleted(&renamed);
        assert_eq!(titles(&f.s), ["b.txt"]);
    }

    #[test]
    fn about_and_full_screen() {
        let mut f = fx(&[("a.txt", b"a")]);
        f.s.run_command("about", &Value::Null);
        assert!(f.s.take_messages().iter().any(|m| m.contains("Hyperlime")));
        f.s.run_command("toggle_full_screen", &Value::Null);
        assert_eq!(f.s.take_app_requests(), [AppRequest::ToggleFullScreen]);
    }
}
