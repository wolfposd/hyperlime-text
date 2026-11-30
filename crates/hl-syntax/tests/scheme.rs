use hl_style::{FontStyle, Rgba};
use hl_syntax::ColorScheme;

fn load(json: &str) -> ColorScheme {
    ColorScheme::from_sublime_color_scheme(json).expect("scheme loads")
}

#[test]
fn variables_globals_rules() {
    let s = load(
        r##"{
        // comment
        "name": "T",
        "variables": {
            "a": "#102030",
            "b": "var(a)",
            "c": "color(var(b) alpha(0.5))",
        },
        "globals": {
            "background": "var(a)",
            "foreground": "#eee",
            "caret": "var(b)",
            "selection": "var(c)",
            "selection_foreground": "white",
            "line_highlight": "#ffffff10",
            "gutter": "#000",
            "gutter_foreground": "#888",
            "guide": "rgba(255,255,255,0.1)",
        },
        "rules": [
            {"scope": "comment", "foreground": "var(b)", "font_style": "italic"},
            {"scope": "string", "foreground": "hsl(120, 100%, 25%)", "font_style": "bold underline wobble"},
            {"scope": "string.quoted", "background": "red"},
        ],
    }"##,
    );
    assert_eq!(s.name(), Some("T"));
    assert!(s.warnings().is_empty(), "{:?}", s.warnings());
    let v = s.view_colors();
    assert_eq!(v.background, Rgba::rgb(0x10, 0x20, 0x30));
    assert_eq!(v.foreground, Rgba::rgb(0xee, 0xee, 0xee));
    assert_eq!(v.caret, Some(Rgba::rgb(0x10, 0x20, 0x30)));
    assert_eq!(v.selection, Some(Rgba::new(0x10, 0x20, 0x30, 128)));
    assert_eq!(v.selection_foreground, Some(Rgba::WHITE));
    assert_eq!(v.line_highlight, Some(Rgba::new(255, 255, 255, 0x10)));
    assert_eq!(v.gutter, Some(Rgba::rgb(0, 0, 0)));
    assert_eq!(v.gutter_foreground, Some(Rgba::rgb(0x88, 0x88, 0x88)));
    assert_eq!(v.guide, Some(Rgba::new(255, 255, 255, 26)));

    let c = s.style_for_scope("source.x comment.line");
    assert_eq!(c.foreground, Rgba::rgb(0x10, 0x20, 0x30));
    assert_eq!(
        c.font_style,
        FontStyle {
            bold: false,
            italic: true,
            underline: false
        }
    );

    let st = s.style_for_scope("source.x string.quoted.double");
    assert_eq!(st.foreground, Rgba::rgb(0, 128, 0));
    assert_eq!(st.background, Some(Rgba::rgb(255, 0, 0)));
    assert_eq!(
        st.font_style,
        FontStyle {
            bold: true,
            italic: false,
            underline: true
        }
    );

    // Unmatched scope: view foreground, no background, plain font.
    let plain = s.style_for_scope("source.x");
    assert_eq!(plain.foreground, v.foreground);
    assert_eq!(plain.background, None);
    assert_eq!(plain.font_style, FontStyle::default());
}

#[test]
fn later_rule_wins_on_equal_specificity() {
    let s = load(
        r##"{"rules": [
            {"scope": "string", "foreground": "#111111"},
            {"scope": "string", "foreground": "#222222"},
        ]}"##,
    );
    assert_eq!(
        s.style_for_scope("string.quoted").foreground,
        Rgba::rgb(0x22, 0x22, 0x22)
    );
    // More specific beats later.
    let s = load(
        r##"{"rules": [
            {"scope": "string.quoted", "foreground": "#111111"},
            {"scope": "string", "foreground": "#222222"},
        ]}"##,
    );
    assert_eq!(
        s.style_for_scope("string.quoted").foreground,
        Rgba::rgb(0x11, 0x11, 0x11)
    );
}

#[test]
fn text_alpha_is_flattened_over_background() {
    let s = load(
        r##"{"globals": {"background": "#000000", "foreground": "#ffffff"},
             "rules": [{"scope": "comment", "foreground": "#ffffff80"}]}"##,
    );
    assert_eq!(
        s.style_for_scope("comment").foreground,
        Rgba::rgb(128, 128, 128)
    );
}

#[test]
fn bad_colours_warn_but_do_not_fail() {
    let s = load(
        r##"{
        "variables": {"loop1": "var(loop2)", "loop2": "var(loop1)", "num": 3},
        "globals": {"background": "#101010", "caret": "nonsense"},
        "rules": [
            {"scope": "comment", "foreground": "var(missing)", "background": "#222222", "font_style": "bold"},
            {"scope": "string", "foreground": "var(loop1)"},
            {"scope": "keyword", "foreground": 5},
            {"foreground": "#fff"},
            {"scope": "constant", "foreground": "#abc"},
        ],
    }"##,
    );
    assert!(s.warnings().len() >= 6, "{:?}", s.warnings());
    let text = s.warnings().join("\n");
    assert!(text.contains("missing"));
    assert!(text.contains("refers to itself"));
    assert!(text.contains("caret"));
    assert_eq!(s.view_colors().caret, None);
    assert_eq!(s.view_colors().background, Rgba::rgb(0x10, 0x10, 0x10));
    // The valid properties of a partly bad rule still apply.
    let c = s.style_for_scope("comment");
    assert_eq!(c.background, Some(Rgba::rgb(0x22, 0x22, 0x22)));
    assert!(c.font_style.bold);
    assert_eq!(c.foreground, s.view_colors().foreground);
    assert_eq!(
        s.style_for_scope("constant").foreground,
        Rgba::rgb(0xaa, 0xbb, 0xcc)
    );
}

#[test]
fn malformed_json_is_an_error() {
    assert!(ColorScheme::from_sublime_color_scheme("{ nope").is_err());
    assert!(ColorScheme::from_sublime_color_scheme("[1]").is_err());
}

const TMTHEME: &str = r##"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>name</key><string>Tiny</string>
  <key>settings</key>
  <array>
    <dict>
      <key>settings</key>
      <dict>
        <key>background</key><string>#112233</string>
        <key>foreground</key><string>#EEEEEE</string>
        <key>caret</key><string>#FF0000</string>
        <key>lineHighlight</key><string>#FFFFFF20</string>
        <key>selection</key><string>#334455</string>
        <key>gutter</key><string>#000000</string>
      </dict>
    </dict>
    <dict>
      <key>name</key><string>Comment</string>
      <key>scope</key><string>comment, punctuation.definition.comment</string>
      <key>settings</key>
      <dict>
        <key>foreground</key><string>#888888</string>
        <key>fontStyle</key><string>italic bold</string>
      </dict>
    </dict>
    <dict>
      <key>scope</key><string>string</string>
      <key>settings</key>
      <dict>
        <key>foreground</key><string>bogus</string>
        <key>background</key><string>#010203</string>
      </dict>
    </dict>
  </array>
</dict>
</plist>"##;

#[test]
fn tmtheme_loads() {
    let s = ColorScheme::from_tmtheme(TMTHEME).expect("tmTheme loads");
    assert_eq!(s.name(), Some("Tiny"));
    let v = s.view_colors();
    assert_eq!(v.background, Rgba::rgb(0x11, 0x22, 0x33));
    assert_eq!(v.foreground, Rgba::rgb(0xee, 0xee, 0xee));
    assert_eq!(v.caret, Some(Rgba::rgb(255, 0, 0)));
    assert_eq!(v.line_highlight, Some(Rgba::new(255, 255, 255, 0x20)));
    assert_eq!(v.selection, Some(Rgba::rgb(0x33, 0x44, 0x55)));
    assert_eq!(v.gutter, Some(Rgba::BLACK));
    let c = s.style_for_scope("source.x punctuation.definition.comment");
    assert_eq!(c.foreground, Rgba::rgb(0x88, 0x88, 0x88));
    assert!(c.font_style.bold && c.font_style.italic && !c.font_style.underline);
    let st = s.style_for_scope("string.quoted");
    assert_eq!(st.background, Some(Rgba::rgb(1, 2, 3)));
    assert_eq!(st.foreground, v.foreground);
    assert_eq!(s.warnings().len(), 1, "{:?}", s.warnings());
    assert!(ColorScheme::from_tmtheme("<plist>").is_err());
}

#[test]
fn default_dark_is_clean() {
    let s = ColorScheme::default_dark();
    assert_eq!(s.name(), Some("Hyperlime Dark"));
    assert!(s.warnings().is_empty(), "{:?}", s.warnings());
    let v = s.view_colors();
    assert!(v.caret.is_some() && v.selection.is_some() && v.gutter_foreground.is_some());
    let fg = v.foreground;
    for scope in [
        "comment.line",
        "string.quoted",
        "constant.numeric",
        "constant.language",
        "keyword.control",
        "storage.type",
        "entity.name.function",
        "entity.name.type",
        "variable.parameter",
        "support.function",
        "invalid.illegal",
        "markup.heading",
        "markup.bold",
    ] {
        assert_ne!(
            s.style_for_scope(scope).foreground,
            fg,
            "{scope} is unstyled"
        );
    }
    assert!(s.style_for_scope("comment.line").font_style.italic);
    assert!(s.style_for_scope("markup.heading").font_style.bold);
    assert!(s.style_for_scope("invalid.illegal").background.is_some());
}
