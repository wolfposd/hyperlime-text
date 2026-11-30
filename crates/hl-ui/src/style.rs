//! Element classes, attributes and the style hook used by themes.
//!
//! Every node has a **class** (Sublime's theme element name, e.g.
//! `tab_control`, `sidebar_tree`, `quick_panel_row`) and a set of
//! **attributes** (`hover`, `pressed`, `selected`, `dirty`, `expanded`, …).
//! A [`StyleResolver`] maps the path from the root to a node onto an
//! [`ElementStyle`]. The `.sublime-theme` engine (Wave E) is one resolver;
//! [`PlainStyle`] is a small built-in fallback so widgets work before it exists.

use hl_style::Rgba;
use serde_json::{Map, Value};

use crate::geom::{Insets, Size};

/// Attributes set on a node, e.g. `hover` or `selected`. Small and sorted.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Attrs(Vec<String>);

impl Attrs {
    /// No attributes.
    pub fn new() -> Self {
        Self::default()
    }

    /// True if `name` is set.
    pub fn has(&self, name: &str) -> bool {
        self.0.binary_search_by(|a| a.as_str().cmp(name)).is_ok()
    }

    /// Set or clear `name`; returns true if anything changed.
    pub fn set(&mut self, name: &str, on: bool) -> bool {
        match (self.0.binary_search_by(|a| a.as_str().cmp(name)), on) {
            (Ok(_), true) | (Err(_), false) => false,
            (Err(i), true) => {
                self.0.insert(i, name.to_string());
                true
            }
            (Ok(i), false) => {
                self.0.remove(i);
                true
            }
        }
    }

    /// Iterate the set attributes in sorted order.
    pub fn iter(&self) -> impl Iterator<Item = &str> {
        self.0.iter().map(String::as_str)
    }
}

/// One step of the path from the root to a node, as seen by a resolver.
#[derive(Clone, Copy, Debug)]
pub struct ElementRef<'a> {
    /// The element class.
    pub class: &'a str,
    /// Its attributes.
    pub attrs: &'a Attrs,
}

/// One drawing layer of an element (Sublime's `layer0` … `layer3`).
#[derive(Clone, Debug, PartialEq)]
pub struct Layer {
    /// Fill colour; `None` draws nothing unless there is a texture.
    pub tint: Option<Rgba>,
    /// Opacity multiplier in `[0, 1]`.
    pub opacity: f32,
    /// Texture resource path (drawn by renderers that support images).
    pub texture: Option<String>,
    /// Nine-patch margins of the texture.
    pub inner_margin: Insets,
    /// Corner radius in logical pixels (rounded rectangles without textures).
    pub radius: f32,
}

impl Default for Layer {
    fn default() -> Self {
        Self {
            tint: None,
            opacity: 1.0,
            texture: None,
            inner_margin: Insets::default(),
            radius: 0.0,
        }
    }
}

/// The resolved style of one element.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ElementStyle {
    /// Background layers, painted in order.
    pub layers: Vec<Layer>,
    /// Space between the element's edge and its content (logical px).
    pub content_margin: Insets,
    /// Text / icon colour.
    pub fg: Option<Rgba>,
    /// Font family; `None` = UI default.
    pub font_face: Option<String>,
    /// Font size in logical points; `None` = UI default.
    pub font_size: Option<f32>,
    /// Bold text.
    pub font_bold: bool,
    /// Italic text.
    pub font_italic: bool,
    /// Minimum size (logical px).
    pub min_size: Option<Size>,
    /// Any further theme properties, for widgets that understand them
    /// (e.g. `tab_width`, `row_padding`, `indent`).
    pub extra: Map<String, Value>,
}

impl ElementStyle {
    /// A numeric property from `extra`.
    pub fn extra_f32(&self, key: &str) -> Option<f32> {
        self.extra
            .get(key)
            .and_then(Value::as_f64)
            .map(|v| v as f32)
    }

    /// A colour property from `extra`: a `"#rgb[a]"` / `"#rrggbb[aa]"`
    /// string, or an `[r, g, b]` / `[r, g, b, a]` array where `a` may be
    /// `0..=1` (float, Sublime themes) or `0..=255` (integer).
    pub fn extra_color(&self, key: &str) -> Option<Rgba> {
        parse_color_value(self.extra.get(key)?)
    }
}

/// Parse a theme colour value; see [`ElementStyle::extra_color`].
pub fn parse_color_value(v: &Value) -> Option<Rgba> {
    match v {
        Value::String(s) => Rgba::from_hex(s),
        Value::Array(a) if a.len() == 3 || a.len() == 4 => {
            let ch = |i: usize| -> Option<u8> {
                let n = a.get(i)?.as_f64()?;
                (0.0..=255.0).contains(&n).then_some(n.round() as u8)
            };
            let alpha = match a.get(3) {
                None => 255,
                Some(x) if x.is_f64() => {
                    let f = x.as_f64()?;
                    if (0.0..=1.0).contains(&f) {
                        (f * 255.0).round() as u8
                    } else {
                        ch(3)?
                    }
                }
                Some(_) => ch(3)?,
            };
            Some(Rgba::new(ch(0)?, ch(1)?, ch(2)?, alpha))
        }
        _ => None,
    }
}

/// Resolves the style of the last element in `path` (root first).
pub trait StyleResolver {
    /// The style for `path.last()`, given its ancestors.
    fn resolve(&self, path: &[ElementRef<'_>]) -> ElementStyle;
}

/// A small built-in dark style keyed on class and a few attributes, used
/// until the `.sublime-theme` engine exists and in tests.
#[derive(Clone, Debug)]
pub struct PlainStyle {
    /// Base background.
    pub bg: Rgba,
    /// Base text colour.
    pub fg: Rgba,
    /// Accent for selected / focused items.
    pub accent: Rgba,
}

impl Default for PlainStyle {
    fn default() -> Self {
        Self {
            bg: Rgba::rgb(0x21, 0x25, 0x2b),
            fg: Rgba::rgb(0xc8, 0xcc, 0xd4),
            accent: Rgba::rgb(0x3a, 0x6f, 0xb0),
        }
    }
}

impl StyleResolver for PlainStyle {
    fn resolve(&self, path: &[ElementRef<'_>]) -> ElementStyle {
        let Some(el) = path.last() else {
            return ElementStyle::default();
        };
        let mut s = ElementStyle {
            fg: Some(self.fg),
            ..ElementStyle::default()
        };
        let tint = |c: Rgba| Layer {
            tint: Some(c),
            ..Layer::default()
        };
        let lighter = Rgba::WHITE.with_alpha(18).over(self.bg);
        match el.class {
            "window" | "sidebar_container" | "panel_control" | "overlay_control" => {
                s.layers.push(tint(self.bg));
            }
            "status_bar" => {
                s.layers
                    .push(tint(Rgba::BLACK.with_alpha(40).over(self.bg)));
                s.content_margin = Insets::hv(10.0, 3.0);
            }
            "quick_panel" => {
                let mut l = tint(Rgba::WHITE.with_alpha(12).over(self.bg));
                l.radius = 6.0;
                s.layers.push(l);
                s.content_margin = Insets::all(6.0);
            }
            "tab_control" => {
                s.content_margin = Insets::hv(12.0, 6.0);
                if el.attrs.has("selected") {
                    s.layers.push(tint(lighter));
                } else if el.attrs.has("hover") {
                    s.layers.push(tint(Rgba::WHITE.with_alpha(8).over(self.bg)));
                }
            }
            "button_control" => {
                s.content_margin = Insets::hv(10.0, 4.0);
                let mut l = tint(if el.attrs.has("pressed") {
                    self.accent
                } else if el.attrs.has("hover") {
                    lighter
                } else {
                    Rgba::WHITE.with_alpha(10).over(self.bg)
                });
                l.radius = 4.0;
                s.layers.push(l);
            }
            "text_line_control" => {
                s.content_margin = Insets::hv(6.0, 4.0);
                s.layers
                    .push(tint(Rgba::BLACK.with_alpha(60).over(self.bg)));
            }
            "quick_panel_row" | "tree_row" | "mini_quick_panel_row" => {
                s.content_margin = Insets::hv(8.0, 3.0);
                if el.attrs.has("selected") {
                    s.layers
                        .push(tint(self.accent.with_alpha(160).over(self.bg)));
                } else if el.attrs.has("hover") {
                    s.layers
                        .push(tint(Rgba::WHITE.with_alpha(10).over(self.bg)));
                }
            }
            "label_control" => {}
            _ => {}
        }
        if el.attrs.has("disabled") {
            s.fg = Some(self.fg.with_alpha(110));
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attrs_set_and_has() {
        let mut a = Attrs::new();
        assert!(a.set("selected", true));
        assert!(!a.set("selected", true));
        assert!(a.set("hover", true));
        assert_eq!(a.iter().collect::<Vec<_>>(), ["hover", "selected"]);
        assert!(a.has("hover") && !a.has("dirty"));
        assert!(a.set("hover", false));
        assert!(!a.has("hover"));
    }

    #[test]
    fn plain_style_reacts_to_attributes() {
        let p = PlainStyle::default();
        let mut attrs = Attrs::new();
        let plain = p.resolve(&[ElementRef {
            class: "tab_control",
            attrs: &attrs,
        }]);
        attrs.set("selected", true);
        let sel = p.resolve(&[ElementRef {
            class: "tab_control",
            attrs: &attrs,
        }]);
        assert!(plain.layers.is_empty());
        assert_eq!(sel.layers.len(), 1);
    }
}

#[cfg(test)]
mod color_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn colour_values() {
        assert_eq!(parse_color_value(&json!("#fff")), Some(Rgba::WHITE));
        assert_eq!(
            parse_color_value(&json!([1, 2, 3])),
            Some(Rgba::rgb(1, 2, 3))
        );
        assert_eq!(
            parse_color_value(&json!([1, 2, 3, 0.5])),
            Some(Rgba::new(1, 2, 3, 128))
        );
        assert_eq!(
            parse_color_value(&json!([1, 2, 3, 200])),
            Some(Rgba::new(1, 2, 3, 200))
        );
        assert_eq!(parse_color_value(&json!([1, 2])), None);
        assert_eq!(parse_color_value(&json!([300, 0, 0])), None);
        assert_eq!(parse_color_value(&json!(5)), None);
    }
}
