//! Hyperlime's UI toolkit core.
//!
//! A small retained-mode toolkit shaped around Sublime Text's theme model:
//!
//! - **Tree** ([`Ui`]): nodes in an arena, each with an element *class*
//!   (`tab_control`, `sidebar_tree`, …), *attributes* (`hover`, `selected`,
//!   …), a [`LayoutStyle`] and a [`Widget`]. The tree owns layout, background
//!   layers, `hover`/`pressed`/`focused` attributes, focus and dispatch.
//! - **Style** ([`StyleResolver`]): maps the root→node path of classes and
//!   attributes to an [`ElementStyle`] (layers, `content_margin`, font, fg).
//!   The `.sublime-theme` engine plugs in here; [`PlainStyle`] is a fallback.
//! - **Layout**: stack layout along an axis with [`Length::Fixed`] /
//!   [`Length::Fit`] / [`Length::Fill`] sizes and gaps, plus absolutely
//!   positioned overlays ([`Position::Absolute`]). Physical pixels throughout;
//!   style and layout values are logical and scaled by the window scale factor.
//! - **Events** ([`Event`]): pointer events go to the topmost node under the
//!   pointer (captured between down and up), keys and text to the focused
//!   node; unhandled events bubble to ancestors. Tab moves focus.
//! - **Actions** ([`Action`]): widgets don't call into the app; they emit
//!   Sublime-style commands (`name` + JSON `args`) that the app runs through
//!   its command registry.
//! - **Painting** ([`DisplayList`]): a renderer-independent list of rects,
//!   textures, text and clips; [`DrawCmd::Embed`] marks regions drawn by
//!   others (editor text views).
//!
//! The frame loop: convert input → [`Ui::dispatch`]; run
//! [`Ui::take_actions`]; if [`Ui::needs_layout`] → [`Ui::layout`]; if
//! [`Ui::needs_paint`] → [`Ui::paint`] and render the list.

#![warn(missing_docs)]

pub mod event;
pub mod geom;
pub mod paint;
pub mod scrollbar;
pub mod style;
pub mod tree;
pub mod widgets;

pub use event::{Button as MouseButton, Event, Handled, KeyCode, KeyInput, Mods};
pub use geom::{Axis, Insets, Point, Rect, Size};
pub use paint::{DisplayList, DrawCmd, Image, MonoMeasure, TextMeasure, TextStyle};
pub use style::{Attrs, ElementRef, ElementStyle, Layer, PlainStyle, StyleResolver};
pub use tree::{
    Action, EventCx, LayoutEnv, LayoutStyle, Length, MeasureCx, NodeId, PaintCx, Position, Ui,
    Widget,
};
