//! The drag ghost: a small borderless window showing the dragged tab that
//! follows the pointer while a tab is dragged outside its tab strip, also
//! across other windows and over the desktop (Sublime shows the same).
//!
//! A window cannot draw outside itself, so the ghost is its own top-level
//! window: undecorated, transparent, always on top, never focused, and
//! invisible to the mouse (`set_cursor_hittest(false)`), so the pointer
//! events and the drop still go to the real windows underneath. It is
//! created once on the first drag and then only moved, shown and hidden.
//!
//! What it draws is decided by the pure [`ghost_size`] / [`ghost_list`]
//! functions (unit tested); [`Ghost`] is the thin winit / wgpu shell.

use std::sync::Arc;

use hl_render::UiRenderer;
use hl_style::{Rgba, ViewColors};
use hl_ui::{DisplayList, DrawCmd, Point, Rect, TextMeasure, TextStyle};
use winit::dpi::{LogicalPosition, LogicalSize};
use winit::event_loop::ActiveEventLoop;
use winit::window::{Window, WindowId, WindowLevel};

use crate::app_event;

/// Height of the ghost (logical px).
const HEIGHT: f64 = 30.0;
/// Horizontal padding around the title (logical px).
const PAD_X: f64 = 14.0;
/// Width reserved for the unsaved-changes dot (logical px).
const DOT_W: f64 = 16.0;
/// Width limits (logical px).
const MIN_W: f64 = 90.0;
const MAX_W: f64 = 320.0;
/// UI font size of the title (logical pt).
const FONT: f32 = 13.0;
/// Where the pointer sits inside the ghost (logical px from its top-left):
/// slightly into the tab, vertically centred, like grabbing a real tab.
pub const GRAB: (f64, f64) = (22.0, HEIGHT / 2.0);

/// What the ghost shows.
#[derive(Clone, Debug, PartialEq)]
pub struct GhostContent {
    /// The tab title.
    pub title: String,
    /// The document has unsaved changes (a dot is drawn).
    pub dirty: bool,
    /// Fill colour.
    pub bg: Rgba,
    /// Text colour.
    pub fg: Rgba,
    /// Border colour.
    pub border: Rgba,
}

impl GhostContent {
    /// The ghost of a tab titled `title`, coloured after the colour scheme.
    pub fn new(title: String, dirty: bool, colors: &ViewColors) -> Self {
        // A slightly raised, slightly translucent tab.
        let bg = colors
            .foreground
            .with_alpha(28)
            .over(colors.background)
            .with_alpha(235);
        let border = colors.caret.unwrap_or(colors.foreground).with_alpha(200);
        Self {
            title,
            dirty,
            bg,
            fg: colors.foreground,
            border,
        }
    }
}

/// The ghost's size (logical px) for a title `title_w` logical px wide.
pub fn ghost_size(title_w: f64, dirty: bool) -> (f64, f64) {
    let dot = if dirty { DOT_W } else { 0.0 };
    let w = (title_w + 2.0 * PAD_X + dot).clamp(MIN_W, MAX_W);
    (w.ceil(), HEIGHT)
}

/// The ghost's top-left on screen (logical px) for the pointer at `p`.
pub fn ghost_origin(p: (f64, f64)) -> (f64, f64) {
    (p.0 - GRAB.0, p.1 - GRAB.1)
}

/// The title's text style at `scale`.
fn title_style(c: &GhostContent, scale: f32) -> TextStyle {
    TextStyle {
        color: c.fg,
        size_px: FONT * scale,
        family: None,
        bold: false,
        italic: false,
    }
}

/// The title as shown: shortened with "…" to fit `max_w` physical px.
fn fit_title(c: &GhostContent, scale: f32, max_w: f32, text: &mut dyn TextMeasure) -> String {
    let style = title_style(c, scale);
    if text.measure(&c.title, &style).w <= max_w {
        return c.title.clone();
    }
    let chars: Vec<char> = c.title.chars().collect();
    let mut n = chars.len();
    while n > 0 {
        let s: String = chars[..n].iter().collect::<String>() + "…";
        if text.measure(&s, &style).w <= max_w {
            return s;
        }
        n -= 1;
    }
    "…".into()
}

/// The ghost's logical size for `c`, measuring with `text` at `scale`.
pub fn measure(c: &GhostContent, scale: f32, text: &mut dyn TextMeasure) -> (f64, f64) {
    let w = text.measure(&c.title, &title_style(c, scale)).w / scale;
    ghost_size(f64::from(w), c.dirty)
}

/// What to draw into a ghost of `size_px` physical pixels.
pub fn ghost_list(
    c: &GhostContent,
    size_px: (u32, u32),
    scale: f32,
    text: &mut dyn TextMeasure,
) -> DisplayList {
    let (w, h) = (size_px.0 as f32, size_px.1 as f32);
    let radius = 6.0 * scale;
    let mut list = DisplayList::default();
    // A 1px border: the border colour, then the fill inset by one pixel.
    list.push(DrawCmd::Rect {
        rect: Rect::new(0.0, 0.0, w, h),
        color: c.border,
        radius,
    });
    let b = scale.max(1.0);
    list.push(DrawCmd::Rect {
        rect: Rect::new(b, b, w - 2.0 * b, h - 2.0 * b),
        color: c.bg,
        radius: (radius - b).max(0.0),
    });
    let pad = PAD_X as f32 * scale;
    let dot = if c.dirty { DOT_W as f32 * scale } else { 0.0 };
    let style = title_style(c, scale);
    let title = fit_title(c, scale, (w - 2.0 * pad - dot).max(0.0), text);
    let th = text.measure(&title, &style).h;
    list.text(
        Point::new(pad, ((h - th) / 2.0).round()),
        title,
        style.clone(),
    );
    if c.dirty {
        let d = 7.0 * scale;
        list.push(DrawCmd::Rect {
            rect: Rect::new(w - pad - d, (h - d) / 2.0, d, d),
            color: c.fg.with_alpha(200),
            radius: d / 2.0,
        });
    }
    list
}

/// The ghost window and its GPU state.
pub struct Ghost {
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    /// Consecutive frames without a surface texture.
    surface_failures: u32,
    device: wgpu::Device,
    queue: wgpu::Queue,
    ui: UiRenderer,
    content: Option<GhostContent>,
    shown: bool,
    // Declared last so the window outlives the surface during drop.
    window: Arc<Window>,
}

impl std::fmt::Debug for Ghost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ghost")
            .field("shown", &self.shown)
            .finish_non_exhaustive()
    }
}

impl Ghost {
    /// Creates the (hidden) ghost window. `None` if the platform refuses.
    pub fn new(el: &ActiveEventLoop) -> Option<Ghost> {
        let attrs = Window::default_attributes()
            .with_title("")
            .with_decorations(false)
            .with_transparent(true)
            .with_resizable(false)
            .with_visible(false)
            .with_active(false)
            .with_window_level(WindowLevel::AlwaysOnTop)
            .with_inner_size(LogicalSize::new(MIN_W, HEIGHT));
        let window = match el.create_window(attrs) {
            Ok(w) => Arc::new(w),
            Err(e) => {
                app_event::log(&format!("drag ghost window: {e}"));
                return None;
            }
        };
        // Pointer events go through to the windows underneath.
        if let Err(e) = window.set_cursor_hittest(false) {
            app_event::log(&format!("drag ghost hit-test: {e}"));
        }
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_with_display_handle(
            Box::new(el.owned_display_handle()),
        ));
        let surface = instance.create_surface(window.clone()).ok()?;
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            compatible_surface: Some(&surface),
            ..Default::default()
        }))
        .ok()?;
        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).ok()?;
        let size = window.inner_size();
        let mut config =
            surface.get_default_config(&adapter, size.width.max(1), size.height.max(1))?;
        // Transparent corners need a compositing mode with alpha.
        let caps = surface.get_capabilities(&adapter);
        if let Some(mode) = [
            wgpu::CompositeAlphaMode::PostMultiplied,
            wgpu::CompositeAlphaMode::PreMultiplied,
        ]
        .into_iter()
        .find(|m| caps.alpha_modes.contains(m))
        {
            config.alpha_mode = mode;
        }
        surface.configure(&device, &config);
        let mut ui = UiRenderer::new(&device, &queue, config.format);
        ui.set_texture_loader(Some(crate::theme::texture_loader()));
        Some(Ghost {
            surface,
            config,
            surface_failures: 0,
            device,
            queue,
            ui,
            content: None,
            shown: false,
            window,
        })
    }

    /// The ghost window's id (its redraw requests are routed here).
    pub fn id(&self) -> WindowId {
        self.window.id()
    }

    /// Shows `content` with the pointer at the logical screen point `p`.
    pub fn show(&mut self, content: GhostContent, p: (f64, f64)) {
        if self.content.as_ref() != Some(&content) {
            let scale = self.window.scale_factor() as f32;
            let (w, h) = measure(&content, scale, &mut self.ui);
            let _ = self.window.request_inner_size(LogicalSize::new(w, h));
            self.content = Some(content);
            self.resize_surface();
            self.render();
        }
        let (x, y) = ghost_origin(p);
        self.window.set_outer_position(LogicalPosition::new(x, y));
        if !self.shown {
            // Not `set_visible(true)`: on macOS that makes the ghost the key
            // window, the source window loses focus and the drag ends.
            if !hl_macos::order_front_without_focus(&*self.window) {
                self.window.set_visible(true);
            }
            self.shown = true;
            self.render();
        }
    }

    /// Hides the ghost (kept for the next drag).
    pub fn hide(&mut self) {
        if self.shown {
            self.window.set_visible(false);
            self.shown = false;
        }
        self.content = None;
    }

    fn resize_surface(&mut self) {
        let size = self.window.inner_size();
        if size.width != self.config.width || size.height != self.config.height {
            self.config.width = size.width.max(1);
            self.config.height = size.height.max(1);
            self.surface.configure(&self.device, &self.config);
        }
    }

    /// Draws the current content (on redraw requests and content changes).
    pub fn render(&mut self) {
        let Some(content) = self.content.clone() else {
            return;
        };
        self.resize_surface();
        let scale = self.window.scale_factor() as f32;
        let size = (self.config.width, self.config.height);
        let list = ghost_list(&content, size, scale, &mut self.ui);
        self.ui.prepare(&self.device, &self.queue, &list, size);
        let tex = match crate::surface::acquire(
            &self.surface,
            &self.device,
            &self.config,
            &mut self.surface_failures,
        ) {
            crate::surface::Acquired::Frame(t) => t,
            // The ghost follows the mouse, which redraws it anyway; only a
            // reconfigured surface is tried again at once.
            crate::surface::Acquired::Skip { retry } => {
                if retry.is_some_and(|d| d.is_zero()) {
                    self.window.request_redraw();
                }
                return;
            }
        };
        let view = tex.texture.create_view(&Default::default());
        let mut enc = self.device.create_command_encoder(&Default::default());
        {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("drag ghost"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            self.ui.render(&mut pass);
        }
        self.queue.submit(Some(enc.finish()));
        self.queue.present(tex);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hl_ui::MonoMeasure;

    fn content(title: &str, dirty: bool) -> GhostContent {
        GhostContent::new(title.into(), dirty, &ViewColors::default())
    }

    #[test]
    fn size_fits_the_title_within_limits() {
        assert_eq!(ghost_size(10.0, false), (MIN_W, HEIGHT));
        assert_eq!(ghost_size(100.0, false), (128.0, HEIGHT));
        assert_eq!(ghost_size(100.0, true), (144.0, HEIGHT));
        assert_eq!(ghost_size(1000.0, true), (MAX_W, HEIGHT));
    }

    #[test]
    fn pointer_sits_inside_the_ghost() {
        let (x, y) = ghost_origin((500.0, 300.0));
        assert_eq!((x, y), (500.0 - GRAB.0, 300.0 - GRAB.1));
        assert!(GRAB.0 > 0.0 && GRAB.0 < MIN_W && GRAB.1 > 0.0 && GRAB.1 < HEIGHT);
    }

    #[test]
    fn list_draws_border_fill_title_and_dirty_dot() {
        let c = content("main.rs", true);
        let (w, h) = measure(&c, 2.0, &mut MonoMeasure);
        let size = ((w * 2.0) as u32, (h * 2.0) as u32);
        let list = ghost_list(&c, size, 2.0, &mut MonoMeasure);
        let rects = list
            .cmds
            .iter()
            .filter(|c| matches!(c, DrawCmd::Rect { .. }))
            .count();
        assert_eq!(rects, 3, "border, fill, dirty dot");
        assert!(
            list.cmds
                .iter()
                .any(|cmd| matches!(cmd, DrawCmd::Text { text, .. } if text == "main.rs"))
        );
        let clean = ghost_list(&content("main.rs", false), size, 2.0, &mut MonoMeasure);
        let clean_rects = clean
            .cmds
            .iter()
            .filter(|c| matches!(c, DrawCmd::Rect { .. }))
            .count();
        assert_eq!(clean_rects, 2, "no dot when clean");
    }

    #[test]
    fn long_titles_are_shortened_to_fit() {
        let c = content(&"x".repeat(200), false);
        let (w, h) = measure(&c, 1.0, &mut MonoMeasure);
        assert_eq!(w, MAX_W);
        let list = ghost_list(&c, (w as u32, h as u32), 1.0, &mut MonoMeasure);
        let shown = list
            .cmds
            .iter()
            .find_map(|c| match c {
                DrawCmd::Text { text, .. } => Some(text.clone()),
                _ => None,
            })
            .unwrap();
        assert!(
            shown.ends_with('…') && shown.chars().count() < 200,
            "{shown}"
        );
        let style = title_style(&c, 1.0);
        assert!(MonoMeasure.measure(&shown, &style).w <= (MAX_W - 2.0 * PAD_X) as f32);
    }

    #[test]
    fn ghost_follows_the_colour_scheme() {
        let colors = ViewColors {
            background: Rgba::rgb(250, 250, 250),
            foreground: Rgba::rgb(20, 20, 20),
            ..ViewColors::default()
        };
        let c = GhostContent::new("a".into(), false, &colors);
        assert_eq!(c.fg, colors.foreground);
        assert!(c.bg.r > 200, "light scheme, light ghost: {:?}", c.bg);
    }
}

/// Writes the ghost to `$HL_GHOST_OUT` (a PNG path) through the headless
/// renderer, for eyeballing: `HL_GHOST_OUT=/tmp/g.png cargo test -p
/// hyperlime ghost_snapshot -- --ignored`.
#[cfg(test)]
#[test]
#[ignore = "writes a PNG for manual inspection"]
fn ghost_snapshot() {
    let Ok(out) = std::env::var("HL_GHOST_OUT") else {
        return;
    };
    let Some(mut h) = hl_render::headless::HeadlessUi::new() else {
        eprintln!("no GPU adapter");
        return;
    };
    let scale = 2.0;
    let colors = ViewColors::default();
    let c = GhostContent::new("highlight_worker.rs".into(), true, &colors);
    let (w, hh) = measure(&c, scale, h.ui());
    let size = ((w * 2.0) as u32, (hh * 2.0) as u32);
    let list = ghost_list(&c, size, scale, h.ui());
    // Over the editor background, like on screen.
    let img = h.render(&list, size, colors.background);
    let file = std::fs::File::create(out).unwrap();
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), img.width, img.height);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header()
        .unwrap()
        .write_image_data(&img.data)
        .unwrap();
}
