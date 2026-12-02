# Vendored syntaxes

The `.sublime-syntax` and `.tmPreferences` files of
[sublimehq/Packages](https://github.com/sublimehq/Packages) at commit
`c4256f1a39e15b6a236bca101a0c82393cc27e2d`, unmodified. They are Hyperlime's bundled default syntaxes:
`hl-syntax`'s build script compiles them into a dump at build time.

Licence: see `LICENSE` (the repository's permissive licence). Files with
their own licence: `YAML/YAML.sublime-syntax` (MIT, notice in the file) and
the `Rust` package (MIT, `Rust/LICENSE.txt`).

To update, copy the same file types from a newer checkout, update the commit
above, and run the syntax tests (`cargo run -p hl-syntax --release --example
syntax_tests -- <checkout>`).
