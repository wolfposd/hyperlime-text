# Hyperlime

Hyperlime is an open-source, MIT-licensed text editor written in Rust. It aims to be
compatible with Sublime Text packages. The compatibility layer is built clean-room
from public documentation; see [CONTRIBUTING.md](CONTRIBUTING.md).

Not affiliated with or endorsed by Sublime HQ.

## Status

Pre-alpha. Phase 1: a minimal single-file editor window with syntax highlighting, multi-cursor editing and Sublime-style key bindings.

## Workspace layout

| Crate | Purpose |
|---|---|
| `hl-text` | Shared `Point`, `Region` and `Change` types |
| `hl-buffer` | Rope text buffer, encodings, line endings |
| `hl-selection` | Multi-cursor selections |
| `hl-undo` | Undo/redo history |
| `hl-resources` | Resource formats and package overlay |
| `hl-style` | Shared colour and text-style types |
| `hl-syntax` | Syntax highlighting and colour schemes (built on syntect) |
| `hl-view` | Headless editor model: commands, multi-cursor, undo |
| `hl-render` | GPU text-view renderer (wgpu + glyphon) |
| `hyperlime` | The editor application |

## Building

```sh
cargo build
cargo test --workspace
cargo run -p hyperlime --release -- path/to/file   # open the editor
scripts/bundle-macos.sh                           # build target/release/Hyperlime.app
```

See [PLAN.md](PLAN.md) for the architecture and roadmap.

## Licence

MIT. See [LICENSE](LICENSE).

Bundled third-party files:

- `crates/hyperlime/assets/Xcode Colors/`: the Xcode Colors colour schemes by Koen Lageveen ([braver/XcodeColors](https://github.com/braver/XcodeColors)), MIT. See the `LICENSE` file in that folder.
