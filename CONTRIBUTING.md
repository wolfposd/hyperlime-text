# Contributing to Hyperlime

Hyperlime is an MIT-licensed editor that aims to be compatible with Sublime Text
packages. That compatibility has to be built **clean-room**.

## Code conventions

- Rust stable, edition 2024. Workspace crates live in `crates/hl-*`.
- Positions are **character offsets** (`hl_text::Point`). Byte and UTF-16
  offsets are converted at the edges only.
- Edits are described by `hl_text::Change`. Anything that holds positions
  (selections, regions, marks) maps through changes with `Region::map` /
  `Change::map_point`.
- Every public item has a doc comment. No `unsafe` (forbidden workspace-wide). The single exception is `crates/hl-macos`,
  which may use `unsafe` for macOS platform glue; every `unsafe` block there needs
  a `// SAFETY:` comment. Everything else stays `unsafe`-free.
- Core data structures get **property tests** (`proptest`) against a naive model.
- Before sending a change:
  `cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace`
- Dependencies must be MIT-compatible (MIT, Apache-2.0, BSD, ISC, Zlib,
  Unicode, MPL-2.0 unmodified). `cargo deny check` enforces this in CI.
