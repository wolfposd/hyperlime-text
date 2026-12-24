//! The retained node tree: layout, painting, event dispatch and focus.

use std::any::Any;
use std::fmt;

use serde_json::Value;

use crate::event::{Event, Handled, KeyCode};
use crate::geom::{Axis, Insets, Point, Rect, Size};
use crate::paint::{DisplayList, DrawCmd, TextMeasure, TextStyle};
use crate::style::{Attrs, ElementRef, ElementStyle, StyleResolver};

/// A stable handle to a node. Handles of removed nodes never match a new
/// node (generation-checked).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct NodeId {
    index: u32,
    generation: u32,
}

/// Size of a node along one axis.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Length {
    /// A fixed size in logical pixels.
    Fixed(f32),
    /// A share of the remaining space, by weight (main axis), or the full
    /// available extent (cross axis).
    Fill(f32),
    /// The content's preferred size.
    Fit,
}

/// How a node is placed by its parent.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub enum Position {
    /// Laid out in sequence along the parent's axis.
    #[default]
    Flow,
    /// Placed at a rectangle (logical px) relative to the parent's content
    /// box, above flow children. Used for popups and overlays.
    Absolute(Rect),
}

/// Layout parameters of a node.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LayoutStyle {
    /// Direction children are laid out in.
    pub axis: Axis,
    /// Width.
    pub width: Length,
    /// Height.
    pub height: Length,
    /// Gap between flow children (logical px).
    pub gap: f32,
    /// Extra padding on top of the theme's `content_margin` (logical px).
    pub padding: Insets,
    /// Placement.
    pub position: Position,
    /// Hidden nodes take no space, are not painted and get no events.
    pub hidden: bool,
    /// Clip painting of this node's content and children to its rectangle.
    pub clip: bool,
}

impl Default for LayoutStyle {
    fn default() -> Self {
        Self {
            axis: Axis::Horizontal,
            width: Length::Fit,
            height: Length::Fit,
            gap: 0.0,
            padding: Insets::default(),
            position: Position::Flow,
            hidden: false,
            clip: false,
        }
    }
}

impl LayoutStyle {
    /// Fill both axes, children stacked along `axis`.
    pub fn fill(axis: Axis) -> Self {
        Self {
            axis,
            width: Length::Fill(1.0),
            height: Length::Fill(1.0),
            ..Self::default()
        }
    }

    /// Size `len` along `axis`.
    pub fn with_len(mut self, axis: Axis, len: Length) -> Self {
        match axis {
            Axis::Horizontal => self.width = len,
            Axis::Vertical => self.height = len,
        }
        self
    }

    fn len(&self, axis: Axis) -> Length {
        match axis {
            Axis::Horizontal => self.width,
            Axis::Vertical => self.height,
        }
    }
}

/// A command a widget asks the app to run, in Sublime's command shape.
#[derive(Clone, Debug, PartialEq)]
pub struct Action {
    /// The node that emitted it.
    pub source: NodeId,
    /// Command name, e.g. `select_by_index`.
    pub command: String,
    /// Command arguments.
    pub args: Value,
}

/// Context for [`Widget::measure`].
pub struct MeasureCx<'a> {
    /// Physical pixels per logical pixel.
    pub scale: f32,
    /// The node's resolved style.
    pub style: &'a ElementStyle,
    /// Text measurement.
    pub text: &'a mut dyn TextMeasure,
    /// Default UI font size in logical points.
    pub ui_font_size: f32,
}

impl MeasureCx<'_> {
    /// The text style for this element's foreground text.
    pub fn text_style(&self) -> TextStyle {
        text_style(self.style, self.scale, self.ui_font_size)
    }
}

/// Context for [`Widget::paint`].
pub struct PaintCx<'a> {
    /// The node.
    pub id: NodeId,
    /// The node's outer rectangle.
    pub rect: Rect,
    /// The rectangle inside the theme's `content_margin` and padding.
    pub content: Rect,
    /// Physical pixels per logical pixel.
    pub scale: f32,
    /// The node's resolved style.
    pub style: &'a ElementStyle,
    /// The node's attributes.
    pub attrs: &'a Attrs,
    /// True if this node has keyboard focus.
    pub focused: bool,
    /// Default UI font size in logical points.
    pub ui_font_size: f32,
    /// Where to draw.
    pub list: &'a mut DisplayList,
}

impl PaintCx<'_> {
    /// The text style for this element's foreground text.
    pub fn text_style(&self) -> TextStyle {
        text_style(self.style, self.scale, self.ui_font_size)
    }
}

/// Context for [`Widget::event`]. Requests are applied after the widget returns.
pub struct EventCx<'a> {
    /// The node receiving the event (may be an ancestor of the target while bubbling).
    pub id: NodeId,
    /// The original target of the event.
    pub target: NodeId,
    /// The node's outer rectangle.
    pub rect: Rect,
    /// The node's content rectangle.
    pub content: Rect,
    /// Physical pixels per logical pixel.
    pub scale: f32,
    /// The node's attributes (read-only; change them with [`set_attr`](Self::set_attr)).
    pub attrs: &'a Attrs,
    /// The node's resolved style from the last layout.
    pub style: &'a ElementStyle,
    /// Default UI font size in logical points.
    pub ui_font_size: f32,
    requests: Vec<Request>,
}

enum Request {
    Emit(String, Value),
    Notify(String, Value),
    Attr(NodeId, String, bool),
    Focus(NodeId),
    Layout,
    Paint,
}

impl EventCx<'_> {
    /// Ask the app to run `command` with `args`.
    pub fn emit(&mut self, command: impl Into<String>, args: Value) {
        self.requests.push(Request::Emit(command.into(), args));
    }

    /// Set or clear an attribute on another node (e.g. a child toggle).
    pub fn set_attr_on(&mut self, node: NodeId, name: &str, on: bool) {
        self.requests
            .push(Request::Attr(node, name.to_string(), on));
    }

    /// Set or clear an attribute on this node.
    pub fn set_attr(&mut self, name: &str, on: bool) {
        self.requests
            .push(Request::Attr(self.id, name.to_string(), on));
    }

    /// Move keyboard focus to `id`.
    pub fn focus(&mut self, id: NodeId) {
        self.requests.push(Request::Focus(id));
    }

    /// The widget's size-relevant state changed: re-run layout.
    pub fn request_layout(&mut self) {
        self.requests.push(Request::Layout);
    }

    /// The widget's appearance changed: repaint.
    pub fn request_paint(&mut self) {
        self.requests.push(Request::Paint);
    }

    /// Tell the ancestors something happened (e.g. an input's text
    /// changed): delivers [`Event::Child`] to the parent, bubbling up until
    /// an ancestor handles it.
    pub fn notify_parent(&mut self, name: impl Into<String>, args: Value) {
        self.requests.push(Request::Notify(name.into(), args));
    }

    /// The text style for this element's foreground text (same as at
    /// measure/paint time), e.g. to compute row heights while handling events.
    pub fn text_style(&self) -> TextStyle {
        text_style(self.style, self.scale, self.ui_font_size)
    }
}

/// A UI element's behaviour. The tree owns layout, background layers,
/// attributes like `hover`/`pressed`, focus and dispatch; widgets only
/// measure, paint their content and react to events.
pub trait Widget: Any + fmt::Debug {
    /// Preferred content size (excluding margins) for [`Length::Fit`],
    /// given the maximum available content size. Default: zero.
    fn measure(&mut self, _cx: &mut MeasureCx<'_>, _max: Size) -> Size {
        Size::default()
    }

    /// Paint the content (background layers are already painted).
    fn paint(&self, _cx: &mut PaintCx<'_>) {}

    /// Handle an event; unhandled events bubble to the parent.
    fn event(&mut self, _cx: &mut EventCx<'_>, _ev: &Event) -> Handled {
        Handled::No
    }

    /// True if the widget can take keyboard focus.
    fn focusable(&self) -> bool {
        false
    }

    /// For downcasting via [`Ui::widget`].
    fn as_any(&self) -> &dyn Any;

    /// For downcasting via [`Ui::widget_mut`].
    fn as_any_mut(&mut self) -> &mut dyn Any;
}

struct Node {
    class: String,
    attrs: Attrs,
    layout: LayoutStyle,
    parent: Option<NodeId>,
    children: Vec<NodeId>,
    /// Taken out while the widget handles an event.
    widget: Option<Box<dyn Widget>>,
    rect: Rect,
    content: Rect,
    style: ElementStyle,
}

struct Slot {
    generation: u32,
    node: Option<Node>,
}

/// Inputs to [`Ui::layout`].
pub struct LayoutEnv<'a> {
    /// Theme.
    pub styles: &'a dyn StyleResolver,
    /// Text measurement.
    pub text: &'a mut dyn TextMeasure,
}

/// The UI tree of one window.
pub struct Ui {
    slots: Vec<Slot>,
    free: Vec<u32>,
    root: NodeId,
    focus: Option<NodeId>,
    hover: Option<NodeId>,
    capture: Option<NodeId>,
    size: Size,
    scale: f32,
    ui_font_size: f32,
    actions: Vec<Action>,
    needs_layout: bool,
    needs_paint: bool,
}

impl fmt::Debug for Ui {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Ui")
            .field("nodes", &(self.slots.len() - self.free.len()))
            .field("focus", &self.focus)
            .finish_non_exhaustive()
    }
}

impl Ui {
    /// A tree whose root is `widget` with element class `class`, filling the window.
    pub fn new(class: &str, widget: impl Widget) -> Self {
        let mut ui = Ui {
            slots: Vec::new(),
            free: Vec::new(),
            root: NodeId {
                index: 0,
                generation: 0,
            },
            focus: None,
            hover: None,
            capture: None,
            size: Size::default(),
            scale: 1.0,
            ui_font_size: 13.0,
            actions: Vec::new(),
            needs_layout: true,
            needs_paint: true,
        };
        ui.root = ui.alloc(Node {
            class: class.to_string(),
            attrs: Attrs::new(),
            layout: LayoutStyle::fill(Axis::Vertical),
            parent: None,
            children: Vec::new(),
            widget: Some(Box::new(widget)),
            rect: Rect::default(),
            content: Rect::default(),
            style: ElementStyle::default(),
        });
        ui
    }

    fn alloc(&mut self, node: Node) -> NodeId {
        if let Some(index) = self.free.pop() {
            let slot = &mut self.slots[index as usize];
            slot.generation += 1;
            slot.node = Some(node);
            NodeId {
                index,
                generation: slot.generation,
            }
        } else {
            self.slots.push(Slot {
                generation: 0,
                node: Some(node),
            });
            NodeId {
                index: (self.slots.len() - 1) as u32,
                generation: 0,
            }
        }
    }

    fn node(&self, id: NodeId) -> Option<&Node> {
        let slot = self.slots.get(id.index as usize)?;
        (slot.generation == id.generation)
            .then_some(slot.node.as_ref())
            .flatten()
    }

    fn node_mut(&mut self, id: NodeId) -> Option<&mut Node> {
        let slot = self.slots.get_mut(id.index as usize)?;
        (slot.generation == id.generation)
            .then_some(slot.node.as_mut())
            .flatten()
    }

    /// The root node.
    pub fn root(&self) -> NodeId {
        self.root
    }

    /// True if `id` refers to a live node.
    pub fn contains(&self, id: NodeId) -> bool {
        self.node(id).is_some()
    }

    /// Append a child to `parent`. Returns `None` if `parent` is gone.
    pub fn add(
        &mut self,
        parent: NodeId,
        class: &str,
        layout: LayoutStyle,
        widget: impl Widget,
    ) -> Option<NodeId> {
        self.node(parent)?;
        let id = self.alloc(Node {
            class: class.to_string(),
            attrs: Attrs::new(),
            layout,
            parent: Some(parent),
            children: Vec::new(),
            widget: Some(Box::new(widget)),
            rect: Rect::default(),
            content: Rect::default(),
            style: ElementStyle::default(),
        });
        self.node_mut(parent)?.children.push(id);
        self.needs_layout = true;
        Some(id)
    }

    /// Moves `id` below its floating (absolutely placed) siblings: right
    /// after the last sibling that takes part in the normal layout.
    pub fn send_below_floats(&mut self, id: NodeId) {
        let Some(parent) = self.node(id).and_then(|n| n.parent) else {
            return;
        };
        let mut children = self.children(parent).to_vec();
        children.retain(|&c| c != id);
        let at = children
            .iter()
            .rposition(|&c| {
                self.node(c)
                    .is_some_and(|n| !matches!(n.layout.position, Position::Absolute(_)))
            })
            .map_or(0, |i| i + 1);
        children.insert(at, id);
        if let Some(p) = self.node_mut(parent) {
            p.children = children;
        }
        self.needs_layout = true;
    }

    /// Remove `id` and its subtree (the root cannot be removed).
    pub fn remove(&mut self, id: NodeId) {
        if id == self.root || self.node(id).is_none() {
            return;
        }
        if let Some(parent) = self.node(id).and_then(|n| n.parent)
            && let Some(p) = self.node_mut(parent)
        {
            p.children.retain(|&c| c != id);
        }
        let mut stack = vec![id];
        while let Some(n) = stack.pop() {
            let slot = &mut self.slots[n.index as usize];
            if let Some(node) = slot.node.take() {
                stack.extend(node.children);
                self.free.push(n.index);
            }
            for r in [&mut self.focus, &mut self.hover, &mut self.capture] {
                if *r == Some(n) {
                    *r = None;
                }
            }
        }
        self.needs_layout = true;
    }

    /// Children of `id`, in order.
    pub fn children(&self, id: NodeId) -> &[NodeId] {
        self.node(id).map_or(&[], |n| &n.children)
    }

    /// Parent of `id`.
    pub fn parent(&self, id: NodeId) -> Option<NodeId> {
        self.node(id)?.parent
    }

    /// Element class of `id`.
    pub fn class(&self, id: NodeId) -> Option<&str> {
        self.node(id).map(|n| n.class.as_str())
    }

    /// Attributes of `id`.
    pub fn attrs(&self, id: NodeId) -> Option<&Attrs> {
        self.node(id).map(|n| &n.attrs)
    }

    /// Set or clear attribute `name` on `id`.
    pub fn set_attr(&mut self, id: NodeId, name: &str, on: bool) {
        if let Some(n) = self.node_mut(id)
            && n.attrs.set(name, on)
        {
            // Attributes can change theme margins and sizes.
            self.needs_layout = true;
        }
    }

    /// Show or hide `id` (hidden nodes take no space and get no events).
    pub fn set_hidden(&mut self, id: NodeId, hidden: bool) {
        if let Some(n) = self.node_mut(id)
            && n.layout.hidden != hidden
        {
            n.layout.hidden = hidden;
            self.needs_layout = true;
        }
    }

    /// True if `id` is hidden (itself, not through an ancestor).
    pub fn is_hidden(&self, id: NodeId) -> bool {
        self.node(id).is_some_and(|n| n.layout.hidden)
    }

    /// The layout parameters of `id`, for changing them.
    pub fn layout_mut(&mut self, id: NodeId) -> Option<&mut LayoutStyle> {
        self.needs_layout = true;
        self.node_mut(id).map(|n| &mut n.layout)
    }

    /// The outer rectangle of `id` from the last layout.
    pub fn rect(&self, id: NodeId) -> Option<Rect> {
        self.node(id).map(|n| n.rect)
    }

    /// The content rectangle of `id` from the last layout.
    pub fn content_rect(&self, id: NodeId) -> Option<Rect> {
        self.node(id).map(|n| n.content)
    }

    /// The widget of `id`, downcast to `W`.
    pub fn widget<W: Widget>(&self, id: NodeId) -> Option<&W> {
        self.node(id)?.widget.as_ref()?.as_any().downcast_ref()
    }

    /// The widget of `id`, downcast to `W`, for changing its state. Marks
    /// the tree for layout and repaint.
    pub fn widget_mut<W: Widget>(&mut self, id: NodeId) -> Option<&mut W> {
        self.needs_layout = true;
        self.node_mut(id)?
            .widget
            .as_mut()?
            .as_any_mut()
            .downcast_mut()
    }

    /// The node with keyboard focus.
    pub fn focused(&self) -> Option<NodeId> {
        self.focus
    }

    /// Move keyboard focus (to a focusable node or `None`).
    pub fn set_focus(&mut self, id: Option<NodeId>) {
        let id = id.filter(|&i| self.is_focusable(i));
        if id == self.focus {
            return;
        }
        if let Some(old) = self.focus {
            self.set_attr(old, "focused", false);
            self.deliver(old, old, &Event::FocusOut);
        }
        self.focus = id;
        if let Some(new) = id {
            self.set_attr(new, "focused", true);
            self.deliver(new, new, &Event::FocusIn);
        }
        self.needs_paint = true;
    }

    fn is_focusable(&self, id: NodeId) -> bool {
        self.node(id)
            .is_some_and(|n| !n.layout.hidden && n.widget.as_ref().is_some_and(|w| w.focusable()))
            && self
                .ancestors(id)
                .all(|a| self.node(a).is_some_and(|n| !n.layout.hidden))
    }

    fn ancestors(&self, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        std::iter::successors(self.parent(id), |&p| self.parent(p))
    }

    /// Set the window size (physical px), scale factor and UI font size (logical pt).
    pub fn set_viewport(&mut self, size: Size, scale: f32, ui_font_size: f32) {
        if size != self.size || scale != self.scale || ui_font_size != self.ui_font_size {
            self.size = size;
            self.scale = scale;
            self.ui_font_size = ui_font_size;
            self.needs_layout = true;
        }
    }

    /// True if [`layout`](Self::layout) has work to do.
    pub fn needs_layout(&self) -> bool {
        self.needs_layout
    }

    /// True if the tree changed since the last [`paint`](Self::paint).
    pub fn needs_paint(&self) -> bool {
        self.needs_paint || self.needs_layout
    }

    /// Commands emitted by widgets since the last call.
    pub fn take_actions(&mut self) -> Vec<Action> {
        std::mem::take(&mut self.actions)
    }

    // ---- layout ----

    /// Resolve styles and compute every node's rectangle.
    pub fn layout(&mut self, env: &mut LayoutEnv<'_>) {
        self.resolve_styles(env.styles);
        let root = self.root;
        let rect = Rect::new(0.0, 0.0, self.size.w, self.size.h);
        self.place(root, rect, env.text);
        self.needs_layout = false;
        self.needs_paint = true;
    }

    fn resolve_styles(&mut self, styles: &dyn StyleResolver) {
        // Depth-first with an explicit path of (class, attrs) clones.
        let mut stack: Vec<(NodeId, usize)> = vec![(self.root, 0)];
        let mut path: Vec<(String, Attrs)> = Vec::new();
        while let Some((id, depth)) = stack.pop() {
            let Some(n) = self.node(id) else { continue };
            path.truncate(depth);
            path.push((n.class.clone(), n.attrs.clone()));
            let refs: Vec<ElementRef<'_>> = path
                .iter()
                .map(|(c, a)| ElementRef { class: c, attrs: a })
                .collect();
            let style = styles.resolve(&refs);
            let children = n.children.clone();
            if let Some(n) = self.node_mut(id) {
                n.style = style;
            }
            for c in children.into_iter().rev() {
                stack.push((c, depth + 1));
            }
        }
    }

    fn margins(&self, n: &Node) -> Insets {
        let m = n.style.content_margin;
        let p = n.layout.padding;
        Insets {
            left: m.left + p.left,
            top: m.top + p.top,
            right: m.right + p.right,
            bottom: m.bottom + p.bottom,
        }
        .scaled(self.scale)
    }

    /// Preferred outer size of `id` within `max` (physical px).
    fn preferred(&mut self, id: NodeId, max: Size, text: &mut dyn TextMeasure) -> Size {
        let Some(n) = self.node(id) else {
            return Size::default();
        };
        let margins = self.margins(n);
        let inner_max = Size::new(
            (max.w - margins.size().w).max(0.0),
            (max.h - margins.size().h).max(0.0),
        );
        let axis = n.layout.axis;
        let gap = n.layout.gap * self.scale;
        let children: Vec<NodeId> = n
            .children
            .iter()
            .copied()
            .filter(|&c| {
                self.node(c)
                    .is_some_and(|c| !c.layout.hidden && c.layout.position == Position::Flow)
            })
            .collect();
        let (fixed_w, fixed_h, min) = (
            n.layout.width,
            n.layout.height,
            n.style
                .min_size
                .map(|s| Size::new(s.w * self.scale, s.h * self.scale)),
        );
        // Content from the widget itself.
        let mut content = {
            let scale = self.scale;
            let ui_font_size = self.ui_font_size;
            let n = self.node_mut(id).expect("checked above");
            let style = n.style.clone();
            let mut cx = MeasureCx {
                scale,
                style: &style,
                text,
                ui_font_size,
            };
            n.widget
                .as_mut()
                .map_or(Size::default(), |w| w.measure(&mut cx, inner_max))
        };
        // Content from children.
        let (mut main, mut cross) = (0.0f32, 0.0f32);
        for (i, c) in children.iter().enumerate() {
            let s = self.preferred(*c, inner_max, text);
            main += s.main(axis) + if i > 0 { gap } else { 0.0 };
            cross = cross.max(s.cross(axis));
        }
        let from_children = Size::from_axis(axis, main, cross);
        content.w = content.w.max(from_children.w);
        content.h = content.h.max(from_children.h);
        let mut size = Size::new(content.w + margins.size().w, content.h + margins.size().h);
        if let Length::Fixed(v) = fixed_w {
            size.w = v * self.scale;
        }
        if let Length::Fixed(v) = fixed_h {
            size.h = v * self.scale;
        }
        if let Some(min) = min {
            size.w = size.w.max(min.w);
            size.h = size.h.max(min.h);
        }
        size
    }

    fn place(&mut self, id: NodeId, rect: Rect, text: &mut dyn TextMeasure) {
        let Some(n) = self.node(id) else { return };
        let content = rect.inset(self.margins(n));
        let axis = n.layout.axis;
        let gap = n.layout.gap * self.scale;
        let children = n.children.clone();
        if let Some(n) = self.node_mut(id) {
            n.rect = rect;
            n.content = content;
        }
        let flow: Vec<NodeId> = children
            .iter()
            .copied()
            .filter(|&c| {
                self.node(c)
                    .is_some_and(|c| !c.layout.hidden && c.layout.position == Position::Flow)
            })
            .collect();
        // Main-axis sizes: fixed and fit first, then distribute the rest to fills.
        let avail_main = content.size().main(axis);
        let avail_cross = content.size().cross(axis);
        let mut sizes = vec![0.0f32; flow.len()];
        let mut prefs = vec![Size::default(); flow.len()];
        let mut weights = 0.0f32;
        let mut used = gap * flow.len().saturating_sub(1) as f32;
        for (i, &c) in flow.iter().enumerate() {
            prefs[i] = self.preferred(c, content.size(), text);
            let len = self.node(c).map_or(Length::Fit, |n| n.layout.len(axis));
            match len {
                Length::Fill(w) => weights += w.max(0.0),
                Length::Fixed(_) | Length::Fit => {
                    sizes[i] = prefs[i].main(axis);
                    used += sizes[i];
                }
            }
        }
        let rest = (avail_main - used).max(0.0);
        for (i, &c) in flow.iter().enumerate() {
            if let Some(Length::Fill(w)) = self.node(c).map(|n| n.layout.len(axis)) {
                sizes[i] = if weights > 0.0 {
                    rest * w.max(0.0) / weights
                } else {
                    0.0
                };
            }
        }
        let mut cursor = match axis {
            Axis::Horizontal => content.x,
            Axis::Vertical => content.y,
        };
        for (i, &c) in flow.iter().enumerate() {
            let cross_len = self
                .node(c)
                .map_or(Length::Fit, |n| n.layout.len(axis.other()));
            let cross = match cross_len {
                Length::Fill(_) => avail_cross,
                Length::Fixed(_) | Length::Fit => prefs[i].cross(axis).min(avail_cross),
            };
            let r = match axis {
                Axis::Horizontal => Rect::new(cursor, content.y, sizes[i], cross),
                Axis::Vertical => Rect::new(content.x, cursor, cross, sizes[i]),
            };
            self.place(c, r, text);
            cursor += sizes[i] + gap;
        }
        // Hidden flow children collapse to an empty rect.
        for &c in &children {
            let Some(cn) = self.node(c) else { continue };
            if cn.layout.hidden {
                self.place(c, Rect::new(content.x, content.y, 0.0, 0.0), text);
            } else if let Position::Absolute(r) = cn.layout.position {
                // A zero width or height means "fit the content".
                let s = self.scale;
                let (mut w, mut h) = (r.w * s, r.h * s);
                // Always measured so widgets refresh text metrics they cache
                // for painting, even when the rect is fixed.
                let max = Size::new(
                    if w > 0.0 { w } else { content.w },
                    if h > 0.0 { h } else { content.h },
                );
                let pref = self.preferred(c, max, text);
                if w <= 0.0 {
                    w = pref.w.min(content.w);
                }
                if h <= 0.0 {
                    h = pref.h.min(content.h);
                }
                let r = Rect::new(content.x + r.x * s, content.y + r.y * s, w, h);
                self.place(c, r, text);
            }
        }
    }

    // ---- paint ----

    /// Paint the whole tree into a display list.
    pub fn paint(&mut self) -> DisplayList {
        let mut list = DisplayList::default();
        self.paint_node(self.root, &mut list);
        self.needs_paint = false;
        list
    }

    fn paint_node(&self, id: NodeId, list: &mut DisplayList) {
        let Some(n) = self.node(id) else { return };
        if n.layout.hidden {
            return;
        }
        list.layers(&n.style, n.rect, self.scale);
        if n.layout.clip {
            list.push(DrawCmd::PushClip(n.rect));
        }
        if let Some(w) = &n.widget {
            let mut cx = PaintCx {
                id,
                rect: n.rect,
                content: n.content,
                scale: self.scale,
                style: &n.style,
                attrs: &n.attrs,
                focused: self.focus == Some(id),
                ui_font_size: self.ui_font_size,
                list,
            };
            w.paint(&mut cx);
        }
        // Flow children first, absolute (overlay) children on top.
        let (abs, flow): (Vec<NodeId>, Vec<NodeId>) = n.children.iter().partition(|&&c| {
            self.node(c)
                .is_some_and(|c| matches!(c.layout.position, Position::Absolute(_)))
        });
        for c in flow.into_iter().chain(abs) {
            self.paint_node(c, list);
        }
        if n.layout.clip {
            list.push(DrawCmd::PopClip);
        }
    }

    // ---- events ----

    /// The topmost visible node under `p`.
    pub fn hit_test(&self, p: Point) -> Option<NodeId> {
        self.hit(self.root, p)
    }

    fn hit(&self, id: NodeId, p: Point) -> Option<NodeId> {
        let n = self.node(id)?;
        if n.layout.hidden {
            return None;
        }
        // Overlays first (they are on top), then flow children back to front.
        let mut order: Vec<NodeId> = n
            .children
            .iter()
            .copied()
            .filter(|&c| {
                self.node(c)
                    .is_some_and(|c| matches!(c.layout.position, Position::Absolute(_)))
            })
            .collect();
        order.extend(n.children.iter().rev().copied().filter(|&c| {
            self.node(c)
                .is_some_and(|c| c.layout.position == Position::Flow)
        }));
        for c in order {
            if let Some(hit) = self.hit(c, p) {
                return Some(hit);
            }
        }
        n.rect.contains(p).then_some(id)
    }

    /// Dispatch an input event. Returns true if a widget handled it (the
    /// app should then not treat it as an editor key or click).
    pub fn dispatch(&mut self, ev: &Event) -> bool {
        match ev {
            Event::PointerMove(p) => {
                let target = self.capture.or_else(|| self.hit_test(*p));
                self.update_hover(self.hit_test(*p));
                target.is_some_and(|t| self.bubble(t, ev))
            }
            Event::PointerLeave => {
                self.update_hover(None);
                false
            }
            Event::PointerDown { pos, .. } => {
                let Some(target) = self.hit_test(*pos) else {
                    return false;
                };
                self.capture = Some(target);
                self.set_attr(target, "pressed", true);
                let focus = std::iter::once(target)
                    .chain(self.ancestors(target))
                    .find(|&a| self.is_focusable(a));
                if focus.is_some() {
                    self.set_focus(focus);
                }
                self.bubble(target, ev)
            }
            Event::PointerUp { pos, .. } => {
                let target = self.capture.take().or_else(|| self.hit_test(*pos));
                let Some(target) = target else { return false };
                self.set_attr(target, "pressed", false);
                self.bubble(target, ev)
            }
            Event::Scroll { pos, .. } => self.hit_test(*pos).is_some_and(|t| self.bubble(t, ev)),
            Event::Key(k) => {
                let handled = self.focus.is_some_and(|f| self.bubble(f, ev));
                if !handled
                    && k.code == KeyCode::Tab
                    && !k.mods.ctrl
                    && !k.mods.super_
                    && self.focus.is_some()
                {
                    self.focus_next(!k.mods.shift);
                    return true;
                }
                handled
            }
            Event::Text(_) => self.focus.is_some_and(|f| self.bubble(f, ev)),
            Event::FocusIn | Event::FocusOut | Event::Child { .. } => false,
        }
    }

    fn update_hover(&mut self, target: Option<NodeId>) {
        if target == self.hover {
            return;
        }
        let old: Vec<NodeId> = self
            .hover
            .into_iter()
            .flat_map(|h| {
                std::iter::once(h)
                    .chain(self.ancestors(h))
                    .collect::<Vec<_>>()
            })
            .collect();
        let new: Vec<NodeId> = target
            .into_iter()
            .flat_map(|h| {
                std::iter::once(h)
                    .chain(self.ancestors(h))
                    .collect::<Vec<_>>()
            })
            .collect();
        let left: Vec<NodeId> = old.iter().copied().filter(|i| !new.contains(i)).collect();
        for id in &left {
            self.set_attr(*id, "hover", false);
        }
        for id in &new {
            self.set_attr(*id, "hover", true);
        }
        self.hover = target;
        // Tell every node the pointer is no longer over it (not bubbled).
        for id in left {
            self.deliver(id, id, &Event::PointerLeave);
        }
    }

    /// Deliver to `target`, then its ancestors, until one handles it.
    fn bubble(&mut self, target: NodeId, ev: &Event) -> bool {
        let chain: Vec<NodeId> = std::iter::once(target)
            .chain(self.ancestors(target))
            .collect();
        chain.into_iter().any(|id| self.deliver(id, target, ev))
    }

    fn deliver(&mut self, id: NodeId, target: NodeId, ev: &Event) -> bool {
        let scale = self.scale;
        let Some(n) = self.node_mut(id) else {
            return false;
        };
        let Some(mut widget) = n.widget.take() else {
            return false;
        };
        let attrs = n.attrs.clone();
        let style = n.style.clone();
        let (rect, content) = (n.rect, n.content);
        let ui_font_size = self.ui_font_size;
        let mut cx = EventCx {
            id,
            target,
            rect,
            content,
            scale,
            attrs: &attrs,
            style: &style,
            ui_font_size,
            requests: Vec::new(),
        };
        let handled = widget.event(&mut cx, ev) == Handled::Yes;
        let requests = std::mem::take(&mut cx.requests);
        if let Some(n) = self.node_mut(id) {
            n.widget = Some(widget);
        }
        for r in requests {
            match r {
                Request::Emit(command, args) => self.actions.push(Action {
                    source: id,
                    command,
                    args,
                }),
                Request::Notify(name, args) => {
                    if let Some(parent) = self.parent(id) {
                        let ev = Event::Child {
                            source: id,
                            name,
                            args,
                        };
                        self.bubble(parent, &ev);
                    }
                }
                Request::Attr(node, name, on) => self.set_attr(node, &name, on),
                Request::Focus(node) => self.set_focus(Some(node)),
                Request::Layout => self.needs_layout = true,
                Request::Paint => self.needs_paint = true,
            }
        }
        handled
    }

    /// Queue an action as if `source` had emitted it, for widget logic that
    /// runs outside event handling (e.g. after the app changed a widget).
    pub fn emit(&mut self, source: NodeId, command: impl Into<String>, args: Value) {
        self.actions.push(Action {
            source,
            command: command.into(),
            args,
        });
    }

    /// The current scale factor (physical pixels per logical pixel).
    pub fn scale(&self) -> f32 {
        self.scale
    }

    /// Focusable nodes in tree order.
    pub fn focus_order(&self) -> Vec<NodeId> {
        let mut out = Vec::new();
        let mut stack = vec![self.root];
        while let Some(id) = stack.pop() {
            let Some(n) = self.node(id) else { continue };
            if n.layout.hidden {
                continue;
            }
            if self.is_focusable(id) {
                out.push(id);
            }
            stack.extend(n.children.iter().rev().copied());
        }
        out
    }

    /// Move focus to the next (or previous) focusable node, wrapping.
    pub fn focus_next(&mut self, forward: bool) {
        let order = self.focus_order();
        if order.is_empty() {
            return;
        }
        let pos = self.focus.and_then(|f| order.iter().position(|&o| o == f));
        let next = match (pos, forward) {
            (None, true) => 0,
            (None, false) => order.len() - 1,
            (Some(i), true) => (i + 1) % order.len(),
            (Some(i), false) => (i + order.len() - 1) % order.len(),
        };
        self.set_focus(Some(order[next]));
    }
}

fn text_style(style: &ElementStyle, scale: f32, ui_font_size: f32) -> TextStyle {
    TextStyle {
        color: style.fg.unwrap_or(hl_style::Rgba::WHITE),
        size_px: style.font_size.unwrap_or(ui_font_size) * scale,
        family: style.font_face.clone(),
        bold: style.font_bold,
        italic: style.font_italic,
    }
}

macro_rules! opaque_debug {
    ($($t:ident),*) => {$(
        impl fmt::Debug for $t<'_> {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.debug_struct(stringify!($t)).finish_non_exhaustive()
            }
        }
    )*};
}
opaque_debug!(MeasureCx, PaintCx, EventCx, LayoutEnv);
