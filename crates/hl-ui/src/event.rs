//! Input events delivered to widgets. The app converts window-system events
//! (winit) into these.

use crate::geom::Point;

/// Modifier keys held during an event.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mods {
    /// Shift.
    pub shift: bool,
    /// Control.
    pub ctrl: bool,
    /// Alt / Option.
    pub alt: bool,
    /// Command (macOS) / Windows / Super.
    pub super_: bool,
}

impl Mods {
    /// The platform's primary modifier: Command on macOS, Control elsewhere.
    pub fn primary(&self) -> bool {
        if cfg!(target_os = "macos") {
            self.super_
        } else {
            self.ctrl
        }
    }
}

/// Keys widgets care about. Text input arrives separately as [`Event::Text`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyCode {
    /// ←
    Left,
    /// →
    Right,
    /// ↑
    Up,
    /// ↓
    Down,
    /// Home
    Home,
    /// End
    End,
    /// Page Up
    PageUp,
    /// Page Down
    PageDown,
    /// Backspace
    Backspace,
    /// Forward delete
    Delete,
    /// Return / Enter
    Enter,
    /// Escape
    Escape,
    /// Tab
    Tab,
    /// A character key (for shortcuts like primary+A).
    Char(char),
    /// Anything else.
    Other,
}

/// A key press.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyInput {
    /// Which key.
    pub code: KeyCode,
    /// Modifiers held.
    pub mods: Mods,
}

/// Mouse buttons.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    /// Primary button.
    Left,
    /// Secondary button.
    Right,
    /// Wheel button.
    Middle,
}

/// An input event in physical pixels.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// The pointer moved.
    PointerMove(Point),
    /// The pointer left the window.
    PointerLeave,
    /// A button went down. `clicks` counts multi-clicks (1, 2, 3…).
    PointerDown {
        /// Position.
        pos: Point,
        /// Which button.
        button: Button,
        /// Click count.
        clicks: u8,
        /// Modifiers.
        mods: Mods,
    },
    /// A button went up. Delivered to the node that got the matching down.
    PointerUp {
        /// Position.
        pos: Point,
        /// Which button.
        button: Button,
        /// Modifiers.
        mods: Mods,
    },
    /// Wheel / trackpad scroll in physical pixels (positive y = content moves up).
    Scroll {
        /// Pointer position.
        pos: Point,
        /// Scroll amount.
        delta: Point,
    },
    /// A key press, delivered to the focused node and bubbled up.
    Key(KeyInput),
    /// Committed text input, delivered to the focused node.
    Text(String),
    /// The receiving node gained focus.
    FocusIn,
    /// The receiving node lost focus.
    FocusOut,
    /// A descendant called [`EventCx::notify_parent`](crate::EventCx::notify_parent).
    /// Delivered to the source's parent first, then bubbled up. The app never
    /// dispatches this itself ([`Ui::dispatch`](crate::Ui::dispatch) ignores it).
    Child {
        /// The node that sent the notification.
        source: crate::NodeId,
        /// What happened, e.g. `"text_changed"`.
        name: String,
        /// Details.
        args: serde_json::Value,
    },
}

/// Whether a widget consumed an event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Handled {
    /// Consumed; stop bubbling.
    Yes,
    /// Not consumed; offer it to the parent.
    No,
}
