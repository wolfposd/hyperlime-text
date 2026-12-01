//! A document: view, highlighter, path, file format, syntax and the
//! decorations plugins put on it (`view.set_status` / `view.add_regions`).

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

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
}

/// What a document needs to measure wrapped rows while running a command:
/// the text metrics plus the geometry of the window showing it. Set by the
/// window before dispatching commands (see [`Document::set_layout_env`]).
#[derive(Clone)]
pub struct LayoutEnv {
    /// Text measurement (the window's renderer).
    pub metrics: Rc<RefCell<dyn Metrics>>,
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
    /// Display name of a scratch document (Find Results); no save prompts.
    scratch_name: Option<String>,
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
    /// `view.set_status` entries, shown in the status bar sorted by key.
    plugin_statuses: BTreeMap<String, String>,
    /// `view.add_regions` sets by key, mapped forward lazily.
    plugin_regions: BTreeMap<String, PluginRegions>,
}

impl std::fmt::Debug for Document {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Document")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl Document {
    /// An empty untitled document.
    pub fn untitled(syntaxes: Arc<Syntaxes>, scheme: ColorScheme) -> Self {
        Self::from_parts(syntaxes, scheme, None, "", FileFormat::default())
    }

    /// Open `path`. A missing file gives an empty buffer that saves to
    /// `path`; other I/O errors are returned.
    pub fn open(path: &Path, syntaxes: Arc<Syntaxes>, scheme: ColorScheme) -> io::Result<Self> {
        match bio::load_file(path, bio::default_fallback()) {
            Ok((buffer, format)) => Ok(Self::from_parts(
                syntaxes,
                scheme,
                Some(path.to_path_buf()),
                &buffer.text(),
                format,
            )),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Self::from_parts(
                syntaxes,
                scheme,
                Some(path.to_path_buf()),
                "",
                FileFormat::default(),
            )),
            Err(e) => Err(e),
        }
    }

    /// Opens `path` with this document's syntaxes and colour scheme.
    pub fn open_like(&self, path: &Path) -> io::Result<Self> {
        Self::open(path, self.syntaxes.clone(), self.scheme.clone())
    }

    fn from_parts(
        syntaxes: Arc<Syntaxes>,
        scheme: ColorScheme,
        path: Option<PathBuf>,
        text: &str,
        format: FileFormat,
    ) -> Self {
        let view = View::with_text(text);
        let id = detect_syntax(&syntaxes, path.as_deref(), text);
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
            scratch_name: None,
            fold_buttons: true,
            fold_hover: false,
            minimap_setting: true,
            minimap_override: None,
            minimap_layout: None,
            plugin_statuses: BTreeMap::new(),
            plugin_regions: BTreeMap::new(),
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
        let mut d = Self::from_parts(syntaxes, scheme, None, text, FileFormat::default());
        d.scratch_name = Some(name.to_string());
        d
    }

    /// True for scratch documents.
    pub fn is_scratch(&self) -> bool {
        self.scratch_name.is_some()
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
            &text,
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

    /// The layered settings handle, once attached.
    pub fn settings(&self) -> Option<&hl_settings::ViewSettings> {
        self.settings.as_ref()
    }

    /// Attaches the layered settings handle (its syntax layer should be this
    /// document's syntax name) and applies it to the view.
    pub fn attach_settings(&mut self, settings: hl_settings::ViewSettings) {
        settings.set_syntax(Some(self.syntax_name()));
        self.settings = Some(settings);
        self.apply_settings();
    }

    /// Copies the resolved settings into the editing model and the
    /// presentation flags. Returns true if anything changed.
    pub fn apply_settings(&mut self) -> bool {
        let Some(s) = &self.settings else {
            return false;
        };
        let defaults = hl_view::ViewSettings::default();
        let seps = s.get_str("word_separators", &defaults.word_separators);
        let want = hl_view::ViewSettings {
            tab_size: (s.get_u64("tab_size", defaults.tab_size as u64) as usize).max(1),
            translate_tabs_to_spaces: s.get_bool(
                "translate_tabs_to_spaces",
                defaults.translate_tabs_to_spaces,
            ),
            auto_indent: s.get_bool("auto_indent", defaults.auto_indent),
            word_separators: seps,
            word_wrap: s.get_bool("word_wrap", defaults.word_wrap),
            wrap_width: s.get_u64("wrap_width", 0) as usize,
            viewport_lines: self.view.settings().viewport_lines,
            // Language-specific fields come from syntax metadata, not from
            // settings: keep whatever the document set.
            ..self.view.settings().clone()
        };
        let highlight_line = s.get_bool("highlight_line", true);
        let scroll_past_end = s.get_bool("scroll_past_end", true);
        let match_brackets = s.get_bool("match_brackets", true);
        let mut changed = false;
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
        if let Some(n) = &self.scratch_name {
            return n.clone();
        }
        if let Some(n) = self.path.as_ref().and_then(|p| p.file_name()) {
            return n.to_string_lossy().into();
        }
        // Like Sublime: an unsaved buffer is named after its first line.
        untitled_name(&self.view)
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

    /// Run a command and feed the resulting changes to the highlighter.
    /// With `word_wrap` on and a [`LayoutEnv`] set, motion follows the
    /// wrapped rows.
    pub fn run_command(&mut self, name: &str, args: &Value) -> CommandResult {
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
            ..vp.clone()
        };
        frame::build_frame(view, &vp, &mut |r| {
            hl.spans_filtered(r, n, |l| !idx.is_hidden(l) || idx.is_hidden_end(l))
        })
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
        f
    }

    /// Adds the minimap to a built frame.
    fn attach_minimap(&mut self, f: &mut TextViewFrame, colors: &ViewColors, scale: f32) {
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
        self.view.settings_mut().viewport_lines = ((h / lh).floor() as usize).max(1);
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
            return f;
        }
        let idx = self.view.fold_index();
        if let Some(a) = self.wrap_anchor.take() {
            // Leaving word wrap: keep the top line.
            *scroll = (0.0, idx.visible_index(a.line) as f32 * lh);
        }
        let n = idx.visible_count(self.view.buffer().line_count());
        if follow_caret {
            let vis = idx.visible_index(self.view.caret_line());
            scroll.1 = frame::scroll_y_to_reveal(vis, scroll.1, lh, h);
        }
        scroll.1 = if self.scroll_past_end {
            frame::clamp_scroll_y(scroll.1, n, lh, h)
        } else {
            scroll.1.clamp(0.0, (n as f32 * lh - h).max(0.0))
        };
        let vp = Viewport {
            size_px,
            scale_factor,
            font,
            colors,
            scroll_px: *scroll,
            gutter: true,
            preedit: None,
            fold_buttons: false,
            fold_hover: false,
        };
        let mut f = self.build_frame(&vp);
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

    /// `view.add_regions`: store the set `key`. The regions are mapped
    /// forward through later edits (lazily, on read).
    pub fn add_plugin_regions(
        &mut self,
        key: String,
        regions: Vec<Region>,
        scope: String,
        icon: String,
        flags: u32,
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
            },
        );
    }

    /// `view.erase_regions`.
    pub fn erase_plugin_regions(&mut self, key: &str) {
        self.plugin_regions.remove(key);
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
    fn apply_line_highlight(&mut self, f: &mut TextViewFrame) {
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
            fold_hover: self.fold_hover,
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

    /// Save to the current path. Errors if there is none.
    pub fn save(&mut self) -> io::Result<()> {
        match self.path.clone() {
            Some(p) => self.save_as(&p),
            None => Err(io::Error::other("document has no path")),
        }
    }

    /// Save to `path` (atomically) and adopt it as the document's path.
    pub fn save_as(&mut self, path: &Path) -> io::Result<()> {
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
