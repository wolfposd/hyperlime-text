//! The winit application: windows, wgpu surfaces, and the translation of
//! window-system events into [`Shell`](crate::shell::Shell) input. All layout,
//! routing between the UI tree and the editor, and commands live in the shell.
//!
//! # Windows
//!
//! Each window is a [`WindowState`]: its own winit window, wgpu surface and
//! renderers, and its own [`Shell`] (so its own groups, tabs, folders and
//! panels). The [`App`] holds them in a `Vec` and routes every window event
//! by its `WindowId`. A new window's session shares the settings store,
//! keymap, syntaxes, snippets and clipboard with the one that opened it
//! ([`Session::new_window_session`]). `new_window` / `close_window` come
//! back from the shell as [`AppRequest`]s / an exit request. The app quits
//! when the last window closes (macOS apps usually keep running without
//! windows; that is not implemented).
//!
//! IME: `set_ime_allowed(true)`; `Ime::Commit` inserts text and the IME
//! candidate window follows the caret. The pre-edit (marked) text is drawn
//! inline at every caret (see [`Preedit`]) and cleared on commit, an empty
//! pre-edit, `Ime::Disabled`, focus loss and mouse clicks.
//!
//! Drag selection: while the left button is held with the pointer outside the
//! text area, a `ControlFlow::WaitUntil` timer keeps scrolling and extending
//! the selection (see [`crate::shell::Shell::tick`]).

use std::cell::RefCell;
use std::io::Cursor;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use hl_render::{TextViewRenderer, UiRenderer, set_embed_viewport};
use hl_ui::MouseButton as UiButton;
use hl_ui::NodeId;
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalPosition, LogicalSize, PhysicalPosition, PhysicalSize};
use winit::event::{ElementState, Ime, KeyEvent, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::ModifiersState;
use winit::window::{CursorIcon, Icon, Window, WindowId};

use crate::app_event::{self, AppEvent};
use crate::frame::Preedit;
use crate::highlight_worker::HighlightsReady;
use crate::keymap::{self, press_from_event};
use crate::session::{AppRequest, Session};
use crate::shell::Shell;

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
    ui: Rc<RefCell<UiRenderer>>,
    editor: Rc<RefCell<TextViewRenderer>>,
    // Declared last so the window outlives the surface during drop.
    window: Arc<Window>,
}

/// One open window: its shell, its GPU state and its input state.
struct WindowState {
    shell: Shell,
    gfx: Gfx,
    modifiers: ModifiersState,
    mouse_pos: (f32, f32),
    last_title: String,
    cursor: CursorIcon,
}

struct App {
    /// The open windows, in creation order (the first is the "first
    /// window" CLI arguments opened in).
    windows: Vec<WindowState>,
    /// The session of the first window, until the event loop is ready.
    initial: Option<Session>,
    /// The most recently focused window (Finder opens go there).
    last_focused: Option<WindowId>,
    proxy: EventLoopProxy<AppEvent>,
}

/// Run the editor on `session`.
pub fn run(session: Session) {
    let el = EventLoop::<AppEvent>::with_user_event()
        .build()
        .expect("event loop");
    el.set_control_flow(ControlFlow::Wait);
    let proxy = el.create_proxy();
    watch_settings(&session, &proxy);
    // Must be registered before the loop starts: the launch-time open event
    // arrives early.
    let open_proxy = el.create_proxy();
    hl_macos::install_open_files_handler(move |paths| {
        let _ = open_proxy.send_event(AppEvent::OpenFiles(paths));
    });
    let mut app = App {
        windows: Vec::new(),
        initial: Some(session),
        last_focused: None,
        proxy,
    };
    el.run_app(&mut app).expect("run");
}

fn wake_on_highlights(session: &mut Session, proxy: &EventLoopProxy<AppEvent>) {
    let proxy = proxy.clone();
    session.set_wake(move || {
        let _ = proxy.send_event(HighlightsReady.into());
    });
}

/// Polls the settings directories on a background thread and posts an event
/// when a `.sublime-settings` file changed, so the event loop sleeps otherwise.
fn watch_settings(session: &Session, proxy: &EventLoopProxy<AppEvent>) {
    let mut watcher = match hl_settings::Watcher::for_roots(&session.dirs().roots()) {
        Ok(w) => w,
        Err(e) => {
            app_event::log(&format!("settings watcher unavailable: {e}"));
            return;
        }
    };
    let proxy = proxy.clone();
    let spawned = std::thread::Builder::new()
        .name("settings-watcher".into())
        .spawn(move || {
            loop {
                std::thread::sleep(Duration::from_millis(250));
                let changed = watcher.poll();
                if !changed.is_empty() && proxy.send_event(AppEvent::SettingsChanged).is_err() {
                    return;
                }
            }
        });
    if let Err(e) = spawned {
        app_event::log(&format!("settings watcher thread: {e}"));
    }
}

fn ui_button(b: MouseButton) -> Option<UiButton> {
    match b {
        MouseButton::Left => Some(UiButton::Left),
        MouseButton::Right => Some(UiButton::Right),
        MouseButton::Middle => Some(UiButton::Middle),
        _ => None,
    }
}

impl WindowState {
    fn id(&self) -> WindowId {
        self.gfx.window.id()
    }

    fn request_redraw(&self) {
        self.gfx.window.request_redraw();
    }

    fn handle_key(&mut self, ev: &KeyEvent) {
        let Some(press) = press_from_event(ev, self.modifiers) else {
            return;
        };
        self.shell.key(press, ev.text.as_deref());
    }

    fn redraw(&mut self) {
        let title = self.shell.title();
        let colors = self.shell.session.doc.colors();
        let g = &mut self.gfx;
        if title != self.last_title {
            g.window.set_title(&title);
            self.last_title = title;
        }
        let list = self.shell.paint();
        let size = (g.config.width, g.config.height);
        g.ui.borrow_mut().prepare(&g.device, &g.queue, &list, size);
        // One renderer slot per visible group, in group order.
        let frames = self.shell.editor_frames();
        for (slot, (_, frame)) in frames.iter().enumerate() {
            g.editor
                .borrow_mut()
                .prepare_slot(slot, &g.device, &g.queue, frame);
        }
        let embeds: Vec<NodeId> = frames.iter().map(|(n, _)| *n).collect();
        let clear = g.editor.borrow().clear_color(&colors);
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
                        load: wgpu::LoadOp::Clear(clear),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            let ui = g.ui.borrow();
            let ed = g.editor.borrow();
            ui.render_with(&mut pass, |pass, node, rect| {
                if let Some(slot) = embeds.iter().position(|n| *n == node)
                    && set_embed_viewport(pass, rect, size)
                {
                    ed.render_slot(slot, pass);
                }
            });
        }
        g.queue.submit(Some(enc.finish()));
        g.queue.present(tex);
        if let Some((x, y, lh)) = self.shell.ime_area() {
            g.window.set_ime_cursor_area(
                PhysicalPosition::new(x as f64, y as f64),
                PhysicalSize::new(2.0, lh as f64),
            );
        }
    }

    fn update_cursor(&mut self) {
        let (x, y) = self.mouse_pos;
        let want = match self.shell.splitter_cursor(x, y) {
            Some(true) => CursorIcon::ColResize,
            Some(false) => CursorIcon::RowResize,
            None if self.shell.over_editor(x, y) => CursorIcon::Text,
            None => CursorIcon::Default,
        };
        if want != self.cursor {
            self.cursor = want;
            self.gfx.window.set_cursor(want);
        }
    }

    fn resize(&mut self, size: PhysicalSize<u32>) {
        let g = &mut self.gfx;
        g.config.width = size.width.max(1);
        g.config.height = size.height.max(1);
        g.surface.configure(&g.device, &g.config);
        let scale = g.window.scale_factor() as f32;
        self.shell.resize((g.config.width, g.config.height), scale);
        self.request_redraw();
    }
}

impl App {
    fn index_of(&self, id: WindowId) -> Option<usize> {
        self.windows.iter().position(|w| w.id() == id)
    }

    /// The window Finder-opened files go to: the most recently focused one.
    fn target_window(&self) -> Option<usize> {
        self.last_focused
            .and_then(|id| self.index_of(id))
            .or(if self.windows.is_empty() {
                None
            } else {
                Some(0)
            })
    }

    /// Creates a window (surface, renderers, shell) around `session`.
    fn create_window(
        &mut self,
        el: &ActiveEventLoop,
        mut session: Session,
        near: Option<WindowId>,
    ) -> WindowId {
        wake_on_highlights(&mut session, &self.proxy);
        let mut shell = Shell::new(session);
        let mut attrs = Window::default_attributes()
            .with_title(shell.title())
            .with_window_icon(window_icon())
            .with_inner_size(LogicalSize::new(1000.0, 700.0));
        // A new window opens a little down and to the right of the one it
        // was opened from.
        if let Some(w) = near
            .and_then(|id| self.index_of(id))
            .map(|i| &self.windows[i].gfx.window)
            && let Ok(pos) = w.outer_position()
        {
            let l: LogicalPosition<f64> = pos.to_logical(w.scale_factor());
            attrs = attrs.with_position(LogicalPosition::new(l.x + 28.0, l.y + 28.0));
        }
        let window = Arc::new(el.create_window(attrs).expect("window"));
        window.set_ime_allowed(true);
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
        let ui = Rc::new(RefCell::new(UiRenderer::new(
            &device,
            &queue,
            config.format,
        )));
        let editor = Rc::new(RefCell::new(TextViewRenderer::new(
            &device,
            &queue,
            config.format,
        )));
        shell.set_gfx(ui.clone(), editor.clone());
        shell.resize((config.width, config.height), window.scale_factor() as f32);
        let id = window.id();
        let ws = WindowState {
            shell,
            gfx: Gfx {
                surface,
                config,
                device,
                queue,
                ui,
                editor,
                window,
            },
            modifiers: ModifiersState::empty(),
            mouse_pos: (0.0, 0.0),
            last_title: String::new(),
            cursor: CursorIcon::Default,
        };
        ws.request_redraw();
        self.windows.push(ws);
        self.last_focused = Some(id);
        id
    }

    /// Carries out what the window at `idx` asked for after its input:
    /// new windows, closing itself, quitting.
    fn after_input(&mut self, el: &ActiveEventLoop, idx: usize) {
        let id = self.windows[idx].id();
        let reqs = self.windows[idx].shell.take_app_requests();
        for r in reqs {
            match r {
                AppRequest::NewWindow => {
                    match self.windows[idx].shell.session.new_window_session() {
                        Ok(s) => {
                            self.create_window(el, s, Some(id));
                        }
                        Err(e) => app_event::log(&format!("new window: {e}")),
                    }
                }
            }
        }
        let Some(idx) = self.index_of(id) else { return };
        let w = &self.windows[idx];
        if w.shell.exit_requested() {
            if w.shell.session.quit_requested() {
                // The quitting window was already confirmed; ask the others.
                let mut others_ok = true;
                for (i, o) in self.windows.iter_mut().enumerate() {
                    if i != idx && !o.shell.session.confirm_close() {
                        others_ok = false;
                        break;
                    }
                }
                if others_ok {
                    self.windows.clear();
                    el.exit();
                } else {
                    // Cancelled: the window stays open.
                    self.windows[idx].shell.session.cancel_exit();
                }
            } else {
                self.close_window(el, id);
            }
            return;
        }
        w.request_redraw();
    }

    /// Closes the window `id`; the app exits with its last window.
    fn close_window(&mut self, el: &ActiveEventLoop, id: WindowId) {
        if let Some(i) = self.index_of(id) {
            self.windows.remove(i);
        }
        if self.last_focused == Some(id) {
            self.last_focused = self.windows.first().map(WindowState::id);
        }
        if self.windows.is_empty() {
            el.exit();
        }
    }
}

impl ApplicationHandler<AppEvent> for App {
    fn user_event(&mut self, el: &ActiveEventLoop, ev: AppEvent) {
        match ev {
            AppEvent::HighlightsReady => {
                for i in 0..self.windows.len() {
                    let w = &mut self.windows[i];
                    if w.shell.session.poll_all_highlights() {
                        w.shell.invalidate();
                    }
                    w.shell.poll_background();
                    self.after_input(el, i);
                }
            }
            AppEvent::OpenFiles(paths) => {
                if let Some(i) = self.target_window() {
                    self.windows[i].shell.open_files(&paths);
                    self.after_input(el, i);
                }
            }
            AppEvent::SettingsChanged => {
                for w in &mut self.windows {
                    if w.shell.reload_settings() {
                        w.shell.invalidate();
                        w.request_redraw();
                    }
                }
            }
        }
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        if self.windows.is_empty() {
            return;
        }
        let now = Instant::now();
        let mut next: Option<Instant> = None;
        for w in &mut self.windows {
            let t = w.shell.tick(now);
            if t.redraw {
                w.request_redraw();
            }
            next = match (next, t.next) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
        }
        el.set_control_flow(match next {
            Some(at) => ControlFlow::WaitUntil(at),
            None => ControlFlow::Wait,
        });
    }

    fn resumed(&mut self, el: &ActiveEventLoop) {
        if let Some(session) = self.initial.take() {
            self.create_window(el, session, None);
        }
    }

    fn window_event(&mut self, el: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        let Some(idx) = self.index_of(id) else { return };
        match event {
            WindowEvent::CloseRequested => {
                if self.windows[idx].shell.session.confirm_close() {
                    self.close_window(el, id);
                }
                return;
            }
            WindowEvent::Focused(true) => {
                self.last_focused = Some(id);
                return;
            }
            WindowEvent::RedrawRequested => {
                self.windows[idx].redraw();
                return;
            }
            _ => {}
        }
        let w = &mut self.windows[idx];
        match event {
            WindowEvent::Resized(size) => w.resize(size),
            WindowEvent::ScaleFactorChanged { .. } => {
                let size = w.gfx.window.inner_size();
                w.resize(size);
            }
            WindowEvent::ModifiersChanged(m) => w.modifiers = m.state(),
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                w.handle_key(&event);
                self.after_input(el, idx);
            }
            WindowEvent::Ime(Ime::Preedit(text, cursor)) => {
                w.shell.set_ime_preedit(Preedit::from_ime(&text, cursor));
                w.request_redraw();
            }
            WindowEvent::Ime(Ime::Commit(s)) => {
                w.shell.commit_text(&s);
                self.after_input(el, idx);
            }
            WindowEvent::Ime(Ime::Disabled) => w.shell.set_ime_preedit(None),
            WindowEvent::Focused(false) => w.shell.focus_lost(),
            WindowEvent::CursorMoved { position, .. } => {
                w.mouse_pos = (position.x as f32, position.y as f32);
                w.shell.pointer_moved(w.mouse_pos.0, w.mouse_pos.1);
                w.update_cursor();
                self.after_input(el, idx);
            }
            WindowEvent::CursorLeft { .. } => {
                w.shell.pointer_left();
                w.request_redraw();
            }
            WindowEvent::MouseInput { state, button, .. } => {
                let Some(b) = ui_button(button) else { return };
                let mods = keymap::modifiers(w.modifiers);
                let (x, y) = w.mouse_pos;
                match state {
                    ElementState::Pressed => w.shell.pointer_down(x, y, b, mods),
                    ElementState::Released => w.shell.pointer_up(x, y, b, mods),
                }
                w.update_cursor();
                self.after_input(el, idx);
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let lh = w.shell.line_height_px();
                let (dx, dy) = match delta {
                    MouseScrollDelta::LineDelta(x, y) => (x * lh * 3.0, y * lh * 3.0),
                    MouseScrollDelta::PixelDelta(p) => (p.x as f32, p.y as f32),
                };
                w.shell.scroll(w.mouse_pos.0, w.mouse_pos.1, dx, dy);
                w.request_redraw();
            }
            _ => {}
        }
    }
}

/// Resolve the path argument.
pub fn path_arg(s: &str) -> PathBuf {
    PathBuf::from(s)
}
