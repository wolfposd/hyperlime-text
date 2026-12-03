# Debugging

Hyperlime has a built-in debugger front end that talks the
[Debug Adapter Protocol](https://microsoft.github.io/debug-adapter-protocol/specification)
(DAP). The debugging itself is done by a **debug adapter**, a separate
program per language (debugpy for Python, lldb-dap for C, C++, Rust and
Swift, and so on). Hyperlime starts the adapter, sends it your breakpoints
and drives it; you install the adapter.

## Quick start (Python)

1. `python3 -m pip install debugpy`
2. Open a `.py` file, put the caret on a line and press **F9** (a red dot
   appears in the gutter).
3. **Debug ▸ Start Debugging…** (or **F5** on Linux and Windows). Without
   any configuration a Python file is run as `Python: Current File`.
4. When the program stops at the breakpoint, the file opens with an arrow
   on the current line and the **Debug** panel shows the program's output,
   the call stack and the local variables.

## Commands and keys

| Command | Key | What it does |
|---|---|---|
| `toggle_breakpoint` | F9 | Adds or removes breakpoints on the carets' lines. `{"condition": "x > 3"}` sets a conditional breakpoint (a ring in the gutter, the condition shown at the end of the line). |
| `debug_clear_breakpoints` | | Removes every breakpoint of every file. |
| `debug_start` | F5 (Linux, Windows) | Starts a configuration: `{"name": "..."}` or `{"index": n}`; without arguments the only configuration, or a quick panel to pick one. |
| `debug_stop` | Shift+F5 | Ends the session (asked twice, kills the adapter). |
| `debug_continue` | F5 while paused | Runs to the next breakpoint. |
| `debug_step_over` | F10 while paused | Runs the current line. |
| `debug_step_into` | F11 while paused | Steps into a call. |
| `debug_step_out` | Shift+F11 while paused | Runs to the end of the current function. |
| `debug_pause` | | Pauses a running debuggee. |
| `debug_show_stack` | | Quick panel of the call stack; choosing a frame opens it and prints its variables. |
| `debug_show_variables` | | Quick panel of the paused frame's scopes and variables; structured values expand, other rows copy the value. |

All are in the **Debug** menu and in the command palette (`Debug: …`).
The stepping keys only apply while a session runs (keymap context keys
`debugger_active` and `debugger_stopped`), so F11 and Shift+F11 keep their
full-screen meaning otherwise, and on macOS F5 still sorts lines when no
session is paused. On Linux and Windows F9 used to be `sort_lines`; it now
toggles breakpoints (Ctrl+F9 and the palette still sort). Rebind any of
these in your user keymap.

Breakpoints follow edits (they stay with their line when text is inserted
or removed above it) and are kept per file while the window is open, also
across closing and reopening the file. A running session gets the new
breakpoints whenever they change and when the file is saved.

The **Debug** output panel (`output.debug`, **Debug ▸ Debug Panel**) lists
the adapter's and the program's output, the call stack (`#0 name
(file:line)`, double-click a frame or use F4 / Shift+F4 to open it) and the
variables of the top frame. The status bar shows the session's state.

## Configurations

Configurations live in the project file under `debugger_configurations`
(the palette's **Project: Edit Project**). Each is an object with:

- `name`: shown in the picker;
- `type`: the adapter (a key of `debug_adapters`, see below);
- `request`: `"launch"` (start the program) or `"attach"` (connect to a
  running one); default `"launch"`;
- everything else is passed to the adapter unchanged as the arguments of
  its `launch` / `attach` request: `program`, `args`, `cwd`, `env`,
  `stopOnEntry`, and whatever options the adapter documents.

```json
{
    "folders": [{"path": "."}],
    "debugger_configurations": [
        {
            "name": "Python: main.py",
            "type": "python",
            "request": "launch",
            "program": "${folder}/main.py",
            "args": ["--verbose"],
            "cwd": "${folder}",
            "env": {"DEBUG": "1"},
            "console": "internalConsole"
        },
        {
            "name": "Python: attach to port 5678",
            "type": "python",
            "request": "attach",
            "connect": {"host": "127.0.0.1", "port": 5678}
        },
        {
            "name": "Rust: debug build",
            "type": "lldb",
            "request": "launch",
            "program": "${folder}/target/debug/myapp",
            "args": [],
            "cwd": "${folder}"
        }
    ]
}
```

Windows without a project file can use the `debugger_configurations`
setting (User Preferences) instead; project configurations come first.

### Variables

Strings in a configuration (and in an adapter's settings) expand the same
variables as build systems: `${file}`, `${file_path}`, `${file_name}`,
`${file_base_name}`, `${file_extension}`, `${folder}` (the project folder
holding the active file, else its directory), `${project}`,
`${project_path}`, `${project_name}`, `${packages}`, `${platform}`, with
`${name:default}` defaults. `${project_path}` is empty for a window
without a project file.

## Adapters

The `debug_adapters` setting (User Preferences) maps a configuration
`type` to the adapter program:

```json
{
    "debug_adapters": {
        "python": {"command": ["python3", "-m", "debugpy.adapter"]},
        "lldb": {"command": ["/opt/homebrew/opt/llvm/bin/lldb-dap"]},
        "remote": {"connect": {"host": "127.0.0.1", "port": 4711}},
        "served": {"command": ["my-adapter", "--port", "4711"], "connect": {"port": 4711}}
    }
}
```

- `command`: the program and its arguments. Without `connect` it speaks DAP
  on its standard input and output.
- `connect`: `{"host", "port"}` (host defaults to `127.0.0.1`; `"port": N`
  alone works too) for an adapter that listens on TCP. With a `command` it
  is started first and Hyperlime connects once it accepts connections;
  without one, the adapter must already be running.
- `cwd`, `env`: the adapter's working directory and extra environment.

Built in, without any setting:

- `python`: `python3 -m debugpy.adapter` (`python` on Windows). Install
  debugpy with `python3 -m pip install debugpy`. Use
  `"console": "internalConsole"` in the configuration so the program's
  output reaches the Debug panel.
- `lldb`: `lldb-dap` (called `lldb-vscode` in LLVM before 18; ships with
  LLVM and with Xcode's command line tools as `xcrun lldb-dap`). Point
  `command` at it if it is not on `PATH`.

Entries in the setting add to these or replace them by name. Anything
else that speaks DAP works too (for example `codelldb`, `dlv dap` for Go,
`js-debug` for Node.js): add it under a name of your choice and use that
name as the configuration's `type`.

## Not supported yet

Watch expressions and an evaluate console, exception breakpoint filters
(none are enabled), data and function breakpoints, `runInTerminal` (use
the adapter's internal console), multiple sessions at once, setting
breakpoints by clicking the gutter, and keeping breakpoints across
restarts.
