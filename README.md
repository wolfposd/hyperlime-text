<p align="center">
  <img src="assets/icons/hyperlime-256.png" width="160" alt="Hyperlime icon">
</p>

<h1 align="center">Hyperlime</h1>

<p align="center">
  <strong>A fast, native, open-source text editor that speaks Sublime Text.</strong><br>
  Your packages, your keymaps, your themes, your colour schemes. MIT-licensed and written in Rust.
</p>

<p align="center">
  <a href="https://github.com/wolfposd/hyperlime-text/actions/workflows/ci.yml"><img src="https://github.com/wolfposd/hyperlime-text/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/licence-MIT-orange.svg" alt="MIT licence"></a>
  <img src="https://img.shields.io/badge/status-pre--alpha-lightgrey.svg" alt="pre-alpha">
</p>

---

## Why Hyperlime?

You love the speed and feel of Sublime Text, and you have years of packages,
key bindings and settings built around it. Hyperlime gives you that workflow
in an editor that is **open source from top to bottom**. You can read it, fork
it and ship it.

- **Native and fast.** Rust and GPU rendering, no Electron. Syntax
  highlighting runs in the background, so typing stays smooth even in
  million-line files.
- **Sublime-compatible.** Over 200 languages out of the box, highlighted by a
  sublime-syntax engine that passes 246 of the 247 syntax test files of
  Sublime's own packages (we disagree with Sublime on whether the newline 
  after an unclosed Markdown link definition still counts as `meta.link.reference.def` 😉).
  Reads `.sublime-syntax`, `.sublime-keymap`,
  `.sublime-settings`, `.sublime-theme`, `.sublime-color-scheme`,
  `.sublime-build`, `.sublime-snippet`, `.sublime-project` and more.
- **Runs real Sublime plugins.** A Python plugin host implements the
  `sublime` / `sublime_plugin` API. **Package Control** installs packages,
  and **LSP** works with pyright and rust-analyzer.
- **Free forever.** MIT licence, no nag screens.

## Features

### Editing
- Multiple cursors, the way your fingers expect: add the next match, split into lines, add carets above and below
- Sublime's default key bindings, including chords
- Snippets with tab stops, and an auto-complete popup
- Comment toggling, auto-indent, bracket matching and navigation
- Indentation-based code folding with gutter arrows
- Word wrap, rulers, indentation detection and conversion
- Marks, kill ring, bookmarks, clipboard history and macros
- Inline IME composition for every caret

### Navigation
- **Goto Anything** with fuzzy matching
- **Command Palette** for every command
- Goto Symbol (⌘R) and Goto Definition (F12)
- Find and replace with regex, Find in Files, Find All Under
- Jump back and forward through your edit history
- Minimap

### Workspace
- Tabs with drag-and-drop reordering, split layouts and multiple windows
- Sidebar with project folders, `.gitignore`-aware
- `.sublime-project` files, workspaces and **hot exit**: unsaved work survives
  a restart
- Build systems (⌘B) for Rust, Python, Make and Maven, with an output panel and error navigation (F4)
- Native macOS menu bar, plus context menus for editor, tabs and sidebar

### Look and feel
- Hyperlime's Adaptive UI theme, or any `.sublime-theme`
- Colour schemes in `.sublime-color-scheme` and `.tmTheme` format, with
  Hyperlime Light and Hyperlime Dark bundled
- Distraction-free mode
- Settings hot-reload: save a `.sublime-settings` file and see the change
  immediately

### Plugins
- Out-of-process Python 3.8+ host: a crashing plugin can't take your editor
  down
- Commands, event listeners, view listeners, text change listeners and
  input handlers
- Popups, phantoms (including inline ones), annotations, output panels,
  quick panels and HTML sheets with images
- Packages install and load without a restart
- A compatibility suite runs popular packages (Package Control, LSP,
  GitGutter, SublimeLinter, Emmet, A File Icon, Terminus) in CI

## Getting started

Hyperlime is **pre-alpha**: great for trying out and contributing, not yet for
your daily work. You need stable Rust, and Python 3.8+ for plugins.

```sh
git clone https://github.com/wolfposd/hyperlime-text.git
cd hyperlime-text
cargo run -p hyperlime --release -- path/to/file
```

On macOS, with Homebrew:

```sh
brew install --cask wolfposd/tap/hyperlime
```

Packages for macOS (`.dmg`), Windows (`.msi`, `.zip`) and Linux (`.deb`,
`.rpm`, AppImage, tarball, Flatpak) are built by `scripts/bundle-macos.sh`,
`scripts/package-windows.ps1` and `scripts/package-linux.sh`, and by the
release workflow; see [Releasing](docs/releasing.md).

### From the command line

`hyperlime` works like Sublime's `subl` (Hyperlime's own name for it is
`hlime`, so the two can be installed side by side): while Hyperlime runs, the arguments
go to the running instance.

```sh
hyperlime src/main.rs:42:7      # open at line 42, column 7
hyperlime -a ~/project          # add a folder to the current window
hyperlime -n notes.md           # in a new window
git log | hyperlime -           # read stdin into a new tab
export EDITOR="hyperlime --wait"  # wait until the file is closed
```

`hyperlime --help` lists every option. The packages also ship a `hlime`
launcher, which does the same but never holds the terminal while the editor
runs (see [Releasing](docs/releasing.md) for where it is installed).

## Learn more

- [Technical overview](docs/technical.md): architecture, crates, building,
  tests, known gaps
- [Plugin protocol](docs/plugin-protocol.md): how the editor and the plugin
  host talk
- [Releasing](docs/releasing.md): packages, signing, update checks
- [Roadmap and progress](PLAN.md)
- [Contributing](CONTRIBUTING.md), including the clean-room policy

## Clean-room and trademarks

Hyperlime's compatibility layer is written clean-room from public
documentation. It contains no code from Sublime Text. Hyperlime is not
affiliated with or endorsed by Sublime HQ. "Sublime Text" is a trademark of
its owner.

## Licence

MIT. See [LICENSE](LICENSE).

Bundled third-party files:

- `crates/hl-syntax/assets/Packages/`: syntax definitions and preferences
  from [sublimehq/Packages](https://github.com/sublimehq/Packages), under
  that repository's permissive licence (see `LICENSE` there; YAML and Rust
  are MIT).
- `crates/hl-syntect/`: a fork of [syntect](https://github.com/trishume/syntect),
  MIT. See `LICENSE` and `NOTICE.md` in that folder.
- `crates/hl-syntax/assets/Hyperlime Light.sublime-color-scheme` is based on
  Xcode Basic from the Xcode Colors schemes by Koen Lageveen
  ([braver/XcodeColors](https://github.com/braver/XcodeColors)), MIT. See
  `crates/hl-syntax/assets/LICENSE-XcodeColors`.
