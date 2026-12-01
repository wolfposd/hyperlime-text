//! The display list the app hands to the renderer each frame.

use hl_style::{StyledSpan, ViewColors};

/// Font selection for a text view.
#[derive(Clone, Debug, PartialEq)]
pub struct FontConfig {
    /// Font family name. `None` selects the platform default monospace font
    /// ("SF Mono" or "Menlo" on macOS when installed, otherwise the generic
    /// monospace family).
    pub family: Option<String>,
    /// Font size in logical points (one point is one logical pixel, matching
    /// Sublime Text's `font_size`). Multiplied by the frame scale factor.
    pub size_pt: f32,
    /// Line height as a multiple of the font size (for example `1.3`).
    pub line_height: f32,
}

impl Default for FontConfig {
    fn default() -> Self {
        Self {
            family: None,
            size_pt: 13.0,
            line_height: 1.35,
        }
    }
}

/// The fold arrow of a gutter row.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FoldButton {
    /// No arrow.
    #[default]
    None,
    /// A foldable, currently open block: a down arrow, shown while the
    /// pointer is over the gutter ([`TextViewFrame::fold_hover`]).
    Open,
    /// A folded block: a right arrow, always shown.
    Folded,
}

/// One visible row of a buffer line and everything drawn on it.
///
/// Without word wrap a `FrameLine` is a whole buffer line (`row_start == 0`,
/// `first_row` and `last_row` both true). With word wrap a buffer line is
/// split into several rows, each its own `FrameLine` sharing `number`.
///
/// All column values (`spans`, `selections`, `carets`, and the `col` arguments
/// of the renderer's geometry queries) are **character** offsets from the
/// start of the *buffer line*, not of the row; the renderer clips them to
/// `row_start..row_start + text.chars().count()`.
#[derive(Clone, Debug, PartialEq)]
pub struct FrameLine {
    /// Zero-based buffer line number (shown one-based in the gutter).
    pub number: usize,
    /// The text of this row, without the trailing newline. Tabs are expanded
    /// to the next multiple of four spaces (counted from the start of the
    /// row's text).
    pub text: String,
    /// Char offset in the buffer line at which this row's `text` starts.
    pub row_start: usize,
    /// True for the first row of its buffer line: only these get a line
    /// number in the gutter.
    pub first_row: bool,
    /// True for the last row of its buffer line. A caret at the very end of
    /// a non-last row is ambiguous (it is also the start of the next row), so
    /// hit-testing never returns it, and the end-of-line selection tail is
    /// only drawn on the last row.
    pub last_row: bool,
    /// Horizontal indentation of this row in physical pixels (continuation
    /// rows are indented to the line's leading whitespace).
    pub indent_px: f32,
    /// Styled runs in line columns, sorted by `start`, non-overlapping. Gaps
    /// use the default foreground. Ranges outside the row are clipped.
    pub spans: Vec<StyledSpan>,
    /// Selected character ranges `(start, end)` (half-open, line columns).
    pub selections: Vec<(usize, usize)>,
    /// Caret positions (line columns) drawn on this row.
    pub carets: Vec<usize>,
    /// Character ranges `(start, end)` (half-open, line columns) drawn with a
    /// thick underline in the text's foreground colour: the selected clause
    /// of IME composition text. Clipped to the row like `spans`.
    pub thick_underlines: Vec<(usize, usize)>,
    /// Character ranges `(start, end)` (half-open, line columns) drawn as a
    /// 1px outline box in the foreground colour at low alpha: matches of the
    /// find panel's pattern (`highlight_matches`). Clipped to the row like
    /// `spans`; empty by default.
    pub outlines: Vec<(usize, usize)>,
    /// Draw the `line_highlight` background behind this row.
    pub highlighted: bool,
    /// The selection continues past the end of this line (the newline is
    /// selected); draws a one-cell tail after the last character of the
    /// line's last row.
    pub selection_eol: bool,
    /// Columns (same coordinates as `spans`) of fold marker characters:
    /// each is one char of `text` drawn inside a rounded box. Empty without
    /// folds.
    pub fold_markers: Vec<usize>,
    /// The gutter fold arrow of this row (only meaningful on the first row
    /// of a buffer line and with [`TextViewFrame::fold_buttons`]).
    pub fold_button: FoldButton,
}

impl FrameLine {
    /// A plain, unstyled, unwrapped line with no selections or carets.
    pub fn plain(number: usize, text: impl Into<String>) -> Self {
        Self {
            number,
            text: text.into(),
            row_start: 0,
            first_row: true,
            last_row: true,
            indent_px: 0.0,
            spans: Vec::new(),
            selections: Vec::new(),
            carets: Vec::new(),
            thick_underlines: Vec::new(),
            outlines: Vec::new(),
            highlighted: false,
            selection_eol: false,
            fold_markers: Vec::new(),
            fold_button: FoldButton::None,
        }
    }

    /// Number of characters in this row's text.
    pub fn row_len(&self) -> usize {
        self.text.chars().count()
    }
}

/// Everything needed to draw one text view for one frame.
///
/// All sizes are **physical pixels** unless stated otherwise; the origin is
/// the top-left of the view.
#[derive(Clone, Debug, PartialEq)]
pub struct TextViewFrame {
    /// View size in physical pixels.
    pub size_px: (u32, u32),
    /// Device pixel ratio; logical sizes (font size, paddings, caret width)
    /// are multiplied by it.
    pub scale_factor: f32,
    /// View colours.
    pub colors: ViewColors,
    /// Font selection.
    pub font: FontConfig,
    /// `(horizontal, vertical)` scroll in physical pixels. `vertical` is the
    /// number of pixels the *first* line in `lines` is scrolled up past the
    /// top edge (so `0 <= vertical < line height`); horizontal shifts the
    /// text (not the gutter) left.
    pub scroll_px: (f32, f32),
    /// Show line numbers.
    pub gutter: bool,
    /// Minimum number of digits reserved in the gutter (0 uses the default of
    /// three). Word-wrapped layouts set this from the buffer's line count so
    /// the text width does not change while scrolling.
    pub gutter_min_digits: usize,
    /// The visible rows, top to bottom.
    pub lines: Vec<FrameLine>,
    /// Reserve a narrow fold column in the gutter and draw the
    /// [`FrameLine::fold_button`] arrows in it.
    pub fold_buttons: bool,
    /// The pointer is over the gutter: [`FoldButton::Open`] arrows show.
    pub fold_hover: bool,
    /// A minimap drawn at the right edge of the view, or `None`. The text
    /// area then ends where the minimap begins.
    pub minimap: Option<MinimapFrame>,
}

/// One buffer (display) line of the minimap: coloured runs in columns.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MinimapRow {
    /// `(start_col, end_col, colour)` runs (half-open, char columns of the
    /// line, sorted). Whitespace is left out by the producer.
    pub runs: Vec<(u32, u32, hl_style::Rgba)>,
}

/// The minimap: tiny coloured blocks per line plus the viewport box. All
/// sizes are physical pixels. Lines are not shaped: each run is a rectangle.
///
/// The minimap shows buffer lines (not wrapped rows); the producer decides
/// which lines are visible and how the minimap scrolls (see
/// `hyperlime::minimap`).
#[derive(Clone, Debug, PartialEq)]
pub struct MinimapFrame {
    /// Width of the minimap column (at the right edge of the view).
    pub width_px: f32,
    /// Width of one character column.
    pub char_px: f32,
    /// Vertical pitch of one line.
    pub row_px: f32,
    /// Y (view coordinates) of the top of `rows[0]` (may be negative).
    pub top_px: f32,
    /// The visible lines, top to bottom.
    pub rows: Vec<MinimapRow>,
    /// `(top, height)` of the viewport box in view coordinates.
    pub viewport: (f32, f32),
    /// Fill of the minimap column (drawn over the editor background).
    pub background: Option<hl_style::Rgba>,
    /// Fill of the viewport box.
    pub viewport_fill: hl_style::Rgba,
    /// Outline of the viewport box.
    pub viewport_border: hl_style::Rgba,
    /// Alpha applied to run colours (0-255).
    pub run_alpha: u8,
}
