# Plugin host protocol

Hyperlime runs Python plugins in a separate process, the **plugin host**: a
plain Python 3.8+ interpreter running `plugin_host/host.py`. The host loads
Hyperlime's own (clean-room) `sublime` and `sublime_plugin` modules, then the
plugins of every package. This document is the contract between the editor
(Rust, `hl-ipc` + `crates/hyperlime/src/plugins/`) and the host (Python,
`crates/hyperlime/plugin_host/`).

## Transport

- The editor spawns `python3 -u host.py` (interpreter from the setting
  `python_interpreter`, else `$HL_PYTHON`, else the Python that "Install Python" downloaded
  (`Local/Python/`), else the bundled Python 3.8, else `python3` on `PATH`).
- Messages are **one JSON object per line** (UTF-8, `\n`-terminated, no
  embedded newlines) on the host's stdin (editor → host) and stdout
  (host → editor). The host's stderr is the console log: the editor forwards
  every line to its log, so `print()` in plugins goes there too (`host.py`
  redirects `sys.stdout` to stderr before loading any plugin).
- Three message shapes:

  | Shape | Fields |
  |---|---|
  | request | `{"id": <int>, "method": <str>, "params": <object>}` |
  | response | `{"id": <int>, "result": <any>}` or `{"id": <int>, "error": <str>}` |
  | notification | `{"method": <str>, "params": <object>}` |

- Both sides send requests. Each side numbers its own requests from 1; a
  message with `method` is a request/notification from the peer, one without
  is a response to one of our own requests.
- **Re-entrancy.** While a side waits for a response it must keep serving the
  peer's requests (a plugin command calls `view.insert`, which the editor
  answers while it waits for `command.run`). Responses may therefore arrive
  out of order relative to the requests they nest in.
- The editor never blocks longer than a timeout on the host: `200 ms` for
  `event.query_context`, `event.query_completions`, `event.on_text_command`, `event.on_window_command`
  and `command.query`, `5 s` for `command.run` and `event.on_pre_save`.
  On timeout the editor carries on as if the answer were "no / not handled"
  and logs it; the late response is dropped. The time the editor spends
  answering the host's own nested requests does not count, so a dialog a
  command opens (`app.ok_cancel_dialog`) can stay open as long as the person
  likes without the command timing out.

## Values

- **Region**: `[a, b]` (ints, `a` may be greater than `b`). Selections are
  lists of regions. Points are ints (character offsets, as in Sublime).
- **Handles**: windows and views are ints (`window_id`, `view_id`), assigned
  by the editor, unique for the process lifetime, never reused. `0` means
  "none" in results (the Python side maps it to `None`).
- **Settings target** (`target` param): `{"view": <id>}`, `{"window": <id>}`
  (project-level settings of a window), or `{"file": "Base Name.sublime-settings"}`.
- Errors: a request the editor cannot serve answers `{"error": "..."}`; the
  Python side raises it as `RuntimeError` except where noted.

## Editor → host

### Requests

| Method | Params | Result |
|---|---|---|
| `host.init` | `packages_path`, `installed_packages_path`, `cache_path`, `user_dir`, `executable_path`, `platform` (`osx`/`linux`/`windows`), `arch`, `version` (int), `channel`, `host_index`? (int, default 0), `python_role`? (`all` (default) / `legacy` / `modern`, see "Several hosts") | `{}` |
| `plugins.load_all` | — | `{"loaded": [module names], "errors": [str], "hooks": [str], "wants_newer": [package names]}` |
| `plugins.reload` | `path` (a `.py` under the packages path) | `{"loaded": [...], "errors": [...], "hooks": [...], "wants_newer": [...]}` (a package another host runs is ignored: nothing loaded, no error) |
| `command.run` | `kind` (`text`/`window`/`application`), `name`, `args` (object or null), `window_id`, `view_id`, `edit_token` (text commands only) | `{"ran": bool}`; a command whose `is_enabled(**args)` is false (or raises) does not run: `{"ran": false, "disabled": true}` |
| `command.query` | `kind`, `name`, `args`, `window_id`, `view_id`, `what` (`is_enabled`/`is_visible`/`is_checked`/`description`/`input`, or a list of them, answered as an object) | bool / str / null, or an object |
| `input.call` | `id` (a live handler id from a `command.query` `input` answer), `method`, `arg`? | see below |
| `event.query_context` | `view_id`, `key`, `operator` (int, `sublime.OP_*`), `operand`, `match_all` | `true`/`false`/`null` (null: no listener knows the key) |
| `event.query_completions` | `view_id`, `prefix`, `locations` (the carets), `query_id` | `null` (no listener answered) or `{"items": [item], "flags": int, "pending": int}`, see below |
| `event.on_text_command` | `view_id`, `window_id`, `name`, `args` | `null` or `[name, args]` (rewrite; an empty `name` cancels the command) |
| `event.on_window_command` | `view_id`, `window_id`, `name`, `args` | `null` or `[name, args]` (same) |
| `event.on_pre_save` | `view_id`, `window_id`, `edit_token` | `{}`; the host runs `on_pre_save` and waits for `on_pre_save_async` before answering, so the buffer it edits (with `edit_token`) is what gets saved |
| `host.shutdown` | — | `{}`; the host calls `plugin_unloaded()` everywhere and exits |

`hooks` in the `plugins.load_all` / `plugins.reload` results and in
`commands.changed` lists the base names of the `on_*` handlers any event
listener implements (`on_pre_save_async` counts as `on_pre_save`). The
editor reads it to skip asking the host entirely when nobody listens (the
cheap guard for the per-keystroke hooks): `event.on_text_command` /
`event.on_window_command` are only sent when `on_text_command` /
`on_window_command` is in the list, and `event.on_pre_save` only when
`on_pre_save` is.

### Completions (`on_query_completions`)

The editor sends `event.query_completions` when the completion popup opens
or refreshes (a word character typed, a character listed in the
`auto_complete_triggers` setting, or `auto_complete`), only if
`on_query_completions` is in `hooks`. It is sent after the `event`s of the
input that led to it, so plugins know about the typed character
(`on_text_changed`, `on_modified`) before they are asked, and the whole API
is available while the editor waits. The popup shows the plugins' items for
the previous character of the same word until they answer. Every listener's
answer is merged:
a list, an `(items, flags)` pair or a `CompletionList`. Each item is
normalised to

```json
{"trigger": "pair", "annotation": "Anno", "completion": "pair($1)",
 "format": 1, "kind": [3, "f", "Function"], "details": "", "flags": 0}
```

`format` is `sublime.COMPLETION_FORMAT_*` (0 text, 1 snippet, 2 command:
`completion` is `"name {json args}"`; the prefix is removed and the command
runs); `flags` per item is `COMPLETION_FLAG_KEEP_PREFIX` (1). A plain string
is a text item; a legacy `[trigger, contents]` pair is a snippet, with a tab
in the trigger separating the annotation. The list `flags` are OR-ed:
`INHIBIT_WORD_COMPLETIONS` (8) hides buffer words,
`INHIBIT_EXPLICIT_COMPLETIONS` (16) hides snippets and `.sublime-completions`,
`INHIBIT_REORDER` (128) keeps the plugins' order. `DYNAMIC_COMPLETIONS` (32)
needs nothing: the editor asks again on every typed character anyway.

A `CompletionList` returned without items counts in `pending`; its
`set_completions` (from any thread, later) sends a `completions.update`
notification tagged with the `query_id`. The editor merges it into the
popup if the caret and prefix are still where they were asked, and drops it
otherwise.

### Command input handlers (`input()`)

`command.query` with `what: "input"` runs the command's `input(args)`. When
it returns a handler (`TextInputHandler` / `ListInputHandler` /
`BackInputHandler`), the host keeps the object alive under an id and answers
a descriptor:

```json
{"id": 3, "name": "stage_list", "type": "list",
 "placeholder": "Stage", "initial_text": "", "initial_selection": [[0, 2]],
 "want_event": false, "command_description": "Pick a stage"}
```

`name` is the arg key (the handler's `name()`, the snake_case class name
without `_input_handler`), `type` is `text` / `list` / `back`, and
`command_description` is the command's `input_description()` (the palette's
initial breadcrumb). `null` when the command has no handler for these args.

`input.call` then drives the live handler; `method` is one of:

| Method | `arg` | Result |
|---|---|---|
| `name` / `type` / `placeholder` / `initial_text` / `initial_selection` / `want_event` | — | the descriptor field |
| `list_items` | — | `{"items": [{"trigger", "details", "annotation", "kind", "value"}], "selected_index"}` (items: str, `(caption, value)` tuple, `ListInputItem` / `QuickPanelItem`; the whole result may be `([items], index)`) |
| `description` | value | str (the breadcrumb for this step) |
| `preview` | value | str (`sublime.Html` is stripped to plain text host-side) |
| `validate` | value | bool |
| `confirm` | value | `null`; the value joins the command args under `name` (as Sublime does before `next_input`) and `confirm(value)` runs |
| `next` | value | `null` (chain over) or the descriptor of the `next_input` handler (a `back` type pops to the previous argument) |
| `cancel` | — | `null`; `cancel()` runs and the id is forgotten |
| `drop` | — | `null`; the id is forgotten without `cancel()` (chain finished) |

The editor uses the 200 ms fast timeout for `preview` / `validate` (they run
on the typing path) and the normal timeout for the rest; while it waits, the
host's API calls get read-only access to the queried view, like
`event.query_context`.

While the editor waits in a `command.query` made from the palette or the
menus (which carries the whole session), the served API additionally allows
the writes plugins do from `is_enabled` / `is_visible` on first query:
`window.create_output_panel` / `find_output_panel` / `destroy_output_panel`
/ `panels` and `settings.set` / `erase` / `save` for that window's own
settings, named settings files and the queried view.

### Notifications

- `commands.list_request` is not needed: the host *pushes* its commands (see
  `commands.changed` below).
- `event` `{"name": <str>, "view_id"?, "window_id"?, ...}`: the host runs the
  matching `EventListener` / `ViewEventListener` methods, then queues the
  `_async` variants on its async thread. Names (all with `view_id` unless
  noted): `on_new`, `on_load`, `on_pre_save`, `on_post_save`, `on_modified`,
  `on_selection_modified`, `on_activated`, `on_deactivated`, `on_close`
  (sent before the view handle dies), `on_pre_close`, `on_hover`
  (+`point`,`hover_zone`: 1 = text, 2 = gutter, 3 = margin; sent after the
  mouse rests ~300 ms over the view), `on_post_text_command`
  (+`name`,`args`), `on_new_window` (`window_id`), `on_pre_close_window`
  (`window_id`), `on_post_window_command` (`window_id`,`name`,`args`),
  `on_exit`; `on_text_changed` (+`changes`, `change_count`: the view's count
  after them, which `View.change_count()` answers in the handlers even if the
  person has typed on since).
- `callback` `{"token": <int>, "args": [..]}`: runs a Python callback the host
  registered earlier (quick panel `on_select`/`on_highlight`, input panel
  `on_done`/`on_change`/`on_cancel`, popup `on_navigate`/`on_hide`, phantom
  `on_navigate`, annotation `on_navigate`/`on_close`, side panel
  `select_token`/`navigate_token`/`submit_token`/`trigger_token`/`close_token`). The host drops a
  token after its terminal call (`on_select`, `on_done`, `on_cancel`, popup
  `on_hide`, annotation `on_close`, side panel `close_token`; the popup's
  sibling tokens share its group, and a panel's select, navigate, submit and
  trigger tokens share its close token's group).

## Host → editor

### Notifications

- `commands.changed` `{"text": [names], "window": [names], "application": [names], "hooks": [str]}`:
  the full set of plugin commands and of implemented event hooks, sent after
  every (re)load. The editor routes
  a command it doesn't implement natively to the host if its name is here.
- `completions.update` `{"query_id": int, "items": [item], "flags": int}`:
  a `CompletionList` from `event.query_completions` was filled (see
  "Completions" above).
- `log` `{"message": str}`: same as a stderr line (structured).

### Requests (the API surface)

Every method answers a JSON value. `view.*` take `view_id`, `window.*` take
`window_id`. Optional params may be omitted.

**sublime (application)**

| Method | Params | Result |
|---|---|---|
| `app.windows` | — | `[window_id]` |
| `app.active_window` | — | `window_id` |
| `app.run_command` | `name`, `args` | `null` |
| `app.status_message` | `message` | `null` |
| `app.error_message` | `message` | `null` (an error box; a status message when the editor has no window) |
| `app.message_dialog` | `message` | `null` (a message box; a status message when the editor has no window) |
| `app.ok_cancel_dialog` | `message`, `ok_title`, `title` (the last two may be empty) | bool, true for OK |
| `app.yes_no_cancel_dialog` | `message`, `yes_title`, `no_title`, `title` | `0` cancel, `1` yes, `2` no (`sublime.DIALOG_*`) |
| `app.file_dialog` | `kind` (`open` / `save` / `folder`), `file_types` (`[[description, [ext, ...]], ...]`), `directory`, `name`, `extension` (save), `multi_select`, `allow_folders` (open: also choose folders; macOS only, other platforms pick files) | `[path]`, empty when cancelled; the host turns it into the callback argument |
| `app.get_clipboard` | — | str |
| `app.set_clipboard` | `text` | `null` |
| `app.score_selector` | `scope`, `selector` | int |
| `app.find_resources` | `pattern` (file name glob) | `["Packages/..."]` |
| `app.load_resource` | `name` | str (error if missing; Python raises `FileNotFoundError`) |
| `app.log_commands` / `app.log_input` | `flag` | `null` |
| `app.list_syntaxes` | — | `[{path, name, scope, hidden}]` (every registered syntax) |
| `app.find_syntax_by_name` | `name` | `[{...}]` (exact name match) |
| `app.find_syntax_by_scope` | `scope` | `[{...}]` (exact base scope match) |
| `app.find_syntax_by_first_line` | `first_line` | `[{...}]` (syntaxes whose `first_line_match` matches) |
| `app.find_syntax_for_file` | `path`, `first_line`? | `{...}` (first line, then extension; `Plain Text` as fallback) |
| `app.syntax_from_path` | `path` | `{...}` (by file name / extension only) |
| `app.ui_info` | — | `{"system": "osx"/"linux"/"windows", "theme": <str>, "color_scheme": <str>}` (`sublime.ui_info()`) |
| `app.node_path` | — | `{"bin": <str or null>, "npm_cache": <str>, "version": <str>, "installable": <bool>}`: the Node.js "Install Node.js" downloads into `Local/Node/` (`bin` is null until it is installed). Hyperlime only: `hyperlime.node_path()`. |

**Settings**

`target` is `{"view": id}`, `{"window": id}`, `{"window": id, "template": true}` (`Window.template_settings()`, a separate map) or `{"file": name}`.

| Method | Params | Result |
|---|---|---|
| `settings.get` | `target`, `key` | value or `null` |
| `settings.has` | `target`, `key` | bool |
| `settings.set` | `target`, `key`, `value` | `null` |
| `settings.erase` | `target`, `key` | `null` |
| `settings.to_dict` | `target` | object |

On a view target the `syntax` key is the view's syntax path (`Packages/Rust/Rust.sublime-syntax`), served from the document; `settings.set` of it assigns the syntax like `view.assign_syntax`, and `settings.erase` of it does nothing.
| `settings.save` | `file` | `null` (writes the user layer of that file) |

**Independent requests.** A host request that is not part of answering an
editor request (made from a timer, an event handler, the async thread or a
plugin thread) carries `"_hl_top": true` in its params. While the editor
waits in a restricted call (`command.query`, `event.query_context`,
`input.call`, `event.on_pre_save`, and the command hooks of the editor's own
commands) it answers
only untagged requests and leaves tagged ones for its next poll or
unrestricted call (answered before that call is sent), so they
never see the restricted API. Likewise the host, while it waits for an
editor response on its main thread, runs only the editor's requests and
defers its own timers and events (`event.query_completions`
waits its turn behind the events sent before it).

`add_on_change(tag, callback)` / `clear_on_change(tag)` are host-side: the
callback runs when any value of that settings object changed. The host checks
after its own `set` / `erase`, and when the editor sends `event`
`{"name": "settings_changed", "target": ...}` (`target` `null`: a settings
file changed on disk, check every object).

Packages in the `ignored_packages` preference are not loaded. When
Preferences change, the host loads packages that appeared or left
`ignored_packages` and unloads ones that vanished or got ignored (Package
Control ignores a package while it installs it). Before loading new
packages the host calls `app.packages_changed` (no params), and the editor
rescans the packages (resources, settings, snippets, build systems).
Syntaxes of a newly installed package are only picked up on the next start.

**Window**

| Method | Params | Result |
|---|---|---|
| `window.active_view` | — | `view_id` or 0 |
| `window.views` | `include_transient` (default false) | `[view_id]`; the transient (preview) tab is left out unless `include_transient`, like `Window.views(include_transient=...)` |
| `window.num_groups` / `window.active_group` | — | int |
| `window.active_view_in_group` | `group` | `view_id` or 0 |
| `window.views_in_group` | `group` | `[view_id]` |
| `window.get_view_index` | `view_id` | `[group, index]` |
| `window.focus_view` | `view_id` | `null` |
| `window.focus_group` | `group` | `null` |
| `window.new_file` | `syntax`? | `view_id` |
| `window.open_file` | `path`, `flags` | `view_id` (`path` may end in `:row:col` with `ENCODED_POSITION`); an image file (`.png`, `.jpg`/`.jpeg`, `.gif`, `.svg`) opens in an image sheet and its `sheet_id` is returned (the host returns an `ImageSheet` when `sheet.kind` says `"image"`) |
| `window.find_open_file` | `path` | `view_id` or 0 |
| `window.run_command` | `name`, `args` | `null` |
| `window.folders` | — | `[str]` |
| `window.project_file_name` | — | str or `null` |
| `window.workspace_file_name` | — | str (the `.sublime-workspace` beside the project file) or `null` |
| `window.ui_state` | — | `{"sidebar", "minimap", "status_bar", "tabs", "menu"}`, each a bool |
| `window.set_ui_visible` | `part` (one of those keys), `flag` | `null` (`menu` is only recorded, the native menu bar stays) |
| `window.transient_in_group` | `group`, `views_only`? | sheet / view id of the group's preview tab, `0` when none (`views_only`: `0` for a non-text sheet) |
| `window.project_data` / `window.set_project_data` | — / `data` | object or `null` / `null`. `set_project_data` replaces the data and its folders and writes the project file when there is one; on a window without a project file the data is kept in memory (Sublime stores it in the workspace) and served by `project_data` |
| `window.extract_variables` | — | object (`file`, `file_path`, `file_name`, `file_base_name`, `file_extension`, `folder`, `packages`, `platform`, `project*`) |
| `window.layout` / `window.get_layout` | — | `{"cols": [..], "rows": [..], "cells": [[x1,y1,x2,y2], ..]}` (the group layout) |
| `window.set_layout` | `layout` | `null` (validated like the native `set_layout`; tabs of removed groups move to the last group) |
| `window.sheets` | — | `[sheet_id]` (every tab, group by group, HTML sheets included; a text sheet is identified by its view handle) |
| `window.html_sheets` | — | `[sheet_id]` (the sheets that are HTML sheets; the host builds `HtmlSheet` objects from it) |
| `window.image_sheets` | — | `[sheet_id]` (the image sheets; the host builds `ImageSheet` objects from it) |
| `window.selected_sheets_in_group` | `group` | `[sheet_id]` in tab order: the active sheet plus the multi-selected ones (primary+click on tabs, `select_sheets`) |
| `window.promote_sheet` | `sheet_id` | `null` (a transient preview sheet becomes permanent) |
| `window.sheets_in_group` / `window.active_sheet_in_group` | `group` | `[sheet_id]` / `sheet_id` or `0` |
| `window.new_html_sheet` | `name`, `contents`, `flags`?, `group`? (`-1` = active group) | `sheet_id` (a new tab, selected; only `TRANSIENT` is honoured) |
| `sheet.kind` | `sheet_id` | `"text"`, `"html"`, `"image"` or `null` (closed/unknown sheet) |
| `sheet.window` / `sheet.group` | `sheet_id` | window id or `0` / group index or `null` |
| `sheet.name` / `sheet.set_name` | `sheet_id` / + `name` | str or `null` / `null` |
| `sheet.set_contents` | `sheet_id`, `contents` | `null` (HTML sheets only, else an error) |
| `sheet.is_transient` / `sheet.is_selected` | `sheet_id` | bool (`is_selected`: part of its group's selection, multi-selection included) |
| `sheet.close` | `sheet_id` | bool |
| `window.select_sheets` | `sheet_ids` | `null` (each group with listed sheets selects exactly those, the last listed one active; other groups keep only their active sheet; the last listed sheet becomes the active sheet) |
| `window.lookup_symbol_in_index` | `symbol` | `[{path, display_name, row, col, syntax, type, kind}]`: definitions from the project symbol index (files as last saved). `type` is 1 (definition) or 2 (reference); `kind` is `[id, letter, name]` or null |
| `window.lookup_symbol_in_open_files` | `symbol` | same, from the open files' current text |
| `window.lookup_references_in_index` | `symbol` | references (`showInIndexedReferenceList`, by default calls: `variable.function`) from the index |
| `window.lookup_references_in_open_files` | `symbol` | same, from the open files |
| `window.symbol_locations` | `symbol`, `source`? (`SYMBOL_SOURCE_*`: 0 any, 1 index, 2 open files), `type`? (`SYMBOL_TYPE_*`: 0 any, 1 definitions, 2 references) | the locations; with `source` 0 an open file's current text replaces its index entries. The Python side filters by `kind_id` / `kind_letter` |
| `window.show_quick_panel` | `items` (str, `[str,..]` rows or `{trigger, details, annotation, kind}`), `flags` (`MONOSPACE_FONT`/`KEEP_OPEN_ON_FOCUS_LOST` accepted, not rendered yet), `selected_index`, `placeholder`, `token`, `place` (Hyperlime only: `"pointer"` shows it like a dropdown where the mouse last went down, `"input"` just above the focused chat input, growing upward; anything else the top centre; `hyperlime.show_menu(at=...)`) | `null`; later `callback` notifications with `[index]` (`-1` = cancelled) on the select token and, if `highlight_token` is set, `[index]` per highlight. Opening a new panel cancels the open one (its token fires `-1`) |
| `window.show_input_panel` | `caption`, `initial_text`, `done_token`, `change_token`?, `cancel_token`? | `0` (the input field is an `hl-ui` widget, not a Document, so there is no input view id; Python gets `None`); later `callback`s with `[text]` on done/change and `[]` on cancel |
| `window.create_output_panel` | `name`, `unlisted` | `view_id` of a hidden scratch document (no tab, not in `window.views()`), shown as a real editor view while its panel is visible; an existing panel of that name is returned as is. Works during command hooks and command queries too (panels live in the session; a panel created during a query is not shown) |
| `window.find_output_panel` | `name` | `view_id` or 0 |
| `window.destroy_output_panel` | `name` | `null` (hides the panel if shown, drops the document) |
| `window.panels` | — | `["output.NAME", ..]` (listed panels only) |
| `window.active_panel` | — | `"output.NAME"` / `"find"` / … of the shown panel, or `null` |
| `window.status_message` | `message` | `null` |

**Output panels are real views.** `show_panel {"panel": "output.NAME",
"toggle"?}` / `hide_panel` show and hide the panel area at the bottom of
the window, which renders the panel's Document through the same text view
as the editor groups (syntax highlighting, selection, copy, scrolling,
word wrap, gutter, find-in-panel; the `word_wrap`, `gutter`, `line_numbers`
and `scroll_past_end` view settings are honoured — output panels usually
turn the gutter and line numbers off). Showing a panel focuses its view;
Escape in the panel hides it and returns focus to the editor, and a click
in the editor moves the focus back. While a panel is shown it is the find
target (find commands and `slurp_find_string` work on it) and the
`next_result` / `prev_result` target: the panel's `result_file_regex`,
`result_line_regex` and `result_base_dir` view settings are parsed against
its text, a double click on an output line opens that result, and F4 /
shift+F4 step through the results (opening the file at the line in the
editor). The built-in build output is the output panel `exec`: a build
creates it (unlisted), fills its document and sets its `result_*` settings
from the build system's `file_regex` / `line_regex` / `working_dir`, so
`output.exec` without a plugin panel of that name still shows the build
output and gets the same navigation. The editor also draws that panel's
results as phantoms (set `exec`, `LAYOUT_BELOW`) under the matching lines of
every open file, red, or orange for a message that starts with `warning`,
until the next build empties the panel (setting `show_errors_inline`). A
plugin that writes the `exec` panel and its `result_*` settings, like
`Default.exec`, gets this without doing anything. Closing the
`output.exec` panel (Escape, `hide_panel`) hides the boxes and showing it again
brings them back; `hide_build_errors` and `show_build_errors` do the same on
their own, and `exec` with `hide_phantoms_only` / `update_phantoms_only` runs
them. A new build shows them again.

**View**

| Method | Params | Result |
|---|---|---|
| `view.window` | — | `window_id` or 0 |
| `view.is_valid` | — | bool |
| `view.buffer_id` | — | the primary view's id (a clone's buffer is its original's) |
| `view.clones` | — | the other views of this view's buffer (`clone_file`) |
| `view.is_primary` | — | bool |
| `view.file_name` | — | str or `null` |
| `view.name` / `view.set_name` | — / `name` | str / `null` |
| `view.is_dirty`, `view.is_read_only`, `view.is_scratch`, `view.is_loading` | — | bool |
| `view.set_read_only`, `view.set_scratch` | `flag` | `null` (`set_read_only` is real: editing commands and `view.insert`/`erase`/`replace` on a read-only view answer `"view is read-only"`; `append` still works, so plugins can fill read-only panels) |
| `view.size` | — | int |
| `view.substr` | `region` (`[a,b]`) | str |
| `view.change_count` | — | int |
| `view.transform_region_from` | `region`, `change_count` | `[a,b]` (a region recorded when the buffer had `change_count` edits, moved through the edits since; the host's `change_id()` is `(change_count, 0, 0)`) |
| `view.symbols` | — | `[[[a,b], name]]` (the symbols Goto Symbol lists, in order) |
| `view.indexed_symbols` / `view.indexed_references` | — | `[[[a,b], name]]` (the definitions / references the project index takes from this view) |
| `view.symbol_regions` | — | `[{"name", "region": [a,b], "syntax", "type": 1 definition / 2 reference, "kind": [id, letter, name] or null}]`, by position. All four scan the view's current text with its syntax on the highlight worker (waits up to the symbol timeout; `[]` when it is slower) |
| `view.clear_undo_stack` | — | `null` (forgets undo and redo; text, selection and dirty state stay) |
| `view.sel` | — | `[[a,b]...]` |
| `view.sel_set` | `regions` | `null` (replace the whole selection; Python's `Selection` methods compute the new list and call this) |
| `view.insert` | `edit_token`, `point`, `text` | int (chars inserted) |
| `view.erase` | `edit_token`, `region` | `null` |
| `view.replace` | `edit_token`, `region`, `text` | `null` |
| `view.run_command` | `name`, `args` | `null` |
| `view.line` / `view.full_line` | `region` (or a point as `[p,p]`) | region |
| `view.lines` / `view.split_by_newlines` | `region` | `[region]` |
| `view.word` | `region` (or a point as `[p,p]`) | region (expanded to word boundaries at both ends, per the view's `word_separators`) |
| `view.classify` | `point` | int (`CLASS_*` bits: word/punctuation/sub-word start/end, line start/end, empty line) |
| `view.find_by_class` | `point`, `forward`, `classes`, `separators`?, `sub_word_boundaries`? | int point (`0` / `size` at the edges) |
| `view.expand_by_class` | `region`, `classes`, `separators`?, `sub_word_boundaries`? | region |
| `view.find` | `pattern`, `start_point`, `flags` | region (`[-1,-1]` when not found) |
| `view.find_all` | `pattern`, `flags` | `[region]` (the Python side handles `fmt`/`extractions` itself) |
| `view.find_by_selector` | `selector` | `[region]` (all regions whose scope matches, adjacent matched tokens merged; one highlighter pass over the buffer) |
| `view.rowcol` | `point` | `[row, col]` |
| `view.text_point` | `row`, `col` | int |
| `view.scope_name` | `point` | str |
| `view.extract_scope` | `point` | region (same scope, searched within the line) |
| `view.context_backtrace` | `point` | `[str]` (the scope stack, outermost first) |
| `view.style_for_scope` | `scope` | `{"foreground": "#rrggbb", "background"?, "bold"?, "italic"?}` from the active color scheme |
| `view.meta_info` | `key`, `point` | the `.tmPreferences` setting at the point's scope: `shellVariables` as `[{"name", "value"}, ...]`, the `*IndentPattern` strings, `indentParens`; null if unset |
| `view.style` | — | `{"background", "foreground", "caret"?, "selection"?, ...}` (`#rrggbb`) |
| `view.export_html` | `regions` (empty: all), `enclosing_tags`, `font_size`, `font_family`, `minihtml` | HTML string: scope-coloured `<span>`s, `<br>` for newlines, `&nbsp;` for repeated spaces and tabs; with `enclosing_tags` a `<div>` carrying the view's colours and font |
| `view.match_selector` | `point`, `selector` | bool |
| `view.score_selector` | `point`, `selector` | int |
| `view.syntax` | — | `{"path", "name", "scope", "hidden"}` (`path` is the packages path, `""` when unknown) or `null` |
| `view.assign_syntax` | `syntax` (a `Syntax`'s path, a resource path like `Packages/Rust/Rust.sublime-syntax`, a syntax name, or `scope:...`) | `null` (error if no syntax matches; Python's `View.set_syntax_file` sends the same call) |
| `view.encoding` / `view.set_encoding` | — / `encoding` | str / `null` |
| `view.line_endings` / `view.set_line_endings` | — / `line_endings` | str / `null` |
| `view.set_status` / `view.erase_status` / `view.get_status` | `key`, `value`? | `null` / `null` / str |
| `view.add_regions` | `key`, `regions`, `scope`, `icon`, `flags`, `annotations`?, `annotation_color`?, `navigate_token`?, `close_token`? | `null` (replacing a set with a `close_token` fires it with `[]`) |
| `view.get_regions` | `key` | `[region]` (kept up to date across edits) |
| `view.erase_regions` | `key` | `null` (fires the set's `close_token` with `[]`) |
| `view.add_phantom` | `key`, `region`, `content`, `layout` (0=INLINE, 1=BELOW, 2=BLOCK), `navigate_token`? | phantom id (int) |
| `view.erase_phantoms` | `key` | `null` |
| `view.erase_phantom_by_id` | `id` | bool |
| `view.query_phantom` | `id` | region (`[-1,-1]` when not found), mapped to the current text |
| `view.query_phantoms` | `ids` | `[region]` aligned to `ids` (`[-1,-1]` per missing id) |
| `view.show` | `region`, `show_surrounds`?, `keep_to_left`?, `animate`? | `null` |
| `view.show_at_center` | `region`, `animate`? | `null` |
| `view.visible_region` | — | region (full lines, newline included) |
| `view.viewport_position` / `view.set_viewport_position` | — / `xy`, `animate`? | `[x,y]` / `null` |
| `view.viewport_extent` / `view.layout_extent` | — | `[w,h]` |
| `view.line_height` / `view.em_width` | — | float / float (DIPs) |
| `view.text_to_layout` / `view.layout_to_text` | `point` / `xy` | `[x,y]` / int |
| `view.text_to_window` / `view.window_to_text` | `point` / `xy` | `[x,y]` / int |
| `view.fold` / `view.unfold` | `regions` | bool (any fold added) / `[region]` (removed) |
| `view.folded_regions` / `view.is_folded` | — / `region` | `[region]` / bool (a fold covers the region) |
| `view.indentation_level` / `view.indented_region` | `point` | int (indent columns / `tab_size`) / region (the indented run, full lines) |
| `view.close` | — | bool |
| `view.sheet` | — | `view_id` (text sheets are identified by their view handle) or `0` (hidden panel documents) |
| `view.retarget` | `new_fname` | `null` (the buffer now saves to `new_fname`) |
| `view.element` | — | str or `null` (`"output.NAME"` for an output panel view; other views have none) |
| `view.show_popup` | `content` (minihtml), `flags`, `location` (point, `-1` = caret), `max_width`, `max_height` (DIPs), `navigate_token`?, `hide_token`? | `null`; link clicks later fire `callback` `[href]` on `navigate_token`, hiding fires `[]` on `hide_token` |
| `view.update_popup` | `content` | `null` (no-op when no popup is visible) |
| `view.hide_popup` | — | `null` (fires `hide_token`) |
| `view.is_popup_visible` | — | bool |
| `view.is_auto_complete_visible` | — | bool (the completion popup is shown on this view) |

Panel views also get the `event` notifications (`on_new`, `on_modified`,
`on_selection_modified`, `on_close`, …): the watcher snapshots the hidden
panel documents as well as the tab documents. Their geometry
(`view.viewport_*` etc.) uses the panel area's rectangle while the panel is
shown, the editor's otherwise.

### Display of statuses and regions

The editor stores both per document (they move with the view between
windows and are dropped when it closes):

- `view.set_status` entries of the **active view** are shown in the window's
  status bar, sorted by `key`, after the transient message and before the
  caret position. An empty `value` erases the entry.
- `view.add_regions` regions are drawn in the text view and on the minimap,
  coloured with the foreground of `scope` in the active colour scheme
  (`region.redish` etc. are just scopes). `flags` are the `sublime.DRAW_*`
  bits:

  | Flag | Value | Meaning |
  |---|---|---|
  | `DRAW_EMPTY` | 1 | draw empty regions as a small box |
  | `HIDE_ON_MINIMAP` | 2 | not on the minimap |
  | `DRAW_EMPTY_AS_OVERWRITE` | 4 | empty regions as a filled block (with `DRAW_EMPTY`) |
  | `PERSISTENT` | 8 | accepted; regions persist with the document anyway |
  | `DRAW_NO_FILL` | 16 | no fill |
  | `DRAW_NO_OUTLINE` | 32 | no outline |
  | `DRAW_SOLID_UNDERLINE` | 64 | solid underline instead of fill/outline |
  | `DRAW_STIPPLED_UNDERLINE` | 128 | dashed underline |
  | `DRAW_SQUIGGLY_UNDERLINE` | 256 | squiggly underline |
  | `HIDDEN` | 512 | not drawn (still in `get_regions`) |
  | `NO_UNDO` | 1024 | accepted; regions are not part of undo |

  Default (`flags` 0) is fill plus outline. `icon` is one of `"dot"`,
  `"circle"`, `"bookmark"`, `"cross"` (drawn as a simple shape in the
  gutter); any other icon path is ignored.

  `annotations` is one minihtml string per region (same count as `regions`),
  drawn right-aligned at the end of the region's last line, with a left
  border in `annotation_color` (a CSS color). Link clicks in an annotation
  fire `navigate_token` with `[href]`; `close_token` fires with `[]` when
  the set is replaced by a new `add_regions` of the same key or erased.

### Phantoms

`view.add_phantom` stores the phantom on the document (per `key`, ids unique
per document, regions mapped through edits like `view.add_regions`); the
window draws each phantom as a rendered minihtml box (`hl-minihtml`, width
limited to the visible text width) in the text view:

- `LAYOUT_BELOW` (1): below the line holding the region's start, at the
  region's start column; `LAYOUT_BLOCK` (2): below the line, at the left edge
  of the text area. Both reserve vertical space below the line (the frame
  carries it as per-row extra height, so wrap, scrolling and
  `view.text_to_layout` / `layout_to_text` / `visible_region` /
  `layout_extent` account for it).
- `LAYOUT_INLINE` (0) takes horizontal space: the line shows blank columns
  at the region's start, as many as the rendered content (plus padding)
  needs, and the content is drawn over them, centred on the row. The text
  after it shifts right (and wraps with it); `view.text_to_layout` and
  clicks account for the gap. A caret at the region's start is drawn before
  the phantom, as text typed there goes before it.

Link clicks in a phantom fire `navigate_token` with `[href]`, like popups.

**`view.find` flags** (`FindFlags` in the public API docs): `LITERAL = 1`
(no regex), `IGNORECASE = 2`, `WHOLEWORD = 4` (only at word boundaries, word
chars per the view's `word_separators`), `REVERSE = 8` (search backwards from
`start_point`; for `find_all` it changes nothing), `WRAP = 16` (wrap around
the end/beginning). Matching uses `hl-search`, `^`/`$` per line. An empty or
invalid pattern finds nothing.

**Geometry units** are DIPs (device-independent pixels), as in Sublime. Layout
coordinates cover the whole document with `(0,0)` at the gutter's top-left;
`viewport_position` is the scroll offset in layout DIPs; window coordinates
are layout − viewport + the view's origin in the window. Without a text
measurer (headless windows, or a view with no frame yet — e.g. reads made
inside `on_query_context`) the monospace cell is `0.6 * em_width` and a
viewport of unknown height reports `viewport_lines * line_height` rows
(`viewport_extent` width `0.0`). `animate` is accepted but scrolling is not
animated yet.

A font zoom (`increase_font_size`) also scales the `px` sizes and images of
HTML boxes (phantoms, annotations), so `viewport_extent`'s *width* is divided
by the zoom (13 pt zoomed to 26 pt reports half the width): the room holds that
many fewer of the box's pixels, and a plugin fitting text to the width stays
right. Heights, `layout_extent` and scroll offsets stay in plain DIPs.

### Popups

`view.show_popup` stores the popup on the document; the window draws it as a
floating box of rendered minihtml (the `hl-minihtml` crate: HTML subset +
CSS subset + `var()`/`color()`, with the colour scheme's predefined variables
`--foreground`, `--background`, `--accent`, `--redish` ... injected) below
the anchor line — above when there is no room — clamped to
`max_width`/`max_height` (DIPs), with the scheme's background/foreground as
chrome. Clicks on `<a href>` links send `on_navigate(href)`.

The popup hides (and `on_hide` fires) on Escape, when the selection changes
unless `KEEP_ON_SELECTION_MODIFIED` (16), on a typed character when
`HIDE_ON_CHARACTER_EVENT` (32), and on mouse move/click/scroll when
`HIDE_ON_MOUSE_MOVE` (4) or `HIDE_ON_MOUSE_MOVE_AWAY` (8, unless the pointer
moves towards the popup); `COOPERATE_WITH_AUTO_COMPLETE` (2) keeps it while
the auto-complete menu is up instead of hiding it. Showing a new popup hides
the old one (its `on_hide` fires). Flag values are the `sublime` popup flags;
`HTML` (1) is accepted and implicit (content is always minihtml).

### HTML sheets and `<img>`

`window.new_html_sheet` opens a tab (in the tab bar, closable, movable,
listed in `window.sheets()`) whose content area renders a minihtml document
with vertical scrolling. The sheet's id is a handle in the view-id number
space, but an HTML sheet is **not** a view: it is absent from
`window.views()` / `views_in_group`, `window.active_view()` is `null` while
one has focus, it fires no view events and it is never restored by hot exit.
In the editor it is a read-only scratch document (so a tab, close and drag
all work unchanged) with the markup attached; the group lays the rendered
page over the empty editor view. Python: `sublime.HtmlSheet` (a `Sheet`;
`set_contents`), `Window.new_html_sheet`, `Window.sheets()` returning
`TextSheet` / `HtmlSheet` objects, `sheets_in_group`, `active_sheet_in_group`,
`get_sheet_index`, `Sheet.set_name/group/close/is_selected/...`. Link clicks
on the page: `subl:command_name {json args}` runs the command in the window,
`http(s)` links open the browser; there is no `on_navigate` for sheets. While
the sheet is the active tab the keyboard scrolls it (arrows, Page Up/Down,
space / shift+space, Home/End); text is selected with a drag, a double click
(word) or primary+A, and primary+C copies it.

An image file opened with `window.open_file` (or from the sidebar / File >
Open) becomes an **image sheet**: like an HTML sheet it is a tab but not a
view (`sheet.kind` is `"image"`, listed by `window.image_sheets`), its page
shows the picture centred and scaled down to fit, and it is never saved.
Python: `sublime.ImageSheet`.

Multi-select: primary+click (Cmd on macOS, Ctrl elsewhere) on a tab adds it
to its group's selection (or removes it); `Window.selected_sheets()` /
`selected_sheets_in_group()` return every selected sheet, `Sheet.is_selected()`
is true for each, `Window.select_sheets()` sets the selection and
`Window.promote_sheet()` makes a transient sheet permanent.

`<img src>` in any minihtml (popups, phantoms, annotations, sheets): `src` is
`res://Packages/...` (read through the package set) or
`data:image/...;base64,...`. PNG, JPEG, GIF (first frame) and SVG are
decoded, recognised by their content rather than the extension or media
type; SVG is rasterised at the used size. `width` / `height`
attributes (px or `%`) or CSS `width` / `height` size it (one dimension keeps
the aspect ratio; CSS lengths in `px`/`pt` follow the display scale like the
attributes, `em`/`%` do not); otherwise the intrinsic size in DIPs
(`name@2x.png` counts half). Images are inline-blocks (they wrap and can sit in `<a>`). The renderer
draws a new `DrawCmd::Image` (RGBA, bilinear), caching textures by pixel hash.

## Side panels (Hyperlime only)

Each window has a **right panel**: a tab strip with a content area, one tab per
panel. Its built-in `outline` tab (kind `tree`) is always there and is not
closable. Plugin panels are added after it, in creation order, without becoming
the active tab. These calls are Hyperlime-only and not part of Sublime's API.
The Python side is the `hyperlime` module (`plugin_host/hyperlime.py`, `import
hyperlime`), so a plugin that must also run in Sublime should guard the import.

A panel has one of three kinds:

| Kind | Content | Python constant |
|---|---|---|
| `tree` | rows of `items` (a tree; click or Enter selects them) | `hyperlime.TREE` |
| `html` | a minihtml page, replaced or appended to | `hyperlime.HTML` |
| `chat` | an html transcript (as `html`) with a real input view below it | `hyperlime.CHAT` |

Requests (Hyperlime only):

| Method | Params | Result / callbacks |
|---|---|---|
| `window.create_side_panel` | `window_id`, `panel_id` (str, chosen by the plugin, e.g. `"agents.chat.1"`), `title`, `kind` (`tree` / `html` / `chat`), `select_token`?, `navigate_token`?, `submit_token`?, `trigger_token`? with `triggers`? (str of ASCII characters), `close_token`? | `panel_id`. Adds a tab without activating it. For an existing id it updates the title and the tokens and keeps the content; the old tokens are dropped. `kind` cannot change (error). The id `outline` is reserved (error). |
| `window.side_panels` | `window_id` | `[{"panel_id", "title", "kind"}]`, the built-in `outline` included. |
| `side_panel.show` | `window_id`, `panel_id`, `focus`? (bool) | `null`. Shows the right panel and activates the tab. |
| `side_panel.close` | `window_id`, `panel_id` | `null`. Removes a plugin tab (the built-in one is an error). Fires no `close_token`. |
| `side_panel.set_tree` | `window_id`, `panel_id`, `items` | `null`. `tree` panels only. Replaces all rows. |
| `side_panel.set_html` | `window_id`, `panel_id`, `html` (minihtml), `follow` (default true) | `null`. `html` and `chat` panels (for `chat`, the transcript, which stays pinned to the bottom if it was at the bottom, unless `follow` is false). |
| `side_panel.append_html` | `window_id`, `panel_id`, `html` | `null`. Appends to the page. The view stays pinned to the bottom if it was at the bottom. |
| `side_panel.input_view` | `window_id`, `panel_id` | `view_id` of the chat input. It is a real document with Markdown syntax that is not listed in `window.views()`, so plugins read and write it with the normal `view.*` API. `chat` panels only. |
| `view.set_outline` | `view_id`, `items` (or `null` to drop them) | `null`. While set, the Outline tab shows these items for the view instead of the syntax outline. An empty list shows an empty outline. Cleared when the view closes. |

**Tree items** (`set_tree` and `view.set_outline`):

```json
{"id": "A.f", "label": "f", "kind": "method", "annotation": "int",
 "region": [8, 12], "view_id": 7, "children": []}
```

Only `id` and `label` are required. `id` must be unique within one tree.
`kind` is one of `class`, `struct`, `enum`, `trait`, `function`, `method`,
`field`, `variable`, `constant`, `module`, `section`, or any string (unknown
kinds render plain); it becomes the row's `kind_<kind>` attribute. `region` is
`[a, b]` in characters; it means something only for an outline, where an item
with a `region` is also selected and revealed in the editor, as syntax outline
rows are. `view_id` and `children` (items, recursively) are optional.

**Callbacks** (`callback` notifications; the tokens are optional and allocated
by the host):

- `select_token`: `[item_id, "preview" | "open"]`. A single click or arrow
  selection is `preview`; a double click or Enter is `open`.
- `navigate_token`: `[href]` when a link in an `html` or `chat` page is
  clicked. `subl:` links are still run as commands by the editor and are not
  sent.
- `submit_token`: `[text]` when the user presses Enter in a chat input
  (Shift+Enter inserts a newline). The editor clears the input after sending.
- `trigger_token`: `[character]` after one of the `triggers` characters was
  typed into a chat input and inserted, whatever keys produced it (Option+L
  types `@` on a German Mac layout). Not fired for pastes or plugin edits.
  The Agents chat opens its `/` and `@` lists with it.
- `close_token`: `[]` when the user closes the tab. Plugin tabs show a close
  button. The token is the last of the panel's group: the host drops all of
  the panel's tokens after it.

**Lifetime**: plugin panels are not saved in the workspace; plugins recreate
them, for example in `plugin_loaded`. If the saved active tab is a plugin panel
that does not exist yet, the Outline tab is active. `side_panel.close` and a
user close both drop the panel's tokens. A panel's callbacks stay registered
until then, and creating it again with the same id replaces them. Unloading or
reloading a plugin module does not close its panels: its tabs keep their
content, and the callbacks still point at the functions of the old module
until the plugin creates the panel again. When the plugin host restarts, the
editor removes all plugin panels of the old host and drops its outline
providers.

**Python API** (`hyperlime`):

```python
TREE, HTML, CHAT = "tree", "html", "chat"

class SidePanel:
    @classmethod
    def create(cls, window, panel_id, title, kind,
               on_select=None, on_navigate=None, on_submit=None,
               on_close=None, on_trigger=None,
               triggers="") -> "SidePanel"
    @classmethod
    def find(cls, window, panel_id) -> "SidePanel | None"
    id: str; window: sublime.Window; kind: str   # read-only properties
    def title(self) -> str
    def show(self, focus=False)
    def close(self)                    # on_close does not run
    def set_tree(self, items)          # TreeItems or dicts; tree panels
    def set_html(self, html, follow=True)  # html and chat panels
    def append_html(self, html)        # html and chat panels
    def input_view(self) -> sublime.View   # chat panels

class TreeItem:
    def __init__(self, id, label, kind=None, annotation=None,
                 region=None, children=())   # region: sublime.Region or (a, b)
    def to_json(self) -> dict

def side_panels(window) -> list       # SidePanel objects, Outline included
def set_outline(view, items_or_none)
```

The callbacks are plain functions: `on_select(item_id, how)`,
`on_navigate(href)`, `on_submit(text)`, `on_trigger(character)` (only with
`triggers`), `on_close()`. They run on the host's
main thread. An exception in one is logged to the console and does not stop
the host. `find` and `side_panels` return the object that `create` returned
for that window and id, so the callbacks registered last are the ones that
run. For the built-in Outline, or for a panel another host created, they
return an object without callbacks.

Example:

```python
import hyperlime

def picked(item_id, how):
    if how == "open":
        sublime.status_message("open " + item_id)

panel = hyperlime.SidePanel.create(window, "symbols", "Symbols", hyperlime.TREE,
                                   on_select=picked)
panel.set_tree([hyperlime.TreeItem("A", "class A", kind="class", region=(0, 40),
                                   children=[hyperlime.TreeItem("A.f", "f")])])
panel.show()
```

## Edit tokens

A text command's `run(edit, ...)` gets an `Edit` whose token the editor
issued with `command.run` (`edit_token`). The editor opens one undo group for
the command and accepts `view.insert/erase/replace` only with the token of a
command that is still running (anything else answers
`{"error": "invalid edit"}`, raised as `ValueError`).

When a plugin runs a command of its own host (`View.run_command`,
`Window.run_command`, `sublime.run_command`) on the main thread, the host runs
it itself, so it is done when the call returns, as in Sublime:

| Method | Params | Result |
|---|---|---|
| `command.begin` | `kind`, `name`, `window_id`, `view_id` | `{"run": bool, "edit_token"?: int}`; `run` is false if the editor has a command of that name |
| `command.end` | `edit_token` | `null` (text commands only) |

Between the two the editor does nothing but serve the host, for at most the
`5 s` of `command.run`. Such a command shares the undo group of a command
already running on the view. From another thread, or for a command of another
host, `*.run_command` goes to the editor, which runs it a little later.

## Command hooks

Before the editor runs a text or window command (native or plugin, from a
key binding, menu, palette or `run_command`), it sends `event.on_text_command`
(view commands) / `event.on_window_command` (window commands) with the
`200 ms` timeout — but only when the host's `hooks` list contains the event,
so with no listener there is no IPC at all. A listener's `[name, args]`
answer rewrites the command (run in the same scope, without re-asking the
listeners); an empty name cancels it; `null` leaves it unchanged. After a
command ran, `on_post_text_command` / `on_post_window_command` is sent as an
`event` notification (fire-and-forget). While the editor waits for a hook
answer it serves the host's API calls normally (through the window the
command runs in); commands a plugin itself triggers through
`view.run_command` / `window.run_command` are not hooked again (the host is
busy), like `on_query_context` answers. Commands the host runs itself
(`command.begin`) are the exception: it asks and tells its own listeners. Application commands have no hooks.

Palette (`.sublime-commands`) and menu (`.sublime-menu`) entries naming
plugin commands get their `is_enabled` / `is_visible` / `is_checked` /
`description` from `command.query` (one call per entry with a list `what`,
cached while the palette is open / the menus are resolved); while it waits
the host may only read the queried view (`on_query_context`-style access).

Selecting a palette entry whose command has an `input()` handler (asked
with `command.query` `what: "input"` — this is also how `.sublime-commands`
entries that omit args get their arguments) switches the palette into input
mode instead of running the command: a breadcrumb (the command's
`input_description()`, then each step's `description(arg)`), a text field
(`placeholder`, `initial_text`, `initial_selection`) and, for a list step,
the fuzzy-filtered `list_items` rows. Typing asks `preview` (fast timeout;
shown as the single unfiltered row for a text step, or as the highlighted
row's detail line for a list step); Enter asks `validate` then `confirm` and
`next`, and either advances the chain (pushing the next handler's step),
pops back (`back` type or Escape, dropping the popped step's argument) or,
when `next` is null, runs the command with every collected argument merged
into its args. Escape at the first step (or closing the palette) sends
`cancel` to the live handler.

## Several hosts

The editor runs one host per Python it has. With a single Python the host
has `python_role` `all` and loads every package. With a second, newer one
(`Local/Python/3.15` from "Install Python", or `python_interpreter_modern`)
there are two hosts: index 0 with role `legacy` loads the packages whose
`.python-version` is 3.8 or older, is missing or cannot be read (Sublime
treats a missing file as 3.3); index 1 with role `modern` loads those that ask
for 3.9 or newer (3.13, 3.14, ...). A host with role `all` lists the packages
that asked for a newer Python in `wants_newer`, so the editor can suggest
installing one. Libraries are looked up in `Lib/python38` and `Lib/python33`
by a `legacy` host, in `Lib/python315`, `Lib/python314` and `Lib/python313`
by a `modern` one (`all`: all of them).

The editor sends every command to the host that registered it (the union of
the hosts' `commands.changed` is what it offers), events and notifications to
all hosts, `on_query_context` / `on_text_command` to each host in turn until
one answers, and merges the `on_query_completions` answers. Ids a host hands
out and the editor sends back (callback tokens, input handler ids) carry the
host's index in the bits above `1 << 40` (`sublime.HOST_ID_SHIFT`), so
`callback` notifications and `input.call` requests reach the host that made
them.

## Packages

`plugins.load_all` imports the top-level `*.py` of every package of
`packages_path` (loose `Packages/NAME/` dirs) **and** of every
`NAME.sublime-package` zip in `installed_packages_path` (via `zipimport`:
the package's `__path__` points at the zip). A loose `Packages/NAME/` dir
overrides the files of `Installed Packages/NAME.sublime-package` (its dir
comes first in `__path__`, the zip supplies the rest). A package's
`.python-version` file (loose or in the zip) says which Python it runs on
(see "Several hosts"). Saving a loose `.py` under the packages path sends
`plugins.reload` (zips are not reloaded).

Libraries (what Package Control installs for `dependencies.json`) live in
`Lib/python38` next to `Packages` (the data directory); the host puts that
directory on `sys.path` when loading. The Python modules of Sublime's
`Default` package that plugins import are provided by the host
(`plugin_host/Default/`: `Default.sort`, `Default.paste_from_history`, `Default.history_list`,
`Default.comment` and `Default.exec`, the `exec` window command build systems run) unless the data
directory has its own `Packages/Default/<module>.py`. A build system's `target` names a window command that runs the build (the
expanded system is its arguments; `{"kill": true}` cancels); `exec` is the
built-in runner. The private
`sublime_api` module can be imported, but its functions are not implemented.
The package compatibility suite (`plugin_host/compat`) exercises all of this
with real packages.

## Lifecycle

1. Editor spawns the host, sends `host.init`, then `plugins.load_all`.
2. The host pushes `commands.changed`, then calls `plugin_loaded()` in each
   module (after all modules imported, as Sublime does).
3. Editor sends `event` notifications as things happen and routes unknown
   commands with `command.run`.
4. Saving a `.py` under the packages path sends `plugins.reload`.
5. On quit the editor sends `host.shutdown` (with a 1 s grace) and kills the
   process if it doesn't exit. If the host dies, the editor logs it, drops all
   plugin commands and restarts it once after 1 s.
