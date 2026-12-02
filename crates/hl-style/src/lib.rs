//! Shared visual style types for Hyperlime.
//!
//! The syntax/colour-scheme layer (`hl-syntax`) produces these, the view layer
//! (`hl-view`) passes them through, and the renderer (`hl-render`) draws them.
//! No crate in between should need to know about colour-scheme files.

#![warn(missing_docs)]

use std::fmt;

/// An sRGB colour with straight (non-premultiplied) alpha.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Rgba {
    /// Red.
    pub r: u8,
    /// Green.
    pub g: u8,
    /// Blue.
    pub b: u8,
    /// Alpha; 255 is opaque.
    pub a: u8,
}

impl Rgba {
    /// Opaque black.
    pub const BLACK: Rgba = Rgba::rgb(0, 0, 0);
    /// Opaque white.
    pub const WHITE: Rgba = Rgba::rgb(255, 255, 255);
    /// Fully transparent.
    pub const TRANSPARENT: Rgba = Rgba::new(0, 0, 0, 0);

    /// A colour from all four channels.
    pub const fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    /// An opaque colour.
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self::new(r, g, b, 255)
    }

    /// Parse `#rgb`, `#rgba`, `#rrggbb` or `#rrggbbaa` (the `#` is required).
    pub fn from_hex(s: &str) -> Option<Rgba> {
        let hex = s.strip_prefix('#')?;
        if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let nib = |i: usize| u8::from_str_radix(&hex[i..=i], 16).ok().map(|v| v * 17);
        let byte = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).ok();
        Some(match hex.len() {
            3 => Rgba::rgb(nib(0)?, nib(1)?, nib(2)?),
            4 => Rgba::new(nib(0)?, nib(1)?, nib(2)?, nib(3)?),
            6 => Rgba::rgb(byte(0)?, byte(2)?, byte(4)?),
            8 => Rgba::new(byte(0)?, byte(2)?, byte(4)?, byte(6)?),
            _ => return None,
        })
    }

    /// This colour with a different alpha.
    pub const fn with_alpha(self, a: u8) -> Rgba {
        Rgba { a, ..self }
    }

    /// Composite this colour over an opaque-or-not `below` ("source over").
    pub fn over(self, below: Rgba) -> Rgba {
        let sa = self.a as f32 / 255.0;
        let da = below.a as f32 / 255.0;
        let oa = sa + da * (1.0 - sa);
        if oa <= 0.0 {
            return Rgba::TRANSPARENT;
        }
        let ch = |s: u8, d: u8| {
            let v = (s as f32 * sa + d as f32 * da * (1.0 - sa)) / oa;
            v.round().clamp(0.0, 255.0) as u8
        };
        Rgba::new(
            ch(self.r, below.r),
            ch(self.g, below.g),
            ch(self.b, below.b),
            (oa * 255.0).round() as u8,
        )
    }

    /// Channels as linear-ish `[0, 1]` floats `[r, g, b, a]` (no gamma conversion).
    pub fn to_f32(self) -> [f32; 4] {
        [self.r, self.g, self.b, self.a].map(|c| c as f32 / 255.0)
    }
}

impl fmt::Debug for Rgba {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "#{:02x}{:02x}{:02x}{:02x}",
            self.r, self.g, self.b, self.a
        )
    }
}

/// Font style flags, as used by colour-scheme rules.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default, Debug)]
pub struct FontStyle {
    /// Bold weight.
    pub bold: bool,
    /// Italic slant.
    pub italic: bool,
    /// Solid underline.
    pub underline: bool,
}

/// The resolved style of a run of text.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Style {
    /// Text colour.
    pub foreground: Rgba,
    /// Background behind the text; `None` means the view background.
    pub background: Option<Rgba>,
    /// Weight, slant, underline.
    pub font_style: FontStyle,
    /// Font size multiplier for this run (1.0 = the view's font size).
    /// Comes from a colour-scheme rule's `font_size`; the renderer draws
    /// the run larger and the line taller accordingly.
    pub font_scale: f32,
}

impl Default for Style {
    fn default() -> Self {
        Style {
            foreground: Rgba::default(),
            background: None,
            font_style: FontStyle::default(),
            font_scale: 1.0,
        }
    }
}

// `font_scale` is a plain multiplier (never NaN), so bit equality is fine.
impl Eq for Style {}

impl std::hash::Hash for Style {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.foreground.hash(state);
        self.background.hash(state);
        self.font_style.hash(state);
        self.font_scale.to_bits().hash(state);
    }
}

/// The colour-scheme "globals" that style the text view itself rather than
/// tokens. Unset entries fall back to renderer defaults derived from
/// `background`/`foreground`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ViewColors {
    /// View background.
    pub background: Rgba,
    /// Default text colour.
    pub foreground: Rgba,
    /// Caret colour.
    pub caret: Option<Rgba>,
    /// Selection background.
    pub selection: Option<Rgba>,
    /// Selection foreground, if the scheme overrides token colours inside selections.
    pub selection_foreground: Option<Rgba>,
    /// Background of the line(s) containing a caret, when highlight_line is on.
    pub line_highlight: Option<Rgba>,
    /// Gutter background.
    pub gutter: Option<Rgba>,
    /// Line-number colour.
    pub gutter_foreground: Option<Rgba>,
    /// Indent guides and other subtle lines.
    pub guide: Option<Rgba>,
    /// Gutter mark of added lines (git diff, `line_diff_added`).
    pub line_diff_added: Option<Rgba>,
    /// Gutter mark of changed lines (`line_diff_modified`).
    pub line_diff_modified: Option<Rgba>,
    /// Gutter mark where lines were removed (`line_diff_deleted`).
    pub line_diff_deleted: Option<Rgba>,
}

impl Default for ViewColors {
    fn default() -> Self {
        Self {
            background: Rgba::rgb(0x30, 0x34, 0x3c),
            foreground: Rgba::rgb(0xd8, 0xde, 0xe9),
            caret: None,
            selection: None,
            selection_foreground: None,
            line_highlight: None,
            gutter: None,
            gutter_foreground: None,
            guide: None,
            line_diff_added: None,
            line_diff_modified: None,
            line_diff_deleted: None,
        }
    }
}

/// A run of identically styled text within one line, as a char range
/// relative to the line start.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct StyledSpan {
    /// First char (relative to line start).
    pub start: usize,
    /// One past the last char (relative to line start).
    pub end: usize,
    /// The style for the run.
    pub style: Style,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex() {
        assert_eq!(Rgba::from_hex("#fff"), Some(Rgba::WHITE));
        assert_eq!(Rgba::from_hex("#0008"), Some(Rgba::new(0, 0, 0, 0x88)));
        assert_eq!(Rgba::from_hex("#12ab3C"), Some(Rgba::rgb(0x12, 0xab, 0x3c)));
        assert_eq!(
            Rgba::from_hex("#12ab3c80"),
            Some(Rgba::new(0x12, 0xab, 0x3c, 0x80))
        );
        assert_eq!(Rgba::from_hex("12ab3c"), None);
        assert_eq!(Rgba::from_hex("#12ab3"), None);
        assert_eq!(Rgba::from_hex("#gggggg"), None);
    }

    #[test]
    fn compositing() {
        assert_eq!(Rgba::WHITE.over(Rgba::BLACK), Rgba::WHITE);
        assert_eq!(Rgba::TRANSPARENT.over(Rgba::BLACK), Rgba::BLACK);
        assert_eq!(
            Rgba::WHITE.with_alpha(128).over(Rgba::BLACK),
            Rgba::rgb(128, 128, 128)
        );
    }
}
