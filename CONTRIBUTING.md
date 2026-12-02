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

## Package compatibility suite

`crates/hyperlime/plugin_host/compat` runs real third-party Sublime packages
(Package Control, LSP, GitGutter, SublimeLinter, Emmet, A File Icon, Terminus)
through the plugin host against the fake editor and reports a pass rate plus
the API gaps each package hits. Packages are downloaded at run time from the
sources pinned in `compat/manifest.json` and only executed: never copy their
files into the repository, and check a package's licence before relying on its
contents in an assertion. Run it (needs the network):

```sh
cd crates/hyperlime/plugin_host
python3 -m compat --out /tmp/hl-compat      # report.json + report.md
```

To add a package, pin it in the manifest (commit, libraries) and re-run. CI
runs it in `.github/workflows/compat.yml` on pushes to `main`, weekly and on
demand; it only reports and never fails the main CI. See the docstring of
`compat/__init__.py` for details.
