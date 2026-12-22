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
use crate::window::DocId;

/// The registry type: no application context, a window context, documents as
/// the text target.
pub type Reg = Registry<(), WindowCtx, Document>;

/// Work a window command asks the session to do.
#[derive(Debug, Clone, PartialEq)]
pub enum Request {
    /// Save the active document (Save As when it has no path).
    Save,
    /// Save every modified document that has a path.
    SaveAll,
    /// Always ask for a path.
    SaveAs,
    /// Close the active tab (the window if it is the last, empty one).
    Close,
    /// Close this window (the app quits with its last window).
    CloseWindow,
    /// Quit: close every window.
    Exit,
    /// Open another window.
    NewWindow,
    /// Arrange the editor groups (`cols`, `rows`, `cells`).
    SetLayout(Value),
    /// Focus an editor group.
    FocusGroup(usize),
    /// Focus the next (`true`) or previous group.
    FocusNeighbouringGroup(bool),
    /// Move a tab (the active one without `id`) to a group, at `index`
    /// (right of the group's selected tab without it), and focus it there.
    MoveToGroup {
        /// The target group.
        group: usize,
        /// The tab; the active tab if absent.
        id: Option<DocId>,
        /// Position in the target group.
        index: Option<usize>,
    },
    /// Open a new untitled tab.
    NewFile,
    /// Reopen the most recently closed file.
    ReopenLastFile,
    /// Show the open dialog.
    PromptOpen,
    /// Ask for a folder and add it to the sidebar.
    PromptAddFolder,
    /// Open a path in a tab (a preview tab when `transient`).
    OpenFile {
        /// The path (`${packages}` is expanded).
        file: String,
        /// Open as the transient preview tab.
        transient: bool,
    },
    /// Close a tab.
    CloseTab(DocId),
    /// Select a tab.
    SelectTab(DocId),
    /// Move a tab to an index.
    MoveTab {
        /// The tab.
        id: DocId,
        /// New position.
        index: usize,
    },
    /// Select the next tab.
    NextView,
    /// Select the previous tab.
    PrevView,
    /// Select the tab at an index.
    SelectByIndex(usize),
    /// A find / replace command on the active document
    /// (`find_next`, `replace_all`, …) with its arguments.
    Find(String, Value),
    /// Find in files with its arguments.
    FindInFiles(Value),
    /// A command only the window shell (UI) can carry out
    /// (`show_overlay`, `toggle_side_bar`, …).
    Shell(String, Value),
    /// Run a build (`select`, `system`, `variant` arguments).
    Build(Value),
    /// Cancel the running build.
    CancelBuild,
    /// `show_build_errors` (true) / `hide_build_errors` (false): the inline
    /// error boxes of the last build.
    BuildErrors(bool),
    /// Step through build errors (`true` = next).
    NextResult(bool),
    /// Choose the build system (`file`, `variant`).
    SetBuildSystem(Value),
    /// A language command the session carries out ([`LANGUAGE_COMMANDS`]).
    Language(String, Value),
    /// Play a `.sublime-macro` (`res://Packages/...`, `Packages/...` or a path).
    RunMacroFile(String),
    /// Start or stop macro recording.
    ToggleRecordMacro,
    /// Play the recorded macro.
    RunMacro,
    /// Save the recorded macro (optional name or file).
    SaveMacro(Option<String>),
    /// Open a user settings file, with the package defaults read-only
    /// beside it (`${packages}` is expanded).
    EditSettings {
        /// The defaults shown read-only beside the user file.
        base_file: Option<String>,
        /// The user's file (default: the user's Preferences).
        user_file: Option<String>,
        /// Snippet a missing user file starts with.
        default: Option<String>,
    },
    /// A project command ([`crate::project::COMMANDS`]) with its arguments.
    Project(String, Value),
    /// A command the session carries out in `session/ext.rs`
    /// ([`EXT_COMMANDS`]), `session/vcs.rs` ([`GIT_COMMANDS`]) or
    /// `session/debug.rs` ([`DEBUG_COMMANDS`]).
    Ext(String, Value),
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
    /// The active file is in a git work tree (the file's git commands
    /// show).
    pub git_file: bool,
    /// The active file or a folder of the window is in a git work tree.
    pub git_repo: bool,
    /// The active tab is a blame view (`show_git_commit` shows).
    pub git_blame_view: bool,
    /// A debugging session runs (see `session/debug.rs`).
    pub debug_active: bool,
    /// The debuggee is paused.
    pub debug_stopped: bool,
    /// The debuggee runs.
    pub debug_running: bool,
    /// Package Control is installed (`install_package_control` hides).
    pub package_control_installed: bool,
    /// Some Python can still be downloaded (`install_python` shows).
    pub python_installable: bool,
    /// Node.js can still be downloaded (`install_node` shows).
    pub node_installable: bool,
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

fn group_arg(args: &Value) -> Result<usize, String> {
    args.get("group")
        .and_then(Value::as_u64)
        .map(|g| g as usize)
        .ok_or_else(|| "missing \"group\"".to_string())
}

fn id_arg(args: &Value) -> Result<DocId, String> {
    args.get("id")
        .and_then(Value::as_u64)
        .ok_or_else(|| "missing \"id\"".to_string())
}

/// Find and replace commands the session carries out on the active document.
pub const FIND_COMMANDS: &[&str] = &[
    "find_next",
    "find_prev",
    "find_all",
    "replace_next",
    "replace_all",
    "find_incremental",
    "find_under",
    "find_under_prev",
    "find_all_under",
];

/// Language commands the session carries out on the active document:
/// completion popup, Tab triggers and Goto Definition.
pub const LANGUAGE_COMMANDS: &[&str] = &[
    "auto_complete",
    "hide_auto_complete",
    "expand_tab_trigger",
    "goto_definition",
    "goto_reference",
    "goto_symbol_in_project",
    "rebuild_index",
    "show_scope_name",
];

/// Session commands implemented in `session/ext.rs`: tab closing, file
/// format (line endings, encoding), syntax, indentation conversion, `about`
/// and full screen; and in `session/marks.rs`: the mark, the kill ring and
/// bookmarks.
pub const EXT_COMMANDS: &[&str] = &[
    "redo_or_repeat",
    "toggle_overwrite",
    "switch_file",
    "close_others",
    "close_to_right",
    "close_others_by_index",
    "close_to_right_by_index",
    "set_line_endings",
    "set_line_ending",
    "chain",
    "close_all",
    "clone_file",
    "new_pane",
    "close_pane",
    "move_to_neighboring_group",
    "next_modification",
    "prev_modification",
    "revert_hunk",
    "revert_modification",
    "insert_best_completion",
    "replace_completion_with_auto_complete",
    "set_encoding",
    "reopen_with_encoding",
    "set_file_type",
    "expand_tabs",
    "unexpand_tabs",
    "detect_indentation",
    "toggle_full_screen",
    "toggle_distraction_free",
    "about",
    "check_for_updates",
    // session/marks.rs
    "set_mark",
    "swap_with_mark",
    "select_to_mark",
    "delete_to_mark",
    "add_to_kill_ring",
    "yank",
    "toggle_bookmark",
    "next_bookmark",
    "prev_bookmark",
    "select_all_bookmarks",
    "clear_bookmarks",
    // session/spell.rs
    "next_misspelling",
    "prev_misspelling",
    "spell_suggestions",
    "spell_replace",
    "add_word",
    "ignore_word",
    // session/history.rs
    "jump_back",
    "jump_forward",
    "add_jump_record",
    "next_view_in_stack",
    "prev_view_in_stack",
];

/// Commands that need the window shell (the UI tree) to run.
pub const SHELL_COMMANDS: &[&str] = &[
    "show_overlay",
    "hide_overlay",
    "show_panel",
    "hide_panel",
    "toggle_side_bar",
    "toggle_right_panel",
    "show_right_panel",
    "next_right_panel_tab",
    "prev_right_panel_tab",
    "focus_right_panel",
    "side_panel_submit",
    "outline_sort",
    "outline_collapse_all",
    "outline_expand_all",
    "toggle_minimap",
    "toggle_regex",
    "toggle_case_sensitive",
    "toggle_whole_word",
    "toggle_preserve_case",
    "toggle_in_selection",
    "refresh_folder_list",
    "toggle_status_bar",
    "toggle_tabs",
    "toggle_menu",
    "slurp_find_string",
    "slurp_replace_string",
    "show_at_center",
    "scroll_lines",
    "load_folder",
    "select_ui_theme",
    "select_color_scheme",
    "context_menu",
    "tab_context_menu",
    "status_bar_menu",
    "build_select",
    "paste_from_history",
    "reveal_in_side_bar",
    "sidebar_new_file",
    "sidebar_new_folder",
    "sidebar_rename",
    "sidebar_delete",
    "sidebar_reveal",
    "sidebar_copy_path",
];

/// The git commands (`session/vcs.rs`): the active (or `id`) file's diff
/// and blame, the whole work tree's diff, the commit of the blame line
/// under the caret, staging and unstaging the file (or `path`) and the
/// changes at the carets, reverting those changes in the buffer. Shown in
/// menus and the palette only where they apply.
pub const GIT_COMMANDS: &[&str] = &[
    "show_git_diff",
    "show_git_diff_all",
    "show_git_blame",
    "show_git_commit",
    "git_stage_file",
    "git_unstage_file",
    "git_stage_hunk",
    "git_unstage_hunk",
    "git_revert_hunk",
];

/// A [`GIT_COMMANDS`] entry: queues [`Request::Ext`]; visible when the
/// window has what it needs (see [`WindowCtx::git_file`]).
struct GitCommand(&'static str);

impl Command<WindowCtx> for GitCommand {
    fn run(&mut self, w: &mut WindowCtx, args: &Value) -> CommandOutcome {
        w.requests
            .push(Request::Ext(self.0.to_owned(), args.clone()));
        CommandOutcome::Handled
    }

    fn is_visible(&self, w: &WindowCtx, _args: &Value) -> bool {
        match self.0 {
            "show_git_diff_all" => w.git_repo,
            "show_git_commit" => w.git_blame_view,
            _ => w.git_file,
        }
    }
}

/// The "Install ..." commands: they show only while there is something to
/// install (see [`WindowCtx::package_control_installed`]).
const INSTALL_COMMANDS: &[&str] = &["install_package_control", "install_python", "install_node"];

/// An [`INSTALL_COMMANDS`] entry: queues [`Request::Ext`].
struct InstallCommand(&'static str);

impl Command<WindowCtx> for InstallCommand {
    fn run(&mut self, w: &mut WindowCtx, args: &Value) -> CommandOutcome {
        w.requests
            .push(Request::Ext(self.0.to_owned(), args.clone()));
        CommandOutcome::Handled
    }

    fn is_visible(&self, w: &WindowCtx, _args: &Value) -> bool {
        match self.0 {
            "install_package_control" => !w.package_control_installed,
            "install_node" => w.node_installable,
            _ => w.python_installable,
        }
    }
}

/// The debugger's commands (`session/debug.rs`): breakpoints, starting
/// and stopping a session, stepping, the call stack and variables.
pub const DEBUG_COMMANDS: &[&str] = &[
    "toggle_breakpoint",
    "debug_clear_breakpoints",
    "debug_start",
    "debug_stop",
    "debug_continue",
    "debug_step_over",
    "debug_step_into",
    "debug_step_out",
    "debug_pause",
    "debug_show_stack",
    "debug_select_frame",
    "debug_show_variables",
    "debug_copy_value",
];

/// A [`DEBUG_COMMANDS`] entry: queues [`Request::Ext`]; enabled when the
/// session's state allows it (see [`WindowCtx::debug_active`]).
struct DebugCommand(&'static str);

impl Command<WindowCtx> for DebugCommand {
    fn run(&mut self, w: &mut WindowCtx, args: &Value) -> CommandOutcome {
        w.requests
            .push(Request::Ext(self.0.to_owned(), args.clone()));
        CommandOutcome::Handled
    }

    fn is_enabled(&self, w: &WindowCtx, _args: &Value) -> bool {
        match self.0 {
            "debug_start" => !w.debug_active,
            "debug_stop" => w.debug_active,
            "debug_pause" => w.debug_running,
            "debug_continue"
            | "debug_step_over"
            | "debug_step_into"
            | "debug_step_out"
            | "debug_show_stack"
            | "debug_select_frame"
            | "debug_show_variables" => w.debug_stopped,
            _ => true,
        }
    }
}

/// The Default package's file commands (`side_bar.py` and friends), carried
/// out by the shell next to the sidebar operations they share
/// (`shell/menus.rs`).
pub const DEFAULT_FILE_COMMANDS: &[&str] = &[
    "new_file_at",
    "new_folder",
    "rename_path",
    "delete_file",
    "delete_folder",
    "open_containing_folder",
    "open_dir",
    "find_in_folder",
    "copy_path",
    "copy_file_name",
    "open_url",
];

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
    // The session re-indents the text and runs `paste` (see
    // `Session::reindent_paste`).
    reg.register_text("paste_and_indent", Box::new(ViewCommand("paste")));
    reg.register_text("toggle_setting", Box::new(SettingCommand { toggle: true }));
    reg.register_text("set_setting", Box::new(SettingCommand { toggle: false }));

    request(&mut reg, "save", |_| Ok(Request::Save));
    request(&mut reg, "save_all", |_| Ok(Request::SaveAll));
    request(&mut reg, "prompt_save_as", |_| Ok(Request::SaveAs));
    request(&mut reg, "close", |_| Ok(Request::Close));
    request(&mut reg, "close_window", |_| Ok(Request::CloseWindow));
    request(&mut reg, "exit", |_| Ok(Request::Exit));
    request(&mut reg, "new_window", |_| Ok(Request::NewWindow));
    request(&mut reg, "set_layout", |a| {
        Ok(Request::SetLayout(a.clone()))
    });
    request(&mut reg, "focus_group", |a| {
        group_arg(a).map(Request::FocusGroup)
    });
    request(&mut reg, "move_to_group", |a| {
        Ok(Request::MoveToGroup {
            group: group_arg(a)?,
            id: a.get("id").and_then(Value::as_u64),
            index: a.get("index").and_then(Value::as_u64).map(|i| i as usize),
        })
    });
    request(&mut reg, "focus_neighboring_group", |_| {
        Ok(Request::FocusNeighbouringGroup(true))
    });
    request(&mut reg, "focus_neighbouring_group", |_| {
        Ok(Request::FocusNeighbouringGroup(true))
    });
    request(&mut reg, "focus_previous_group", |_| {
        Ok(Request::FocusNeighbouringGroup(false))
    });
    request(&mut reg, "new_file", |_| Ok(Request::NewFile));
    request(&mut reg, "reopen_last_file", |_| {
        Ok(Request::ReopenLastFile)
    });
    request(&mut reg, "prompt_open_file", |_| Ok(Request::PromptOpen));
    request(&mut reg, "prompt_open", |_| Ok(Request::PromptOpen));
    request(&mut reg, "prompt_add_folder", |_| {
        Ok(Request::PromptAddFolder)
    });
    request(&mut reg, "prompt_open_folder", |_| {
        Ok(Request::PromptAddFolder)
    });
    request(&mut reg, "open_file", |a| {
        str_arg(a, "file")
            .or_else(|| str_arg(a, "path"))
            .map(|file| Request::OpenFile {
                file,
                transient: a.get("transient").and_then(Value::as_bool).unwrap_or(false),
            })
            .ok_or_else(|| "open_file needs \"file\"".into())
    });
    request(&mut reg, "close_tab", |a| id_arg(a).map(Request::CloseTab));
    request(&mut reg, "select_tab", |a| {
        id_arg(a).map(Request::SelectTab)
    });
    request(&mut reg, "move_tab", |a| {
        let index = a
            .get("index")
            .and_then(Value::as_u64)
            .ok_or("move_tab needs \"index\"")?;
        Ok(Request::MoveTab {
            id: id_arg(a)?,
            index: index as usize,
        })
    });
    request(&mut reg, "next_view", |_| Ok(Request::NextView));
    request(&mut reg, "prev_view", |_| Ok(Request::PrevView));
    request(&mut reg, "select_by_index", |a| {
        a.get("index")
            .and_then(Value::as_u64)
            .map(|i| Request::SelectByIndex(i as usize))
            .ok_or_else(|| "select_by_index needs \"index\"".into())
    });
    for name in FIND_COMMANDS {
        request(&mut reg, name, move |a| {
            Ok(Request::Find((*name).to_string(), a.clone()))
        });
    }
    request(&mut reg, "find_in_files", |a| {
        Ok(Request::FindInFiles(a.clone()))
    });
    for name in LANGUAGE_COMMANDS {
        request(&mut reg, name, move |a| {
            Ok(Request::Language((*name).to_string(), a.clone()))
        });
    }
    for name in EXT_COMMANDS {
        request(&mut reg, name, move |a| {
            Ok(Request::Ext((*name).to_string(), a.clone()))
        });
    }
    for &name in GIT_COMMANDS {
        reg.register_window(name, Box::new(GitCommand(name)));
    }
    for &name in INSTALL_COMMANDS {
        reg.register_window(name, Box::new(InstallCommand(name)));
    }
    for &name in DEBUG_COMMANDS {
        reg.register_window(name, Box::new(DebugCommand(name)));
    }
    for name in SHELL_COMMANDS.iter().chain(DEFAULT_FILE_COMMANDS) {
        request(&mut reg, name, move |a| {
            Ok(Request::Shell((*name).to_string(), a.clone()))
        });
    }
    request(&mut reg, "build", |a| Ok(Request::Build(a.clone())));
    request(&mut reg, "cancel_build", |_| Ok(Request::CancelBuild));
    request(&mut reg, "show_build_errors", |_| {
        Ok(Request::BuildErrors(true))
    });
    request(&mut reg, "hide_build_errors", |_| {
        Ok(Request::BuildErrors(false))
    });
    request(&mut reg, "next_result", |_| Ok(Request::NextResult(true)));
    request(&mut reg, "prev_result", |_| Ok(Request::NextResult(false)));
    request(&mut reg, "set_build_system", |a| {
        Ok(Request::SetBuildSystem(a.clone()))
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
    for name in crate::project::COMMANDS {
        request(&mut reg, name, move |a| {
            Ok(Request::Project((*name).to_string(), a.clone()))
        });
    }
    request(&mut reg, "edit_settings", |a| {
        Ok(Request::EditSettings {
            base_file: str_arg(a, "base_file"),
            user_file: str_arg(a, "user_file"),
            default: str_arg(a, "default"),
        })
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
