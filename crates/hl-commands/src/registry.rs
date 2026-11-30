//! The command registry and dispatcher.

use crate::macros::{Macro, MacroError, MacroStep};
use serde_json::Value;
use std::collections::HashMap;

/// What a command reports after running.
#[derive(Debug, Clone, PartialEq)]
pub enum CommandOutcome {
    /// The command ran.
    Handled,
    /// The command ran and produced text for the clipboard.
    Clipboard(String),
    /// The command failed (typically invalid arguments).
    Error(String),
}

/// A command against a context of type `C`.
///
/// Only [`run`](Command::run) is required. The query methods feed menus, the
/// command palette and keymap contexts.
pub trait Command<C: ?Sized> {
    /// Executes the command.
    fn run(&mut self, ctx: &mut C, args: &Value) -> CommandOutcome;
    /// Whether the command can run now. Default: true.
    fn is_enabled(&self, _ctx: &C, _args: &Value) -> bool {
        true
    }
    /// Whether the command is shown in menus/palette. Default: true.
    fn is_visible(&self, _ctx: &C, _args: &Value) -> bool {
        true
    }
    /// Checked state for checkbox menu items. Default: false.
    fn is_checked(&self, _ctx: &C, _args: &Value) -> bool {
        false
    }
    /// Caption override for the palette/menus. Default: none.
    fn description(&self, _ctx: &C, _args: &Value) -> Option<String> {
        None
    }
}

/// An application-scope command (context `A`).
pub type ApplicationCommand<A> = dyn Command<A>;
/// A window-scope command (context `W`).
pub type WindowCommand<W> = dyn Command<W>;
/// A text-scope command, run against a view (context `T`).
pub type TextCommand<T> = dyn Command<T>;

/// Adapts a closure into a [`Command`] with default query methods.
pub struct FnCommand<F>(pub F);

impl<F> std::fmt::Debug for FnCommand<F> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("FnCommand")
    }
}

impl<C: ?Sized, F: FnMut(&mut C, &Value) -> CommandOutcome> Command<C> for FnCommand<F> {
    fn run(&mut self, ctx: &mut C, args: &Value) -> CommandOutcome {
        (self.0)(ctx, args)
    }
}

/// Command scope, in lookup priority order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Scope {
    /// Runs against a view.
    Text,
    /// Runs against a window.
    Window,
    /// Runs against the application.
    Application,
}

/// Mutable contexts handed to [`Registry::run`].
#[derive(Debug)]
pub struct Ctx<'a, A, W, T> {
    /// The application context.
    pub app: &'a mut A,
    /// The window context.
    pub window: &'a mut W,
    /// The active view, if any. Without one, text commands are not found.
    pub view: Option<&'a mut T>,
    /// Id of the window (for `last_command` tracking).
    pub window_id: u64,
    /// Id of the active view (for `last_command` tracking).
    pub view_id: Option<u64>,
}

impl<'a, A, W, T> Ctx<'a, A, W, T> {
    /// Borrows this context immutably for queries.
    pub fn env(&self) -> Env<'_, A, W, T> {
        Env {
            app: self.app,
            window: self.window,
            view: self.view.as_deref(),
        }
    }
}

/// Immutable contexts used to query enabled/visible/checked state.
#[derive(Debug)]
pub struct Env<'a, A, W, T> {
    /// The application context.
    pub app: &'a A,
    /// The window context.
    pub window: &'a W,
    /// The active view, if any.
    pub view: Option<&'a T>,
}

impl<A, W, T> Clone for Env<'_, A, W, T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<A, W, T> Copy for Env<'_, A, W, T> {}

/// State of a command in a given environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandState {
    /// Scope the name resolved to.
    pub scope: Scope,
    /// Result of `is_enabled`.
    pub enabled: bool,
    /// Result of `is_visible`.
    pub visible: bool,
    /// Result of `is_checked`.
    pub checked: bool,
    /// Result of `description`.
    pub description: Option<String>,
}

/// A listener's verdict on a command about to run.
#[derive(Debug, Clone, PartialEq)]
pub enum Hook {
    /// Leave the command alone (ask the next listener).
    Pass,
    /// Run this command instead (same scope as the original). No further
    /// listeners are consulted.
    Replace {
        /// Replacement command name.
        name: String,
        /// Replacement arguments.
        args: Value,
    },
    /// Do not run anything.
    Cancel,
}

/// Observes and rewrites commands, like Sublime's `EventListener`
/// `on_text_command` / `on_window_command` / `on_post_*_command`.
pub trait CommandListener<W, T> {
    /// Called before a text command runs.
    fn on_text_command(&mut self, _window: &W, _view: &T, _name: &str, _args: &Value) -> Hook {
        Hook::Pass
    }
    /// Called before a window command runs.
    fn on_window_command(&mut self, _window: &W, _name: &str, _args: &Value) -> Hook {
        Hook::Pass
    }
    /// Called after a text command ran without error.
    fn on_post_text_command(&mut self, _window: &W, _view: &T, _name: &str, _args: &Value) {}
    /// Called after a window command ran without error.
    fn on_post_window_command(&mut self, _window: &W, _name: &str, _args: &Value) {}
}

/// Result of [`Registry::run`].
#[derive(Debug, Clone, PartialEq)]
pub enum Dispatch {
    /// No command with that name is available in any scope.
    Unknown,
    /// A listener cancelled the command.
    Cancelled,
    /// A command ran (possibly a listener's replacement).
    Ran {
        /// Scope it ran in.
        scope: Scope,
        /// Name actually run (after any rewrite).
        name: String,
        /// What the command reported.
        outcome: CommandOutcome,
    },
}

type Last = (String, Value);

/// Registry of commands in three scopes, generic over context types.
///
/// # Lookup order
///
/// Name lookup tries **Text** (only when there is an active view), then
/// **Window**, then **Application**; the first scope that has the name wins.
/// This mirrors `Window.run_command`, which can reach the active view's text
/// commands and falls through to application commands, and key bindings, which
/// resolve against view, window and application in turn. A name registered in
/// two scopes is therefore shadowed by the narrower one.
///
/// # Hooks
///
/// For a Text/Window command, listeners' `on_text_command`/`on_window_command`
/// run in registration order; the first non-[`Hook::Pass`] verdict wins. A
/// replacement is looked up in the *same* scope (unknown there gives
/// [`Dispatch::Unknown`]) and does not re-trigger listeners. After a
/// successful run the matching `on_post_*` hooks run with the final name and
/// arguments. Application commands have no hooks, as in Sublime.
pub struct Registry<A, W, T> {
    app: HashMap<String, Box<ApplicationCommand<A>>>,
    window: HashMap<String, Box<WindowCommand<W>>>,
    text: HashMap<String, Box<TextCommand<T>>>,
    listeners: Vec<Box<dyn CommandListener<W, T>>>,
    last_text: HashMap<u64, Last>,
    last_window: HashMap<u64, Last>,
    last_app: Option<Last>,
    recording: Option<Vec<MacroStep>>,
    recorded: Option<Macro>,
    playing: bool,
}

impl<A, W, T> std::fmt::Debug for Registry<A, W, T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Registry")
            .field("application", &self.app.len())
            .field("window", &self.window.len())
            .field("text", &self.text.len())
            .field("recording", &self.recording.is_some())
            .finish()
    }
}

impl<A, W, T> Default for Registry<A, W, T> {
    fn default() -> Self {
        Self::new()
    }
}

/// Commands that control recording itself are never recorded.
const UNRECORDED: &[&str] = &[
    "toggle_record_macro",
    "run_macro",
    "run_macro_file",
    "save_macro",
];

impl<A, W, T> Registry<A, W, T> {
    /// Creates an empty registry.
    pub fn new() -> Self {
        Self {
            app: HashMap::new(),
            window: HashMap::new(),
            text: HashMap::new(),
            listeners: Vec::new(),
            last_text: HashMap::new(),
            last_window: HashMap::new(),
            last_app: None,
            recording: None,
            recorded: None,
            playing: false,
        }
    }

    /// Registers an application command, replacing any with the same name.
    pub fn register_application(&mut self, name: &str, cmd: Box<ApplicationCommand<A>>) {
        self.app.insert(name.to_owned(), cmd);
    }
    /// Registers a window command, replacing any with the same name.
    pub fn register_window(&mut self, name: &str, cmd: Box<WindowCommand<W>>) {
        self.window.insert(name.to_owned(), cmd);
    }
    /// Registers a text command, replacing any with the same name.
    pub fn register_text(&mut self, name: &str, cmd: Box<TextCommand<T>>) {
        self.text.insert(name.to_owned(), cmd);
    }
    /// Adds a listener; listeners are consulted in registration order.
    pub fn add_listener(&mut self, l: Box<dyn CommandListener<W, T>>) {
        self.listeners.push(l);
    }

    /// Names of all registered commands in a scope, sorted.
    pub fn names(&self, scope: Scope) -> Vec<&str> {
        let mut v: Vec<&str> = match scope {
            Scope::Text => self.text.keys().map(String::as_str).collect(),
            Scope::Window => self.window.keys().map(String::as_str).collect(),
            Scope::Application => self.app.keys().map(String::as_str).collect(),
        };
        v.sort_unstable();
        v
    }

    /// Resolves `name` to a scope using the lookup order above.
    pub fn scope_of(&self, name: &str, has_view: bool) -> Option<Scope> {
        if has_view && self.text.contains_key(name) {
            Some(Scope::Text)
        } else if self.window.contains_key(name) {
            Some(Scope::Window)
        } else if self.app.contains_key(name) {
            Some(Scope::Application)
        } else {
            None
        }
    }

    /// True if `name` is registered in any scope.
    pub fn contains(&self, name: &str) -> bool {
        self.text.contains_key(name)
            || self.window.contains_key(name)
            || self.app.contains_key(name)
    }

    /// Queries enabled/visible/checked/description; `None` if unknown.
    pub fn query(&self, env: &Env<'_, A, W, T>, name: &str, args: &Value) -> Option<CommandState> {
        let scope = self.scope_of(name, env.view.is_some())?;
        macro_rules! state {
            ($c:expr, $ctx:expr) => {{
                let (c, ctx) = ($c, $ctx);
                CommandState {
                    scope,
                    enabled: c.is_enabled(ctx, args),
                    visible: c.is_visible(ctx, args),
                    checked: c.is_checked(ctx, args),
                    description: c.description(ctx, args),
                }
            }};
        }
        Some(match scope {
            Scope::Text => {
                let view = env.view?;
                state!(self.text.get(name)?, view)
            }
            Scope::Window => state!(self.window.get(name)?, env.window),
            Scope::Application => state!(self.app.get(name)?, env.app),
        })
    }

    /// `is_enabled` for a command; unknown commands are not enabled.
    pub fn is_enabled(&self, env: &Env<'_, A, W, T>, name: &str, args: &Value) -> bool {
        self.query(env, name, args).is_some_and(|s| s.enabled)
    }
    /// `is_visible` for a command; unknown commands are not visible.
    pub fn is_visible(&self, env: &Env<'_, A, W, T>, name: &str, args: &Value) -> bool {
        self.query(env, name, args).is_some_and(|s| s.visible)
    }
    /// `is_checked` for a command; unknown commands are unchecked.
    pub fn is_checked(&self, env: &Env<'_, A, W, T>, name: &str, args: &Value) -> bool {
        self.query(env, name, args).is_some_and(|s| s.checked)
    }
    /// `description` for a command, if it provides one.
    pub fn description(&self, env: &Env<'_, A, W, T>, name: &str, args: &Value) -> Option<String> {
        self.query(env, name, args).and_then(|s| s.description)
    }

    /// Name and arguments of the last successful text command in a view.
    pub fn last_command(&self, view_id: u64) -> Option<(&str, &Value)> {
        self.last_text.get(&view_id).map(|(n, a)| (n.as_str(), a))
    }
    /// Name and arguments of the last successful window command in a window.
    pub fn last_window_command(&self, window_id: u64) -> Option<(&str, &Value)> {
        self.last_window
            .get(&window_id)
            .map(|(n, a)| (n.as_str(), a))
    }
    /// Name and arguments of the last successful application command.
    pub fn last_application_command(&self) -> Option<(&str, &Value)> {
        self.last_app.as_ref().map(|(n, a)| (n.as_str(), a))
    }
    /// Forgets history for a closed view.
    pub fn forget_view(&mut self, view_id: u64) {
        self.last_text.remove(&view_id);
    }
    /// Forgets history for a closed window.
    pub fn forget_window(&mut self, window_id: u64) {
        self.last_window.remove(&window_id);
    }

    /// Runs `name` with `args`, resolving the scope by the lookup order.
    pub fn run(&mut self, ctx: &mut Ctx<'_, A, W, T>, name: &str, args: &Value) -> Dispatch {
        match self.scope_of(name, ctx.view.is_some()) {
            Some(scope) => self.run_in(scope, ctx, name, args),
            None => Dispatch::Unknown,
        }
    }

    /// Runs `name` in one specific scope (no fallback), with hooks, history
    /// and macro recording.
    pub fn run_in(
        &mut self,
        scope: Scope,
        ctx: &mut Ctx<'_, A, W, T>,
        name: &str,
        args: &Value,
    ) -> Dispatch {
        let has = match scope {
            Scope::Text => ctx.view.is_some() && self.text.contains_key(name),
            Scope::Window => self.window.contains_key(name),
            Scope::Application => self.app.contains_key(name),
        };
        if !has {
            return Dispatch::Unknown;
        }
        let mut name = name.to_owned();
        let mut args = args.clone();

        let verdict = match scope {
            Scope::Text => ctx
                .view
                .as_deref()
                .map(|view| {
                    self.listeners
                        .iter_mut()
                        .map(|l| l.on_text_command(&*ctx.window, view, &name, &args))
                })
                .into_iter()
                .flatten()
                .find(|h| *h != Hook::Pass),
            Scope::Window => self
                .listeners
                .iter_mut()
                .map(|l| l.on_window_command(&*ctx.window, &name, &args))
                .find(|h| *h != Hook::Pass),
            Scope::Application => None,
        };
        match verdict {
            Some(Hook::Cancel) => return Dispatch::Cancelled,
            Some(Hook::Replace { name: n, args: a }) => {
                name = n;
                args = a;
            }
            _ => {}
        }

        let outcome = match scope {
            Scope::Text => match (ctx.view.as_deref_mut(), self.text.get_mut(&name)) {
                (Some(view), Some(c)) => c.run(view, &args),
                _ => return Dispatch::Unknown,
            },
            Scope::Window => match self.window.get_mut(&name) {
                Some(c) => c.run(&mut *ctx.window, &args),
                None => return Dispatch::Unknown,
            },
            Scope::Application => match self.app.get_mut(&name) {
                Some(c) => c.run(&mut *ctx.app, &args),
                None => return Dispatch::Unknown,
            },
        };

        if !matches!(outcome, CommandOutcome::Error(_)) {
            let last = (name.clone(), args.clone());
            match scope {
                Scope::Text => {
                    if let Some(id) = ctx.view_id {
                        self.last_text.insert(id, last);
                    }
                    self.record(&name, &args);
                    if let Some(view) = ctx.view.as_deref() {
                        for l in &mut self.listeners {
                            l.on_post_text_command(&*ctx.window, view, &name, &args);
                        }
                    }
                }
                Scope::Window => {
                    self.last_window.insert(ctx.window_id, last);
                    for l in &mut self.listeners {
                        l.on_post_window_command(&*ctx.window, &name, &args);
                    }
                }
                Scope::Application => self.last_app = Some(last),
            }
        }
        Dispatch::Ran {
            scope,
            name,
            outcome,
        }
    }

    // ---- macros -------------------------------------------------------

    /// Starts recording if idle, otherwise stops and stores the recording as
    /// the current macro. Returns true when recording is now active.
    pub fn toggle_record_macro(&mut self) -> bool {
        match self.recording.take() {
            Some(steps) => {
                self.recorded = Some(Macro { steps });
                false
            }
            None => {
                self.recording = Some(Vec::new());
                true
            }
        }
    }
    /// True while recording.
    pub fn is_recording(&self) -> bool {
        self.recording.is_some()
    }
    /// The last completed recording (or one set with [`set_macro`](Self::set_macro)).
    pub fn recorded_macro(&self) -> Option<&Macro> {
        self.recorded.as_ref()
    }
    /// Replaces the current macro (e.g. after loading a `.sublime-macro`).
    pub fn set_macro(&mut self, m: Macro) {
        self.recorded = Some(m);
    }
    /// `save_macro` semantics: the current macro as `.sublime-macro` JSON.
    pub fn save_macro_json(&self) -> Option<String> {
        self.recorded.as_ref().map(Macro::to_json_string)
    }

    fn record(&mut self, name: &str, args: &Value) {
        if self.playing || UNRECORDED.contains(&name) {
            return;
        }
        if let Some(steps) = &mut self.recording {
            crate::macros::push_coalescing(steps, name, args);
        }
    }

    /// Runs every step of `m` as a text command on the active view, stopping
    /// at the first failure. Steps cancelled by a listener are skipped.
    /// Playback is not recorded. Returns the number of steps that ran.
    pub fn run_macro(
        &mut self,
        ctx: &mut Ctx<'_, A, W, T>,
        m: &Macro,
    ) -> Result<usize, MacroError> {
        if ctx.view.is_none() {
            return Err(MacroError::NoView);
        }
        self.playing = true;
        let mut ran = 0;
        let mut result = Ok(());
        for (index, step) in m.steps.iter().enumerate() {
            match self.run_in(Scope::Text, ctx, &step.command, &step.args) {
                Dispatch::Unknown => {
                    result = Err(MacroError::Unknown {
                        index,
                        name: step.command.clone(),
                    });
                    break;
                }
                Dispatch::Cancelled => {}
                Dispatch::Ran {
                    outcome: CommandOutcome::Error(message),
                    ..
                } => {
                    result = Err(MacroError::Failed { index, message });
                    break;
                }
                Dispatch::Ran { .. } => ran += 1,
            }
        }
        self.playing = false;
        result.map(|()| ran)
    }

    /// Runs the current macro; see [`run_macro`](Self::run_macro).
    pub fn run_recorded_macro(&mut self, ctx: &mut Ctx<'_, A, W, T>) -> Result<usize, MacroError> {
        match self.recorded.clone() {
            Some(m) => self.run_macro(ctx, &m),
            None => Ok(0),
        }
    }
}
