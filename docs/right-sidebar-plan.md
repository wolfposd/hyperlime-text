# Right sidebar with tabbed panels — plan

> Status: Phases 1–3 and 4a done (branch `right-panel`) · 2026-12-21

A per-window **right panel**: a tab strip plus a content area. Each tab is a
*panel* of one content kind. First users: a language outline (classes,
methods, fields, functions — like Eclipse's Outline view) and LLM agent chats.

## Decisions

| Question | Decision |
|---|---|
| Where do agents run? | **Python plugins** (plugin host), not the Rust core. Network code and secrets stay out of the editor process; host crashes are isolated. |
| One panel per window or per group? | **One per window**, like VS Code and Eclipse. |
| Move panels between left and right sidebars? | **Later.** Keep the panel model side-agnostic so it can be added. |
| Agent backends | **Two backend families behind one Python interface** (see Phase 4): direct API (key-based) and ACP (subscription logins). |

## Current state (what we build on)

- `Shell::new` (`crates/hyperlime/src/shell.rs`) lays out
  `main_row = [sidebar_container, editor_column]`. Before Phase 1 the sidebar
  width was a fixed 240px; Phase 1 made it resizable and persisted.
- Reusable `hl-ui` widgets: `TabBar`, `TreeView`, `TextLine`, `Embed` (a real
  editor view, as the output panel uses), `Splitter`; plus `HtmlSheetView`
  (`crates/hyperlime/src/html_sheet.rs`, scrollable minihtml with links and
  selection).
- `Highlighter::symbols()` (`hl-syntax`) gives a **flat**
  `Vec<Symbol { name, region, kind, scope }>` from `showInSymbolList`;
  `HighlightWorker::symbols()` **blocks** up to a timeout.
- Plugins run out of process (Python) and talk through `plugins/api.rs`; the
  LSP package already runs there.

## Panel content kinds

| Kind | Built from | Used by |
|---|---|---|
| `Tree` | `TreeView` + optional `TextLine` filter | Outline; later problems, bookmarks |
| `Html` | `HtmlSheetView` | Rendered output, agent transcripts |
| `Chat` | `Html` transcript + `Embed` input below it | LLM agents |

Providers: built-in Rust (Outline) and plugins (LSP outlines, agent chats, …).

## Phase 1 — the right panel shell (no real content)

1. **Model** (`window.rs`): `RightPanel { visible, width, tabs: Vec<PanelTab>, active }`,
   `PanelTab { id, title, kind }`, `PanelKind { Tree, Html, Chat }`. A
   built-in placeholder `outline` tab.
2. **Layout** (`shell.rs`): third child of `main_row` after `editor_column`:
   `right_sidebar_container` → `side_tabset_control` (`TabBar`) +
   `side_panel_content` (one child per tab, only the active one shown).
   Update the module doc diagram.
3. **Splitters**: draggable splitter between `editor_column` and the right
   panel (reuse the group-splitter drag code). Same for the left sidebar, so
   `sidebar_width` becomes real.
4. **Commands**: `toggle_right_panel`, `show_right_panel {"panel": id, "focus": bool}`,
   `next_right_panel_tab`, `prev_right_panel_tab`, `focus_right_panel`;
   View menu, command palette and default keys; keymap context
   `right_panel_focus`.
5. **Persistence**: `right_panel { visible, width, active, tabs }` in
   `WindowSnapshot` and hot exit. Distraction-free hides and restores it.
6. **Theme**: element classes `right_sidebar_container`,
   `side_tabset_control`, `side_tab_control`, `side_tab_label`,
   `side_panel_content` in the bundled Hyperlime themes; third-party themes
   fall back to sidebar styling.
7. **Tests**: layout, toggle, splitter drag, persistence round trip, focus
   routing.

## Phase 2 — built-in Outline (syntax symbols)

1. Non-blocking symbols request on `HighlightWorker` (like the
   "index without waiting" path); refresh debounced ~300 ms after edits and
   immediately on tab or syntax change.
2. Nesting (`outline.rs`, pure + unit-tested): containment by
   `meta.class`/`meta.namespace`/`meta.function`-style scope extents via
   `scope_ranges`; indentation fallback.
3. Fields/members: Hyperlime-only `showInOutline` key in new
   `Outline.tmPreferences` for Java, C#, TS, Python, Rust, C++
   (metadata in `hl-syntax/src/metadata.rs`).
4. Behaviour: click selects + reveals, double-click focuses the editor; kind
   icons (`icon_outline_class`, `_method`, `_field`, …); follow caret
   (`outline_follow_caret`); sort A–Z/position, collapse all, fuzzy filter;
   expansion state per document.

### Phase 2 status / follow-ups

- Done: `Highlighter::outline` (scope frames, indentation and heading
  nesting, `outlineNesting` preference); non-blocking worker request; the
  Outline tab (filter, follow caret, sort, collapse/expand all, per-kind
  label colours); row ids from the name path, so collapsed state survives
  edits above a symbol.
- Not yet: per-kind icons (the theme engine only draws folder/file glyphs
  for tree rows; `icon_outline_<kind>` classes are already set); field
  symbol lists for languages that lack them (`Outline.tmPreferences`);
  grouping a Rust `struct` with its `impl`; double click on a folder row
  only toggles it.

## Phase 3 — plugin API for panels

1. Hyperlime-only protocol namespace (documented in `docs/plugin-protocol.md`):
   `window.create_side_panel(id, title, kind)`, `close()`, `show(focus)`;
   Tree: `set_tree(items)` + `on_select(id)`; Html: `set_html`,
   `append_html` (streaming) + `on_navigate(href)`; Chat: `input_view()`
   (a real `View`) + `on_submit(text)`.
2. Python `hyperlime` module with a `SidePanel` class; covered in
   `fake_editor.py` and end-to-end tests.
3. `view.set_outline(items)`: a plugin (e.g. an LSP `documentSymbol` bridge)
   replaces the syntax outline for that view.

### Phase 3 protocol contract (host → editor requests)

All are Hyperlime-only; the Sublime compat surface is untouched. Callbacks
use the existing token mechanism (`callback` notification
`{"token", "args"}`); tokens are optional and allocated by the host.

| Method | Params | Result / callbacks |
|---|---|---|
| `window.create_side_panel` | `window_id`, `panel_id` (str, plugin-chosen, e.g. `"agents.chat.1"`), `title`, `kind` (`"tree"` / `"html"` / `"chat"`), `select_token`?, `navigate_token`?, `submit_token`?, `close_token`? | `panel_id`. Adds a tab (after the built-in ones) without activating it. Calling it again for an existing id updates title and tokens and keeps the content. `kind` cannot change (error). The id `outline` is reserved. |
| `window.side_panels` | `window_id` | `[{"panel_id", "title", "kind"}]`, built-in panels included (`outline`, kind `tree`). |
| `side_panel.show` | `window_id`, `panel_id`, `focus`? (bool) | `null`. Shows the right panel and activates the tab. |
| `side_panel.close` | `window_id`, `panel_id` | `null`. Removes a plugin tab (built-ins: error). Fires no `close_token`. |
| `side_panel.set_tree` | `window_id`, `panel_id`, `items` | `null`. `kind` must be `tree`. |
| `side_panel.set_html` | `window_id`, `panel_id`, `html` (minihtml) | `null`. `html` or `chat` kinds (chat: the transcript). |
| `side_panel.append_html` | `window_id`, `panel_id`, `html` | `null`. Appends to the page; keeps the view pinned to the bottom if it was at the bottom. |
| `side_panel.input_view` | `window_id`, `panel_id` | `view_id` of the chat input: a real Document (Markdown syntax, `is_widget`-like, not listed in `window.views()`), so plugins read/write it with the normal `view.*` API. `chat` kind only. |
| `view.set_outline` | `view_id`, `items` (or `null` to drop) | `null`. While set, the Outline tab shows these items for that view instead of the syntax outline. Cleared when the view closes. |

**Tree items** (used by `set_tree` and `view.set_outline`): `{"id": str,
"label": str, "kind"?: str, "annotation"?: str, "region"?: [a, b] (chars,
only meaningful for outline / with view_id), "view_id"?: int,
"children"?: [items]}`. `kind` is one of `class`, `struct`, `enum`,
`trait`, `function`, `method`, `field`, `variable`, `constant`, `module`,
`section` or any string (unknown kinds render plain); it becomes the row's
`kind_<kind>` attribute. Ids must be unique within one tree.

**Callbacks**:
- `select_token`: `[item_id, "preview" | "open"]` (single click / arrow
  selection = `preview`; double click / Enter = `open`). Outline provider
  items with a `region` are additionally handled by the editor (select and
  reveal), exactly like syntax outline rows.
- `navigate_token`: `[href]` for link clicks in html/chat pages. `subl:`
  links are still run as commands by the editor and are not sent.
- `submit_token`: `[text]` when the user presses Enter in a chat input
  (Shift+Enter inserts a newline); the editor clears the input after
  sending.
- `close_token`: `[]` when the user closes the tab (plugin tabs show a close
  button).

**Lifetime**: plugin panels are not saved in the workspace; plugins
recreate them (e.g. in `plugin_loaded`). If the saved active tab is a
plugin panel that does not exist yet, the Outline tab is active. When the
plugin host restarts, all plugin panels of the old host are removed and
outline providers dropped.

**Python API** (`plugin_host/hyperlime.py`, importable as `import
hyperlime`):

```python
TREE, HTML, CHAT = "tree", "html", "chat"
class SidePanel:
    @classmethod
    def create(cls, window, panel_id, title, kind,
               on_select=None, on_navigate=None, on_submit=None,
               on_close=None) -> "SidePanel"
    @classmethod
    def find(cls, window, panel_id) -> "SidePanel | None"
    id: str; window: sublime.Window; kind: str
    def title(self) -> str
    def show(self, focus=False): ...
    def close(self): ...
    def set_tree(self, items): ...      # list of TreeItem or dicts
    def set_html(self, html): ...
    def append_html(self, html): ...
    def input_view(self) -> sublime.View
class TreeItem:  # (id, label, kind=None, annotation=None, region=None,
                 #  children=()) ; region: sublime.Region or (a, b)
    def to_json(self) -> dict
def side_panels(window) -> list[SidePanel]
def set_outline(view, items_or_none): ...
```

## Phase 4 — LLM agents (Python package `Hyperlime Agents`)

Core: `Chat` kind — transcript auto-scrolls on append unless the user
scrolled up; Enter submits, Shift+Enter newline (context
`side_panel_input`); Markdown input syntax; `subl:` links for open file at
line / apply edit / show diff.

Backends behind one Python `AgentBackend` interface
(`start_session`, `prompt`, streamed events, `cancel`, permission requests):

| Backend | Auth | Covers |
|---|---|---|
| **Direct API** | API key (keychain or env var) | Anthropic API; later OpenAI, Mistral APIs |
| **ACP client** (Agent Client Protocol: JSON-RPC over stdio to an agent subprocess) | The agent's own login | **Claude Code** (Claude Pro/Max/Team/Enterprise subscription login) via its ACP adapter; later Codex (ChatGPT login), Gemini CLI, Mistral Vibe, others that speak ACP |

Notes:
- A subscription login (e.g. a Claude Team seat) is used **through the
  vendor's own agent** (Claude Code) over ACP; the editor never handles
  those OAuth tokens itself. Direct API access uses API keys.
- Antigravity: check for an ACP or CLI entry point when we get there; if
  none, it is out of scope.
- The ACP client serves the agent's file reads/writes, terminal and
  permission requests through the existing window/view API; writes require
  confirmation in the transcript.
- Each conversation is its own closable panel tab; transcripts can be saved.

### Phase 4 status

- **4a done:** bundled package `Hyperlime Agents`
  (`crates/hyperlime/plugin_host/Hyperlime Agents/`): `AgentBackend`
  interface (`backends/base.py`), Anthropic Messages API backend over
  stdlib HTTP (the embedded Python 3.8 host cannot use the SDK), chat
  controller with streaming Markdown rendering, `@selection` / `@file`,
  commands New Chat / Stop / Clear Chat / Set Anthropic API Key, settings
  file. Verified end to end in the real editor against a local fake API.
- **4b done:** ACP client backend (`backends/acp.py`): one agent subprocess
  per chat, started on the first prompt. Agents from the `acp_agents`
  setting: Claude Code, Codex, Gemini CLI and Mistral Vibe by default. The
  backend handles `initialize`, `session/new`, `session/prompt`,
  `session/cancel`, `session/update` (text, thoughts, tool calls with
  updates, plans), `session/request_permission` (links in the transcript;
  Stop and close answer as cancelled) and `fs/read_text_file` /
  `fs/write_text_file`. Reads and writes go through the open buffer when
  the file is open in the window (a write replaces the buffer and saves it).
  Login problems show the agent's `login_hint`. New commands: "Agents:
  New Chat With…" and one palette entry per default agent. Tests:
  `tests/test_agents_acp.py` with `tests/fake_acp_agent.py`.
  Not done yet: the Hyperlime system prompt is not sent to ACP agents (ACP
  has no slot for it); no terminal capability (`terminal: false`); no
  `authenticate` flow (login happens in the agent's own terminal); the
  agents were checked against the fake agent only, not the real adapters.
- **Chat settings (done):** each chat has a settings bar above its header:
  one button per option (Model, Effort, and for ACP agents the permission
  mode and the other `configOptions` the agent offers, or the legacy
  `modes`/`models`). A click opens its choices as a dropdown at the
  button (`hyperlime.show_menu`, `at=POINTER`); "Agents: Chat Settings…" lists them. An ACP chat starts its agent as it opens
  (the bar shows "Starting…"); a failed start shows its error and the next
  message retries it. The API backend's Model and Effort are local: a chat's
  values override the `model` and `effort` settings for its requests
  (the Model choices are the models `GET /v1/models` lists for the key,
  fetched when the button is first clicked and kept six hours per API and
  key; a non-empty `api_models` lists them instead). The last value chosen per backend
  and option is remembered in `Hyperlime Agents State.sublime-settings`
  and applied to new chats; `acp_agents.<key>.options` wins over it. The
  session interface (`backends/base.py`): `options`, `state`, `start()`,
  `set_option(id, value, done)`, `refresh_choices(id, done)` and listeners for `ready`, `failed` and
  `options`. Tests: `tests/test_agents_options.py`, and the `config` and
  `legacy` scenarios of `tests/fake_acp_agent.py`.
- **Working line (done):** while a turn runs, the end of the transcript
  shows "Working for 1m 10s…" next to Stop, or "Waiting for your answer"
  while a permission request is open, with a spinner. "Starting Claude
  Code…" at the top has one too, from the moment the tab opens until the
  agent is ready. Side panel calls mark the window for a redraw
  (`side_panel` in `plugins/api.rs`). A chat's page
  follows its end unless scrolled up, and a selection survives updates
  that only change what comes after it.
- **Folded steps (done, `chat.py`):** each tool call and each stretch of
  thinking is one line that opens to its command (or arguments) and result.
  While a turn runs its last `LIVE_STEPS` steps show, older ones behind "N
  earlier steps"; afterwards all of them, with the texts before the last
  one, fold into "Worked for 1m 40s" above the answer. Errors, open
  permission requests and (during the turn) the plan never fold.
- **Working folder (done, `agents.py`):** a window with several folders
  gives a picker of them. Without a folder, a menu offers the current
  file's folder, home, "Browse folders…" (`browse_folders`: a quick panel
  that walks the disk, type to filter) and the system dialog.
- **`/` and `@` completion (done, `completion.py`):** the chat panel asks
  for the triggers `/@` (`trigger_token`), so the editor reports those
  characters as typed, whatever the keyboard layout; no global
  `on_modified` hook. `/` in an empty input lists `/clear` (handled by the
  chat) and the agent's `available_commands_update` commands, which are
  sent as text (`/compact` works with Claude Code). `@` at the start or
  after a space lists `@selection`, `@file`, the open files and the files
  under the chat's folder. On send, every `@path` naming a file is appended
  as a `<file path>` element with the buffer text (unsaved edits
  included), 200 KB at most. Both lists open just above the chat input
  and grow upward (`hyperlime.show_menu(at=INPUT)`), not at the top like
  the command palette. A quick panel opened from a chat input gives the
  focus back to it when it closes. Tests:
  `tests/test_agents_completion.py`.
- **Install Node.js (done, `src/node_install.rs`):** the palette command
  downloads the pinned Node.js LTS from nodejs.org (SHA-256 per platform,
  tar.gz or zip) into `Local/Node/<version>/`. An agent whose command is
  `npx` / `npm` / `node` runs on the user's own Node.js when it is 22 or
  newer, else on the downloaded one (first on its PATH, with npm's cache in
  `Local/Node/npm-cache`); with neither, the chat's error card has an
  "Install Node.js" button. Plugins see it through `app.node_path`.
  Tests: `tests/test_agents_node.py`, `node_install` in Rust.
- **Pinned adapters (done, `backends/npm_adapters.py`):** the npm agents
  name `npm: {package, version, bin}` (+ `args`) instead of `npx -y`. The
  first start installs that exact version with the chosen Node.js
  (`npm install --ignore-scripts` into a staging folder, moved into place
  when complete) under `Cache/Hyperlime Agents/adapters/`, and removes the
  package's older versions; later starts run the program directly (about
  1 s instead of npx's 2-3 s, offline). The bar shows "Installing …" while
  it runs. A `command` in the user's settings still wins. Pins: Claude Code
  adapter 0.119.1, Codex adapter 2.16.1, Gemini CLI 0.74.1. Tests:
  `tests/test_agents_adapters.py`.

## Order and size

| Phase | Delivers | Size |
|---|---|---|
| 1 | Right panel, splitters, commands, persistence | M |
| 2 | Syntax outline with nesting, follow caret, filter | M–L |
| 3 | Plugin panel API, provider outlines | M |
| 4 | Chat kind, API + ACP backends | L |
