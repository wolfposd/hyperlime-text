//! The window chrome's look: a [`StyleResolver`] for the element classes of
//! the shell (Sublime's theme vocabulary), derived from the editor's colour
//! scheme so the chrome and the text view belong together. Until the
//! `.sublime-theme` engine exists this is the only theme.

use hl_style::{Rgba, ViewColors};
use hl_ui::{ElementRef, ElementStyle, Insets, Layer, PlainStyle, StyleResolver};
use serde_json::{Value, json};

/// Colours of the chrome.
#[derive(Clone, Debug)]
pub struct AppStyle {
    editor_bg: Rgba,
    chrome: Rgba,
    fg: Rgba,
    accent: Rgba,
}

impl Default for AppStyle {
    fn default() -> Self {
        Self::from_colors(&ViewColors::default())
    }
}

fn hex(c: Rgba) -> Value {
    json!(format!("#{:02x}{:02x}{:02x}{:02x}", c.r, c.g, c.b, c.a))
}

impl AppStyle {
    /// A style matching an editor with these colours.
    pub fn from_colors(c: &ViewColors) -> Self {
        let chrome = Rgba::BLACK.with_alpha(46).over(c.background);
        Self {
            editor_bg: c.background,
            chrome: Rgba::rgb(chrome.r, chrome.g, chrome.b),
            fg: Rgba::WHITE.with_alpha(205).over(c.background),
            accent: Rgba::rgb(0x3d, 0x74, 0xb5),
        }
    }

    /// Background of the window chrome (sidebar, panels).
    pub fn chrome(&self) -> Rgba {
        self.chrome
    }

    fn dim(&self) -> Rgba {
        self.fg.with_alpha(150)
    }
}

fn tint(c: Rgba) -> Layer {
    Layer {
        tint: Some(c),
        ..Layer::default()
    }
}

impl StyleResolver for AppStyle {
    fn resolve(&self, path: &[ElementRef<'_>]) -> ElementStyle {
        let plain = PlainStyle {
            bg: self.chrome,
            fg: self.fg,
            accent: self.accent,
        };
        let mut s = plain.resolve(path);
        let Some(el) = path.last() else { return s };
        let mut extra = |k: &str, v: Value| {
            s.extra.insert(k.to_string(), v);
        };
        match el.class {
            "sidebar_container" => {}
            "sidebar_tree" => {
                s.content_margin = Insets::hv(2.0, 6.0);
                extra("selected_bg", hex(self.accent.with_alpha(130)));
                extra("hover_bg", hex(Rgba::WHITE.with_alpha(14)));
                extra("row_padding", json!([8, 3]));
                extra("indent", json!(14));
            }
            "tabset_control" => {
                s.layers = vec![tint(Rgba::BLACK.with_alpha(40).over(self.chrome))];
                s.content_margin = Insets {
                    left: 0.0,
                    top: 4.0,
                    right: 0.0,
                    bottom: 0.0,
                };
                extra("selected_bg", hex(self.editor_bg));
                extra("hover_bg", hex(Rgba::WHITE.with_alpha(12)));
                extra("dirty_color", hex(Rgba::rgb(0xe5, 0xc0, 0x7b)));
                extra("tab_min_width", json!(90));
                extra("tab_padding_v", json!(5));
            }
            "status_bar" => {
                s.fg = Some(self.dim());
                s.content_margin = Insets::hv(10.0, 4.0);
                extra("hover_bg", hex(Rgba::WHITE.with_alpha(20)));
            }
            "find_panel" => {
                s.layers = vec![tint(self.chrome)];
            }
            "label_control" => {
                s.fg = Some(self.dim());
                s.content_margin = Insets::hv(2.0, 4.0);
            }
            "icon_button_control" => {
                s.content_margin = Insets::hv(4.0, 3.0);
                let mut l = tint(if el.attrs.has("selected") {
                    self.accent
                } else if el.attrs.has("hover") {
                    Rgba::WHITE.with_alpha(26).over(self.chrome)
                } else {
                    Rgba::WHITE.with_alpha(10).over(self.chrome)
                });
                l.radius = 4.0;
                s.layers = vec![l];
            }
            "quick_panel" => {
                let mut l = tint(Rgba::WHITE.with_alpha(14).over(self.chrome));
                l.radius = 6.0;
                s.layers = vec![l];
                s.content_margin = Insets::all(6.0);
                extra("selected_bg", hex(self.accent.with_alpha(170)));
                extra("hover_bg", hex(Rgba::WHITE.with_alpha(14)));
                extra("match_fg", hex(Rgba::rgb(0x8e, 0xc8, 0xff)));
                extra("detail_fg", hex(self.dim()));
                extra("annotation_fg", hex(self.dim()));
            }
            _ => {}
        }
        s
    }
}
