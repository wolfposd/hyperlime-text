//! The winit application: window, wgpu surface, input handling.
//!
//! IME: `set_ime_allowed(true)`; `Ime::Commit` inserts text and the IME
//! candidate window follows the caret. The pre-edit (marked) text is drawn
//! inline at every caret (see [`Preedit`]) and cleared on commit, an empty
//! pre-edit, `Ime::Disabled`, focus loss and mouse clicks.
//!
//! Drag selection: while the left button is held with the pointer outside the
//! text area, a `ControlFlow::WaitUntil` timer keeps scrolling and extending
//! the selection (see [`crate::mouse::autoscroll_delta`]).

use std::io::Cursor;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use hl_render::{FontConfig, TextViewFrame, TextViewRenderer};
use hl_selection::Selection;
use hl_style::ViewColors;
use hl_text::Region;
use hl_view::CommandResult;
use serde_json::{Value, json};
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
use winit::event::{ElementState, Ime, KeyEvent, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key as WKey, ModifiersState, NamedKey};
use winit::platform::modifier_supplement::KeyEventExtModifierSupplement;
use winit::window::{CursorIcon, Icon, Window, WindowId};

use crate::app_event::{self, AppEvent};
use crate::document::Document;
use crate::frame::{self, Preedit};
use crate::highlight_worker::HighlightsReady;
use crate::keymap::{self, Action, Key, Keymap, Lookup, Platform};
use crate::mouse::{
    AUTOSCROLL_TICK, ClickTracker, Drag, Granularity, autoscroll_delta, overshoot, unit_at,
};
use crate::wrap::RendererLayout;

static ICON_PNG: &[u8] = include_bytes!("../../../assets/icons/hyperlime-256.png");

/// Decode the embedded window icon.
fn window_icon() -> Option<Icon> {
    let mut reader = png::Decoder::new(Cursor::new(ICON_PNG)).read_info().ok()?;
    let mut buf = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buf).ok()?;
    if info.color_type != png::ColorType::Rgba || info.bit_depth != png::BitDepth::Eight {
        return None;
    }
    buf.truncate(info.buffer_size());
    Icon::from_rgba(buf, info.width, info.height).ok()
}

struct Gfx {
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    device: wgpu::Device,
    queue: wgpu::Queue,
    renderer: TextViewRenderer,
    // Declared last so the window outlives the surface during drop.
    window: Arc<Window>,
}

struct App {
    doc: Document,
    font: FontConfig,
    colors: ViewColors,
    scroll: (f32, f32),
    keymap: Keymap,
    modifiers: ModifiersState,
    mouse_pos: (f32, f32),
    clicks: ClickTracker,
    drag: Option<Drag>,
    /// Time of the last auto-scroll step while dragging outside the text.
    autoscroll_last: Option<Instant>,
    clipboard: Option<arboard::Clipboard>,
    frame: Option<TextViewFrame>,
    follow: bool,
    last_title: String,
    last_ime: Option<(i32, i32)>,
    gfx: Option<Gfx>,
    proxy: EventLoopProxy<AppEvent>,
}

/// Run the editor on `doc`.
pub fn run(doc: Document) {
    let el = EventLoop::<AppEvent>::with_user_event()
        .build()
        .expect("event loop");
    el.set_control_flow(ControlFlow::Wait);
    let proxy = el.create_proxy();
    wake_on_highlights(&doc, &proxy);
    // Must be registered before the loop starts: the launch-time open event
    // arrives early.
    let open_proxy = el.create_proxy();
    hl_macos::install_open_files_handler(move |paths| {
        let _ = open_proxy.send_event(AppEvent::OpenFiles(paths));
    });
    let colors = doc.colors();
    let mut app = App {
        doc,
        font: FontConfig::default(),
        colors,
        scroll: (0.0, 0.0),
        keymap: Keymap::new(Platform::current()),
        modifiers: ModifiersState::empty(),
        mouse_pos: (0.0, 0.0),
        clicks: ClickTracker::default(),
        drag: None,
        autoscroll_last: None,
        clipboard: arboard::Clipboard::new().ok(),
        frame: None,
        follow: false,
        last_title: String::new(),
        last_ime: None,
        gfx: None,
        proxy,
    };
    el.run_app(&mut app).expect("run");
}

fn wake_on_highlights(doc: &Document, proxy: &EventLoopProxy<AppEvent>) {
    let proxy = proxy.clone();
    doc.set_highlight_wake(move || {
        let _ = proxy.send_event(HighlightsReady.into());
    });
}

fn convert_key(k: &WKey) -> Option<Key> {
    Some(match k {
        WKey::Named(n) => match n {
            NamedKey::ArrowLeft => Key::Left,
            NamedKey::ArrowRight => Key::Right,
            NamedKey::ArrowUp => Key::Up,
            NamedKey::ArrowDown => Key::Down,
            NamedKey::Home => Key::Home,
            NamedKey::End => Key::End,
            NamedKey::PageUp => Key::PageUp,
            NamedKey::PageDown => Key::PageDown,
            NamedKey::Backspace => Key::Backspace,
            NamedKey::Delete => Key::Delete,
            NamedKey::Enter => Key::Enter,
            NamedKey::Tab => Key::Tab,
            NamedKey::Escape => Key::Escape,
            NamedKey::Space => Key::Char(' '),
            _ => return None,
        },
        WKey::Character(s) => {
            let mut it = s.chars();
            let c = it.next()?;
            if it.next().is_some() {
                return None;
            }
            Key::Char(c.to_lowercase().next().unwrap_or(c))
        }
        _ => return None,
    })
}

impl App {
    fn mods(&self) -> keymap::Mods {
        let m = self.modifiers;
        let mut r = 0;
        if m.shift_key() {
            r |= keymap::S;
        }
        if m.alt_key() {
            r |= keymap::A;
        }
        if m.control_key() {
            r |= keymap::C;
        }
        if m.super_key() {
            r |= keymap::M;
        }
        r
    }

    fn primary_held(&self) -> bool {
        match self.keymap.platform() {
            Platform::Mac => self.modifiers.super_key(),
            Platform::Other => self.modifiers.control_key(),
        }
    }

    fn request_redraw(&self) {
        if let Some(g) = &self.gfx {
            g.window.request_redraw();
        }
    }

    fn invalidate(&mut self) {
        self.frame = None;
        self.request_redraw();
    }

    /// Lay out the frame now (if stale).
    fn ensure_frame(&mut self) {
        if self.frame.is_some() {
            return;
        }
        let Some(g) = self.gfx.as_mut() else { return };
        let size = (g.config.width, g.config.height);
        let scale = g.window.scale_factor() as f32;
        let follow = std::mem::take(&mut self.follow);
        self.frame = Some(self.doc.layout(
            size,
            scale,
            &self.font,
            &self.colors,
            &mut self.scroll,
            follow,
            &mut g.renderer,
        ));
    }

    fn exec(&mut self, name: &str, args: Value) {
        let wrap = self.doc.view().settings().word_wrap;
        let res = match self.gfx.as_mut() {
            // Word wrap: motion needs the real row layout.
            Some(g) if wrap => {
                let size = (g.config.width, g.config.height);
                let scale = g.window.scale_factor() as f32;
                let lines = self.doc.view().buffer().line_count();
                let cols = self.doc.view().settings().wrap_width;
                let mut layout =
                    RendererLayout::new(&mut g.renderer, &self.font, size, scale, lines, cols);
                self.doc.run_command_with_layout(name, &args, &mut layout)
            }
            _ => self.doc.run_command(name, &args),
        };
        match res {
            CommandResult::Clipboard(t) => {
                if let Some(c) = self.clipboard.as_mut() {
                    let _ = c.set_text(t);
                }
            }
            CommandResult::Error(e) => eprintln!("hyperlime: {name}: {e}"),
            CommandResult::Unknown => eprintln!("hyperlime: unknown command {name}"),
            CommandResult::Handled => {}
        }
        self.follow = true;
        self.invalidate();
    }

    fn insert_text(&mut self, text: &str) {
        self.exec("insert", json!({ "characters": text }));
    }

    fn save(&mut self) -> bool {
        let res = if self.doc.path().is_some() {
            self.doc.save()
        } else {
            let Some(p) = rfd::FileDialog::new()
                .set_file_name("untitled.txt")
                .save_file()
            else {
                return false;
            };
            self.doc.save_as(&p)
        };
        match res {
            Ok(()) => {
                self.invalidate();
                true
            }
            Err(e) => {
                rfd::MessageDialog::new()
                    .set_level(rfd::MessageLevel::Error)
                    .set_title("Save failed")
                    .set_description(e.to_string())
                    .show();
                false
            }
        }
    }

    /// True when it is fine to close (clean, saved, or discarded).
    fn confirm_close(&mut self) -> bool {
        if !self.doc.view().is_dirty() {
            return true;
        }
        let r = rfd::MessageDialog::new()
            .set_level(rfd::MessageLevel::Warning)
            .set_title("Hyperlime")
            .set_description(format!("Save changes to {}?", self.doc.name()))
            .set_buttons(rfd::MessageButtons::YesNoCancelCustom(
                "Save".into(),
                "Don't Save".into(),
                "Cancel".into(),
            ))
            .show();
        match r {
            rfd::MessageDialogResult::Custom(s) if s == "Save" => self.save(),
            rfd::MessageDialogResult::Yes => self.save(),
            rfd::MessageDialogResult::Custom(s) if s == "Don't Save" => true,
            rfd::MessageDialogResult::No => true,
            _ => false,
        }
    }

    /// The OS asked us to open `paths`. Single-window for now: only the first
    /// is opened, replacing the current document (after the dirty prompt if
    /// it has a path or unsaved edits).
    fn open_files(&mut self, paths: Vec<PathBuf>) {
        app_event::log(&format!("open-files event: {paths:?}"));
        let Some(path) = paths.first() else { return };
        if paths.len() > 1 {
            app_event::log(&format!(
                "ignoring {} extra file(s); multi-window is not implemented",
                paths.len() - 1
            ));
        }
        let untitled_clean = self.doc.path().is_none() && !self.doc.view().is_dirty();
        if !untitled_clean && !self.confirm_close() {
            return;
        }
        match self.doc.open_like(path) {
            Ok(doc) => {
                app_event::log(&format!("opened {}", path.display()));
                wake_on_highlights(&doc, &self.proxy);
                self.colors = doc.colors();
                self.doc = doc;
                self.scroll = (0.0, 0.0);
                self.follow = true;
                self.drag = None;
                self.invalidate();
            }
            Err(e) => {
                rfd::MessageDialog::new()
                    .set_level(rfd::MessageLevel::Error)
                    .set_title("Open failed")
                    .set_description(format!("{}: {e}", path.display()))
                    .show();
            }
        }
    }

    fn change_font(&mut self, size: f32) {
        self.font.size_pt = size.clamp(6.0, 72.0);
        self.invalidate();
    }

    fn run_action(&mut self, el: &ActiveEventLoop, a: Action) {
        match a {
            Action::Command(name, _) => self.exec(name, a.args()),
            Action::TabOrIndent => {
                if self.doc.selection_spans_lines() {
                    self.exec("indent", Value::Null);
                } else {
                    self.insert_text("\t");
                }
            }
            Action::Save => {
                self.save();
            }
            Action::Close | Action::Quit => {
                if self.confirm_close() {
                    el.exit();
                }
            }
            Action::Copy => self.exec("copy", Value::Null),
            Action::Cut => self.exec("cut", Value::Null),
            Action::Paste => {
                let t = self
                    .clipboard
                    .as_mut()
                    .and_then(|c| c.get_text().ok())
                    .unwrap_or_default();
                self.exec("paste", json!({ "text": t }));
            }
            Action::FontLarger => self.change_font(self.font.size_pt + 1.0),
            Action::FontSmaller => self.change_font(self.font.size_pt - 1.0),
            Action::FontReset => self.change_font(FontConfig::default().size_pt),
            Action::ChordStart => {}
        }
    }

    fn handle_key(&mut self, el: &ActiveEventLoop, ev: &KeyEvent) {
        let mods = self.mods();
        // With Alt held the logical key may be a composed character (Option+W
        // gives a different glyph on macOS): bind on the unmodified key.
        let logical = if mods & keymap::A != 0 {
            ev.key_without_modifiers()
        } else {
            ev.logical_key.clone()
        };
        let Some(key) = convert_key(&logical) else {
            return;
        };
        match self.keymap.lookup(key, mods) {
            Lookup::Action(a) => self.run_action(el, a),
            Lookup::Pending => {}
            Lookup::Miss => {
                if let Some(t) = ev
                    .text
                    .as_deref()
                    .and_then(|t| self.keymap.insertable_text(mods, t))
                {
                    let t = t.to_string();
                    self.insert_text(&t);
                }
            }
        }
    }

    /// Buffer position under a view-space point.
    fn point_at(&mut self, x: f32, y: f32) -> Option<usize> {
        self.ensure_frame();
        let frame = self.frame.as_ref()?;
        let g = self.gfx.as_mut()?;
        let y = y.clamp(0.0, frame.size_px.1 as f32 - 1.0);
        let buf = self.doc.view().buffer();
        Some(match g.renderer.hit_test(frame, x, y) {
            Some((i, col)) => buf.line_region(frame.lines[i].number).a + col,
            None => buf.len(),
        })
    }

    fn set_regions(&mut self, regions: Vec<Region>) {
        self.doc
            .view_mut()
            .set_selection(Selection::from_regions(regions));
        self.invalidate();
    }

    /// Show (or clear) the IME composition text.
    fn set_preedit(&mut self, preedit: Option<Preedit>) {
        if self.doc.has_preedit() == preedit.is_some() && preedit.is_none() {
            return;
        }
        self.doc.set_preedit(preedit);
        self.follow = true;
        self.last_ime = None;
        self.invalidate();
    }

    /// Stop any drag selection (button released or focus lost).
    fn end_drag(&mut self) {
        self.drag = None;
        self.autoscroll_last = None;
    }

    /// Physical width of the gutter.
    fn gutter_width(&mut self) -> f32 {
        self.ensure_frame();
        match (self.frame.as_ref(), self.gfx.as_mut()) {
            (Some(f), Some(g)) => g.renderer.gutter_width_px(f),
            _ => 0.0,
        }
    }

    /// `(dx, dy)`: how far the pointer is outside the text area (physical
    /// px; horizontal only without word wrap, as wrapped text never scrolls
    /// sideways).
    fn pointer_overshoot(&mut self) -> (f32, f32) {
        let gutter = self.gutter_width();
        let Some(g) = self.gfx.as_ref() else {
            return (0.0, 0.0);
        };
        let (w, h) = (g.config.width as f32, g.config.height as f32);
        let (x, y) = self.mouse_pos;
        let dx = if self.doc.view().settings().word_wrap {
            0.0
        } else {
            overshoot(x, gutter, w)
        };
        (dx, overshoot(y, 0.0, h))
    }

    /// One auto-scroll step: scroll towards the pointer and extend the
    /// selection to the position now under it.
    fn autoscroll_step(&mut self, dt: Duration) {
        let (dx, dy) = self.pointer_overshoot();
        let Some(g) = self.gfx.as_ref() else { return };
        let scale = g.window.scale_factor() as f32;
        let (sx, sy) = (
            autoscroll_delta(dx, scale, dt),
            autoscroll_delta(dy, scale, dt),
        );
        if sx == 0.0 && sy == 0.0 {
            return;
        }
        self.scroll_by(-sx, -sy);
        self.mouse_drag();
    }

    fn mouse_down(&mut self) {
        // Clicking commits the composition in native editors; here it is
        // dropped (the IME resends what it still wants), so hit-testing
        // never sees spliced text.
        self.set_preedit(None);
        let (x, y) = self.mouse_pos;
        let Some(p) = self.point_at(x, y) else { return };
        let count = self.clicks.register(Instant::now(), (x, y));
        let gran = Granularity::for_count(count);
        let view = self.doc.view();
        let seps = view.settings().word_separators.clone();
        let existing: Vec<Region> = view.selection().iter().collect();
        let shift = self.modifiers.shift_key();
        let drag = if self.primary_held() {
            Drag {
                base: existing,
                anchor: unit_at(view.buffer(), &seps, gran, p),
                gran,
            }
        } else if shift && count == 1 && !existing.is_empty() {
            let mut base = existing;
            let last = base.pop().expect("non-empty");
            Drag {
                base,
                anchor: Region::point(last.a),
                gran,
            }
        } else {
            Drag {
                base: Vec::new(),
                anchor: unit_at(view.buffer(), &seps, gran, p),
                gran,
            }
        };
        let regions = drag.regions_at(view.buffer(), &seps, p);
        self.drag = Some(drag);
        self.set_regions(regions);
    }

    fn mouse_drag(&mut self) {
        let Some(drag) = self.drag.clone() else {
            return;
        };
        let (x, y) = self.mouse_pos;
        // Outside the text area the pointer maps to the nearest visible edge
        // (the vertical clamp is in `point_at`).
        let gutter = self.gutter_width();
        let w = self.gfx.as_ref().map_or(0.0, |g| g.config.width as f32);
        let x = x.clamp(gutter, (w - 1.0).max(gutter));
        let Some(p) = self.point_at(x, y) else { return };
        let view = self.doc.view();
        let regions = drag.regions_at(view.buffer(), &view.settings().word_separators, p);
        if regions != view.selection().iter().collect::<Vec<_>>() {
            self.set_regions(regions);
        }
    }

    fn scroll_by(&mut self, dx: f32, dy: f32) {
        self.scroll.0 -= dx;
        self.scroll.1 -= dy;
        // Vertical clamping and horizontal clamping happen in layout.
        self.invalidate();
    }

    fn update_ime_area(&mut self) {
        let (Some(g), Some(frame)) = (self.gfx.as_mut(), self.frame.as_ref()) else {
            return;
        };
        let (line, col) = self.doc.caret_display();
        let Some(l) = frame::caret_row(frame, line, col) else {
            return;
        };
        let lh = frame::line_height(&self.font, frame.scale_factor);
        let x = g.renderer.x_for_col(frame, &frame.lines[l], col);
        let y = l as f32 * lh - frame.scroll_px.1;
        let key = (x as i32, y as i32);
        if self.last_ime != Some(key) {
            self.last_ime = Some(key);
            g.window.set_ime_cursor_area(
                PhysicalPosition::new(x as f64, y as f64),
                PhysicalSize::new(2.0, lh as f64),
            );
        }
    }

    fn redraw(&mut self) {
        self.ensure_frame();
        let title = self.doc.title();
        let Some(g) = self.gfx.as_mut() else { return };
        if title != self.last_title {
            g.window.set_title(&title);
            self.last_title = title;
        }
        let Some(frame) = self.frame.as_ref() else {
            return;
        };
        g.renderer.prepare(&g.device, &g.queue, frame);
        let tex = match g.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(t)
            | wgpu::CurrentSurfaceTexture::Suboptimal(t) => t,
            _ => {
                g.surface.configure(&g.device, &g.config);
                g.window.request_redraw();
                return;
            }
        };
        let view = tex.texture.create_view(&Default::default());
        let mut enc = g.device.create_command_encoder(&Default::default());
        {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: None,
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(g.renderer.clear_color(&frame.colors)),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            g.renderer.render(&mut pass);
        }
        g.queue.submit(Some(enc.finish()));
        g.queue.present(tex);
        self.update_ime_area();
    }
}

impl ApplicationHandler<AppEvent> for App {
    fn user_event(&mut self, _el: &ActiveEventLoop, ev: AppEvent) {
        match ev {
            AppEvent::HighlightsReady => {
                if self.doc.poll_highlights() {
                    self.invalidate();
                }
            }
            AppEvent::OpenFiles(paths) => self.open_files(paths),
        }
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        // Timer-driven auto-scroll only while dragging outside the text.
        let outside = self.drag.is_some() && self.gfx.is_some() && {
            let (dx, dy) = self.pointer_overshoot();
            dx != 0.0 || dy != 0.0
        };
        if !outside {
            self.autoscroll_last = None;
            el.set_control_flow(ControlFlow::Wait);
            return;
        }
        let now = Instant::now();
        let last = *self.autoscroll_last.get_or_insert(now);
        if now.duration_since(last) >= AUTOSCROLL_TICK {
            self.autoscroll_last = Some(now);
            self.autoscroll_step(now.duration_since(last));
        }
        let last = self.autoscroll_last.unwrap_or(now);
        el.set_control_flow(ControlFlow::WaitUntil(last + AUTOSCROLL_TICK));
    }

    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.gfx.is_some() {
            return;
        }
        let attrs = Window::default_attributes()
            .with_title(self.doc.title())
            .with_window_icon(window_icon())
            .with_inner_size(LogicalSize::new(1000.0, 700.0));
        let window = Arc::new(el.create_window(attrs).expect("window"));
        window.set_ime_allowed(true);
        window.set_cursor(CursorIcon::Text);
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_with_display_handle(
            Box::new(el.owned_display_handle()),
        ));
        let surface = instance.create_surface(window.clone()).expect("surface");
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            compatible_surface: Some(&surface),
            ..Default::default()
        }))
        .expect("adapter");
        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))
                .expect("device");
        let size = window.inner_size();
        let config = surface
            .get_default_config(&adapter, size.width.max(1), size.height.max(1))
            .expect("surface config");
        surface.configure(&device, &config);
        let renderer = TextViewRenderer::new(&device, &queue, config.format);
        self.gfx = Some(Gfx {
            surface,
            config,
            device,
            queue,
            renderer,
            window,
        });
        self.follow = true;
        self.invalidate();
    }

    fn window_event(&mut self, el: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        if self.gfx.is_none() {
            return;
        }
        match event {
            WindowEvent::CloseRequested => {
                if self.confirm_close() {
                    el.exit();
                }
            }
            WindowEvent::Resized(size) => {
                if let Some(g) = self.gfx.as_mut() {
                    g.config.width = size.width.max(1);
                    g.config.height = size.height.max(1);
                    g.surface.configure(&g.device, &g.config);
                }
                self.invalidate();
            }
            WindowEvent::ScaleFactorChanged { .. } => self.invalidate(),
            WindowEvent::ModifiersChanged(m) => self.modifiers = m.state(),
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                self.handle_key(el, &event);
            }
            WindowEvent::Ime(Ime::Preedit(text, cursor)) => {
                self.set_preedit(Preedit::from_ime(&text, cursor));
            }
            WindowEvent::Ime(Ime::Commit(s)) => {
                self.set_preedit(None);
                self.insert_text(&s);
            }
            WindowEvent::Ime(Ime::Disabled) => self.set_preedit(None),
            WindowEvent::Focused(false) => {
                self.set_preedit(None);
                self.end_drag();
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.mouse_pos = (position.x as f32, position.y as f32);
                self.mouse_drag();
            }
            WindowEvent::MouseInput {
                state,
                button: MouseButton::Left,
                ..
            } => match state {
                ElementState::Pressed => self.mouse_down(),
                ElementState::Released => self.end_drag(),
            },
            WindowEvent::MouseWheel { delta, .. } => {
                let Some(g) = self.gfx.as_ref() else { return };
                let lh = frame::line_height(&self.font, g.window.scale_factor() as f32);
                let (dx, dy) = match delta {
                    MouseScrollDelta::LineDelta(x, y) => (x * lh * 3.0, y * lh * 3.0),
                    MouseScrollDelta::PixelDelta(p) => (p.x as f32, p.y as f32),
                };
                self.scroll_by(dx, dy);
            }
            WindowEvent::RedrawRequested => self.redraw(),
            _ => {}
        }
    }
}

/// Resolve the path argument.
pub fn path_arg(s: &str) -> PathBuf {
    PathBuf::from(s)
}
