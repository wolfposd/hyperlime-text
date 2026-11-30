use hl_resources::{PackageRoots, PackageSet, Platform, merged_settings};
use std::fs;
use std::io::Write;
use std::path::Path;

fn make_zip(path: &Path, files: &[(&str, &str)]) {
    let f = fs::File::create(path).unwrap();
    let mut z = zip::ZipWriter::new(f);
    let opts = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    for (n, c) in files {
        z.start_file(*n, opts).unwrap();
        z.write_all(c.as_bytes()).unwrap();
    }
    z.finish().unwrap();
}

fn write(root: &Path, rel: &str, c: &str) {
    let p = root.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, c).unwrap();
}

struct Env {
    _t: tempfile::TempDir,
    roots: PackageRoots,
}

fn env() -> Env {
    let t = tempfile::tempdir().unwrap();
    let r = t.path();
    for d in ["builtin", "installed", "packages"] {
        fs::create_dir(r.join(d)).unwrap();
    }
    let roots = PackageRoots {
        builtin: Some(r.join("builtin")),
        installed: Some(r.join("installed")),
        packages: Some(r.join("packages")),
    };
    Env { _t: t, roots }
}

fn b(e: &Env) -> &Path {
    e.roots.builtin.as_deref().unwrap()
}
fn i(e: &Env) -> &Path {
    e.roots.installed.as_deref().unwrap()
}
fn p(e: &Env) -> &Path {
    e.roots.packages.as_deref().unwrap()
}

#[test]
fn ordering() {
    let e = env();
    make_zip(&b(&e).join("zeta.sublime-package"), &[("a.txt", "1")]);
    make_zip(&b(&e).join("Default.sublime-package"), &[("a.txt", "1")]);
    make_zip(&b(&e).join("Alpha.sublime-package"), &[("a.txt", "1")]);
    write(p(&e), "User/a.txt", "u");
    write(p(&e), "beta/b.txt", "1");
    write(p(&e), "beta/a/z.txt", "1");
    write(p(&e), "beta/a/b.txt", "1");
    let s = PackageSet::scan(&e.roots).unwrap();
    let names: Vec<_> = s.package_names().collect();
    assert_eq!(names, ["Default", "Alpha", "beta", "zeta", "User"]);
    let all = s.list_resources();
    assert_eq!(
        all,
        [
            "Packages/Default/a.txt",
            "Packages/Alpha/a.txt",
            "Packages/beta/a/b.txt",
            "Packages/beta/a/z.txt",
            "Packages/beta/b.txt",
            "Packages/zeta/a.txt",
            "Packages/User/a.txt",
        ]
    );
}

#[test]
fn installed_replaces_builtin_and_loose_overrides() {
    let e = env();
    make_zip(
        &b(&e).join("Foo.sublime-package"),
        &[("one.txt", "builtin1"), ("builtin_only.txt", "x")],
    );
    make_zip(
        &i(&e).join("Foo.sublime-package"),
        &[
            ("one.txt", "inst1"),
            ("two.txt", "inst2"),
            ("sub/three.txt", "inst3"),
        ],
    );
    write(p(&e), "Foo/two.txt", "loose2");
    write(p(&e), "Foo/sub/new.txt", "loose-new");
    write(p(&e), "Solo/x.txt", "solo");
    let s = PackageSet::scan(&e.roots).unwrap();
    assert!(s.load_resource("Packages/Foo/builtin_only.txt").is_err());
    assert_eq!(s.load_resource("Packages/Foo/one.txt").unwrap(), "inst1");
    assert_eq!(s.load_resource("Packages/Foo/two.txt").unwrap(), "loose2");
    assert_eq!(
        s.load_resource("Packages/Foo/sub/three.txt").unwrap(),
        "inst3"
    );
    assert_eq!(
        s.load_resource("Packages/Foo/sub/new.txt").unwrap(),
        "loose-new"
    );
    assert_eq!(s.load_resource("Packages/Solo/x.txt").unwrap(), "solo");
    assert_eq!(s.list_resources().len(), 5);
}

#[test]
fn loose_overrides_builtin_zip() {
    let e = env();
    make_zip(
        &b(&e).join("Foo.sublime-package"),
        &[("one.txt", "z"), ("two.txt", "z2")],
    );
    write(p(&e), "Foo/one.txt", "\u{feff}loose");
    let s = PackageSet::scan(&e.roots).unwrap();
    assert_eq!(s.load_resource("Packages/Foo/one.txt").unwrap(), "loose");
    assert_eq!(
        s.load_binary_resource("Packages/Foo/one.txt").unwrap(),
        "\u{feff}loose".as_bytes()
    );
    assert_eq!(s.load_resource("Packages/Foo/two.txt").unwrap(), "z2");
}

#[test]
fn find_resources_by_filename_glob() {
    let e = env();
    make_zip(
        &b(&e).join("Default.sublime-package"),
        &[
            ("Preferences.sublime-settings", "{}"),
            ("Default (OSX).sublime-keymap", "[]"),
            ("deep/dir/Other.sublime-settings", "{}"),
            ("dir/", ""),
        ],
    );
    write(p(&e), "User/Preferences.sublime-settings", "{}");
    let s = PackageSet::scan(&e.roots).unwrap();
    assert_eq!(
        s.find_resources("*.sublime-settings"),
        [
            "Packages/Default/Preferences.sublime-settings",
            "Packages/Default/deep/dir/Other.sublime-settings",
            "Packages/User/Preferences.sublime-settings",
        ]
    );
    assert_eq!(s.find_resources("Preferences.sublime-settings").len(), 2);
    assert_eq!(s.find_resources("Default (?SX).sublime-keymap").len(), 1);
    assert_eq!(s.find_resources("[a-z]*.sublime-settings").len(), 0);
    assert_eq!(s.find_resources("[A-Z]*.sublime-settings").len(), 3);
    assert!(s.find_resources("nothing*").is_empty());
}

#[test]
fn missing_resource_and_roots() {
    let s = PackageSet::scan(&PackageRoots::default()).unwrap();
    assert!(s.list_resources().is_empty());
    let e = env();
    let s = PackageSet::scan(&PackageRoots {
        builtin: Some(e.roots.builtin.clone().unwrap().join("nope")),
        ..Default::default()
    })
    .unwrap();
    assert!(matches!(
        s.load_resource("Packages/X/y"),
        Err(hl_resources::Error::NotFound(_))
    ));
}

#[test]
fn corrupt_zip_is_reported_not_fatal() {
    let e = env();
    fs::write(b(&e).join("Bad.sublime-package"), b"not a zip").unwrap();
    make_zip(&b(&e).join("Good.sublime-package"), &[("a", "1")]);
    let s = PackageSet::scan(&e.roots).unwrap();
    assert_eq!(s.package_names().collect::<Vec<_>>(), ["Good"]);
    assert_eq!(s.scan_errors().len(), 1);
}

#[test]
fn rescan_sees_changes() {
    let e = env();
    write(p(&e), "A/x.txt", "1");
    let mut s = PackageSet::scan(&e.roots).unwrap();
    assert_eq!(s.list_resources().len(), 1);
    write(p(&e), "A/y.txt", "2");
    make_zip(&i(&e).join("B.sublime-package"), &[("z.txt", "3")]);
    s.rescan().unwrap();
    assert_eq!(s.list_resources().len(), 3);
    assert_eq!(s.load_resource("Packages/B/z.txt").unwrap(), "3");
}

#[test]
fn settings_merge_with_platform_variants() {
    let e = env();
    make_zip(
        &b(&e).join("Default.sublime-package"),
        &[
            (
                "Preferences.sublime-settings",
                "{ // c\n \"font_size\": 10, \"tab_size\": 4, \"obj\": {\"a\": 1}, }",
            ),
            ("Preferences (OSX).sublime-settings", "{\"font_size\": 12}"),
            (
                "Preferences (Linux).sublime-settings",
                "{\"font_size\": 11, \"linux\": true}",
            ),
        ],
    );
    write(
        p(&e),
        "Alpha/Preferences.sublime-settings",
        "{\"alpha\": 1, \"tab_size\": 2}",
    );
    write(
        p(&e),
        "Alpha/Preferences (Windows).sublime-settings",
        "{\"win\": 1}",
    );
    write(p(&e), "Broken/Preferences.sublime-settings", "{\"x\": ");
    write(p(&e), "ListPkg/Preferences.sublime-settings", "[1]");
    write(
        p(&e),
        "User/Preferences.sublime-settings",
        "{\"tab_size\": 8, \"obj\": {\"b\": 2}}",
    );
    let s = PackageSet::scan(&e.roots).unwrap();

    let m = merged_settings(&s, "Preferences", Platform::Osx);
    assert_eq!(m.settings["font_size"], 12);
    assert_eq!(m.settings["tab_size"], 8);
    assert_eq!(m.settings["alpha"], 1);
    assert_eq!(m.settings["obj"], serde_json::json!({"b": 2})); // shallow
    assert!(!m.settings.contains_key("linux"));
    assert!(!m.settings.contains_key("win"));
    assert_eq!(m.errors.len(), 2);
    assert_eq!(
        m.errors[0].resource,
        "Packages/Broken/Preferences.sublime-settings"
    );

    let m = merged_settings(&s, "Preferences", Platform::Linux);
    assert_eq!(m.settings["font_size"], 11);
    assert_eq!(m.settings["linux"], true);
    let m = merged_settings(&s, "Preferences", Platform::Windows);
    assert_eq!(m.settings["font_size"], 10);
    assert_eq!(m.settings["win"], 1);
    let m = merged_settings(&s, "Nothing", Platform::Osx);
    assert!(m.settings.is_empty() && m.errors.is_empty());
}

#[test]
fn embedded_package_has_lowest_precedence_and_survives_rescan() {
    let e = env();
    let mut set = PackageSet::scan(&e.roots).unwrap();
    set.add_embedded(
        "Default",
        &[
            ("Preferences.sublime-settings", br#"{"a": 1}"#),
            ("Sub/dir.txt", b"embedded"),
        ],
    );
    assert_eq!(set.package_names().collect::<Vec<_>>(), ["Default"]);
    assert_eq!(
        set.load_resource("Packages/Default/Preferences.sublime-settings")
            .unwrap(),
        r#"{"a": 1}"#
    );
    assert_eq!(
        set.load_binary_resource("Packages/Default/Sub/dir.txt")
            .unwrap(),
        b"embedded"
    );
    assert_eq!(
        set.find_resources("*.sublime-settings"),
        ["Packages/Default/Preferences.sublime-settings"]
    );

    // A loose file with the same path overrides the embedded one; the other
    // embedded file stays visible. User sorts after Default.
    write(p(&e), "Default/Preferences.sublime-settings", r#"{"a": 2}"#);
    write(p(&e), "User/u.txt", "u");
    set.rescan().unwrap();
    assert_eq!(set.package_names().collect::<Vec<_>>(), ["Default", "User"]);
    assert_eq!(
        set.load_resource("Packages/Default/Preferences.sublime-settings")
            .unwrap(),
        r#"{"a": 2}"#
    );
    assert_eq!(
        set.load_resource("Packages/Default/Sub/dir.txt").unwrap(),
        "embedded"
    );

    // Merged settings see the overlay too.
    let m = merged_settings(&set, "Preferences", Platform::Osx);
    assert_eq!(m.settings["a"], 2);
}

#[test]
fn embedded_package_added_after_disk_package_of_same_name() {
    let e = env();
    write(p(&e), "Default/only_disk.txt", "d");
    let mut set = PackageSet::scan(&e.roots).unwrap();
    set.add_embedded(
        "Default",
        &[("only_disk.txt", b"e"), ("only_mem.txt", b"m")],
    );
    assert_eq!(
        set.load_resource("Packages/Default/only_disk.txt").unwrap(),
        "d"
    );
    assert_eq!(
        set.load_resource("Packages/Default/only_mem.txt").unwrap(),
        "m"
    );
}
