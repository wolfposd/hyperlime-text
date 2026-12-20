# Hyperlime — Plan for an Open-Source, Sublime-Compatible Editor

> Status: draft plan · 2026-11-30
> Reference analysed: Sublime Text **Build 4215** (`com.sublimetext.4`), macOS universal (x86_64 + arm64)

---

## 1. What Sublime Text actually is (findings from the bundle)

### 1.1 Process architecture

| Binary | Size | Role |
|---|---|---|
| `MacOS/sublime_text` | 27.7 MB | The editor. C++ core, Cocoa shell (`NSPrincipalClass = PXApplication`; "PX" is their in-house cross-platform UI layer). Renders with **Skia** on **OpenGL** (+ CoreText for fonts). |
| `MacOS/plugin_host-3.14` | 9 MB | A **separate process** that embeds CPython 3.14 (`libpython3.14.dylib`) and runs plugins. |
| `MacOS/plugin_host-3.3` | 18.9 MB | Legacy plugin host with a static Python 3.3 for older packages. |
| `MacOS/crash_handler` | 3.3 MB | Crashpad handler. |
| `MacOS/update_installer` | 2 MB | Self-updater (applies bsdiff patches). |
| `SharedSupport/bin/subl` | — | CLI launcher (`subl file:line`, `--wait`, `-n`, …). |

Plugins never run inside the editor process. The editor and the plugin hosts talk over IPC. Python code reaches the core only through a native module, `sublime_api`, which the hosts provide (`sublime.py` makes **306** `sublime_api.*` calls). A plugin crash can't take the editor down, and each Python version gets its own host.

### 1.2 Third-party components (from `attribution.txt`)
Boost, bsdiff, **Crashpad**, **Hunspell** (spell check), jemalloc, **LevelDB** (symbol index), **libgit2** (git status in the sidebar and gutter), libpng, LibTomCrypt/Math (licence signatures), libwebp, lz4, Earcut (polygon triangulation for GPU drawing), **Oniguruma** (regex fallback for syntaxes; they also have their own `sregex` engine), OpenSSL, Python, RapidXml (tmLanguage/plist), **rapidyaml** (sublime-syntax), **Skia**, SQLite, stb_image, XZ, zlib-ng, libc++.

This list is the shopping list for Hyperlime. Every capability maps to an OSS equivalent (§3).

### 1.3 Extension surface (the compatibility contract)
All user-facing behaviour sits on top of a small C++ core and is driven by data files plus Python:

**Python API** (`Lib/python314/sublime.py`, 4.4k LOC; `sublime_plugin.py`, 2.4k LOC)
- 64 module functions: `set_timeout[_async]`, `load_settings`, `find_resources`, `load_resource`, dialogs, clipboard, `score_selector`, syntax lookup, logging toggles, and more.
- `View`: **127** methods (buffer edit via `Edit` tokens, `sel()`, `find*`, scopes/selectors, regions/phantoms/popups/annotations, folding, symbols, …)
- `Window`: **73** methods (groups/layout, sheets, panels, quick panel, input panel, project data, …)
- Also `Region`, `Selection`, `Settings`, `Sheet`/`TextSheet`/`ImageSheet`/`HtmlSheet`, `Buffer`, `Phantom`/`PhantomSet`, `CompletionItem`/`CompletionList`, `QuickPanelItem`, `Syntax`, and about 20 flag enums.
- Command classes: `ApplicationCommand`, `WindowCommand`, `TextCommand`, plus input handlers (`TextInputHandler`, `ListInputHandler`, `BackInputHandler`) for the command palette.
- Listeners: `EventListener`, `ViewEventListener`, `TextChangeListener`. About **70 event hooks** (`on_modified[_async]`, `on_query_context`, `on_query_completions`, `on_hover`, `on_text_command`, project/window lifecycle, …).

**Declarative resource formats** (all JSON-with-comments, YAML or plist)
| Format | Purpose |
|---|---|
| `.sublime-syntax` (YAML, `version: 2`) | Syntax definitions: context stack, `push/pop/set/embed/branch_point/fail`, `extends` inheritance. Python.sublime-syntax alone is 4.5k lines. |
| `.tmLanguage` / `.hidden-tmLanguage` | Legacy TextMate grammars |
| `.sublime-color-scheme` / `.tmTheme` / `.hidden-color-scheme` | Colour schemes. Supports `variables` and CSS-like `color(... l() a())` functions. |
| `.sublime-theme` | **UI theme**: rules match UI element *classes* and *attributes* (hover, selected, dirty, …) and set layers, textures, tints and fonts. 432 files in Theme - Default. |
| `.sublime-settings` | Layered settings: Default → Platform → User → Syntax → Project → View |
| `.sublime-keymap` / `.sublime-mousemap` | Bindings with `context` queries. 342 key bindings ship for macOS alone. |
| `.sublime-commands` / `.sublime-menu` | Command palette (111 entries) and menus |
| `.sublime-macro`, `.sublime-snippet`, `.sublime-completions`, `.sublime-build`, `.tmPreferences` | Macros, snippets, completions, build systems, symbol/indent/comment rules |
| `.sublime-project` / `.sublime-workspace` | Projects and session state |
| `.sublime-package` | **A zip file**. Load order: `Packages/<Name>/` overrides files inside `Installed Packages/<Name>.sublime-package`, which overrides the bundled package. `Packages/User` is last. |

**Bundled packages**: 54 packages: about 45 languages, plus `Default` (keymaps, menus, settings and the Python commands: `exec.py`, `goto_line.py`, `kill_ring.py`, `side_bar.py`, `transform.py` …), `Theme - Default` (Default / Dark / Adaptive), `Color Scheme - Default` (Mariana, Monokai, Celeste, Breakers, Sixteen) and `Vintage` (vi mode).

Takeaway: if Hyperlime reproduces the **core engine, the `sublime_api` IPC surface, and the resource formats**, most of the existing package ecosystem (Package Control, LSP, GitGutter, …) will run largely unmodified.

---

## 2. Ground rules (legal / clean-room)

1. **Clean room.** Implement from the *public* API documentation (sublimetext.com/docs, the community docs at docs.sublimetext.io) and from observed behaviour. Do not decompile or copy code from `sublime_text`, the plugin hosts, or the shipped `sublime.py` / `sublime_plugin.py`. Rewrite those Python shims from the documentation and keep the same names and signatures. API names are an interface, not copied code.
2. **Do not redistribute proprietary assets.** That covers `Default.sublime-package`, `Theme - Default`, the icons and the colour schemes. Hyperlime ships its own default keymap, theme and schemes.
3. **Language syntaxes:** `github.com/sublimehq/Packages` is under a permissive licence ("Permission to copy, use, modify, sell and distribute this software is granted"), except files that carry their own licence or have a `*-license.txt` next to them. We may vendor syntaxes from there; check each vendored file for such an exception and keep the upstream LICENSE alongside. *(Checked 2026-11-30.)*
4. **Name and trademark:** "Hyperlime" is deliberately close to "Sublime". Get a quick trademark check before a public launch. Never use "Sublime" in product branding, and describe compatibility only ("works with Sublime Text packages").
5. **Licence:** **MIT** (see `LICENSE`). Third-party crates and any vendored assets must use MIT-compatible licences (MIT, Apache-2.0, BSD, ISC, Zlib, MPL-2.0 for unmodified deps). Enforce this in CI with `cargo-deny`.

---

## 3. Target architecture

**Language: Rust.** It matches ST's performance profile (native, no GC, fast startup), and the crate ecosystem already covers most of §1.2.

```
┌────────────────────────── hyperlime (editor process) ──────────────────────────┐
│  app shell (winit + native menus via muda, dialogs via rfd, CLI/IPC socket)    │
│  ┌──────────────┐  ┌──────────────┐  ┌───────────────┐  ┌──────────────────┐   │
│  │ UI toolkit   │  │ text view    │  │ command bus   │  │ resource system  │   │
│  │ theme engine │  │ layout/shape │  │ keymap ctx    │  │ pkg zip overlay  │   │
│  │ (.sublime-   │  │ minimap,     │  │ macros, undo  │  │ settings layers  │   │
│  │  theme)      │  │ gutter, etc. │  │ grouping      │  │ file watching    │   │
│  └──────┬───────┘  └──────┬───────┘  └──────┬────────┘  └────────┬─────────┘   │
│         └──── renderer: wgpu (Metal/Vulkan/DX12/GL) + glyph atlas ─────────────┤
│  core: rope buffer · multi-selection · undo tree · syntax engine (incremental) │
│        · symbol indexer · find/replace · fuzzy matcher · git status · spell    │
└───────────────────────────────▲────────────────────────────────────────────────┘
                                │ IPC (unix socket / named pipe, msgpack frames)
┌───────────────────────────────┴──────────────┐
│ hyperlime-plugin-host  (CPython 3.x embedded) │  ← one process per Python ABI
│  native module `sublime_api` (PyO3)           │
│  clean-room sublime.py / sublime_plugin.py    │
└───────────────────────────────────────────────┘
```

### Workspace crates

| Crate | Responsibility | Build on |
|---|---|---|
| `hl-buffer` | Rope buffer, line index, encodings, line endings, change tracking (`change_count`, `transform_region_from`) | `ropey` or custom B-tree rope; `encoding_rs` |
| `hl-selection` | Multi-cursor `Selection`/`Region` semantics (normalisation, merging, xpos memory) | — |
| `hl-undo` | Undo/redo with command grouping, soft undo, `Edit` tokens | — |
| `hl-regex` | Regex façade: fast engine first, fall back for backreferences/lookbehind | `regex` + `fancy-regex`, `onig` fallback |
| `hl-syntax` | `.sublime-syntax` v1/v2 + tmLanguage compiler/runtime, incremental re-highlighting, scope selectors and scoring | **Start from `syntect`** (MIT). It already parses sublime-syntax and tmTheme but lacks `branch_point`/`fail`, `extends` and some v2 semantics. Fork it or upstream the missing parts. |
| `hl-theme` | Colour schemes (`.sublime-color-scheme` vars and colour functions, tmTheme) and UI themes (`.sublime-theme` rule matching) | `palette`/own CSS-colour parser |
| `hl-resources` | Package discovery, zip overlay, resource lookup and override order, JSON-with-comments and trailing commas, file watching | `zip`, `json5`/`jsonc-parser`, `serde_yaml`, `plist`, `notify` |
| `hl-settings` | Layered settings with change callbacks | — |
| `hl-keymap` | Key/mouse map parsing, chord sequences, `context` evaluation (incl. `on_query_context` round-trip to plugins) | — |
| `hl-commands` | Command registry (native + plugin), argument JSON, macros, command palette input handlers | — |
| `hl-index` | Workspace file indexing, symbols via `tmPreferences` symbol rules, goto-definition / goto-anything | `ignore`, `rayon`; store in `redb` or SQLite |
| `hl-search` | Find in files and find/replace panels | `grep-searcher`, `ignore` (ripgrep internals) |
| `hl-fuzzy` | Goto Anything / palette scoring | `nucleo` |
| `hl-git` | Sidebar/gutter status, incremental diff | `gix` (gitoxide) or `git2` |
| `hl-spell` | Spell check with Hunspell dictionaries | `spellbook` / `hunspell-rs` |
| `hl-render` | GPU renderer, glyph atlas, rect/texture/path batching | `wgpu`, `cosmic-text`/`swash` (shaping + rasterising), `lyon` |
| `hl-ui` | Retained widget tree whose node classes/attributes mirror ST's theme element names (`tab_control`, `sidebar_tree`, `scroll_bar_control`, `quick_panel`, …) so `.sublime-theme` files apply | own |
| `hl-minihtml` | The minihtml/CSS subset for popups, phantoms, annotations and `HtmlSheet` | own; parse with `html5ever`-lite or a hand parser |
| `hl-ipc` | Editor ↔ plugin-host protocol, request/response with async callbacks, view/window handle IDs | `rmp-serde`, `interprocess` |
| `hl-plugin-host` | Binary embedding CPython via PyO3; exposes `sublime_api`; loads packages as zip-import paths | `pyo3` |
| `hyperlime` | App binary: windows, groups/layout, sidebar, tabs, panels, sessions/hot-exit, projects, CLI (`hl`) | `winit`, `muda`, `rfd`, `arboard` |

### Key design decisions

- **Own UI toolkit, not egui/Qt/Electron.** `.sublime-theme` compatibility needs a widget tree whose element names, attributes and layering model match ST's, and existing toolkits fight this. Keep it small: Hyperlime only needs about 40 widget types.
- **Incremental highlighting.** Cache the parser state (context stack) at line starts. On edit, re-parse from the changed line until the state converges with the cache. Highlight on a background thread and render plain text until it finishes. This is the single biggest perf lever.
- **IPC protocol mirrors `sublime_api`.** Treat the 306 call sites in ST's `sublime.py` as the spec checklist, but write the Python side ourselves from the docs. Make IPC batched and async, and keep sync calls (e.g. `on_query_context`, `on_text_command`) on a fast path with timeouts so a slow plugin can't freeze typing.
- **Two Python ABIs, optional.** Support 3.8 and newer first (most packages target `"3.8"` via `.python-version`), then add a separate host for legacy `3.3` packages only if demand justifies it.
- **Settings and resources are hot-reloaded.** Saving any `.sublime-*` file applies it immediately. Users expect this from ST.

---

## 4. Roadmap

Each phase ends in something usable. Rough estimates assume 2–3 experienced engineers.

### Phase 0 — Foundations (≈1 month)
- Cargo workspace, CI (macOS/Linux/Windows), licence, CONTRIBUTING with clean-room rules, fuzz and bench harnesses.
- `hl-resources`: JSONC/YAML/plist loaders, package zip overlay, resource enumeration.
- `hl-buffer`, `hl-selection`, `hl-undo` with property tests (random edit sequences vs. a naïve `String` model).
- **Exit:** headless library that can open a 100 MB file in under 200 ms and apply 1M random multi-cursor edits correctly.

### Phase 1 — Minimal editor (≈2–3 months)
- `hl-render` + `hl-ui`: one window, one text view, cursor/selection drawing, scrolling, gutter, line wrap, high-DPI, IME.
- Basic commands: insert/delete/move/select, multi-cursor (`⌘D`, column select), undo/redo, open/save, encodings.
- `hl-syntax` (syntect-based) + colour schemes. Ship a default scheme and a few syntaxes.
- **Exit:** daily-driveable single-file editor, 60 fps scrolling on 1M-line files.

### Phase 2 — Sublime workflow (≈3 months)
- Tabs, split layouts/groups, sidebar with folders, projects/workspaces, **hot exit** (session restore of unsaved buffers).
- Settings layering, keymap with contexts, menus, command palette, **Goto Anything** (`file@symbol:line#term`), find/replace and find in files, minimap, folding, auto-indent, bracket matching, snippets, completions, build systems (`exec` equivalent).
- `.sublime-theme` engine and a Hyperlime default theme (light, dark, adaptive).
- **Exit:** feature parity with core ST for users who install no plugins.

### Phase 3 — Plugin host & ecosystem compatibility (≈3–4 months)
- `hl-ipc` + `hl-plugin-host` + clean-room `sublime.py` / `sublime_plugin.py`.
- Implement the API in order of package usage (check the top 50 Package Control packages): `View`/`Window`/`Settings`/`Region` → events → commands and input handlers → phantoms/popups/minihtml → completions → quick panel kinds/annotations → `HtmlSheet`.
- Write our own versions of the `Default` package Python commands (`exec`, `goto_line`, `side_bar`, `transform`, `kill_ring`, `sort`, `indentation` …).
- **Compatibility test suite:** run real packages (Package Control, LSP, GitGutter, SublimeLinter, Emmet, A File Icon, Terminus) in CI and track a pass-rate dashboard.
- **Exit:** Package Control installs and runs; LSP works with rust-analyzer and pyright.

### Phase 4 — Depth & polish (≈3 months)
- Full sublime-syntax v2 (`branch_point`/`fail`, `extends`) passing the upstream **syntax test files** (`# <- scope` assertions). These make an excellent conformance suite.
- Symbol index (goto definition/reference), git integration, spell check, distraction-free mode, `subl`-compatible CLI with `--wait` (use as `$EDITOR`). (vi mode moved to Phase 5: after go-live.)
- Performance work: startup under 300 ms, typing latency under 8 ms, memory per buffer close to file size.
- Platform packaging: signed/notarised `.app`, MSI/winget, AppImage/Flatpak/deb/rpm, auto-update (`self_update` or Sparkle/WinSparkle).

### Phase 5 — Beyond parity (ongoing)
Built-in LSP and DAP, tree-sitter as an optional second highlighting backend, remote/SSH editing, collaborative editing (CRDT over the rope). (DAP: MVP done in Wave H1, see §7.)
- **Future work after go-live:** vi mode (an open re-implementation of Vintage), dropped from Phase 4 on 2026-12-03.

---

## 5. Conformance & testing strategy
- **Syntax tests:** run upstream `syntax_test_*` files through `hl-syntax`. The scope-assertion pass rate is the main metric.
- **API conformance:** a pytest suite that calls every `sublime` API function. Run it against **real Sublime Text** (via a plugin) to record expected outputs, then replay against Hyperlime. This black-box differential testing is clean-room safe.
- **Package smoke tests:** headless Hyperlime + top-N packages, asserting no tracebacks and that key commands work.
- **Perf benchmarks:** open a huge file, scroll, find in files over a large repo, highlight a 50k-line file, with regression gates in CI.

## 6. Biggest risks
| Risk | Mitigation |
|---|---|
| Syntax engine speed and v2 semantics | Start from syntect, profile early, and add a `regex`-crate fast path before falling back to Oniguruma |
| Theme engine fidelity (layers, textures, 9-patch, animation) | Implement against Theme - Default *behaviour* screenshots, without copying its assets |
| IPC latency for synchronous plugin hooks | Batch calls, use a shared-memory snapshot of buffer text for read-heavy plugins, enforce timeouts |
| Scope creep (UI toolkit) | Fix the widget list from the theme element names up front and refuse anything beyond it |
| Legal / brand | §2 rules, CONTRIBUTING attestation, early trademark check |

## 7. Progress and next steps

### Done
- Licence MIT; name **Hyperlime** (crate prefix `hl-`, CLI `hl`). Trademark check still due before a public launch.
- `sublimehq/Packages` licence checked: syntaxes may be vendored (see §2.3).
- **Phase 0** (commit 1): `hl-text`, `hl-buffer`, `hl-selection`, `hl-undo`, `hl-resources`, CI, `cargo-deny` config.
- **Phase 1 core** (commit 2): `hl-style`, `hl-syntax`, `hl-view`, `hl-render`, the `hyperlime` app, app/document icons, macOS bundle script.

### Wave A: finish Phase 1 (done, uncommitted)
- Word wrap: visual rows in render, view motion and frame building; Alt+Cmd+W toggles.
- Background highlighting on a worker thread; Oniguruma is the default regex engine (about 2.7x faster than regex-fancy). On a 1M-line file the UI thread stays under 0.1 ms per frame; a cold jump to the end takes about 5 s until colours appear.
- `hl-macos`: open files from Finder / "Open With" / Dock drops (the only crate allowed `unsafe`).
- IME preedit drawn inline at every caret; auto-scroll while drag-selecting.
- **Open:** hands-on test pass in the real window by a human (agents cannot drive it); end-to-end fps measurement in the live window; multiple windows (Phase 2); throttle for background highlighting on huge files.

### Phase 2: everyday Sublime workflow
Exit criterion: Hyperlime replaces Sublime for one real task without plugins; whatever blocks that gets fixed.

**Wave B: headless foundations (done, wired into the app)**
| Crate | Content |
|---|---|
| `hl-settings` | Layered settings (Default → Platform → User → Syntax → Project → View), change notifications, hot reload on save |
| `hl-keymap` | `.sublime-keymap` parsing, `context` evaluation (`selector`, `setting.*`, `selection_empty`, `preceding_text`, …), chords. Ships Hyperlime's default keymap, which follows **Sublime's documented default bindings** (written from the public docs, not copied from Sublime's files), and replaces the hard-coded table in the app |
| `hl-commands` | Command registry, `.sublime-macro`, `.sublime-commands` (palette), `.sublime-menu` model |
| `hl-search` | Find/replace engine (regex, case, whole word, in selection) and find in files (`grep-searcher`, `ignore`) |
| `hl-fuzzy` | Fuzzy matching (`nucleo`) for Goto Anything and the palette |

Wave B integration (done): a `Session` owns document, command registry, settings store, keymap matcher and clipboard; keys go through `.sublime-keymap` files; all text commands run through `hl-commands`; settings hot-reload from `Packages/User`; an embedded `Default` package ships Hyperlime's preferences, keymaps, palette, menus, colour scheme and macros. Open: `selector`/`eol_selector` contexts need a scope-at-point API in `hl-syntax`; about 45 keymap commands belong to Waves C/D.

**Wave C: UI toolkit (done)**
- `hl-ui` core (tree, layout, events, focus, actions, style hook, display list) and widgets: `TreeView`, `TextLine`, `QuickPanel`, `FindPanel`, `TabBar`, `StatusBar` (the last two by Mistral Vibe agents), `Embed`.
- `UiRenderer` in `hl-render` draws display lists with embedded editor views.
- App shell: window model with tabs (one group), sidebar with lazy folder loading and preview tabs, command palette, Goto Anything (files, `:line`), find/replace/find-in-files panels with a Find Results tab, status bar.
- Known issues: quick-panel match highlighting misplaces highlighted runs; sidebar shows `.claude`/`target` (needs `folder_exclude_patterns` + .gitignore); no highlight_matches drawing; Goto `@symbol`/`#word` stubs; menus (status bar, context, tabs) only log.

**Wave D: features (done)**
- Batch 1 done (engines, not yet wired into the app): `hl-syntax` scope-at-point, selector matching, comment/indent metadata, symbols; `hl-view` toggle_comment, bracket navigation, indentation rules, transpose (Mistral); `hl-snippets` snippet engine, field navigation, completions (Sonnet); `hl-build` build systems (Mistral); review fixes (palette highlights, sidebar excludes + .gitignore, find-match outlines, sidebar follows active tab).
- Folding and minimap (done): indentation-based folds in `hl-view` (`folds` module, `fold`/`unfold`/`unfold_all`/`fold_by_level`/`toggle_fold`), fold markers and gutter arrows, `show_minimap`/`fold_buttons` settings, `toggle_minimap`, minimap geometry in `hyperlime::minimap`.
- Batch 2a done: language features wired (comment tokens and indent rules from metadata, `selector` contexts via the highlight worker, matching-bracket outlines, snippet Tab triggers and fields, completion popup, Goto Symbol ⌘R, goto_definition F12); build systems (⌘B / ⇧⌘B, output panel, F4 error navigation, cancel); folding (indentation-based, gutter arrows, fold markers, fold by level) and minimap; theme switching (Adaptive default, Select UI Theme / Color Scheme pickers).
- Split layouts and multiple windows (done): `set_layout` / `focus_group` / `move_to_group` with per-group tab bars, embeds and scroll; draggable splitters; closing groups merges their tabs; each window has its own `Session` + `Shell` (`new_window` / `close_window`), sharing the settings store, keymap, syntaxes, snippets and clipboard; the app quits with its last window. A document lives in one group / window at a time (clones aside, see below), and tabs cannot be dragged between groups or windows yet (`move_to_group` and `Session::move_doc_to` exist).
- Menus (done): `menu_model` (pure, tested) turns the merged `Main`/`Context.sublime-menu` files and fixed tab / sidebar / status-bar menus into entries (caption, shortcut text, command, enabled / checked). macOS gets a native menu bar via `muda` (`menus.rs`, no accelerators so the keymap stays the only key path; states refreshed after input). Context menus are drawn in the window as quick-panel popups (muda's pop-up API is `unsafe`); sidebar New File / New Folder / Rename use a small input panel, Delete uses the system trash. New commands: `close_others`, `close_to_right`, `reveal_in_side_bar`, `set_line_endings`, `set_encoding`, `reopen_with_encoding`, `set_file_type`, `expand_tabs`, `unexpand_tabs`, `about`, `toggle_full_screen`, `sidebar_*`. Gaps: no native menu bar on Windows / Linux (muda needs `unsafe` or GTK there); changing line endings / encoding does not mark the tab modified.
- Batch 2b done: split layouts and multiple windows; `.sublime-project` projects, `.sublime-workspace` and hot exit (unsaved buffers restored); native macOS menu bar (muda, captions show shortcuts, no accelerators so the keymap stays the only key path) and in-window context menus for editor, tabs, sidebar (new/rename/trash/reveal/copy path) and status bar (indentation, line endings, encoding, syntax).
- Next: Phase 2 exit check (use Hyperlime for a real task); Phase 3 (plugin host) is under way, see below.
- (original batch 2 scope:) wire the above into the app (comment tokens/indent rules from metadata, `selector` contexts, bracket highlight, completion popup, Tab triggers, build output panel + error navigation, Goto `@symbol`, theme switching), then folding/minimap, split layouts/multiple windows, projects/hot exit, menus.

**Wave D plan (original)**
- Goto Anything (`file@symbol:line#term`), symbol list from `.tmPreferences`.
- Toggle comment, indentation rules, bracket matching, auto-pairing, folding, minimap.
- Snippets and completions (buffer words + `.sublime-completions`).
- Build systems (`exec`, output panel, result-regex navigation).
- Projects (`.sublime-project`), multiple windows, hot exit / session restore.

**Wave E: theme engine (engine and themes done in `hl-theme`; app wiring in Wave D batch 2)**
- `.sublime-theme` engine and an original Hyperlime default theme (light, dark, adaptive).

### Phase 3: plugin host

**Design change (2026-12-01):** the plugin host is a plain **Python 3.8+ process** running Hyperlime's own pure-Python `host.py`, `sublime.py` and `sublime_plugin.py`. It speaks newline-delimited JSON over stdin/stdout. CPython is not embedded through PyO3, and there is no separate `hl-plugin-host` binary. Reasons:
- no libpython linking or ABI juggling, and still no `unsafe`;
- a crashing or hanging plugin cannot take the editor down;
- it works with any installed Python, and bundling one can come with Phase 4 packaging.

The contract is `docs/plugin-protocol.md`. The interpreter comes from the `python_interpreter` setting, then `$HL_PYTHON`, then `python3`. `HL_NO_PLUGINS=1` disables plugins.

**Wave F1: foundation (done, uncommitted)**
- `hl-ipc`: the message types and `Peer`. A `Peer` keeps serving the other side's requests while it waits on a call, has timeouts, and lets the event loop poll for traffic. `HostProcess` spawns the child and logs its stderr.
- `crates/hyperlime/plugin_host/` (Sonnet), written clean-room from the public API docs:
  - `host.py` with main, async and timer threads;
  - `sublime.py` (Region, Selection, View, Window, Settings, Edit, constants);
  - `sublime_plugin.py`: command classes, event listeners and view listeners, plus loading packages as Python packages (relative imports), reload, and `plugin_loaded` / `plugin_unloaded`;
  - 45 stdlib unittest tests, also run in CI on 3.8 and 3.13.
- Editor bridge, `crates/hyperlime/src/plugins/`:
  - embedded host files, written to `Cache/plugin_host`;
  - commands with no native handler are routed to plugins;
  - each text command is one undo group (`View::begin_edit` / `edit_replace` / `end_edit`) with edit tokens;
  - editor events come from a snapshot diff after each input: `on_new`, `on_load`, `on_modified`, `on_selection_modified`, `on_activated` / `on_deactivated`, `on_post_save`, `on_close`, `on_new_window`, `on_pre_close_window`;
  - `on_query_context` for unknown keymap context keys, with a 200 ms limit and read-only API access meanwhile;
  - the host's async API calls are served from the event loop;
  - saving a `.py` file under `Packages` reloads it;
  - one automatic restart if the host dies.
- API served so far:
  - `app.*`: windows, run_command, status/error messages, clipboard, score_selector, find/load_resource;
  - `settings.*`: view and named settings, save;
  - `window.*`: views, groups, focus, new/open/find file with `ENCODED_POSITION`, run_command, folders, project data, extract_variables;
  - `view.*`: text, selection, edits, lines, rowcol, scope / selector, syntax, encoding, line endings, status, regions (mapped through edits).
- Known gaps (after F1):
  - a plugin command run from inside another plugin call is queued and runs after it;
  - view ids change when a tab moves to another window.

**Install Python (done, 2026-12-16):** palette entry "Install Python…" (`install_python`, a picker of 3.8 / 3.15, or `{"version": "3.8"}`). Downloads a pinned python-build-standalone build for the platform, verifies its SHA-256, unpacks to `Local/Python/VERSION`, checks `--version`, makes it the active interpreter (`Local/Python/active`) and restarts the plugin host on it (`PluginHost::restart_with`). See `docs/releasing.md`.

**One host per Python (done, 2026-12-16):** the editor runs a second plugin host on the installed 3.15 (or `python_interpreter_modern` / `$HL_PYTHON_MODERN`) and sends it the packages whose `.python-version` asks for 3.9 or newer; the first host (`python_interpreter` / `$HL_PYTHON`, the installed or bundled 3.8, `python3`) keeps the rest, which includes packages with no `.python-version` (Sublime's 3.3). `PluginHost` holds the host processes: commands go to their owner, events and callbacks are broadcast or routed by the host index in the high bits of tokens and input ids (`sublime.HOST_ID_SHIFT`), `on_query_context` / `on_text_command` ask each host in turn, completions are merged, `on_pre_save` runs on each. Without a second Python everything still runs on the first, and the editor says which packages asked for more. Contract: `docs/plugin-protocol.md` ("Several hosts"). Not yet: Package Control installs libraries for the Python of its own host only (a 3.14 package's dependencies go to `Lib/python38` unless it puts them in `Lib/python314`); more than two Pythons (3.9 to 3.14 all run on the newest).

**Plugin dialogs (done, 2026-12-17):** `sublime.message_dialog`, `error_message`, `ok_cancel_dialog`, `yes_no_cancel_dialog`, `open_dialog`, `save_dialog` and `select_folder_dialog` open real system dialogs (`src/dialogs.rs`: `Native` on `rfd`, `Silent` for tests and headless runs, which post messages to the status bar, answer "cancel" and return no paths). The host calls are `app.ok_cancel_dialog`, `app.yes_no_cancel_dialog` and `app.file_dialog` (`docs/plugin-protocol.md`). A dialog a command opens may stay open as long as the person likes: `hl-ipc` no longer counts the time the editor spends serving the host's nested requests against the call timeout. Package Control (`error_message`, `select_folder_dialog`) and GitGutter (`message_dialog`) call these. `open_dialog(allow_folders=True)` picks files and folders in one dialog on macOS (an `NSOpenPanel` with both `canChooseFiles` and `canChooseDirectories`, run in-process on the main thread through `objc2-app-kit`, since `rfd` cannot choose both; a first version drove it through `osascript`, whose panel stayed hidden behind the editor while the editor waited, a beach ball and no answer); other platforms fall back to files only. Not yet: the native dialogs were not clicked through in a real window.

**Small API holes (done, 2026-12-17):** `Window.set_sidebar_visible` / `set_minimap_visible` / `set_status_bar_visible` / `set_tabs_visible` / `set_menu_visible` and real `is_*_visible` getters (the status bar and tab bars hide like in distraction free mode; new commands `toggle_status_bar`, `toggle_tabs`, `toggle_menu`, with palette entries; the menu flag is only recorded), `Window.workspace_file_name`, `template_settings`, `transient_sheet_in_group`, `transient_view_in_group`, `hwnd` (0), `View.change_id` / `transform_region_from`, `clear_undo_stack` (Terminus and LSP call it; keeps the text and the dirty state), `sublime.find_syntax_by_first_line`, `set_clipboard_async`, `log_fps`. Stubs: `View.command_history` still returns `("", None, 0)`. Not added because the contract is unknown: `sublime.executable_hash`, `html_format_command`. The window UI parts are not saved in the workspace file.

**View symbols (done, 2026-12-17):** `View.symbols`, `indexed_symbols`, `indexed_references` and `symbol_regions` (`sublime.SymbolRegion`) scan the view's current text with its syntax on the highlight worker, the scan Goto Symbol and the project index already use, so unsaved edits count. No project-wide index is involved; the window-level `lookup_*` / `symbol_locations` calls keep using it.

**Cloned views and `export_to_html` (done, 2026-12-17):** `clone_file` opens another tab on the active tab's text (selection, syntax, path and unsaved state are copied; folds and scroll are the new tab's own). Views do not share one buffer object: each tab keeps its own `Document`, and the session keeps a clone group in step (`session/clones.rs`): after any command, plugin edit or undo, the edits found in the buffer's change log are replayed on the group's other members, each recording them in its own undo history, so every history stays valid for its buffer (two views edited at once: the first wins and the other takes its text). Saving one saves all (and undoing back to the saved text cleans all); closing a clone asks nothing while another view remains, and a window close asks once per text; hot exit stores the text once (the first view of a group). Plugins see `View.buffer_id()` (the primary view's id), `clones()`, `is_primary()`, `Buffer.views()` / `primary_view()`. Limits: an edit made by a plugin to one clone is visible in the other once the command or API call has finished, not in the middle of it; undo steps of one view include the other views' edits. `View.export_to_html(regions, minihtml, enclosing_tags, font_size, font_family)` is real (scope colours from the scheme, `<br>` / `&nbsp;` so the same markup serves minihtml and browsers), and `View.style()` returns the scheme's global colours.

**`Default.history_list` and `Default.comment` (done, 2026-12-17):** `add_jump_record {"selection": [[a, b], ...]}` is a real command (LSP's go to definition and find references call it before moving: the position becomes a `jump_back` target; positions are clamped; the active tab is used). `Default/history_list.py` is a thin handle on it: `get_jump_history(window_id)` / `get_jump_history_for_view(view)` give an object with `push_selection(view, selection=None)`, `jump_back()` and `jump_forward()`. `View.meta_info(key, pt)` is real (`shellVariables` as a list of name / value dicts, the indent patterns, `indentParens`; from the syntax metadata merged for the scope at `pt`), and `Default/comment.py` builds `build_comment_data(view, pt)` on it: `([(start, disable_indent)], [(start, end, disable_indent)])`. Both modules were written from how packages use them, not from Sublime's files, so a function a package needs that is not there yet shows up as an import error. `toggle_comment` stays native.

**`Default.exec` and build targets (done, 2026-12-17):** the host ships a clean-room `Default/exec.py` (`ProcessListener`, `AsyncProcess`, `ExecCommand`: the `exec` window command with `cmd` / `shell_cmd`, `working_dir`, `env`, `path`, `encoding`, `quiet`, `kill`, the `exec` output panel with `result_*` settings, `[Finished in ...]` / `[Cancelled]`), so packages can subclass it (`class MyExec(Default.exec.ExecCommand)`) and Package Control style `import Default.exec` works. `Default` is now always importable on every host, and `exec.py` is the one built-in file loaded as a plugin (it is not listed in `plugins.load_all`'s `loaded`). A build system's `"target"` other than `exec` runs that window command with the expanded system (`shell_cmd`, `working_dir`, `file_regex`, ... minus `target`, `variants`, `name`, `selector`, `keyfiles`, `cancel`) as arguments; `cancel_build` runs it with `{"kill": true}`. The built-in `exec` target still uses the native runner.

**`Window.views(include_transient=...)` (done, 2026-12-20):** found by running MarkdownGlance (it asks for `include_transient=True` when it snapshots the window; the `TypeError` made its renderer fail every time). `window.views` now takes `include_transient` and, like Sublime, leaves the transient (preview) tab out by default; `Window.views` is keyword-only. The compat fake editor gained `window.views_in_group` and `window.set_view_index`.

**MarkdownGlance preview fixes (done, 2026-12-20):** running the preview (`HL_SNAPSHOT_PLUGINS=1 hyperlime --snapshot out.png --commands '[["mdglance_open_side_by_side",{}]]' file.md`, plus `HL_SNAPSHOT_SCROLL=x,y,dy`; both new, in `snapshot.rs`) found these real bugs: (1) **colour `blend(c N%)` was inverted**: N% is how much of the *base* colour stays, as in Sublime's own `exec.py` and `Adaptive.sublime-theme`, so every `color(var(--background) blend(var(--foreground) 92%))` surface came out near-black (also bundled-scheme colours); (2) **a phantom swallowed the wheel** (`HtmlBox` returned `Handled::Yes` for `Scroll`, and `Shell::scroll` only looked at hits on the embed itself), so a preview, which is one box as tall as the view, could not scroll; (3) the **wrapped layout could not scroll into the space below a line** (`wrap::build` clamped the anchor offset to one row), and `scroll_y_to_reveal` pulled the view to the end of a phantom taller than the view; (4) **minihtml dropped the space before an inline element** (`A <b>word</b>`), because a text run's trailing whitespace was never carried to the next word; intrinsic widths now count it. (5) the preview's **word spacing changed while the editor scrolled**: a document in an unfocused group had no `layout_env`, so its phantom boxes were laid out with the fixed-pitch `MonoMeasure` stand-in and that layout was cached; side frames now set the env like the focused group, and `paint_blocking` refreshes it; (6) **`html { font-size: 16px }` was device px**: an absolute `font-size` is now in DIPs (times the display scale), and `rem` is the root element's font size, so MarkdownGlance's body text matches its headings on a 2x display; (7) **`font-family: monospace` in a phantom was looked up by name**, found nothing and fell back to the UI font: `UiRenderer` now maps it to the editor's monospace list (tables and inline code align again). **Zoom is native (done, 2026-12-21):** MarkdownGlance binds Cmd+= / Cmd+- / Cmd+0 to a preview-only zoom, so the editor and the preview zoomed on different keys. The zoom keys now live in a keymap that loads after every package and before `User` (`Hyperlime/Default (late).sublime-keymap`, `LATE_KEYMAP`), so `increase_font_size` / `decrease_font_size` / `reset_font_size` own `primary+=`, `primary+plus`, `primary+shift+=`, `primary+-` and `primary+0`; `FontConfig.zoom` (size now / `font_size`) scales the px sizes and images of HTML boxes, so a preview follows the editor font; and `view.viewport_extent` reports the width divided by that zoom, so a plugin that fits text to it (MarkdownGlance's table columns) still fits. The package's own `mdglance_zoom` stays in the palette. `HL_SNAPSHOT_KEYS=super+minus,...` presses keys in a snapshot (through the keymap, plugin contexts included) and prints the font size after each.

**Inline build errors (done, 2026-12-18):** `session/result_phantoms.rs` parses the `exec` panel's results (the same `result_*` parsing F4 uses) and puts one `LAYOUT_BELOW` phantom per error, set `exec`, in every open file the output mentions. It works for the native runner and for `Default.exec` alike, since both fill that panel. It re-runs only when the panel text, the open tabs or `show_errors_inline` changed, caps a file at 100 phantoms, and the next build clears them. The box is a tinted, rounded `div` in the scheme's `--redish` / `--orangish`, or a fixed red / orange when the scheme has none (its `*ish` variables fall back to the nearest hue, which can be grey). Checking it in a rendered snapshot (`hyperlime --snapshot`, now with phantoms drawn) found that **every phantom and annotation box was misplaced on a window with a device scale above 1**: `sync_phantoms` added the embed's physical origin to a DIP offset, so a box sat lower and further right by the tab bar and sidebar size; fixed, with a hidpi test. Closing the build panel hides the boxes (Show Build Results shows them again); `hide_build_errors` / `show_build_errors` and `exec`'s `hide_phantoms_only` / `update_phantoms_only` do the same. Not done: nothing is drawn in a file that isn't open; phantoms don't link back to the output line.

**More commands (done, 2026-12-17):** `chain` (shell-only commands in a chain run after it ends, in order; nesting limited to 8), `close_all`, `new_pane` (splits the active group into two columns, `move` false keeps the tab) / `close_pane` (the neighbour sharing a whole edge takes over the area and the tabs) / `move_to_neighboring_group`, `next_modification` / `prev_modification` (runs of changed lines in the gutter diff, wrapping), `revert_hunk` / `revert_modification` (as `git_revert_hunk`), `set_line_ending` (singular alias), `refresh_folder_list`, the find option toggles `toggle_regex` / `toggle_case_sensitive` / `toggle_whole_word` / `toggle_preserve_case` / `toggle_in_selection`, `insert_best_completion` (one match, else what the matches share, else `default`), `replace_completion_with_auto_complete`, and `close_tag` (with `insert_slash`; bound to `alt+.`, `super+alt+.` on macOS; skips void and self-closing elements, comments, CDATA and `script` / `style` contents). `View.overwrite_status` / `set_overwrite_status` are real now (overwrite mode exists). Not added: `fold_tag_attributes`, `toggle_inline_diff`, `replace_completion_with_next_completion`, `toggle_show_open_files`.

**Wave F2: plugin UI, view API, command hooks (done)**
Four Mistral Vibe agents worked in parallel worktrees; the lead reviewed the branches, merged them and resolved the conflicts.
- Panels (F2-A):
  - `show_quick_panel` as a plugin kind of the overlay, with fuzzy filtering, string, row and QuickPanelItem items, `selected_index` and `placeholder`; highlight, select and cancel callbacks;
  - `show_input_panel` on the input panel widget, with done, change and cancel callbacks;
  - output panels are hidden scratch documents (never a tab, not in `window.views()`) shown read-only in the build-panel widget through `show_panel output.NAME` / `hide_panel`;
  - `panels`, `active_panel`, `view.element`.
- View API (F2-B):
  - `find` / `find_all` (LITERAL, IGNORECASE) on `hl-search`;
  - `word`, `classify`, `find_by_class`, `expand_by_class`;
  - viewport and layout geometry in DIPs (`plugins/geom.rs`; a headless fallback without a window);
  - `extract_scope`, `style_for_scope`, `context_backtrace`;
  - folding, `indentation_level`, `indented_region`.
- Drawing (F2-C):
  - plugin statuses and regions are stored on the `Document`;
  - statuses are shown in the status bar, sorted by key;
  - `add_regions` is drawn as fill, outline, underlines (solid, stippled, squiggly), empty-region marks, gutter icons (dot, circle, bookmark, cross) and minimap blocks.
- Hooks and packages (F2-D):
  - `on_text_command` / `on_window_command` rewrite or cancel, then `on_post_*_command`, guarded by the `hooks` list the host reports, so there is no IPC without listeners;
  - `on_pre_save` as a request before each write, so plugin edits are saved;
  - `command.query` gives is_enabled, is_visible, is_checked and description for palette and menu entries;
  - plugins load from `Installed Packages/*.sublime-package` zips via zipimport (a loose `Packages/NAME` folder overrides them); `.python-version` is logged.
- Lead:
  - a native `append` command;
  - `Workspace` is session-based, with optional shell access: panel calls fail and geometry falls back to the headless path while a command hook runs.
- Known gaps:
  - plugin output panels are read-only (no selection, no `result_regex` navigation);
  - `show_input_panel` returns no view;
  - no `input()` handlers (TextInputHandler / ListInputHandler) in the palette;
  - find flags WHOLEWORD / REVERSE / WRAP are missing;
  - the layout ignores word wrap;
  - no smooth scrolling (`animate`);
  - no `find_by_selector`;
  - panel documents get no `on_modified` events;
  - no Package Control smoke test yet.

**Wave F3: popups, phantoms, input handlers, panel views (done)**
Five Mistral Vibe agents worked in parallel worktrees. Phantoms was built on top of the merged F3 work. The lead merged them and resolved overlaps.
- minihtml and popups (F3-A):
  - the new `hl-minihtml` crate: a forgiving HTML parser, a CSS subset with cascade, `var()` and `color()`, block and inline layout with wrapping, and link hit testing; the colour scheme supplies `--foreground`, `--background`, `--accent` and `--*ish` variables;
  - `show_popup`, `update_popup`, `hide_popup` and `is_popup_visible`, with every documented hide flag and `on_navigate` / `on_hide`;
  - `on_hover` after the pointer rests for 300 ms;
  - `<img>` landed in F4 (see below).
- Phantoms (F3-B):
  - `add_phantom`, `erase_phantoms`, `query_phantom(s)` and a diffing `PhantomSet`;
  - BELOW and BLOCK layouts reserve extra line height, which frame, wrap, scrolling and geometry account for;
  - INLINE was drawn as BELOW until F4;
  - region `annotations` are drawn right-aligned, with `on_navigate` / `on_close`.
- Input handlers (F3-C): TextInputHandler, ListInputHandler and BackInputHandler in the palette, with breadcrumbs, preview, validate, `next_input` chains and Escape to go back; `command.query` reports `input`, and `input.call` drives the handlers.
- Panel views (F3-D): see below.
- API gaps (F3-E):
  - the WHOLEWORD / REVERSE / WRAP find flags;
  - `find_by_selector`;
  - syntax lookups and `view.syntax()` objects;
  - layout and sheets;
  - `set_name`, `set_scratch`, `retarget`, `close`, encoding and line endings;
  - symbol lookups over open files;
  - an opt-in Package Control smoke test (`HL_PC_SMOKE=1`): Package Control 4.2.8 loads with no errors and no unserved API calls.

**Wave F3-D (done): output panels as real editor views**
- The bottom panel area renders the shown panel's Document through the same
  text view as the editor groups (new embed + frame in
  `Shell::editor_frames`; the `build_panel` widget is retired): selection,
  copy, scrolling, find-in-panel, syntax highlighting, `word_wrap`,
  `gutter` / `line_numbers`, `scroll_past_end`. Showing a panel focuses its
  view; Escape hides it and returns focus to the editor.
- The panel registry moved to the `Session` (`session/panels.rs`), so
  `window.create_output_panel` & co. also work during command hooks.
- `exec` is an unlisted output panel whose document the build runner fills;
  the system's `file_regex` / `line_regex` / `working_dir` become the
  panel's `result_*` view settings, which drive `next_result` /
  `prev_result` and double-click navigation for build *and* plugin panels.
- `view.set_read_only` / `view.is_read_only` are real (edits refused, but
  `append` still fills read-only panels); `view.assign_syntax` (and Python's
  `set_syntax_file`) is served; panel views get `on_new` / `on_modified` /
  `on_selection_modified` / `on_close` from the watcher.
- `show_input_panel` still returns 0: the input field is an `hl-ui`
  `TextLine`, not a Document, so there is no view id for it yet.

**Wave F4: done (Phase 3 finished)**
- Completions (done):
  - `event.query_completions` (200 ms, read-only view access) when the popup opens or refreshes; every listener's list, `(items, flags)` pair or `CompletionList` is merged, plugin items first among equal triggers;
  - `CompletionItem` text, snippet and command formats, `COMPLETION_FLAG_KEEP_PREFIX`, kinds (by name) and annotations; legacy `[trigger\tannotation, snippet]` pairs and plain strings;
  - list flags `INHIBIT_WORD_COMPLETIONS`, `INHIBIT_EXPLICIT_COMPLETIONS`, `INHIBIT_REORDER`;
  - a `CompletionList` filled later arrives as `completions.update` and is merged while the caret and prefix stay put;
  - the `auto_complete_triggers` setting (`characters` + `selector`) opens the popup; explicit `auto_complete` works with an empty prefix;
  - `view.is_auto_complete_visible`;
  - `auto_complete_selector` (Sublime's default: code and tags, not comments, strings or plain text; empty means everywhere) decides where typing opens the popup; `auto_complete` works anywhere.
- Kinds and details (done):
  - `hl_snippets::Kind` (category, letter, name) for `.sublime-completions` kinds (string or `[category, letter, name]`), snippets and plugin items;
  - `sublime.KIND_*` carry their documented letters and names;
  - kind badges tinted by category in the completion popup, plugin quick panels and Goto Symbol (`paint_kind_badge` in `hl-ui`);
  - the completion popup has a footer with the highlighted item's `details` as plain text;
  - not checked visually: the container has no GPU adapter for `--snapshot`.
- Default package commands, native (they work without Python; plugins reach them through `run_command`):
  - done: `title_case`, `swap_case`, `permute_lines`, `permute_selection`, `trim_trailing_white_space` (hl-view);
  - done: the mark (`set_mark`, `swap_with_mark`, `select_to_mark`, `delete_to_mark`, region key `"mark"`), a process-wide kill ring (`add_to_kill_ring`, `yank`) and bookmarks (`toggle_bookmark`, `next_bookmark`, `prev_bookmark`, `select_all_bookmarks`, `clear_bookmarks`, region key `"bookmarks"`), in `session/marks.rs`;
  - done: `new_file_at`, `new_folder`, `rename_path`, `delete_file`, `delete_folder`, `open_containing_folder`, `open_dir`, `find_in_folder`, `copy_path`, `copy_file_name`, `open_url` (http/https/mailto only), `close_others_by_index`, `close_to_right_by_index`;
  - done: `trim_trailing_white_space_on_save` and `ensure_newline_at_eof_on_save`;
  - fixed: gutter icons of empty or undrawn regions were never shown;
  - done: every command the default keymap names is now registered (a test enforces it): `find_under`, `find_under_prev`, `find_all_under`, `jump_back` / `jump_forward` (jumps: tab switches and caret moves of 10+ lines without an edit), `next_view_in_stack` / `prev_view_in_stack` (MRU walk), `paste_and_indent`, `paste_from_history`, `reopen_last_file`, `show_scope_name` (status message and popup), `toggle_distraction_free` (full screen without sidebar, minimap, status bar), `wrap_lines` (width from `rulers`, then `wrap_width`, then 78);
  - done: `detect_indentation` (command, and on open while the `detect_indentation` setting is on, the default): tabs vs spaces and the space width from the first 1000 lines;
  - done later: `reindent` (previous line's level, `increase_indent_pattern` / `decrease_indent_pattern`); distraction free mode hides the tab bars too;
  - done later: `show_scope_name` popup at the caret (the first caret's scope stack, one per line; the colour scheme's foreground and font style for it; a Copy link to the clipboard).
- `HtmlSheet` and `<img>` (done):
  - `hl_ui::DrawCmd::Image` (decoded RGBA, `Arc<Image>`) drawn by `hl-render` with its own textured-quad pipeline, textures cached by pixel hash; `DrawCmd::translated` replaces the per-kind offset copies;
  - minihtml `<img>`: `res://Packages/...` (through a per-thread resource loader the session installs over the package set) and `data:image/png;base64,...`; width/height attributes or CSS, aspect ratio, intrinsic size times the render scale, `@2x`; an inline-block that wraps and can be a link;
  - `Window.new_html_sheet`, `sublime.HtmlSheet` (`set_contents`), `Sheet.set_name/group/close/...`, `TextSheet`, `window.sheets_in_group` & co.: an HTML sheet is a read-only scratch `Document` (so tabs, groups, close and drag need no new model) with the markup attached; the group overlays a scrollable `HtmlSheetView` page; `subl:cmd {args}` links run commands;
  - done: JPEG/GIF/SVG images, sniffed by content (magic bytes / `<svg` markup), not by extension or media type: `jpeg-decoder`, `gif` (first frame) and `usvg`+`resvg`+`tiny-skia`, the SVG rasterised at the used size in device px; done: `DrawCmd::Texture` theme nine-patches drawn by `UiRenderer` (PNG from the package resources through a `TextureLoader`, `@2x` preferred at scale > 1.5, sliced by `inner_margin`, tint multiplied by its alpha, opacity; tint-only fallback when missing); HTML sheets scroll by keyboard (arrows, Page Up/Down, space / shift+space, Home/End) and select text (drag, double-click word, shift+click, primary+A, primary+C copies); multi-select of tabs (primary+click), `Window.selected_sheets` / `selected_sheets_in_group` / `select_sheets`, `Sheet.is_selected`, `Window.promote_sheet`; `<img>` CSS `px`/`pt` lengths follow the DPI scale; image files open in an `ImageSheet` (`sheet.kind` `image`, centred, scaled down to fit, never saved).
- INLINE phantoms (done): `hl_view::Gap`s, blank columns spliced into the displayed line as a `Piece::Gap` beside fold markers, so frames, wrapping, carets, selections, clicks and `text_to_layout` all shift past them; the document sizes each gap from the rendered content in no-break-space cells and the box is drawn over it, centred on the row; a caret at the phantom's point is drawn before it. Content taller than a line makes the row taller (the box starts at the row's top; BELOW boxes stack after it).
- Package compatibility suite (done): `plugin_host/compat`, run with `cd crates/hyperlime/plugin_host && python3 -m compat --out DIR` (needs the network; the module docstring and CONTRIBUTING.md describe it).
  - Package Control 4.2.8, LSP 4070-2.16.0, GitGutter 1.11.15, SublimeLinter 4.30.0, Emmet 2.4.5, A File Icon 4.0.1 and Terminus 0.3.37 are pinned by commit in `compat/manifest.json` (libraries by SHA-256) and downloaded at run time, never vendored. Each runs in its own interpreter against the fake editor: load errors, commands, listeners, every host -> editor API call, smoke actions (command queries, view/window events, completions, command hooks, a few commands, unload). The called methods are compared with the `"ns.method"` literals of `plugins/api.rs`, so the report names the real-editor gaps per package.
  - CI: `.github/workflows/compat.yml` (Python 3.8, plus 3.14 for A File Icon) on pushes to `main`, weekly and on demand. It uploads `report.json` / `report.md`, writes the table to the job summary and never fails the main CI.
  - Current pass rate: 7 / 7 against the fake editor (6 / 7 when A File Icon runs on 3.8: it needs 3.14 and ST 4206+). Getting there needed: `Lib/python38` on `sys.path`, `Default.paste_from_history`, an importable `sublime_api`, the flag enums (`RegionFlags`, `AutoCompleteFlags`, ...), `Kind`, `Buffer`, `HtmlSheet` classes, `TextChangeListener`, `view_event_listeners`, `Sheet.is_transient` & co, and `event` for `want_event` commands in `is_enabled` / `is_visible` / `description`.
  - Top gaps still open:
    - editor side: ~~`window.set_project_data`, `sublime.ui_info`~~ (served now);
    - the reported build number is 4200 but A File Icon 4.x needs 4206+ (the suite overrides it for that package);
    - other `Default` Python modules (`Default.sort`, `Default.paste_from_history`, `Default.exec`, `Default.history_list` and `Default.comment` are provided; nothing else is);
    - package scenarios (done, 2026-12-17): the manifest's `scenarios` drive a package like a user and check the outcome in the fake editor (`compat/child.py`): Emmet expands `ul>li*2` and evaluates math, GitGutter marks inserted and changed lines in a real git repo, LSP starts a fake language server and draws its diagnostic, Terminus shows a command's output from a pty, A File Icon saves its theme setting (and offers a list of themes). SublimeLinter and Package Control have none (no linter / network). What they found: a command whose `is_enabled` is false must not run (GitGutter initialises itself in `is_enabled`, so `git_gutter` did nothing; the host now checks it like Sublime), and the fake editor lacked `insert_snippet`, `split_by_newlines`, `is_auto_complete_visible`, layered view settings (view -> Preferences) and window folders;
- Phase 3 exit test (passed, in the real app with a temp data dir): Package Control 4.2.8 installs LSP 2.16.0 and its libraries (`Lib/python38`); the host loads it without a restart; pyright and rust-analyzer start, their diagnostics are drawn as regions, and edits reach pyright as incremental changes. What it took:
  - `Default` is importable: the host ships `Default/sort.py` (Package Control finds the default packages through it) and `Default/paste_from_history.py`; a loose `Packages/Default` overrides them;
  - `Data/Lib/python38` and `python33` exist and are on `sys.path`;
  - `ignored_packages` is honoured; when Preferences change the host loads packages that appeared or left the list and unloads the others (Package Control's install dance), after `app.packages_changed` makes the editor rescan resources;
  - `Settings.add_on_change(tag, cb)` fires on any change (it compared one key before); the editor sends `settings_changed` when a settings file changes on disk; `Settings.settings_id`; window settings (`window.settings()`) are served;
  - plugin commands a plugin runs from a timer or thread (`sublime.run_command("install_packages")`) run without waiting for a key press;
  - package `.sublime-syntax` files are loaded at start (only the bundled ones were before) and `assign_syntax` accepts their packages path; an unknown syntax is logged, not raised;
  - `TextChangeListener`s are created per buffer and attached; the watcher replays each buffer's change log (which now keeps the inserted text) on a snapshot and sends `on_text_changed` with Sublime's `TextChange` / `HistoricPosition` values; `View.rowcol_utf16/utf8`, `text_point_utf16/utf8`;
  - new listeners get `on_init(views)` and `on_activated` for the active views after they load;
  - command queries (`is_enabled` & co.) can read the whole window (folders, project, views, window and file settings); the host only runs the editor's nested requests while it waits (timers and events wait), and host requests not made while serving the editor carry `_hl_top`, which restricted editor calls leave for the next poll;
  - `sublime_api` forwards `window_new_html_sheet` / `html_sheet_set_contents` to the public API; `Window.set_view_index`, `set_sheet_index`, `selected_sheets(_in_group)`, `focus_sheet`; the Sublime 4 enum classes (`SymbolSource`, `CompletionItemFlags`, ...).
  - Not yet: rust-analyzer must be on the editor's `PATH`.
  - Loose ends closed (no restart needed after the exit test):
    - syntaxes of a package installed during the session load without a restart: `app.packages_changed` rebuilds the syntax registry when the packages' `.sublime-syntax` resources changed (`Session::reload_syntaxes`, only when they changed); open documents swap in the new set, re-resolve their syntax by name (falling back to detection) and re-highlight;
    - `is_enabled` / `is_visible` can create output panels (`window.create_output_panel` / `find_output_panel` / `destroy_output_panel` / `panels`, panels live in the session) and write settings (`settings.set` / `erase` / `save` for that window's own settings, named settings files — kept alive across calls — and the queried view); the palette / menu query path now carries the whole mutable session, so LSP's inlay-hint command no longer logs an error on first query;
    - `window.set_project_data` is served: with a project file it replaces the data and folders and writes the file; on a window without one the data is kept in memory (Sublime stores it in the workspace) and served by `project_data`;
    - `sublime.ui_info()` is served (`app.ui_info`: `system`, `theme`, `color_scheme`), with `sublime_api.ui_info` for the packages that call it directly.

**Wave G1: syntax conformance (done)**
- `hl-syntect`: syntect 5.3.0 vendored as a workspace crate (library name `syntect`, MIT notice kept) and extended with sublime-syntax version 2:
  - `branch_point` / `branch` / `fail` with backtracking; whole-file parses rewind up to 128 lines (`parse_line_deferred` + `finish`), `parse_line` keeps branches within the line;
  - `extends` (multiple parents, `meta_prepend` / `meta_append`, variable overrides) resolved when the set is built; `pop: N` alone and with `push` / `set` / `embed` / `branch`; version 2 `set` scoping (`meta_content_scope` and `clear_scopes`); `embed_scope` replaces the embedded syntax's scope in v2; escape precedence for embeds; `apply_prototype`; prototype exclusion tracked per stack level; scopes up to 12 atoms;
  - regex behaviour closer to Sublime's engine: an empty match gives way to a longer one at the same position; plain scope matches skip empty matches.
- Bundled syntaxes: all 211 `.sublime-syntax` and 261 `.tmPreferences` files of sublimehq/Packages (commit `c4256f1`) in `crates/hl-syntax/assets/Packages`, compiled into a dump by `hl-syntax`'s build script (replacing syntect's 2019-era defaults). Plists with CDATA sections now parse.
- Syntax test runner: `hl_syntax::syntax_test` (header, `^` / `<-` assertions, selector check; columns past a line's end continue on the next line, as in Sublime) and `examples/syntax_tests.rs`. Result: **246 / 247 files, 622119 / 622120 asserted columns**. The one failure is a single column in Markdown (link reference definition followed by a blank line). CI: `.github/workflows/syntax.yml` checks out the pinned Packages commit and fails below 246 files.
- The editor's incremental highlighter used `parse_line` (branches resolved within a line) until Wave G2.

**Wave G2: branch points across lines in the editor (done)**
- `hl_syntax::Highlighter` parses with `parse_line_deferred`: a checkpoint at line `N` pairs the parse state after lines `< N` (held-back lines included) with the highlight state at the first line not yet returned, so resuming emits from there; the end of the buffer flushes with `finish`. `highlight_lines`, `revalidate`, `scope_at`, `scope_ranges` and the symbol scan share this path (`replay` for the read-only ones), so the editor, `scope_at` and the syntax test runner agree.
- Example: `const f = (a,` / `b) => a + b;` in JavaScript now highlights `a` and `b` as parameters (they were a parenthesised group before).
- An edit can recolour up to 128 lines before it (a `fail` rewinding to an earlier branch point): `Highlighter::first_affected_line`; the UI span cache marks those lines stale (they keep their spans until the worker confirms them).
- Tests: cross-line branches, an edit recolouring the line above it (highlighter and worker cache), and 200 random edits on a branch-heavy JavaScript file compared with a fresh highlighter.
- Performance (release, ignored benchmarks): Rust 50k lines unchanged (≈16 lines/ms full parse, 1.8 ms edit + revalidate); JavaScript 35k lines with many branch points 5× faster than before (3.4 s vs 17.9 s full parse, 9.7 ms vs 18 ms edit + revalidate, 10.8 ms vs 47 ms for 60 visible lines).

**Wave G3: project symbol index (done)**
- `crate::symbol_index`: a worker thread per window walks the folders with the Goto Anything filter plus `index_exclude_patterns` (default `*.log`; `index_files` turns it off) and indexes each file by its syntax in one parse: definitions (`showInIndexedSymbolList`) and references (`showInIndexedReferenceList`; a built-in lowest-priority rule makes calls, `variable.function`, references, since Sublime's comes from its Default package). Files over 2 MB or not UTF-8 are skipped, at most 100k files.
- Entries keep the file's mtime and size: a rescan only re-reads changed files; saving re-indexes the file at once; a rescan every 60 s catches changes made outside the editor; `rebuild_index` starts over.
- `index_cache` (Hyperlime setting, on by default): the index is kept in `Cache/Symbol Index/<folders hash>.json`, loaded when the window opens and written when the worker goes idle, so a restart only re-reads changed files.
- Lookups merge the open files' current (unsaved) text over their index entries, the active file first.
- Commands: `goto_definition` and `goto_reference` (F12 / Shift+F12; several results open a quick panel with kind badges and `file:line`), `goto_symbol_in_project` (Ctrl/Cmd+Shift+R), `rebuild_index`; menu and palette entries.
- Plugin API: `window.lookup_symbol_in_index` / `_in_open_files`, `lookup_references_in_index` / `_in_open_files`, `symbol_locations(sym, source, type, kind_id, kind_letter)`.
- Follow-ups (done):
  - `show_definitions` hover popup: resting on a symbol lists its definitions and references as `file:line` links (`hl-loc:N`, opened natively; a plugin's hover popup replaces it); hidden when the only definition is the hovered spot;
  - "Indexing N/M" in the status bar while files are (re-)indexed; scans stat first and only index changed files, so quiet rescans show nothing;
  - the folders are watched (`notify`, recursive, 200 ms debounce): edited files are re-indexed, new files a scan would list (`FileFilter::lists`) are indexed, deleted files and folders are forgotten, new folders trigger a rescan; events in excluded or ignored places are dropped; the periodic rescan is a 10-minute safety net (60 s if watching fails);
  - fixed: hover zones (half of all hovers were reported as the margin); `hl-build`'s cancel test is no longer flaky (a cancelled build always reports no exit code).
- Per-project-folder `index_exclude_patterns` (and the folder's exclude patterns) apply to the index (one filter per root).

**Wave G4: git integration (done)**
- `crate::git`, through the `git` command line (setting `git_binary`): repository discovery, `git status --porcelain=v2 --branch -z` (branch, changed / untracked / ignored paths; untracked and ignored folders collapsed), the diff base from the index or `HEAD` (`git_diff_target`), and line marks from a `similar` line diff with a 50 ms limit.
- A worker per window watches the repositories of the open folders and files and the bases of the open files; it re-reads them on a save, when the window gets focus and when `.git/index` or `.git/HEAD` change (commits, staging, checkouts elsewhere; polled every 2 s).
- Gutter: added, modified and removed-line marks at the gutter's edge (`mini_diff`), colours from the scheme's `line_diff_added` / `line_diff_modified` / `line_diff_deleted` globals.
- Sidebar: letter badges (M, A, U, D, R, C) and a dot on folders holding changes, git-ignored entries dimmed (`show_git_status`); theme attributes `vcs_*`.
- Status bar: the branch (short commit when detached), first of the entries.
- Diff and blame views (palette "Git: …", editor and tab context menus, shown only for files in a work tree): Diff File / Diff All (`git diff` against the gutter's base, read-only `Diff` scratch tab), Blame File (short commit, author, date, line in fixed columns; the file as saved, the tab name says so when the buffer is dirty), Show Commit of Line in a blame view (`git show`). Git runs on its own thread; errors and empty results are status messages.
- Staging (`git/stage.rs`, palette "Git: Stage File / Unstage File / Stage Hunk / Unstage Hunk / Revert Hunk", editor context menu; Stage / Unstage File also in the tab and sidebar file menus): whole files with `git add` / `git reset` (the file as saved); the changes ("hunks") at the carets through a patch made here (up to 3 context lines, shared context joined, `\ No newline at end of file`, CRLF index files) and `git apply --cached`. Stage Hunk diffs the index against the buffer (unsaved edits included); Unstage Hunk maps the carets to the index and applies the index→`HEAD` hunks there; both apply forwards. Revert Hunk replaces the changes with the gutter's base text in one undo step (disk and index untouched). Jobs run on their own thread; results and Git's errors are status messages, then the worker re-reads status and bases (staged changes leave the gutter). Background reads run with `GIT_OPTIONAL_LOCKS=0`; staging retries briefly while `index.lock` is held.
- OPEN FILES rows carry the same badges as the folders (also for a file opened through a symlinked path).
- Staging a file that is not in the index (or unstaging one not in `HEAD`) works line by line: the carets' lines become the file's index entry (`hash-object` + `update-index --cacheinfo`), which is removed again when the last staged line is unstaged. Not yet: partial-line (character-level) staging within a changed line of a tracked file.

**Wave G5: `subl`-compatible command line (done)**
- `crate::instance`: one app per data folder listens on a local endpoint in `Local` (a Unix socket, mode 0600; on Windows TCP on 127.0.0.1 with a random token in `instance.json`). A later `hyperlime ARGS` sends a JSON request there and exits; with `--wait` it blocks until every tab it opened (or its window) is closed, so it works as `$EDITOR`. Without an instance it becomes the app (with `--wait` it starts the app as a separate process and then waits).
- Options: `-n` / `--new-window`, `-a` / `--add`, `-w` / `--wait`, `-b` / `--background`, `--project`, `--command 'name {args}'`, `-` (stdin into a new tab), `FILE:LINE[:COLUMN]`; `-s` and `--launch-or-new-window` are accepted.
- Tests: protocol round trip, waits, positions, the shell's request handling, and the real binary against a stand-in instance.
- The `subl` launcher ships with the packages (Wave G8).

**Wave G6: spell check interface (done; the checker is a separate addon)**
- No checker or dictionaries in Hyperlime: a spell check *provider* is a separately downloaded program, named by `spell_check_provider`, speaking newline-delimited JSON on stdio (the plugin host's message shape): `initialize` (dictionaries, added words), `check` (batches of words, answered with the misspelled ones), `suggest`, `add_word`. Documented with a minimal example in `docs/spell-check-provider.md`.
- `crate::spell`: the provider client on a worker thread, a per-window verdict cache (each word asked once), word extraction (letters with inner apostrophes; no digits, underscores, camelCase or all-caps).
- `session/spell.rs`: words of the visible lines in `spelling_selector` scopes (scopes from the highlight worker), minus `added_words` / `ignored_words`, marked with squiggly underlines (region key `spell`, scope `region.redish invalid.illegal.spelling`); `next_misspelling` / `prev_misspelling` (whole document), `spell_suggestions` (quick panel: replacements, Add to dictionary, Ignore), `add_word` (User Preferences), `ignore_word` (view). F6, Ctrl+F6, Ctrl+Shift+F6 and palette entries, Sublime's settings.
- Editor context menu: a right click on a marked word (the clicked position, not the caret) starts the menu with up to 5 suggestions (`spell_replace`), Add to Dictionary (`add_word`), Ignore (`ignore_word`), a separator; asked synchronously on the click with a 500 ms wait (no answer: a disabled "No Suggestions" row).
- Not yet: a provider addon itself (by design, separate).

**Wave G7: performance pass (done for the editor core)**
- Measuring: `HL_LOG=1` logs start-up phase timings; `cargo test --release -p hyperlime bench_ -- --ignored --nocapture` runs the typing (1k / 50k-line Rust file, keystroke + frame and until recoloured, p50 / p99 / max; `HL_BENCH_TRACE=1` lists slow keys) and memory-per-buffer benchmarks. They use fake font metrics: GPU shaping and drawing are not included and still need measuring on real hardware.
- Start-up: headless session build ≈ 36 ms in release (target 300 ms); the bundled syntax set is stored uncompressed (73 → 24 ms to load, the largest phase).
- Typing: the highlight worker looks at its inbox every 64 lines instead of every 1000 (a scope lookup, made on every keystroke for completions, waited behind a ~75 ms parse chunk); scope lookups keep the parse states they need; while a lookup that timed out is still being worked on, new ones don't wait (no 20 ms stall per key after jumping into a large unparsed file). 50k-line file: p99 152 → 18 ms; p50 ≈ 5 ms (two scope lookups, ≤ 31 lines replayed each).
- Memory: a loaded file's buffer is used as is (it was copied into a string and a second rope, leaving the first rope's freed chunks resident): 12.7 MB file 2.4× → 1.28× resident after opening.
- Not yet: real-window measurements (first frame, shaping per keystroke); the first lookup after jumping deep into a large file still waits for the parse to get there (answered as the base scope meanwhile).

**Wave G8: packaging and update checks (done; signing needs the owner's certificates)**
- `dist-release` Cargo profile (stripped: 114 → 29 MB binary, 9.7 MB `.deb`).
- `hl-subl`: the `subl` launcher, which runs the `hyperlime` it was installed with (next to it, the macOS bundle layout, `../lib/hyperlime/`, `PATH`, or `HYPERLIME_BIN`) and passes arguments, streams and exit code through. `hyperlime` started by it (`HYPERLIME_CLI`) starts the app beside itself, in its own process group, like `--wait`. Windows release builds of `hyperlime.exe` are GUI programs.
- Scripts: `scripts/bundle-macos.sh` (universal binary, `subl` in `Contents/SharedSupport/bin`, Developer ID signing with hardened runtime, notarization, `.dmg`), `scripts/package-windows.ps1` (zip, WiX v4 MSI with PATH entry, Start menu and "Open with", signtool), `scripts/package-linux.sh` (tarball, `.deb`, `.rpm`, AppImage, Flatpak manifest; desktop entry and AppStream metadata). winget manifest templates.
- `.github/workflows/release.yml`: on `v*` tags, checks the tag matches `Cargo.toml`, builds Linux x86_64 / aarch64, macOS universal and Windows x86_64 packages, runs a `subl --version` smoke test on each, and drafts a GitHub release with `SHA256SUMS.txt`. Signing secrets are optional (see `docs/releasing.md`).
- `crate::update`: `update_check` (default on) asks `update_check_url` (GitHub's latest-release API) once a day through `curl`; a newer version is announced; Help ▸ Check for Updates checks now and opens the release page. No silent self-update (needs signed update archives).
- Not yet: verified on real macOS / Windows runners (the scripts are written but only the Linux one ran here); in-place updates; Flathub / winget submissions.

### Working method
- Sonnet subagents build crates and features; Haiku does config, docs and small fixes; the lead writes interface-heavy code (`hl-ui`, shared types) and reviews every hand-back with tests, snapshots and spot reads.
- Independent crates share the main checkout; work touching the same files runs in separate git worktrees and is merged by the lead. Worktrees branch from `origin/main`, so push before starting them.
- One commit per finished wave, authored by the project owner, only on request.

**Wave H1: built-in debugger (DAP) (MVP done)**
- `hl-dap` (new crate, written from the public DAP specification): message types (`ProtocolMessage` request / response / event, typed bodies for capabilities, sources, breakpoints, stack frames, scopes, variables, threads, stopped and output events), `Content-Length` framing, `DapClient` (an adapter process on stdio, or TCP `connect` to an adapter server it starts or that already runs; sequencing, queued events, reverse requests answered as unsupported, per-request timeouts, a `wake` callback) and `DebugSession`, a non-blocking state machine for the standard conversation: initialize, launch / attach, `initialized` -> setBreakpoints / setExceptionBreakpoints / configurationDone, stopped -> stackTrace -> scopes -> variables (cheap scopes only), continue / next / stepIn / stepOut / pause, terminate / disconnect, `terminated` and a closed connection end it.
- Configuration: `debugger_configurations` in the project data (then the setting of the same name), each `{name, type, request, ...}` passed through as the launch / attach arguments after `${file}` / `${folder}` / `${project_path}` & co. expansion (the build systems' `BuildContext`); adapters in the `debug_adapters` setting (`command`, `connect`, `cwd`, `env`) over built-in `python` (debugpy) and `lldb` (lldb-dap). A `.py` file without configurations gets "Python: Current File".
- Editor (`session/debug.rs`): breakpoints as editor-owned region sets (`breakpoints`, a dot; `breakpoints_conditional`, a ring with the condition as annotation) that follow edits, kept by path when a file closes and restored when it opens, sent on every change and on save; `toggle_breakpoint {condition?}` (F9), `debug_clear_breakpoints`, `debug_start` (quick panel of configurations), `debug_stop`, `debug_continue`, `debug_step_over` / `_into` / `_out`, `debug_pause`, `debug_show_stack`, `debug_show_variables` (expandable through quick panels), `debug_select_frame`; on a stop the top frame's file opens with the line filled and a new `arrow` gutter icon (`debug_line`, `region.yellowish`); the `Debug` output panel has adapter and program output, the call stack (double-click / F4 opens a frame) and the top frame's variables; the status bar shows the state. A generic `show_choices` shell request backs the pickers.
- Keys: F9 everywhere (replaces `sort_lines` on Linux / Windows; Ctrl+F9 still sorts); F5 continue, F10 / F11 / Shift+F11 step, Shift+F5 stop only while debugging (context keys `debugger_active` / `debugger_stopped`, so F11 full screen and macOS F5 sort stay); F5 starts a session on Linux / Windows. Debug menu between Tools and Preferences, `Debug: …` palette entries; commands are enabled by session state. The Hyperlime colour schemes gained the `region.*ish` colours.
- Tests: framing (split reads, byte lengths, bad headers) and protocol round trips; a fake adapter in Python (`crates/hl-dap/tests/fixtures/fake_adapter.py`, stdio and TCP) for end-to-end sessions in `hl-dap` and in the app (breakpoint stop, panel, current-line mark, variables quick panels, stepping with F10, F5 to the end, breakpoints set while paused, Shift+F5); toggling, conditions, line tracking, close / reopen, key contexts and menu state. An ignored test runs against debugpy.
- Docs: `docs/debugging.md`.
- Not yet: watch expressions / evaluate console, exception filter choice, `runInTerminal`, data / function breakpoints, several sessions, clicking the gutter to toggle, breakpoints persisted across restarts, a hands-on check with real debugpy / lldb-dap in the live window (debugpy was not installed here).
