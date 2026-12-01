# Plugin host protocol

Hyperlime runs Python plugins in a separate process, the **plugin host**: a
plain Python 3.8+ interpreter running `plugin_host/host.py`. The host loads
Hyperlime's own (clean-room) `sublime` and `sublime_plugin` modules, then the
plugins of every package. This document is the contract between the editor
(Rust, `hl-ipc` + `crates/hyperlime/src/plugins/`) and the host (Python,
`crates/hyperlime/plugin_host/`).

## Transport

- The editor spawns `python3 -u host.py` (interpreter from the setting
  `python_interpreter`, else `$HL_PYTHON`, else `python3` on `PATH`).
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
  `event.query_context`, `event.on_text_command`, `event.on_window_command`
  and `command.query`, `5 s` for `command.run` and `event.on_pre_save`.
  On timeout the editor carries on as if the answer were "no / not handled"
  and logs it; the late response is dropped.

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
| `host.init` | `packages_path`, `installed_packages_path`, `cache_path`, `user_dir`, `platform` (`osx`/`linux`/`windows`), `arch`, `version` (int), `channel` | `{}` |
| `plugins.load_all` | — | `{"loaded": [module names], "errors": [str], "hooks": [str]}` |
| `plugins.reload` | `path` (a `.py` under the packages path) | `{"loaded": [...], "errors": [...], "hooks": [...]}` |
| `command.run` | `kind` (`text`/`window`/`application`), `name`, `args` (object or null), `window_id`, `view_id`, `edit_token` (text commands only) | `{"ran": bool}` |
| `command.query` | `kind`, `name`, `args`, `window_id`, `view_id`, `what` (`is_enabled`/`is_visible`/`is_checked`/`description`, or a list of them, answered as an object) | bool / str / null, or an object |
| `event.query_context` | `view_id`, `key`, `operator` (int, `sublime.OP_*`), `operand`, `match_all` | `true`/`false`/`null` (null: no listener knows the key) |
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

### Notifications

- `commands.list_request` is not needed: the host *pushes* its commands (see
  `commands.changed` below).
- `event` `{"name": <str>, "view_id"?, "window_id"?, ...}`: the host runs the
  matching `EventListener` / `ViewEventListener` methods, then queues the
  `_async` variants on its async thread. Names (all with `view_id` unless
  noted): `on_new`, `on_load`, `on_pre_save`, `on_post_save`, `on_modified`,
  `on_selection_modified`, `on_activated`, `on_deactivated`, `on_close`
  (sent before the view handle dies), `on_pre_close`, `on_post_text_command`
  (+`name`,`args`), `on_new_window` (`window_id`), `on_pre_close_window`
  (`window_id`), `on_post_window_command` (`window_id`,`name`,`args`),
  `on_exit`.
- `callback` `{"token": <int>, "args": [..]}`: runs a Python callback the host
  registered earlier (quick panel `on_select`/`on_highlight`, input panel
  `on_done`/`on_change`/`on_cancel`). The host drops a token after its
  terminal call (`on_select`, `on_done`, `on_cancel`).

## Host → editor

### Notifications

- `commands.changed` `{"text": [names], "window": [names], "application": [names], "hooks": [str]}`:
  the full set of plugin commands and of implemented event hooks, sent after
  every (re)load. The editor routes
  a command it doesn't implement natively to the host if its name is here.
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
| `app.error_message` | `message` | `null` (shown as a status message + log) |
| `app.message_dialog` | `message` | `null` |
| `app.get_clipboard` | — | str |
| `app.set_clipboard` | `text` | `null` |
| `app.score_selector` | `scope`, `selector` | int |
| `app.find_resources` | `pattern` (file name glob) | `["Packages/..."]` |
| `app.load_resource` | `name` | str (error if missing; Python raises `FileNotFoundError`) |
| `app.log_commands` / `app.log_input` | `flag` | `null` |

**Settings**

| Method | Params | Result |
|---|---|---|
| `settings.get` | `target`, `key` | value or `null` |
| `settings.has` | `target`, `key` | bool |
| `settings.set` | `target`, `key`, `value` | `null` |
| `settings.erase` | `target`, `key` | `null` |
| `settings.to_dict` | `target` | object |
| `settings.save` | `file` | `null` (writes the user layer of that file) |

`add_on_change` / `clear_on_change` are host-side: the editor sends `event`
`{"name": "settings_changed", "target": ...}` and the host compares values.

**Window**

| Method | Params | Result |
|---|---|---|
| `window.active_view` | — | `view_id` or 0 |
| `window.views` | — | `[view_id]` |
| `window.num_groups` / `window.active_group` | — | int |
| `window.active_view_in_group` | `group` | `view_id` or 0 |
| `window.views_in_group` | `group` | `[view_id]` |
| `window.get_view_index` | `view_id` | `[group, index]` |
| `window.focus_view` | `view_id` | `null` |
| `window.focus_group` | `group` | `null` |
| `window.new_file` | `syntax`? | `view_id` |
| `window.open_file` | `path`, `flags` | `view_id` (`path` may end in `:row:col` with `ENCODED_POSITION`) |
| `window.find_open_file` | `path` | `view_id` or 0 |
| `window.run_command` | `name`, `args` | `null` |
| `window.folders` | — | `[str]` |
| `window.project_file_name` | — | str or `null` |
| `window.project_data` / `window.set_project_data` | — / `data` | object or `null` / `null` |
| `window.extract_variables` | — | object (`file`, `file_path`, `file_name`, `file_base_name`, `file_extension`, `folder`, `packages`, `platform`, `project*`) |
| `window.show_quick_panel` | `items` (str, `[str,..]` rows or `{trigger, details, annotation, kind}`), `flags` (`MONOSPACE_FONT`/`KEEP_OPEN_ON_FOCUS_LOST` accepted, not rendered yet), `selected_index`, `placeholder`, `token` | `null`; later `callback` notifications with `[index]` (`-1` = cancelled) on the select token and, if `highlight_token` is set, `[index]` per highlight. Opening a new panel cancels the open one (its token fires `-1`) |
| `window.show_input_panel` | `caption`, `initial_text`, `done_token`, `change_token`?, `cancel_token`? | `0` this wave (the input panel is a widget without a Document behind it, so there is no input view id); later `callback`s with `[text]` on done/change and `[]` on cancel |
| `window.create_output_panel` | `name`, `unlisted` | `view_id` of a hidden scratch document (no tab, not in `window.views()`); an existing panel of that name is returned as is |
| `window.find_output_panel` | `name` | `view_id` or 0 |
| `window.destroy_output_panel` | `name` | `null` (hides the panel if shown) |
| `window.panels` | — | `["output.NAME", ..]` (listed panels only) |
| `window.active_panel` | — | `"output.NAME"` / `"find"` / … of the shown panel, or `null` |
| `window.status_message` | `message` | `null` |

Panels are displayed with `show_panel {"panel": "output.NAME", "toggle"?}` /
`hide_panel`: the panel's document text is shown read-only in the output
panel widget at the bottom of the window and refreshed when the document
changes (`output.exec` without a plugin panel of that name still shows the
build output).

**View**

| Method | Params | Result |
|---|---|---|
| `view.window` | — | `window_id` or 0 |
| `view.is_valid` | — | bool |
| `view.buffer_id` | — | int |
| `view.file_name` | — | str or `null` |
| `view.name` / `view.set_name` | — / `name` | str / `null` |
| `view.is_dirty`, `view.is_read_only`, `view.is_scratch`, `view.is_loading` | — | bool |
| `view.set_read_only`, `view.set_scratch` | `flag` | `null` |
| `view.size` | — | int |
| `view.substr` | `region` (`[a,b]`) | str |
| `view.change_count` | — | int |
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
| `view.find` | `pattern`, `start_point`, `flags` | region (`[-1,-1]` when not found; no wrap) |
| `view.find_all` | `pattern`, `flags` | `[region]` (the Python side handles `fmt`/`extractions` itself) |
| `view.rowcol` | `point` | `[row, col]` |
| `view.text_point` | `row`, `col` | int |
| `view.scope_name` | `point` | str |
| `view.extract_scope` | `point` | region (same scope, searched within the line) |
| `view.context_backtrace` | `point` | `[str]` (the scope stack, outermost first) |
| `view.style_for_scope` | `scope` | `{"foreground": "#rrggbb", "background"?, "bold"?, "italic"?}` from the active color scheme |
| `view.match_selector` | `point`, `selector` | bool |
| `view.score_selector` | `point`, `selector` | int |
| `view.syntax` | — | `{"path", "name", "scope", "hidden"}` or `null` |
| `view.assign_syntax` | `syntax` (resource path or `scope:...`) | `null` |
| `view.encoding` / `view.set_encoding` | — / `encoding` | str / `null` |
| `view.line_endings` / `view.set_line_endings` | — / `line_endings` | str / `null` |
| `view.set_status` / `view.erase_status` / `view.get_status` | `key`, `value`? | `null` / `null` / str |
| `view.add_regions` | `key`, `regions`, `scope`, `icon`, `flags` | `null` |
| `view.get_regions` | `key` | `[region]` (kept up to date across edits) |
| `view.erase_regions` | `key` | `null` |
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
| `view.element` | — | str or `null` (`"output.NAME"` for an output panel view; other views have none yet) |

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

**`view.find` flags**: `LITERAL = 1` (no regex), `IGNORECASE = 2`; matching uses
`hl-search` with the view's `word_separators`, `^`/`$` per line, no wrap. An
empty or invalid pattern finds nothing.

**Geometry units** are DIPs (device-independent pixels), as in Sublime. Layout
coordinates cover the whole document with `(0,0)` at the gutter's top-left;
`viewport_position` is the scroll offset in layout DIPs; window coordinates
are layout − viewport + the view's origin in the window. Without a text
measurer (headless windows, or a view with no frame yet — e.g. reads made
inside `on_query_context`) the monospace cell is `0.6 * em_width` and a
viewport of unknown height reports `viewport_lines * line_height` rows
(`viewport_extent` width `0.0`). `animate` is accepted but scrolling is not
animated yet.

## Edit tokens

A text command's `run(edit, ...)` gets an `Edit` whose token the editor
issued with `command.run` (`edit_token`). The editor opens one undo group for
the command and accepts `view.insert/erase/replace` only with the token of a
command that is still running (anything else answers
`{"error": "invalid edit"}`, raised as `ValueError`).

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
busy), like `on_query_context` answers. Application commands have no hooks.

Palette (`.sublime-commands`) and menu (`.sublime-menu`) entries naming
plugin commands get their `is_enabled` / `is_visible` / `is_checked` /
`description` from `command.query` (one call per entry with a list `what`,
cached while the palette is open / the menus are resolved); while it waits
the host may only read the queried view (`on_query_context`-style access).
Entries of commands with an `input()` handler are not supported yet.

## Packages

`plugins.load_all` imports the top-level `*.py` of every package of
`packages_path` (loose `Packages/NAME/` dirs) **and** of every
`NAME.sublime-package` zip in `installed_packages_path` (via `zipimport`:
the package's `__path__` points at the zip). A loose `Packages/NAME/` dir
overrides the files of `Installed Packages/NAME.sublime-package` (its dir
comes first in `__path__`, the zip supplies the rest). A package's
`.python-version` file (loose or in the zip) is only logged — the host runs
a single interpreter. Saving a loose `.py` under the packages path sends
`plugins.reload` (zips are not reloaded).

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
