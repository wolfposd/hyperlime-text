# Right sidebar with tabbed panels — plan

> Status: Phases 1–2 done (branch `right-panel`) · 2026-12-21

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

## Order and size

| Phase | Delivers | Size |
|---|---|---|
| 1 | Right panel, splitters, commands, persistence | M |
| 2 | Syntax outline with nesting, follow caret, filter | M–L |
| 3 | Plugin panel API, provider outlines | M |
| 4 | Chat kind, API + ACP backends | L |
