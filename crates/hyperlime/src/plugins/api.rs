//! The plugin API: answers the host's requests (`docs/plugin-protocol.md`,
//! "Host → editor") against the open windows.
//!
//! [`serve`] dispatches on the method prefix to `app_*`, `settings_*`,
//! `window_*` and `view_*` handlers. Methods not implemented yet answer an
//! error naming the method, which the Python side raises.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use hl_text::Region;
use serde_json::{Map, Value, json};

use super::{ApiState, Workspace, split_view_id, view_id, view_ids};
use crate::document::Document;
use crate::shell::Shell;

type R = Result<Value, String>;

/// Answers one API request.
pub fn serve(ws: &mut dyn Workspace, st: &mut ApiState, method: &str, p: Value) -> R {
    let (ns, _) = method.split_once('.').unwrap_or((method, ""));
    match ns {
        "app" => app(ws, st, method, &p),
        "settings" => settings(ws, st, method, &p),
        "window" => window(ws, st, method, &p),
        "view" => view(ws, st, method, &p),
        _ => Err(format!("unknown method {method}")),
    }
}

// ---- params -------------------------------------------------------------------

fn s<'a>(p: &'a Value, k: &str) -> Result<&'a str, String> {
    p.get(k)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("missing string param {k}"))
}

fn u(p: &Value, k: &str) -> Result<u64, String> {
    p.get(k)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("missing integer param {k}"))
}

fn region(p: &Value, k: &str) -> Result<Region, String> {
    let v = p
        .get(k)
        .ok_or_else(|| format!("missing region param {k}"))?;
    region_of(v).ok_or_else(|| format!("bad region {v}"))
}

fn region_of(v: &Value) -> Option<Region> {
    match v {
        Value::Array(a) if a.len() == 2 => Some(Region::new(
            a[0].as_u64()? as usize,
            a[1].as_u64()? as usize,
        )),
        Value::Number(n) => {
            let p = n.as_u64()? as usize;
            Some(Region::point(p))
        }
        _ => None,
    }
}

fn reg(r: Region) -> Value {
    json!([r.a, r.b])
}

// ---- app --------------------------------------------------------------------------

fn any_shell(ws: &mut dyn Workspace) -> Result<&mut Shell, String> {
    let k = *ws.window_keys().first().ok_or("no window")?;
    ws.shell(k).ok_or_else(|| "no window".into())
}

fn app(ws: &mut dyn Workspace, st: &mut ApiState, m: &str, p: &Value) -> R {
    match m {
        "app.windows" => Ok(json!(ws.window_keys())),
        "app.active_window" => Ok(json!(ws.window_keys().first().copied().unwrap_or(0))),
        "app.run_command" => {
            let name = s(p, "name")?.to_owned();
            let args = p.get("args").cloned().unwrap_or(Value::Null);
            let sh = any_shell(ws)?;
            sh.run_command(&name, &args);
            st.touched.insert(sh.session.key());
            Ok(Value::Null)
        }
        "app.status_message" | "app.error_message" | "app.message_dialog" => {
            let msg = s(p, "message")?.to_owned();
            crate::app_event::log(&format!("plugin message: {msg}"));
            any_shell(ws)?.session.push_message(msg);
            Ok(Value::Null)
        }
        "app.get_clipboard" => Ok(json!(any_shell(ws)?.session.clipboard_get())),
        "app.set_clipboard" => {
            let t = s(p, "text")?.to_owned();
            any_shell(ws)?.session.clipboard_set(t);
            Ok(Value::Null)
        }
        "app.score_selector" => Ok(json!(hl_syntax::score_selector(
            s(p, "scope")?,
            s(p, "selector")?
        ))),
        "app.find_resources" => {
            let pat = s(p, "pattern")?;
            Ok(json!(any_shell(ws)?.session.packages().find_resources(pat)))
        }
        "app.load_resource" => {
            let name = s(p, "name")?;
            any_shell(ws)?
                .session
                .packages()
                .load_resource(name)
                .map(Value::String)
                .map_err(|e| e.to_string())
        }
        "app.log_commands" | "app.log_input" => Ok(Value::Null),
        _ => Err(format!("not implemented: {m}")),
    }
}

// ---- settings -----------------------------------------------------------------------

/// One settings object the API can read and write.
enum Target {
    View(hl_settings::ViewSettings),
    Named(hl_settings::NamedSettings),
}

impl Target {
    fn get(&self, k: &str) -> Option<Value> {
        match self {
            Target::View(v) => v.get(k),
            Target::Named(n) => n.get(k),
        }
    }
    fn has(&self, k: &str) -> bool {
        match self {
            Target::View(v) => v.has(k),
            Target::Named(n) => n.has(k),
        }
    }
    fn set(&self, k: &str, v: Value) {
        match self {
            Target::View(s) => s.set(k, v),
            Target::Named(n) => n.set(k, v),
        }
    }
    fn erase(&self, k: &str) {
        match self {
            Target::View(v) => v.erase(k),
            Target::Named(n) => n.erase(k),
        }
    }
    fn to_map(&self) -> Map<String, Value> {
        match self {
            Target::View(v) => v.to_map(),
            Target::Named(n) => {
                // Named settings have no bulk getter; resolve the user
                // payload's keys plus the merged ones we can see.
                let payload = n.save_payload();
                let mut m: Map<String, Value> =
                    serde_json::from_slice(&payload.bytes).unwrap_or_default();
                for (k, v) in m.iter_mut() {
                    if let Some(x) = n.get(k) {
                        *v = x;
                    }
                }
                m
            }
        }
    }
}

/// Named settings handles, kept alive so unsaved edits survive between
/// calls (the store only holds them weakly).
pub(super) type NamedCache = HashMap<String, hl_settings::NamedSettings>;

fn target(ws: &mut dyn Workspace, st: &mut ApiState, p: &Value) -> Result<Target, String> {
    let t = p.get("target").ok_or("missing target")?;
    if let Some(id) = t.get("view").and_then(Value::as_u64) {
        let doc = doc_ref(ws, id)?;
        return doc
            .settings()
            .cloned()
            .map(Target::View)
            .ok_or_else(|| "view has no settings".into());
    }
    if let Some(name) = t.get("file").and_then(Value::as_str) {
        let base = name
            .strip_suffix(".sublime-settings")
            .unwrap_or(name)
            .to_owned();
        if let Some(n) = st.named.get(&base) {
            return Ok(Target::Named(n.clone()));
        }
        let n = any_shell(ws)?.session.settings_store().load_settings(&base);
        st.named.insert(base, n.clone());
        return Ok(Target::Named(n));
    }
    Err(format!("unsupported settings target {t}"))
}

fn settings(ws: &mut dyn Workspace, st: &mut ApiState, m: &str, p: &Value) -> R {
    if m == "settings.save" {
        let base = s(p, "file")?;
        let base = base
            .strip_suffix(".sublime-settings")
            .unwrap_or(base)
            .to_owned();
        let sh = any_shell(ws)?;
        let user = sh.session.dirs().user();
        let n = st
            .named
            .entry(base.clone())
            .or_insert_with(|| sh.session.settings_store().load_settings(&base))
            .clone();
        n.save(&user).map_err(|e| e.to_string())?;
        return Ok(Value::Null);
    }
    let t = target(ws, st, p)?;
    match m {
        "settings.get" => Ok(t.get(s(p, "key")?).unwrap_or(Value::Null)),
        "settings.has" => Ok(json!(t.has(s(p, "key")?))),
        "settings.set" => {
            t.set(s(p, "key")?, p.get("value").cloned().unwrap_or(Value::Null));
            if let Some(id) = p["target"].get("view").and_then(Value::as_u64) {
                st.touched.insert(split_view_id(id).0);
            }
            Ok(Value::Null)
        }
        "settings.erase" => {
            t.erase(s(p, "key")?);
            Ok(Value::Null)
        }
        "settings.to_dict" => Ok(Value::Object(t.to_map())),
        _ => Err(format!("not implemented: {m}")),
    }
}

// ---- window -----------------------------------------------------------------------------

fn shell_for<'a>(ws: &'a mut dyn Workspace, p: &Value) -> Result<(u64, &'a mut Shell), String> {
    let k = u(p, "window_id")?;
    ws.shell(k)
        .map(|s| (k, s))
        .ok_or_else(|| format!("no window {k}"))
}

fn or_zero(v: Option<u64>) -> Value {
    json!(v.unwrap_or(0))
}

fn window(ws: &mut dyn Workspace, st: &mut ApiState, m: &str, p: &Value) -> R {
    let (key, sh) = shell_for(ws, p)?;
    let ses = &mut sh.session;
    let vid = |d| view_id(key, d);
    match m {
        "window.active_view" => Ok(json!(vid(ses.active_id()))),
        "window.views" => Ok(json!(view_ids(ses))),
        "window.num_groups" => Ok(json!(ses.window().groups.len())),
        "window.active_group" => Ok(json!(ses.window().active_group)),
        "window.active_view_in_group" => {
            let g = u(p, "group")? as usize;
            Ok(or_zero(ses.group_active(g).map(vid)))
        }
        "window.views_in_group" => {
            let g = u(p, "group")? as usize;
            let ids: Vec<u64> = ses
                .window()
                .groups
                .get(g)
                .map(|gr| gr.sheets.iter().map(|&d| vid(d)).collect())
                .unwrap_or_default();
            Ok(json!(ids))
        }
        "window.get_view_index" => {
            let (_, d) = split_view_id(u(p, "view_id")?);
            let pos = ses
                .window()
                .groups
                .iter()
                .enumerate()
                .find_map(|(g, gr)| gr.sheets.iter().position(|&x| x == d).map(|i| (g, i)));
            Ok(match pos {
                Some((g, i)) => json!([g, i]),
                None => json!([-1, -1]),
            })
        }
        "window.focus_view" => {
            let (_, d) = split_view_id(u(p, "view_id")?);
            ses.activate(d);
            st.touched.insert(key);
            Ok(Value::Null)
        }
        "window.focus_group" => {
            ses.focus_group(u(p, "group")? as usize);
            st.touched.insert(key);
            Ok(Value::Null)
        }
        "window.new_file" => {
            sh.run_command("new_file", &Value::Null);
            st.touched.insert(key);
            Ok(json!(vid(sh.session.active_id())))
        }
        "window.open_file" => {
            let raw = s(p, "path")?;
            let flags = p.get("flags").and_then(Value::as_u64).unwrap_or(0);
            let (path, pos) = if flags & ENCODED_POSITION != 0 {
                split_encoded(raw)
            } else {
                (PathBuf::from(raw), None)
            };
            if flags & TRANSIENT != 0 {
                ses.open_transient(&path);
            } else {
                ses.open_path(&path);
            }
            let d = ses.doc_for_path(&path).unwrap_or(ses.active_id());
            if let Some((row, col)) = pos
                && let Some(doc) = ses.document_mut(d)
            {
                let b = doc.view().buffer();
                let pt = b.text_point(row.saturating_sub(1), col.saturating_sub(1));
                doc.view_mut()
                    .set_selection(hl_selection::Selection::from_regions([Region::point(pt)]));
            }
            st.touched.insert(key);
            Ok(json!(vid(d)))
        }
        "window.find_open_file" => {
            let path = PathBuf::from(s(p, "path")?);
            Ok(or_zero(ses.doc_for_path(&path).map(vid)))
        }
        "window.run_command" => {
            let name = s(p, "name")?.to_owned();
            let args = p.get("args").cloned().unwrap_or(Value::Null);
            sh.run_command(&name, &args);
            st.touched.insert(key);
            Ok(Value::Null)
        }
        "window.folders" => Ok(json!(ses.window().folders)),
        "window.project_file_name" => Ok(ses.project().map_or(Value::Null, |pr| json!(pr.file))),
        "window.project_data" => Ok(ses
            .project()
            .map_or(Value::Null, |pr| Value::Object(pr.raw.clone()))),
        "window.extract_variables" => Ok(extract_variables(key, ses)),
        "window.status_message" => {
            ses.push_message(s(p, "message")?.to_owned());
            Ok(Value::Null)
        }
        _ => Err(format!("not implemented: {m}")),
    }
}

/// `sublime.ENCODED_POSITION` / `TRANSIENT` (values from `sublime.py`).
const ENCODED_POSITION: u64 = 1;
const TRANSIENT: u64 = 2;

/// `path:row:col` (or `path:row`) → path and 1-based position.
fn split_encoded(raw: &str) -> (PathBuf, Option<(usize, usize)>) {
    let parts: Vec<&str> = raw.rsplitn(3, ':').collect();
    match parts.as_slice() {
        [c, r, path] if r.parse::<usize>().is_ok() && c.parse::<usize>().is_ok() => (
            PathBuf::from(path),
            Some((r.parse().unwrap_or(1), c.parse().unwrap_or(1))),
        ),
        [r, path, ..] if r.parse::<usize>().is_ok() => {
            let path = raw.rsplit_once(':').map_or(*path, |(p, _)| p);
            (PathBuf::from(path), Some((r.parse().unwrap_or(1), 1)))
        }
        _ => (PathBuf::from(raw), None),
    }
}

#[cfg(test)]
pub(super) fn split_encoded_for_tests(raw: &str) -> (PathBuf, Option<(usize, usize)>) {
    split_encoded(raw)
}

fn extract_variables(_key: u64, ses: &crate::session::Session) -> Value {
    let mut m = Map::new();
    let doc = &ses.doc;
    if let Some(f) = doc.path() {
        let put = |m: &mut Map<String, Value>, k: &str, v: Option<&std::ffi::OsStr>| {
            if let Some(v) = v {
                m.insert(k.into(), json!(v.to_string_lossy()));
            }
        };
        m.insert("file".into(), json!(f));
        put(&mut m, "file_path", f.parent().map(Path::as_os_str));
        put(&mut m, "file_name", f.file_name());
        put(&mut m, "file_base_name", f.file_stem());
        put(&mut m, "file_extension", f.extension());
    }
    if let Some(dir) = ses.window().folders.first() {
        m.insert("folder".into(), json!(dir));
    }
    m.insert("packages".into(), json!(ses.dirs().packages()));
    m.insert("platform".into(), json!(platform_title()));
    if let Some(pr) = ses.project() {
        let f = &pr.file;
        m.insert("project".into(), json!(f));
        if let Some(d) = f.parent() {
            m.insert("project_path".into(), json!(d));
        }
        if let Some(n) = f.file_name() {
            m.insert("project_name".into(), json!(n.to_string_lossy()));
        }
        if let Some(n) = f.file_stem() {
            m.insert("project_base_name".into(), json!(n.to_string_lossy()));
        }
        if let Some(n) = f.extension() {
            m.insert("project_extension".into(), json!(n.to_string_lossy()));
        }
    }
    Value::Object(m)
}

fn platform_title() -> &'static str {
    match super::platform_name() {
        "osx" => "OSX",
        "windows" => "Windows",
        _ => "Linux",
    }
}

// ---- view ---------------------------------------------------------------------------------

fn doc_ref(ws: &mut dyn Workspace, id: u64) -> Result<&mut Document, String> {
    let (k, d) = split_view_id(id);
    ws.shell(k)
        .and_then(|s| s.session.document_mut(d))
        .ok_or_else(|| format!("no view {id}"))
}

fn check_edit(st: &ApiState, p: &Value, id: u64) -> Result<(), String> {
    let tok = u(p, "edit_token")?;
    match st.edit {
        Some((t, v)) if t == tok && v == id => Ok(()),
        _ => Err("invalid edit".into()),
    }
}

fn view(ws: &mut dyn Workspace, st: &mut ApiState, m: &str, p: &Value) -> R {
    let id = u(p, "view_id")?;
    let (key, d) = split_view_id(id);
    // Methods that need the window, not just the document.
    match m {
        "view.is_valid" => {
            return Ok(json!(
                ws.shell_ref(key)
                    .is_some_and(|s| s.session.document(d).is_some())
            ));
        }
        "view.window" => {
            let ok = ws
                .shell_ref(key)
                .is_some_and(|s| s.session.document(d).is_some());
            return Ok(json!(if ok { key } else { 0 }));
        }
        "view.run_command" => {
            let name = s(p, "name")?.to_owned();
            let args = p.get("args").cloned().unwrap_or(Value::Null);
            let sh = ws.shell(key).ok_or_else(|| format!("no view {id}"))?;
            if sh.session.active_id() == d {
                sh.run_command(&name, &args);
            } else if let Some(doc) = sh.session.document_mut(d) {
                doc.run_command(&name, &args);
            }
            st.touched.insert(key);
            return Ok(Value::Null);
        }
        "view.set_status" | "view.erase_status" | "view.get_status" => {
            let k = s(p, "key")?.to_owned();
            let map = st.statuses.entry(id).or_default();
            return Ok(match m {
                "view.set_status" => {
                    map.insert(k, s(p, "value")?.to_owned());
                    Value::Null
                }
                "view.erase_status" => {
                    map.remove(&k);
                    Value::Null
                }
                _ => json!(map.get(&k).cloned().unwrap_or_default()),
            });
        }
        "view.add_regions" => {
            let rs: Vec<Region> = p
                .get("regions")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(region_of).collect())
                .unwrap_or_default();
            let cc = doc_ref(ws, id)?.view().buffer().change_count();
            st.regions
                .entry(id)
                .or_default()
                .insert(s(p, "key")?.to_owned(), (rs, cc));
            return Ok(Value::Null);
        }
        "view.get_regions" => {
            let k = s(p, "key")?;
            let doc = doc_ref(ws, id)?;
            let buf = doc.view().buffer();
            let now = buf.change_count();
            let Some((rs, cc)) = st.regions.get_mut(&id).and_then(|m| m.get_mut(k)) else {
                return Ok(json!([]));
            };
            if *cc != now {
                *rs = rs.iter().map(|r| buf.transform_region(*r, *cc)).collect();
                *cc = now;
            }
            return Ok(json!(rs.iter().map(|r| reg(*r)).collect::<Vec<_>>()));
        }
        "view.erase_regions" => {
            if let Some(m) = st.regions.get_mut(&id) {
                m.remove(s(p, "key")?);
            }
            return Ok(Value::Null);
        }
        _ => {}
    }
    let edit = matches!(m, "view.insert" | "view.erase" | "view.replace");
    if edit {
        check_edit(st, p, id)?;
        st.touched.insert(key);
    }
    if m == "view.sel_set" {
        st.touched.insert(key);
    }
    let doc = doc_ref(ws, id)?;
    match m {
        "view.sel_set" => {
            let len = doc.view().buffer().len();
            let rs: Vec<Region> = p
                .get("regions")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(region_of).collect())
                .unwrap_or_default();
            let rs = rs
                .into_iter()
                .map(|r| Region::new(r.a.min(len), r.b.min(len)));
            doc.view_mut()
                .set_selection(hl_selection::Selection::from_regions(rs));
            Ok(Value::Null)
        }
        "view.insert" => {
            let pt = u(p, "point")? as usize;
            Ok(json!(
                doc.view_mut()
                    .edit_replace(Region::point(pt), s(p, "text")?)
            ))
        }
        "view.erase" => {
            doc.view_mut().edit_replace(region(p, "region")?, "");
            Ok(Value::Null)
        }
        "view.replace" => {
            doc.view_mut()
                .edit_replace(region(p, "region")?, s(p, "text")?);
            Ok(Value::Null)
        }
        "view.scope_name" | "view.match_selector" | "view.score_selector" => {
            doc.sync_highlighter();
            view_read(doc, id, m, p).unwrap_or_else(|| Err(format!("not implemented: {m}")))
        }
        _ => view_read(doc, id, m, p).unwrap_or_else(|| Err(format!("not implemented: {m}"))),
    }
}

/// Answers API calls made while the editor waits inside a key lookup
/// (`on_query_context`): only reads of the view `id` (`doc`) and its
/// settings, plus pure functions. Anything else is an error.
pub fn serve_doc(doc: &Document, id: u64, m: &str, p: Value) -> R {
    let same_view = |p: &Value| p.get("view_id").and_then(Value::as_u64) == Some(id);
    match m {
        "app.score_selector" => Ok(json!(hl_syntax::score_selector(
            s(&p, "scope")?,
            s(&p, "selector")?
        ))),
        "settings.get" | "settings.has" | "settings.to_dict" => {
            if p["target"].get("view").and_then(Value::as_u64) != Some(id) {
                return Err(format!("{m}: only the queried view is available here"));
            }
            let st = doc.settings().ok_or("view has no settings")?;
            Ok(match m {
                "settings.get" => st.get(s(&p, "key")?).unwrap_or(Value::Null),
                "settings.has" => json!(st.has(s(&p, "key")?)),
                _ => Value::Object(st.to_map()),
            })
        }
        "view.is_valid" if same_view(&p) => Ok(json!(true)),
        _ if m.starts_with("view.") && same_view(&p) => view_read(doc, id, m, &p)
            .unwrap_or_else(|| Err(format!("{m} is not available in on_query_context"))),
        _ => Err(format!("{m} is not available in on_query_context")),
    }
}

/// The read-only view methods, on one document (also what plugins may call
/// while the editor waits in `on_query_context`). `None`: not one of them.
pub fn view_read(doc: &Document, id: u64, m: &str, p: &Value) -> Option<R> {
    match view_read_inner(doc, id, m, p) {
        Err(e) if e == NOT_READ => None,
        r => Some(r),
    }
}

const NOT_READ: &str = "\u{0}not a read method";

fn view_read_inner(doc: &Document, id: u64, m: &str, p: &Value) -> R {
    match m {
        "view.buffer_id" => Ok(json!(id)),
        "view.file_name" => Ok(doc.path().map_or(Value::Null, |p| json!(p))),
        "view.name" => Ok(json!(if doc.path().is_some() || !doc.is_scratch() {
            String::new()
        } else {
            doc.name()
        })),
        "view.is_dirty" => Ok(json!(doc.view().is_dirty())),
        "view.is_read_only" | "view.is_loading" => Ok(json!(false)),
        "view.is_scratch" => Ok(json!(doc.is_scratch())),
        "view.size" => Ok(json!(doc.view().buffer().len())),
        "view.substr" => {
            let r = region(p, "region")?;
            let b = doc.view().buffer();
            let r = Region::new(r.begin().min(b.len()), r.end().min(b.len()));
            if r.is_empty() && p.get("region").is_some_and(Value::is_number) {
                // A point: the character after it.
                return Ok(json!(b.char_at(r.a).map(String::from).unwrap_or_default()));
            }
            Ok(json!(b.substr(r)))
        }
        "view.change_count" => Ok(json!(doc.view().buffer().change_count())),
        "view.sel" => Ok(json!(
            doc.view()
                .selection()
                .regions()
                .iter()
                .map(|r| reg(r.region))
                .collect::<Vec<_>>()
        )),
        "view.line" | "view.full_line" => {
            let r = region(p, "region")?;
            let b = doc.view().buffer();
            let (l1, l2) = (
                b.line_of(r.begin().min(b.len())),
                b.line_of(r.end().min(b.len())),
            );
            let full = m == "view.full_line";
            let a = b.line_region(l1).a;
            let e = if full {
                b.full_line_region(l2).b
            } else {
                b.line_region(l2).b
            };
            Ok(reg(Region::new(a, e)))
        }
        "view.lines" | "view.split_by_newlines" => {
            let r = region(p, "region")?;
            let b = doc.view().buffer();
            let (l1, l2) = (
                b.line_of(r.begin().min(b.len())),
                b.line_of(r.end().min(b.len())),
            );
            let out: Vec<Value> = (l1..=l2)
                .map(|l| {
                    let lr = b.line_region(l);
                    if m == "view.split_by_newlines" {
                        reg(Region::new(lr.a.max(r.begin()), lr.b.min(r.end())))
                    } else {
                        reg(lr)
                    }
                })
                .collect();
            Ok(json!(out))
        }
        "view.rowcol" => {
            let pt = (u(p, "point")? as usize).min(doc.view().buffer().len());
            let (r, c) = doc.view().buffer().rowcol(pt);
            Ok(json!([r, c]))
        }
        "view.text_point" => {
            let b = doc.view().buffer();
            Ok(json!(
                b.text_point(u(p, "row")? as usize, u(p, "col")? as usize)
            ))
        }
        "view.scope_name" => {
            let pt = (u(p, "point")? as usize).min(doc.view().buffer().len());
            Ok(json!(doc.scope_or_base(pt)))
        }
        "view.match_selector" | "view.score_selector" => {
            let pt = (u(p, "point")? as usize).min(doc.view().buffer().len());
            let scope = doc.scope_or_base(pt);
            let sel = s(p, "selector")?;
            Ok(if m == "view.match_selector" {
                json!(hl_syntax::matches_selector(&scope, sel))
            } else {
                json!(hl_syntax::score_selector(&scope, sel))
            })
        }
        "view.syntax" => Ok(json!({
            "path": "",
            "name": doc.syntax_name(),
            "scope": doc.syntax_scope(),
            "hidden": false,
        })),
        "view.encoding" => {
            let f = doc.format();
            let name = f.encoding.name();
            Ok(json!(if f.bom {
                format!("{name} with BOM")
            } else {
                name.to_owned()
            }))
        }
        "view.line_endings" => Ok(json!(match doc.format().line_ending {
            hl_buffer::io::LineEnding::Unix => "Unix",
            hl_buffer::io::LineEnding::Windows => "Windows",
            hl_buffer::io::LineEnding::Mac => "CR",
        })),
        _ => Err(NOT_READ.into()),
    }
}
