# Hyperlime: technical overview

Back to the [README](../README.md). The full architecture and roadmap are in
[PLAN.md](../PLAN.md); contribution rules (including the clean-room policy) are
in [CONTRIBUTING.md](../CONTRIBUTING.md).

## Architecture

- **Rust, native, GPU-rendered.** The editor draws everything itself with
  `wgpu` (Metal, Vulkan, DX12 or GL) and its own small UI toolkit. The widget
  tree uses Sublime's theme element names, so `.sublime-theme` files apply.
- **Headless core.** Buffer, selections, undo, commands, settings and keymaps
  live in plain library crates and are tested without a window.
- **Background highlighting.** Syntax highlighting runs on a worker thread
  (Oniguruma regex engine by default). The UI thread stays responsive on very
  large files.
- **Out-of-process plugin host.** Plugins run in a separate Python 3.8+
  process with Hyperlime's own clean-room `sublime` and `sublime_plugin`
  modules. The two processes talk newline-delimited JSON over stdin/stdout
  (see [plugin-protocol.md](plugin-protocol.md)). A crashing plugin cannot take
  the editor down, and the host is restarted once if it dies.

### Plugin host settings

- The Python interpreter comes from the `python_interpreter` setting, then
  `$HL_PYTHON`, then `python3`.
- `HL_NO_PLUGINS=1` disables plugins.
- `HYPERLIME_DATA_DIR` points the editor at a different data directory
  (useful for testing).

## Workspace layout

| Crate | Purpose |
|---|---|
| `hl-text` | Shared `Point`, `Region` and `Change` types |
| `hl-buffer` | Rope text buffer, encodings, line endings, change log |
| `hl-selection` | Multi-cursor selection sets |
| `hl-undo` | Undo/redo history |
| `hl-resources` | Resource formats and the package overlay |
| `hl-settings` | Layered settings, modelled on Sublime Text's |
| `hl-keymap` | `.sublime-keymap` files, chords, `context` evaluation |
| `hl-commands` | Command registry, macros, command palette and menu models |
| `hl-style` | Shared colour and text-style types |
| `hl-syntax` | Syntax highlighting and colour schemes (built on syntect) |
| `hl-theme` | `.sublime-theme` engine and Hyperlime's UI themes |
| `hl-view` | Headless editor model: commands, multi-cursor, folding |
| `hl-search` | In-buffer find, find in files, replacement expansion |
| `hl-fuzzy` | Fuzzy matching for Goto Anything and the palette |
| `hl-snippets` | Snippets and completions |
| `hl-build` | `.sublime-build` build systems |
| `hl-minihtml` | The minihtml subset for popups, phantoms and HTML sheets |
| `hl-ui` | UI toolkit core |
| `hl-render` | GPU text-view renderer (wgpu + glyphon) |
| `hl-ipc` | Editor ↔ plugin host protocol |
| `hl-macos` | macOS platform glue (the only crate allowed `unsafe`) |
| `hyperlime` | The editor application and the Python plugin host |

## Building

Requires stable Rust (see `rust-toolchain.toml`). Plugins need Python 3.8 or
newer on `PATH`.

```sh
cargo build
cargo test --workspace
cargo run -p hyperlime --release -- path/to/file   # open the editor
scripts/bundle-macos.sh                           # build target/release/Hyperlime.app
```

Before sending a change:

```sh
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace
```

The plugin host has its own tests (stdlib `unittest`, run in CI on Python 3.8
and 3.13):

```sh
cd crates/hyperlime/plugin_host && python3 -m unittest discover -s tests
```

## Package compatibility suite

`crates/hyperlime/plugin_host/compat` runs real third-party packages
(Package Control, LSP, GitGutter, SublimeLinter, Emmet, A File Icon, Terminus)
through the plugin host and reports which API calls they still miss. It needs
network access:

```sh
cd crates/hyperlime/plugin_host
python3 -m compat --out /tmp/hl-compat      # report.json + report.md
```

CI runs it on pushes to `main`, weekly and on demand
(`.github/workflows/compat.yml`).

## Known gaps

- Syntax definitions from a newly installed package load after a restart.
- A command's `is_enabled` check cannot open panels or write settings.
- Language servers (for example rust-analyzer) must be on `PATH`.
- No native menu bar on Windows and Linux yet.

The up-to-date list is in [PLAN.md](../PLAN.md#7-progress-and-next-steps).
