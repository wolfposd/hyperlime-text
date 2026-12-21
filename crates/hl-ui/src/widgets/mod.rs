//! Basic widgets. They double as reference implementations for the
//! Wave C widgets (tabs, sidebar, quick panel, find panel, status bar).

use serde_json::Value;

pub mod find_panel;
pub mod quick_panel;
pub mod status_bar;
pub mod tab_bar;
pub mod text_line;
pub mod tree_view;

use hl_style::Rgba;

use crate::event::{Button as MouseButton, Event, Handled, KeyCode};
use crate::geom::{Point, Size};
use crate::paint::DrawCmd;
use crate::tree::{EventCx, MeasureCx, PaintCx, Widget};

/// Implements the downcasting boilerplate of [`Widget`].
#[macro_export]
macro_rules! widget_any {
    () => {
        fn as_any(&self) -> &dyn ::std::any::Any {
            self
        }
        fn as_any_mut(&mut self) -> &mut dyn ::std::any::Any {
            self
        }
    };
}

/// A plain container: only background layers and children.
#[derive(Debug, Default)]
pub struct Container;

impl Widget for Container {
    widget_any!();
}

/// The thin divider between two panes (class `splitter_control`).
///
/// The theme colours it through the usual background layers (`layer0.tint`,
/// with `hover` / `pressed` attribute rules). When the theme gives the node no
/// layer at all it paints a fallback line: the foreground at about 20%
/// alpha, brighter while hovered or pressed.
#[derive(Debug, Default)]
pub struct Splitter;

impl Widget for Splitter {
    fn paint(&self, cx: &mut PaintCx<'_>) {
        if !cx.style.layers.is_empty() {
            return;
        }
        let alpha = if cx.attrs.has("pressed") {
            160
        } else if cx.attrs.has("hover") {
            100
        } else {
            51
        };
        let color = cx.text_style().color.with_alpha(alpha);
        cx.list.rect(cx.rect, color);
    }

    widget_any!();
}

/// A region painted by someone else (an editor text view): fills `bg`, then
/// emits [`DrawCmd::Embed`] for its rectangle. It is focusable so a click
/// moves focus to it, and it handles no events itself: the app asks
/// [`Ui::focused`](crate::Ui::focused) / [`Ui::hit_test`](crate::Ui::hit_test)
/// to route pointer, scroll and key input to the embedded view.
#[derive(Debug, Default)]
pub struct Embed {
    /// Background drawn under the embedded content.
    pub bg: Option<Rgba>,
    /// Placeholder text, drawn at the top left while the node has the
    /// attribute `empty` (under the embedded content, which is then empty).
    pub hint: Option<String>,
}

impl Widget for Embed {
    fn paint(&self, cx: &mut PaintCx<'_>) {
        if let Some(bg) = self.bg {
            cx.list.rect(cx.rect, bg);
        }
        if cx.attrs.has("empty")
            && let Some(hint) = &self.hint
        {
            let origin = Point::new(cx.content.x, cx.content.y);
            cx.list.text(origin, hint.clone(), cx.text_style());
        }
        cx.list.push(DrawCmd::Embed {
            node: cx.id,
            rect: cx.rect,
        });
    }

    fn focusable(&self) -> bool {
        true
    }

    widget_any!();
}

/// A single line of text, e.g. a status bar segment or a tab title.
#[derive(Debug, Default)]
pub struct Label {
    /// The text.
    pub text: String,
}

impl Label {
    /// A label showing `text`.
    pub fn new(text: impl Into<String>) -> Self {
        Self { text: text.into() }
    }
}

impl Widget for Label {
    fn measure(&mut self, cx: &mut MeasureCx<'_>, _max: Size) -> Size {
        let style = cx.text_style();
        cx.text.measure(&self.text, &style)
    }

    fn paint(&self, cx: &mut PaintCx<'_>) {
        let style = cx.text_style();
        let origin = Point::new(cx.content.x, cx.content.y);
        cx.list.text(origin, self.text.clone(), style);
    }

    widget_any!();
}

/// A clickable button that runs a command (Sublime's `button_control`).
/// Clicking means pressing and releasing inside the button; Enter or Space
/// activate it when focused.
#[derive(Debug)]
pub struct Button {
    /// The caption.
    pub label: String,
    /// The command to emit.
    pub command: String,
    /// Its arguments.
    pub args: Value,
}

impl Button {
    /// A button that emits `command` with `args`.
    pub fn new(label: impl Into<String>, command: impl Into<String>, args: Value) -> Self {
        Self {
            label: label.into(),
            command: command.into(),
            args,
        }
    }
}

impl Widget for Button {
    fn measure(&mut self, cx: &mut MeasureCx<'_>, _max: Size) -> Size {
        let style = cx.text_style();
        cx.text.measure(&self.label, &style)
    }

    fn paint(&self, cx: &mut PaintCx<'_>) {
        let style = cx.text_style();
        cx.list.text(cx.content.origin(), self.label.clone(), style);
    }

    fn event(&mut self, cx: &mut EventCx<'_>, ev: &Event) -> Handled {
        match ev {
            Event::PointerDown {
                button: MouseButton::Left,
                ..
            } => Handled::Yes,
            Event::PointerUp {
                pos,
                button: MouseButton::Left,
                ..
            } => {
                if cx.rect.contains(*pos) {
                    cx.emit(self.command.clone(), self.args.clone());
                }
                Handled::Yes
            }
            Event::Key(k) if matches!(k.code, KeyCode::Enter | KeyCode::Char(' ')) => {
                cx.emit(self.command.clone(), self.args.clone());
                Handled::Yes
            }
            _ => Handled::No,
        }
    }

    fn focusable(&self) -> bool {
        true
    }

    widget_any!();
}
