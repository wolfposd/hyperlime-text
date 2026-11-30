use std::collections::HashMap;

use hl_resources::Platform;
use hl_style::Rgba;
use hl_theme::{Theme, ThemeError, ThemeStyle, bundled};
use hl_ui::geom::{Insets, Size};
use hl_ui::{Attrs, ElementRef, ElementStyle, StyleResolver};
use serde_json::{Map, Value, json};

fn attrs(names: &[&str]) -> Attrs {
    let mut a = Attrs::new();
    for n in names {
        a.set(n, true);
    }
    a
}

/// Resolve a path of `(class, attrs)`.
fn resolve(s: &ThemeStyle, path: &[(&str, &[&str])]) -> ElementStyle {
    let owned: Vec<(String, Attrs)> = path
        .iter()
        .map(|(c, a)| (c.to_string(), attrs(a)))
        .collect();
    let refs: Vec<ElementRef<'_>> = owned
        .iter()
        .map(|(c, a)| ElementRef { class: c, attrs: a })
        .collect();
    s.resolve(&refs)
}

fn style(text: &str) -> ThemeStyle {
    ThemeStyle::new(Theme::parse(text).expect("theme"))
}

// --- parsing ---------------------------------------------------------------

#[test]
fn parses_object_with_comments_and_variables() {
    let s = style(
        r##"{
        // comment
        "variables": { "bg": "#102030", "pad": 7, "dim": "color(var(bg) a(0.5))" },
        "rules": [
            { "class": "a", "layer0.tint": "var(bg)", "content_margin": "var(pad)", "fg": "var(dim)", },
        ],
    }"##,
    );
    let r = resolve(&s, &[("a", &[])]);
    assert_eq!(r.layers[0].tint, Some(Rgba::rgb(0x10, 0x20, 0x30)));
    assert_eq!(r.content_margin, Insets::all(7.0));
    assert_eq!(r.fg, Some(Rgba::new(0x10, 0x20, 0x30, 128)));
}

#[test]
fn colour_functions() {
    let s = style(
        r##"{ "variables": { "c": "#808080" },
        "rules": [{ "class": "a",
            "layer0.tint": "color(var(c) l(+ 10%))",
            "layer1.tint": "hsl(0, 100%, 50%)",
            "layer2.tint": "rgb(0, 128, 255)",
            "fg": "color(#ffffff blend(#000000 50%))",
            "extra_c": "color(var(c) a(0.25))" }] }"##,
    );
    let r = resolve(&s, &[("a", &[])]);
    let lighter = r.layers[0].tint.expect("tint");
    assert!(lighter.r > 0x80);
    assert_eq!(r.layers[1].tint, Some(Rgba::rgb(255, 0, 0)));
    assert_eq!(r.layers[2].tint, Some(Rgba::rgb(0, 128, 255)));
    let fg = r.fg.expect("fg");
    assert!((fg.r as i32 - 128).abs() <= 1);
    assert_eq!(r.extra["extra_c"], json!("#80808040"));
}

#[test]
fn var_fallback_and_nested_variables() {
    let s = style(
        r##"{ "variables": { "a": "var(b)", "b": "#010203" },
        "rules": [{ "class": "x", "fg": "var(a)", "layer0.tint": "var(--missing, #aabbcc)" }] }"##,
    );
    let r = resolve(&s, &[("x", &[])]);
    assert_eq!(r.fg, Some(Rgba::rgb(1, 2, 3)));
    assert_eq!(r.layers[0].tint, Some(Rgba::rgb(0xaa, 0xbb, 0xcc)));
}

#[test]
fn legacy_array_theme() {
    let s = style(
        r##"[ { "class": "a", "fg": "#fff" }, { "class": "a", "attributes": ["hover"], "fg": "#000" } ]"##,
    );
    assert_eq!(resolve(&s, &[("a", &[])]).fg, Some(Rgba::WHITE));
    assert_eq!(resolve(&s, &[("a", &["hover"])]).fg, Some(Rgba::BLACK));
}

#[test]
fn extends_merges_rules_and_variables() {
    let parent = r##"{ "variables": { "c": "#111111", "d": "#222222" },
        "rules": [{ "class": "a", "fg": "var(c)", "layer0.tint": "var(d)" }] }"##;
    let child = r##"{ "extends": "Parent.sublime-theme",
        "variables": { "c": "#333333" },
        "rules": [{ "class": "a", "layer0.tint": "#444444" }] }"##;
    let mut asked = Vec::new();
    let theme = Theme::parse_with(child, &mut |n| {
        asked.push(n.to_string());
        (n == "Parent.sublime-theme").then(|| parent.to_string())
    })
    .expect("theme");
    assert_eq!(asked, ["Parent.sublime-theme"]);
    let s = ThemeStyle::new(theme);
    let r = resolve(&s, &[("a", &[])]);
    assert_eq!(r.fg, Some(Rgba::rgb(0x33, 0x33, 0x33))); // child variable wins
    assert_eq!(r.layers[0].tint, Some(Rgba::rgb(0x44, 0x44, 0x44))); // child rule later
}

#[test]
fn extends_errors() {
    let child = r#"{ "extends": "Nope.sublime-theme", "rules": [] }"#;
    assert!(matches!(
        Theme::parse(child),
        Err(ThemeError::MissingParent(_))
    ));
    let cyc = r#"{ "extends": "Me", "rules": [] }"#;
    let err = Theme::parse_with(cyc, &mut |_| Some(cyc.to_string()));
    assert!(matches!(err, Err(ThemeError::TooDeep(_))));
    assert!(Theme::parse("42").is_err());
    assert!(Theme::parse("{ not json").is_err());
}

// --- matching --------------------------------------------------------------

#[test]
fn attributes_all_must_be_set_and_negation() {
    let s = style(
        r##"[
        { "class": "a", "fg": "#010101" },
        { "class": "a", "attributes": ["hover", "selected"], "fg": "#020202" },
        { "class": "a", "attributes": ["!selected"], "layer0.tint": "#030303" },
    ]"##,
    );
    assert_eq!(resolve(&s, &[("a", &[])]).fg, Some(Rgba::rgb(1, 1, 1)));
    assert_eq!(
        resolve(&s, &[("a", &["hover"])]).fg,
        Some(Rgba::rgb(1, 1, 1))
    );
    assert_eq!(
        resolve(&s, &[("a", &["hover", "selected"])]).fg,
        Some(Rgba::rgb(2, 2, 2))
    );
    assert!(!resolve(&s, &[("a", &["hover"])]).layers.is_empty());
    assert!(resolve(&s, &[("a", &["selected"])]).layers.is_empty());
    assert!(resolve(&s, &[("b", &[])]).fg.is_none());
}

#[test]
fn parents_match_ancestors_in_order() {
    let s = style(
        r##"[
        { "class": "c", "parents": [{ "class": "b" }, { "class": "a" }], "fg": "#010101" },
        { "class": "c", "parents": [{ "class": "a", "attributes": ["hover"] }], "layer0.tint": "#020202" },
    ]"##,
    );
    // Direct and indirect ancestors both count; nearest first.
    assert!(
        resolve(&s, &[("a", &[]), ("b", &[]), ("c", &[])])
            .fg
            .is_some()
    );
    assert!(
        resolve(
            &s,
            &[("a", &[]), ("x", &[]), ("b", &[]), ("y", &[]), ("c", &[])]
        )
        .fg
        .is_some()
    );
    // Wrong order, or one missing: no match.
    assert!(
        resolve(&s, &[("b", &[]), ("a", &[]), ("c", &[])])
            .fg
            .is_none()
    );
    assert!(resolve(&s, &[("b", &[]), ("c", &[])]).fg.is_none());
    // Ancestor attributes.
    assert!(resolve(&s, &[("a", &[]), ("c", &[])]).layers.is_empty());
    assert!(
        !resolve(&s, &[("a", &["hover"]), ("c", &[])])
            .layers
            .is_empty()
    );
    // The element itself is not its own ancestor.
    assert!(resolve(&s, &[("b", &[]), ("c", &[])]).fg.is_none());
}

#[test]
fn settings_conditions() {
    let mut s = style(
        r##"[
        { "class": "a", "settings": ["!overlay_scroll_bars"], "fg": "#010101" },
        { "class": "a", "settings": ["overlay_scroll_bars"], "fg": "#020202" },
    ]"##,
    );
    assert_eq!(resolve(&s, &[("a", &[])]).fg, Some(Rgba::rgb(1, 1, 1)));
    s.set_setting("overlay_scroll_bars", true);
    assert_eq!(resolve(&s, &[("a", &[])]).fg, Some(Rgba::rgb(2, 2, 2)));
    let mut m = HashMap::new();
    m.insert("overlay_scroll_bars".to_string(), json!(false));
    s.set_settings(m);
    assert_eq!(resolve(&s, &[("a", &[])]).fg, Some(Rgba::rgb(1, 1, 1)));
}

#[test]
fn platforms() {
    let mut s = style(
        r##"[
        { "class": "a", "platforms": ["osx"], "fg": "#010101" },
        { "class": "a", "platforms": ["windows", "linux"], "fg": "#020202" },
    ]"##,
    );
    s.set_platform(Platform::Osx);
    assert_eq!(resolve(&s, &[("a", &[])]).fg, Some(Rgba::rgb(1, 1, 1)));
    s.set_platform(Platform::Linux);
    assert_eq!(resolve(&s, &[("a", &[])]).fg, Some(Rgba::rgb(2, 2, 2)));
}

#[test]
fn later_rules_override_per_property() {
    let s = style(
        r##"[
        { "class": "a", "fg": "#010101", "layer0.tint": "#0a0a0a", "layer0.opacity": 0.5 },
        { "class": "a", "attributes": ["hover"], "layer0.tint": "#0b0b0b" },
        { "fg": "#050505" },
    ]"##,
    );
    let r = resolve(&s, &[("a", &["hover"])]);
    // Class-less rule is later, so it wins for fg; opacity from rule 1 survives.
    assert_eq!(r.fg, Some(Rgba::rgb(5, 5, 5)));
    assert_eq!(r.layers[0].tint, Some(Rgba::rgb(0xb, 0xb, 0xb)));
    assert_eq!(r.layers[0].opacity, 0.5);
}

// --- property mapping -----------------------------------------------------

#[test]
fn property_mapping() {
    let s = style(
        r##"[{ "class": "a",
        "layer0.tint": [10, 20, 30, 0.5],
        "layer0.opacity": { "target": 0.8, "speed": 2.0, "interpolation": "smoothstep" },
        "layer0.texture": "Theme/tab.png",
        "layer0.inner_margin": [4, 5, 6, 7],
        "layer0.draw_center": false,
        "layer0.radius": 3,
        "layer2.tint": "#ff0000",
        "content_margin": [8, 2],
        "color": "#123456",
        "font.face": "Inter", "font.size": 14, "font.bold": true, "font.italic": true,
        "min_size": [30, 20],
        "row_padding": [8, 4], "indent": 12, "tab_width": 90,
        "hover_bg": "color(#ffffff a(0.1))",
        "tab_min_width": { "target": 70 } }]"##,
    );
    let r = resolve(&s, &[("a", &[])]);
    assert_eq!(r.layers.len(), 3);
    let l0 = &r.layers[0];
    assert_eq!(l0.tint, Some(Rgba::new(10, 20, 30, 128)));
    assert_eq!(l0.opacity, 0.8);
    assert_eq!(l0.texture.as_deref(), Some("Theme/tab.png"));
    assert_eq!(
        l0.inner_margin,
        Insets {
            left: 4.0,
            top: 5.0,
            right: 6.0,
            bottom: 7.0
        }
    );
    assert_eq!(l0.radius, 3.0);
    assert_eq!(r.layers[1].tint, None);
    assert_eq!(r.layers[2].tint, Some(Rgba::rgb(255, 0, 0)));
    assert_eq!(r.content_margin, Insets::hv(8.0, 2.0));
    assert_eq!(r.fg, Some(Rgba::rgb(0x12, 0x34, 0x56)));
    assert_eq!(r.font_face.as_deref(), Some("Inter"));
    assert_eq!(r.font_size, Some(14.0));
    assert!(r.font_bold && r.font_italic);
    assert_eq!(r.min_size, Some(Size::new(30.0, 20.0)));
    assert_eq!(r.extra["layer0.draw_center"], json!(false));
    assert_eq!(r.extra["row_padding"], json!([8, 4]));
    assert_eq!(r.extra_f32("indent"), Some(12.0));
    assert_eq!(r.extra_f32("tab_width"), Some(90.0));
    assert_eq!(r.extra_f32("tab_min_width"), Some(70.0));
    assert_eq!(
        r.extra_color("hover_bg"),
        Some(Rgba::new(255, 255, 255, 26))
    );
}

#[test]
fn content_margin_forms() {
    let s = style(
        r##"[{ "class": "a", "content_margin": 4 }, { "class": "b", "content_margin": [1, 2, 3, 4] }]"##,
    );
    assert_eq!(resolve(&s, &[("a", &[])]).content_margin, Insets::all(4.0));
    assert_eq!(
        resolve(&s, &[("b", &[])]).content_margin,
        Insets {
            left: 1.0,
            top: 2.0,
            right: 3.0,
            bottom: 4.0
        }
    );
}

// --- caching ---------------------------------------------------------------

#[test]
fn cache_is_keyed_by_path_and_invalidated_on_change() {
    let mut s = style(
        r##"{ "variables": {}, "rules": [
        { "class": "a", "fg": "var(--foreground, #010101)" },
        { "class": "a", "settings": ["dark"], "layer0.tint": "#020202" } ] }"##,
    );
    assert_eq!(s.cache_len(), 0);
    let a = resolve(&s, &[("a", &[])]);
    resolve(&s, &[("a", &[])]);
    resolve(&s, &[("a", &["hover"])]);
    resolve(&s, &[("x", &[]), ("a", &[])]);
    assert_eq!(s.cache_len(), 3);
    assert_eq!(a.fg, Some(Rgba::rgb(1, 1, 1)));

    // Variables change -> recomputed.
    let mut vars = Map::new();
    vars.insert("--foreground".into(), json!("#0a0b0c"));
    s.set_variables(vars.clone());
    assert_eq!(s.cache_len(), 0);
    assert_eq!(resolve(&s, &[("a", &[])]).fg, Some(Rgba::rgb(10, 11, 12)));
    // Setting the same variables again keeps the cache.
    s.set_variables(vars);
    assert_eq!(s.cache_len(), 1);

    // Settings change -> recomputed.
    assert!(resolve(&s, &[("a", &[])]).layers.is_empty());
    s.set_setting("dark", true);
    assert_eq!(s.cache_len(), 0);
    assert!(!resolve(&s, &[("a", &[])]).layers.is_empty());
}

// --- bundled themes -------------------------------------------------------

#[test]
fn bundled_themes_load_and_style_every_widget_class() {
    for name in bundled::NAMES {
        let s = bundled::style(name).expect(name);
        for class in [
            "window",
            "sidebar_container",
            "sidebar_tree",
            "tabset_control",
            "status_bar",
            "quick_panel",
            "text_line_control",
            "button_control",
            "icon_button_control",
            "find_panel",
            "label_control",
            "overlay_control",
            "panel_control",
        ] {
            let r = resolve(&s, &[("window", &[]), (class, &[])]);
            assert!(r.fg.is_some(), "{name}: {class} has no fg");
        }
        let tabs = resolve(&s, &[("tabset_control", &[])]);
        assert!(tabs.extra_color("selected_bg").is_some(), "{name}");
        assert!(tabs.extra_color("dirty_color").is_some(), "{name}");
        let hover = resolve(&s, &[("button_control", &["hover"])]);
        let plain = resolve(&s, &[("button_control", &[])]);
        assert_ne!(
            hover.layers, plain.layers,
            "{name}: hover changes the button"
        );
    }
}

#[test]
fn adaptive_follows_provided_colours() {
    let mut s = bundled::style("Hyperlime Adaptive").expect("adaptive");
    let default_bg = resolve(&s, &[("window", &[])]).layers[0].tint;
    let mut vars = Map::new();
    vars.insert("--background".into(), json!("#fdf6e3"));
    vars.insert("--foreground".into(), json!("#586e75"));
    s.set_variables(vars);
    let w = resolve(&s, &[("window", &[])]);
    assert_ne!(w.layers[0].tint, default_bg);
    assert_eq!(w.layers[0].tint, Some(Rgba::rgb(0xfd, 0xf6, 0xe3)));
    assert_eq!(w.fg, Some(Rgba::rgb(0x58, 0x6e, 0x75)));
}

#[test]
fn light_differs_from_dark() {
    let d = bundled::style("Hyperlime Dark").expect("dark");
    let l = bundled::style("Hyperlime Light").expect("light");
    let dw = resolve(&d, &[("window", &[])]).layers[0]
        .tint
        .expect("dark");
    let lw = resolve(&l, &[("window", &[])]).layers[0]
        .tint
        .expect("light");
    assert!(dw.r < 0x60 && lw.r > 0xc0);
}

#[test]
fn value_type_sanity() {
    // Strings that are not colour functions are left alone.
    let s = style(r##"[{ "class": "a", "font.face": "Fira Code", "label": "color picker" }]"##);
    let r = resolve(&s, &[("a", &[])]);
    assert_eq!(r.font_face.as_deref(), Some("Fira Code"));
    assert_eq!(r.extra["label"], Value::String("color picker".into()));
}
