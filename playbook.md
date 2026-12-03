# Manual test playbook

Hands-on checks for everything built since the last real-window test,
plus the Phase 1 basics that have never been tried by a person. Work top
to bottom; later sections build on earlier ones. Tick each box, and note
anything odd next to it (what you did, what you expected, what happened).

Keys are macOS. "Palette" means Cmd+Shift+P.

---

## 0. Setup

- [x] Build the app bundle:
  ```bash
  scripts/bundle-macos.sh
  ```
  It ends with `target/dist/Hyperlime.app`.
- [x] Use a throwaway data folder so your real settings stay untouched (keep
  the path short: the instance socket lives in it):
  ```bash
  rm -rf /tmp/hlt && mkdir -p /tmp/hlt
  ```
- [x] Start it from a terminal (so the data folder applies and logs show):
  ```bash
  HYPERLIME_DATA_DIR=/tmp/hlt HL_LOG=1 target/dist/Hyperlime.app/Contents/MacOS/hyperlime
  ```
- [x] Make a scratch git repo to test in:
  ```bash
  rm -rf /tmp/hlrepo && mkdir /tmp/hlrepo && cd /tmp/hlrepo && git init -q && printf 'one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\nnine\nten\n' > a.txt && printf 'def add(a, b):\n    total = a + b\n    return total\n\nprint(add(2, 3))\n' > main.py && git add . && git commit -qm init
  ```

## 1. App shell and icons

- [x] The Dock icon is the new flat icon (not the old one).
- [x] In Finder, a file Hyperlime owns (e.g. right-click a `.txt` ▸ Get
  Info, Open with: Hyperlime) shows the new document icon. (The icon cache
  may need `killall Dock` or a re-login.)
- [x] Activity Monitor: no "AutoFill (hyperlime)" processes appear, even
  after typing in an editor and in the palette for a while.
- [x] Cmd+Q quits fully: the Dock icon disappears and no `hyperlime`
  process remains in Activity Monitor.
- [x] Start it again (same command as in step 0) for the next sections.

## 2. Editor basics (Phase 1, never hand-tested)

Open `/tmp/hlrepo` with File ▸ Open Folder.

- [x] Typing, Backspace, Delete, arrow keys, Cmd/Alt+arrows, Shift-select
  all behave like Sublime.
- [x] Cmd+D adds the next match; typing edits all carets. Alt+drag makes a
  column selection.
- [x] Undo / redo (Cmd+Z / Cmd+Shift+Z) step back and forward sensibly.
- [x] Scrolling (trackpad) is smooth; drag-select past the bottom edge
  auto-scrolls.
- [x] Alt+Cmd+W toggles word wrap.
- [x] IME: switch to a CJK or dead-key input (e.g. `´` then `e`); the
  preedit text shows inline at the caret and commits correctly.
- [x] Save (Cmd+S), close and reopen a file: the content is kept.
- [x] Quit with an unsaved new tab, start again: the tab and its text come
  back (hot exit).
- [x] Large file: open a generated 1M-line file and scroll and jump to the
  end (Cmd+Down). The UI stays responsive; colours appear after a few
  seconds.
  ```bash
  python3 -c "print('\n'.join(f'let x{i} = {i}; // line {i}' for i in range(1_000_000)))" > /tmp/hlrepo/big.rs
  ```

## 3. Syntax selection and scope popup

- [x] New tab (Cmd+N). Click the syntax name at the right of the status bar:
  the menu lists every syntax (not only Plain Text), sorted. Pick Python;
  the status bar says Python.
- [x] Palette, type `Set Syntax: Rust`: the entry exists and switches the
  syntax.
- [x] Put the caret in a string in `main.py` and press Ctrl+Shift+P: a popup
  shows the scope name. Its copy link puts the scope on the clipboard
  (paste it somewhere) and closes the popup.

## 4. Markdown

- [x] New tab, set syntax Markdown. Type `text`, press Enter: the new line
  starts at column 0 (no indentation), and typing does not shift it.
- [x] Type `text`, Enter, `-`: both lines grow into a heading. This is
  correct (a setext H2 heading), not a bug.

## 5. Git

Work in `/tmp/hlrepo`.

- [x] The status bar shows the branch (`main` or `master`).
- [x] Edit `a.txt`: change `two` to `TWO`, delete `five`, add a line after
  `ten`. Save. The gutter shows modified, removed and added marks (thin
  bars at the far left edge of the editor, left of the line numbers:
  orange = modified, green = added, a short red tick between two lines =
  lines removed there); the
  sidebar shows `M` on `a.txt`, and so does its row in OPEN FILES.
- [ ] Right-click in the editor: the Git entries are there (Diff File, Blame
  File, Stage/Unstage/Revert Hunk, Stage/Unstage File).
- [ ] Git: Diff File opens a read-only Diff tab with the changes.
- [ ] Git: Blame File shows commit, author, date per line. In it, Git: Show
  Commit of Line opens that commit.
- [ ] Put the caret on the `TWO` line, Git: Stage Hunk. Only that mark
  leaves the gutter. In a terminal, `git diff --cached` shows just that
  change.
- [ ] Git: Unstage Hunk on the same line: the mark comes back,
  `git diff --cached` is empty.
- [ ] Two carets (Cmd+click) on two changed lines, Stage Hunk: both
  stage.
- [ ] Caret on the added line, Git: Revert Hunk: the line disappears from
  the buffer (one Cmd+Z brings it back); the file on disk is unchanged
  until you save.
- [ ] Sidebar right-click on `a.txt` ▸ Stage File, then Unstage File:
  `git status` follows.
- [ ] While the editor is open, run `git add -A && git commit -m x` in the
  terminal: no "index.lock exists" error, and the badges clear within a
  few seconds.

## 6. Spelling

There is no spell check provider yet (a separate addon), so only check that
nothing breaks:

- [ ] F6 toggles `spell_check`; with no provider nothing is underlined and
  no error dialog appears.
- [ ] Right-clicking a word shows the normal context menu without delay.

## 7. Images, HTML sheets and tabs

- [ ] Open a `.png`, a `.jpg`, a `.gif` and an `.svg` (e.g. `assets/icon.png`
  from the repo): each opens in an image tab, centred, scaled down to fit
  when the window is small, never scaled up. Cmd+S does nothing there.
- [ ] Cmd+click two other tabs: all three look selected. A plain click
  clears it back to one.
- [ ] HTML sheet: create
  `/tmp/hlt/Packages/User/sheet_test.py` with:
  ```python
  import sublime, sublime_plugin

  class HtmlSheetTestCommand(sublime_plugin.WindowCommand):
      def run(self):
          body = "".join("<p>Paragraph %d with some words to select.</p>" % i for i in range(80))
          body += '<p><a href="https://example.com">a link</a></p>'
          body += '<img src="res://Packages/User/icon.png" style="width: 32px">'
          self.window.new_html_sheet("Sheet test", "<body>%s</body>" % body)
  ```
  Copy the picture next to it: `cp assets/icon.png /tmp/hlt/Packages/User/`.
  Bind the command in `/tmp/hlt/Packages/User/Default (OSX).sublime-keymap`:
  `[{ "keys": ["ctrl+alt+h"], "command": "html_sheet_test" }]`
  and press Ctrl+Alt+H. A "Sheet test" tab opens.
- [ ] In the sheet: arrows, Page Up/Down, space / Shift+space and
  Cmd+Up/Down scroll.
- [ ] Drag-select text, double-click a word, Shift+click to extend, Cmd+A;
  Cmd+C copies (paste to check).
- [ ] A click on the link with nothing selected opens it.
- [ ] The icon at the bottom is 32 pt wide (same size as on a non-Retina
  screen, not 16 pt), and sharp.
- [ ] Theme: buttons, tabs and panels look as before, or better (theme
  textures are now drawn). Nothing is missing or blocky.

## 8. Debugger

Prepare: `python3 -m pip install debugpy`.

- [ ] Open `/tmp/hlrepo/main.py`. Caret on line 2 (`total = …`), F9: a dot
  appears in the gutter. F9 again removes it; add it back.
- [ ] Add a line above it: the dot moves with its line.
- [ ] Debug ▸ Start Debugging… ("Python: Current File" with no project
  configuration). The program stops at line 2: arrow in the gutter, line
  highlighted, status bar shows the debug state.
- [ ] Debug panel (Debug ▸ Debug Panel): call stack and the variables `a`,
  `b`.
- [ ] F10 steps over: arrow moves to line 3; `total` appears in the
  variables.
- [ ] Debug: Show Variables (palette) lists the variables in a quick panel.
- [ ] F5 continues: the program ends, `5` is in the panel's output, the
  status clears.
- [ ] Start again and press Shift+F5 while stopped: the session ends.
- [ ] Outside a session, F11 still toggles full screen and F5 still sorts
  lines (macOS).
- [ ] Conditional breakpoint: bind
  `{ "keys": ["ctrl+alt+b"], "command": "toggle_breakpoint", "args": {"condition": "a > 1"} }`
  in the user keymap; it shows a ring and the condition at the line end.
- [ ] Optional, C/Rust via lldb: add to User Preferences
  `"debug_adapters": {"lldb": {"command": ["xcrun", "lldb-dap"]}}`
  and a project configuration with `"type": "lldb"` and `"program"` set to
  a debug binary (see `docs/debugging.md`).

## 9. Command line (`subl`)

With the app running on `/tmp/hlt`:

- [ ] Open a file at a position:
  ```bash
  HYPERLIME_DATA_DIR=/tmp/hlt target/dist/Hyperlime.app/Contents/SharedSupport/bin/subl /tmp/hlrepo/a.txt:3:2
  ```
  It opens in the running app, caret at line 3, column 2, and the command
  returns at once.
- [ ] Wait mode:
  ```bash
  echo hello | HYPERLIME_DATA_DIR=/tmp/hlt target/dist/Hyperlime.app/Contents/SharedSupport/bin/subl -w -
  ```
  A new tab holds `hello`; the terminal waits until you close that tab.
- [ ] As git's editor (run from the repo root of hyperlime-text):
  ```bash
  SUBL="$PWD/target/dist/Hyperlime.app/Contents/SharedSupport/bin/subl"; cd /tmp/hlrepo && HYPERLIME_DATA_DIR=/tmp/hlt GIT_EDITOR="$SUBL -w" git commit --amend
  ```
  The commit message opens in a tab; edit it, save, close the tab, and the
  terminal finishes the commit with the new message (`git log -1`).
- [ ] `subl -n` opens a new window.

## 10. Plugins (smoke)

- [ ] Download `Package Control.sublime-package` from packagecontrol.io
  into `/tmp/hlt/Installed Packages/` and restart the app: Package Control
  loads (no errors in the terminal log). Palette ▸ Package Control:
  Install Package ▸ LSP installs and loads without a restart.
- [ ] With LSP installed and `pyright` on your PATH, open `main.py`:
  diagnostics appear as underlines.
- [ ] Hovering a function call shows the definitions popup (a test for this
  was flaky in CI; note if it sometimes doesn't appear).

## 11. Done

- [ ] Quit (Cmd+Q). Nothing lingers.
- [ ] Clean up: `rm -rf /tmp/hlt /tmp/hlrepo`.

Report failures section by section; small fixes can go in one batch.
