//! Shell parts of projects and workspaces: Quick Switch Project, and the
//! hand-over of the find panel's history for snapshots.

use hl_ui::widgets::find_panel::FindPanel;
use hl_ui::widgets::quick_panel::{QuickPanel, QuickPanelItem};
use serde_json::json;

use super::{GotoQuery, Overlay, OverlayKind, Shell, Target};
use crate::workspace::WindowSnapshot;

impl Shell {
    /// The state of this window for a workspace file or the hot exit
    /// session (the find panel's history included).
    pub fn capture_window(&mut self, include_unsaved: bool) -> WindowSnapshot {
        let history = FindPanel::history(&self.ui, self.n.find);
        self.session.set_find_history(history);
        self.session.capture_window(include_unsaved)
    }

    /// Fills the find panel's history from what the session restored.
    pub(super) fn load_find_history(&mut self) {
        for p in self.session.find_history().to_vec() {
            FindPanel::push_history(&mut self.ui, self.n.find, &p);
        }
    }

    /// Quick Switch Project: the recent projects and folders in a quick
    /// panel; selecting one opens it (in this window if it is empty, else
    /// in a new one).
    pub(super) fn open_project_picker(&mut self) {
        self.hide_overlay();
        let recent = self.session.recent_entries();
        if recent.is_empty() {
            self.set_message("No recent projects".into());
            return;
        }
        let mut items = Vec::new();
        let mut targets = Vec::new();
        for r in recent {
            items.push(QuickPanelItem::new(r.label()));
            targets.push(Target::Command(
                "open_project_or_workspace".into(),
                json!({ "file": r.path }),
            ));
        }
        self.open_overlay(
            Overlay {
                kind: OverlayKind::Palette,
                panel: self.n.root,
                targets,
                query: String::new(),
                mode: GotoQuery::Files,
                entries: Vec::new(),
                picker: None,
                symbols: None,
                saved: None,
                previewed: false,
                input: None,
            },
            QuickPanel::new(items),
            "",
            "Switch project",
        );
    }
}
