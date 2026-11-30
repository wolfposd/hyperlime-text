//! A renderer-independent display list.
//!
//! Widgets paint into a [`DisplayList`]; the app hands it to a GPU renderer
//! (hl-render) or, in tests, inspects it directly. Text is measured through
//! the [`TextMeasure`] trait so layout uses the same shaping as drawing.

use hl_style::Rgba;

use crate::geom::{Insets, Point, Rect, Size};
use crate::style::ElementStyle;
use crate::tree::NodeId;

/// How a run of UI text is drawn.
#[derive(Clone, Debug, PartialEq)]
pub struct TextStyle {
    /// Colour.
    pub color: Rgba,
    /// Font size in physical pixels.
    pub size_px: f32,
    /// Font family; `None` = UI default.
    pub family: Option<String>,
    /// Bold.
    pub bold: bool,
    /// Italic.
    pub italic: bool,
}

/// One drawing command. Coordinates are physical pixels.
#[derive(Clone, Debug, PartialEq)]
pub enum DrawCmd {
    /// A filled (optionally rounded) rectangle.
    Rect {
        /// Where.
        rect: Rect,
        /// Fill colour (already multiplied by layer opacity).
        color: Rgba,
        /// Corner radius in physical pixels.
        radius: f32,
    },
    /// A nine-patch texture from a package resource.
    Texture {
        /// Where.
        rect: Rect,
        /// Resource path, e.g. `Packages/Theme - Hyperlime/tab.png`.
        path: String,
        /// Nine-patch margins (physical px).
        inner_margin: Insets,
        /// Optional tint.
        tint: Option<Rgba>,
        /// Opacity in `[0, 1]`.
        opacity: f32,
    },
    /// A single line of text with its top-left at `origin`.
    Text {
        /// Top-left of the text box.
        origin: Point,
        /// The text.
        text: String,
        /// Style.
        style: TextStyle,
    },
    /// Clip following commands to `rect` (intersected with the current clip).
    PushClip(Rect),
    /// Undo the last [`DrawCmd::PushClip`].
    PopClip,
    /// A region drawn by someone else (e.g. an editor text view rendered by
    /// hl-render). The app looks up `node` and draws its content there.
    Embed {
        /// The node that owns the region.
        node: NodeId,
        /// Where.
        rect: Rect,
    },
}

/// An ordered list of [`DrawCmd`]s.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DisplayList {
    /// The commands, back to front.
    pub cmds: Vec<DrawCmd>,
}

impl DisplayList {
    /// Push a command.
    pub fn push(&mut self, cmd: DrawCmd) {
        self.cmds.push(cmd);
    }

    /// Fill `rect` with `color`.
    pub fn rect(&mut self, rect: Rect, color: Rgba) {
        if color.a > 0 && rect.w > 0.0 && rect.h > 0.0 {
            self.push(DrawCmd::Rect {
                rect,
                color,
                radius: 0.0,
            });
        }
    }

    /// Draw `text` with its top-left at `origin`.
    pub fn text(&mut self, origin: Point, text: impl Into<String>, style: TextStyle) {
        let text = text.into();
        if !text.is_empty() {
            self.push(DrawCmd::Text {
                origin,
                text,
                style,
            });
        }
    }

    /// Paint an element's background layers into `rect`.
    pub fn layers(&mut self, style: &ElementStyle, rect: Rect, scale: f32) {
        for layer in &style.layers {
            if let Some(path) = &layer.texture {
                self.push(DrawCmd::Texture {
                    rect,
                    path: path.clone(),
                    inner_margin: layer.inner_margin.scaled(scale),
                    tint: layer.tint,
                    opacity: layer.opacity,
                });
            } else if let Some(t) = layer.tint {
                let a = (t.a as f32 * layer.opacity.clamp(0.0, 1.0)).round() as u8;
                // Without a texture, a non-zero `inner_margin` insets the
                // fill (stacking two layers gives a border).
                let m = layer.inner_margin.scaled(scale);
                let inset = m.left.max(m.top).max(m.right).max(m.bottom);
                let rect = rect.inset(m);
                if a > 0 && rect.w > 0.0 && rect.h > 0.0 {
                    self.push(DrawCmd::Rect {
                        rect,
                        color: t.with_alpha(a),
                        radius: (layer.radius * scale - inset).max(0.0),
                    });
                }
            }
        }
    }
}

/// Measures single-line UI text with the renderer's shaping.
pub trait TextMeasure {
    /// Size of `text` drawn with `style`, in physical pixels.
    fn measure(&mut self, text: &str, style: &TextStyle) -> Size;
}

/// A deterministic measurer for tests and headless layout: every char is
/// `0.6 × size_px` wide and lines are `1.25 × size_px` tall.
#[derive(Clone, Copy, Debug, Default)]
pub struct MonoMeasure;

impl TextMeasure for MonoMeasure {
    fn measure(&mut self, text: &str, style: &TextStyle) -> Size {
        Size::new(
            text.chars().count() as f32 * style.size_px * 0.6,
            style.size_px * 1.25,
        )
    }
}
