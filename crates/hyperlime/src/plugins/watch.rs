//! Editor events for plugins, found by comparing snapshots: after each input
//! the [`Watcher`] looks at every window and view and reports what changed
//! since the previous look as `event` notifications (`on_new`, `on_load`,
//! `on_text_changed` (with the changes), `on_modified`,
//! `on_selection_modified`, `on_activated`, `on_post_save`,
//! `on_close`, `on_new_window`, …). This needs no hooks in the editing code
//! and costs a few comparisons per view.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};

use super::{Workspace, split_view_id, view_id};
use crate::session::Session;

#[derive(Debug, Clone, PartialEq, Eq)]
struct ViewSnap {
    change_count: u64,
    sel: Vec<(usize, usize)>,
    dirty: bool,
    path: Option<std::path::PathBuf>,
}

fn snap_session(s: &Session) -> BTreeMap<u64, ViewSnap> {
    // Tab documents and the hidden ones (output panels), so panel views get
    // on_new / on_modified / on_selection_modified / on_close too.
    s.doc_ids()
        .into_iter()
        .filter(|&d| s.is_text_sheet(d))
        .chain(s.hidden_doc_ids())
        .filter_map(|d| {
            let doc = s.document(d)?;
            let v = doc.view();
            Some((
                view_id(s.key(), d),
                ViewSnap {
                    change_count: v.buffer().change_count(),
                    sel: v
                        .selection()
                        .regions()
                        .iter()
                        .map(|r| (r.region.a, r.region.b))
                        .collect(),
                    dirty: v.is_dirty(),
                    path: doc.path().map(std::path::Path::to_path_buf),
                },
            ))
        })
        .collect()
}

/// The previous look at the workspace.
#[derive(Debug, Default)]
pub struct Watcher {
    windows: BTreeSet<u64>,
    views: Views,
    /// The focused view (active view of the most recently focused window).
    active: Option<u64>,
    /// Each view's text at the last look, to report `on_text_changed` with
    /// positions in the text before each change.
    texts: BTreeMap<u64, hl_buffer::BufferSnapshot>,
}

fn buffer_of(ws: &dyn Workspace, id: u64) -> Option<&hl_buffer::Buffer> {
    let (k, d) = split_view_id(id);
    Some(ws.session_ref(k)?.document(d)?.view().buffer())
}

fn position(snap: &hl_buffer::BufferSnapshot, pt: usize) -> Value {
    let (row, col, col_utf16, col_utf8) = snap.position(pt);
    json!({"pt": pt, "row": row, "col": col, "col_utf16": col_utf16, "col_utf8": col_utf8})
}

/// The `on_text_changed` changes that turn `old` into `buf`, replaying the
/// buffer's log on `old` (which ends up equal to `buf`'s text). A buffer
/// whose log restarted (reloaded) is reported as one whole replacement.
fn text_changes(old: &mut hl_buffer::BufferSnapshot, buf: &hl_buffer::Buffer) -> Vec<Value> {
    let from = old.version();
    let mut out = Vec::new();
    if buf.change_count() < from {
        let end = old.len();
        let text = buf.text();
        out.push(json!({
            "a": position(old, 0),
            "b": position(old, end),
            "str": text,
            "len_utf16": old.text().encode_utf16().count(),
            "len_utf8": old.text().len(),
        }));
        *old = buf.snapshot();
        return out;
    }
    for (c, t) in buf.changes_since(from).iter().zip(buf.inserted_since(from)) {
        let removed = old.substr_range(c.pos, c.pos + c.removed);
        out.push(json!({
            "a": position(old, c.pos),
            "b": position(old, c.pos + c.removed),
            "str": &**t,
            "len_utf16": removed.encode_utf16().count(),
            "len_utf8": removed.len(),
        }));
        old.apply(*c, t);
    }
    out
}

/// Views by id, with their window key.
type Views = BTreeMap<u64, (u64, ViewSnap)>;

fn look(ws: &dyn Workspace) -> (Vec<u64>, Views, Option<u64>) {
    let keys = ws.window_keys();
    let mut views = BTreeMap::new();
    for &k in &keys {
        if let Some(s) = ws.session_ref(k) {
            for (id, snap) in snap_session(s) {
                views.insert(id, (k, snap));
            }
        }
    }
    let active = keys
        .first()
        .and_then(|&k| ws.session_ref(k))
        .filter(|s| s.is_text_sheet(s.active_id()))
        .map(|s| view_id(s.key(), s.active_id()));
    (keys, views, active)
}

fn ev(name: &str, view: Option<u64>, window: u64) -> Value {
    let mut v = json!({"name": name, "window_id": window});
    if let Some(id) = view {
        v["view_id"] = json!(id);
    }
    v
}

impl Watcher {
    /// Takes the current state as the baseline without reporting anything.
    pub fn reset(&mut self, ws: &dyn Workspace) {
        let (keys, views, active) = look(ws);
        self.texts = views
            .keys()
            .filter_map(|&id| Some((id, buffer_of(ws, id)?.snapshot())))
            .collect();
        self.windows = keys.into_iter().collect();
        self.views = views;
        self.active = active;
    }

    /// What changed since the last call, as `event` params, in the order
    /// plugins should see it.
    pub fn diff(&mut self, ws: &dyn Workspace) -> Vec<Value> {
        let (keys, views, active) = look(ws);
        let mut out = Vec::new();
        for &k in &keys {
            if !self.windows.contains(&k) {
                out.push(ev("on_new_window", None, k));
            }
        }
        for (&id, (k, snap)) in &views {
            match self.views.get(&id) {
                None => {
                    if let Some(b) = buffer_of(ws, id) {
                        self.texts.insert(id, b.snapshot());
                    }
                    let name = if snap.path.is_some() {
                        "on_load"
                    } else {
                        "on_new"
                    };
                    out.push(ev(name, Some(id), *k));
                }
                Some((_, old)) => {
                    if old.change_count != snap.change_count {
                        if let Some(buf) = buffer_of(ws, id) {
                            let prev = self.texts.entry(id).or_insert_with(|| buf.snapshot());
                            let changes = text_changes(prev, buf);
                            if !changes.is_empty() {
                                let mut e = ev("on_text_changed", Some(id), *k);
                                e["changes"] = Value::Array(changes);
                                e["change_count"] = json!(snap.change_count);
                                out.push(e);
                            }
                        }
                        out.push(ev("on_modified", Some(id), *k));
                    }
                    if old.sel != snap.sel {
                        out.push(ev("on_selection_modified", Some(id), *k));
                    }
                    // dirty -> clean means saved (the only mark_saved caller
                    // is Document::save_as); on_pre_save may have edited the
                    // buffer on the way, hence the change_count change.
                    let saved = (old.dirty && !snap.dirty)
                        || (old.path != snap.path && snap.path.is_some() && !snap.dirty);
                    if saved {
                        out.push(ev("on_post_save", Some(id), *k));
                    }
                }
            }
        }
        if active != self.active {
            if let Some(old) = self.active
                && let Some((k, _)) = self.views.get(&old)
                && views.contains_key(&old)
            {
                out.push(ev("on_deactivated", Some(old), *k));
            }
            if let Some(new) = active
                && let Some((k, _)) = views.get(&new)
            {
                out.push(ev("on_activated", Some(new), *k));
            }
        }
        for (&id, (k, _)) in &self.views {
            if !views.contains_key(&id) {
                out.push(ev("on_close", Some(id), *k));
                self.texts.remove(&id);
            }
        }
        for &k in &self.windows {
            if !keys.contains(&k) {
                out.push(ev("on_pre_close_window", None, k));
            }
        }
        self.windows = keys.into_iter().collect();
        self.views = views;
        self.active = active;
        out
    }
}
