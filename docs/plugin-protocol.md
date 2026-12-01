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
  `event.query_context` and `event.on_text_command`, `5 s` for `command.run`.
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
| `plugins.load_all` | — | `{"loaded": [module names], "errors": [str]}` |
| `plugins.reload` | `path` (a `.py` under the packages path) | `{"loaded": [...], "errors": [...]}` |
| `command.run` | `kind` (`text`/`window`/`application`), `name`, `args` (object or null), `window_id`, `view_id`, `edit_token` (text commands only) | `{"ran": bool}` |
| `command.query` | `kind`, `name`, `args`, `window_id`, `view_id`, `what` (`is_enabled`/`is_visible`/`is_checked`/`description`) | bool / str / null |
| `event.query_context` | `view_id`, `key`, `operator` (int, `sublime.OP_*`), `operand`, `match_all` | `true`/`false`/`null` (null: no listener knows the key) |
| `event.on_text_command` | `view_id`, `name`, `args` | `null` or `[name, args]` (rewrite) |
| `event.on_window_command` | `window_id`, `name`, `args` | `null` or `[name, args]` |
| `host.shutdown` | — | `{}`; the host calls `plugin_unloaded()` everywhere and exits |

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

- `commands.changed` `{"text": [names], "window": [names], "application": [names]}`:
  the full set of plugin commands, sent after every (re)load. The editor routes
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
| `window.show_quick_panel` | `items` (str, `[str,..]` rows or `{trigger, details, annotation, kind}`), `flags`, `selected_index`, `placeholder`, `token` | `null`; later `callback` notifications with `[index]` (`-1` = cancelled) on the select token and, if `highlight_token` is set, `[index]` per highlight |
| `window.show_input_panel` | `caption`, `initial_text`, `done_token`, `change_token`?, `cancel_token`? | `view_id` of the input view or 0 |
| `window.create_output_panel` | `name`, `unlisted` | `view_id` |
| `window.find_output_panel` | `name` | `view_id` or 0 |
| `window.destroy_output_panel` | `name` | `null` |
| `window.status_message` | `message` | `null` |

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
| `view.word` | `region` | region |
| `view.classify` | `point` | int (`CLASS_*` bits) |
| `view.find` | `pattern`, `start_point`, `flags` | region (`[-1,-1]` when not found) |
| `view.find_all` | `pattern`, `flags` | `[region]` (the Python side handles `fmt`/`extractions` itself) |
| `view.rowcol` | `point` | `[row, col]` |
| `view.text_point` | `row`, `col` | int |
| `view.scope_name` | `point` | str |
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
| `view.show` | `region`, `show_surrounds` | `null` |
| `view.show_at_center` | `region` | `null` |
| `view.visible_region` | — | region |
| `view.viewport_position` / `view.set_viewport_position` | — / `xy`, `animate` | `[x,y]` / `null` |
| `view.viewport_extent` / `view.line_height` / `view.em_width` | — | `[w,h]` / float / float |
| `view.text_to_layout` / `view.layout_to_text` | `point` / `xy` | `[x,y]` / int |
| `view.fold` / `view.unfold` | `regions` | bool / `[region]` |
| `view.close` | — | bool |
| `view.element` | — | str or `null` (e.g. `"output:exec"`, `"input:input"`) |

## Edit tokens

A text command's `run(edit, ...)` gets an `Edit` whose token the editor
issued with `command.run` (`edit_token`). The editor opens one undo group for
the command and accepts `view.insert/erase/replace` only with the token of a
command that is still running (anything else answers
`{"error": "invalid edit"}`, raised as `ValueError`).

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
