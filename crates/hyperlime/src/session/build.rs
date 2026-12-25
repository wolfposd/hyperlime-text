//! Build systems in the session: discovery, the `build` family of commands,
//! the running build's output and error navigation.
//!
//! Build systems come from every `*.sublime-build` resource of the package
//! set (Hyperlime's embedded ones live in the `Hyperlime` package and lose
//! against a same-named system of any other package). A build runs through
//! [`hl_build::BuildRunner`]; the session polls its channel from
//! [`Session::poll_background`], and a small timer thread wakes the event loop
//! while a build runs.
//!
//! The output is appended to the `exec` output panel's document (see
//! `session/panels.rs`); `next_result` / `prev_result` parse that panel's
//! `result_*` view settings against its text.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use hl_build::{
    BuildContext, BuildError, BuildEvent, BuildHandle, BuildRunner, BuildSystem, Platform,
    select_build_system,
};
use serde_json::{Value, json};

use super::Session;
use crate::app_event;
use crate::window::DocId;

/// How often the wake thread nudges the event loop while a build runs.
const WAKE_INTERVAL: Duration = Duration::from_millis(30);

/// One discovered build system and where it came from.
#[derive(Debug, Clone)]
pub struct Known {
    /// The parsed system.
    pub system: BuildSystem,
    /// Its resource path (`Packages/Hyperlime/Rust.sublime-build`).
    pub resource: String,
}

/// The user's explicit choice (`Tools > Build System`); `None` is Automatic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    /// The system's name.
    pub system: String,
    /// A variant of it, if one was picked.
    pub variant: Option<String>,
}

/// A build in progress.
struct Running {
    handle: BuildHandle,
    cancelled: bool,
    /// Tells the wake thread to stop.
    stop: Arc<AtomicBool>,
}

/// Everything the session knows about builds.
#[derive(Default)]
pub struct BuildState {
    systems: Vec<Known>,
    choice: Option<Choice>,
    running: Option<Running>,
    /// The build output panel's document (`output.exec`); the runner's
    /// lines are appended to it.
    pub exec: Option<DocId>,
    /// The panel `next_result` / `prev_result` navigate (the shown output
    /// panel, else the build panel).
    pub result_panel: Option<DocId>,
    /// The error F4 last visited.
    current: Option<usize>,
    /// The plugin command (`target`) that runs the current build, if it
    /// isn't the built-in runner; `cancel_build` tells it to kill.
    target: Option<String>,
    /// The inline error phantoms (see `session/result_phantoms.rs`).
    pub(super) phantoms: super::result_phantoms::ResultPhantoms,
}

impl std::fmt::Debug for BuildState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BuildState")
            .field("systems", &self.systems.len())
            .field("choice", &self.choice)
            .finish_non_exhaustive()
    }
}

impl BuildState {
    /// True while a build runs.
    pub fn is_running(&self) -> bool {
        self.running.is_some()
    }

    /// The remembered choice (`None` is Automatic).
    #[cfg(test)]
    pub fn choice(&self) -> Option<&Choice> {
        self.choice.as_ref()
    }

    /// The remembered choice as `(system, variant)`.
    pub(super) fn choice_pair(&self) -> Option<(String, Option<String>)> {
        self.choice
            .as_ref()
            .map(|c| (c.system.clone(), c.variant.clone()))
    }

    /// Remembers a choice if the system exists.
    pub(super) fn set_choice(&mut self, choice: Option<(String, Option<String>)>) {
        self.choice = choice
            .filter(|(s, _)| self.find(s).is_some())
            .map(|(system, variant)| Choice { system, variant });
    }

    /// Adds `system` (replacing a same-named one).
    pub(super) fn add_system(&mut self, system: BuildSystem, resource: String) {
        let name = system.name.clone();
        self.systems.retain(|k| k.system.name != name);
        self.systems.push(Known { system, resource });
    }

    fn find(&self, name: &str) -> Option<&BuildSystem> {
        self.systems
            .iter()
            .map(|k| &k.system)
            .find(|s| s.name.as_deref() == Some(name))
    }
}

/// A system's display name: its `name`, else the resource's file stem.
fn display_name(system: &BuildSystem, resource: &str) -> String {
    system.name.clone().unwrap_or_else(|| {
        let file = resource.rsplit('/').next().unwrap_or(resource);
        file.strip_suffix(".sublime-build").unwrap_or(file).into()
    })
}

/// Loads every `.sublime-build` of the package set. A system of the embedded
/// `Hyperlime` package is dropped when another package defines the same name.
fn discover(packages: &hl_resources::PackageSet) -> Vec<Known> {
    let mut out: Vec<Known> = Vec::new();
    for resource in packages.find_resources("*.sublime-build") {
        let text = match packages.load_resource(&resource) {
            Ok(t) => t,
            Err(e) => {
                app_event::log(&format!("build system {resource}: {e}"));
                continue;
            }
        };
        let mut system = match BuildSystem::parse(&text) {
            Ok(s) => s,
            Err(e) => {
                app_event::log(&format!("build system {resource}: {e}"));
                continue;
            }
        };
        let name = display_name(&system, &resource);
        system.name = Some(name.clone());
        let embedded = resource.starts_with("Packages/Hyperlime/");
        if let Some(i) = out
            .iter()
            .position(|k| k.system.name.as_ref() == Some(&name))
        {
            if embedded {
                continue;
            }
            out.remove(i);
        }
        out.push(Known { system, resource });
    }
    out
}

/// `1.2s` style duration.
fn secs(d: Duration) -> String {
    format!("{:.1}s", d.as_secs_f64())
}

impl Session {
    /// Build systems and the running build.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn build_state(&self) -> &BuildState {
        &self.build
    }

    /// The `Tools > Build System` list: (name, resource) of every discovered
    /// system, and the name of the chosen one (`None` is Automatic).
    pub fn build_system_list(&self) -> (Vec<(String, String)>, Option<String>) {
        let systems = self
            .build
            .systems
            .iter()
            .map(|k| {
                (
                    k.system.name.clone().unwrap_or_else(|| k.resource.clone()),
                    k.resource.clone(),
                )
            })
            .collect();
        (
            systems,
            self.build.choice.as_ref().map(|c| c.system.clone()),
        )
    }

    /// Re-reads the `.sublime-build` files (after a package rescan).
    pub(super) fn reload_build_systems(&mut self) {
        self.build.systems = discover(&self.packages);
        self.add_project_build_systems();
        if let Some(c) = &self.build.choice
            && self.build.find(&c.system).is_none()
        {
            self.build.choice = None;
        }
    }

    /// The context variables for the active document.
    pub(super) fn build_context(&self) -> BuildContext {
        let mut ctx = BuildContext::new();
        let file = self.doc.path().map(Path::to_path_buf);
        let folders = &self.window.folders;
        ctx.folder = file
            .as_deref()
            .and_then(|f| {
                let canon = super::canon(f);
                folders.iter().find(|d| canon.starts_with(d)).cloned()
            })
            .or_else(|| {
                file.as_deref()
                    .and_then(Path::parent)
                    .map(Path::to_path_buf)
            })
            .or_else(|| folders.first().cloned());
        ctx.file = file;
        ctx.project = self.project().map(|p| p.file.clone());
        ctx.packages = Some(self.dirs.packages());
        ctx.platform = Platform::current();
        ctx
    }

    /// The system for the active document under the remembered choice or
    /// Automatic selection.
    fn pick_system(&self) -> Option<&BuildSystem> {
        if let Some(c) = &self.build.choice {
            return self.build.find(&c.system);
        }
        let scope = self.doc.syntax_scope();
        let all: Vec<BuildSystem> = self
            .build
            .systems
            .iter()
            .map(|k| k.system.clone())
            .collect();
        let matcher = |sel: &str, sc: &str| hl_syntax::selector::matches_selector(sc, sel);
        let picked = select_build_system(&all, self.doc.path(), Some(&scope), &matcher)?;
        let name = picked.name.clone()?;
        self.build.find(&name)
    }

    /// `build`: `{"select": true}` opens the chooser, `{"system", "variant"}`
    /// pick explicitly (and are remembered), `{"variant"}` alone runs a
    /// variant of the current system.
    pub(super) fn build_command(&mut self, args: &Value) {
        if args.get("select").and_then(Value::as_bool).unwrap_or(false) {
            self.shell_requests
                .push(("build_select".into(), Value::Null));
            return;
        }
        let variant = args
            .get("variant")
            .and_then(Value::as_str)
            .map(str::to_owned);
        if let Some(name) = args.get("system").and_then(Value::as_str) {
            if self.build.find(name).is_none() {
                self.messages.push(format!("No build system named {name}"));
                return;
            }
            self.build.choice = Some(Choice {
                system: name.to_owned(),
                variant: variant.clone(),
            });
        }
        let Some(base) = self.pick_system().cloned() else {
            self.messages.push("No build system".into());
            return;
        };
        let variant = variant.or_else(|| {
            self.build
                .choice
                .as_ref()
                .filter(|c| c.system.as_str() == base.name.as_deref().unwrap_or(""))
                .and_then(|c| c.variant.clone())
        });
        let mut system = match &variant {
            Some(v) => match base.variant(v) {
                Some(s) => s,
                None => {
                    self.messages.push(format!(
                        "Build system {} has no variant {v}",
                        base.name.as_deref().unwrap_or("")
                    ));
                    return;
                }
            },
            None => base,
        };
        let save_all = self
            .doc
            .settings()
            .is_none_or(|s| s.get_bool("save_all_on_build", true));
        if save_all {
            self.save_all();
        }
        let ctx = self.build_context();
        if system.working_dir.is_none() {
            // A project's tool runs where its keyfile is (`mvn` does not look
            // for the `pom.xml` in the folders above), else in the folder.
            let project = ctx.file.as_deref().and_then(|f| {
                let folder = ctx.folder.as_deref().map(super::canon);
                system.keyfile_dir(&super::canon(f), folder.as_deref())
            });
            system.working_dir = project
                .or_else(|| ctx.folder.clone())
                .map(|p| p.to_string_lossy().into_owned());
        }
        self.start_build(system, ctx);
    }

    fn start_build(&mut self, system: BuildSystem, ctx: BuildContext) {
        self.set_build_errors_shown(true);
        if let Some(old) = self.build.target.take() {
            // The previous build is a plugin command's; it kills it itself
            // when it runs again, but a different target needs telling.
            if system.target.as_deref() != Some(old.as_str()) {
                self.run_command(&old, &json!({ "kill": true }));
            }
        }
        self.cancel_build_quiet();
        let expanded = system.expanded(&ctx);
        if let Some(target) = system
            .target
            .clone()
            .filter(|t| !t.is_empty() && t != "exec")
        {
            // `"target": "my_command"`: a window command (usually a plugin's,
            // a `Default.exec` look-alike) runs the build; it gets the
            // expanded system as arguments.
            let mut args = expanded.to_value();
            if let Some(o) = args.as_object_mut() {
                for key in [
                    "target", "variants", "name", "selector", "keyfiles", "cancel",
                ] {
                    o.remove(key);
                }
            }
            self.build.current = None;
            self.build.target = Some(target.clone());
            self.run_command(&target, &args);
            return;
        }
        let label = system.name.clone().unwrap_or_default();
        // The build output is the `exec` output panel's document; the
        // system's regexes become its `result_*` view settings, so F4 and
        // double-click navigation work on it like on any plugin panel.
        let exec = self.create_output_panel("exec", true);
        self.build.exec = Some(exec);
        self.build.result_panel = Some(exec);
        self.build.current = None;
        self.reset_exec_panel(
            exec,
            expanded.file_regex.as_deref().unwrap_or(""),
            expanded.line_regex.as_deref().unwrap_or(""),
            expanded.working_dir.as_deref().unwrap_or(""),
        );
        match BuildRunner::start(&system, &ctx) {
            Ok(handle) => {
                let stop = Arc::new(AtomicBool::new(false));
                if let Some(wake) = self.wake.clone() {
                    let stop = stop.clone();
                    let _ =
                        std::thread::Builder::new()
                            .name("build-wake".into())
                            .spawn(move || {
                                while !stop.load(Ordering::Relaxed) {
                                    std::thread::sleep(WAKE_INTERVAL);
                                    wake();
                                }
                            });
                }
                self.build.running = Some(Running {
                    handle,
                    cancelled: false,
                    stop,
                });
            }
            Err(e) => {
                if let Some(id) = self.build.exec {
                    self.append_panel_line(id, &format!("[Cannot start {label}: {e}]"));
                }
            }
        }
        self.shell_requests
            .push(("show_panel".into(), json!({ "panel": "output.exec" })));
    }

    fn cancel_build_quiet(&mut self) {
        if let Some(r) = &mut self.build.running {
            r.cancelled = true;
            r.handle.cancel();
        }
    }

    /// `cancel_build`.
    pub(super) fn cancel_build(&mut self) {
        if self.build.running.is_some() {
            self.cancel_build_quiet();
        }
        if let Some(target) = self.build.target.clone() {
            self.run_command(&target, &json!({ "kill": true }));
        }
    }

    /// `set_build_system {"file", "variant"?}`: `file` names a resource
    /// (`Packages/Rust/Rust.sublime-build`); empty or `Automatic` resets.
    pub(super) fn set_build_system(&mut self, args: &Value) {
        let file = args.get("file").and_then(Value::as_str).unwrap_or("");
        let file = file.strip_prefix("res://").unwrap_or(file);
        if file.is_empty() || file == "Automatic" {
            self.build.choice = None;
            self.messages.push("Build system: Automatic".into());
            return;
        }
        let found = self
            .build
            .systems
            .iter()
            .find(|k| k.resource == file)
            .and_then(|k| k.system.name.clone());
        match found {
            Some(system) => {
                let variant = args
                    .get("variant")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                self.messages.push(format!("Build system: {system}"));
                self.build.choice = Some(Choice { system, variant });
            }
            None => self.messages.push(format!("No build system {file}")),
        }
    }

    /// The rows of the build chooser: label and the `build` arguments that
    /// select it. Systems that match the active file come first, then the
    /// others.
    pub fn build_choices(&self) -> Vec<(String, Value)> {
        let scope = self.doc.syntax_scope();
        let matcher = |sel: &str, sc: &str| hl_syntax::selector::matches_selector(sc, sel);
        let path = self.doc.path();
        let (mut systems, rest): (Vec<&BuildSystem>, Vec<&BuildSystem>) = self
            .build
            .systems
            .iter()
            .map(|k| &k.system)
            .partition(|s| s.matches(path, Some(&scope), &matcher));
        systems.extend(rest);
        let mut out = Vec::new();
        for s in systems {
            let name = s.name.clone().unwrap_or_default();
            out.push((name.clone(), json!({ "system": name })));
            for v in s.variant_names() {
                out.push((
                    format!("{name} - {v}"),
                    json!({ "system": name, "variant": v }),
                ));
            }
        }
        out
    }

    /// Reads the running build's channel, appending to the `exec` panel's
    /// document. True if anything changed.
    pub(super) fn poll_build(&mut self) -> bool {
        let mut changed = false;
        let mut done: Option<(Option<i32>, Duration)> = None;
        let mut out: Vec<String> = Vec::new();
        if let Some(r) = &self.build.running {
            while let Ok(ev) = r.handle.events().try_recv() {
                changed = true;
                match ev {
                    BuildEvent::Output(l) => out.push(l),
                    BuildEvent::Error(e) => out.push(e),
                    BuildEvent::Finished { exit_code, elapsed } => {
                        done = Some((exit_code, elapsed));
                        break;
                    }
                }
            }
        }
        if let Some(id) = self.build.exec {
            for l in &out {
                self.append_panel_line(id, l);
            }
        }
        if let Some((code, elapsed)) = done
            && let Some(r) = self.build.running.take()
        {
            r.stop.store(true, Ordering::Relaxed);
            if let Some(id) = self.build.exec {
                self.append_panel_line(id, "");
                let tail = if r.cancelled {
                    "[Cancelled]".to_string()
                } else {
                    match code {
                        Some(c) if c != 0 => {
                            format!("[Finished in {} with exit code {c}]", secs(elapsed))
                        }
                        _ => format!("[Finished in {}]", secs(elapsed)),
                    }
                };
                self.append_panel_line(id, &tail);
            }
        }
        changed
    }

    /// The build output panel's lines (the `exec` panel document's text).
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn build_lines(&self) -> Vec<String> {
        let Some(id) = self.build.exec else {
            return Vec::new();
        };
        let Some(doc) = self.document(id) else {
            return Vec::new();
        };
        doc.view()
            .buffer()
            .text()
            .split('\n')
            .map(|l| l.strip_suffix('\r').unwrap_or(l).to_string())
            .collect()
    }

    /// The parsed results of the current result panel, in output order.
    pub fn build_errors(&self) -> Vec<(usize, BuildError)> {
        self.current_result_panel()
            .map(|id| self.panel_errors(id))
            .unwrap_or_default()
    }

    /// `next_result` / `prev_result`: visit the next result of the shown
    /// output panel (the build panel unless a plugin panel is shown), wrapping.
    pub(super) fn step_result(&mut self, forward: bool) {
        let errors = self.build_errors();
        let n = errors.len();
        if n == 0 {
            self.messages.push("No build results".into());
            return;
        }
        let next = match (self.build.current, forward) {
            (None, true) => 0,
            (None, false) => n - 1,
            (Some(i), true) => (i + 1) % n,
            (Some(i), false) => (i + n - 1) % n,
        };
        self.goto_result(&errors[next].1);
    }

    /// Opens the result on output line `line` (a double click in the panel).
    pub fn open_result_at_line(&mut self, line: usize) -> bool {
        let errors = self.build_errors();
        let Some(err) = errors
            .iter()
            .find(|(l, _)| *l == line)
            .map(|(_, e)| e.clone())
        else {
            return false;
        };
        self.goto_result(&err);
        true
    }

    fn goto_result(&mut self, err: &BuildError) {
        self.build.current = self
            .build_errors()
            .iter()
            .position(|(_, e)| e.file == err.file && e.line == err.line && e.column == err.column)
            .or(Some(0));
        if !err.file.is_file() {
            self.messages
                .push(format!("Cannot open {}", err.file.display()));
            return;
        }
        if let Err(e) = self.open_path_result(&err.file, false) {
            self.messages
                .push(format!("Cannot open {}: {e}", err.file.display()));
            return;
        }
        let row = err.line.unwrap_or(1).saturating_sub(1);
        let col = err.column.unwrap_or(1).saturating_sub(1);
        let pt = self.doc.view().buffer().text_point(row, col);
        self.doc
            .view_mut()
            .set_selection(hl_selection::Selection::from_regions([
                hl_text::Region::point(pt),
            ]));
        self.messages.push(if err.message.is_empty() {
            format!("{}:{}", err.file.display(), err.line.unwrap_or(1))
        } else {
            err.message.clone()
        });
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::paths::DataDirs;

    /// A session on `file` of a two-module Maven project `shop`, with the
    /// folder above the project open.
    fn maven(file: &str) -> (tempfile::TempDir, PathBuf, Session) {
        let t = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(t.path()).unwrap().join("work");
        std::fs::create_dir_all(root.join("shop/core")).unwrap();
        for (name, text) in [
            ("shop/pom.xml", "<project/>"),
            ("shop/core/pom.xml", "<project/>"),
            ("shop/core/App.java", "class App {}\n"),
            ("shop/core/tool.py", "print(1)\n"),
        ] {
            std::fs::write(root.join(name), text).unwrap();
        }
        let s = Session::with_args(
            DataDirs::at(t.path().join("data")),
            &[root.join(file)],
            std::slice::from_ref(&root),
            false,
        )
        .unwrap();
        (t, root, s)
    }

    #[test]
    fn files_of_a_maven_project_build_with_maven() {
        for (file, system) in [
            ("shop/core/App.java", "Maven"),
            ("shop/pom.xml", "Maven"),
            ("shop/core/tool.py", "Python"),
        ] {
            let (_t, _, s) = maven(file);
            let picked = s.pick_system().and_then(|b| b.name.as_deref());
            assert_eq!(picked, Some(system), "{file}");
        }
    }

    #[test]
    fn a_build_with_keyfiles_runs_in_the_project_folder() {
        let (_t, root, mut s) = maven("shop/core/App.java");
        let print = if cfg!(windows) { "cd" } else { "pwd -P" };
        let system = json!({ "name": "Where", "shell_cmd": print, "keyfiles": ["pom.xml"] });
        let system = BuildSystem::from_value(&system).unwrap();
        s.build.add_system(system, "test".into());
        s.build_command(&json!({ "system": "Where" }));
        for _ in 0..1000 {
            s.poll_background();
            if !s.build_state().is_running() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let lines = s.build_lines();
        let got = std::fs::canonicalize(lines[0].trim());
        assert_eq!(got.ok(), Some(root.join("shop")), "{lines:?}");
    }
}
