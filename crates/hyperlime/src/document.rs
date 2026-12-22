//! A document: view, highlighter, path, file format, syntax and the
//! decorations plugins put on it (`view.set_status` / `view.add_regions`).

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use hl_buffer::Buffer;
use hl_buffer::io::{self as bio, FileFormat};
use hl_style::ViewColors;
use hl_syntax::{ColorScheme, SyntaxId, Syntaxes};
use hl_text::{Change, Region};
use hl_view::{CommandResult, View};
use serde_json::Value;

use crate::frame::{self, Metrics, Preedit, Viewport, region_flags};
use crate::highlight_worker::{Highlights, LineEdit};
use crate::minimap;
use crate::wrap::{self, RendererLayout};
use hl_render::{FontConfig, TextViewFrame};

/// A `view.add_regions` set stored on the document. The regions are mapped
/// forward lazily through edits (see [`Document::plugin_decos`]).
#[derive(Clone, Debug)]
pub struct PluginRegions {
    /// The regions as last mapped.
    pub regions: Vec<Region>,
    /// The buffer change count `regions` refer to.
    pub change_count: u64,
    /// The scope whose foreground colours the regions.
    pub scope: String,
    /// The gutter icon name (`""` for none).
    pub icon: String,
    /// The `sublime.DRAW_*` flags (see [`frame::region_flags`]).
    pub flags: u32,
    /// `annotations`: one minihtml string per region, drawn right-aligned at
    /// the end of the region's last line (see [`Document::annotation_boxes`]).
    pub annotations: Vec<String>,
    /// `annotation_color`: the annotations' left border colour (`""` = none).
    pub annotation_color: String,
    /// The `callback` token for annotation link clicks `on_navigate(href)`.
    pub navigate_token: Option<u64>,
    /// The `callback` token for `on_close` (fires when the set is replaced or
    /// erased).
    pub close_token: Option<u64>,
}

/// A `view.add_phantom` phantom stored on the document.
#[derive(Clone, Debug)]
pub struct PluginPhantom {
    /// The id the editor assigned (`view.add_phantom`'s result).
    pub id: u64,
    /// The anchor region (mapped through edits like plugin regions).
    pub region: Region,
    /// The minihtml content.
    pub content: String,
    /// The `sublime.LAYOUT_*` value (see [`crate::phantoms`]).
    pub layout: u32,
    /// The `callback` token for `on_navigate(href)`, if any.
    pub navigate_token: Option<u64>,
}

/// A keyed set of phantoms (`view.add_phantom(key, ...)`), mapped forward
/// lazily through edits like [`PluginRegions`].
#[derive(Clone, Debug)]
pub struct PluginPhantomSet {
    /// The phantoms, in insertion order.
    pub phantoms: Vec<PluginPhantom>,
    /// The buffer change count the regions refer to.
    pub change_count: u64,
}

/// A rendered minihtml box (phantom content or annotation), cached per
/// anchor id / region key so a repaint does not re-render unchanged content.
struct CachedBox {
    content: String,
    width_bits: u32,
    font_bits: u32,
    scale_bits: u32,
    layout: std::rc::Rc<hl_minihtml::Layout>,
}

/// One phantom box to draw: its anchor and rendered layout (see
/// [`Document::phantom_boxes`]).
pub struct PhantomBox {
    /// The phantom id.
    pub id: u64,
    /// The placement input for [`crate::phantoms::phantom_rects`].
    pub place: crate::phantoms::PhantomPlace,
    /// The rendered content.
    pub layout: std::rc::Rc<hl_minihtml::Layout>,
}

/// One region annotation to draw: the `add_regions` key, the region index,
/// the buffer line of the region's last line, the rendered minihtml and the
/// border colour (see [`Document::annotation_boxes`]).
pub struct AnnotationBox {
    /// The `add_regions` key.
    pub key: String,
    /// The index into the set's `regions` / `annotations`.
    pub index: usize,
    /// The buffer line (display start) of the region's last line.
    pub line: usize,
    /// The rendered content.
    pub layout: std::rc::Rc<hl_minihtml::Layout>,
    /// The `annotation_color` border, parsed.
    pub border: Option<hl_style::Rgba>,
}

/// A plugin's `view.show_popup` state on the document, drawn by the window
/// as a floating box (see `crate::html_popup`).
#[derive(Clone, Debug)]
pub struct PluginPopup {
    /// The minihtml content.
    pub content: String,
    /// `sublime.PopupFlags` bits (values from `plugin_host/sublime.py`).
    pub flags: u32,
    /// The text point to anchor at, or `-1` for the caret.
    pub location: i64,
    /// Maximum width in DIPs.
    pub max_width: f32,
    /// Maximum height in DIPs.
    pub max_height: f32,
    /// The `callback` token for `on_navigate(href)`, if any.
    pub navigate_token: Option<u64>,
    /// A built-in link action for popups Hyperlime itself shows (no plugin
    /// `on_navigate` token): a click on a link with href `.0` copies `.1`
    /// to the clipboard (the `show_scope_name` popup's "Copy").
    pub copy_link: Option<(String, String)>,
    /// The `callback` token for `on_hide()`, if any (fires once, on hide).
    pub hide_token: Option<u64>,
    /// The selection when the popup was shown (hide on change unless
    /// `KEEP_ON_SELECTION_MODIFIED`).
    pub sel_at_show: Vec<(usize, usize)>,
    /// Bumped on every `update_popup`, so the window re-renders the content.
    pub version: u64,
}

/// What a document needs to measure wrapped rows while running a command:
/// the text metrics plus the geometry of the window showing it. Set by the
/// window before dispatching commands (see [`Document::set_layout_env`]).
#[derive(Clone)]
pub struct LayoutEnv {
    /// Text measurement (the window's renderer).
    pub metrics: Rc<RefCell<dyn Metrics>>,
    /// UI text measurement (the same renderer, as a `TextMeasure`), for
    /// minihtml (phantoms, annotations, popups).
    pub text: Option<Rc<RefCell<dyn hl_ui::TextMeasure>>>,
    /// Font in use.
    pub font: FontConfig,
    /// View size in physical pixels.
    pub size_px: (u32, u32),
    /// Device pixel ratio.
    pub scale: f32,
}

impl std::fmt::Debug for LayoutEnv {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LayoutEnv")
            .field("size_px", &self.size_px)
            .field("scale", &self.scale)
            .finish_non_exhaustive()
    }
}

/// An open document.
pub struct Document {
    view: View,
    /// Background highlighter; see [`crate::highlight_worker`].
    pub(crate) highlights: Highlights,
    pub(crate) syntax: SyntaxId,
    pub(crate) syntaxes: Arc<Syntaxes>,
    scheme: ColorScheme,
    path: Option<PathBuf>,
    format: FileFormat,
    /// Line count at the last highlighter sync.
    hl_lines: usize,
    /// Scroll anchor while word wrap is on (see [`wrap`]).
    wrap_anchor: Option<wrap::Anchor>,
    /// IME composition text drawn inline at the carets (never in the buffer).
    preedit: Option<Preedit>,
    /// Layered settings of this view (see [`crate::session`]).
    settings: Option<hl_settings::ViewSettings>,
    /// Geometry for wrap-aware commands (window only).
    layout_env: Option<LayoutEnv>,
    /// `highlight_line`: tint the lines holding carets.
    highlight_line: bool,
    /// Pattern whose matches are outlined (find panel with highlight_matches).
    match_outline: Option<(String, hl_search::FindOptions)>,
    /// `scroll_past_end`: the last line may scroll to the middle.
    scroll_past_end: bool,
    /// `view.set_read_only`: editing commands and plugin edits are refused.
    read_only: bool,
    /// The gutter is drawn: the `gutter` and `line_numbers` settings.
    show_gutter: bool,
    /// Display name of a scratch document (Find Results); no save prompts.
    scratch_name: Option<String>,
    /// The minihtml source and a change counter when this document is an
    /// HTML sheet (`window.new_html_sheet`): a read-only tab whose content
    /// area renders the markup instead of text.
    html_sheet: Option<(String, u64)>,
    /// An image sheet (an image file opened in a tab): the file is shown
    /// instead of text; the buffer stays empty and is never saved.
    image_sheet: bool,
    /// Snippets and completions (see [`crate::language`]).
    pub(crate) library: Option<crate::language::LibraryHandle>,
    /// `match_brackets`: outline the bracket pair around the caret.
    pub(crate) match_brackets: bool,
    /// `fold_buttons`: fold arrows in the gutter.
    fold_buttons: bool,
    /// The pointer is over the gutter (open-fold arrows show).
    fold_hover: bool,
    /// `show_minimap` from the settings.
    minimap_setting: bool,
    /// The window's `toggle_minimap` state (overrides the setting).
    minimap_override: Option<bool>,
    /// Layout of the minimap in the last frame (for clicks).
    minimap_layout: Option<minimap::Layout>,
    /// The last frame's scroll bar (for clicks and drags), if shown.
    scrollbar: Option<Scrollbar>,
    /// The text area's horizontal extent in the last layout: `(left,
    /// right, max scroll x)` (`None`: word wrap, nothing to scroll).
    hspan: Option<(f32, f32, f32)>,
    /// The last frame's horizontal scroll bar and scroll, if shown.
    hscrollbar: Option<(hl_ui::scrollbar::Bar, f32)>,
    /// `view.set_status` entries, shown in the status bar sorted by key.
    plugin_statuses: BTreeMap<String, String>,
    /// `view.add_regions` sets by key, mapped forward lazily.
    plugin_regions: BTreeMap<String, PluginRegions>,
    /// `view.add_phantom` sets by key, mapped forward lazily.
    plugin_phantoms: BTreeMap<String, PluginPhantomSet>,
    /// The next phantom id (`view.add_phantom`'s result).
    next_phantom_id: u64,
    /// Bumped on every phantom change (a re-render trigger for the window).
    phantom_version: u64,
    /// Rendered phantom boxes by phantom id (see [`Document::phantom_boxes`]).
    phantom_cache: RefCell<BTreeMap<u64, CachedBox>>,
    /// Rendered annotation boxes by `(region key, index)`.
    annotation_cache: RefCell<BTreeMap<(String, usize), CachedBox>>,
    /// The phantom extras of the last layout (computed with the text area
    /// width, so the frame and the geometry agree).
    last_phantom_extras: crate::phantoms::PhantomExtras,
    /// The git diff base of the file (see [`crate::git`]), if it has one.
    diff_base: Option<std::sync::Arc<String>>,
    /// The gutter marks for `(change count, base)`.
    diff_cache: Option<(u64, usize, DiffMarks)>,
    /// `(buffer line, font scale)` of the lines the last built frame scaled
    /// (scope `font_size` rules); sparse. Fed back into the extras so the
    /// scroll math uses the real row heights.
    last_scaled_lines: Vec<(usize, f32)>,
    /// `view.set_name` override, shown in the tab before the file name.
    view_name: Option<String>,
    /// The plugin popup (`view.show_popup`), if visible.
    plugin_popup: Option<PluginPopup>,
}

impl std::fmt::Debug for Document {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Document")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

/// A document's git gutter marks: `(line, mark)`, sorted by line.
pub type DiffMarks = std::rc::Rc<Vec<(usize, crate::git::DiffMark)>>;

/// Lines `detect_indentation` looks at.
const DETECT_INDENT_LINES: usize = 1000;
impl Document {
    /// An empty untitled document.
    pub fn untitled(syntaxes: Arc<Syntaxes>, scheme: ColorScheme) -> Self {
        Self::from_parts(syntaxes, scheme, None, Buffer::new(), FileFormat::default())
    }

    /// Open `path`. A missing file gives an empty buffer that saves to
    /// `path`; other I/O errors are returned.
    pub fn open(path: &Path, syntaxes: Arc<Syntaxes>, scheme: ColorScheme) -> io::Result<Self> {
        match bio::load_file(path, bio::default_fallback()) {
            // The loaded buffer as it is: copying it into a string and a
            // new rope left the first rope's freed chunks resident.
            Ok((buffer, format)) => Ok(Self::from_parts(
                syntaxes,
                scheme,
                Some(path.to_path_buf()),
                buffer,
                format,
            )),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Self::from_parts(
                syntaxes,
                scheme,
                Some(path.to_path_buf()),
                Buffer::new(),
                FileFormat::default(),
            )),
            Err(e) => Err(e),
        }
    }

    /// Like [`open`](Self::open) with this document's syntaxes and colour
    /// scheme; an image file (see [`is_image_path`]) opens as an image
    /// sheet.
    pub fn open_like(&self, path: &Path) -> io::Result<Self> {
        if is_image_path(path) {
            if !path.is_file() {
                return Err(io::Error::new(io::ErrorKind::NotFound, "no such file"));
            }
            return Ok(Self::image_sheet(
                self.syntaxes.clone(),
                self.scheme.clone(),
                path,
            ));
        }
        Self::open(path, self.syntaxes.clone(), self.scheme.clone())
    }

    /// A second view of this document (`clone_file`): the same text, path,
    /// format, syntax, selection and unsaved state, with its own undo
    /// history and scroll. The session keeps the two texts equal (see
    /// `session/clones.rs`). `None` for sheets that have no text to share.
    pub fn duplicate(&self) -> Option<Self> {
        if self.is_scratch() || self.is_html_sheet() || self.is_image_sheet() {
            return None;
        }
        let buffer = Buffer::from_str(&self.view.buffer().text());
        let mut d = Self::from_parts(
            self.syntaxes.clone(),
            self.scheme.clone(),
            self.path.clone(),
            buffer,
            self.format,
        );
        d.set_syntax_id(self.syntax);
        d.view.set_selection(self.view.selection().clone());
        if self.view.is_dirty() {
            d.view.mark_unsaved();
        }
        Some(d)
    }

    fn from_parts(
        syntaxes: Arc<Syntaxes>,
        scheme: ColorScheme,
        path: Option<PathBuf>,
        buffer: Buffer,
        format: FileFormat,
    ) -> Self {
        let first = buffer.substr(buffer.full_line_region(0));
        let id = detect_syntax(&syntaxes, path.as_deref(), &first);
        let view = View::with_buffer(buffer);
        let highlights = Highlights::new(&syntaxes, id, &scheme, view.buffer().snapshot());
        let hl_lines = view.buffer().line_count();
        let mut d = Self {
            view,
            highlights,
            syntax: id,
            syntaxes,
            scheme,
            path,
            format,
            hl_lines,
            wrap_anchor: None,
            preedit: None,
            settings: None,
            layout_env: None,
            highlight_line: true,
            match_outline: None,
            scroll_past_end: true,
            read_only: false,
            show_gutter: true,
            scratch_name: None,
            html_sheet: None,
            image_sheet: false,
            fold_buttons: true,
            fold_hover: false,
            minimap_setting: true,
            minimap_override: None,
            minimap_layout: None,
            scrollbar: None,
            hspan: None,
            hscrollbar: None,
            plugin_statuses: BTreeMap::new(),
            plugin_regions: BTreeMap::new(),
            plugin_phantoms: BTreeMap::new(),
            next_phantom_id: 0,
            phantom_version: 0,
            phantom_cache: RefCell::new(BTreeMap::new()),
            annotation_cache: RefCell::new(BTreeMap::new()),
            last_phantom_extras: crate::phantoms::PhantomExtras::default(),
            diff_base: None,
            diff_cache: None,
            last_scaled_lines: Vec::new(),
            view_name: None,
            plugin_popup: None,
            library: None,
            match_brackets: true,
        };
        d.view
            .set_file_path(d.path.as_ref().map(|p| p.to_string_lossy().into_owned()));
        d.apply_language();
        d
    }

    /// A scratch document named `name` holding `text`: it is never "dirty"
    /// for close prompts (like Sublime's Find Results buffer).
    pub fn scratch(syntaxes: Arc<Syntaxes>, scheme: ColorScheme, name: &str, text: &str) -> Self {
        let mut d = Self::from_parts(
            syntaxes,
            scheme,
            None,
            Buffer::from_str(text),
            FileFormat::default(),
        );
        d.scratch_name = Some(name.to_string());
        d
    }

    /// An HTML sheet named `name` showing the minihtml `contents`: a
    /// read-only scratch document with an empty buffer.
    pub fn html_sheet(
        syntaxes: Arc<Syntaxes>,
        scheme: ColorScheme,
        name: &str,
        contents: &str,
    ) -> Self {
        let mut d = Self::scratch(syntaxes, scheme, name, "");
        d.read_only = true;
        d.html_sheet = Some((contents.to_owned(), 0));
        d
    }

    /// An image sheet showing the picture at `path`: a read-only document
    /// with an empty buffer and the file's path (so the tab is named after
    /// the file and found again by path).
    pub fn image_sheet(syntaxes: Arc<Syntaxes>, scheme: ColorScheme, path: &Path) -> Self {
        let mut d = Self::from_parts(
            syntaxes,
            scheme,
            Some(path.to_path_buf()),
            Buffer::from_str(""),
            FileFormat::default(),
        );
        d.view
            .set_file_path(Some(path.to_string_lossy().into_owned()));
        d.read_only = true;
        d.image_sheet = true;
        d
    }

    /// Whether this document is an image sheet.
    pub fn is_image_sheet(&self) -> bool {
        self.image_sheet
    }

    /// Whether this document is an HTML sheet.
    pub fn is_html_sheet(&self) -> bool {
        self.html_sheet.is_some()
    }

    /// The minihtml source and its change counter, for an HTML sheet.
    pub fn html_contents(&self) -> Option<(&str, u64)> {
        self.html_sheet.as_ref().map(|(c, v)| (c.as_str(), *v))
    }

    /// `HtmlSheet.set_contents`. False for a text document.
    pub fn set_html_contents(&mut self, contents: &str) -> bool {
        match &mut self.html_sheet {
            Some((c, v)) => {
                *c = contents.to_owned();
                *v += 1;
                true
            }
            None => false,
        }
    }

    /// True for scratch documents.
    pub fn is_scratch(&self) -> bool {
        self.scratch_name.is_some()
    }

    /// `view.set_scratch`: `Some(name)` marks the document scratch (no save
    /// prompts), `None` clears it.
    pub fn set_scratch_name(&mut self, name: Option<String>) {
        self.scratch_name = name;
    }

    /// True if closing needs a "save changes?" prompt.
    pub fn needs_save_prompt(&self) -> bool {
        self.view.is_dirty() && !self.is_scratch()
    }

    /// An untitled, empty, unmodified document (a new window's blank tab).
    pub fn is_pristine(&self) -> bool {
        self.path.is_none()
            && !self.is_scratch()
            && !self.view.is_dirty()
            && self.view.buffer().is_empty()
    }

    /// The file format (encoding, BOM, line endings).
    pub fn format(&self) -> &FileFormat {
        &self.format
    }

    /// Changes the format used by the next save (line endings, encoding,
    /// BOM). The buffer is untouched.
    pub fn set_format(&mut self, format: FileFormat) {
        self.format = format;
    }

    /// Adopts `path` as the document's path (a file renamed on disk).
    pub fn set_path(&mut self, path: PathBuf) {
        self.view
            .set_file_path(Some(path.to_string_lossy().into_owned()));
        self.path = Some(path);
    }

    /// Reads `path` decoded as `encoding` (a BOM of that encoding is
    /// dropped and remembered) into a new document with this one's syntaxes
    /// and colour scheme. Line endings are detected as for any file.
    pub fn reopen_with_encoding(
        &self,
        path: &Path,
        encoding: &'static encoding_rs::Encoding,
    ) -> io::Result<Self> {
        let bytes = fs::read(path)?;
        let bom = encoding_rs::Encoding::for_bom(&bytes).is_some_and(|(e, _)| e == encoding);
        let (text, _) = encoding.decode_with_bom_removal(&bytes);
        let line_ending = bio::LineEnding::detect(&text);
        let text = hl_buffer::normalize_newlines(&text);
        Ok(Self::from_parts(
            self.syntaxes.clone(),
            self.scheme.clone(),
            Some(path.to_path_buf()),
            Buffer::from_str(&text),
            FileFormat {
                encoding,
                bom,
                line_ending,
            },
        ))
    }

    /// Switches the syntax (Set Syntax): settings layer, highlighting and
    /// comment / indent metadata follow.
    pub fn set_syntax_id(&mut self, id: SyntaxId) {
        if id == self.syntax {
            return;
        }
        self.syntax = id;
        if let Some(st) = &self.settings {
            st.set_syntax(Some(self.syntaxes.name(id)));
        }
        self.highlights.reset(
            &self.syntaxes,
            id,
            &self.scheme,
            self.view.buffer().snapshot(),
        );
        self.hl_lines = self.view.buffer().line_count();
        self.apply_language();
        self.apply_settings();
    }

    /// Swaps in a rebuilt syntax registry (a package was installed or
    /// removed during the session): re-resolves this view's syntax by name
    /// (falling back to detection) and re-highlights with the new set.
    pub fn replace_syntaxes(&mut self, syntaxes: Arc<Syntaxes>) {
        if Arc::ptr_eq(&self.syntaxes, &syntaxes) {
            return;
        }
        let name = self.syntaxes.name(self.syntax).to_owned();
        self.syntaxes = syntaxes;
        let id = self.syntaxes.by_name(&name).unwrap_or_else(|| {
            let line = self.view.buffer().line_region(0);
            let text = self.view.buffer().substr(line);
            detect_syntax(&self.syntaxes, self.path.as_deref(), &text)
        });
        self.syntax = id;
        if let Some(st) = &self.settings {
            st.set_syntax(Some(self.syntaxes.name(id)));
        }
        self.highlights.reset(
            &self.syntaxes,
            id,
            &self.scheme,
            self.view.buffer().snapshot(),
        );
        self.hl_lines = self.view.buffer().line_count();
        self.apply_language();
        self.apply_settings();
    }

    /// The layered settings handle, once attached.
    pub fn settings(&self) -> Option<&hl_settings::ViewSettings> {
        self.settings.as_ref()
    }

    /// Attaches the layered settings handle (its syntax layer should be this
    /// document's syntax name) and applies it to the view.
    pub fn attach_settings(&mut self, settings: hl_settings::ViewSettings) {
        settings.set_syntax(Some(self.syntax_name()));
        let first = self.settings.is_none();
        self.settings = Some(settings);
        if first
            && self
                .settings
                .as_ref()
                .is_some_and(|s| s.get_bool("detect_indentation", true))
        {
            self.detect_indentation();
        }
        self.apply_settings();
    }

    /// `detect_indentation`: sets `translate_tabs_to_spaces` and `tab_size`
    /// (view level) from the text's indentation. Returns what was found;
    /// `None` (nothing indented) changes nothing.
    pub fn detect_indentation(&mut self) -> Option<hl_view::transform::Indentation> {
        use hl_view::transform::Indentation;
        let text = {
            let buf = self.view.buffer();
            let lines = buf.line_count().min(DETECT_INDENT_LINES);
            let end = buf.line_region(lines.saturating_sub(1)).b;
            buf.substr(Region::new(0, end))
        };
        let found = hl_view::transform::detect_indentation(text.lines(), DETECT_INDENT_LINES)?;
        let st = self.settings.as_ref()?;
        match found {
            Indentation::Tabs => st.set("translate_tabs_to_spaces", Value::Bool(false)),
            Indentation::Spaces(n) => {
                st.set("translate_tabs_to_spaces", Value::Bool(true));
                st.set("tab_size", Value::from(n as u64));
            }
        }
        self.apply_settings();
        Some(found)
    }

    /// Copies the resolved settings into the editing model and the
    /// presentation flags. Returns true if anything changed.
    pub fn apply_settings(&mut self) -> bool {
        let Some(s) = &self.settings else {
            return false;
        };
        let defaults = hl_view::ViewSettings::default();
        let seps = s.get_str("word_separators", &defaults.word_separators);
        let draw_white_space = match s.get("draw_white_space") {
            Some(serde_json::Value::String(w)) => hl_view::WhiteSpace::from_words([w.as_str()]),
            Some(serde_json::Value::Array(a)) => {
                hl_view::WhiteSpace::from_words(a.iter().filter_map(|v| v.as_str()))
            }
            _ => defaults.draw_white_space,
        };
        let want = hl_view::ViewSettings {
            draw_white_space,
            tab_size: (s.get_u64("tab_size", defaults.tab_size as u64) as usize).max(1),
            translate_tabs_to_spaces: s.get_bool(
                "translate_tabs_to_spaces",
                defaults.translate_tabs_to_spaces,
            ),
            auto_indent: s.get_bool("auto_indent", defaults.auto_indent),
            word_separators: seps,
            word_wrap: s.get_bool("word_wrap", defaults.word_wrap),
            wrap_width: s.get_u64("wrap_width", 0) as usize,
            dynamic_font_sizing: s.get_bool("dynamic_font_sizing", defaults.dynamic_font_sizing),
            viewport_lines: self.view.settings().viewport_lines,
            // Language-specific fields come from syntax metadata, not from
            // settings: keep whatever the document set.
            ..self.view.settings().clone()
        };
        let highlight_line = s.get_bool("highlight_line", true);
        let scroll_past_end = s.get_bool("scroll_past_end", true);
        let show_gutter = s.get_bool("gutter", true) && s.get_bool("line_numbers", true);
        let match_brackets = s.get_bool("match_brackets", true);
        let mut changed = false;
        if self.show_gutter != show_gutter {
            self.show_gutter = show_gutter;
            changed = true;
        }
        if self.match_brackets != match_brackets {
            self.match_brackets = match_brackets;
            changed = true;
        }
        let fold_buttons = s.get_bool("fold_buttons", true);
        let minimap_setting = s.get_bool("show_minimap", true);
        if self.fold_buttons != fold_buttons || self.minimap_setting != minimap_setting {
            self.fold_buttons = fold_buttons;
            self.minimap_setting = minimap_setting;
            changed = true;
        }
        if *self.view.settings() != want {
            let wrap_flipped = self.view.settings().word_wrap != want.word_wrap;
            *self.view.settings_mut() = want.clone();
            if wrap_flipped {
                // The view forgets remembered columns when the wrap mode
                // changes (their unit differs); a no-op write does that.
                let _ = self.view.run_command(
                    "set_setting",
                    &serde_json::json!({"setting": "word_wrap", "value": want.word_wrap}),
                );
            }
            changed = true;
        }
        if self.highlight_line != highlight_line || self.scroll_past_end != scroll_past_end {
            self.highlight_line = highlight_line;
            self.scroll_past_end = scroll_past_end;
            changed = true;
        }
        changed
    }

    /// Tells the document how the window measures text, so commands can
    /// follow wrapped rows when `word_wrap` is on.
    pub fn set_layout_env(&mut self, env: Option<LayoutEnv>) {
        self.layout_env = env;
    }

    /// How the window last measured this document's text, if it did.
    pub fn layout_env(&self) -> Option<&LayoutEnv> {
        self.layout_env.as_ref()
    }

    /// Replaces the colour scheme (and re-highlights).
    pub fn set_scheme(&mut self, scheme: ColorScheme) {
        self.scheme = scheme;
        self.highlights.reset(
            &self.syntaxes,
            self.syntax,
            &self.scheme,
            self.view.buffer().snapshot(),
        );
        self.hl_lines = self.view.buffer().line_count();
    }

    /// The colour scheme in use.
    pub fn scheme(&self) -> &ColorScheme {
        &self.scheme
    }

    /// The view.
    pub fn view(&self) -> &View {
        &self.view
    }

    /// The view, mutably. Edits made directly are picked up at the next
    /// highlighter sync.
    pub fn view_mut(&mut self) -> &mut View {
        &mut self.view
    }

    /// The file path, if any.
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Display name of the document.
    pub fn name(&self) -> String {
        if let Some(n) = &self.view_name {
            return n.clone();
        }
        if let Some(n) = &self.scratch_name {
            return n.clone();
        }
        if let Some(n) = self.path.as_ref().and_then(|p| p.file_name()) {
            return n.to_string_lossy().into();
        }
        // Like Sublime: an unsaved buffer is named after its first line.
        untitled_name(&self.view)
    }

    /// `view.set_name`: the name shown in the tab.
    pub fn set_view_name(&mut self, name: Option<String>) {
        self.view_name = name;
    }

    /// The `view.set_name` override, if any.
    pub fn view_name(&self) -> Option<&str> {
        self.view_name.as_deref()
    }

    /// Window title: `name — Hyperlime`, prefixed by `• ` when dirty.
    pub fn title(&self) -> String {
        let dot = if self.view.is_dirty() { "• " } else { "" };
        format!("{dot}{} — Hyperlime", self.name())
    }

    /// Base scope of the active syntax (`source.rust`).
    pub fn syntax_scope(&self) -> String {
        self.syntaxes.scope(self.syntax)
    }

    /// Name of the active syntax.
    pub fn syntax_name(&self) -> &str {
        self.syntaxes.name(self.syntax)
    }

    /// Colours of the active scheme.
    pub fn colors(&self) -> ViewColors {
        self.scheme.view_colors()
    }

    /// `view.set_read_only`: while on, editing commands are refused.
    pub fn set_read_only(&mut self, on: bool) {
        self.read_only = on;
    }

    /// True while the view is read-only (`view.set_read_only(True)`).
    pub fn is_read_only(&self) -> bool {
        self.read_only
    }

    /// Whether the gutter (line numbers, fold arrows, icons) is drawn: the
    /// `gutter` and `line_numbers` settings.
    pub fn show_gutter(&self) -> bool {
        self.show_gutter
    }

    /// Commands that modify the buffer: refused while the view is read-only.
    // `append` is not listed: plugins fill read-only output panels with it
    // (the build panel's runner does the same natively).
    const MODIFYING: &[&str] = &[
        "insert",
        "left_delete",
        "right_delete",
        "delete_word",
        "delete_line",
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
        "reindent",
        "insert_line_after",
        "insert_line_before",
        "sort_lines",
        "close_tag",
        "insert_snippet",
        "commit_completion",
        "toggle_comment",
        "transpose",
        "undo",
        "redo",
        "soft_undo",
        "soft_redo",
    ];

    /// Run a command and feed the resulting changes to the highlighter.
    /// With `word_wrap` on and a [`LayoutEnv`] set, motion follows the
    /// wrapped rows.
    pub fn run_command(&mut self, name: &str, args: &Value) -> CommandResult {
        if self.read_only && Self::MODIFYING.contains(&name) {
            return CommandResult::Error("view is read-only".into());
        }
        let r = match self.layout_env.clone() {
            Some(env) if self.view.settings().word_wrap => {
                let lines = self.view.buffer().line_count();
                let cols = self.view.settings().wrap_width;
                let mut metrics = env.metrics.borrow_mut();
                let mut layout = RendererLayout::new(
                    &mut *metrics,
                    &env.font,
                    env.size_px,
                    env.scale,
                    lines,
                    cols,
                    self.fold_buttons,
                    self.show_gutter,
                );
                self.view.run_command_with_layout(name, args, &mut layout)
            }
            _ => self.view.run_command(name, args),
        };
        self.sync_highlighter();
        r
    }

    /// Feed pending buffer changes to the highlighter worker (an O(1)
    /// snapshot plus the line invalidation; nothing is parsed here).
    ///
    /// With one pending change the first changed line is the one holding it.
    /// With several (multi-cursor edits, undo) only the final buffer is
    /// available, so everything from the first touched line on is
    /// invalidated: the prefix before the smallest change position is
    /// untouched by every change.
    pub fn sync_highlighter(&mut self) {
        let changes: Vec<Change> = self.view.take_changes();
        if changes.is_empty() {
            return;
        }
        let buf = self.view.buffer();
        let now = buf.line_count();
        let delta = now as isize - self.hl_lines as isize;
        let (line, simple) = match changes.as_slice() {
            [one] => {
                let line = buf.line_of(one.pos);
                let intra = delta == 0
                    && !buf
                        .chunks_in(hl_text::Region::new(one.pos, one.pos + one.inserted))
                        .any(|c| c.contains('\n'));
                let simple = intra.then(|| LineEdit {
                    col: one.pos - buf.line_region(line).a,
                    removed: one.removed,
                    inserted: one.inserted,
                });
                (line, simple)
            }
            many => {
                let min = many.iter().map(|c| c.pos).min().unwrap_or(0);
                (buf.line_of(min), None)
            }
        };
        self.highlights.edited(buf.snapshot(), line, delta, simple);
        self.hl_lines = now;
    }

    /// Sets the callback the highlighter worker calls (from its thread)
    /// whenever new spans arrive, so the UI can redraw.
    pub fn set_highlight_wake(&self, f: impl Fn() + Send + 'static) {
        self.highlights.set_wake(f);
    }

    /// Installs spans that arrived from the worker; true if the cache
    /// changed (the frame should be rebuilt). Never blocks.
    pub fn poll_highlights(&mut self) -> bool {
        self.highlights.poll()
    }

    /// Blocks until the lines of the latest frame are highlighted (for the
    /// snapshot mode; the UI never calls this).
    pub fn wait_highlighted(&mut self) -> bool {
        self.sync_highlighter();
        self.highlights
            .wait_visible(std::time::Duration::from_secs(600))
    }

    /// Enables or disables parsing past the viewport while idle.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn set_background_highlighting(&self, on: bool) {
        self.highlights.set_background_fill(on);
    }

    /// `(line, column)` of the last caret.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn caret(&self) -> (usize, usize) {
        let c = self.view.selection().last().map_or(0, |r| r.b);
        self.view.buffer().rowcol(c)
    }

    /// Set or clear the IME composition text shown at the carets.
    pub fn set_preedit(&mut self, preedit: Option<Preedit>) {
        self.preedit = preedit;
    }

    /// True while IME composition text is shown.
    pub fn has_preedit(&self) -> bool {
        self.preedit.is_some()
    }

    /// `(line, column)` where the last caret is *drawn*: like
    /// [`caret`](Self::caret), but column in the displayed line, i.e. moved to
    /// the IME cursor inside the preedit while composing.
    pub fn caret_display(&self) -> (usize, usize) {
        let buf = self.view.buffer();
        let caret = self.view.selection().last().map_or(0, |r| r.b);
        // Folds: the caret is drawn on the displayed line holding it.
        let line = self.view.fold_index().display_start(buf.line_of(caret));
        let dl = self.view.display_line(line);
        let col = dl.col_of(caret);
        let Some(pe) = &self.preedit else {
            return (line, col);
        };
        let carets: Vec<usize> = self
            .view
            .selection()
            .iter()
            .filter(|r| self.view.fold_index().display_start(buf.line_of(r.b)) == line)
            .map(|r| dl.col_of(r.b))
            .collect();
        (line, pe.caret_pos(&carets, col))
    }

    /// Build a frame for the visible lines. Never waits for the highlighter:
    /// lines it has not delivered yet are plain.
    pub fn build_frame(&mut self, vp: &Viewport<'_>) -> TextViewFrame {
        self.sync_highlighter();
        let view = &self.view;
        let hl = &mut self.highlights;
        let n = view.buffer().line_count();
        let idx = view.fold_index();
        let vp = Viewport {
            preedit: self.preedit.as_ref(),
            fold_buttons: self.fold_buttons,
            fold_hover: self.fold_hover,
            extras: self.last_phantom_extras.clone(),
            ..vp.clone()
        };
        frame::build_frame(view, &vp, &mut |r| {
            hl.spans_filtered(r, n, |l| !idx.is_hidden(l) || idx.is_hidden_end(l))
        })
    }

    /// Records the font scales of a built frame (per buffer line, sparse).
    fn record_line_scales(&mut self, f: &TextViewFrame) {
        self.last_scaled_lines = f
            .lines
            .iter()
            .filter(|fl| (fl.height_scale - 1.0).abs() > f32::EPSILON)
            .map(|fl| (fl.number, fl.height_scale))
            .collect();
    }

    /// The recorded line scales as `(visible row, scale)` for
    /// [`PhantomExtras::set_scales`].
    fn visible_scales(&self) -> Vec<(usize, f32)> {
        let idx = self.view.fold_index();
        self.last_scaled_lines
            .iter()
            .map(|&(l, s)| (idx.visible_index(idx.display_start(l)), s))
            .collect()
    }

    /// Whether the minimap is shown: the window's `toggle_minimap` state,
    /// else the `show_minimap` setting.
    pub fn minimap_on(&self) -> bool {
        self.minimap_override.unwrap_or(self.minimap_setting)
    }

    /// Set (or clear, with `None`) the window's minimap toggle.
    pub fn set_minimap_override(&mut self, on: Option<bool>) {
        self.minimap_override = on;
    }

    /// Width of the minimap column in physical pixels (0 when hidden).
    pub fn minimap_width_px(&self, scale: f32) -> f32 {
        if self.minimap_on() {
            minimap::Geometry::new(scale).width_px
        } else {
            0.0
        }
    }

    /// The text area size for a view of `size_px` (the minimap takes the
    /// right edge).
    pub fn text_area(&self, size_px: (u32, u32), scale: f32) -> (u32, u32) {
        let w = size_px.0 as f32 - self.minimap_width_px(scale);
        (w.max(1.0) as u32, size_px.1)
    }

    /// The pointer is (not) over the gutter: open-fold arrows show while it
    /// is. Returns true if that changed (the frame must be rebuilt).
    pub fn set_fold_hover(&mut self, hover: bool) -> bool {
        let changed = self.fold_hover != hover;
        self.fold_hover = hover;
        changed
    }

    /// Whether the gutter shows fold arrows.
    pub fn fold_buttons(&self) -> bool {
        self.fold_buttons
    }

    /// Full layout: clamp scroll, optionally scroll the caret into view, and
    /// build the frame (with the minimap at the right edge when shown).
    /// Shared by the window and the snapshot mode.
    #[allow(clippy::too_many_arguments)]
    pub fn layout(
        &mut self,
        size_px: (u32, u32),
        scale_factor: f32,
        font: &FontConfig,
        colors: &ViewColors,
        scroll: &mut (f32, f32),
        follow_caret: bool,
        metrics: &mut dyn Metrics,
    ) -> TextViewFrame {
        let area = self.text_area(size_px, scale_factor);
        let mut f = self.layout_text(
            area,
            scale_factor,
            font,
            colors,
            scroll,
            follow_caret,
            metrics,
        );
        if area != size_px {
            f.size_px = size_px;
            self.attach_minimap(&mut f, colors, scale_factor);
        } else {
            self.minimap_layout = None;
        }
        self.attach_scrollbar(&mut f, colors, scale_factor);
        self.attach_hscrollbar(&mut f, colors, scale_factor, area != size_px);
        f
    }

    /// The displayed line count, the fractional displayed line at the top
    /// and the number of lines the view shows, for a built frame.
    fn view_span(&self, f: &TextViewFrame, scale: f32) -> (usize, f32, f32) {
        let idx = self.view.fold_index();
        let total = idx.visible_count(self.view.buffer().line_count());
        let lh = frame::line_height(&f.font, scale);
        let h = f.size_px.1 as f32;
        let top_line = f.lines.first().map_or(0, |l| l.number);
        let top = idx.visible_index(top_line) as f32 + f.scroll_px.1 / lh;
        let view_lines = if self.view.settings().word_wrap {
            let mut seen: Vec<usize> = f.lines.iter().map(|l| l.number).collect();
            seen.dedup();
            seen.len() as f32
        } else {
            h / lh
        };
        (total, top, view_lines)
    }

    /// Adds the overlay scroll bar (right edge, over the minimap) when the
    /// document does not fit.
    fn attach_scrollbar(&mut self, f: &mut TextViewFrame, colors: &ViewColors, scale: f32) {
        let (total, top, view_lines) = self.view_span(f, scale);
        // As far as scrolling goes (see `frame::max_scroll_y`).
        let max_top = if self.scroll_past_end {
            total as f32 - 1.0 - view_lines / 2.0
        } else {
            total as f32 - view_lines
        }
        .max(top)
        .max(0.0);
        if max_top <= 0.0 {
            self.scrollbar = None;
            f.scrollbar = None;
            return;
        }
        let sb = Scrollbar::new(f.size_px, scale, max_top, view_lines, top);
        f.scrollbar = Some(hl_render::ScrollbarFrame {
            x: sb.x,
            width: sb.width,
            thumb: (sb.thumb_top(top), sb.thumb_h),
            color: colors.foreground.with_alpha(SCROLLBAR_ALPHA),
        });
        self.scrollbar = Some(sb);
    }

    /// Adds the horizontal overlay scroll bar (bottom of the text area)
    /// when a visible line is wider than the view. `minimap`: the text area
    /// ends at the minimap (no corner shared with the vertical bar).
    fn attach_hscrollbar(
        &mut self,
        f: &mut TextViewFrame,
        colors: &ViewColors,
        scale: f32,
        minimap: bool,
    ) {
        use hl_ui::scrollbar::Bar;
        let bar = self.hspan.and_then(|(left, right, max_x)| {
            let view = hl_ui::Rect::new(left, 0.0, (right - left).max(0.0), f.size_px.1 as f32);
            let gap = if self.scrollbar.is_some() && !minimap {
                Bar::thickness(scale)
            } else {
                0.0
            };
            Bar::new(false, view, view.w + max_x, gap, scale)
        });
        self.hscrollbar = bar.map(|b| (b, f.scroll_px.0));
        f.hscrollbar = bar.map(|b| {
            let t = b.thumb(f.scroll_px.0);
            hl_render::HScrollbarFrame {
                y: t.y,
                height: t.h,
                thumb: (t.x, t.w),
                color: colors.foreground.with_alpha(SCROLLBAR_ALPHA),
            }
        });
    }

    /// What view `(x, y)` hits on the last frame's horizontal scroll bar:
    /// `Some(grab)` with the grab offset into the thumb, `None` off it.
    pub fn hscrollbar_hit(&self, x: f32, y: f32) -> Option<f32> {
        let (b, sx) = self.hscrollbar?;
        b.hit(x, y).then(|| b.grab(sx, x))
    }

    /// The horizontal scroll for the thumb dragged to view `x` with grab
    /// offset `grab`.
    pub fn hscrollbar_target(&self, x: f32, grab: f32) -> Option<f32> {
        self.hscrollbar.map(|(b, _)| b.offset_for(x, grab))
    }

    /// What view `(x, y)` hits on the last frame's scroll bar: `Some(grab)`
    /// with the grab offset into the thumb (a click on the track centres
    /// the thumb there), `None` off the bar.
    pub fn scrollbar_hit(&self, x: f32, y: f32) -> Option<f32> {
        let sb = self.scrollbar?;
        if x < sb.hit_left {
            return None;
        }
        let t = sb.thumb_top(sb.top);
        Some(if (t..t + sb.thumb_h).contains(&y) {
            y - t
        } else {
            sb.thumb_h / 2.0
        })
    }

    /// The top displayed line for the thumb dragged to view `y` with grab
    /// offset `grab`.
    pub fn scrollbar_target(&self, y: f32, grab: f32) -> Option<f32> {
        self.scrollbar.map(|sb| sb.top_for(y - grab))
    }

    /// Adds the minimap to a built frame.
    fn attach_minimap(&mut self, f: &mut TextViewFrame, colors: &ViewColors, scale: f32) {
        let idx = self.view.fold_index();
        let (total, top, view_lines) = self.view_span(f, scale);
        let h = f.size_px.1 as f32;
        let layout = minimap::Layout::new(minimap::Geometry::new(scale), total, top, view_lines, h);
        // Plugin regions on the minimap (unless HIDE_ON_MINIMAP).
        let decos = self.plugin_decos();
        let mini: Vec<(Region, hl_style::Rgba)> = decos
            .iter()
            .filter(|d| d.flags & region_flags::HIDE_ON_MINIMAP == 0)
            .map(|d| (d.region, d.color))
            .collect();
        let hl = &self.highlights;
        f.minimap = Some(minimap::build(
            self.view.buffer(),
            &idx,
            &layout,
            colors,
            self.view.settings().tab_size,
            |l| hl.cached_line(l),
            &mini,
        ));
        self.minimap_layout = Some(layout);
    }

    /// Scroll so displayed line `top` (fractional) is at the top of the view
    /// ([`scroll`](Self::layout)'s unit is pixels unwrapped, a pending delta
    /// plus the anchor while wrapped).
    pub fn scroll_to_visible(&mut self, top: f32, lh: f32, scroll: &mut (f32, f32)) {
        let idx = self.view.fold_index();
        let top = top.max(0.0);
        if self.view.settings().word_wrap {
            let v =
                (top.floor() as usize).min(idx.visible_count(self.view.buffer().line_count()) - 1);
            self.wrap_anchor = Some(wrap::Anchor {
                line: idx.line_at_visible(v),
                y: top.fract() * lh,
            });
            *scroll = (scroll.0, 0.0);
        } else {
            scroll.1 = top * lh;
        }
    }

    /// The editor top (displayed line) a click at view y `y` on the minimap
    /// scrolls to, from the last frame's minimap layout.
    pub fn minimap_target(&self, y: f32) -> Option<f32> {
        self.minimap_layout.map(|l| l.top_for_y(y))
    }

    /// The word-wrap-free layout of the text area.
    #[allow(clippy::too_many_arguments)]
    fn layout_text(
        &mut self,
        size_px: (u32, u32),
        scale_factor: f32,
        font: &FontConfig,
        colors: &ViewColors,
        scroll: &mut (f32, f32),
        follow_caret: bool,
        metrics: &mut dyn Metrics,
    ) -> TextViewFrame {
        let lh = frame::line_height(font, scale_factor);
        let h = size_px.1 as f32;
        self.hspan = None;
        self.view.settings_mut().viewport_lines = ((h / lh).floor() as usize).max(1);
        // Phantom space reserved below lines, rendered at the text width.
        let mut extras = self.compute_phantom_extras(size_px.0 as f32, font, scale_factor);
        extras.set_scales(self.visible_scales());
        self.last_phantom_extras = extras.clone();
        // Inline phantoms open blank columns in their line.
        let gaps = self.compute_inline_gaps(size_px.0 as f32, font, scale_factor, metrics);
        if gaps.as_slice() != self.view.inline_gaps() {
            self.view.set_inline_gaps(gaps);
        }
        if self.view.settings().word_wrap {
            let mut f = self.layout_wrapped(
                size_px,
                scale_factor,
                font,
                colors,
                scroll,
                follow_caret,
                metrics,
            );
            self.apply_line_highlight(&mut f);
            self.record_line_scales(&f);
            return f;
        }
        let idx = self.view.fold_index();
        if let Some(a) = self.wrap_anchor.take() {
            // Leaving word wrap: keep the top line.
            *scroll = (0.0, extras.top_of(idx.visible_index(a.line), lh));
        }
        let n = idx.visible_count(self.view.buffer().line_count());
        if follow_caret {
            let vis = idx.visible_index(self.view.caret_line());
            scroll.1 = frame::scroll_y_to_reveal(vis, scroll.1, lh, h, &extras);
        }
        scroll.1 = if self.scroll_past_end {
            frame::clamp_scroll_y(scroll.1, n, lh, h, &extras)
        } else {
            scroll.1.clamp(0.0, (extras.total(lh, n) - h).max(0.0))
        };
        let vp = Viewport {
            size_px,
            scale_factor,
            font,
            colors,
            scroll_px: *scroll,
            gutter: self.show_gutter,
            preedit: None,
            fold_buttons: false,
            fold_hover: false,
            extras,
        };
        let mut f = self.build_frame(&vp);
        self.record_line_scales(&f);
        let (line, col) = self.caret_display();
        let new_x = if follow_caret {
            frame::horizontal_scroll_for_caret(&f, line, col, metrics)
        } else {
            None
        };
        let sx = frame::clamp_scroll_x(&f, new_x.unwrap_or(scroll.0), metrics);
        if sx != scroll.0 {
            scroll.0 = sx;
            f.scroll_px.0 = sx;
        }
        let max_x = frame::max_scroll_x(&f, metrics);
        if max_x > 0.0 {
            self.hspan = Some((metrics.gutter_width_px(&f), f.size_px.0 as f32, max_x));
        }
        self.apply_line_highlight(&mut f);
        f
    }

    /// Outline every match of this pattern in the visible lines (`None`
    /// clears). Takes effect on the next layout.
    pub fn set_match_outline(&mut self, outline: Option<(String, hl_search::FindOptions)>) {
        self.match_outline = outline;
    }

    // ---- plugin decorations (view.set_status / view.add_regions) ----------

    /// `view.set_status`: set the status entry `key` (an empty value erases
    /// it). Shown in the status bar, sorted by key.
    pub fn set_plugin_status(&mut self, key: String, value: String) {
        if value.is_empty() {
            self.plugin_statuses.remove(&key);
        } else {
            self.plugin_statuses.insert(key, value);
        }
    }

    /// `view.erase_status`.
    pub fn erase_plugin_status(&mut self, key: &str) {
        self.plugin_statuses.remove(key);
    }

    /// The text of status entry `key` (`""` when unset).
    pub fn plugin_status(&self, key: &str) -> &str {
        self.plugin_statuses.get(key).map_or("", String::as_str)
    }

    /// All status entries, sorted by key.
    pub fn plugin_statuses(&self) -> &BTreeMap<String, String> {
        &self.plugin_statuses
    }

    /// `view.add_regions`: store the set `key`, replacing any existing set
    /// of that key (whose `on_close` token the caller fires). The regions
    /// are mapped forward through later edits (lazily, on read).
    #[allow(clippy::too_many_arguments)]
    pub fn add_plugin_regions(
        &mut self,
        key: String,
        regions: Vec<Region>,
        scope: String,
        icon: String,
        flags: u32,
        annotations: Vec<String>,
        annotation_color: String,
        navigate_token: Option<u64>,
        close_token: Option<u64>,
    ) {
        let change_count = self.view.buffer().change_count();
        self.plugin_regions.insert(
            key,
            PluginRegions {
                regions,
                change_count,
                scope,
                icon,
                flags,
                annotations,
                annotation_color,
                navigate_token,
                close_token,
            },
        );
    }

    /// `view.erase_regions`: drops the set `key` and returns it, so the
    /// caller can fire its `on_close` token.
    pub fn erase_plugin_regions(&mut self, key: &str) -> Option<PluginRegions> {
        self.plugin_regions.remove(key)
    }

    // ---- plugin popup (view.show_popup / update_popup / hide_popup) --------

    /// `view.show_popup`: store the popup (replacing any visible one).
    pub fn set_plugin_popup(&mut self, popup: PluginPopup) {
        self.plugin_popup = Some(popup);
    }

    /// The visible plugin popup, if any.
    pub fn plugin_popup(&self) -> Option<&PluginPopup> {
        self.plugin_popup.as_ref()
    }

    /// `view.is_popup_visible`.
    pub fn plugin_popup_visible(&self) -> bool {
        self.plugin_popup.is_some()
    }

    /// `view.update_popup`: replace the content of the visible popup.
    /// Returns false when no popup is visible.
    pub fn update_plugin_popup(&mut self, content: &str) -> bool {
        match &mut self.plugin_popup {
            Some(p) => {
                p.content = content.to_owned();
                p.version += 1;
                true
            }
            None => false,
        }
    }

    /// `view.hide_popup` (and every other hide path): drops the popup and
    /// returns it, so the caller can fire the `on_hide` callback token.
    pub fn hide_plugin_popup(&mut self) -> Option<PluginPopup> {
        self.plugin_popup.take()
    }

    // ---- plugin phantoms (view.add_phantom / erase_phantoms / ...) --------

    /// `view.add_phantom`: adds a phantom to the set `key` and returns its
    /// id. Existing phantoms of the set are mapped to the current text
    /// first, so all regions of a set share one change count.
    pub fn add_plugin_phantom(
        &mut self,
        key: String,
        region: Region,
        content: String,
        layout: u32,
        navigate_token: Option<u64>,
    ) -> u64 {
        self.next_phantom_id += 1;
        let id = self.next_phantom_id;
        let now = self.view.buffer().change_count();
        let set = self.plugin_phantoms.entry(key).or_insert(PluginPhantomSet {
            phantoms: Vec::new(),
            change_count: now,
        });
        let buf = self.view.buffer();
        if set.change_count != now {
            for p in &mut set.phantoms {
                p.region = buf.transform_region(p.region, set.change_count);
            }
            set.change_count = now;
        }
        set.phantoms.push(PluginPhantom {
            id,
            region,
            content,
            layout,
            navigate_token,
        });
        self.phantom_version += 1;
        id
    }

    /// `view.erase_phantoms`: drops the whole set `key`.
    pub fn erase_plugin_phantoms(&mut self, key: &str) {
        if self.plugin_phantoms.remove(key).is_some() {
            self.phantom_version += 1;
        }
    }

    /// `view.erase_phantom_by_id`: erases one phantom; true when it existed.
    pub fn erase_plugin_phantom_by_id(&mut self, id: u64) -> bool {
        let mut erased = false;
        for set in self.plugin_phantoms.values_mut() {
            let before = set.phantoms.len();
            set.phantoms.retain(|p| p.id != id);
            erased |= set.phantoms.len() != before;
        }
        if erased {
            self.phantom_version += 1;
        }
        erased
    }

    /// All phantoms of every set, mapped to the current text (also updates
    /// the stored change counts).
    pub fn plugin_phantoms_mapped(&mut self) -> Vec<PluginPhantom> {
        let keys: Vec<String> = self.plugin_phantoms.keys().cloned().collect();
        let mut out = Vec::new();
        for k in keys {
            let Some(set) = self.plugin_phantoms.get_mut(&k) else {
                continue;
            };
            let buf = self.view.buffer();
            let now = buf.change_count();
            if set.change_count != now {
                for p in &mut set.phantoms {
                    p.region = buf.transform_region(p.region, set.change_count);
                }
                set.change_count = now;
            }
            out.extend(set.phantoms.iter().cloned());
        }
        out
    }

    /// All phantoms mapped to the current text, without updating the stored
    /// change counts (for read-only contexts).
    pub fn plugin_phantoms_mapped_ref(&self) -> Vec<PluginPhantom> {
        let buf = self.view.buffer();
        let now = buf.change_count();
        let mut out = Vec::new();
        for set in self.plugin_phantoms.values() {
            out.extend(set.phantoms.iter().map(|p| {
                let mut p = p.clone();
                if set.change_count != now {
                    p.region = buf.transform_region(p.region, set.change_count);
                }
                p
            }));
        }
        out
    }

    /// `view.query_phantom`: the phantom `id`'s region mapped to the current
    /// text, if it exists.
    pub fn query_plugin_phantom(&mut self, id: u64) -> Option<Region> {
        self.plugin_phantoms_mapped()
            .into_iter()
            .find(|p| p.id == id)
            .map(|p| p.region)
    }

    /// The `on_navigate` token of phantom `id`, if it has one.
    pub fn plugin_phantom_navigate_token(&self, id: u64) -> Option<u64> {
        self.plugin_phantoms_mapped_ref()
            .into_iter()
            .find(|p| p.id == id)
            .and_then(|p| p.navigate_token)
    }

    /// Bumped on every phantom change (a re-render trigger for the window).
    pub fn phantom_version(&self) -> u64 {
        self.phantom_version
    }

    /// Renders (cached) one phantom's content at `width_px` physical pixels.
    fn phantom_layout_cached(
        &self,
        id: u64,
        content: &str,
        width_px: f32,
        font_px: f32,
        scale: f32,
        m: &mut dyn hl_ui::TextMeasure,
    ) -> std::rc::Rc<hl_minihtml::Layout> {
        let cache_key = id;
        {
            let cache = self.phantom_cache.borrow();
            if let Some(c) = cache.get(&cache_key)
                && c.content == content
                && c.width_bits == width_px.to_bits()
                && c.font_bits == font_px.to_bits()
                && c.scale_bits == scale.to_bits()
            {
                return c.layout.clone();
            }
        }
        let vars = self.scheme.minihtml_vars();
        let layout = std::rc::Rc::new(crate::phantoms::render_html(
            content, width_px, font_px, scale, vars, m,
        ));
        self.phantom_cache.borrow_mut().insert(
            cache_key,
            CachedBox {
                content: content.to_owned(),
                width_bits: width_px.to_bits(),
                font_bits: font_px.to_bits(),
                scale_bits: scale.to_bits(),
                layout: layout.clone(),
            },
        );
        layout
    }

    /// The extra height per visible line that the BELOW and BLOCK phantoms
    /// reserve below their line (physical px), rendering their content at
    /// `width_px` (the visible text width). INLINE phantoms take horizontal
    /// space instead (see [`Self::compute_inline_gaps`]), plus whatever
    /// their content is taller than the line.
    fn extras_impl(
        &self,
        ps: &[PluginPhantom],
        width_px: f32,
        font: &FontConfig,
        scale: f32,
        m: &mut dyn hl_ui::TextMeasure,
    ) -> crate::phantoms::PhantomExtras {
        let buf = self.view.buffer();
        let idx = self.view.fold_index();
        let font_px = font.size_pt * scale;
        let mut rows: Vec<(usize, f32)> = Vec::new();
        for p in ps
            .iter()
            .filter(|p| p.layout != crate::phantoms::LAYOUT_INLINE)
        {
            let pt = p.region.begin().min(buf.len());
            let line = idx.display_start(buf.line_of(pt));
            let v = idx.visible_index(line);
            let l = self.phantom_layout_cached(
                p.id,
                &p.content,
                width_px,
                font_px,
                scale * font.zoom,
                m,
            );
            rows.push((v, l.size.h + 2.0 * crate::phantoms::BOX_PAD));
        }
        // INLINE content taller than the line grows it (the tallest one on
        // the line counts).
        let lh = frame::line_height(font, scale);
        let mut tall: std::collections::BTreeMap<usize, f32> = Default::default();
        for p in ps
            .iter()
            .filter(|p| p.layout == crate::phantoms::LAYOUT_INLINE)
        {
            let pt = p.region.begin().min(buf.len());
            let v = idx.visible_index(idx.display_start(buf.line_of(pt)));
            let l = self.phantom_layout_cached(
                p.id,
                &p.content,
                width_px,
                font_px,
                scale * font.zoom,
                m,
            );
            // Content taller than the line (the padding may stick out).
            let over = l.size.h + 2.0 * crate::phantoms::BOX_PAD - lh;
            if l.size.h > lh + 0.5 {
                let e = tall.entry(v).or_insert(0.0);
                *e = e.max(over);
            }
        }
        rows.extend(tall);
        crate::phantoms::PhantomExtras::new(rows)
    }

    /// [`Self::extras_impl`] with the stored regions mapped to the current
    /// text first.
    pub fn phantom_extras(
        &mut self,
        width_px: f32,
        font: &FontConfig,
        scale: f32,
        m: &mut dyn hl_ui::TextMeasure,
    ) -> crate::phantoms::PhantomExtras {
        let ps = self.plugin_phantoms_mapped();
        self.extras_impl(&ps, width_px, font, scale, m)
    }

    /// [`Self::extras_impl`] read-only (regions mapped without storing).
    pub fn phantom_extras_ref(
        &self,
        width_px: f32,
        font: &FontConfig,
        scale: f32,
        m: &mut dyn hl_ui::TextMeasure,
    ) -> crate::phantoms::PhantomExtras {
        let ps = self.plugin_phantoms_mapped_ref();
        self.extras_impl(&ps, width_px, font, scale, m)
    }

    /// The phantom extras for a layout at `width_px` physical pixels,
    /// rendered with the window's text measurer when it provided one (else
    /// the deterministic `MonoMeasure`).
    fn compute_phantom_extras(
        &mut self,
        width_px: f32,
        font: &FontConfig,
        scale: f32,
    ) -> crate::phantoms::PhantomExtras {
        let text = self.layout_env.as_ref().and_then(|e| e.text.clone());
        match text {
            Some(t) => {
                let mut b = t.borrow_mut();
                self.phantom_extras(width_px, font, scale, &mut *b)
            }
            None => {
                let mut m = hl_ui::MonoMeasure;
                self.phantom_extras(width_px, font, scale, &mut m)
            }
        }
    }

    /// The inline gaps of the INLINE phantoms: each takes as many blank
    /// columns at its region's start as its rendered content (plus padding)
    /// needs, measured in the width of a [`hl_view::GAP_CHAR`] of the view
    /// font. Content is rendered at `width_px` like the other phantoms.
    fn compute_inline_gaps(
        &mut self,
        width_px: f32,
        font: &FontConfig,
        scale: f32,
        metrics: &mut dyn Metrics,
    ) -> Vec<hl_view::Gap> {
        let ps: Vec<PluginPhantom> = self
            .plugin_phantoms_mapped()
            .into_iter()
            .filter(|p| p.layout == crate::phantoms::LAYOUT_INLINE)
            .collect();
        if ps.is_empty() {
            return Vec::new();
        }
        let gap = hl_view::GAP_CHAR.to_string();
        let cell = metrics
            .char_x_offsets(font, scale, &gap)
            .last()
            .copied()
            .filter(|w| *w > 0.5)
            .unwrap_or(font.size_pt * scale * 0.6);
        let font_px = font.size_pt * scale;
        let text = self.layout_env.as_ref().and_then(|e| e.text.clone());
        let mut mono = hl_ui::MonoMeasure;
        let mut borrowed;
        let m: &mut dyn hl_ui::TextMeasure = match &text {
            Some(t) => {
                borrowed = t.borrow_mut();
                &mut *borrowed
            }
            None => &mut mono,
        };
        let len = self.view.buffer().len();
        let mut gaps: Vec<hl_view::Gap> = ps
            .iter()
            .map(|p| {
                let l = self.phantom_layout_cached(
                    p.id,
                    &p.content,
                    width_px,
                    font_px,
                    scale * font.zoom,
                    m,
                );
                let w = l.size.w + 2.0 * crate::phantoms::BOX_PAD;
                hl_view::Gap {
                    at: p.region.begin().min(len),
                    cells: (w / cell).ceil().max(1.0) as usize,
                }
            })
            .collect();
        gaps.sort();
        gaps
    }

    /// The phantom extras of the last layout (valid while the buffer,
    /// phantoms, font and view size did not change).
    pub fn last_phantom_extras(&self) -> &crate::phantoms::PhantomExtras {
        &self.last_phantom_extras
    }

    /// Every phantom anchored in `frame`, with its rendered content
    /// (width-limited to the visible text width).
    pub fn phantom_boxes(
        &self,
        frame: &TextViewFrame,
        font: &FontConfig,
        scale: f32,
        m: &mut dyn hl_ui::TextMeasure,
    ) -> Vec<PhantomBox> {
        let ps = self.plugin_phantoms_mapped_ref();
        let buf = self.view.buffer();
        let idx = self.view.fold_index();
        let area_w = self.text_area(frame.size_px, scale).0 as f32;
        let font_px = font.size_pt * scale;
        let mut out = Vec::with_capacity(ps.len());
        for p in &ps {
            let pt = p.region.begin().min(buf.len());
            let line = idx.display_start(buf.line_of(pt));
            // Displayed column (folds and inline gaps counted); an inline
            // phantom sits on its own gap, just after the caret position.
            let col = self.view.display_line(line).col_of(pt);
            let layout =
                self.phantom_layout_cached(p.id, &p.content, area_w, font_px, scale * font.zoom, m);
            out.push(PhantomBox {
                id: p.id,
                place: crate::phantoms::PhantomPlace {
                    id: p.id,
                    line,
                    col,
                    layout: p.layout,
                    size: layout.size,
                },
                layout,
            });
        }
        out
    }

    /// Every annotation of every region set, with rendered content
    /// (width-limited to the visible text width). Regions are mapped
    /// read-only.
    pub fn annotation_boxes(
        &self,
        frame: &TextViewFrame,
        font: &FontConfig,
        scale: f32,
        m: &mut dyn hl_ui::TextMeasure,
    ) -> Vec<AnnotationBox> {
        let buf = self.view.buffer();
        let idx = self.view.fold_index();
        let now = buf.change_count();
        let area_w = self.text_area(frame.size_px, scale).0 as f32;
        let font_px = font.size_pt * scale;
        let mut out = Vec::new();
        for (key, set) in &self.plugin_regions {
            if set.annotations.is_empty() {
                continue;
            }
            let regions: Vec<Region> = set
                .regions
                .iter()
                .map(|r| {
                    if set.change_count != now {
                        buf.transform_region(*r, set.change_count)
                    } else {
                        *r
                    }
                })
                .collect();
            for (i, html) in set.annotations.iter().enumerate() {
                let Some(r) = regions.get(i) else { continue };
                let end = if r.end() > r.begin() {
                    r.end() - 1
                } else {
                    r.end()
                }
                .min(buf.len());
                let line = idx.display_start(buf.line_of(end));
                let cache_key = (key.clone(), i);
                let layout = {
                    let cache = self.annotation_cache.borrow();
                    if let Some(c) = cache.get(&cache_key)
                        && c.content == *html
                        && c.width_bits == area_w.to_bits()
                        && c.font_bits == font_px.to_bits()
                        && c.scale_bits == scale.to_bits()
                    {
                        c.layout.clone()
                    } else {
                        drop(cache);
                        let vars = self.scheme.minihtml_vars();
                        let layout = std::rc::Rc::new(crate::phantoms::render_html(
                            html,
                            area_w,
                            font_px,
                            scale * font.zoom,
                            vars,
                            m,
                        ));
                        self.annotation_cache.borrow_mut().insert(
                            cache_key.clone(),
                            CachedBox {
                                content: html.clone(),
                                width_bits: area_w.to_bits(),
                                font_bits: font_px.to_bits(),
                                scale_bits: scale.to_bits(),
                                layout: layout.clone(),
                            },
                        );
                        layout
                    }
                };
                let border = if set.annotation_color.is_empty() {
                    None
                } else {
                    hl_syntax::parse_color(&set.annotation_color).ok()
                };
                out.push(AnnotationBox {
                    key: key.clone(),
                    index: i,
                    line,
                    layout,
                    border,
                });
            }
        }
        out
    }

    /// The `on_navigate` token of the region set `key` (annotations).
    pub fn plugin_region_navigate_token(&self, key: &str) -> Option<u64> {
        self.plugin_regions.get(key).and_then(|s| s.navigate_token)
    }

    /// The `on_close` token of the region set `key`, if any.
    pub fn plugin_region_close_token(&self, key: &str) -> Option<u64> {
        self.plugin_regions.get(key).and_then(|s| s.close_token)
    }

    /// The stored set `key`, if any.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn plugin_region(&self, key: &str) -> Option<&PluginRegions> {
        self.plugin_regions.get(key)
    }

    /// `view.get_regions`: the regions of `key` mapped to the current text
    /// (also updates the stored change count).
    pub fn plugin_regions_mapped(&mut self, key: &str) -> Vec<Region> {
        let Some(pr) = self.plugin_regions.get_mut(key) else {
            return Vec::new();
        };
        let buf = self.view.buffer();
        let now = buf.change_count();
        if pr.change_count != now {
            pr.regions = pr
                .regions
                .iter()
                .map(|r| buf.transform_region(*r, pr.change_count))
                .collect();
            pr.change_count = now;
        }
        pr.regions.clone()
    }

    /// The regions of `key` mapped to the current text, without updating the
    /// stored change count (for read-only contexts).
    pub fn plugin_regions_mapped_ref(&self, key: &str) -> Vec<Region> {
        let Some(pr) = self.plugin_regions.get(key) else {
            return Vec::new();
        };
        let buf = self.view.buffer();
        pr.regions
            .iter()
            .map(|r| buf.transform_region(*r, pr.change_count))
            .collect()
    }

    /// Every plugin region of this document, mapped to the current text and
    /// coloured by the active scheme's foreground for the region's scope.
    pub fn plugin_decos(&mut self) -> Vec<frame::PluginDeco> {
        let keys: Vec<String> = self.plugin_regions.keys().cloned().collect();
        let mut out = Vec::new();
        for k in keys {
            let Some(pr) = self.plugin_regions.get_mut(&k) else {
                continue;
            };
            let buf = self.view.buffer();
            let now = buf.change_count();
            if pr.change_count != now {
                pr.regions = pr
                    .regions
                    .iter()
                    .map(|r| buf.transform_region(*r, pr.change_count))
                    .collect();
                pr.change_count = now;
            }
            let color = self.scheme.style_for_scope(&pr.scope).foreground;
            let icon = frame::gutter_icon(&pr.icon);
            for r in &pr.regions {
                out.push(frame::PluginDeco {
                    region: *r,
                    flags: pr.flags,
                    color,
                    icon,
                });
            }
        }
        out
    }

    /// Maps the plugin regions into `f` (text area) — called on every
    /// layout, so the regions follow edits.
    fn apply_plugin_decorations(&mut self, f: &mut TextViewFrame) {
        let decos = self.plugin_decos();
        if decos.is_empty() {
            return;
        }
        frame::apply_plugin_decorations(f, &self.view, &decos);
    }

    /// Drops the caret-line tint when `highlight_line` is off, draws the
    /// match outlines and the plugin regions.
    /// Sets (or clears) the git diff base the gutter marks compare with.
    pub fn set_diff_base(&mut self, text: Option<String>) {
        let same = match (&self.diff_base, &text) {
            (Some(a), Some(b)) => a.as_str() == b,
            (None, None) => true,
            _ => false,
        };
        if !same {
            self.diff_base = text.map(std::sync::Arc::new);
            self.diff_cache = None;
        }
    }

    /// True if the file has a git diff base.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn has_diff_base(&self) -> bool {
        self.diff_base.is_some()
    }

    /// The git diff base the gutter marks compare with, if any.
    pub fn diff_base(&self) -> Option<std::sync::Arc<String>> {
        self.diff_base.clone()
    }

    /// The gutter's git marks (`(line, mark)`, sorted), recomputed when
    /// the text or the base changed. Empty without a base or with
    /// `mini_diff: false`.
    pub fn diff_marks(&mut self) -> DiffMarks {
        let on = self
            .settings
            .as_ref()
            .is_none_or(|s| !matches!(s.get("mini_diff"), Some(Value::Bool(false))));
        let Some(base) = self.diff_base.clone().filter(|_| on) else {
            return std::rc::Rc::new(Vec::new());
        };
        let count = self.view.buffer().change_count();
        let key = std::sync::Arc::as_ptr(&base) as usize;
        if let Some((c, k, marks)) = &self.diff_cache
            && *c == count
            && *k == key
        {
            return marks.clone();
        }
        let text = self.view.buffer().text();
        let marks = std::rc::Rc::new(crate::git::diff_marks(
            &base,
            &text,
            std::time::Duration::from_millis(50),
        ));
        self.diff_cache = Some((count, key, marks.clone()));
        marks
    }

    /// [`Self::apply_diff_marks`] for tests that build frames by hand.
    #[cfg(test)]
    pub fn apply_diff_marks_for_test(&mut self, f: &mut TextViewFrame) {
        self.apply_diff_marks(f);
    }

    fn apply_diff_marks(&mut self, f: &mut TextViewFrame) {
        let marks = self.diff_marks();
        if marks.is_empty() {
            return;
        }
        for fl in f.lines.iter_mut().filter(|l| l.first_row) {
            if let Ok(i) = marks.binary_search_by_key(&fl.number, |&(l, _)| l) {
                fl.diff_mark = Some(marks[i].1);
            }
        }
    }

    fn apply_line_highlight(&mut self, f: &mut TextViewFrame) {
        self.apply_diff_marks(f);
        if let (Some((pattern, opts)), None) = (&self.match_outline, &self.preedit) {
            let buf = self.view.buffer();
            let m = frame::visible_matches(buf, f, pattern, opts);
            frame::apply_outlines(f, buf, &m);
        }
        if self.preedit.is_none() {
            self.apply_bracket_outlines(f);
        }
        if !self.highlight_line {
            for l in &mut f.lines {
                l.highlighted = false;
            }
        }
        self.apply_plugin_decorations(f);
        frame::apply_white_space(f, self.view.settings().draw_white_space);
    }

    /// The word-wrapped variant of [`layout`](Self::layout).
    #[allow(clippy::too_many_arguments)]
    fn layout_wrapped(
        &mut self,
        size_px: (u32, u32),
        scale: f32,
        font: &FontConfig,
        colors: &ViewColors,
        scroll: &mut (f32, f32),
        follow_caret: bool,
        metrics: &mut dyn Metrics,
    ) -> TextViewFrame {
        self.sync_highlighter();
        let wrap_cols = self.view.settings().wrap_width;
        let view = &self.view;
        let hl = &mut self.highlights;
        let n = view.buffer().line_count();
        let params = wrap::Params {
            size_px,
            scale,
            font,
            colors,
            wrap_cols,
            preedit: self.preedit.as_ref(),
            fold_buttons: self.fold_buttons,
            gutter: self.show_gutter,
            fold_hover: self.fold_hover,
            extras: &self.last_phantom_extras,
        };
        wrap::layout(
            view,
            &mut |r| hl.spans(r, n),
            &mut self.wrap_anchor,
            params,
            scroll,
            follow_caret,
            metrics,
        )
    }

    /// Applies the on-save settings as undoable edits:
    /// `trim_trailing_white_space_on_save` (`true` / `"all"`, or
    /// `"not_on_caret"`; `false` / `"none"` do nothing) and
    /// `ensure_newline_at_eof_on_save`. Read-only views are left alone.
    pub fn apply_save_settings(&mut self) {
        if self.read_only {
            return;
        }
        let (trim, eof) = match self.settings() {
            Some(st) => (
                st.get("trim_trailing_white_space_on_save"),
                st.get_bool("ensure_newline_at_eof_on_save", false),
            ),
            None => return,
        };
        let trim = match trim {
            Some(Value::Bool(true)) => Some(false),
            Some(Value::String(s)) if s == "all" => Some(false),
            Some(Value::String(s)) if s == "not_on_caret" => Some(true),
            _ => None,
        };
        if let Some(not_on_caret) = trim {
            self.run_command(
                "trim_trailing_white_space",
                &serde_json::json!({ "not_on_caret": not_on_caret }),
            );
        }
        let buf = self.view.buffer();
        let len = buf.len();
        if eof && len > 0 && buf.substr(Region::new(len - 1, len)) != "\n" {
            self.run_command("append", &serde_json::json!({ "characters": "\n" }));
        }
    }

    /// Save to the current path. Errors if there is none. An image sheet
    /// is never written (its empty buffer is not the file's content).
    pub fn save(&mut self) -> io::Result<()> {
        if self.image_sheet {
            return Ok(());
        }
        match self.path.clone() {
            Some(p) => self.save_as(&p),
            None => Err(io::Error::other("document has no path")),
        }
    }

    /// Save to `path` (atomically) and adopt it as the document's path.
    pub fn save_as(&mut self, path: &Path) -> io::Result<()> {
        if self.image_sheet {
            return Err(io::Error::other("an image sheet cannot be saved"));
        }
        let bytes = bio::save_bytes(self.view.buffer(), &self.format);
        atomic_write(path, &bytes)?;
        let renamed = self.path.as_deref() != Some(path);
        self.path = Some(path.to_path_buf());
        self.view
            .set_file_path(Some(path.to_string_lossy().into_owned()));
        self.view.mark_saved();
        if renamed {
            let text = self.view.buffer().text();
            let id = detect_syntax(&self.syntaxes, Some(path), &text);
            if id != self.syntax {
                self.syntax = id;
                if let Some(st) = &self.settings {
                    st.set_syntax(Some(self.syntaxes.name(id)));
                }
                self.highlights.reset(
                    &self.syntaxes,
                    id,
                    &self.scheme,
                    self.view.buffer().snapshot(),
                );
                self.apply_language();
            }
        }
        Ok(())
    }
}

/// Syntax from the path, else the first line, else plain text.
pub fn detect_syntax(syntaxes: &Syntaxes, path: Option<&Path>, text: &str) -> SyntaxId {
    path.and_then(|p| syntaxes.for_path(p))
        .or_else(|| syntaxes.for_first_line(text.lines().next().unwrap_or("")))
        .unwrap_or_else(|| syntaxes.plain_text())
}

/// Write `bytes` to `path` via a temp file in the same directory + rename.
/// Symlinks are followed and existing permissions kept.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let target = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let dir = match target.parent() {
        Some(d) if !d.as_os_str().is_empty() => d.to_path_buf(),
        _ => PathBuf::from("."),
    };
    let name = target
        .file_name()
        .map_or_else(|| "file".into(), |n| n.to_string_lossy().into_owned());
    let tmp = dir.join(format!(".{name}.hl-tmp-{}", std::process::id()));
    let result = (|| {
        fs::write(&tmp, bytes)?;
        if let Ok(meta) = fs::metadata(&target) {
            fs::set_permissions(&tmp, meta.permissions())?;
        }
        fs::rename(&tmp, &target)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// Longest name (in chars) an unsaved buffer takes from its first line.
const UNTITLED_NAME_MAX: usize = 50;

/// The name of a buffer without a file: its first line, trimmed and cut to
/// [`UNTITLED_NAME_MAX`] characters, or `untitled` when that is blank.
fn untitled_name(view: &View) -> String {
    let buf = view.buffer();
    let line = buf.line_region(0);
    // Only the start of a (possibly huge) first line is read.
    let end = line.b.min(line.a + UNTITLED_NAME_MAX * 4);
    let text = buf.substr(hl_text::Region::new(line.a, end));
    let name: String = text.trim().chars().take(UNTITLED_NAME_MAX).collect();
    let name = name.trim_end();
    if name.is_empty() {
        "untitled".to_string()
    } else {
        name.to_string()
    }
}

/// Whether `path` names an image that opens in an image sheet rather than
/// as text: a `.png`, `.jpg`/`.jpeg`, `.gif` or `.svg` file (by extension,
/// like Sublime).
pub fn is_image_path(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
        matches!(
            e.to_ascii_lowercase().as_str(),
            "png" | "jpg" | "jpeg" | "gif" | "svg"
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn doc(text: &str, name: &str) -> Document {
        let syn = Arc::new(Syntaxes::with_defaults());
        let path = std::env::temp_dir().join(format!("hl-doc-test-{}-{name}", std::process::id()));
        fs::write(&path, text).unwrap();
        let d = Document::open(&path, syn, ColorScheme::default_dark()).unwrap();
        let _ = fs::remove_file(&path);
        d
    }

    fn all_spans(d: &mut Document) -> Vec<Vec<hl_style::StyledSpan>> {
        d.sync_highlighter();
        let n = d.view.buffer().line_count();
        d.highlights.spans(0..n, n);
        assert!(d.wait_highlighted());
        d.highlights.spans(0..n, n)
    }

    fn fresh_spans(d: &Document) -> Vec<Vec<hl_style::StyledSpan>> {
        let buf = d.view.buffer();
        hl_syntax::Highlighter::new(&d.syntaxes, d.syntax, &d.scheme)
            .highlight_lines(buf, 0..buf.line_count())
    }

    #[test]
    fn syntax_detection() {
        let d = doc("fn main() {}\n", "a.rs");
        assert_eq!(d.syntax_name(), "Rust");
        let d = doc("#!/usr/bin/env python\nx = 1\n", "script");
        assert_eq!(d.syntax_name(), "Python");
        let d = doc("hello", "plain.zzz");
        assert_eq!(d.syntax_name(), "Plain Text");
    }

    #[test]
    fn multi_change_highlighting_matches_fresh() {
        let mut d = doc("fn a() {}\nfn b() {}\nfn c() {}\n/* x */\n", "m.rs");
        let _ = all_spans(&mut d);
        // Multi-cursor: caret at the start of every line, type "/*".
        d.view.run_command("select_all", &Value::Null);
        d.run_command("split_selection_into_lines", &Value::Null);
        d.run_command("move", &json!({"by":"characters","forward":false}));
        d.run_command("insert", &json!({"characters":"/*"}));
        let got = all_spans(&mut d);
        assert_eq!(got, fresh_spans(&d));
        d.run_command("undo", &Value::Null);
        let got = all_spans(&mut d);
        assert_eq!(got, fresh_spans(&d));
    }

    #[test]
    fn save_roundtrip_and_title() {
        let syn = Arc::new(Syntaxes::with_defaults());
        let path = std::env::temp_dir().join(format!("hl-save-test-{}.txt", std::process::id()));
        let mut d = Document::open(&path, syn, ColorScheme::default_dark()).unwrap();
        assert!(d.title().ends_with("— Hyperlime"));
        assert!(!d.title().starts_with('•'));
        d.run_command("insert", &json!({"characters":"hi\n"}));
        assert!(d.title().starts_with("• "));
        d.save().unwrap();
        assert!(!d.title().starts_with('•'));
        assert_eq!(fs::read_to_string(&path).unwrap(), "hi\n");
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn crlf_is_preserved() {
        let syn = Arc::new(Syntaxes::with_defaults());
        let path = std::env::temp_dir().join(format!("hl-crlf-test-{}.txt", std::process::id()));
        fs::write(&path, "a\r\nb\r\n").unwrap();
        let mut d = Document::open(&path, syn, ColorScheme::default_dark()).unwrap();
        d.run_command("insert", &json!({"characters":"x"}));
        d.save().unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"xa\r\nb\r\n");
        let _ = fs::remove_file(&path);
    }
}

/// The scroll bar thumb's opacity when fully shown.
pub const SCROLLBAR_ALPHA: u8 = hl_ui::scrollbar::ALPHA;

/// The geometry of an overlay scroll bar (physical px, view coordinates).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Scrollbar {
    /// Left edge of the thumb.
    pub x: f32,
    /// Thumb width.
    pub width: f32,
    /// Where clicks start counting as on the bar.
    pub hit_left: f32,
    /// Height of the track (the view).
    pub track_h: f32,
    /// Height of the thumb.
    pub thumb_h: f32,
    /// The largest top line (fractional displayed lines).
    pub max_top: f32,
    /// The frame's top line.
    pub top: f32,
}

impl Scrollbar {
    fn new(size_px: (u32, u32), scale: f32, max_top: f32, view_lines: f32, top: f32) -> Self {
        let width = (7.0 * scale).round();
        let margin = (2.0 * scale).round();
        let x = size_px.0 as f32 - margin - width;
        let track_h = size_px.1 as f32;
        let thumb_h = (track_h * view_lines / (max_top + view_lines))
            .max((24.0 * scale).round())
            .min(track_h);
        Self {
            x,
            width,
            hit_left: x - (4.0 * scale).round(),
            track_h,
            thumb_h,
            max_top,
            top,
        }
    }

    /// The thumb's top for the view's top line `top`.
    pub fn thumb_top(&self, top: f32) -> f32 {
        let free = (self.track_h - self.thumb_h).max(0.0);
        (top / self.max_top).clamp(0.0, 1.0) * free
    }

    /// The top line for a thumb top at `y`.
    pub fn top_for(&self, y: f32) -> f32 {
        let free = (self.track_h - self.thumb_h).max(1.0);
        (y / free).clamp(0.0, 1.0) * self.max_top
    }
}
