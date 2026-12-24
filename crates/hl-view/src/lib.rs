//! The headless editor model of Hyperlime.
//!
//! A [`View`] bundles a [`Buffer`], a multi-cursor [`Selection`], an
//! [`UndoHistory`] and [`ViewSettings`], and implements Sublime-style text
//! commands on top of them ([`View::run_command`]). Nothing here knows about
//! pixels: the GUI calls `run_command` from key bindings and reads state back
//! to render.
//!
//! # Change feed
//!
//! Every buffer edit is logged by [`Buffer`]. Consumers that keep a cursor of
//! their own can use [`Buffer::change_count`] / [`Buffer::changes_since`] via
//! [`View::buffer`]; consumers that just want "what changed since I last
//! asked" can call [`View::take_changes`]. Undo and redo are ordinary edits and
//! show up in the feed too.
//!
//! # Undo
//!
//! Each editing command is one undo transaction, named after the command
//! (`insert`, `left_delete`, ...), so typing coalesces as described in
//! [`hl_undo`]. Commands that only move the selection are recorded as
//! selection entries so that `soft_undo` can step through them.
//!
//! # Scrolling
//!
//! Scroll position belongs to the app. [`View::caret_line`] gives the line to
//! keep visible.
//!
//! # Decisions on ambiguous behaviour
//!
//! - Word movement: `words` stops at the start of the next word (runs of
//!   punctuation count as words); `word_ends` stops at the end of the next
//!   word; both go back to word starts when moving backward. Line breaks are
//!   always a stop of their own.
//! - Vertical moves on the first/last line go to the start/end of the buffer.
//!   Columns are visual (tabs expanded to the tab size); the desired column
//!   is kept in the selection's `xpos`.
//! - `delete_word` forward deletes to the next word end, backward to the
//!   previous word start.
//! - `copy`/`cut` with only empty selections take whole lines; if any
//!   selection is non-empty the empty ones are ignored. Several selections are
//!   joined with `\n` (whole lines are concatenated). Pasting back exactly
//!   such a whole-line copy into empty cursors inserts it above the cursor's
//!   line.
//! - `unindent` removes one tab or up to a tab size of spaces; `indent` skips
//!   blank lines when several lines are indented.
//! - `upper_case` / `lower_case` leave empty cursors alone.
//! - Soft wrap (`word_wrap` on, command run with a [`WrapLayout`]): `move`
//!   by `lines`/`pages` steps through visual rows and keeps the layout's x in
//!   `xpos` (in the layout's own units; the setting toggle clears it). A
//!   caret on a row boundary belongs to the next row, and a vertical move
//!   never lands after the last character of a wrapped row. `move_to` `bol`
//!   goes to the start of the visual row; pressed again at the start of a
//!   continuation row it goes to the line's first non-blank (then column 0
//!   on the next press, as unwrapped). `eol` goes to the end of the visual
//!   row (before its final, usually blank, character on wrapped rows) and a
//!   second press goes to the hard end of the line. `hardbol`/`hardeol` and
//!   buffer moves are never affected. `select_lines` (column-style
//!   multi-cursor) still moves by buffer lines.
//! - `delete_line` removes the touched lines with their line breaks (on the
//!   last line the preceding break goes); the caret keeps its column.
//!   `insert_line_after` / `insert_line_before` open an indented line (once
//!   per touched line). `sort_lines` sorts the selected lines (or the buffer).
//!   `find_under_expand_skip` drops the last selection and selects the next
//!   match instead.
//! - Snippets (`insert_snippet`, `next_field`, `prev_field`, `clear_fields`,
//!   `commit_completion`): see the `fields` module. Each cursor gets its own
//!   expansion; field 1 is selected (mirrors too), Tab-style navigation moves
//!   between fields, mirrors follow edits, `$0` ends the session.
//!   [`View::has_next_field`] / [`View::has_prev_field`] are for keymap
//!   contexts.
//! - `toggle_setting {"setting": name}` flips a boolean setting
//!   (`word_wrap`, `translate_tabs_to_spaces`, `auto_indent`);
//!   `set_setting {"setting": name, "value": v}` sets those and the numeric
//!   `wrap_width`, `tab_size`.
//! - `toggle_comment {"block": bool}` comments with
//!   `ViewSettings::line_comment` (or `block_comment` as fallback / in block
//!   mode): line mode comments every non-blank touched line at the minimum
//!   indentation of those lines, or uncomments when all of them are already
//!   commented; block mode wraps/unwraps each selection (or its line).
//! - `move_to {"to": "brackets"}` jumps to the match of the bracket next
//!   to the caret, or to the opening bracket of the innermost enclosing pair;
//!   [`matching_bracket`] exposes the pair for highlighting
//!   ([`matching_bracket_bounded`] scans only a window around the caret).
//!   `expand_selection {"to": "brackets"}` selects the contents of the
//!   nearest enclosing pair, then the pair including its brackets, then
//!   keeps stepping outward; `{"to": "indentation"}` selects the
//!   surrounding lines with the same or deeper indentation (blank lines do
//!   not end the block); `{"to": "scope"}` is an error until syntax
//!   scopes exist.
//! - Indentation rules: with `auto_indent`, `insert "\n"` adds one level
//!   when the line up to the caret matches `increase_indent_pattern`; typing
//!   a single char that makes the line up to the caret match
//!   `decrease_indent_pattern` dedents the line one level. Both patterns are
//!   `regex`-crate patterns, matched up to the caret, and inert when `None`.
//! - Folding (`fold`, `unfold`, `unfold_all`, `fold_by_level {"level": n}`,
//!   `toggle_fold {"line": n}`): see the [`folds`] module. Folds map through
//!   edits and editing inside a fold unfolds it. Caret motion treats a fold as
//!   one step (left/right jump over it, up/down move by displayed lines) and a
//!   selection that ends up strictly inside a fold unfolds it, except right
//!   after a fold command (which moves such carets to the fold start).
//! - `transpose` swaps the two characters around each caret (at the buffer
//!   end the last two; nothing at the start or across a newline), or rotates
//!   the texts of two or more selections.

#![warn(missing_docs)]

mod brackets;
mod clock;
mod close_tag;
mod commands;
mod comment;
mod fields;
mod fold_commands;
pub mod folds;
mod indent_rules;
mod line_commands;
mod motion;
mod plugin_edit;
pub mod testing;
pub mod transform;
mod transpose;
mod wrap;

#[cfg(test)]
mod fields_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod wrap_tests;

use std::fmt;

use hl_buffer::Buffer;
use hl_selection::Selection;
use hl_text::{Change, Region};
use hl_undo::UndoHistory;

pub use brackets::{matching_bracket, matching_bracket_bounded};
pub use clock::{Clock, ManualClock, MonotonicClock};
pub use folds::{DisplayLine, FoldIndex, Folds, GAP_CHAR, Gap, MARKER_CHAR, Piece};
pub use motion::{Class, class_of, is_word_at, visual_col, word_at};
pub use wrap::{MonospaceLayout, WrapLayout};

/// Which white space is drawn as marks (`draw_white_space`): a dot for a
/// space, a dash for a tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct WhiteSpace {
    /// `"all"`: every space and tab.
    pub all: bool,
    /// `"leading"`: white space before the first other character of a line.
    pub leading: bool,
    /// `"trailing"`: white space after the last other character of a line.
    pub trailing: bool,
    /// `"isolated"`: a single space between two other characters.
    pub isolated: bool,
    /// `"selection"`: white space under the selection.
    pub selection: bool,
    /// `"selection_none"`: the `all` / `leading` / `trailing` / `isolated` marks skip the
    /// selection.
    pub except_selection: bool,
}

impl WhiteSpace {
    /// Parses the `draw_white_space` words; `"none"` and unknown words
    /// draw nothing.
    pub fn from_words<'a>(words: impl IntoIterator<Item = &'a str>) -> Self {
        let mut w = Self::default();
        for word in words {
            match word {
                "all" => w.all = true,
                "leading" => w.leading = true,
                "trailing" => w.trailing = true,
                "isolated" => w.isolated = true,
                "selection" => w.selection = true,
                "selection_none" => w.except_selection = true,
                _ => {}
            }
        }
        w
    }

    /// Whether anything is drawn at all.
    pub fn any(&self) -> bool {
        self.all || self.leading || self.trailing || self.isolated || self.selection
    }
}

/// Per-view editing settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ViewSettings {
    /// `draw_white_space`.
    pub draw_white_space: WhiteSpace,
    /// Width of a tab stop in columns.
    pub tab_size: usize,
    /// Insert spaces instead of tab characters when indenting or typing Tab.
    pub translate_tabs_to_spaces: bool,
    /// Copy the current line's indentation when inserting a newline.
    pub auto_indent: bool,
    /// Characters that separate words (whitespace always does).
    pub word_separators: String,
    /// Number of visible lines (visual rows when wrapping), used by page
    /// moves.
    pub viewport_lines: usize,
    /// Soft-wrap long lines at the window edge (or at `wrap_width`). The
    /// view itself only stores the flag; the GUI wraps, and vertical and
    /// line-end motion follow the wrapped rows when a
    /// [`WrapLayout`] is supplied (see [`View::run_command_with_layout`]).
    pub word_wrap: bool,
    /// Column to wrap at when `word_wrap` is on; `0` wraps at the window
    /// width.
    pub wrap_width: usize,
    /// Line comment token (e.g. `"// "`, including any trailing space) used
    /// by `toggle_comment`. Filled from syntax metadata by the app; `None`
    /// until then, in which case line commenting falls back to block
    /// comments (or does nothing when those are unset too).
    pub line_comment: Option<String>,
    /// Block comment tokens `(open, close)` (e.g. `("/*", "*/")`) used by
    /// `toggle_comment {"block": true}` and as the line-mode fallback.
    pub block_comment: Option<(String, String)>,
    /// Regex (syntax of the `regex` crate, like tmPreferences
    /// `increaseIndentPattern`) matched against the current line up to the
    /// caret when `insert "\n"` runs with `auto_indent` on; a match adds one
    /// indent level to the new line. An invalid pattern never matches.
    pub increase_indent_pattern: Option<String>,
    /// Regex (tmPreferences `decreaseIndentPattern`) matched against the
    /// current line up to the caret after a single character was inserted; a
    /// match dedents that line by one level. An invalid pattern never
    /// matches.
    pub decrease_indent_pattern: Option<String>,
    /// Scale scope-driven font sizes (colour-scheme `font_size` rules) in
    /// the editor. When false, every line stays at the view's font size.
    pub dynamic_font_sizing: bool,
}

impl Default for ViewSettings {
    fn default() -> Self {
        Self {
            draw_white_space: WhiteSpace {
                selection: true,
                ..WhiteSpace::default()
            },
            tab_size: 4,
            translate_tabs_to_spaces: false,
            auto_indent: true,
            word_separators: "./\\()\"'-:,.;<>~!@#$%^&*|+=[]{}`~?".to_string(),
            viewport_lines: 40,
            word_wrap: false,
            wrap_width: 0,
            line_comment: None,
            block_comment: None,
            increase_indent_pattern: None,
            decrease_indent_pattern: None,
            dynamic_font_sizing: true,
        }
    }
}

/// Every command name [`View::run_command`] understands (never
/// [`CommandResult::Unknown`]), for registering them in a command registry.
pub const COMMAND_NAMES: &[&str] = &[
    "insert",
    "append",
    "left_delete",
    "right_delete",
    "delete_word",
    "delete_line",
    "move",
    "move_to",
    "toggle_setting",
    "set_setting",
    "select_all",
    "single_selection",
    "split_selection_into_lines",
    "select_lines",
    "expand_selection",
    "find_under_expand",
    "find_under_expand_skip",
    "undo",
    "redo",
    "soft_undo",
    "soft_redo",
    "copy",
    "cut",
    "paste",
    "indent",
    "unindent",
    "duplicate_line",
    "swap_line_up",
    "swap_line_down",
    "join_lines",
    "upper_case",
    "lower_case",
    "title_case",
    "swap_case",
    "permute_lines",
    "permute_selection",
    "trim_trailing_white_space",
    "wrap_lines",
    "insert_line_after",
    "insert_line_before",
    "sort_lines",
    "close_tag",
    "insert_snippet",
    "next_field",
    "prev_field",
    "clear_fields",
    "commit_completion",
    "toggle_comment",
    "transpose",
    "fold",
    "unfold",
    "unfold_all",
    "fold_by_level",
    "toggle_fold",
    "reindent",
];

/// Outcome of [`View::run_command`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommandResult {
    /// The command ran.
    Handled,
    /// The command ran and produced text for the clipboard (`copy`, `cut`).
    Clipboard(String),
    /// No command with that name exists.
    Unknown,
    /// The command exists but its arguments were invalid.
    Error(String),
}

/// State remembered between `find_under_expand` calls.
#[derive(Clone, Debug)]
pub(crate) struct FindState {
    pub(crate) regions: Vec<Region>,
    pub(crate) whole_word: bool,
}

/// Maps an `insert_snippet` `name` to snippet contents.
pub type SnippetResolver = Box<dyn Fn(&str) -> Option<String> + Send>;

/// A buffer with selection, undo history and settings. See the
/// [crate docs](crate).
pub struct View {
    pub(crate) buffer: Buffer,
    pub(crate) selection: Selection,
    /// The selection was set to nothing: `selection` is only a stand-in.
    pub(crate) no_selection: bool,
    pub(crate) history: UndoHistory,
    pub(crate) settings: ViewSettings,
    pub(crate) clock: Box<dyn Clock>,
    pub(crate) taken: u64,
    pub(crate) line_clip: Option<String>,
    pub(crate) find_state: Option<FindState>,
    pub(crate) snippet: Option<fields::Session>,
    pub(crate) file_path: Option<String>,
    pub(crate) snippet_resolver: Option<SnippetResolver>,
    pub(crate) folds: Folds,
    pub(crate) folds_seen: u64,
    /// Inline gaps (inline phantoms' space), sorted; set by the app before
    /// layout, see [`View::set_inline_gaps`].
    pub(crate) inline_gaps: Vec<Gap>,
    /// Overwrite mode: typing a character replaces the one after the caret.
    pub(crate) overwrite: bool,
}

impl fmt::Debug for View {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("View")
            .field("len", &self.buffer.len())
            .field("selection", &self.selection)
            .field("settings", &self.settings)
            .finish_non_exhaustive()
    }
}

impl Default for View {
    fn default() -> Self {
        Self::new()
    }
}

impl View {
    /// Whether typing overwrites the character after the caret.
    pub fn overwrite(&self) -> bool {
        self.overwrite
    }

    /// Turns overwrite mode on or off (`toggle_overwrite`).
    pub fn set_overwrite(&mut self, on: bool) {
        self.overwrite = on;
    }

    /// An empty view with the cursor at 0.
    pub fn new() -> Self {
        Self::with_text("")
    }

    /// A view over `text` (line endings normalised to `\n`), cursor at 0,
    /// not dirty, with an empty undo history.
    pub fn with_text(text: &str) -> Self {
        Self::with_buffer(Buffer::from_str(text))
    }

    /// A view of `buffer` (e.g. as loaded from a file), caret at the start.
    pub fn with_buffer(buffer: Buffer) -> Self {
        let mut selection = Selection::new();
        selection.set_single(Region::point(0));
        let taken = buffer.change_count();
        Self {
            buffer,
            selection,
            no_selection: false,
            history: UndoHistory::new(),
            settings: ViewSettings::default(),
            clock: Box::new(MonotonicClock::new()),
            taken,
            line_clip: None,
            find_state: None,
            snippet: None,
            file_path: None,
            snippet_resolver: None,
            folds: Folds::new(),
            folds_seen: taken,
            inline_gaps: Vec::new(),
            overwrite: false,
        }
    }

    /// Replace the clock used to timestamp undo transactions.
    pub fn set_clock(&mut self, clock: Box<dyn Clock>) {
        self.clock = clock;
    }

    /// The text buffer.
    pub fn buffer(&self) -> &Buffer {
        &self.buffer
    }

    /// The current selection.
    pub fn selection(&self) -> &Selection {
        &self.selection
    }

    /// The undo history (read-only).
    pub fn history(&self) -> &UndoHistory {
        &self.history
    }

    /// Forgets the undo and redo history (`View.clear_undo_stack`). The text,
    /// the selection and whether the buffer is dirty are unchanged.
    pub fn clear_undo(&mut self) {
        let dirty = self.history.is_dirty();
        self.history.clear();
        if dirty {
            self.history.mark_unsaved();
        }
    }

    /// Marks the buffer as having unsaved changes (a copy of a dirty view).
    pub fn mark_unsaved(&mut self) {
        self.history.mark_unsaved();
    }

    /// Caps the undo history at `max` edit steps (`None`: unlimited,
    /// `Some(0)`: no undo), dropping the oldest steps now.
    pub fn set_undo_limit(&mut self, max: Option<usize>) {
        self.history.set_max_transactions(max);
    }

    /// The view settings.
    pub fn settings(&self) -> &ViewSettings {
        &self.settings
    }

    /// Mutable view settings.
    pub fn settings_mut(&mut self) -> &mut ViewSettings {
        &mut self.settings
    }

    /// True if the text differs from the last [`mark_saved`](Self::mark_saved)
    /// state (a fresh view counts as saved).
    pub fn is_dirty(&self) -> bool {
        self.history.is_dirty()
    }

    /// Declare the current text as saved.
    pub fn mark_saved(&mut self) {
        self.history.mark_saved();
    }

    /// Replace the selection (regions are clamped to the buffer; an empty
    /// selection becomes a cursor at 0). Xpos memories are kept as given.
    pub fn set_selection(&mut self, selection: Selection) {
        let items: Vec<_> = selection
            .regions()
            .iter()
            .map(|s| (s.region, s.xpos))
            .collect();
        self.sync_folds();
        let none = items.is_empty();
        self.set_regions(items);
        self.no_selection = none;
        self.unfold_selection_hits();
    }

    /// Whether the selection was last set to nothing (a plugin's
    /// `view.sel().clear()`). [`selection`](Self::selection) always has a
    /// region, so it holds a caret at the start of the buffer then.
    pub fn has_no_selection(&self) -> bool {
        self.no_selection
    }

    /// The line of the last selection's caret, for scrolling into view.
    pub fn caret_line(&self) -> usize {
        let caret = self.selection.last().map_or(0, |r| r.b);
        self.buffer.line_of(caret)
    }

    /// Edits made since the previous call to this method (or since creation).
    /// See the [crate docs](crate) for the change feed.
    pub fn take_changes(&mut self) -> Vec<Change> {
        let changes = self.buffer.changes_since(self.taken).to_vec();
        self.taken = self.buffer.change_count();
        changes
    }
}

#[cfg(test)]
mod fold_tests;
