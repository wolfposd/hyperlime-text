//! The winit application: window, wgpu surface, and the translation of
//! window-system events into [`Shell`](crate::shell::Shell) input. All layout,
//! routing between the UI tree and the editor, and commands live in the shell.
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
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
use winit::event::{ElementState, Ime, KeyEvent, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::ModifiersState;
use winit::window::{CursorIcon, Icon, Window, WindowId};

use crate::app_event::{self, AppEvent};
use crate::frame::Preedit;
use crate::highlight_worker::HighlightsReady;
use crate::keymap::{self, press_from_event};
use crate::session::Session;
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

struct App {
    shell: Shell,
    modifiers: ModifiersState,
    mouse_pos: (f32, f32),
    last_title: String,
    text_cursor: bool,
    gfx: Option<Gfx>,
}

/// Run the editor on `session`.
pub fn run(session: Session) {
    let el = EventLoop::<AppEvent>::with_user_event()
        .build()
        .expect("event loop");
    el.set_control_flow(ControlFlow::Wait);
    let proxy = el.create_proxy();
    let mut shell = Shell::new(session);
    wake_on_highlights(&mut shell.session, &proxy);
    watch_settings(&shell.session, &proxy);
    // Must be registered before the loop starts: the launch-time open event
    // arrives early.
    let open_proxy = el.create_proxy();
    hl_macos::install_open_files_handler(move |paths| {
        let _ = open_proxy.send_event(AppEvent::OpenFiles(paths));
    });
    let mut app = App {
        shell,
        modifiers: ModifiersState::empty(),
        mouse_pos: (0.0, 0.0),
        last_title: String::new(),
        text_cursor: false,
        gfx: None,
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

impl App {
    fn request_redraw(&self) {
        if let Some(g) = &self.gfx {
            g.window.request_redraw();
        }
    }

    fn after_input(&mut self, el: &ActiveEventLoop) {
        if self.shell.exit_requested() {
            el.exit();
        }
        self.request_redraw();
    }

    fn handle_key(&mut self, el: &ActiveEventLoop, ev: &KeyEvent) {
        let Some(press) = press_from_event(ev, self.modifiers) else {
            return;
        };
        self.shell.key(press, ev.text.as_deref());
        self.after_input(el);
    }

    fn redraw(&mut self) {
        let title = self.shell.title();
        let colors = self.shell.session.doc.colors();
        let Some(g) = self.gfx.as_mut() else { return };
        if title != self.last_title {
            g.window.set_title(&title);
            self.last_title = title;
        }
        let list = self.shell.paint();
        let size = (g.config.width, g.config.height);
        g.ui.borrow_mut().prepare(&g.device, &g.queue, &list, size);
        let editor = self.shell.editor_frame();
        if let Some((_, frame)) = editor {
            g.editor.borrow_mut().prepare(&g.device, &g.queue, frame);
        }
        let embed = editor.map(|(n, _)| n);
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
                if Some(node) == embed && set_embed_viewport(pass, rect, size) {
                    ed.render(pass);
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
        let want_text = self.shell.over_editor(self.mouse_pos.0, self.mouse_pos.1);
        if want_text != self.text_cursor {
            self.text_cursor = want_text;
            if let Some(g) = &self.gfx {
                g.window.set_cursor(if want_text {
                    CursorIcon::Text
                } else {
                    CursorIcon::Default
                });
            }
        }
    }
}

impl ApplicationHandler<AppEvent> for App {
    fn user_event(&mut self, el: &ActiveEventLoop, ev: AppEvent) {
        match ev {
            AppEvent::HighlightsReady => {
                if self.shell.session.doc.poll_highlights() {
                    self.shell.invalidate();
                }
                self.shell.poll_background();
                self.after_input(el);
            }
            AppEvent::OpenFiles(paths) => {
                self.shell.open_files(&paths);
                self.after_input(el);
            }
            AppEvent::SettingsChanged => {
                if self.shell.session.reload_settings() {
                    self.shell.invalidate();
                    self.request_redraw();
                }
            }
        }
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        if self.gfx.is_none() {
            return;
        }
        let t = self.shell.tick(Instant::now());
        if t.redraw {
            self.request_redraw();
        }
        el.set_control_flow(match t.next {
            Some(at) => ControlFlow::WaitUntil(at),
            None => ControlFlow::Wait,
        });
    }

    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.gfx.is_some() {
            return;
        }
        let attrs = Window::default_attributes()
            .with_title(self.shell.title())
            .with_window_icon(window_icon())
            .with_inner_size(LogicalSize::new(1000.0, 700.0));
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
        self.shell.set_gfx(ui.clone(), editor.clone());
        self.shell
            .resize((config.width, config.height), window.scale_factor() as f32);
        self.gfx = Some(Gfx {
            surface,
            config,
            device,
            queue,
            ui,
            editor,
            window,
        });
        self.request_redraw();
    }

    fn window_event(&mut self, el: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        let Some(g) = self.gfx.as_mut() else { return };
        match event {
            WindowEvent::CloseRequested => {
                if self.shell.session.confirm_close() {
                    el.exit();
                }
            }
            WindowEvent::Resized(size) => {
                g.config.width = size.width.max(1);
                g.config.height = size.height.max(1);
                g.surface.configure(&g.device, &g.config);
                let scale = g.window.scale_factor() as f32;
                self.shell.resize((g.config.width, g.config.height), scale);
                self.request_redraw();
            }
            WindowEvent::ScaleFactorChanged { .. } => {
                let scale = g.window.scale_factor() as f32;
                self.shell.resize((g.config.width, g.config.height), scale);
                self.request_redraw();
            }
            WindowEvent::ModifiersChanged(m) => self.modifiers = m.state(),
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                self.handle_key(el, &event);
            }
            WindowEvent::Ime(Ime::Preedit(text, cursor)) => {
                self.shell.set_ime_preedit(Preedit::from_ime(&text, cursor));
                self.request_redraw();
            }
            WindowEvent::Ime(Ime::Commit(s)) => {
                self.shell.commit_text(&s);
                self.after_input(el);
            }
            WindowEvent::Ime(Ime::Disabled) => self.shell.set_ime_preedit(None),
            WindowEvent::Focused(false) => self.shell.focus_lost(),
            WindowEvent::CursorMoved { position, .. } => {
                self.mouse_pos = (position.x as f32, position.y as f32);
                self.shell.pointer_moved(self.mouse_pos.0, self.mouse_pos.1);
                self.update_cursor();
                self.after_input(el);
            }
            WindowEvent::CursorLeft { .. } => {
                self.shell.pointer_left();
                self.request_redraw();
            }
            WindowEvent::MouseInput { state, button, .. } => {
                let Some(b) = ui_button(button) else { return };
                let mods = keymap::modifiers(self.modifiers);
                let (x, y) = self.mouse_pos;
                match state {
                    ElementState::Pressed => self.shell.pointer_down(x, y, b, mods),
                    ElementState::Released => self.shell.pointer_up(x, y, b, mods),
                }
                self.after_input(el);
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let lh = self.shell.line_height_px();
                let (dx, dy) = match delta {
                    MouseScrollDelta::LineDelta(x, y) => (x * lh * 3.0, y * lh * 3.0),
                    MouseScrollDelta::PixelDelta(p) => (p.x as f32, p.y as f32),
                };
                self.shell
                    .scroll(self.mouse_pos.0, self.mouse_pos.1, dx, dy);
                self.request_redraw();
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
