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
//! # Dragging a tab to another window
//!
//! The source window's shell reports a tab drag ([`Shell::tab_drag_id`]);
//! from then on every pointer event (in the source, which keeps the mouse
//! capture, or in any other window) is turned into a logical screen point
//! and given to [`crate::tab_drag::decide`] together with the visible
//! windows in focus order. Over another window that window shows the drop
//! indicator ([`Shell::foreign_tab_hover`]); on release the tab is moved
//! there ([`Session::move_doc_to_group`]) or, over no window, torn off into
//! a new window. Escape cancels (the shell abandons its drag).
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
use winit::window::{CursorIcon, Fullscreen, Icon, Window, WindowId};

use crate::app_event::{self, AppEvent};
use crate::frame::Preedit;
use crate::highlight_worker::HighlightsReady;
use crate::hot_exit::{self, SessionFile};
use crate::keymap::{self, press_from_event};
use crate::menus::MenuBar;
use crate::session::{AppRequest, Session};
use crate::shell::Shell;
use crate::surface;
use crate::tab_drag::{self, Outcome, WinGeom};

mod persist;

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
    /// Consecutive frames without a surface texture (see [`surface`]).
    surface_failures: u32,
    /// When to try drawing again after a frame without a surface texture.
    retry_redraw: Option<Instant>,
}

/// Two distinct elements of a slice, mutably.
fn two_mut<T>(v: &mut [T], i: usize, j: usize) -> (&mut T, &mut T) {
    assert_ne!(i, j);
    if i < j {
        let (a, b) = v.split_at_mut(j);
        (&mut a[i], &mut b[0])
    } else {
        let (a, b) = v.split_at_mut(i);
        (&mut b[0], &mut a[j])
    }
}

struct App {
    /// The open windows, in creation order (the first is the "first
    /// window" CLI arguments opened in).
    windows: Vec<WindowState>,
    /// The session of the first window, until the event loop is ready.
    initial: Option<Session>,
    /// The most recently focused window (Finder opens go there).
    last_focused: Option<WindowId>,
    /// Every window, most recently focused first (the stacking order the
    /// tab drag uses to pick the window under the pointer).
    focus_order: Vec<WindowId>,
    /// The window a tab is being dragged out of, while the drag lasts.
    drag_src: Option<WindowId>,
    /// The other window currently showing a drop indicator.
    drag_hover: Option<WindowId>,
    /// The drag ghost window (created on the first tab drag, then reused).
    ghost: Option<crate::ghost::Ghost>,
    /// Creating the ghost failed once; don't retry on every move.
    ghost_failed: bool,
    proxy: EventLoopProxy<AppEvent>,
    /// The session of the last run, restored when the first window opens.
    restore: Option<SessionFile>,
    /// What the command line asks to open, on top of the restored session.
    launch: crate::startup::Launch,
    /// Saves the hot exit session (debounced, in the background).
    autosave: hot_exit::Autosaver,
    /// The native menu bar (macOS), created once the loop runs.
    menubar: Option<MenuBar>,
    /// Python plugins (started with the first window; see [`crate::plugins`]).
    plugins: Option<std::rc::Rc<std::cell::RefCell<crate::plugins::PluginHost>>>,
    /// Listens for other processes' command lines (see [`crate::instance`]).
    _server: Option<crate::instance::Server>,
    /// Requests that arrived before the first window.
    pending_remote: Vec<crate::instance::Incoming>,
    /// `--wait` requests waiting for their tabs to close.
    waits: crate::instance::Waits,
    /// Update checks (see [`crate::update`]).
    updates: Updates,
    /// A Python download is running.
    installing_python: bool,
    installing_node: bool,
    /// The packages the last "ask for a newer Python" hint named.
    newer_hint: Vec<String>,
}

/// The state of update checks.
#[derive(Default)]
struct Updates {
    /// A check is running.
    running: bool,
    /// A newer release found by an earlier check.
    available: Option<crate::update::Release>,
}

/// The windows as the plugin API sees them, most recently focused first.
struct AppWorkspace<'a> {
    windows: &'a mut [WindowState],
    order: Vec<usize>,
}

impl<'a> AppWorkspace<'a> {
    fn new(windows: &'a mut [WindowState], focus_order: &[WindowId]) -> Self {
        let mut order: Vec<usize> = focus_order
            .iter()
            .filter_map(|id| windows.iter().position(|w| w.id() == *id))
            .collect();
        for i in 0..windows.len() {
            if !order.contains(&i) {
                order.push(i);
            }
        }
        AppWorkspace { windows, order }
    }
}

impl crate::plugins::Workspace for AppWorkspace<'_> {
    fn shell(&mut self, key: u64) -> Option<&mut crate::shell::Shell> {
        self.windows
            .iter_mut()
            .find(|w| w.shell.session.key() == key)
            .map(|w| &mut w.shell)
    }
    fn window_keys(&self) -> Vec<u64> {
        self.order
            .iter()
            .map(|&i| self.windows[i].shell.session.key())
            .collect()
    }
    fn session(&mut self, key: u64) -> Option<&mut crate::session::Session> {
        self.windows
            .iter_mut()
            .find(|w| w.shell.session.key() == key)
            .map(|w| &mut w.shell.session)
    }
    fn session_ref(&self, key: u64) -> Option<&crate::session::Session> {
        self.windows
            .iter()
            .find(|w| w.shell.session.key() == key)
            .map(|w| &w.shell.session)
    }
    fn run_command(&mut self, key: u64, name: &str, args: &serde_json::Value) {
        if let Some(w) = self
            .windows
            .iter_mut()
            .find(|w| w.shell.session.key() == key)
        {
            w.shell.run_command(name, args);
        }
    }
    fn touched(&mut self, key: u64) {
        if let Some(w) = self
            .windows
            .iter_mut()
            .find(|w| w.shell.session.key() == key)
        {
            w.shell.session.after_external_edits();
            w.shell.plugin_changed();
        }
    }
}

static GPU_LOGGED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static PAINTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Run the editor on `session`; `restore` is the hot exit session of the
/// last run (its first window is restored into `session`).
pub fn run(
    session: Session,
    restore: Option<SessionFile>,
    launch: crate::startup::Launch,
    first: Option<crate::instance::Request>,
) {
    // Before AppKit starts: no password / contact AutoFill in an editor.
    hl_macos::disable_autofill();
    let ignored = session
        .settings_store()
        .load_settings("Preferences")
        .get("ignored_packages")
        .map_or_else(|| "[]".to_owned(), |v| v.to_string());
    crate::console::startup_banner(session.dirs(), &ignored);
    let el = EventLoop::<AppEvent>::with_user_event()
        .build()
        .expect("event loop");
    el.set_control_flow(ControlFlow::Wait);
    let proxy = el.create_proxy();
    watch_settings(&session, &proxy);
    let memory_proxy = el.create_proxy();
    crate::mem_limit::set_waker(move || {
        let _ = memory_proxy.send_event(AppEvent::MemoryWarning);
    });
    // Must be registered before the loop starts: the launch-time open event
    // arrives early.
    let open_proxy = el.create_proxy();
    hl_macos::install_open_files_handler(move |paths| {
        let _ = open_proxy.send_event(AppEvent::OpenFiles(paths));
    });
    let dirs = session.dirs().clone();
    // Other processes' command lines arrive as events.
    let remote_proxy = std::sync::Mutex::new(el.create_proxy());
    let server = crate::instance::Server::start(&dirs.local(), move |inc| {
        if let Ok(p) = remote_proxy.lock() {
            let _ = p.send_event(AppEvent::Remote(inc));
        }
    });
    if server.is_none() {
        app_event::log("instance endpoint unavailable (another instance?)");
    }
    // This process's own positions / stdin / --command, once a window exists.
    let pending_remote = first
        .map(|request| crate::instance::Incoming {
            request,
            reply: std::sync::mpsc::channel().0,
        })
        .into_iter()
        .collect();
    let updates_due = {
        let (on, url) = session.update_settings();
        let state = crate::update::state_path(&dirs.local());
        (on && crate::update::due(&state, std::time::SystemTime::now())).then_some((url, state))
    };
    let mut app = App {
        windows: Vec::new(),
        initial: Some(session),
        last_focused: None,
        focus_order: Vec::new(),
        drag_src: None,
        drag_hover: None,
        ghost: None,
        ghost_failed: false,
        proxy,
        restore,
        launch,
        autosave: hot_exit::Autosaver::new(dirs, hot_exit::AUTOSAVE_INTERVAL, Instant::now()),
        menubar: None,
        plugins: None,
        _server: server,
        pending_remote,
        waits: crate::instance::Waits::default(),
        updates: Updates::default(),
        installing_python: false,
        installing_node: false,
        newer_hint: Vec::new(),
    };
    if let Some((url, state)) = updates_due {
        crate::update::record(&state, std::time::SystemTime::now());
        app.start_update_check(url, false);
    }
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

    /// The logical screen position of the client area.
    fn client_origin(&self) -> Option<(f64, f64)> {
        let w = &self.gfx.window;
        let p: LogicalPosition<f64> = w.inner_position().ok()?.to_logical(w.scale_factor());
        Some((p.x, p.y))
    }

    /// A window-local physical position as a logical screen point.
    fn screen_point(&self, local: (f32, f32)) -> Option<(f64, f64)> {
        Some(tab_drag::screen_point(
            self.client_origin()?,
            self.gfx.window.scale_factor(),
            local,
        ))
    }

    /// The window's rectangles in logical screen space; `None` while it is
    /// minimised or hidden.
    fn geom(&self) -> Option<WinGeom<WindowId>> {
        let w = &self.gfx.window;
        if w.is_minimized() == Some(true) || w.is_visible() == Some(false) {
            return None;
        }
        let sf = w.scale_factor();
        let rect = |p: PhysicalPosition<i32>, s: PhysicalSize<u32>| {
            let p: LogicalPosition<f64> = p.to_logical(sf);
            let s: LogicalSize<f64> = s.to_logical(sf);
            tab_drag::Rect {
                x: p.x,
                y: p.y,
                w: s.width,
                h: s.height,
            }
        };
        Some(WinGeom {
            key: w.id(),
            outer: rect(w.outer_position().ok()?, w.outer_size()),
            client: rect(w.inner_position().ok()?, w.inner_size()),
            scale: sf,
        })
    }

    fn handle_key(&mut self, ev: &KeyEvent) {
        let Some(press) = press_from_event(ev, self.modifiers) else {
            return;
        };
        self.shell.key(press, ev.text.as_deref());
    }

    fn redraw(&mut self) {
        self.retry_redraw = None;
        let title = self.shell.title();
        let colors = self.shell.session.doc.colors();
        let g = &mut self.gfx;
        if title != self.last_title {
            g.window.set_title(&title);
            self.last_title = title;
        }
        // The texture first: without one, the frame is not built at all.
        let acquired = {
            let _s = app_event::Slow::start(|| "redraw: acquire surface texture".to_owned());
            surface::acquire(&g.surface, &g.device, &g.config, &mut self.surface_failures)
        };
        let tex = match acquired {
            surface::Acquired::Frame(t) => t,
            surface::Acquired::Skip { retry } => {
                match retry {
                    Some(d) if d.is_zero() => g.window.request_redraw(),
                    Some(d) => self.retry_redraw = Some(Instant::now() + d),
                    // Occluded: `WindowEvent::Occluded(false)` redraws.
                    None => {}
                }
                return;
            }
        };
        let list = {
            let _s = app_event::Slow::start(|| "redraw: paint (frame building)".to_owned());
            self.shell.paint()
        };
        let size = (g.config.width, g.config.height);
        {
            let _s = app_event::Slow::start(|| "redraw: UI prepare".to_owned());
            g.ui.borrow_mut().prepare(&g.device, &g.queue, &list, size);
        }
        // One renderer slot per visible group, in group order.
        let frames = self.shell.editor_frames();
        for (slot, (_, frame)) in frames.iter().enumerate() {
            let _s = app_event::Slow::start(|| "redraw: editor prepare (text shaping)".to_owned());
            g.editor
                .borrow_mut()
                .prepare_slot(slot, &g.device, &g.queue, frame);
        }
        let embeds: Vec<NodeId> = frames.iter().map(|(n, _)| *n).collect();
        let clear = g.editor.borrow().clear_color(&colors);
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
            None if self.shell.over_popup_link(x, y) => CursorIcon::Pointer,
            None if self.shell.over_scrollbar(x, y) => CursorIcon::Default,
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

    /// Answers the `--wait` requests whose tabs (or window) are gone.
    fn check_waits(&mut self) {
        if self.waits.is_empty() {
            return;
        }
        let windows = &self.windows;
        self.waits.check(
            |w, t| {
                windows
                    .iter()
                    .any(|x| x.shell.session.key() == w && x.shell.session.window().contains(t))
            },
            |w| windows.iter().any(|x| x.shell.session.key() == w),
        );
    }

    /// Carries out another process's command line (see [`crate::instance`]).
    fn handle_remote(&mut self, el: &ActiveEventLoop, inc: crate::instance::Incoming) {
        use crate::instance::Answer;
        let r = inc.request;
        self.autosave.mark_changed(Instant::now());
        let wants_window = r.new_window
            || (!r.add && (!r.folders.is_empty() || !r.projects.is_empty()))
            || self.windows.is_empty();
        let idx = if wants_window {
            let near = self.target_window().map(|i| self.windows[i].id());
            let made = match self.target_window() {
                Some(i) => self.windows[i].shell.session.new_window_session(),
                None => Err("no window".to_owned()),
            };
            match made {
                Ok(s) => {
                    let id = self.create_window(el, s, near, None);
                    self.index_of(id)
                }
                Err(e) => {
                    let _ = inc.reply.send(Answer::Error(e));
                    return;
                }
            }
        } else {
            self.target_window()
        };
        let Some(idx) = idx else {
            let _ = inc.reply.send(Answer::Error("no window".into()));
            return;
        };
        let shell = &mut self.windows[idx].shell;
        let key = shell.session.key();
        let tabs = shell.open_request(&r);
        let w = &self.windows[idx];
        if !r.background {
            w.gfx.window.focus_window();
        }
        w.request_redraw();
        self.after_input(el, idx);
        self.sync_menus();
        let _ = inc.reply.send(Answer::Opened);
        if r.wait {
            let tabs = tabs.into_iter().map(|t| (key, t)).collect();
            self.waits.add(tabs, Some(key), inc.reply);
        }
    }

    /// The window Finder-opened files go to: the most recently focused one.
    /// Runs an update check against `url` on a thread; the answer arrives
    /// as [`AppEvent::UpdateChecked`].
    fn start_update_check(&mut self, url: String, manual: bool) {
        if self.updates.running {
            return;
        }
        self.updates.running = true;
        let proxy = self.proxy.clone();
        let spawned = std::thread::Builder::new()
            .name("update-check".into())
            .spawn(move || {
                let outcome = crate::update::check(&url, env!("CARGO_PKG_VERSION"));
                let _ = proxy.send_event(AppEvent::UpdateChecked { outcome, manual });
            });
        if spawned.is_err() {
            self.updates.running = false;
        }
    }

    /// Opens `release`'s page in the browser and says so in window `idx`.
    fn open_release_page(&mut self, idx: usize, release: &crate::update::Release) {
        let session = &mut self.windows[idx].shell.session;
        match crate::sidebar_ops::open_url(&release.url) {
            Ok(()) => session.push_message(format!(
                "Hyperlime {} is available: opening the download page",
                release.version
            )),
            Err(e) => session.push_message(format!(
                "Hyperlime {} is available at {} ({e})",
                release.version, release.url
            )),
        }
    }

    fn target_window(&self) -> Option<usize> {
        self.last_focused
            .and_then(|id| self.index_of(id))
            .or(if self.windows.is_empty() {
                None
            } else {
                Some(0)
            })
    }

    /// Makes `id` the most recently focused window.
    fn note_focus(&mut self, id: WindowId) {
        self.last_focused = Some(id);
        self.focus_order.retain(|&w| w != id);
        self.focus_order.insert(0, id);
    }

    /// The visible windows, topmost (most recently focused) first.
    fn geoms(&self) -> Vec<WinGeom<WindowId>> {
        let mut order = self.focus_order.clone();
        let missing: Vec<WindowId> = self
            .windows
            .iter()
            .map(WindowState::id)
            .filter(|id| !order.contains(id))
            .collect();
        order.extend(missing);
        order
            .into_iter()
            .filter_map(|id| self.windows[self.index_of(id)?].geom())
            .collect()
    }

    /// Whether the drag source still has its tab drag going.
    fn drag_active(&self) -> bool {
        self.drag_src
            .and_then(|id| self.index_of(id))
            .is_some_and(|i| self.windows[i].shell.tab_drag_id().is_some())
    }

    /// Drops every cross-window drag indicator and forgets the drag.
    fn end_cross_drag(&mut self) {
        self.drag_src = None;
        if let Some(g) = &mut self.ghost {
            g.hide();
        }
        if let Some(h) = self.drag_hover.take()
            && let Some(i) = self.index_of(h)
        {
            self.windows[i].shell.foreign_tab_hover(None);
            self.windows[i].request_redraw();
        }
    }

    /// Called after pointer or key input in window `id`: follows a tab drag
    /// across windows (shows the drop indicator in the window under the
    /// pointer, hides it in the others).
    fn track_tab_drag(&mut self, id: WindowId) {
        let Some(i) = self.index_of(id) else { return };
        if self.drag_src.is_none() && self.windows[i].shell.tab_drag_id().is_some() {
            self.drag_src = Some(id);
        }
        let Some(src) = self.drag_src else { return };
        if !self.drag_active() {
            // Cancelled (Escape, focus loss) or finished.
            self.end_cross_drag();
            return;
        }
        let Some(p) = self.windows[i].screen_point(self.windows[i].mouse_pos) else {
            return;
        };
        let geoms = self.geoms();
        self.update_ghost(src, &geoms, p);
        let target = match tab_drag::decide(src, &geoms, p) {
            Outcome::MoveTo(k) => Some(k),
            _ => None,
        };
        if self.drag_hover != target
            && let Some(old) = self.drag_hover.take()
            && let Some(oi) = self.index_of(old)
        {
            self.windows[oi].shell.foreign_tab_hover(None);
            self.windows[oi].request_redraw();
        }
        if let Some(t) = target
            && let Some(g) = geoms.iter().find(|g| g.key == t)
            && let Some(ti) = self.index_of(t)
        {
            let local = tab_drag::to_local(g, p);
            self.windows[ti].shell.foreign_tab_hover(Some(local));
            self.windows[ti].request_redraw();
            self.drag_hover = Some(t);
            // The source's own groups must not light up under the
            // covering window.
            if let Some(si) = self.index_of(src) {
                self.windows[si].shell.foreign_tab_hover(None);
                self.windows[si].request_redraw();
            }
        }
    }

    /// Creates the drag ghost window on the first tab drag.
    fn ensure_ghost(&mut self, el: &ActiveEventLoop) {
        if self.ghost.is_none() && !self.ghost_failed {
            self.ghost = crate::ghost::Ghost::new(el);
            self.ghost_failed = self.ghost.is_none();
        }
    }

    /// Shows the ghost of the dragged tab at screen point `p` while the
    /// pointer is outside the tab strip the drag started in; hides it over
    /// that strip.
    fn update_ghost(&mut self, src: WindowId, geoms: &[WinGeom<WindowId>], p: (f64, f64)) {
        let content = geoms
            .iter()
            .find(|g| g.key == src)
            .zip(self.index_of(src))
            .and_then(|(g, si)| {
                let (x, y) = tab_drag::to_local(g, p);
                self.windows[si].shell.tab_drag_ghost(x, y)
            });
        if let Some(ghost) = &mut self.ghost {
            match content {
                Some(c) => ghost.show(c, p),
                None => ghost.hide(),
            }
        }
    }

    /// The mouse button went up at window `id` during a tab drag. True if
    /// the app took the drop (another window or a new window); false when it
    /// stays inside the source window (the shell handles that itself).
    fn release_tab_drag(&mut self, el: &ActiveEventLoop, id: WindowId) -> bool {
        let (Some(src), Some(i)) = (self.drag_src, self.index_of(id)) else {
            return false;
        };
        let Some(si) = self.index_of(src) else {
            return false;
        };
        let Some(drag_id) = self.windows[si].shell.tab_drag_id() else {
            return false;
        };
        let Some(p) = self.windows[i].screen_point(self.windows[i].mouse_pos) else {
            return false;
        };
        let geoms = self.geoms();
        let outcome = tab_drag::decide(src, &geoms, p);
        if outcome == Outcome::InSource && src == id {
            return false;
        }
        // Take the drag away from the shell and let its tab bar let go of
        // the pointer (its reorder is suppressed).
        let sw = &mut self.windows[si];
        sw.shell.abandon_tab_drag();
        let (x, y) = sw.mouse_pos;
        sw.shell
            .pointer_up(x, y, UiButton::Left, keymap::modifiers(sw.modifiers));
        match outcome {
            Outcome::InSource => {}
            Outcome::MoveTo(dst) => {
                if let (Some(g), Some(di)) =
                    (geoms.iter().find(|g| g.key == dst), self.index_of(dst))
                    && di != si
                {
                    let local = tab_drag::to_local(g, p);
                    let (a, b) = two_mut(&mut self.windows, si, di);
                    b.shell.foreign_tab_hover(Some(local));
                    let target = b.shell.tab_drop_target();
                    b.shell.foreign_tab_hover(None);
                    let (group, index) = target.map_or((None, None), |t| (Some(t.group), t.index));
                    if a.shell
                        .session
                        .move_doc_to_group(drag_id, &mut b.shell.session, group, index)
                        .is_some()
                    {
                        a.shell.tabs_changed();
                        b.shell.tabs_changed();
                        a.request_redraw();
                        b.request_redraw();
                        b.gfx.window.focus_window();
                        self.note_focus(dst);
                    }
                }
            }
            Outcome::TearOff(at) => self.tear_off(el, si, drag_id, at),
        }
        self.end_cross_drag();
        self.autosave.mark_changed(Instant::now());
        self.sync_menus();
        true
    }

    /// Moves tab `doc` of the window at `si` into a new window whose title
    /// bar opens under the screen point `at`.
    fn tear_off(
        &mut self,
        el: &ActiveEventLoop,
        si: usize,
        doc: crate::window::DocId,
        at: (f64, f64),
    ) {
        let src = &mut self.windows[si];
        let sf = src.gfx.window.scale_factor();
        let size: LogicalSize<f64> = src.gfx.window.inner_size().to_logical(sf);
        let src_id = src.id();
        let mut session = match src.shell.session.new_window_session() {
            Ok(s) => s,
            Err(e) => {
                app_event::log(&format!("new window: {e}"));
                return;
            }
        };
        if src
            .shell
            .session
            .move_doc_to_group(doc, &mut session, None, None)
            .is_none()
        {
            return;
        }
        src.shell.tabs_changed();
        src.request_redraw();
        let geometry = tab_drag::tear_off_geometry(at, (size.width, size.height));
        self.create_window(el, session, Some(src_id), Some(geometry));
    }

    /// Creates a window (surface, renderers, shell) around `session`.
    fn create_window(
        &mut self,
        el: &ActiveEventLoop,
        mut session: Session,
        near: Option<WindowId>,
        geometry: Option<crate::workspace::Geometry>,
    ) -> WindowId {
        wake_on_highlights(&mut session, &self.proxy);
        if let Some(h) = &self.plugins {
            session.set_plugin_host(h.clone());
        }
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
        if let Some(g) = geometry {
            attrs = attrs
                .with_inner_size(LogicalSize::new(g.w, g.h))
                .with_position(LogicalPosition::new(g.x, g.y));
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
        if !GPU_LOGGED.swap(true, std::sync::atomic::Ordering::Relaxed) {
            let i = adapter.get_info();
            crate::console::push(&format!(
                "GPU: {} ({:?}, {:?})",
                i.name, i.backend, i.device_type
            ));
        }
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
        ui.borrow_mut()
            .set_texture_loader(Some(crate::theme::texture_loader()));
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
            surface_failures: 0,
            retry_redraw: None,
        };
        ws.request_redraw();
        self.windows.push(ws);
        self.note_focus(id);
        self.sync_window_counts();
        id
    }

    /// Carries out what the window at `idx` asked for after its input:
    /// new windows, closing itself, quitting.
    fn after_input(&mut self, el: &ActiveEventLoop, idx: usize) {
        self.run_plugins(idx);
        self.check_waits();
        let id = self.windows[idx].id();
        let reqs = self.windows[idx].shell.take_app_requests();
        for r in reqs {
            match r {
                AppRequest::CheckForUpdates => match &self.updates.available {
                    // Known already: straight to the download page.
                    Some(r) => self.open_release_page(idx, &r.clone()),
                    None => {
                        let (_, url) = self.windows[idx].shell.session.update_settings();
                        self.start_update_check(url, true);
                        self.windows[idx]
                            .shell
                            .session
                            .push_message("Checking for updates\u{2026}".into());
                    }
                },
                AppRequest::InstallPackageControl => {
                    let session = &mut self.windows[idx].shell.session;
                    session.push_message("Installing Package Control\u{2026}".into());
                    let dir = session.dirs().installed();
                    let proxy = self.proxy.clone();
                    let spawned = std::thread::Builder::new()
                        .name("install-package-control".into())
                        .spawn(move || {
                            let r = crate::package_control::install(&dir);
                            let _ = proxy.send_event(AppEvent::PackageControlInstalled(r));
                        });
                    if spawned.is_err() {
                        app_event::log("cannot start the Package Control download");
                    }
                }
                AppRequest::InstallPython(version) => {
                    if self.installing_python {
                        self.windows[idx]
                            .shell
                            .session
                            .push_message("Python is already being installed".into());
                        continue;
                    }
                    let session = &mut self.windows[idx].shell.session;
                    session.push_message(format!(
                        "Installing Python {} (a download of a few MB)\u{2026}",
                        version.id()
                    ));
                    let local = session.dirs().local();
                    let proxy = self.proxy.clone();
                    let spawned = std::thread::Builder::new()
                        .name("install-python".into())
                        .spawn(move || {
                            let r = crate::python_install::install(&local, version);
                            let _ = proxy.send_event(AppEvent::PythonInstalled(version, r));
                        });
                    match spawned {
                        Ok(_) => self.installing_python = true,
                        Err(_) => app_event::log("cannot start the Python download"),
                    }
                }
                AppRequest::InstallNode => {
                    let session = &mut self.windows[idx].shell.session;
                    if self.installing_node {
                        session.push_message("Node.js is already being installed".into());
                        continue;
                    }
                    session.push_message(format!(
                        "Installing Node.js {} (a download of about 50 MB)\u{2026}",
                        crate::node_install::VERSION
                    ));
                    let local = session.dirs().local();
                    let proxy = self.proxy.clone();
                    let spawned = std::thread::Builder::new()
                        .name("install-node".into())
                        .spawn(move || {
                            let r = crate::node_install::install(&local);
                            let _ = proxy.send_event(AppEvent::NodeInstalled(r));
                        });
                    match spawned {
                        Ok(_) => self.installing_node = true,
                        Err(_) => app_event::log("cannot start the Node.js download"),
                    }
                }
                AppRequest::ToggleFullScreen => {
                    let w = &self.windows[idx].gfx.window;
                    let on = w.fullscreen().is_none();
                    w.set_fullscreen(on.then_some(Fullscreen::Borderless(None)));
                }
                AppRequest::NewWindow => {
                    match self.windows[idx].shell.session.new_window_session() {
                        Ok(s) => {
                            self.create_window(el, s, Some(id), None);
                        }
                        Err(e) => app_event::log(&format!("new window: {e}")),
                    }
                }
                AppRequest::EditSettings {
                    base_file,
                    user_file,
                    default,
                } => match self.windows[idx].shell.session.new_window_session() {
                    Ok(mut s) => {
                        s.edit_settings_here(base_file, user_file, default);
                        self.create_window(el, s, Some(id), None);
                    }
                    Err(e) => app_event::log(&format!("new window: {e}")),
                },
                AppRequest::OpenIn(path) => {
                    match self.windows[idx].shell.session.new_window_session() {
                        Ok(mut s) => {
                            if let Err(e) = s.open_here(&path) {
                                app_event::log(&format!("open {}: {e}", path.display()));
                            }
                            self.create_window(el, s, Some(id), None);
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
                    if i != idx && !o.shell.session.confirm_quit() {
                        others_ok = false;
                        break;
                    }
                }
                if others_ok {
                    self.persist_all();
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

    /// Brings the menu bar's states up to date with the focused window.
    fn sync_menus(&mut self) {
        let Some(i) = self.target_window() else {
            return;
        };
        let Some(bar) = self.menubar.as_mut() else {
            return;
        };
        let entries = self.windows[i].shell.main_menu_entries();
        bar.sync(&entries);
    }

    /// Runs the command of menu item `id` in the focused window.
    fn run_menu_item(&mut self, el: &ActiveEventLoop, id: &str) {
        let Some((cmd, args)) = self.menubar.as_ref().and_then(|b| b.action(id)) else {
            return;
        };
        let Some(i) = self.target_window() else {
            return;
        };
        self.windows[i].shell.run_command(&cmd, &args);
        self.after_input(el, i);
        self.sync_menus();
    }

    /// Starts the plugin host (once, after the first window opened) unless
    /// `HL_NO_PLUGINS` is set.
    fn start_plugins(&mut self) {
        if self.plugins.is_some()
            || self.windows.is_empty()
            || std::env::var_os("HL_NO_PLUGINS").is_some_and(|v| !v.is_empty())
        {
            return;
        }
        let (setting, modern_setting, local) = self.python_settings();
        let (legacy, modern) =
            crate::plugins::choose_interpreters(&setting, &modern_setting, &local);
        let ses = &self.windows[0].shell.session;
        let proxy = std::sync::Mutex::new(self.proxy.clone());
        let wake: hl_ipc::Wake = std::sync::Arc::new(move || {
            if let Ok(p) = proxy.lock() {
                let _ = p.send_event(AppEvent::Plugins);
            }
        });
        let mut host =
            crate::plugins::PluginHost::with_modern(ses.dirs().clone(), legacy, modern, wake);
        let mut ws = AppWorkspace::new(&mut self.windows, &self.focus_order);
        host.start(&mut ws);
        let host: crate::plugins::HostRef = std::rc::Rc::new(std::cell::RefCell::new(host));
        for w in &mut self.windows {
            w.shell.session.set_plugin_host(host.clone());
        }
        self.plugins = Some(host);
        self.hint_newer_python();
    }

    /// `python_interpreter` and `python_interpreter_modern` from the
    /// preferences, and the data folder's `Local`.
    fn python_settings(&self) -> (String, String, PathBuf) {
        let Some(w) = self.windows.first() else {
            return (String::new(), String::new(), PathBuf::new());
        };
        let prefs = w
            .shell
            .session
            .settings_store()
            .load_settings("Preferences");
        (
            prefs.get_str("python_interpreter", ""),
            prefs.get_str("python_interpreter_modern", ""),
            w.shell.session.dirs().local(),
        )
    }

    /// Says once (per list of packages) that packages ask for a newer Python
    /// than the one running them, and what to do about it.
    fn hint_newer_python(&mut self) {
        let Some(host) = self.plugins.clone() else {
            return;
        };
        let wanted = {
            let h = host.borrow();
            if h.has_modern() {
                Vec::new()
            } else {
                h.wants_newer_python().to_vec()
            }
        };
        if wanted.is_empty() || wanted == self.newer_hint {
            return;
        }
        let msg = format!(
            "{} ask{} for Python 3.9 or newer but run on an older one: \
             \"Install Python\u{2026}\" in the command palette adds 3.15",
            wanted.join(", "),
            if wanted.len() == 1 { "s" } else { "" }
        );
        self.newer_hint = wanted;
        if let Some(w) = self.windows.first_mut() {
            w.shell.session.push_message(msg);
        }
    }

    /// Hands commands no native handler knew (in window `idx`) to plugins,
    /// then tells plugins what changed.
    fn run_plugins(&mut self, idx: usize) {
        let unknown = self.windows[idx].shell.session.take_unknown_commands();
        let key = self.windows[idx].shell.session.key();
        let Some(host) = self.plugins.clone() else {
            for (name, ..) in unknown {
                app_event::log(&format!("unimplemented command {name}"));
            }
            return;
        };
        let mut host = host.borrow_mut();
        let mut ws = AppWorkspace::new(&mut self.windows, &self.focus_order);
        for (name, args, doc) in unknown {
            if !host.run_command(&mut ws, key, Some(doc), &name, &args) {
                app_event::log(&format!("unimplemented command {name}"));
            }
        }
        host.after_input(&mut ws);
        for w in self.windows.iter_mut() {
            if w.shell.take_plugin_redraw() {
                w.request_redraw();
            }
        }
    }

    /// Runs the plugin hosts on the Pythons they now have after `version`
    /// was installed; the status message to show.
    fn use_python(&mut self, version: crate::python_install::Version) -> String {
        use crate::python_install::Version;
        let id = version.id();
        let Some(host) = self.plugins.clone() else {
            // Plugins are off, or the app has not started its host yet.
            self.start_plugins();
            return if self.plugins.is_some() {
                format!("Python {id} installed, plugins started")
            } else {
                format!("Python {id} installed (plugins are disabled)")
            };
        };
        let (setting, modern_setting, local) = self.python_settings();
        let env_set = |k: &str| std::env::var_os(k).is_some_and(|v| !v.is_empty());
        if !setting.is_empty() || env_set("HL_PYTHON") {
            return format!(
                "Python {id} installed; plugins keep using the interpreter set in \
                 python_interpreter / HL_PYTHON"
            );
        }
        let (legacy, modern) =
            crate::plugins::choose_interpreters(&setting, &modern_setting, &local);
        let up = {
            let mut host = host.borrow_mut();
            let mut ws = AppWorkspace::new(&mut self.windows, &self.focus_order);
            let up = host.reconfigure(&mut ws, legacy, modern);
            host.after_input(&mut ws);
            up
        };
        self.newer_hint.clear();
        self.hint_newer_python();
        match (up, version) {
            (false, _) => {
                format!("Python {id} installed, but a plugin host did not start (see the console)")
            }
            (true, Version::V3_15) => format!(
                "Python {id} installed; packages that ask for Python 3.9 or newer run on it"
            ),
            (true, Version::V3_8) => format!("Python {id} installed, plugins restarted on it"),
        }
    }

    /// Has the running plugin host load packages that were just installed.
    /// False when there is no host or it failed.
    fn reconcile_plugins(&mut self) -> bool {
        let Some(host) = self.plugins.clone() else {
            return false;
        };
        let ok = {
            let mut host = host.borrow_mut();
            let mut ws = AppWorkspace::new(&mut self.windows, &self.focus_order);
            let ok = host.reconcile(&mut ws);
            host.after_input(&mut ws);
            ok
        };
        for w in self.windows.iter_mut() {
            w.shell.invalidate();
            w.request_redraw();
        }
        self.hint_newer_python();
        ok
    }

    /// Serves the plugin host after its reader thread woke the loop.
    fn poll_plugins(&mut self) {
        let Some(host) = self.plugins.clone() else {
            return;
        };
        {
            let mut host = host.borrow_mut();
            let mut ws = AppWorkspace::new(&mut self.windows, &self.focus_order);
            host.poll(&mut ws);
            host.after_input(&mut ws);
        }
        // Plugin commands a plugin ran from a timer or thread (e.g.
        // `sublime.run_command("install_packages")`) wait in the unknown
        // queue; without user input nothing else would hand them over.
        for i in 0..self.windows.len() {
            if self.windows[i].shell.session.has_unknown_commands() {
                self.run_plugins(i);
            }
        }
        for w in self.windows.iter_mut() {
            if w.shell.take_plugin_redraw() {
                w.request_redraw();
            }
        }
    }

    /// Closes the window `id`; the app exits with its last window.
    fn close_window(&mut self, el: &ActiveEventLoop, id: WindowId) {
        self.autosave.mark_changed(Instant::now());
        if let Some(i) = self.index_of(id) {
            if self.windows.len() == 1 {
                self.persist_all();
            } else {
                self.windows[i].shell.session.save_workspace();
            }
            self.windows.remove(i);
            self.sync_window_counts();
        }
        self.check_waits();
        self.focus_order.retain(|&w| w != id);
        if self.drag_src == Some(id) || self.drag_hover == Some(id) {
            self.drag_src = None;
            self.drag_hover = None;
            if let Some(g) = &mut self.ghost {
                g.hide();
            }
        }
        if self.last_focused == Some(id) {
            self.last_focused = self
                .focus_order
                .first()
                .copied()
                .or_else(|| self.windows.first().map(WindowState::id));
        }
        if self.windows.is_empty() {
            el.exit();
        }
    }
}

impl ApplicationHandler<AppEvent> for App {
    fn user_event(&mut self, el: &ActiveEventLoop, ev: AppEvent) {
        let _slow = app_event::Slow::start(|| format!("user event {ev:?}"));
        match ev {
            AppEvent::HighlightsReady => {
                // Background opens (and the like) finish here.
                self.autosave.mark_changed(Instant::now());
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
                self.autosave.mark_changed(Instant::now());
                if let Some(i) = self.target_window() {
                    self.windows[i].shell.open_files(&paths);
                    self.after_input(el, i);
                    self.sync_menus();
                }
            }
            AppEvent::Menu(id) => {
                self.autosave.mark_changed(Instant::now());
                self.run_menu_item(el, &id);
            }
            AppEvent::Plugins => self.poll_plugins(),
            AppEvent::Remote(inc) => {
                if self.windows.is_empty() {
                    self.pending_remote.push(inc);
                } else {
                    self.handle_remote(el, inc);
                }
            }
            AppEvent::PackageControlInstalled(result) => {
                app_event::log(&format!("package control: {result:?}"));
                if let Some(i) = self.target_window() {
                    let loaded = result.is_ok() && self.reconcile_plugins();
                    let msg = match result {
                        Ok(_) if loaded => "Package Control installed".into(),
                        Ok(_) => "Package Control installed: restart Hyperlime to load it".into(),
                        Err(e) => format!("Package Control: {e}"),
                    };
                    self.windows[i].shell.session.push_message(msg);
                    self.windows[i].shell.invalidate();
                    self.windows[i].request_redraw();
                }
            }
            AppEvent::PythonInstalled(version, result) => {
                self.installing_python = false;
                app_event::log(&format!("install python {}: {result:?}", version.id()));
                let msg = match result {
                    Ok(_) => self.use_python(version),
                    Err(e) => format!("Install Python {}: {e}", version.id()),
                };
                if let Some(i) = self.target_window() {
                    self.windows[i].shell.session.push_message(msg);
                    self.windows[i].shell.invalidate();
                    self.windows[i].request_redraw();
                }
            }
            AppEvent::NodeInstalled(result) => {
                self.installing_node = false;
                app_event::log(&format!("install node: {result:?}"));
                let msg = match result {
                    Ok(_) => format!(
                        "Node.js {} installed: new agent chats can use it",
                        crate::node_install::VERSION
                    ),
                    Err(e) => format!("Install Node.js: {e}"),
                };
                if let Some(i) = self.target_window() {
                    self.windows[i].shell.session.push_message(msg);
                    self.windows[i].shell.invalidate();
                    self.windows[i].request_redraw();
                }
            }
            AppEvent::UpdateChecked { outcome, manual } => {
                self.updates.running = false;
                app_event::log(&format!("update check: {outcome:?}"));
                if let crate::update::Outcome::Available(r) = &outcome {
                    self.updates.available = Some(r.clone());
                }
                if let Some(i) = self.target_window() {
                    match (&outcome, manual) {
                        (crate::update::Outcome::Available(r), true) => {
                            self.open_release_page(i, &r.clone());
                        }
                        _ => {
                            if let Some(m) = crate::update::message(&outcome, manual) {
                                self.windows[i].shell.session.push_message(m);
                            }
                        }
                    }
                    self.windows[i].shell.invalidate();
                    self.windows[i].request_redraw();
                }
            }
            AppEvent::MemoryWarning => {
                for w in &mut self.windows {
                    w.shell.invalidate();
                    w.request_redraw();
                }
            }
            AppEvent::SettingsChanged => {
                for w in &mut self.windows {
                    if w.shell.reload_settings() {
                        w.shell.invalidate();
                        w.request_redraw();
                    }
                }
                // A settings file changed on disk: plugins' on_change
                // callbacks (and package loading) recheck every object.
                if let Some(host) = &self.plugins {
                    host.borrow_mut().notify(
                        "event",
                        serde_json::json!({"name": "settings_changed", "target": null}),
                    );
                }
            }
        }
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        let _slow = app_event::Slow::start(|| "about_to_wait".to_owned());
        if self.windows.is_empty() {
            return;
        }
        let now = Instant::now();
        let mut next: Option<Instant> = None;
        for w in &mut self.windows {
            let t = w.shell.tick(now);
            // A frame that got no surface texture is tried again.
            let retry = w.retry_redraw.filter(|&at| at > now);
            if t.redraw || (w.retry_redraw.is_some() && retry.is_none()) {
                w.retry_redraw = None;
                w.request_redraw();
            }
            let t_next = match (t.next, retry) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
            next = match (next, t_next) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
        }
        self.autosave_tick(now);
        let next = Some(self.autosave.next_deadline())
            .into_iter()
            .chain(next)
            .min();
        el.set_control_flow(match next {
            Some(at) => ControlFlow::WaitUntil(at),
            None => ControlFlow::Wait,
        });
    }

    fn exiting(&mut self, _el: &ActiveEventLoop) {
        if let Some(p) = &self.plugins {
            p.borrow_mut().shutdown();
        }
    }

    fn resumed(&mut self, el: &ActiveEventLoop) {
        if let Some(session) = self.initial.take() {
            let restore = self.restore.take();
            let launch = std::mem::take(&mut self.launch);
            self.open_initial_windows(el, session, restore, &launch);
            crate::console::push(&format!("startup time: {:.4}", crate::console::elapsed()));
            self.start_plugins();
            for inc in std::mem::take(&mut self.pending_remote) {
                self.handle_remote(el, inc);
            }
            let proxy = std::sync::Mutex::new(self.proxy.clone());
            self.menubar = Some(MenuBar::new(move |id| {
                if let Ok(p) = proxy.lock() {
                    let _ = p.send_event(AppEvent::Menu(id));
                }
            }));
            self.sync_menus();
        }
    }

    fn window_event(&mut self, el: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        let _slow = app_event::Slow::start(|| format!("window event {event:?}"));
        if let Some(g) = &mut self.ghost
            && g.id() == id
        {
            if matches!(event, WindowEvent::RedrawRequested) {
                g.render();
            }
            return;
        }
        let Some(idx) = self.index_of(id) else { return };
        match event {
            WindowEvent::CloseRequested => {
                if self.windows[idx].shell.session.confirm_close_window() {
                    self.close_window(el, id);
                }
                return;
            }
            WindowEvent::DroppedFile(path) => {
                // Dropped from Finder or Explorer: files open in tabs,
                // folders join the sidebar, projects open (winit reports
                // each item of a multi-item drop separately).
                self.autosave.mark_changed(Instant::now());
                self.windows[idx].shell.open_files(&[path]);
                self.after_input(el, idx);
                self.sync_menus();
                return;
            }
            WindowEvent::Focused(true) => {
                self.note_focus(id);
                // Commits or checkouts may have happened meanwhile.
                self.windows[idx].shell.session.refresh_vcs();
                self.autosave.mark_changed(Instant::now());
                self.sync_menus();
                return;
            }
            WindowEvent::RedrawRequested => {
                self.windows[idx].redraw();
                if !PAINTED.swap(true, std::sync::atomic::Ordering::Relaxed) {
                    crate::console::push(&format!(
                        "first paint time: {:.4}",
                        crate::console::elapsed()
                    ));
                }
                return;
            }
            _ => {}
        }
        let w = &mut self.windows[idx];
        match event {
            WindowEvent::Resized(size) => {
                w.resize(size);
                self.autosave.mark_changed(Instant::now());
            }
            WindowEvent::Moved(_) => self.autosave.mark_changed(Instant::now()),
            // Frames are skipped while the window cannot be seen (see
            // `surface`); show the current state once it can.
            WindowEvent::Occluded(false) => w.request_redraw(),
            WindowEvent::ScaleFactorChanged { .. } => {
                let size = w.gfx.window.inner_size();
                w.resize(size);
            }
            WindowEvent::ModifiersChanged(m) => w.modifiers = m.state(),
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                w.handle_key(&event);
                self.track_tab_drag(id);
                self.autosave.mark_changed(Instant::now());
                self.after_input(el, idx);
                self.sync_menus();
            }
            WindowEvent::Ime(Ime::Preedit(text, cursor)) => {
                w.shell.set_ime_preedit(Preedit::from_ime(&text, cursor));
                w.request_redraw();
            }
            WindowEvent::Ime(Ime::Commit(s)) => {
                w.shell.commit_text(&s);
                self.autosave.mark_changed(Instant::now());
                self.after_input(el, idx);
                self.sync_menus();
            }
            WindowEvent::Ime(Ime::Disabled) => w.shell.set_ime_preedit(None),
            WindowEvent::Focused(false) => {
                w.shell.focus_lost();
                self.track_tab_drag(id);
            }
            WindowEvent::CursorMoved { position, .. } => {
                w.mouse_pos = (position.x as f32, position.y as f32);
                w.shell.pointer_moved(w.mouse_pos.0, w.mouse_pos.1);
                w.update_cursor();
                if self.drag_src.is_some() || self.windows[idx].shell.tab_drag_id().is_some() {
                    self.ensure_ghost(el);
                }
                self.track_tab_drag(id);
                self.after_input(el, idx);
            }
            WindowEvent::CursorLeft { .. } => {
                w.shell.pointer_left();
                w.request_redraw();
            }
            WindowEvent::MouseInput { state, button, .. } => {
                let Some(b) = ui_button(button) else { return };
                if state == ElementState::Released
                    && b == UiButton::Left
                    && self.release_tab_drag(el, id)
                {
                    return;
                }
                let w = &mut self.windows[idx];
                let mods = keymap::modifiers(w.modifiers);
                let (x, y) = w.mouse_pos;
                match state {
                    ElementState::Pressed => w.shell.pointer_down(x, y, b, mods),
                    ElementState::Released => w.shell.pointer_up(x, y, b, mods),
                }
                self.autosave.mark_changed(Instant::now());
                w.update_cursor();
                if state == ElementState::Released {
                    // A drop the shell handled itself: the drag is over, so
                    // the ghost goes away.
                    self.track_tab_drag(id);
                }
                self.after_input(el, idx);
                if state == ElementState::Released {
                    self.sync_menus();
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let lh = w.shell.line_height_px();
                let (dx, dy) = match delta {
                    MouseScrollDelta::LineDelta(x, y) => (x * lh * 3.0, y * lh * 3.0),
                    MouseScrollDelta::PixelDelta(p) => (p.x as f32, p.y as f32),
                };
                w.shell.scroll(w.mouse_pos.0, w.mouse_pos.1, dx, dy);
                self.autosave.mark_changed(Instant::now());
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
