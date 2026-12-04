//! Output panels: hidden scratch documents shown in the window's bottom
//! panel area as real editor views (`window.create_output_panel` and the
//! built-in build output panel `exec`).
//!
//! A panel is a [`Document`] without a tab: reachable by view id (plugins
//! edit and read it), never in `window.views()`, shown by
//! `show_panel {"panel": "output.NAME"}`. The shell renders the shown
//! panel's document in the panel area; the `result_*` view settings of the
//! panel drive `next_result` / `prev_result` and double-click navigation.

use std::collections::HashMap;
use std::path::Path;

use hl_build::{BuildError, parse_errors_with_lines};
use hl_text::Region;
use serde_json::json;

use super::Session;
use crate::window::DocId;

/// One output panel (`window.create_output_panel`): its document and
/// whether `window.panels()` lists it.
#[derive(Clone, Copy, Debug)]
pub struct PanelEntry {
    /// The panel's hidden document.
    pub id: DocId,
    /// Unlisted panels exist but are not in `window.panels()`.
    pub unlisted: bool,
}

impl Session {
    /// `window.create_output_panel`: a hidden scratch document named `name`
    /// (no tab, not in `window.views()`), shown while its panel is visible.
    /// Returns its id; an existing panel of that name is returned as is.
    pub fn create_output_panel(&mut self, name: &str, unlisted: bool) -> DocId {
        if let Some(e) = self.panels.get(name) {
            return e.id;
        }
        let mut doc = self.new_scratch_doc(name, "");
        // Output panels are written by code, often a line at a time (the
        // console, build output); undo steps for that would only pile up.
        doc.view_mut().set_undo_limit(Some(0));
        let id = self.add_hidden_doc(doc);
        self.panels
            .insert(name.to_owned(), PanelEntry { id, unlisted });
        id
    }

    /// The document of the output panel `name`, if it exists
    /// (`window.find_output_panel`).
    pub fn find_output_panel(&self, name: &str) -> Option<DocId> {
        self.panels.get(name).map(|e| e.id)
    }

    /// `window.destroy_output_panel`: drops the panel and its document.
    /// Returns the removed document, if any.
    pub fn destroy_output_panel(&mut self, name: &str) -> Option<DocId> {
        let e = self.panels.remove(name)?;
        self.remove_hidden_doc(e.id);
        if self.build.result_panel == Some(e.id) {
            self.build.result_panel = self.build.exec;
        }
        Some(e.id)
    }

    /// `window.panels`: the listed panels, as `"output.NAME"`, sorted.
    pub fn panel_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .panels
            .iter()
            .filter(|(_, e)| !e.unlisted)
            .map(|(n, _)| format!("output.{n}"))
            .collect();
        names.sort();
        names
    }

    /// The panel name (`"exec"`) whose document is `id`, if any
    /// (`view.element`).
    pub fn panel_name_of(&self, id: DocId) -> Option<String> {
        self.panels
            .iter()
            .find(|(_, e)| e.id == id)
            .map(|(n, _)| n.clone())
    }

    /// Every hidden document (output panels), for the event watcher.
    pub fn hidden_doc_ids(&self) -> Vec<DocId> {
        self.parked
            .keys()
            .copied()
            .filter(|id| !self.window.contains(*id))
            .collect()
    }

    /// Builds the frame of the hidden document `id` (an output panel) at
    /// `size_px`, with its own scroll position. Panels never show a minimap.
    pub fn layout_doc(
        &mut self,
        id: DocId,
        size_px: (u32, u32),
        scale: f32,
        follow: bool,
        metrics: &mut dyn crate::frame::Metrics,
    ) -> Option<hl_render::TextViewFrame> {
        if id == self.active_id {
            return None;
        }
        let p = self.parked.get_mut(&id)?;
        p.doc.set_minimap_override(Some(false));
        let font = self.font.clone();
        let colors = p.doc.colors();
        Some(p.doc.layout(
            size_px,
            scale,
            &font,
            &colors,
            &mut p.scroll,
            follow,
            metrics,
        ))
    }

    /// Waits until the highlighter delivered the visible lines of the
    /// hidden document `id` (snapshots). True if new spans arrived.
    pub fn wait_doc_highlighted(&mut self, id: DocId) -> bool {
        if id == self.active_id {
            return self.doc.wait_highlighted();
        }
        self.parked
            .get_mut(&id)
            .is_some_and(|p| p.doc.wait_highlighted())
    }

    /// Tells the document `id` how the window measures text (wrap-aware
    /// motion), like [`Session::update_layout_env`] for the active one.
    pub fn set_doc_layout_env(&mut self, id: DocId, env: Option<crate::document::LayoutEnv>) {
        if id == self.active_id {
            self.doc.set_layout_env(env);
        } else if let Some(p) = self.parked.get_mut(&id) {
            p.doc.set_layout_env(env);
        }
    }

    /// The panel whose `result_*` navigation `next_result` / `prev_result`
    /// use: the shown output panel, else the build panel (`exec`).
    pub fn current_result_panel(&self) -> Option<DocId> {
        self.build
            .result_panel
            .filter(|id| self.document(*id).is_some())
    }

    /// Points `next_result` / `prev_result` at `id` (the shell does this when
    /// a panel is shown; `None` falls back to the build panel).
    pub fn set_result_panel(&mut self, id: Option<DocId>) {
        self.build.result_panel = id;
    }

    /// The parsed results of the panel document `id`, from its
    /// `result_file_regex` / `result_line_regex` / `result_base_dir` view
    /// settings, each paired with the 0-based line it was found on.
    pub fn panel_errors(&self, id: DocId) -> Vec<(usize, BuildError)> {
        let Some(doc) = self.document(id) else {
            return Vec::new();
        };
        let Some(vs) = doc.settings() else {
            return Vec::new();
        };
        let file_re = vs.get_str("result_file_regex", "");
        if file_re.is_empty() {
            return Vec::new();
        }
        let line_re = vs.get_str("result_line_regex", "");
        let base = vs.get_str("result_base_dir", "");
        let text = doc.view().buffer().text();
        let lines: Vec<String> = text
            .split('\n')
            .map(|l| l.strip_suffix('\r').unwrap_or(l).to_string())
            .collect();
        parse_errors_with_lines(
            &lines,
            file_re.as_str(),
            (!line_re.is_empty()).then_some(line_re.as_str()),
            (!base.is_empty()).then(|| Path::new(&base)),
        )
        .unwrap_or_default()
    }

    /// Appends one output line to the build panel's document (native edit:
    /// read-only panels still accept the build runner's own writes).
    pub(super) fn append_panel_line(&mut self, id: DocId, line: &str) {
        let Some(doc) = self.document_mut(id) else {
            return;
        };
        let len = doc.view().buffer().len();
        doc.view_mut().begin_edit("build output");
        doc.view_mut()
            .edit_replace(Region::new(len, len), &format!("{line}\n"));
        doc.view_mut().end_edit();
        doc.sync_highlighter();
    }

    /// Brings the console panel (created on first use, read-only, no gutter)
    /// up to date with the console log. True if lines were added.
    pub fn sync_console(&mut self) -> bool {
        let id = match self.find_output_panel("console") {
            Some(id) => id,
            None => {
                let id = self.create_output_panel("console", true);
                if let Some(doc) = self.document_mut(id) {
                    doc.set_read_only(true);
                    if let Some(vs) = doc.settings().cloned() {
                        vs.set("gutter", json!(false));
                        vs.set("line_numbers", json!(false));
                        vs.set("word_wrap", json!(false));
                    }
                    doc.apply_settings();
                }
                id
            }
        };
        let (lines, total) = crate::console::since(self.console_synced);
        self.console_synced = total;
        if lines.is_empty() {
            return false;
        }
        let Some(doc) = self.document_mut(id) else {
            return false;
        };
        // One edit for all new lines (not one per line), then trim the top
        // so the panel never holds more than the log does.
        let mut text = lines.join("\n");
        text.push('\n');
        let len = doc.view().buffer().len();
        doc.view_mut().begin_edit("console");
        doc.view_mut().edit_replace(Region::new(len, len), &text);
        let count = doc.view().buffer().line_count();
        if count > crate::console::MAX_LINES + 1 {
            let cut = doc
                .view()
                .buffer()
                .line_region(count - 1 - crate::console::MAX_LINES)
                .a;
            doc.view_mut().edit_replace(Region::new(0, cut), "");
        }
        doc.view_mut().end_edit();
        doc.sync_highlighter();
        // The caret stays where the user put it: the shell keeps the view at
        // the end while it is there (see `Shell::panel_follow`).
        true
    }

    /// Clears the build panel's document and sets its view settings from
    /// the running build system: `result_file_regex` / `result_line_regex` /
    /// `result_base_dir` drive result navigation, and output panels show no
    /// gutter or line numbers.
    pub(super) fn reset_exec_panel(
        &mut self,
        id: DocId,
        file_regex: &str,
        line_regex: &str,
        base_dir: &str,
    ) {
        let Some(doc) = self.document_mut(id) else {
            return;
        };
        doc.set_read_only(true);
        let len = doc.view().buffer().len();
        doc.view_mut().begin_edit("build");
        doc.view_mut().edit_replace(Region::new(0, len), "");
        doc.view_mut().end_edit();
        doc.view_mut()
            .set_selection(hl_selection::Selection::from_regions([Region::point(0)]));
        if let Some(vs) = doc.settings().cloned() {
            vs.set("result_file_regex", json!(file_regex));
            vs.set("result_line_regex", json!(line_regex));
            vs.set("result_base_dir", json!(base_dir));
            vs.set("gutter", json!(false));
            vs.set("line_numbers", json!(false));
        }
        doc.apply_settings();
        doc.sync_highlighter();
    }
}

/// The panels map's type, kept next to the registry.
pub type Panels = HashMap<String, PanelEntry>;
