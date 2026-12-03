//! A renderer-independent display list.
//!
//! Widgets paint into a [`DisplayList`]; the app hands it to a GPU renderer
//! (hl-render) or, in tests, inspects it directly. Text is measured through
//! the [`TextMeasure`] trait so layout uses the same shaping as drawing.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;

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

/// A decoded raster image: straight-alpha RGBA, 8 bits per channel.
///
/// Renderers upload it once and cache the texture by [`Image::key`], so
/// building the same image twice (same pixels) costs one upload.
#[derive(Clone, Debug)]
pub struct Image {
    /// A hash of the size and the pixels; the renderer's cache key.
    pub key: u64,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// `width * height * 4` bytes, row-major, straight (non-premultiplied)
    /// alpha.
    pub rgba: Arc<[u8]>,
}

impl Image {
    /// An image from RGBA pixels, or `None` when `rgba` is not exactly
    /// `width * height * 4` bytes or an edge is zero.
    pub fn new(width: u32, height: u32, rgba: Vec<u8>) -> Option<Image> {
        if width == 0 || height == 0 || rgba.len() != width as usize * height as usize * 4 {
            return None;
        }
        let mut h = DefaultHasher::new();
        (width, height).hash(&mut h);
        rgba.hash(&mut h);
        Some(Image {
            key: h.finish(),
            width,
            height,
            rgba: rgba.into(),
        })
    }
}

impl PartialEq for Image {
    fn eq(&self, other: &Image) -> bool {
        self.key == other.key && self.width == other.width && self.height == other.height
    }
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
        /// Nine-patch margins (physical px): the border strips of the
        /// destination that are not stretched along their length.
        inner_margin: Insets,
        /// Optional tint: multiplies the texture's colour, weighted by the
        /// tint's alpha.
        tint: Option<Rgba>,
        /// Opacity in `[0, 1]`.
        opacity: f32,
        /// The UI scale (physical px per logical px) the margins were
        /// scaled by, so a renderer can map them back to texture pixels.
        scale: f32,
    },
    /// A raster image scaled to fill `rect` (bilinear), e.g. a minihtml
    /// `<img>`.
    Image {
        /// Where.
        rect: Rect,
        /// The pixels.
        image: Arc<Image>,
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

impl DrawCmd {
    /// This command moved by `(dx, dy)`: every drawn kind, clips and embed
    /// rectangles move; [`DrawCmd::PopClip`] is unchanged.
    pub fn translated(&self, dx: f32, dy: f32) -> DrawCmd {
        let mv = |r: &Rect| Rect::new(r.x + dx, r.y + dy, r.w, r.h);
        match self {
            DrawCmd::Rect {
                rect,
                color,
                radius,
            } => DrawCmd::Rect {
                rect: mv(rect),
                color: *color,
                radius: *radius,
            },
            DrawCmd::Texture {
                rect,
                path,
                inner_margin,
                tint,
                opacity,
                scale,
            } => DrawCmd::Texture {
                rect: mv(rect),
                path: path.clone(),
                inner_margin: *inner_margin,
                tint: *tint,
                opacity: *opacity,
                scale: *scale,
            },
            DrawCmd::Image {
                rect,
                image,
                opacity,
            } => DrawCmd::Image {
                rect: mv(rect),
                image: image.clone(),
                opacity: *opacity,
            },
            DrawCmd::Text {
                origin,
                text,
                style,
            } => DrawCmd::Text {
                origin: Point::new(origin.x + dx, origin.y + dy),
                text: text.clone(),
                style: style.clone(),
            },
            DrawCmd::PushClip(r) => DrawCmd::PushClip(mv(r)),
            DrawCmd::PopClip => DrawCmd::PopClip,
            DrawCmd::Embed { node, rect } => DrawCmd::Embed {
                node: *node,
                rect: mv(rect),
            },
        }
    }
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
                    scale,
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

#[cfg(test)]
mod image_tests {
    use super::*;

    #[test]
    fn image_checks_its_buffer_and_keys_by_pixels() {
        assert!(Image::new(0, 1, vec![]).is_none());
        assert!(Image::new(2, 1, vec![0; 7]).is_none());
        let a = Image::new(1, 1, vec![1, 2, 3, 4]).unwrap();
        let b = Image::new(1, 1, vec![1, 2, 3, 4]).unwrap();
        let c = Image::new(1, 1, vec![9, 2, 3, 4]).unwrap();
        assert_eq!(a, b);
        assert_eq!(a.key, b.key);
        assert_ne!(a, c);
    }

    #[test]
    fn translated_moves_every_drawn_kind() {
        let img = Arc::new(Image::new(1, 1, vec![0; 4]).unwrap());
        let cmd = DrawCmd::Image {
            rect: Rect::new(1.0, 2.0, 3.0, 4.0),
            image: img,
            opacity: 0.5,
        };
        match cmd.translated(10.0, 20.0) {
            DrawCmd::Image { rect, opacity, .. } => {
                assert_eq!(rect, Rect::new(11.0, 22.0, 3.0, 4.0));
                assert_eq!(opacity, 0.5);
            }
            c => panic!("{c:?}"),
        }
        assert_eq!(DrawCmd::PopClip.translated(1.0, 1.0), DrawCmd::PopClip);
    }
}
