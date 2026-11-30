//! The command registry of the app: every hl-view text command, the
//! settings commands, and the window commands the app implements.
//!
//! Window commands never touch the document themselves (the registry hands
//! them only the [`WindowCtx`]): they queue a [`Request`] that the
//! [`Session`](crate::session::Session) carries out right after the dispatch,
//! when it can reach the document, the registry and the dialogs.

use hl_commands::{Command, CommandOutcome, FnCommand, Registry};
use hl_view::CommandResult;
use serde_json::{Value, json};

use crate::document::Document;

/// The registry type: no application context, a window context, documents as
/// the text target.
pub type Reg = Registry<(), WindowCtx, Document>;

/// Work a window command asks the session to do.
#[derive(Debug, Clone, PartialEq)]
pub enum Request {
    /// Save the document (Save As when it has no path).
    Save,
    /// Always ask for a path.
    SaveAs,
    /// Close the window (single window: quits).
    Close,
    /// Quit.
    Exit,
    /// Replace the document by an empty one.
    NewFile,
    /// Show the open dialog.
    PromptOpen,
    /// Open a path.
    OpenFile(String),
    /// Play a `.sublime-macro` (`res://Packages/...`, `Packages/...` or a path).
    RunMacroFile(String),
    /// Start or stop macro recording.
    ToggleRecordMacro,
    /// Play the recorded macro.
    RunMacro,
    /// Save the recorded macro (optional name or file).
    SaveMacro(Option<String>),
    /// Open a user settings file (`${packages}` is expanded).
    EditSettings(Option<String>),
}

/// State the window commands act on.
#[derive(Debug, Default)]
pub struct WindowCtx {
    /// Queued work.
    pub requests: Vec<Request>,
    /// Font size from the settings.
    pub font_size: f32,
    /// Zoom set by the font size commands; reset by `reset_font_size`.
    pub font_override: Option<f32>,
}

const MIN_FONT: f32 = 6.0;
const MAX_FONT: f32 = 72.0;

/// Adapter: an hl-view command by name.
struct ViewCommand(&'static str);

impl Command<Document> for ViewCommand {
    fn run(&mut self, doc: &mut Document, args: &Value) -> CommandOutcome {
        match doc.run_command(self.0, args) {
            CommandResult::Handled => CommandOutcome::Handled,
            CommandResult::Clipboard(t) => CommandOutcome::Clipboard(t),
            CommandResult::Unknown => CommandOutcome::Error(format!("unknown command {}", self.0)),
            CommandResult::Error(e) => CommandOutcome::Error(e),
        }
    }
}

/// `toggle_setting` / `set_setting`: write the view-local layer of the
/// layered settings (any key), and update the editing model for the keys
/// hl-view knows.
struct SettingCommand {
    toggle: bool,
}

const VIEW_KEYS: &[&str] = &[
    "word_wrap",
    "translate_tabs_to_spaces",
    "auto_indent",
    "tab_size",
    "wrap_width",
];

impl Command<Document> for SettingCommand {
    fn run(&mut self, doc: &mut Document, args: &Value) -> CommandOutcome {
        let Some(name) = args.get("setting").and_then(Value::as_str) else {
            return CommandOutcome::Error("missing \"setting\"".into());
        };
        let Some(vs) = doc.settings().cloned() else {
            let cmd = if self.toggle {
                "toggle_setting"
            } else {
                "set_setting"
            };
            return match doc.run_command(cmd, args) {
                CommandResult::Error(e) => CommandOutcome::Error(e),
                _ => CommandOutcome::Handled,
            };
        };
        let value = if self.toggle {
            Value::Bool(!vs.get_bool(name, false))
        } else {
            match args.get("value") {
                Some(v) => v.clone(),
                None => return CommandOutcome::Error("missing \"value\"".into()),
            }
        };
        if VIEW_KEYS.contains(&name) {
            let r = doc.run_command("set_setting", &json!({"setting": name, "value": value}));
            if let CommandResult::Error(e) = r {
                return CommandOutcome::Error(e);
            }
        }
        vs.set(name, value);
        doc.apply_settings();
        CommandOutcome::Handled
    }

    fn is_checked(&self, doc: &Document, args: &Value) -> bool {
        let name = args.get("setting").and_then(Value::as_str).unwrap_or("");
        match doc.settings() {
            Some(s) if self.toggle => s.get_bool(name, false),
            Some(s) => s.get(name) == args.get("value").cloned(),
            None => false,
        }
    }
}

fn request(reg: &mut Reg, name: &str, make: impl Fn(&Value) -> Result<Request, String> + 'static) {
    reg.register_window(
        name,
        Box::new(FnCommand(
            move |w: &mut WindowCtx, args: &Value| match make(args) {
                Ok(r) => {
                    w.requests.push(r);
                    CommandOutcome::Handled
                }
                Err(e) => CommandOutcome::Error(e),
            },
        )),
    );
}

fn str_arg(args: &Value, key: &str) -> Option<String> {
    args.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn zoom(w: &mut WindowCtx, f: impl Fn(f32) -> f32) {
    let cur = w.font_override.unwrap_or(w.font_size);
    w.font_override = Some(f(cur).clamp(MIN_FONT, MAX_FONT));
}

/// Builds the registry.
pub fn build_registry() -> Reg {
    let mut reg = Reg::new();
    for name in hl_view::COMMAND_NAMES {
        reg.register_text(name, Box::new(ViewCommand(name)));
    }
    reg.register_text("toggle_setting", Box::new(SettingCommand { toggle: true }));
    reg.register_text("set_setting", Box::new(SettingCommand { toggle: false }));

    request(&mut reg, "save", |_| Ok(Request::Save));
    request(&mut reg, "save_all", |_| Ok(Request::Save));
    request(&mut reg, "prompt_save_as", |_| Ok(Request::SaveAs));
    request(&mut reg, "close", |_| Ok(Request::Close));
    request(&mut reg, "close_window", |_| Ok(Request::Close));
    request(&mut reg, "exit", |_| Ok(Request::Exit));
    request(&mut reg, "new_file", |_| Ok(Request::NewFile));
    request(&mut reg, "prompt_open_file", |_| Ok(Request::PromptOpen));
    request(&mut reg, "prompt_open", |_| Ok(Request::PromptOpen));
    request(&mut reg, "open_file", |a| {
        str_arg(a, "file")
            .map(Request::OpenFile)
            .ok_or_else(|| "open_file needs \"file\"".into())
    });
    request(&mut reg, "run_macro_file", |a| {
        str_arg(a, "file")
            .map(Request::RunMacroFile)
            .ok_or_else(|| "run_macro_file needs \"file\"".into())
    });
    request(&mut reg, "toggle_record_macro", |_| {
        Ok(Request::ToggleRecordMacro)
    });
    request(&mut reg, "run_macro", |_| Ok(Request::RunMacro));
    request(&mut reg, "save_macro", |a| {
        Ok(Request::SaveMacro(
            str_arg(a, "file").or_else(|| str_arg(a, "name")),
        ))
    });
    request(&mut reg, "edit_settings", |a| {
        Ok(Request::EditSettings(str_arg(a, "user_file")))
    });

    reg.register_window(
        "increase_font_size",
        Box::new(FnCommand(|w: &mut WindowCtx, _: &Value| {
            zoom(w, |s| s + 1.0);
            CommandOutcome::Handled
        })),
    );
    reg.register_window(
        "decrease_font_size",
        Box::new(FnCommand(|w: &mut WindowCtx, _: &Value| {
            zoom(w, |s| s - 1.0);
            CommandOutcome::Handled
        })),
    );
    reg.register_window(
        "reset_font_size",
        Box::new(FnCommand(|w: &mut WindowCtx, _: &Value| {
            w.font_override = None;
            CommandOutcome::Handled
        })),
    );
    reg
}
