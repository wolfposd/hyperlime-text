//! GPU renderer for a Hyperlime text view.
//!
//! The app builds a [`TextViewFrame`] (a display list of the visible lines,
//! with styles, selections and carets) each frame and hands it to a
//! [`TextViewRenderer`] together with a wgpu device and a render pass.
//! Rectangles are drawn with a small instanced-quad pipeline; text is shaped
//! and rasterised by `glyphon` (cosmic-text). This crate has no window or
//! event code. Everything is measured in **physical pixels**.
//!
//! The [`headless`] module renders to an RGBA image without a window, for
//! tests and snapshots.

#![warn(missing_docs)]

mod frame;
pub mod headless;
pub mod nine_patch;
mod rects;
mod renderer;
pub mod ui;
mod ui_images;
mod ui_rects;
pub mod wrap;

pub use frame::{
    Decoration, DiffMark, FoldButton, FontConfig, FrameLine, GutterIcon, HScrollbarFrame,
    MinimapFrame, MinimapRow, RegionDraw, ScrollbarFrame, TextViewFrame,
};
pub use renderer::{CacheStats, FOLD_COLUMN, TextViewRenderer};
pub use ui::{LoadedTexture, TextureLoader, UiRenderer, set_embed_viewport};
pub use wrap::WrapRows;
