//! The settings store, view settings and named settings.

use hl_resources::format::load_value;
use hl_resources::{PackageSet, Platform, merged_settings};
use serde_json::{Map, Value, ser::PrettyFormatter};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};

const EXT: &str = ".sublime-settings";

/// Callback invoked with the keys whose resolved value changed.
type Callback = Rc<dyn Fn(&[String])>;

/// The layer a resolved value comes from, lowest priority first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Layer {
    /// Package `Preferences` files (Default ... User, incl. platform variants).
    Packages,
    /// `<Syntax Name>.sublime-settings`.
    Syntax,
    /// The project's `"settings"` object.
    Project,
    /// Runtime values set on the view.
    View,
}

/// Returns the settings name for a syntax file path: the file stem, e.g.
/// `Packages/Python/Python.sublime-syntax` gives `Python`.
pub fn syntax_name_from_path(path: &str) -> Option<String> {
    let file = path.rsplit('/').next()?;
    let stem = file.rsplit_once('.').map_or(file, |(s, _)| s);
    (!stem.is_empty()).then(|| stem.to_owned())
}

#[derive(Default)]
struct Callbacks(Vec<(String, Callback)>);

impl Callbacks {
    fn snapshot(&self) -> Vec<Callback> {
        self.0.iter().map(|(_, c)| c.clone()).collect()
    }
}

struct Shared {
    platform: Platform,
    /// Merged settings per base name (all packages, User last).
    files: HashMap<String, Map<String, Value>>,
    /// Contents of `Packages/User/<name>.sublime-settings` alone.
    user_files: HashMap<String, Map<String, Value>>,
    /// Merge of all packages except User (platform variants included).
    lower: HashMap<String, Map<String, Value>>,
    /// `Packages/User/<name> (<Platform>).sublime-settings` alone.
    user_variants: HashMap<String, Map<String, Value>>,
    errors: Vec<String>,
    project: Map<String, Value>,
    views: Vec<Weak<RefCell<ViewCell>>>,
    named: Vec<Weak<RefCell<NamedCell>>>,
}

struct ViewCell {
    syntax: Option<String>,
    local: Map<String, Value>,
    resolved: Map<String, Value>,
    cbs: Callbacks,
}

struct NamedCell {
    name: String,
    resolved: Map<String, Value>,
    /// Unsaved edits: `Some` = set, `None` = erased.
    edits: BTreeMap<String, Option<Value>>,
    cbs: Callbacks,
}

fn base_of_file(file: &str) -> Option<String> {
    let stem = file.strip_suffix(EXT)?;
    for p in [Platform::Osx, Platform::Windows, Platform::Linux] {
        if let Some(s) = stem.strip_suffix(&format!(" ({})", p.name())) {
            return Some(s.to_owned());
        }
    }
    Some(stem.to_owned())
}

type Files = HashMap<String, Map<String, Value>>;

struct Loaded {
    files: Files,
    user_files: Files,
    lower: Files,
    user_variants: Files,
    errors: Vec<String>,
}

fn read_object(set: &PackageSet, pkg: &str, file: &str) -> Option<Map<String, Value>> {
    let bytes = set
        .load_binary_resource(&format!("Packages/{pkg}/{file}"))
        .ok()?;
    match load_value(file, &bytes) {
        Ok(Value::Object(m)) => Some(m),
        _ => None,
    }
}

/// Merges all packages except `User`, per package base then platform variant.
fn merge_lower(set: &PackageSet, base: &str, platform: Platform) -> Map<String, Value> {
    let mut out = Map::new();
    for pkg in set.package_names().filter(|p| *p != "User") {
        for f in [
            format!("{base}{EXT}"),
            format!("{base} ({}){EXT}", platform.name()),
        ] {
            out.extend(read_object(set, pkg, &f).unwrap_or_default());
        }
    }
    out
}

fn load_all(set: &PackageSet, platform: Platform) -> Loaded {
    let mut bases = BTreeSet::from(["Preferences".to_owned()]);
    for res in set.find_resources(&format!("*{EXT}")) {
        let parts: Vec<&str> = res.split('/').collect();
        if parts.len() == 3 {
            bases.extend(base_of_file(parts[2]));
        }
    }
    let mut l = Loaded {
        files: Files::new(),
        user_files: Files::new(),
        lower: Files::new(),
        user_variants: Files::new(),
        errors: Vec::new(),
    };
    for b in bases {
        let m = merged_settings(set, &b, platform);
        l.errors.extend(
            m.errors
                .iter()
                .map(|e| format!("{}: {}", e.resource, e.error)),
        );
        l.files.insert(b.clone(), m.settings);
        l.lower.insert(b.clone(), merge_lower(set, &b, platform));
        if let Some(m) = read_object(set, "User", &format!("{b}{EXT}")) {
            l.user_files.insert(b.clone(), m);
        }
        if let Some(m) = read_object(set, "User", &format!("{b} ({}){EXT}", platform.name())) {
            l.user_variants.insert(b, m);
        }
    }
    l
}

fn resolve(s: &Shared, syntax: Option<&str>, local: &Map<String, Value>) -> Map<String, Value> {
    let mut out = s.files.get("Preferences").cloned().unwrap_or_default();
    if let Some(m) = syntax.and_then(|n| s.files.get(n)) {
        out.extend(m.clone());
    }
    out.extend(s.project.clone());
    out.extend(local.clone());
    out
}

fn diff(old: &Map<String, Value>, new: &Map<String, Value>) -> Vec<String> {
    let mut v: Vec<String> = new
        .iter()
        .filter(|(k, val)| old.get(*k) != Some(*val))
        .map(|(k, _)| k.clone())
        .collect();
    v.extend(old.keys().filter(|k| !new.contains_key(*k)).cloned());
    v
}

/// Named-settings resolution: lower packages, then the User file with
/// pending edits, then the User platform variant (which wins over plain User).
fn resolve_named(
    s: &Shared,
    name: &str,
    edits: &BTreeMap<String, Option<Value>>,
) -> Map<String, Value> {
    let mut user = s.user_files.get(name).cloned().unwrap_or_default();
    apply_edits(&mut user, edits);
    let mut out = s.lower.get(name).cloned().unwrap_or_default();
    out.extend(user);
    out.extend(s.user_variants.get(name).cloned().unwrap_or_default());
    out
}

fn apply_edits(base: &mut Map<String, Value>, edits: &BTreeMap<String, Option<Value>>) {
    for (k, v) in edits {
        match v {
            Some(v) => {
                base.insert(k.clone(), v.clone());
            }
            None => {
                base.shift_remove(k);
            }
        }
    }
}

fn refresh_view(shared: &RefCell<Shared>, cell: &RefCell<ViewCell>) {
    let new = {
        let (s, c) = (shared.borrow(), cell.borrow());
        resolve(&s, c.syntax.as_deref(), &c.local)
    };
    let (changed, cbs) = {
        let mut c = cell.borrow_mut();
        let ch = diff(&c.resolved, &new);
        if ch.is_empty() {
            return;
        }
        c.resolved = new;
        (ch, c.cbs.snapshot())
    };
    for cb in cbs {
        cb(&changed);
    }
}

fn refresh_named(shared: &RefCell<Shared>, cell: &RefCell<NamedCell>) {
    let new = {
        let (s, c) = (shared.borrow(), cell.borrow());
        resolve_named(&s, &c.name, &c.edits)
    };
    let (changed, cbs) = {
        let mut c = cell.borrow_mut();
        let ch = diff(&c.resolved, &new);
        if ch.is_empty() {
            return;
        }
        c.resolved = new;
        (ch, c.cbs.snapshot())
    };
    for cb in cbs {
        cb(&changed);
    }
}

fn refresh_all(shared: &Rc<RefCell<Shared>>) {
    let (views, named): (Vec<_>, Vec<_>) = {
        let mut s = shared.borrow_mut();
        s.views.retain(|w| w.strong_count() > 0);
        s.named.retain(|w| w.strong_count() > 0);
        (
            s.views.iter().filter_map(Weak::upgrade).collect(),
            s.named.iter().filter_map(Weak::upgrade).collect(),
        )
    };
    for v in views {
        refresh_view(shared, &v);
    }
    for n in named {
        refresh_named(shared, &n);
    }
}

/// Global settings state: package-level, syntax-specific and project layers
/// for every syntax. Cheap to clone; clones share state (single-threaded).
#[derive(Clone)]
pub struct SettingsStore {
    shared: Rc<RefCell<Shared>>,
}

impl std::fmt::Debug for SettingsStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SettingsStore").finish_non_exhaustive()
    }
}

fn project_settings(project: Option<&Value>) -> Map<String, Value> {
    match project.and_then(|p| p.get("settings")) {
        Some(Value::Object(m)) => m.clone(),
        _ => Map::new(),
    }
}

impl SettingsStore {
    /// Loads every `*.sublime-settings` in `set` for `platform`. `project` is
    /// the parsed `.sublime-project` (only its `"settings"` object is used).
    pub fn new(set: &PackageSet, platform: Platform, project: Option<&Value>) -> SettingsStore {
        let l = load_all(set, platform);
        SettingsStore {
            shared: Rc::new(RefCell::new(Shared {
                platform,
                files: l.files,
                user_files: l.user_files,
                lower: l.lower,
                user_variants: l.user_variants,
                errors: l.errors,
                project: project_settings(project),
                views: Vec::new(),
                named: Vec::new(),
            })),
        }
    }

    /// Re-reads all settings files from `set` and notifies every view and
    /// named-settings handle whose resolved values changed.
    pub fn reload(&self, set: &PackageSet) {
        let platform = self.shared.borrow().platform;
        let l = load_all(set, platform);
        {
            let mut s = self.shared.borrow_mut();
            s.files = l.files;
            s.user_files = l.user_files;
            s.lower = l.lower;
            s.user_variants = l.user_variants;
            s.errors = l.errors;
        }
        refresh_all(&self.shared);
    }

    /// Replaces the project layer (`None` = no project) and notifies.
    pub fn set_project(&self, project: Option<&Value>) {
        self.shared.borrow_mut().project = project_settings(project);
        refresh_all(&self.shared);
    }

    /// Human-readable descriptions of settings files that failed to parse in
    /// the last load.
    pub fn errors(&self) -> Vec<String> {
        self.shared.borrow().errors.clone()
    }

    /// Creates a settings handle for a new view with the given syntax name
    /// (e.g. `"Python"`; see [`syntax_name_from_path`]).
    pub fn view_settings(&self, syntax: Option<&str>) -> ViewSettings {
        let cell = Rc::new(RefCell::new(ViewCell {
            syntax: syntax.map(str::to_owned),
            local: Map::new(),
            resolved: Map::new(),
            cbs: Callbacks::default(),
        }));
        {
            let s = self.shared.borrow();
            let c = &mut *cell.borrow_mut();
            c.resolved = resolve(&s, c.syntax.as_deref(), &c.local);
        }
        self.shared.borrow_mut().views.push(Rc::downgrade(&cell));
        ViewSettings {
            shared: self.shared.clone(),
            cell,
        }
    }

    /// Non-layered access to `<name>.sublime-settings` (the `.sublime-settings`
    /// suffix is optional), like `sublime.load_settings`. Repeated calls for
    /// the same name share one handle state.
    pub fn load_settings(&self, name: &str) -> NamedSettings {
        let base = name.strip_suffix(EXT).unwrap_or(name).to_owned();
        let existing = self
            .shared
            .borrow()
            .named
            .iter()
            .filter_map(Weak::upgrade)
            .find(|c| c.borrow().name == base);
        let cell = existing.unwrap_or_else(|| {
            let resolved = resolve_named(&self.shared.borrow(), &base, &BTreeMap::new());
            let cell = Rc::new(RefCell::new(NamedCell {
                name: base,
                resolved,
                edits: BTreeMap::new(),
                cbs: Callbacks::default(),
            }));
            self.shared.borrow_mut().named.push(Rc::downgrade(&cell));
            cell
        });
        NamedSettings {
            shared: self.shared.clone(),
            cell,
        }
    }
}

macro_rules! typed_getters {
    () => {
        /// Boolean value of `key`, or `default` if missing or not a bool.
        pub fn get_bool(&self, key: &str, default: bool) -> bool {
            self.get(key).and_then(|v| v.as_bool()).unwrap_or(default)
        }
        /// Unsigned integer value of `key`, or `default`.
        pub fn get_u64(&self, key: &str, default: u64) -> u64 {
            self.get(key).and_then(|v| v.as_u64()).unwrap_or(default)
        }
        /// Signed integer value of `key`, or `default`.
        pub fn get_i64(&self, key: &str, default: i64) -> i64 {
            self.get(key).and_then(|v| v.as_i64()).unwrap_or(default)
        }
        /// Float value of `key` (integers convert), or `default`.
        pub fn get_f64(&self, key: &str, default: f64) -> f64 {
            self.get(key).and_then(|v| v.as_f64()).unwrap_or(default)
        }
        /// String value of `key`, or `default`.
        pub fn get_str(&self, key: &str, default: &str) -> String {
            match self.get(key) {
                Some(Value::String(s)) => s,
                _ => default.to_owned(),
            }
        }
    };
}

/// Resolved settings of one view. Clones refer to the same view.
#[derive(Clone)]
pub struct ViewSettings {
    shared: Rc<RefCell<Shared>>,
    cell: Rc<RefCell<ViewCell>>,
}

impl std::fmt::Debug for ViewSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let c = self.cell.borrow();
        f.debug_struct("ViewSettings")
            .field("syntax", &c.syntax)
            .field("local", &c.local)
            .finish_non_exhaustive()
    }
}

impl ViewSettings {
    /// The resolved value of `key` (view, then project, syntax, packages).
    /// Returns a clone because the value lives inside a `RefCell`.
    pub fn get(&self, key: &str) -> Option<Value> {
        self.cell.borrow().resolved.get(key).cloned()
    }

    typed_getters!();

    /// Whether `key` resolves to any value.
    pub fn has(&self, key: &str) -> bool {
        self.cell.borrow().resolved.contains_key(key)
    }

    /// Which layer provides the resolved value of `key`.
    pub fn layer_of(&self, key: &str) -> Option<Layer> {
        let c = self.cell.borrow();
        let s = self.shared.borrow();
        if c.local.contains_key(key) {
            Some(Layer::View)
        } else if s.project.contains_key(key) {
            Some(Layer::Project)
        } else if c
            .syntax
            .as_deref()
            .and_then(|n| s.files.get(n))
            .is_some_and(|m| m.contains_key(key))
        {
            Some(Layer::Syntax)
        } else if s
            .files
            .get("Preferences")
            .is_some_and(|m| m.contains_key(key))
        {
            Some(Layer::Packages)
        } else {
            None
        }
    }

    /// A snapshot of all resolved settings.
    pub fn to_map(&self) -> Map<String, Value> {
        self.cell.borrow().resolved.clone()
    }

    /// Sets a view-local value (highest priority).
    pub fn set(&self, key: &str, value: Value) {
        self.cell.borrow_mut().local.insert(key.to_owned(), value);
        refresh_view(&self.shared, &self.cell);
    }

    /// Removes a view-local value, revealing the lower layers.
    pub fn erase(&self, key: &str) {
        self.cell.borrow_mut().local.shift_remove(key);
        refresh_view(&self.shared, &self.cell);
    }

    /// The syntax name selecting the syntax layer.
    pub fn syntax(&self) -> Option<String> {
        self.cell.borrow().syntax.clone()
    }

    /// Changes the syntax layer (e.g. after the user switches syntax).
    pub fn set_syntax(&self, syntax: Option<&str>) {
        self.cell.borrow_mut().syntax = syntax.map(str::to_owned);
        refresh_view(&self.shared, &self.cell);
    }

    /// Registers `callback` under `tag`. It receives the keys whose
    /// *resolved* value changed (added, removed or different) and runs once
    /// per change event (set, erase, syntax switch, project change, reload).
    /// Writes that leave the resolved value unchanged do not fire it.
    pub fn add_on_change(&self, tag: &str, callback: impl Fn(&[String]) + 'static) {
        self.cell
            .borrow_mut()
            .cbs
            .0
            .push((tag.to_owned(), Rc::new(callback)));
    }

    /// Removes all callbacks registered under `tag`.
    pub fn clear_on_change(&self, tag: &str) {
        self.cell.borrow_mut().cbs.0.retain(|(t, _)| t != tag);
    }
}

/// What to write to disk for [`NamedSettings::save_payload`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavePayload {
    /// Virtual resource path, e.g. `Packages/User/Foo.sublime-settings`.
    pub resource: String,
    /// File name inside the User directory, e.g. `Foo.sublime-settings`.
    pub file_name: String,
    /// JSON text (tab-indented, trailing newline).
    pub bytes: Vec<u8>,
}

/// Non-layered named settings (`sublime.load_settings`).
///
/// Reads resolve as: all packages except User (in package order), then the
/// User file with unsaved edits, then a User platform variant
/// (`<name> (<Platform>).sublime-settings`). `set`/`erase` only touch the User
/// file, so `erase` immediately reveals the value from lower packages. A User
/// platform-variant file wins over the plain User file, so edits to a key it
/// defines are shadowed by it.
#[derive(Clone)]
pub struct NamedSettings {
    shared: Rc<RefCell<Shared>>,
    cell: Rc<RefCell<NamedCell>>,
}

impl std::fmt::Debug for NamedSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NamedSettings")
            .field("name", &self.cell.borrow().name)
            .finish_non_exhaustive()
    }
}

impl NamedSettings {
    /// The resolved value of `key`.
    pub fn get(&self, key: &str) -> Option<Value> {
        self.cell.borrow().resolved.get(key).cloned()
    }

    typed_getters!();

    /// Whether `key` has a value.
    pub fn has(&self, key: &str) -> bool {
        self.cell.borrow().resolved.contains_key(key)
    }

    /// Sets a value (unsaved until [`NamedSettings::save_payload`] is written).
    pub fn set(&self, key: &str, value: Value) {
        self.cell
            .borrow_mut()
            .edits
            .insert(key.to_owned(), Some(value));
        refresh_named(&self.shared, &self.cell);
    }

    /// Erases a key.
    pub fn erase(&self, key: &str) {
        self.cell.borrow_mut().edits.insert(key.to_owned(), None);
        refresh_named(&self.shared, &self.cell);
    }

    /// Registers a change callback; same semantics as
    /// [`ViewSettings::add_on_change`].
    pub fn add_on_change(&self, tag: &str, callback: impl Fn(&[String]) + 'static) {
        self.cell
            .borrow_mut()
            .cbs
            .0
            .push((tag.to_owned(), Rc::new(callback)));
    }

    /// Removes callbacks registered under `tag`.
    pub fn clear_on_change(&self, tag: &str) {
        self.cell.borrow_mut().cbs.0.retain(|(t, _)| t != tag);
    }

    fn user_contents(&self) -> Map<String, Value> {
        let c = self.cell.borrow();
        let mut m = self
            .shared
            .borrow()
            .user_files
            .get(&c.name)
            .cloned()
            .unwrap_or_default();
        apply_edits(&mut m, &c.edits);
        m
    }

    /// The User file contents that saving would write: the existing
    /// `Packages/User/<name>` object with unsaved edits applied. Performs no
    /// I/O. Call [`NamedSettings::mark_saved`] once written.
    pub fn save_payload(&self) -> SavePayload {
        let name = self.cell.borrow().name.clone();
        let mut bytes = Vec::new();
        let fmt = PrettyFormatter::with_indent(b"\t");
        let mut ser = serde_json::Serializer::with_formatter(&mut bytes, fmt);
        serde::Serialize::serialize(&Value::Object(self.user_contents()), &mut ser)
            .expect("serializing a JSON value to memory cannot fail");
        bytes.push(b'\n');
        SavePayload {
            resource: format!("Packages/User/{name}{EXT}"),
            file_name: format!("{name}{EXT}"),
            bytes,
        }
    }

    /// Records that [`NamedSettings::save_payload`] was written: pending edits
    /// become part of the stored User/merged state. Emits no notification
    /// (resolved values do not change).
    pub fn mark_saved(&self) {
        let user = self.user_contents();
        let mut c = self.cell.borrow_mut();
        let mut s = self.shared.borrow_mut();
        s.user_files.insert(c.name.clone(), user);
        c.edits.clear();
    }

    /// Explicit save helper: writes the payload atomically into `user_dir`
    /// (the `Packages/User` directory), creating it if needed, then calls
    /// [`NamedSettings::mark_saved`]. Returns the written path.
    pub fn save(&self, user_dir: &Path) -> std::io::Result<PathBuf> {
        let p = self.save_payload();
        std::fs::create_dir_all(user_dir)?;
        let dest = user_dir.join(&p.file_name);
        let tmp = user_dir.join(format!("{}.tmp", p.file_name));
        std::fs::write(&tmp, &p.bytes)?;
        std::fs::rename(&tmp, &dest)?;
        self.mark_saved();
        Ok(dest)
    }
}
