//! A one-line input panel at the bottom of the window (Sublime's
//! `show_input_panel`): a prompt line above a text input, used for New
//! File, New Folder and Rename in the sidebar.
//!
//! The panel is an absolutely placed node of class `quick_panel` (so the
//! themes style it like the other overlays) holding a [`TextLine`]. `Enter`
//! in the input emits `input_panel_accept`, `Escape` emits
//! `input_panel_cancel`; the shell reads the text with
//! [`InputPanel::text`].

use hl_ui::widgets::text_line::TextLine;
use hl_ui::{
    Axis, Event, EventCx, Handled, KeyCode, LayoutStyle, Length, NodeId, PaintCx, Point, Position,
    Rect, Ui, Widget, widget_any,
};
use serde_json::json;

/// Logical height of the prompt line.
const PROMPT_H: f32 = 18.0;
/// Logical height of the input.
const INPUT_H: f32 = 28.0;
/// Content margin of the `quick_panel` class (both sides).
const MARGIN: f32 = 7.0;

/// Total logical height of the panel.
pub const HEIGHT: f32 = PROMPT_H + INPUT_H + 2.0 * MARGIN;

/// The container widget. See the [module docs](self).
#[derive(Debug)]
pub struct InputPanel {
    prompt: String,
}

impl InputPanel {
    /// Adds the panel under `parent` at logical `rect` (the height is
    /// [`HEIGHT`]), with `initial` text selected, and focuses the input.
    pub fn build(ui: &mut Ui, parent: NodeId, rect: Rect, prompt: &str, initial: &str) -> NodeId {
        let rect = Rect::new(rect.x, rect.y, rect.w, HEIGHT);
        let node = ui
            .add(
                parent,
                "quick_panel",
                LayoutStyle {
                    axis: Axis::Vertical,
                    position: Position::Absolute(rect),
                    clip: true,
                    ..LayoutStyle::default()
                },
                InputPanel {
                    prompt: prompt.to_string(),
                },
            )
            .expect("input panel parent must exist");
        // Spacer where the prompt is painted.
        let _ = ui.add(
            node,
            "input_prompt",
            LayoutStyle {
                width: Length::Fill(1.0),
                height: Length::Fixed(PROMPT_H),
                ..LayoutStyle::default()
            },
            hl_ui::widgets::Container,
        );
        let input = ui
            .add(
                node,
                "text_line_control",
                LayoutStyle {
                    width: Length::Fill(1.0),
                    height: Length::Fixed(INPUT_H),
                    ..LayoutStyle::default()
                },
                TextLine::new().with_text(initial),
            )
            .expect("panel exists");
        if let Some(t) = ui.widget_mut::<TextLine>(input) {
            t.select_all();
        }
        ui.set_focus(Some(input));
        node
    }

    /// The text typed so far.
    pub fn text(ui: &Ui, panel: NodeId) -> Option<String> {
        let input = *ui.children(panel).get(1)?;
        Some(ui.widget::<TextLine>(input)?.text().to_string())
    }

    /// The input's generation counter (bumps on every text change), so a
    /// poller can tell whether the text changed.
    pub fn generation(ui: &Ui, panel: NodeId) -> Option<u64> {
        let input = *ui.children(panel).get(1)?;
        Some(ui.widget::<TextLine>(input)?.generation())
    }
}

impl Widget for InputPanel {
    fn paint(&self, cx: &mut PaintCx<'_>) {
        let ts = cx.text_style();
        cx.list.text(
            Point::new(cx.content.x, cx.content.y),
            self.prompt.clone(),
            ts,
        );
    }

    fn event(&mut self, cx: &mut EventCx<'_>, ev: &Event) -> Handled {
        match ev {
            Event::Key(k) if k.code == KeyCode::Enter => {
                cx.emit("input_panel_accept", json!({}));
                Handled::Yes
            }
            Event::Key(k) if k.code == KeyCode::Escape => {
                cx.emit("input_panel_cancel", json!({}));
                Handled::Yes
            }
            _ => Handled::No,
        }
    }

    widget_any!();
}
