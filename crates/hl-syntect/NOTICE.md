# hl-syntect

A fork of [syntect](https://github.com/trishume/syntect) 5.3.0 by Tristan Hume,
Keith Hall, Google Inc and other contributors, MIT-licensed (see `LICENSE`).

Hyperlime extends it with the sublime-syntax version 2 features that upstream
lacks (`branch_point` / `branch` / `fail`, `extends`, `pop: N`, version 2
scoping rules). The library name stays `syntect` so the rest of the workspace
uses it as a drop-in replacement.

Changes from upstream:
- Parser (`parsing/parser.rs`): `branch_point` / `branch` / `fail` with
  backtracking over up to 128 lines (`parse_line_deferred` / `finish`;
  `parse_line` keeps branches within a line); `pop: N`, alone and with
  `push` / `set` / `embed` / `branch`; version 2 `set` and `embed_scope`
  scoping; an embed's `escape` takes precedence over the embedded syntax;
  contexts pushed from the prototype don't get the prototype (per stack
  level, not per context); a per-line step budget against syntaxes that never
  advance.
- Loading (`parsing/yaml_load.rs`, `parsing/syntax_set.rs`): `extends` with
  `meta_prepend` / `meta_append` (`SyntaxSetBuilder::add_source`, resolved at
  build time), `version`, `apply_prototype`, variables in `first_line_match`,
  syntax paths for `Packages/...` references.
- Regexes: an empty Oniguruma match gives way to a non-empty one at the same
  position (Sublime prefers the longer match), and plain scope matches skip
  empty matches.
- Scopes hold up to 12 atoms (8 upstream).
- Dependencies: `yaml-rust2` (maintained fork) instead of `yaml-rust`, and
  `postcard` instead of `bincode` 1 for dumps (both upstream crates are
  unmaintained).
- Removed the bundled syntaxes and themes, `easy`, `html` and `escape`, and
  the unused `unsafe fn FontStyle::from_bits_unchecked`.
