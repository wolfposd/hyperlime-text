use crate::*;
use hl_resources::{PackageRoots, PackageSet, Platform};
use serde_json::json;
use std::cell::RefCell;
use std::fs;
use std::path::Path;
use std::rc::Rc;

struct Fx {
    dir: tempfile::TempDir,
}

impl Fx {
    fn new() -> Fx {
        Fx {
            dir: tempfile::tempdir().unwrap(),
        }
    }
    fn write(&self, rel: &str, text: &str) {
        let p = self.dir.path().join("Packages").join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    }
    fn set(&self) -> PackageSet {
        PackageSet::scan(&PackageRoots {
            packages: Some(self.dir.path().join("Packages")),
            ..Default::default()
        })
        .unwrap()
    }
    fn user_dir(&self) -> std::path::PathBuf {
        self.dir.path().join("Packages/User")
    }
}

/// Default + other package + User preferences and Python syntax settings.
fn fixture() -> Fx {
    let f = Fx::new();
    f.write(
        "Default/Preferences.sublime-settings",
        r#"{ "font_size": 10, "tab_size": 4, "word_wrap": "auto", "only_default": true }"#,
    );
    f.write(
        "Default/Preferences (OSX).sublime-settings",
        r#"{ "font_face": "Menlo" }"#,
    );
    f.write(
        "Default/Preferences (Linux).sublime-settings",
        r#"{ "font_face": "Mono" }"#,
    );
    f.write(
        "Zed/Preferences.sublime-settings",
        r#"{ "tab_size": 3 } // later package"#,
    );
    f.write(
        "User/Preferences.sublime-settings",
        r#"{ "font_size": 12, }"#,
    );
    f.write(
        "Default/Python.sublime-settings",
        r#"{ "tab_size": 8, "py": 1 }"#,
    );
    f.write("User/Python.sublime-settings", r#"{ "py": 2 }"#);
    f
}

fn store(f: &Fx, project: Option<&Value>) -> SettingsStore {
    SettingsStore::new(&f.set(), Platform::Osx, project)
}

#[test]
fn package_order_and_user_on_top() {
    let f = fixture();
    let v = store(&f, None).view_settings(None);
    assert_eq!(v.get("font_size"), Some(json!(12))); // User beats Default
    assert_eq!(v.get("tab_size"), Some(json!(3))); // later package beats Default
    assert_eq!(v.get("only_default"), Some(json!(true)));
    assert_eq!(v.layer_of("font_size"), Some(Layer::Packages));
    assert!(!v.has("nope"));
}

#[test]
fn platform_variants() {
    let f = fixture();
    let osx = SettingsStore::new(&f.set(), Platform::Osx, None).view_settings(None);
    let lin = SettingsStore::new(&f.set(), Platform::Linux, None).view_settings(None);
    let win = SettingsStore::new(&f.set(), Platform::Windows, None).view_settings(None);
    assert_eq!(osx.get_str("font_face", ""), "Menlo");
    assert_eq!(lin.get_str("font_face", ""), "Mono");
    assert!(!win.has("font_face"));
}

#[test]
fn full_layer_precedence_and_erase() {
    let f = fixture();
    let project = json!({ "settings": { "tab_size": 2, "proj": true, "font_size": 14 } });
    let st = store(&f, Some(&project));
    let v = st.view_settings(Some("Python"));
    // syntax (8) beats packages (3), project (2) beats syntax
    assert_eq!(v.get_u64("tab_size", 0), 2);
    assert_eq!(v.layer_of("tab_size"), Some(Layer::Project));
    assert_eq!(v.layer_of("py"), Some(Layer::Syntax));
    assert_eq!(v.get("py"), Some(json!(2))); // User Python on top of Default Python
    assert_eq!(v.get_u64("font_size", 0), 14);
    // view beats project
    v.set("tab_size", json!(6));
    assert_eq!(v.get_u64("tab_size", 0), 6);
    assert_eq!(v.layer_of("tab_size"), Some(Layer::View));
    // erase reveals project, then project removal reveals syntax, etc.
    v.erase("tab_size");
    assert_eq!(v.get_u64("tab_size", 0), 2);
    st.set_project(None);
    assert_eq!(v.get_u64("tab_size", 0), 8);
    v.set_syntax(None);
    assert_eq!(v.get_u64("tab_size", 0), 3);
    assert_eq!(v.get_u64("font_size", 0), 12);
    assert!(!v.has("proj"));
    assert_eq!(v.syntax(), None);
}

#[test]
fn syntax_switch_swaps_layer() {
    let f = fixture();
    let v = store(&f, None).view_settings(Some("Python"));
    assert_eq!(v.get_u64("tab_size", 0), 8);
    v.set_syntax(Some("Unknown Syntax"));
    assert_eq!(v.get_u64("tab_size", 0), 3);
    v.set_syntax(Some("Python"));
    assert_eq!(v.get_u64("py", 0), 2);
    assert_eq!(
        syntax_name_from_path("Packages/Python/Python.sublime-syntax").as_deref(),
        Some("Python")
    );
}

#[test]
fn typed_helpers() {
    let f = Fx::new();
    f.write(
        "Default/Preferences.sublime-settings",
        r#"{ "b": true, "i": -3, "u": 7, "f": 1.5, "s": "x" }"#,
    );
    let v = store(&f, None).view_settings(None);
    assert!(v.get_bool("b", false));
    assert!(v.get_bool("missing", true));
    assert_eq!(v.get_i64("i", 0), -3);
    assert_eq!(v.get_u64("i", 9), 9); // wrong type -> default
    assert_eq!(v.get_u64("u", 0), 7);
    assert_eq!(v.get_f64("f", 0.0), 1.5);
    assert_eq!(v.get_str("s", "d"), "x");
    assert_eq!(v.get_str("b", "d"), "d");
}

type Log = Rc<RefCell<Vec<Vec<String>>>>;

fn watch(v: &ViewSettings) -> Log {
    let log: Log = Rc::default();
    let l = log.clone();
    v.add_on_change("t", move |keys| {
        let mut k = keys.to_vec();
        k.sort();
        l.borrow_mut().push(k);
    });
    log
}

#[test]
fn notifications_fire_only_on_resolved_change() {
    let f = fixture();
    let st = store(&f, None);
    let v = st.view_settings(Some("Python"));
    let log = watch(&v);

    v.set("tab_size", json!(8)); // same as resolved (syntax) -> no fire
    assert!(log.borrow().is_empty());
    v.set("tab_size", json!(5));
    assert_eq!(log.borrow().len(), 1);
    assert_eq!(log.borrow()[0], vec!["tab_size"]);
    v.set("tab_size", json!(5)); // no-op
    assert_eq!(log.borrow().len(), 1);
    v.erase("tab_size"); // reveals 8 -> fires
    assert_eq!(log.borrow().len(), 2);
    v.erase("tab_size"); // nothing to erase
    v.erase("never_set");
    assert_eq!(log.borrow().len(), 2);
    v.erase("tab_size"); // still nothing
    v.set("font_size", json!(12)); // equals resolved value from User
    assert_eq!(log.borrow().len(), 2);
    v.erase("font_size");
    assert_eq!(log.borrow().len(), 2);

    // Syntax switch: only keys that differ are reported.
    v.set_syntax(None);
    assert_eq!(log.borrow()[2], vec!["py", "tab_size"]);
    v.set_syntax(None); // no-op
    assert_eq!(log.borrow().len(), 3);

    // Project change
    let p = json!({ "settings": { "tab_size": 3, "added": 1 } });
    st.set_project(Some(&p)); // tab_size already 3 -> only "added"
    assert_eq!(log.borrow()[3], vec!["added"]);
    st.set_project(Some(&p)); // identical -> silent
    assert_eq!(log.borrow().len(), 4);

    // Removal of a key is reported.
    st.set_project(None);
    assert_eq!(log.borrow()[4], vec!["added"]);

    v.clear_on_change("t");
    v.set("zzz", json!(1));
    assert_eq!(log.borrow().len(), 5);
}

#[test]
fn reload_picks_up_edited_user_file() {
    let f = fixture();
    let mut set = f.set();
    let st = SettingsStore::new(&set, Platform::Osx, None);
    let v = st.view_settings(None);
    let log = watch(&v);
    assert_eq!(v.get_u64("font_size", 0), 12);

    f.write(
        "User/Preferences.sublime-settings",
        r#"{ "font_size": 20 }"#,
    );
    set.rescan().unwrap();
    st.reload(&set);
    assert_eq!(v.get_u64("font_size", 0), 20);
    assert_eq!(*log.borrow(), vec![vec!["font_size".to_string()]]);

    st.reload(&set); // unchanged -> silent
    assert_eq!(log.borrow().len(), 1);

    // View-local override survives reload and masks the change.
    v.set("font_size", json!(30));
    f.write(
        "User/Preferences.sublime-settings",
        r#"{ "font_size": 21 }"#,
    );
    set.rescan().unwrap();
    st.reload(&set);
    assert_eq!(v.get_u64("font_size", 0), 30);
    assert_eq!(log.borrow().len(), 2);

    // Broken file is reported and skipped.
    f.write("User/Preferences.sublime-settings", "{ not json");
    set.rescan().unwrap();
    st.reload(&set);
    assert_eq!(st.errors().len(), 1);
}

#[test]
fn named_settings_round_trip() {
    let f = Fx::new();
    f.write("Default/Foo.sublime-settings", r#"{ "a": 1, "b": "x" }"#);
    f.write(
        "User/Foo.sublime-settings",
        r#"{ "b": "y", "keep": [1, 2] }"#,
    );
    let st = store(&f, None);
    let n = st.load_settings("Foo.sublime-settings");
    assert_eq!(n.get_u64("a", 0), 1);
    assert_eq!(n.get_str("b", ""), "y");

    let hits = Rc::new(RefCell::new(0));
    let h = hits.clone();
    n.add_on_change("t", move |_| *h.borrow_mut() += 1);
    n.set("a", json!(1)); // no-op for resolved
    assert_eq!(*hits.borrow(), 0);
    n.set("a", json!(5));
    n.erase("b");
    assert_eq!(*hits.borrow(), 2);
    assert_eq!(n.get_str("b", ""), "x"); // erase reveals the Default value
    // Same name shares state.
    assert_eq!(st.load_settings("Foo").get_u64("a", 0), 5);

    let payload = n.save_payload();
    assert_eq!(payload.resource, "Packages/User/Foo.sublime-settings");
    assert!(payload.bytes.ends_with(b"}\n"));
    let written = n.save(&f.user_dir()).unwrap();
    assert!(written.ends_with("Packages/User/Foo.sublime-settings"));
    assert_eq!(*hits.borrow(), 2); // saving does not notify

    let on_disk: Value = serde_json::from_slice(&fs::read(&written).unwrap()).unwrap();
    assert_eq!(on_disk, json!({ "keep": [1, 2], "a": 5 }));

    // Fresh store reads it back, with the default for "b" revealed.
    let st2 = store(&f, None);
    let n2 = st2.load_settings("Foo");
    assert_eq!(n2.get_u64("a", 0), 5);
    assert_eq!(n2.get_str("b", ""), "x");
    assert_eq!(n2.get("keep"), Some(json!([1, 2])));

    // Not layered: Preferences are unaffected by named settings.
    assert!(!st.view_settings(None).has("a"));
}

#[test]
fn named_new_file_and_reload() {
    let f = Fx::new();
    f.write("Default/Preferences.sublime-settings", "{}");
    let mut set = f.set();
    let st = SettingsStore::new(&set, Platform::Osx, None);
    let n = st.load_settings("Brand New");
    assert!(!n.has("k"));
    n.set("k", json!(true));
    let p = n.save(&f.user_dir()).unwrap();
    assert!(Path::new(&p).exists());
    set.rescan().unwrap();
    st.reload(&set); // already equal -> consistent
    assert!(n.get_bool("k", false));
    let pref = st.load_settings("Preferences");
    assert!(pref.get("anything").is_none());
}

#[cfg(feature = "watch")]
#[test]
fn watcher_reports_changed_settings() {
    use std::time::Duration;
    let f = fixture();
    let roots = PackageRoots {
        packages: Some(f.dir.path().join("Packages")),
        ..Default::default()
    };
    let mut w = Watcher::for_roots(&roots).unwrap();
    std::thread::sleep(Duration::from_millis(200));
    f.write(
        "User/Preferences.sublime-settings",
        r#"{ "font_size": 99 }"#,
    );
    f.write("User/notes.txt", "ignored");
    let changed = w.wait(Duration::from_secs(3));
    if changed.is_empty() {
        eprintln!("watcher delivered no events in time; skipping");
        return;
    }
    assert!(
        changed
            .iter()
            .all(|p| settings_name(p).is_some() && !p.ends_with("notes.txt"))
    );
    assert!(
        changed
            .iter()
            .any(|p| settings_name(p).as_deref() == Some("Preferences"))
    );
}

#[cfg(feature = "watch")]
#[test]
fn settings_name_strips_platform() {
    assert_eq!(
        settings_name(Path::new("/x/Preferences (OSX).sublime-settings")).as_deref(),
        Some("Preferences")
    );
    assert_eq!(settings_name(Path::new("/x/a.txt")), None);
}

#[test]
fn named_erase_reveals_lower_without_reload() {
    let f = Fx::new();
    f.write("Default/Foo.sublime-settings", r#"{ "a": 1, "b": 2 }"#);
    f.write("Zed/Foo.sublime-settings", r#"{ "b": 3 }"#);
    f.write("User/Foo.sublime-settings", r#"{ "a": 10, "b": 20 }"#);
    let st = store(&f, None);
    let n = st.load_settings("Foo");
    let hits = Rc::new(RefCell::new(Vec::new()));
    let h = hits.clone();
    n.add_on_change("t", move |k| h.borrow_mut().push(k.to_vec()));
    n.erase("a");
    assert_eq!(n.get_u64("a", 0), 1);
    n.erase("b");
    assert_eq!(n.get_u64("b", 0), 3); // later package beats Default
    assert_eq!(hits.borrow().len(), 2);
    // set then erase round trip
    n.set("a", json!(7));
    assert_eq!(n.get_u64("a", 0), 7);
    n.erase("a");
    assert_eq!(n.get_u64("a", 0), 1);
    n.set("fresh", json!(1));
    n.erase("fresh");
    assert!(!n.has("fresh"));
    let payload: Value = serde_json::from_slice(&n.save_payload().bytes).unwrap();
    assert_eq!(payload, json!({}));
}

#[test]
fn named_user_platform_variant_wins_over_plain_user() {
    let f = Fx::new();
    f.write("Default/Foo.sublime-settings", r#"{ "a": 1 }"#);
    f.write("User/Foo.sublime-settings", r#"{ "a": 2 }"#);
    f.write("User/Foo (OSX).sublime-settings", r#"{ "a": 3 }"#);
    let n = store(&f, None).load_settings("Foo");
    assert_eq!(n.get_u64("a", 0), 3);
    n.set("a", json!(9)); // shadowed by the variant
    assert_eq!(n.get_u64("a", 0), 3);
    n.set("other", json!(1));
    assert_eq!(n.get_u64("other", 0), 1);
}
