//! The plugin API: answers the host's requests (`docs/plugin-protocol.md`,
//! "Host → editor") against the open windows.
//!
//! [`serve`] dispatches on the method prefix to `app_*`, `settings_*`,
//! `window_*` and `view_*` handlers. Methods not implemented yet answer an
//! error naming the method, which the Python side raises.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use hl_text::Region;
use hl_ui::widgets::quick_panel::QuickPanelItem;
use serde_json::{Map, Value, json};

use super::{ApiState, Workspace, split_view_id, view_id};
use crate::dialogs::{Answer, FileKind, FileRequest, Level};
use crate::document::Document;
use crate::session::Session;
use crate::shell::side_panels;
use crate::window::{PanelKind, PanelTokens};

pub type R = Result<Value, String>;

/// Answers one API request.
pub fn serve(ws: &mut dyn Workspace, st: &mut ApiState, method: &str, p: Value) -> R {
    let (ns, _) = method.split_once('.').unwrap_or((method, ""));
    match ns {
        "app" => app(ws, st, method, &p),
        "settings" => settings(ws, st, method, &p),
        "window" => window(ws, st, method, &p),
        "sheet" => sheet(ws, st, method, &p),
        "view" => view(ws, st, method, &p),
        "command" => command(ws, st, method, &p),
        "side_panel" => side_panel(ws, st, method, &p),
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

/// An integer point param (`point`, `start_point`, ...).
pub(crate) fn point_param(p: &Value, k: &str) -> Result<usize, String> {
    Ok(u(p, k)? as usize)
}

/// An `(x, y)` param of two numbers.
pub(crate) fn xy_param(p: &Value, k: &str) -> Result<(f32, f32), String> {
    let a = p
        .get(k)
        .and_then(Value::as_array)
        .ok_or_else(|| format!("missing xy param {k}"))?;
    let f = |i: usize| {
        a.get(i)
            .and_then(Value::as_f64)
            .map(|v| v as f32)
            .ok_or_else(|| format!("bad xy param {k}"))
    };
    Ok((f(0)?, f(1)?))
}

fn bool_param(p: &Value, k: &str, default: bool) -> bool {
    p.get(k).and_then(Value::as_bool).unwrap_or(default)
}

fn regions_param(p: &Value, k: &str) -> Vec<Region> {
    p.get(k)
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(region_of).collect())
        .unwrap_or_default()
}

// `sublime.LITERAL` / `sublime.IGNORECASE` / `sublime.WHOLEWORD` /
// `sublime.REVERSE` / `sublime.WRAP` (values from `sublime.py`, as in the
// public API docs' FindFlags).
const LITERAL: u64 = 1;
const IGNORECASE: u64 = 2;
const WHOLEWORD: u64 = 4;
const REVERSE: u64 = 8;
const WRAP: u64 = 16;

// `sublime.CLASS_*` bits (values from `sublime.py`).
const CLASS_WORD_START: u64 = 1;
const CLASS_WORD_END: u64 = 2;
const CLASS_PUNCTUATION_START: u64 = 4;
const CLASS_PUNCTUATION_END: u64 = 8;
const CLASS_SUB_WORD_START: u64 = 16;
const CLASS_SUB_WORD_END: u64 = 32;
const CLASS_LINE_START: u64 = 64;
const CLASS_LINE_END: u64 = 128;
const CLASS_EMPTY_LINE: u64 = 256;

// ---- app --------------------------------------------------------------------------

/// The first window's key (the focused one).
fn any_key(ws: &dyn Workspace) -> Result<u64, String> {
    ws.window_keys().first().copied().ok_or("no window".into())
}

/// The first window's session (the focused one).
fn any_session(ws: &mut dyn Workspace) -> Result<&mut Session, String> {
    let k = any_key(ws)?;
    ws.session(k).ok_or_else(|| "no window".into())
}

/// An optional string parameter (`null` counts as missing).
fn opt_str(p: &Value, k: &str) -> Option<String> {
    p.get(k).and_then(Value::as_str).map(str::to_owned)
}

/// `file_types`: `[["Text", ["txt", ".md", "*.log"]], ...]` as
/// `(description, extensions without the dot)`.
fn file_filters(v: Option<&Value>) -> Vec<(String, Vec<String>)> {
    let Some(list) = v.and_then(Value::as_array) else {
        return Vec::new();
    };
    list.iter()
        .filter_map(|e| {
            let pair = e.as_array()?;
            let name = pair.first()?.as_str()?.to_owned();
            let exts = pair
                .get(1)?
                .as_array()?
                .iter()
                .filter_map(Value::as_str)
                .map(|x| {
                    x.trim_start_matches("*.")
                        .trim_start_matches('.')
                        .to_owned()
                })
                .filter(|x| !x.is_empty())
                .collect();
            Some((name, exts))
        })
        .collect()
}

fn app(ws: &mut dyn Workspace, st: &mut ApiState, m: &str, p: &Value) -> R {
    match m {
        "app.windows" => Ok(json!(ws.window_keys())),
        "app.active_window" => Ok(json!(ws.window_keys().first().copied().unwrap_or(0))),
        // The host installed or removed packages: rescan them (resources,
        // settings, snippets, build systems) before it loads their plugins.
        "app.packages_changed" => {
            for k in ws.window_keys() {
                if let Some(ses) = ws.session(k) {
                    ses.reload_settings();
                    st.touched.insert(k);
                }
            }
            Ok(Value::Null)
        }
        "app.run_command" => {
            let name = s(p, "name")?.to_owned();
            let args = p.get("args").cloned().unwrap_or(Value::Null);
            let k = any_key(ws)?;
            ws.run_command(k, &name, &args);
            st.touched.insert(k);
            Ok(Value::Null)
        }
        "app.status_message" => {
            let msg = s(p, "message")?.to_owned();
            crate::app_event::log(&format!("plugin message: {msg}"));
            let k = any_key(ws)?;
            ws.session(k).ok_or("no window")?.push_message(msg);
            Ok(Value::Null)
        }
        // Modal boxes. Without a window (tests, headless) the message goes to
        // the status bar and questions are answered "cancel".
        "app.error_message" | "app.message_dialog" => {
            let level = if m == "app.error_message" {
                Level::Error
            } else {
                Level::Info
            };
            let msg = s(p, "message")?.to_owned();
            crate::app_event::log(&format!("plugin message: {msg}"));
            any_session(ws)?.plugin_message(level, &msg);
            Ok(Value::Null)
        }
        // `ok_cancel_dialog`: true for OK. `yes_no_cancel_dialog` (with `no`):
        // 1 yes, 2 no, 0 cancel (`sublime.DIALOG_*`).
        "app.ok_cancel_dialog" | "app.yes_no_cancel_dialog" => {
            let text = s(p, "message")?.to_owned();
            let title = opt_str(p, "title").unwrap_or_default();
            let yes = opt_str(
                p,
                if m == "app.ok_cancel_dialog" {
                    "ok_title"
                } else {
                    "yes_title"
                },
            )
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| {
                (if m == "app.ok_cancel_dialog" {
                    "OK"
                } else {
                    "Yes"
                })
                .into()
            });
            let no = (m == "app.yes_no_cancel_dialog").then(|| {
                opt_str(p, "no_title")
                    .filter(|t| !t.is_empty())
                    .unwrap_or_else(|| "No".into())
            });
            let a = any_session(ws)?.plugin_confirm(&title, &text, &yes, no.as_deref());
            Ok(if no.is_some() {
                json!(match a {
                    Answer::Cancel => 0,
                    Answer::Yes => 1,
                    Answer::No => 2,
                })
            } else {
                json!(a == Answer::Yes)
            })
        }
        // `open_dialog` / `save_dialog` / `select_folder_dialog`: the chosen
        // paths, `[]` when cancelled.
        "app.file_dialog" => {
            let kind = match s(p, "kind")? {
                "open" => FileKind::Open,
                "save" => FileKind::Save,
                "folder" => FileKind::Folder,
                other => return Err(format!("unknown file dialog kind {other:?}")),
            };
            let req = FileRequest {
                kind,
                filters: file_filters(p.get("file_types")),
                directory: opt_str(p, "directory").map(Into::into),
                name: opt_str(p, "name"),
                extension: opt_str(p, "extension"),
                multi_select: bool_param(p, "multi_select", false),
                allow_folders: bool_param(p, "allow_folders", false),
            };
            let paths = any_session(ws)?.plugin_pick(&req);
            Ok(json!(
                paths
                    .iter()
                    .map(|p| p.to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
            ))
        }
        "app.get_clipboard" => Ok(json!(any_session(ws)?.clipboard_get())),
        "app.set_clipboard" => {
            let t = s(p, "text")?.to_owned();
            any_session(ws)?.clipboard_set(t);
            Ok(Value::Null)
        }
        "app.score_selector" => Ok(json!(hl_syntax::score_selector(
            s(p, "scope")?,
            s(p, "selector")?
        ))),
        // `sublime.ui_info()`: the documented top-level keys; the values are
        // this session's platform and the theme / colour scheme settings.
        "app.ui_info" => {
            let ses = any_session(ws)?;
            Ok(json!({
                "system": ses.platform().name().to_lowercase(),
                "theme": ses.theme_name(),
                "color_scheme": ses.scheme_name(),
            }))
        }
        "app.node_path" => {
            // The Node.js "Install Node.js" downloaded, for the coding agents.
            let local = any_session(ws)?.dirs().local();
            Ok(json!({
                "bin": crate::node_install::installed(&local),
                "npm_cache": crate::node_install::npm_cache(&local),
                "version": crate::node_install::VERSION,
                "installable": crate::node_install::available(),
            }))
        }
        "app.find_resources" => {
            let pat = s(p, "pattern")?;
            Ok(json!(any_session(ws)?.packages().find_resources(pat)))
        }
        "app.load_resource" => {
            let name = s(p, "name")?;
            any_session(ws)?
                .packages()
                .load_resource(name)
                .map(Value::String)
                .map_err(|e| e.to_string())
        }
        "app.log_commands" | "app.log_input" => Ok(Value::Null),
        "app.list_syntaxes" => {
            let sx = any_session(ws)?.syntaxes().clone();
            Ok(json!(
                sx.ids().map(|id| syntax_json(&sx, id)).collect::<Vec<_>>()
            ))
        }
        "app.find_syntax_by_name" => {
            let name = s(p, "name")?;
            let sx = any_session(ws)?.syntaxes().clone();
            Ok(json!(
                sx.ids()
                    .filter(|&id| sx.name(id) == name)
                    .map(|id| syntax_json(&sx, id))
                    .collect::<Vec<_>>()
            ))
        }
        "app.find_syntax_by_scope" => {
            let scope = s(p, "scope")?;
            let sx = any_session(ws)?.syntaxes().clone();
            Ok(json!(
                sx.ids()
                    .filter(|&id| sx.scope(id) == scope)
                    .map(|id| syntax_json(&sx, id))
                    .collect::<Vec<_>>()
            ))
        }
        "app.find_syntax_by_first_line" => {
            let line = s(p, "first_line")?;
            let sx = any_session(ws)?.syntaxes().clone();
            Ok(json!(
                sx.for_first_line(line)
                    .into_iter()
                    .map(|id| syntax_json(&sx, id))
                    .collect::<Vec<_>>()
            ))
        }
        "app.find_syntax_for_file" => {
            let path = s(p, "path")?;
            let first_line = p.get("first_line").and_then(Value::as_str).unwrap_or("");
            let sx = any_session(ws)?.syntaxes().clone();
            let id = if !first_line.is_empty() {
                sx.for_first_line(first_line)
            } else {
                None
            }
            .or_else(|| sx.for_path(Path::new(path)))
            .unwrap_or_else(|| sx.plain_text());
            Ok(syntax_json(&sx, id))
        }
        "app.syntax_from_path" => {
            let path = s(p, "path")?;
            let sx = any_session(ws)?.syntaxes().clone();
            let id = sx
                .for_path(Path::new(path))
                .unwrap_or_else(|| sx.plain_text());
            Ok(syntax_json(&sx, id))
        }
        _ => Err(format!("not implemented: {m}")),
    }
}

/// A syntax's resource path. Plain Text has none of its own; Sublime's is
/// `Packages/Text/Plain text.tmLanguage`, which plugins compare against and
/// take the base name of.
fn syntax_path(sx: &hl_syntax::Syntaxes, id: hl_syntax::SyntaxId) -> String {
    let path = sx.path(id);
    if path.is_empty() && sx.scope(id) == "text.plain" {
        return "Packages/Text/Plain text.tmLanguage".into();
    }
    path
}

/// One syntax of the registry as the `sublime.Syntax` dict (`path`, `name`,
/// `scope`, `hidden`).
fn syntax_json(sx: &hl_syntax::Syntaxes, id: hl_syntax::SyntaxId) -> Value {
    json!({
        "path": syntax_path(sx, id),
        "name": sx.name(id),
        "scope": sx.scope(id),
        "hidden": sx.hidden(id),
    })
}

// ---- settings -----------------------------------------------------------------------

/// The `syntax` view setting: the resource path of the view's syntax (what
/// Sublime keeps there). Hyperlime holds the syntax on the document, so the
/// key is served from it rather than stored in the settings layers.
fn syntax_setting(doc: &Document) -> Option<String> {
    Some(syntax_path(&doc.syntaxes, doc.syntax)).filter(|p| !p.is_empty())
}

/// Answers `settings.get/has/to_dict` on a view for the `syntax` key.
fn with_syntax_setting(
    doc: &Document,
    m: &str,
    key: Option<&str>,
    map: Map<String, Value>,
) -> Value {
    let path = syntax_setting(doc);
    match (m, key) {
        ("settings.get", Some("syntax")) => path.map_or(Value::Null, Value::String),
        ("settings.has", Some("syntax")) => json!(path.is_some()),
        ("settings.to_dict", _) => {
            let mut map = map;
            if let Some(p) = path {
                map.insert("syntax".into(), Value::String(p));
            }
            Value::Object(map)
        }
        ("settings.get", Some(k)) => map.get(k).cloned().unwrap_or(Value::Null),
        ("settings.has", Some(k)) => json!(map.contains_key(k)),
        _ => Value::Null,
    }
}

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
        let n = any_session(ws)?.settings_store().load_settings(&base);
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
        let ses = any_session(ws)?;
        let user = ses.dirs().user();
        let n = st
            .named
            .entry(base.clone())
            .or_insert_with(|| ses.settings_store().load_settings(&base))
            .clone();
        n.save(&user).map_err(|e| e.to_string())?;
        return Ok(Value::Null);
    }
    if let Some(k) = p["target"].get("window").and_then(Value::as_u64) {
        let ses = ws.session(k).ok_or("no such window")?;
        let map = if p["target"].get("template").is_some() {
            ses.window_template_settings_mut()
        } else {
            ses.window_settings_mut()
        };
        return match m {
            "settings.get" => Ok(map.get(s(p, "key")?).cloned().unwrap_or(Value::Null)),
            "settings.has" => Ok(json!(map.contains_key(s(p, "key")?))),
            "settings.set" => {
                let v = p.get("value").cloned().unwrap_or(Value::Null);
                map.insert(s(p, "key")?.to_owned(), v);
                Ok(Value::Null)
            }
            "settings.erase" => {
                map.remove(s(p, "key")?);
                Ok(Value::Null)
            }
            "settings.to_dict" => Ok(Value::Object(map.clone())),
            _ => Err(format!("not implemented: {m}")),
        };
    }
    if let Some(id) = p["target"].get("view").and_then(Value::as_u64) {
        // A plugin's `on_close` runs once the view is gone; like in Sublime
        // its settings are just empty then (LSP cleans up through them).
        if doc_ref(ws, id).is_err() {
            return Ok(match m {
                "settings.has" => json!(false),
                "settings.to_dict" => json!({}),
                _ => Value::Null,
            });
        }
        let key = p.get("key").and_then(Value::as_str);
        match (m, key) {
            ("settings.get" | "settings.has", Some("syntax")) => {
                return Ok(with_syntax_setting(doc_ref(ws, id)?, m, key, Map::new()));
            }
            ("settings.to_dict", _) => {
                let map = target(ws, st, p)?.to_map();
                return Ok(with_syntax_setting(doc_ref(ws, id)?, m, None, map));
            }
            // Setting it assigns the syntax, like `View.assign_syntax`.
            ("settings.set", Some("syntax")) => {
                let (k, _) = split_view_id(id);
                let what = p.get("value").and_then(Value::as_str).unwrap_or_default();
                if let Some(syntax) = ses_of(ws, k)?.resolve_syntax(what) {
                    doc_ref(ws, id)?.set_syntax_id(syntax);
                    st.touched.insert(k);
                }
                return Ok(Value::Null);
            }
            ("settings.erase", Some("syntax")) => return Ok(Value::Null),
            _ => {}
        }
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

fn window_key(ws: &dyn Workspace, p: &Value) -> Result<u64, String> {
    let k = u(p, "window_id")?;
    if ws.session_ref(k).is_some() {
        Ok(k)
    } else {
        Err(format!("no window {k}"))
    }
}

fn ses_of(ws: &mut dyn Workspace, key: u64) -> Result<&mut Session, String> {
    ws.session(key).ok_or_else(|| format!("no window {key}"))
}

/// The window UI of `key`, for panel and overlay calls.
fn sh(ws: &mut dyn Workspace, key: u64) -> Result<&mut crate::shell::Shell, String> {
    ws.shell(key).ok_or_else(|| {
        format!("window {key} has no UI here (panels are unavailable during command hooks)")
    })
}

fn or_zero(v: Option<u64>) -> Value {
    json!(v.unwrap_or(0))
}

/// `sheet.*`: calls on a sheet handle (`sheet_id`, the same encoding as a
/// view id). Text sheets are served by `view.*`; these cover what both
/// kinds share and what only HTML sheets do.
fn sheet(ws: &mut dyn Workspace, st: &mut ApiState, m: &str, p: &Value) -> R {
    let (key, d) = split_view_id(u(p, "sheet_id")?);
    // A closed (or unknown) sheet answers `null` / `false` / `0`.
    let open = ws
        .session_ref(key)
        .is_some_and(|ses| ses.window().contains(d));
    if !open {
        return Ok(match m {
            "sheet.is_transient" | "sheet.is_selected" => json!(false),
            "sheet.window" => json!(0),
            "sheet.set_name" | "sheet.set_contents" => {
                return Err(format!("no sheet {}", u(p, "sheet_id")?));
            }
            "sheet.close" => json!(false),
            _ => Value::Null,
        });
    }
    let ses = ses_of(ws, key)?;
    if let Some(r) = sheet_read(ses, key, d, m) {
        return r;
    }
    match m {
        "sheet.set_name" => {
            let name = s(p, "name")?.to_owned();
            if let Some(x) = ses.document_mut(d) {
                x.set_view_name(Some(name));
            }
            st.touched.insert(key);
            Ok(Value::Null)
        }
        "sheet.set_contents" => {
            let ok = ses
                .document_mut(d)
                .is_some_and(|x| x.set_html_contents(s(p, "contents").unwrap_or("")));
            if !ok {
                return Err("not an HTML sheet".into());
            }
            st.touched.insert(key);
            Ok(Value::Null)
        }
        "sheet.close" => {
            let ok = ses.close_tab(d);
            st.touched.insert(key);
            Ok(json!(ok))
        }
        _ => Err(format!("unknown method {m}")),
    }
}

/// The read-only `sheet.*` calls on an open sheet, shared with the
/// `is_enabled` / `is_visible` path. `None`: not one of them.
fn sheet_read(ses: &Session, key: u64, d: crate::window::DocId, m: &str) -> Option<R> {
    Some(match m {
        "sheet.kind" => Ok(json!(if ses.is_html_sheet(d) {
            "html"
        } else if ses.is_image_sheet(d) {
            "image"
        } else {
            "text"
        })),
        "sheet.window" => Ok(json!(key)),
        "sheet.group" => Ok(json!(ses.window().group_of(d))),
        "sheet.name" => Ok(ses.document(d).map_or(Value::Null, |x| json!(x.name()))),
        "sheet.is_transient" => Ok(json!(ses.window().transient == Some(d))),
        "sheet.is_selected" => Ok(json!(
            ses.window()
                .groups
                .iter()
                .any(|g| g.selected().contains(&d))
        )),
        _ => return None,
    })
}

/// A symbol kind (`function`, `class`, ...) as Sublime's `(kind id, letter,
/// name)` tuple.
fn kind_json(k: &str) -> Value {
    let kind = hl_snippets::Kind::named(match k {
        "class" | "struct" | "enum" | "trait" | "type" => "type",
        "module" => "namespace",
        "constant" => "variable",
        "section" => "navigation",
        other => other,
    });
    json!([kind.id(), kind.letter, k])
}

/// `View.symbols()` and friends: the symbols of one open document, scanned
/// with its syntax on the highlight worker (the same scan Goto Symbol and
/// the project index use). Pairs of `[region, name]`; `symbol_regions` gives
/// objects with the syntax, type (1 definition, 2 reference) and kind.
fn view_symbols(doc: &mut Document, m: &str) -> Value {
    use crate::highlight_worker::SYMBOL_TIMEOUT;
    use hl_syntax::Symbol;
    let pair = |s: &Symbol| json!([reg(Region::new(s.region.start, s.region.end)), s.name]);
    if m == "view.symbols" {
        return json!(doc.symbols().iter().map(pair).collect::<Vec<_>>());
    }
    let (defs, refs) = doc.index_lists_within(SYMBOL_TIMEOUT).unwrap_or_default();
    match m {
        "view.indexed_symbols" => json!(defs.iter().map(pair).collect::<Vec<_>>()),
        "view.indexed_references" => json!(refs.iter().map(pair).collect::<Vec<_>>()),
        _ => {
            let syntax = doc.syntax_name().to_owned();
            let mut all: Vec<(u8, &Symbol)> = defs.iter().map(|s| (1, s)).collect();
            all.extend(refs.iter().map(|s| (2, s)));
            all.sort_by_key(|(_, s)| (s.region.start, s.region.end));
            json!(
                all.into_iter()
                    .map(|(ty, s)| json!({
                        "name": s.name,
                        "region": reg(Region::new(s.region.start, s.region.end)),
                        "syntax": syntax,
                        "type": ty,
                        "kind": (ty == 1)
                            .then(|| s.kind.map(|k| kind_json(crate::symbol_index::kind_name(k))))
                            .flatten(),
                    }))
                    .collect::<Vec<_>>()
            )
        }
    }
}

/// Which parts of the window are shown (`Window.is_*_visible`).
fn ui_state(ses: &Session) -> Value {
    let w = ses.window();
    json!({
        "sidebar": w.sidebar_shown(),
        "minimap": w.minimap.unwrap_or_else(|| ses.doc.minimap_on()),
        "status_bar": w.status_bar_visible,
        "tabs": w.tabs_visible,
        "menu": w.menu_visible,
    })
}

/// The read-only sheet and group queries of a window, shared with the
/// `is_enabled` / `is_visible` path (MarkdownGlance asks for the active
/// sheet there). `None`: not one of them.
fn window_sheet_read(ses: &Session, key: u64, m: &str, p: &Value) -> Option<R> {
    if !matches!(
        m,
        "window.active_view_in_group"
            | "window.active_sheet_in_group"
            | "window.views_in_group"
            | "window.sheets_in_group"
            | "window.image_sheets"
            | "window.selected_sheets_in_group"
            | "window.html_sheets"
            | "window.get_view_index"
            | "window.sheets"
    ) {
        return None;
    }
    let vid = |d| view_id(key, d);
    Some(window_sheet_answer(ses, m, p, &vid))
}

fn window_sheet_answer(
    ses: &Session,
    m: &str,
    p: &Value,
    vid: &dyn Fn(crate::window::DocId) -> u64,
) -> R {
    match m {
        "window.active_view_in_group" => {
            let g = u(p, "group")? as usize;
            Ok(or_zero(
                ses.group_active(g)
                    .filter(|&d| ses.is_text_sheet(d))
                    .map(vid),
            ))
        }
        "window.active_sheet_in_group" => {
            let g = u(p, "group")? as usize;
            Ok(or_zero(ses.group_active(g).map(vid)))
        }
        "window.views_in_group" | "window.sheets_in_group" => {
            let g = u(p, "group")? as usize;
            let all = m == "window.sheets_in_group";
            let ids: Vec<u64> = ses
                .window()
                .groups
                .get(g)
                .map(|gr| {
                    gr.sheets
                        .iter()
                        .filter(|&&d| all || ses.is_text_sheet(d))
                        .map(|&d| vid(d))
                        .collect()
                })
                .unwrap_or_default();
            Ok(json!(ids))
        }
        // The image sheets (image files opened in tabs), by handle.
        "window.image_sheets" => {
            let ids: Vec<u64> = ses
                .window()
                .all_docs()
                .into_iter()
                .filter(|&d| ses.is_image_sheet(d))
                .map(vid)
                .collect();
            Ok(json!(ids))
        }
        "window.selected_sheets_in_group" => {
            let g = u(p, "group")? as usize;
            Ok(json!(
                ses.selected_sheets_in_group(g)
                    .into_iter()
                    .map(vid)
                    .collect::<Vec<_>>()
            ))
        }
        // The sheets that are not text views (HTML sheets), by handle.
        "window.html_sheets" => {
            let ids: Vec<u64> = ses
                .window()
                .all_docs()
                .into_iter()
                .filter(|&d| ses.is_html_sheet(d))
                .map(vid)
                .collect();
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
        "window.sheets" => Ok(json!(
            ses.window()
                .all_docs()
                .iter()
                .map(|&d| vid(d))
                .collect::<Vec<_>>()
        )),
        _ => Err(format!("unknown method {m}")),
    }
}

fn window(ws: &mut dyn Workspace, st: &mut ApiState, m: &str, p: &Value) -> R {
    let key = window_key(ws, p)?;
    let vid = |d| view_id(key, d);
    if let Some(r) = window_sheet_read(ses_of(ws, key)?, key, m, p) {
        return r;
    }
    match m {
        // An HTML sheet is not a view: `active_view()` is `None` while one
        // has focus.
        "window.active_view" => {
            let ses = ses_of(ws, key)?;
            let d = ses.active_id();
            Ok(json!(if ses.is_text_sheet(d) { vid(d) } else { 0 }))
        }
        "window.views" => {
            let include = bool_param(p, "include_transient", false);
            Ok(json!(super::window_view_ids(ses_of(ws, key)?, include)))
        }
        "window.num_groups" => Ok(json!(ses_of(ws, key)?.window().groups.len())),
        "window.active_group" => Ok(json!(ses_of(ws, key)?.window().active_group)),
        "window.create_side_panel" => {
            let id = s(p, "panel_id")?.to_owned();
            let title = s(p, "title")?.to_owned();
            let kind = side_panel_kind(p)?;
            let tokens = PanelTokens {
                select: opt_token(p, "select_token"),
                navigate: opt_token(p, "navigate_token"),
                submit: opt_token(p, "submit_token"),
                close: opt_token(p, "close_token"),
                trigger: opt_token(p, "trigger_token"),
                triggers: PanelTokens::trigger_bits(
                    p.get("triggers").and_then(Value::as_str).unwrap_or(""),
                ),
            };
            sh(ws, key)?.side_panel_create(st.host, &id, &title, kind, tokens)?;
            st.touched.insert(key);
            Ok(json!(id))
        }
        "window.side_panels" => {
            let tabs = &ses_of(ws, key)?.window().right_panel.tabs;
            Ok(json!(
                tabs.iter()
                    .map(|t| json!({"panel_id": t.id, "title": t.title, "kind": t.kind.name()}))
                    .collect::<Vec<_>>()
            ))
        }
        "window.new_html_sheet" => {
            let flags = p.get("flags").and_then(Value::as_u64).unwrap_or(0);
            let group = p
                .get("group")
                .and_then(Value::as_i64)
                .filter(|&g| g >= 0)
                .map(|g| g as usize);
            let d = ses_of(ws, key)?.new_html_sheet(
                s(p, "name")?,
                s(p, "contents")?,
                group,
                flags & TRANSIENT != 0,
            );
            st.touched.insert(key);
            Ok(json!(vid(d)))
        }
        "window.promote_sheet" => {
            let (_, d) = split_view_id(u(p, "sheet_id")?);
            ses_of(ws, key)?.promote_sheet(d);
            st.touched.insert(key);
            Ok(Value::Null)
        }
        "window.set_view_index" | "window.set_sheet_index" => {
            let id = p.get("view_id").or_else(|| p.get("sheet_id"));
            let (_, d) = split_view_id(id.and_then(Value::as_u64).ok_or("missing view_id")?);
            let group = u(p, "group")? as usize;
            let index = u(p, "index")? as usize;
            ses_of(ws, key)?
                .window_mut()
                .move_sheet_to_group(d, group, Some(index));
            st.touched.insert(key);
            Ok(Value::Null)
        }
        "window.focus_view" => {
            let (_, d) = split_view_id(u(p, "view_id")?);
            ses_of(ws, key)?.focus_view(d);
            st.touched.insert(key);
            Ok(Value::Null)
        }
        "window.focus_group" => {
            ses_of(ws, key)?.focus_group(u(p, "group")? as usize);
            st.touched.insert(key);
            Ok(Value::Null)
        }
        "window.new_file" => {
            let follow = ses_of(ws, key)?.begin_follow();
            ws.run_command(key, "new_file", &Value::Null);
            st.touched.insert(key);
            let ses = ses_of(ws, key)?;
            ses.end_follow(follow);
            let id = ses.active_id();
            if let Some(what) = p.get("syntax").and_then(Value::as_str)
                && let Some(syntax) = ses.resolve_syntax(what)
                && let Some(doc) = ses.document_mut(id)
            {
                doc.set_syntax_id(syntax);
            }
            Ok(json!(vid(id)))
        }
        "window.open_file" => {
            let raw = s(p, "path")?;
            let flags = p.get("flags").and_then(Value::as_u64).unwrap_or(0);
            let (path, pos) = if flags & ENCODED_POSITION != 0 {
                split_encoded(raw)
            } else {
                (PathBuf::from(raw), None)
            };
            let d = {
                let ses = ses_of(ws, key)?;
                if let Some(open) = ses.doc_for_path(&path) {
                    ses.focus_view(open);
                }
                let follow = ses.begin_follow();
                if flags & TRANSIENT != 0 {
                    ses.open_transient(&path);
                } else {
                    ses.open_path(&path);
                }
                ses.end_follow(follow);
                ses.doc_for_path(&path).unwrap_or_else(|| ses.active_id())
            };
            if let Some((row, col)) = pos
                && let Some(doc) = ses_of(ws, key)?.document_mut(d)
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
            Ok(or_zero(ses_of(ws, key)?.doc_for_path(&path).map(vid)))
        }
        "window.run_command" => {
            let name = s(p, "name")?.to_owned();
            let args = p.get("args").cloned().unwrap_or(Value::Null);
            ws.run_command(key, &name, &args);
            st.touched.insert(key);
            Ok(Value::Null)
        }
        "window.folders" => Ok(json!(ses_of(ws, key)?.window().folders)),
        "window.project_file_name" => Ok(ses_of(ws, key)?
            .project()
            .map_or(Value::Null, |pr| json!(pr.file))),
        // The `.sublime-workspace` next to the project file.
        "window.workspace_file_name" => Ok(ses_of(ws, key)?
            .project()
            .map_or(Value::Null, |pr| json!(pr.workspace_file()))),
        "window.ui_state" => Ok(ui_state(ses_of(ws, key)?)),
        "window.set_ui_visible" => {
            let flag = p.get("flag").and_then(Value::as_bool).unwrap_or(true);
            let part = s(p, "part")?;
            let ses = ses_of(ws, key)?;
            let w = ses.window_mut();
            match part {
                "sidebar" => w.sidebar_visible = flag,
                "minimap" => w.minimap = Some(flag),
                "status_bar" => w.status_bar_visible = flag,
                "tabs" => w.tabs_visible = flag,
                "menu" => w.menu_visible = flag,
                other => return Err(format!("unknown window part {other:?}")),
            }
            st.touched.insert(key);
            Ok(Value::Null)
        }
        // The transient (preview) sheet of a group, `0` when it has none.
        "window.transient_in_group" => {
            let g = u(p, "group")? as usize;
            let ses = ses_of(ws, key)?;
            let d = ses
                .window()
                .transient
                .filter(|&d| ses.window().group_of(d) == Some(g));
            let only_views = bool_param(p, "views_only", false);
            Ok(or_zero(
                d.filter(|&d| !only_views || ses.is_text_sheet(d)).map(vid),
            ))
        }
        "window.project_data" => Ok(ses_of(ws, key)?.project_data()),
        "window.set_project_data" => {
            let data = p.get("data").cloned().unwrap_or(Value::Null);
            ses_of(ws, key)?.set_project_data(data)?;
            st.touched.insert(key);
            Ok(Value::Null)
        }
        "window.extract_variables" => Ok(extract_variables(key, ses_of(ws, key)?)),
        "window.status_message" => {
            ses_of(ws, key)?.push_message(s(p, "message")?.to_owned());
            Ok(Value::Null)
        }
        "window.layout" | "window.get_layout" => {
            let l = &ses_of(ws, key)?.window().layout;
            Ok(json!({
                "cols": l.cols,
                "rows": l.rows,
                "cells": l.cells,
            }))
        }
        "window.set_layout" => {
            let args = p.get("layout").cloned().unwrap_or(Value::Null);
            let layout = crate::window::Layout::from_json(&args)?;
            ses_of(ws, key)?.set_layout(layout);
            st.touched.insert(key);
            Ok(Value::Null)
        }
        "window.select_sheets" => {
            let ids: Vec<u64> = p
                .get("sheet_ids")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_u64).collect())
                .unwrap_or_default();
            let docs: Vec<_> = ids.iter().map(|&id| split_view_id(id).1).collect();
            ses_of(ws, key)?.select_sheets(&docs);
            st.touched.insert(key);
            Ok(Value::Null)
        }
        // The project symbol index (session/symbols.rs). `symbol_locations`
        // takes `source` (sublime.SYMBOL_SOURCE_*: 0 any, 1 index, 2 open
        // files) and `type` (SYMBOL_TYPE_*: 0 any, 1 definition, 2
        // reference); the lookup_* methods are its fixed forms.
        "window.lookup_symbol_in_index"
        | "window.lookup_symbol_in_open_files"
        | "window.lookup_references_in_index"
        | "window.lookup_references_in_open_files"
        | "window.symbol_locations" => {
            use crate::session::symbols::Source;
            use crate::symbol_index::Which;
            let symbol = s(p, "symbol")?;
            let (source, types): (Source, &[(Which, u8)]) = match m {
                "window.lookup_symbol_in_index" => (Source::Index, &[(Which::Definitions, 1)]),
                "window.lookup_symbol_in_open_files" => {
                    (Source::OpenFiles, &[(Which::Definitions, 1)])
                }
                "window.lookup_references_in_index" => (Source::Index, &[(Which::References, 2)]),
                "window.lookup_references_in_open_files" => {
                    (Source::OpenFiles, &[(Which::References, 2)])
                }
                _ => {
                    let source = match p.get("source").and_then(Value::as_u64) {
                        Some(1) => Source::Index,
                        Some(2) => Source::OpenFiles,
                        _ => Source::Any,
                    };
                    let types: &[(Which, u8)] = match p.get("type").and_then(Value::as_u64) {
                        Some(1) => &[(Which::Definitions, 1)],
                        Some(2) => &[(Which::References, 2)],
                        _ => &[(Which::Definitions, 1), (Which::References, 2)],
                    };
                    (source, types)
                }
            };
            let ses = ses_of(ws, key)?;
            let mut out = Vec::new();
            for &(which, ty) in types {
                for l in ses.symbol_locations(symbol, which, source) {
                    if l.path.as_os_str().is_empty() {
                        continue; // an unsaved tab: no path to report
                    }
                    let display = ses.display_path(&l.path, l.doc);
                    let kind = l.kind.as_deref().map(kind_json);
                    out.push(json!({
                        "path": l.path,
                        "display_name": display,
                        "row": l.row,
                        "col": l.col,
                        "syntax": l.syntax,
                        "type": ty,
                        "kind": kind,
                    }));
                }
            }
            Ok(json!(out))
        }
        "window.show_quick_panel" => {
            let items = quick_items(p.get("items").ok_or("missing items param")?)?;
            let selected_index = p
                .get("selected_index")
                .and_then(Value::as_i64)
                .unwrap_or(-1);
            let placeholder = p.get("placeholder").and_then(Value::as_str).unwrap_or("");
            let token = u(p, "token")?;
            let highlight = p.get("highlight_token").and_then(Value::as_u64);
            // Hyperlime only: "pointer" (where the mouse last went down) or
            // "input" (above the focused chat input); else the top centre.
            let place = match p.get("place").and_then(Value::as_str) {
                Some("pointer") => crate::shell::PanelPlace::Pointer,
                Some("input") => crate::shell::PanelPlace::AboveInput,
                _ => crate::shell::PanelPlace::Top,
            };
            // MONOSPACE_FONT and KEEP_OPEN_ON_FOCUS_LOST are accepted but
            // not rendered / needed yet.
            sh(ws, key)?.open_plugin_quick_panel(
                items,
                selected_index,
                placeholder,
                token,
                highlight,
                place,
            );
            st.touched.insert(key);
            Ok(Value::Null)
        }
        "window.show_input_panel" => {
            let caption = s(p, "caption")?.to_owned();
            let initial = s(p, "initial_text")?.to_owned();
            let done = u(p, "done_token")?;
            let change = p.get("change_token").and_then(Value::as_u64);
            let cancel = u(p, "cancel_token")?;
            sh(ws, key)?.open_plugin_input(&caption, &initial, done, change, cancel);
            st.touched.insert(key);
            // No input view: the input field is an hl-ui TextLine widget,
            // not a Document, so there is no view id to return (0 → None).
            Ok(json!(0))
        }
        "window.create_output_panel" => {
            let name = s(p, "name")?.to_owned();
            let unlisted = p.get("unlisted").and_then(Value::as_bool).unwrap_or(false);
            let d = ses_of(ws, key)?.create_output_panel(&name, unlisted);
            st.touched.insert(key);
            Ok(json!(vid(d)))
        }
        "window.find_output_panel" => {
            let name = s(p, "name")?;
            Ok(or_zero(ses_of(ws, key)?.find_output_panel(name).map(vid)))
        }
        "window.destroy_output_panel" => {
            let name = s(p, "name")?;
            // Hide the panel first when it is shown (the shell knows).
            if let Some(shell) = ws.shell(key)
                && shell.active_panel().as_deref() == Some(format!("output.{name}").as_str())
            {
                shell.destroy_output_panel(name);
            } else {
                ses_of(ws, key)?.destroy_output_panel(name);
            }
            st.touched.insert(key);
            Ok(Value::Null)
        }
        "window.panels" => Ok(json!(ses_of(ws, key)?.panel_names())),
        "window.active_panel" => Ok(sh(ws, key)?
            .active_panel()
            .map_or(Value::Null, Value::String)),
        _ => Err(format!("not implemented: {m}")),
    }
}

/// The `kind` of `window.create_side_panel`: `"tree"`, `"html"` or `"chat"`.
fn side_panel_kind(p: &Value) -> Result<PanelKind, String> {
    let name = s(p, "kind")?;
    PanelKind::from_name(name).ok_or_else(|| format!("unknown side panel kind \"{name}\""))
}

/// An optional callback token parameter.
fn opt_token(p: &Value, k: &str) -> Option<u64> {
    p.get(k).and_then(Value::as_u64)
}

/// `side_panel.*`: calls on a plugin's right panel tab (`window_id`,
/// `panel_id`). See `shell::side_panels` for what each does.
fn side_panel(ws: &mut dyn Workspace, st: &mut ApiState, m: &str, p: &Value) -> R {
    let key = window_key(ws, p)?;
    let id = s(p, "panel_id")?.to_owned();
    match m {
        "side_panel.show" => {
            sh(ws, key)?.side_panel_show(&id, bool_param(p, "focus", false))?;
        }
        "side_panel.close" => sh(ws, key)?.side_panel_close(&id)?,
        "side_panel.set_tree" => {
            let items = side_panels::parse_items(p.get("items").ok_or("missing items param")?)?;
            sh(ws, key)?.side_panel_set_tree(&id, items)?;
        }
        "side_panel.set_html" | "side_panel.append_html" => {
            let html = s(p, "html")?;
            let follow = bool_param(p, "follow", true);
            sh(ws, key)?.side_panel_html(&id, html, m == "side_panel.append_html", follow)?;
        }
        "side_panel.input_view" => {
            let d = sh(ws, key)?.side_panel_input_view(&id)?;
            return Ok(json!(view_id(key, d)));
        }
        _ => return Err(format!("not implemented: {m}")),
    }
    // Redrawn at once, not with the next key press or mouse move.
    st.touched.insert(key);
    Ok(Value::Null)
}

/// Parses `window.show_quick_panel` items: strings, `[trigger, details..]`
/// rows and `{trigger, details, annotation, kind}` objects (as `sublime.py`
/// sends them).
pub(crate) fn quick_items(v: &Value) -> Result<Vec<QuickPanelItem>, String> {
    let arr = v
        .as_array()
        .ok_or_else(|| "items must be an array".to_string())?;
    arr.iter().map(quick_item).collect()
}

pub(crate) fn quick_item(v: &Value) -> Result<QuickPanelItem, String> {
    match v {
        Value::String(t) => Ok(QuickPanelItem::new(t.clone())),
        Value::Array(a) => {
            let mut it = a.iter();
            let trigger = it
                .next()
                .and_then(Value::as_str)
                .ok_or_else(|| "bad quick panel row".to_string())?;
            let details: Vec<String> = it.filter_map(Value::as_str).map(str::to_owned).collect();
            let item = QuickPanelItem::new(trigger);
            Ok(if details.is_empty() {
                item
            } else {
                item.with_details(details)
            })
        }
        Value::Object(m) => {
            let trigger = m
                .get("trigger")
                .and_then(Value::as_str)
                .ok_or_else(|| "quick panel item without trigger".to_string())?;
            let mut item = QuickPanelItem::new(trigger);
            match m.get("details") {
                Some(Value::String(d)) => item = item.with_details([d.clone()]),
                Some(Value::Array(a)) => {
                    let details: Vec<String> = a
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect();
                    if !details.is_empty() {
                        item = item.with_details(details);
                    }
                }
                _ => {}
            }
            if let Some(a) = m.get("annotation").and_then(Value::as_str) {
                item = item.with_annotation(a);
            }
            // kind: [id, letter, name]; the id picks the badge colour.
            if let Some(k) = m.get("kind").and_then(Value::as_array)
                && let (Some(letter), Some(name)) = (
                    k.get(1).and_then(Value::as_str),
                    k.get(2).and_then(Value::as_str),
                )
                && !(letter.is_empty() && name.is_empty())
            {
                item = item.with_kind(letter, name);
                let id = k.first().and_then(Value::as_u64).unwrap_or(0) as usize;
                let cat = hl_snippets::KIND_CATEGORIES.get(id).copied().unwrap_or("");
                if let Some(c) = crate::completion_popup::kind_color(cat) {
                    item = item.with_kind_color(c);
                }
            }
            Ok(item)
        }
        _ => Err("bad quick panel item".into()),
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

/// The view's `word_separators` setting (the view settings layer's default
/// when the setting is not overridden).
fn word_separators(doc: &Document) -> String {
    doc.settings()
        .map(|s| s.get_str("word_separators", &doc.view().settings().word_separators))
        .unwrap_or_else(|| doc.view().settings().word_separators.clone())
}

/// `sublime.View.classify` bits of `pt` under the separator set `seps`.
fn classify_pt(buf: &hl_buffer::Buffer, seps: &str, pt: usize) -> u64 {
    use hl_view::{Class, class_of};
    let pt = pt.min(buf.len());
    let cur = buf.char_at(pt);
    let prev = pt.checked_sub(1).and_then(|p| buf.char_at(p));
    let is_word = |c: Option<char>| c.is_some_and(|c| class_of(c, seps) == Class::Word);
    let is_punct = |c: Option<char>| c.is_some_and(|c| class_of(c, seps) == Class::Sep);
    let mut bits = 0u64;
    if is_word(cur) && !is_word(prev) {
        bits |= CLASS_WORD_START;
    }
    if is_word(prev) && !is_word(cur) {
        bits |= CLASS_WORD_END;
    }
    if is_punct(cur) && !is_punct(prev) {
        bits |= CLASS_PUNCTUATION_START;
    }
    if is_punct(prev) && !is_punct(cur) {
        bits |= CLASS_PUNCTUATION_END;
    }
    if let (Some(p), Some(c)) = (prev, cur)
        && is_word(Some(p))
        && is_word(Some(c))
        && sub_word_boundary(p, c)
    {
        bits |= CLASS_SUB_WORD_START | CLASS_SUB_WORD_END;
    }
    let lr = buf.line_region(buf.line_of(pt));
    if pt == lr.a {
        bits |= CLASS_LINE_START;
    }
    if pt == lr.b {
        bits |= CLASS_LINE_END;
    }
    if lr.is_empty() {
        bits |= CLASS_EMPTY_LINE;
    }
    bits
}

/// A sub-word (camelCase / letter-digit) boundary between `prev` and `cur`.
fn sub_word_boundary(prev: char, cur: char) -> bool {
    (prev.is_lowercase() && cur.is_uppercase()) || (prev.is_alphabetic() != cur.is_alphabetic())
}

/// `view.find_by_class` / `view.expand_by_class`: the class mask, with
/// sub-word boundaries counting as word boundaries when asked for.
fn class_mask(p: &Value) -> Result<u64, String> {
    let mut classes = u(p, "classes")?;
    if bool_param(p, "sub_word_boundaries", false)
        && classes & (CLASS_WORD_START | CLASS_WORD_END) != 0
    {
        classes |= CLASS_SUB_WORD_START | CLASS_SUB_WORD_END;
    }
    Ok(classes)
}

/// `hl_search` options for `view.find` / `view.find_all` flags.
fn find_options(doc: &Document, flags: u64) -> hl_search::FindOptions {
    hl_search::FindOptions {
        regex: flags & LITERAL == 0,
        case_sensitive: flags & IGNORECASE == 0,
        whole_word: flags & WHOLEWORD != 0,
        wrap: flags & WRAP != 0,
        word_separators: word_separators(doc),
        ..hl_search::FindOptions::default()
    }
}

fn doc_ref(ws: &mut dyn Workspace, id: u64) -> Result<&mut Document, String> {
    let (k, d) = split_view_id(id);
    ws.session(k)
        .and_then(|s| s.document_mut(d))
        .ok_or_else(|| format!("no view {id}"))
}

/// Serves a viewport/geometry method with the window's real frame state.
fn shell_geom(
    sh: &mut crate::shell::Shell,
    key: u64,
    d: crate::window::DocId,
    m: &str,
    p: &Value,
    st: &mut ApiState,
) -> R {
    let g = sh.view_geom(d).ok_or("no view")?;
    match m {
        "view.set_viewport_position" => {
            let xy = xy_param(p, "xy")?;
            let _animate = bool_param(p, "animate", true);
            sh.plugin_set_viewport_position(d, xy);
            st.touched.insert(key);
            Ok(Value::Null)
        }
        "view.show" => {
            let r = region(p, "region")?;
            let surrounds = bool_param(p, "show_surrounds", true);
            let keep_to_left = bool_param(p, "keep_to_left", true);
            let _animate = bool_param(p, "animate", true);
            sh.plugin_show(d, r, surrounds, keep_to_left);
            st.touched.insert(key);
            Ok(Value::Null)
        }
        "view.show_at_center" => {
            let r = region(p, "region")?;
            let _animate = bool_param(p, "animate", true);
            sh.plugin_show_at_center(d, r);
            st.touched.insert(key);
            Ok(Value::Null)
        }
        _ => {
            let doc = sh.session.document(d).ok_or("no view")?;
            super::geom::serve_read(doc, &g, m, p)
        }
    }
}

fn check_edit(st: &ApiState, p: &Value, id: u64) -> Result<(), String> {
    let tok = u(p, "edit_token")?;
    if st.may_edit(tok, id) {
        Ok(())
    } else {
        Err("invalid edit".into())
    }
}

/// `command.begin` / `command.end`: the host runs one of its own commands
/// for a plugin (`View.run_command` returns once the command is done).
fn command(ws: &mut dyn Workspace, st: &mut ApiState, m: &str, p: &Value) -> R {
    match m {
        "command.begin" => {
            let name = s(p, "name")?;
            let text = s(p, "kind")? == "text";
            let id = p.get("view_id").and_then(Value::as_u64).unwrap_or(0);
            let key = if text {
                split_view_id(id).0
            } else {
                match p.get("window_id").and_then(Value::as_u64) {
                    Some(k) if k != 0 => k,
                    _ => ws.window_keys().first().copied().unwrap_or(0),
                }
            };
            // The editor's own command of that name wins, as for a key.
            if ses_of(ws, key)?.is_native_command(name) {
                return Ok(json!({ "run": false }));
            }
            if !text {
                return Ok(json!({ "run": true }));
            }
            let Ok(doc) = doc_ref(ws, id) else {
                return Ok(json!({ "run": false }));
            };
            let own_group = !doc.view().in_edit();
            doc.view_mut().begin_edit(name);
            let token = st.open_edit(id, true, own_group);
            Ok(json!({ "run": true, "edit_token": token }))
        }
        "command.end" => {
            if let Some(e) = st.close_edit(u(p, "edit_token")?) {
                end_host_edit(ws, st, e);
            }
            Ok(Value::Null)
        }
        _ => Err(format!("unknown method {m}")),
    }
}

fn end_host_edit(ws: &mut dyn Workspace, st: &mut ApiState, e: super::OpenEdit) {
    if e.own_group
        && let Ok(doc) = doc_ref(ws, e.view)
    {
        doc.view_mut().end_edit();
    }
    st.touched.insert(split_view_id(e.view).0);
}

/// Ends the text commands the host started and never finished.
pub(super) fn end_host_edits(ws: &mut dyn Workspace, st: &mut ApiState) {
    while let Some(e) = st.edits.iter().rev().find(|e| e.by_host).copied() {
        st.close_edit(e.token);
        end_host_edit(ws, st, e);
    }
}

fn view(ws: &mut dyn Workspace, st: &mut ApiState, m: &str, p: &Value) -> R {
    let id = u(p, "view_id")?;
    let (key, d) = split_view_id(id);
    // Methods that need the window, not just the document.
    // Cleaning up a view that is gone (a plugin's `on_close`) does nothing,
    // and it has no syntax.
    if matches!(
        m,
        "view.set_status"
            | "view.erase_status"
            | "view.erase_regions"
            | "view.hide_popup"
            | "view.syntax"
    ) && doc_ref(ws, id).is_err()
    {
        return Ok(Value::Null);
    }
    match m {
        // The outline of a view from the calling host (`null` drops it).
        "view.set_outline" => {
            if ws.session_ref(key).is_none_or(|s| s.document(d).is_none()) {
                return Err(format!("no view {id}"));
            }
            let items = match p.get("items") {
                None | Some(Value::Null) => None,
                Some(v) => Some(side_panels::parse_items(v)?),
            };
            let host = st.host;
            sh(ws, key)?.set_outline_provider(d, host, items);
            return Ok(Value::Null);
        }
        "view.is_valid" => {
            return Ok(json!(
                ws.session_ref(key).is_some_and(|s| s.document(d).is_some())
            ));
        }
        // Clones (`clone_file`) share a buffer, named by its primary view.
        "view.buffer_id" => {
            let primary = ws.session_ref(key).map_or(d, |s| s.buffer_id(d));
            return Ok(json!(view_id(key, primary)));
        }
        "view.clones" => {
            let others: Vec<u64> = ws
                .session_ref(key)
                .map(|s| {
                    s.views_of_buffer(d)
                        .into_iter()
                        .filter(|&o| o != d)
                        .map(|o| view_id(key, o))
                        .collect()
                })
                .unwrap_or_default();
            return Ok(json!(others));
        }
        "view.is_primary" => {
            let primary = ws.session_ref(key).is_none_or(|s| s.buffer_id(d) == d);
            return Ok(json!(primary));
        }
        "view.window" => {
            let ok = ws.session_ref(key).is_some_and(|s| s.document(d).is_some());
            return Ok(json!(if ok { key } else { 0 }));
        }
        "view.element" => {
            // An output panel view's element is "output.NAME"; other views
            // have none.
            let name = ws.session_ref(key).and_then(|ses| ses.panel_name_of(d));
            return Ok(name.map_or(Value::Null, |n| json!(format!("output.{n}"))));
        }
        "view.run_command" => {
            let name = s(p, "name")?.to_owned();
            let args = p.get("args").cloned().unwrap_or(Value::Null);
            let active = ws.session_ref(key).is_some_and(|s| s.active_id() == d);
            if active {
                ws.run_command(key, &name, &args);
            } else if let Some(ses) = ws.session(key)
                && ses.document(d).is_some()
            {
                // Through the session, so a plugin's own text command (LSP
                // fills its panels with one) is queued for the host with
                // this document as its view.
                ses.run_command_in(d, &name, &args);
            } else if let Ok(doc) = doc_ref(ws, id) {
                doc.run_command(&name, &args);
            }
            st.touched.insert(key);
            return Ok(Value::Null);
        }
        "view.symbols"
        | "view.indexed_symbols"
        | "view.indexed_references"
        | "view.symbol_regions" => {
            return Ok(view_symbols(doc_ref(ws, id)?, m));
        }
        "view.set_overwrite_status" => {
            doc_ref(ws, id)?
                .view_mut()
                .set_overwrite(bool_param(p, "flag", true));
            st.touched.insert(key);
            return Ok(Value::Null);
        }
        "view.clear_undo_stack" => {
            doc_ref(ws, id)?.view_mut().clear_undo();
            st.touched.insert(key);
            return Ok(Value::Null);
        }
        "view.set_read_only" => {
            let doc = doc_ref(ws, id)?;
            doc.set_read_only(bool_param(p, "flag", true));
            st.touched.insert(key);
            return Ok(Value::Null);
        }
        "view.assign_syntax" => {
            let what = s(p, "syntax")?;
            // Like Sublime, an unknown syntax is not an error for the plugin.
            let Some(syntax) = ses_of(ws, key)?.resolve_syntax(what) else {
                crate::app_event::log(&format!("assign_syntax: unknown syntax {what}"));
                return Ok(Value::Null);
            };
            let doc = doc_ref(ws, id)?;
            doc.set_syntax_id(syntax);
            st.touched.insert(key);
            return Ok(Value::Null);
        }
        "view.set_status" | "view.erase_status" => {
            let k = s(p, "key")?.to_owned();
            let doc = doc_ref(ws, id)?;
            st.touched.insert(key);
            return Ok(match m {
                "view.set_status" => {
                    doc.set_plugin_status(k, s(p, "value")?.to_owned());
                    Value::Null
                }
                _ => {
                    doc.erase_plugin_status(&k);
                    Value::Null
                }
            });
        }
        "view.add_regions" => {
            let rs: Vec<Region> = p
                .get("regions")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(region_of).collect())
                .unwrap_or_default();
            let scope = p.get("scope").and_then(Value::as_str).unwrap_or("");
            let icon = p.get("icon").and_then(Value::as_str).unwrap_or("");
            let flags = p.get("flags").and_then(Value::as_u64).unwrap_or(0) as u32;
            let annotations: Vec<String> = p
                .get("annotations")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            let annotation_color = p
                .get("annotation_color")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let navigate_token = p.get("navigate_token").and_then(Value::as_u64);
            let close_token = p.get("close_token").and_then(Value::as_u64);
            let rkey = s(p, "key")?;
            // Replacing an existing set fires its `on_close`.
            let old_close = ws
                .session_ref(key)
                .and_then(|s| s.document(d))
                .and_then(|doc| doc.plugin_region_close_token(rkey));
            if let (Some(tok), Some(sh)) = (old_close, ws.shell(key)) {
                sh.queue_plugin_callback(tok, json!([]));
            }
            let doc = doc_ref(ws, id)?;
            doc.add_plugin_regions(
                rkey.to_owned(),
                rs,
                scope.to_owned(),
                icon.to_owned(),
                flags,
                annotations,
                annotation_color,
                navigate_token,
                close_token,
            );
            st.touched.insert(key);
            return Ok(Value::Null);
        }
        "view.get_regions" => {
            let doc = doc_ref(ws, id)?;
            let rs = doc.plugin_regions_mapped(s(p, "key")?);
            return Ok(json!(rs.iter().map(|r| reg(*r)).collect::<Vec<_>>()));
        }
        "view.erase_regions" => {
            let old = {
                let doc = doc_ref(ws, id)?;
                doc.erase_plugin_regions(s(p, "key")?)
            };
            // Erasing a set with annotations fires its `on_close`.
            if let Some(pr) = old
                && let (Some(tok), Some(sh)) = (pr.close_token, ws.shell(key))
            {
                sh.queue_plugin_callback(tok, json!([]));
            }
            st.touched.insert(key);
            return Ok(Value::Null);
        }
        "view.set_name" => {
            let doc = doc_ref(ws, id)?;
            doc.set_view_name(Some(s(p, "name")?.to_owned()));
            st.touched.insert(key);
            return Ok(Value::Null);
        }
        "view.set_scratch" => {
            let flag = bool_param(p, "flag", true);
            let doc = doc_ref(ws, id)?;
            if flag && !doc.is_scratch() {
                let n = doc.name();
                doc.set_scratch_name(Some(n));
            } else if !flag {
                doc.set_scratch_name(None);
            }
            st.touched.insert(key);
            return Ok(Value::Null);
        }
        "view.retarget" => {
            let doc = doc_ref(ws, id)?;
            doc.set_path(PathBuf::from(s(p, "new_fname")?));
            st.touched.insert(key);
            return Ok(Value::Null);
        }
        "view.set_encoding" => {
            let enc = s(p, "encoding")?;
            let e = encoding_rs::Encoding::for_label(enc.as_bytes())
                .ok_or_else(|| format!("unknown encoding {enc}"))?;
            let doc = doc_ref(ws, id)?;
            let mut f = *doc.format();
            f.encoding = e;
            doc.set_format(f);
            st.touched.insert(key);
            return Ok(Value::Null);
        }
        "view.set_line_endings" => {
            let le = s(p, "line_endings")?;
            let line_ending = match le {
                "Unix" => hl_buffer::io::LineEnding::Unix,
                "Windows" => hl_buffer::io::LineEnding::Windows,
                "CR" => hl_buffer::io::LineEnding::Mac,
                other => return Err(format!("unknown line endings {other}")),
            };
            let doc = doc_ref(ws, id)?;
            let mut f = *doc.format();
            f.line_ending = line_ending;
            doc.set_format(f);
            st.touched.insert(key);
            return Ok(Value::Null);
        }
        "view.close" => {
            let ok = ses_of(ws, key)?.close_tab(d);
            st.touched.insert(key);
            return Ok(json!(ok));
        }
        "view.sheet" => {
            // A text sheet is identified by its view handle; hidden panel
            // documents are in no sheet.
            let in_sheet = ws.session_ref(key).is_some_and(|s| s.window().contains(d));
            return Ok(json!(if in_sheet { id } else { 0 }));
        }
        // Plugin popups (view.show_popup / update_popup / hide_popup /
        // is_popup_visible): stored on the document, drawn by the window.
        "view.show_popup" => {
            let content = s(p, "content")?.to_owned();
            let flags = p.get("flags").and_then(Value::as_u64).unwrap_or(0) as u32;
            let location = p.get("location").and_then(Value::as_i64).unwrap_or(-1);
            let max_width = p.get("max_width").and_then(Value::as_f64).unwrap_or(320.0) as f32;
            let max_height = p.get("max_height").and_then(Value::as_f64).unwrap_or(240.0) as f32;
            let navigate_token = p.get("navigate_token").and_then(Value::as_u64);
            let hide_token = p.get("hide_token").and_then(Value::as_u64);
            // A new popup hides the old one (its on_hide fires).
            let old_hide = ws
                .session_ref(key)
                .and_then(|s| s.document(d))
                .and_then(|doc| doc.plugin_popup().and_then(|p| p.hide_token));
            if let (Some(tok), Some(sh)) = (old_hide, ws.shell(key)) {
                sh.queue_plugin_callback(tok, json!([]));
            }
            let doc = doc_ref(ws, id)?;
            let sel_at_show = doc
                .view()
                .selection()
                .regions()
                .iter()
                .map(|r| (r.region.a, r.region.b))
                .collect();
            // The version keeps rising across popups, so the window
            // re-renders the content of every new popup.
            let version = doc.plugin_popup().map_or(1, |p| p.version + 1);
            doc.set_plugin_popup(crate::document::PluginPopup {
                content,
                flags,
                location,
                max_width,
                max_height,
                navigate_token,
                copy_link: None,
                hide_token,
                sel_at_show,
                version,
            });
            st.touched.insert(key);
            return Ok(Value::Null);
        }
        "view.update_popup" => {
            let doc = doc_ref(ws, id)?;
            doc.update_plugin_popup(s(p, "content")?);
            st.touched.insert(key);
            return Ok(Value::Null);
        }
        "view.hide_popup" => {
            let old = {
                let doc = doc_ref(ws, id)?;
                doc.hide_plugin_popup()
            };
            if let Some(p) = old
                && let (Some(tok), Some(sh)) = (p.hide_token, ws.shell(key))
            {
                sh.queue_plugin_callback(tok, json!([]));
            }
            st.touched.insert(key);
            return Ok(Value::Null);
        }
        "view.is_auto_complete_visible" => {
            let (k, d) = split_view_id(id);
            let s = ses_of(ws, k)?;
            return Ok(json!(s.active_id() == d && s.popup().is_some()));
        }
        "view.is_popup_visible" => {
            let doc = doc_ref(ws, id)?;
            return Ok(json!(doc.plugin_popup_visible()));
        }
        // Plugin phantoms (view.add_phantom / erase_phantoms /
        // erase_phantom_by_id / query_phantom / query_phantoms): stored on
        // the document, drawn by the window (see `crate::phantoms`).
        "view.add_phantom" => {
            let pkey = s(p, "key")?.to_owned();
            let region = region(p, "region")?;
            let content = s(p, "content")?.to_owned();
            let layout = p.get("layout").and_then(Value::as_u64).unwrap_or(0) as u32;
            let navigate_token = p.get("navigate_token").and_then(Value::as_u64);
            let doc = doc_ref(ws, id)?;
            let pid = doc.add_plugin_phantom(pkey, region, content, layout, navigate_token);
            st.touched.insert(key);
            return Ok(json!(pid));
        }
        "view.erase_phantoms" => {
            let doc = doc_ref(ws, id)?;
            doc.erase_plugin_phantoms(s(p, "key")?);
            st.touched.insert(key);
            return Ok(Value::Null);
        }
        "view.erase_phantom_by_id" => {
            let pid = u(p, "id")?;
            let doc = doc_ref(ws, id)?;
            let ok = doc.erase_plugin_phantom_by_id(pid);
            st.touched.insert(key);
            return Ok(json!(ok));
        }
        "view.query_phantom" => {
            let pid = u(p, "id")?;
            let doc = doc_ref(ws, id)?;
            return Ok(match doc.query_plugin_phantom(pid) {
                Some(r) => reg(r),
                None => json!([-1, -1]),
            });
        }
        "view.query_phantoms" => {
            let ids: Vec<u64> = p
                .get("ids")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_u64).collect())
                .unwrap_or_default();
            let doc = doc_ref(ws, id)?;
            let out: Vec<Value> = ids
                .iter()
                .map(|&pid| match doc.query_plugin_phantom(pid) {
                    Some(r) => reg(r),
                    None => json!([-1, -1]),
                })
                .collect();
            return Ok(json!(out));
        }
        // Viewport / layout geometry: needs the window's frame state.
        "view.show"
        | "view.show_at_center"
        | "view.visible_region"
        | "view.viewport_position"
        | "view.set_viewport_position"
        | "view.viewport_extent"
        | "view.layout_extent"
        | "view.text_to_layout"
        | "view.layout_to_text"
        | "view.text_to_window"
        | "view.window_to_text"
        | "view.line_height"
        | "view.em_width" => {
            if let Some(sh) = ws.shell(key) {
                return shell_geom(sh, key, d, m, p, st);
            }
            // No window UI (inside a command hook): the headless geometry
            // the read-only path uses.
            let doc = ws
                .session(key)
                .and_then(|s| s.document(d))
                .ok_or_else(|| format!("no view {id}"))?;
            if matches!(
                m,
                "view.show" | "view.show_at_center" | "view.set_viewport_position"
            ) {
                return Ok(Value::Null);
            }
            let g = super::geom::headless_geom(doc);
            return super::geom::serve_read(doc, &g, m, p);
        }
        // Folding: mutates the view (reads sync the folds through edits).
        "view.fold" | "view.unfold" | "view.folded_regions" | "view.is_folded" => {
            let sh = ws.shell(key).ok_or_else(|| format!("no view {id}"))?;
            let doc = sh
                .session
                .document_mut(d)
                .ok_or_else(|| format!("no view {id}"))?;
            st.touched.insert(key);
            return Ok(match m {
                "view.fold" => {
                    let before = doc.view().folds().folded_regions().len();
                    doc.view_mut().fold_regions(regions_param(p, "regions"));
                    json!(doc.view().folds().folded_regions().len() > before)
                }
                "view.unfold" => {
                    let out = doc.view_mut().unfold_regions(&regions_param(p, "regions"));
                    json!(out.iter().map(|r| reg(*r)).collect::<Vec<_>>())
                }
                "view.folded_regions" => json!(
                    doc.view_mut()
                        .folded_regions()
                        .iter()
                        .map(|r| reg(*r))
                        .collect::<Vec<_>>()
                ),
                _ => json!(doc.view_mut().is_folded_region(region(p, "region")?)),
            });
        }
        _ => {}
    }
    let edit = matches!(m, "view.insert" | "view.erase" | "view.replace");
    if edit {
        check_edit(st, p, id)?;
        if doc_ref(ws, id)?.is_read_only() {
            return Err("view is read-only".into());
        }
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
        "view.scope_name"
        | "view.match_selector"
        | "view.score_selector"
        | "view.extract_scope"
        | "view.context_backtrace" => {
            doc.sync_highlighter();
            view_read(doc, id, m, p).unwrap_or_else(|| Err(format!("not implemented: {m}")))
        }
        _ => view_read(doc, id, m, p).unwrap_or_else(|| Err(format!("not implemented: {m}"))),
    }
}

/// Answers API calls made while the editor waits inside `on_pre_save`:
/// everything read-only that [`serve_doc`] allows, plus edits of the view
/// with the running token (format on save) and native text commands run
/// through `view.run_command`. Anything else is an error.
pub fn serve_doc_mut(doc: &mut Document, id: u64, st: &mut ApiState, m: &str, p: Value) -> R {
    let same_view = |p: &Value| p.get("view_id").and_then(Value::as_u64) == Some(id);
    match m {
        "view.insert" | "view.erase" | "view.replace" if same_view(&p) => {
            check_edit(st, &p, id)?;
            if doc.is_read_only() {
                return Err("view is read-only".into());
            }
            st.touched.insert(split_view_id(id).0);
            match m {
                "view.insert" => {
                    let pt = u(&p, "point")? as usize;
                    Ok(json!(
                        doc.view_mut()
                            .edit_replace(Region::point(pt), s(&p, "text")?)
                    ))
                }
                "view.erase" => {
                    doc.view_mut().edit_replace(region(&p, "region")?, "");
                    Ok(Value::Null)
                }
                _ => {
                    doc.view_mut()
                        .edit_replace(region(&p, "region")?, s(&p, "text")?);
                    Ok(Value::Null)
                }
            }
        }
        "view.sel_set" if same_view(&p) => {
            st.touched.insert(split_view_id(id).0);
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
        "view.run_command" if same_view(&p) => {
            let name = s(&p, "name")?.to_owned();
            let args = p.get("args").cloned().unwrap_or(Value::Null);
            doc.run_command(&name, &args);
            Ok(Value::Null)
        }
        _ => serve_doc(doc, id, m, p),
    }
}

/// Answers API calls made while the editor waits for a command query
/// (palette, menus) with the session `ses` in hand: reads of that window
/// (folders, project, views, groups) and of settings files, everything
/// [`serve_doc`] allows for its active document `id`, plus what plugins do
/// from `is_enabled` / `is_visible` when first queried (LSP's inlay-hint
/// command creates its output panel and writes settings there).
pub fn serve_session(
    ses: &mut crate::session::Session,
    st: &mut ApiState,
    id: u64,
    m: &str,
    p: Value,
) -> R {
    let key = ses.key();
    let this_window = p.get("window_id").and_then(Value::as_u64) == Some(key);
    // The sheets and groups: what a command's `is_enabled` asks for to find
    // the active tab (MarkdownGlance, via `Window.active_sheet()`).
    if this_window && let Some(r) = window_sheet_read(ses, key, m, &p) {
        return r;
    }
    match m {
        "window.folders" if this_window => Ok(json!(ses.window().folders)),
        "window.ui_state" if this_window => Ok(ui_state(ses)),
        "window.project_file_name" if this_window => {
            Ok(ses.project().map_or(Value::Null, |pr| json!(pr.file)))
        }
        "window.project_data" if this_window => Ok(ses.project_data()),
        "window.set_project_data" if this_window => {
            let data = p.get("data").cloned().unwrap_or(Value::Null);
            ses.set_project_data(data)?;
            Ok(Value::Null)
        }
        "window.extract_variables" if this_window => Ok(extract_variables(key, ses)),
        "window.views" if this_window => Ok(json!(super::window_view_ids(
            ses,
            bool_param(&p, "include_transient", false)
        ))),
        _ if m.starts_with("sheet.") => {
            let (k, d) = split_view_id(u(&p, "sheet_id")?);
            if k == key && ses.window().contains(d) {
                sheet_read(ses, key, d, m)
                    .unwrap_or_else(|| Err(format!("{m} is not available in on_query_context")))
            } else {
                Err(format!("{m} is not available in on_query_context"))
            }
        }
        "view.is_valid" if split_view_id(u(&p, "view_id")?).0 == key => Ok(json!(
            ses.document(split_view_id(u(&p, "view_id")?).1).is_some()
        )),
        "window.num_groups" if this_window => Ok(json!(ses.window().groups.len())),
        "window.active_group" if this_window => Ok(json!(ses.window().active_group)),
        "settings.get" | "settings.has" | "settings.to_dict"
            if p["target"].get("window").and_then(Value::as_u64) == Some(key) =>
        {
            let map = ses.window_settings();
            Ok(match m {
                "settings.get" => map.get(s(&p, "key")?).cloned().unwrap_or(Value::Null),
                "settings.has" => json!(map.contains_key(s(&p, "key")?)),
                _ => Value::Object(map.clone()),
            })
        }
        "settings.get" | "settings.has" | "settings.to_dict"
            if p["target"].get("file").is_some() =>
        {
            let file = p["target"]["file"].as_str().unwrap_or_default();
            let base = file.strip_suffix(".sublime-settings").unwrap_or(file);
            let t = Target::Named(ses.settings_store().load_settings(base));
            Ok(match m {
                "settings.get" => t.get(s(&p, "key")?).unwrap_or(Value::Null),
                "settings.has" => json!(t.has(s(&p, "key")?)),
                _ => Value::Object(t.to_map()),
            })
        }
        // Writes from `is_enabled` / `is_visible`: the window's own
        // settings, named settings files (kept alive in `st.named`, so
        // later `settings.save` sees the edits) and the queried view's
        // settings.
        "settings.set" | "settings.erase" | "settings.save" => {
            settings_write(ses, st, id, m, &p, this_window)
        }
        // Panel calls from `is_enabled` / `is_visible` (no shell while the
        // editor waits: creating a panel does not show it).
        "window.create_output_panel" if this_window => {
            let name = s(&p, "name")?.to_owned();
            let unlisted = p.get("unlisted").and_then(Value::as_bool).unwrap_or(false);
            let d = ses.create_output_panel(&name, unlisted);
            st.touched.insert(key);
            Ok(json!(view_id(key, d)))
        }
        "window.find_output_panel" if this_window => {
            let name = s(&p, "name")?;
            Ok(or_zero(
                ses.find_output_panel(name).map(|d| view_id(key, d)),
            ))
        }
        "window.destroy_output_panel" if this_window => {
            let name = s(&p, "name")?.to_owned();
            ses.destroy_output_panel(&name);
            st.touched.insert(key);
            Ok(Value::Null)
        }
        "window.panels" if this_window => Ok(json!(ses.panel_names())),
        _ => serve_doc(&ses.doc, id, m, p),
    }
}

/// `settings.set` / `settings.erase` / `settings.save` during a command
/// query: the queried window's own settings, named settings files, or the
/// queried view's settings. Anything else is an error.
fn settings_write(
    ses: &mut crate::session::Session,
    st: &mut ApiState,
    id: u64,
    m: &str,
    p: &Value,
    this_window: bool,
) -> R {
    if m == "settings.save" {
        let base = s(p, "file")?;
        let base = base.strip_suffix(".sublime-settings").unwrap_or(base);
        let user = ses.dirs().user();
        let n = st
            .named
            .entry(base.to_owned())
            .or_insert_with(|| ses.settings_store().load_settings(base))
            .clone();
        n.save(&user).map_err(|e| e.to_string())?;
        return Ok(Value::Null);
    }
    let t = &p["target"];
    let k = s(p, "key")?;
    let value = p.get("value").cloned().unwrap_or(Value::Null);
    let mut touched = false;
    let r = if let Some(w) = t.get("window").and_then(Value::as_u64) {
        if w != ses.key() {
            Err(format!("{m}: only the queried window is available here"))
        } else {
            let map = ses.window_settings_mut();
            match m {
                "settings.set" => {
                    map.insert(k.to_owned(), value);
                }
                _ => {
                    map.remove(k);
                }
            }
            touched = true;
            Ok(Value::Null)
        }
    } else if let Some(name) = t.get("file").and_then(Value::as_str) {
        let base = name.strip_suffix(".sublime-settings").unwrap_or(name);
        let n = st
            .named
            .entry(base.to_owned())
            .or_insert_with(|| ses.settings_store().load_settings(base))
            .clone();
        match m {
            "settings.set" => n.set(k, value),
            _ => n.erase(k),
        }
        Ok(Value::Null)
    } else if t.get("view").and_then(Value::as_u64) == Some(id) {
        let v = ses.doc.settings().cloned().ok_or("view has no settings")?;
        match (m, k) {
            ("settings.set", "syntax") => {
                if let Some(syntax) = value.as_str().and_then(|w| ses.resolve_syntax(w)) {
                    ses.doc.set_syntax_id(syntax);
                }
            }
            (_, "syntax") => {}
            ("settings.set", _) => v.set(k, value),
            _ => v.erase(k),
        }
        touched = true;
        Ok(Value::Null)
    } else {
        Err(format!("{m}: target not available here"))
    };
    if touched && this_window {
        st.touched.insert(ses.key());
    }
    r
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
            if m == "settings.to_dict" {
                return Ok(with_syntax_setting(doc, m, None, st.to_map()));
            }
            if s(&p, "key")? == "syntax" {
                return Ok(with_syntax_setting(doc, m, Some("syntax"), Map::new()));
            }
            Ok(match m {
                "settings.get" => st.get(s(&p, "key")?).unwrap_or(Value::Null),
                _ => json!(st.has(s(&p, "key")?)),
            })
        }
        "view.is_valid" if same_view(&p) => Ok(json!(true)),
        // The queried view's window is the active one; other windows are
        // not reachable while the editor waits (is_enabled checks only need
        // "which window am I in").
        "view.window" if same_view(&p) => Ok(json!(split_view_id(id).0)),
        "app.active_window" => Ok(json!(split_view_id(id).0)),
        "app.windows" => Ok(json!([split_view_id(id).0])),
        "window.active_view"
            if p.get("window_id").and_then(Value::as_u64) == Some(split_view_id(id).0) =>
        {
            Ok(json!(id))
        }
        // Asked while the popup is being (re)computed.
        "view.is_auto_complete_visible" if same_view(&p) => Ok(json!(false)),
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
        "view.name" => Ok(json!(match doc.view_name() {
            Some(n) => n.to_owned(),
            None if doc.path().is_none() && doc.is_scratch() => doc.name(),
            None => String::new(),
        })),
        "view.is_dirty" => Ok(json!(doc.view().is_dirty())),
        "view.is_read_only" => Ok(json!(doc.is_read_only())),
        "view.is_loading" => Ok(json!(false)),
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
        "view.overwrite_status" => Ok(json!(doc.view().overwrite())),
        // A region recorded when the buffer had `change_count` edits, mapped
        // through the edits made since.
        "view.transform_region_from" => {
            let r = region(p, "region")?;
            let from = u(p, "change_count")?;
            let r = doc.view().buffer().transform_region(r, from);
            Ok(json!([r.a, r.b]))
        }
        // After `sel().clear()`, so that `add()` does not add to a left-over
        // caret.
        "view.sel" if doc.view().has_no_selection() => Ok(json!([])),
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
        "view.syntax" => Ok(syntax_json(&doc.syntaxes, doc.syntax)),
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
        "view.get_status" => Ok(json!(doc.plugin_status(s(p, "key")?))),
        "view.get_regions" => Ok(json!(
            doc.plugin_regions_mapped_ref(s(p, "key")?)
                .iter()
                .map(|r| reg(*r))
                .collect::<Vec<_>>()
        )),
        "view.word" => {
            let r = region(p, "region")?;
            let buf = doc.view().buffer();
            let seps = word_separators(doc);
            let len = buf.len();
            let a = r.begin().min(len);
            let b = r.end().min(len);
            let s = hl_view::word_at(buf, &seps, a).map_or(a, |w| w.begin());
            let e = hl_view::word_at(buf, &seps, b).map_or(b, |w| w.end());
            Ok(reg(Region::new(s, e)))
        }
        "view.classify" => {
            let buf = doc.view().buffer();
            let seps = word_separators(doc);
            Ok(json!(classify_pt(buf, &seps, point_param(p, "point")?)))
        }
        "view.find_by_class" => {
            let buf = doc.view().buffer();
            let seps = word_separators(doc);
            let sep_str = p.get("separators").and_then(Value::as_str).unwrap_or("");
            let classes = class_mask(p)?;
            let forward = bool_param(p, "forward", true);
            let size = buf.len();
            let step: isize = if forward { 1 } else { -1 };
            let mut q = point_param(p, "point")?.min(size) as isize;
            loop {
                q += step;
                if q <= 0 {
                    return Ok(json!(0));
                }
                if q >= size as isize {
                    return Ok(json!(size));
                }
                if classify_pt(buf, &seps, q as usize) & classes != 0 {
                    if !sep_str.is_empty() {
                        let ch = if forward {
                            buf.char_at(q as usize)
                        } else {
                            buf.char_at(q as usize - 1)
                        };
                        if ch.is_some_and(|c| sep_str.contains(c)) {
                            continue;
                        }
                    }
                    return Ok(json!(q));
                }
            }
        }
        "view.expand_by_class" => {
            let r = region(p, "region")?;
            let buf = doc.view().buffer();
            let seps = word_separators(doc);
            let sep_str = p.get("separators").and_then(Value::as_str).unwrap_or("");
            let classes = class_mask(p)?;
            let size = buf.len();
            let mut begin = r.begin().min(size);
            let mut end = r.end().min(size);
            let stop = |pt: usize, forward: bool| {
                if classify_pt(buf, &seps, pt) & classes == 0 {
                    return false;
                }
                if !sep_str.is_empty() {
                    let ch = if forward {
                        buf.char_at(pt)
                    } else {
                        buf.char_at(pt - 1)
                    };
                    if ch.is_some_and(|c| sep_str.contains(c)) {
                        return false;
                    }
                }
                true
            };
            while begin > 0 && !stop(begin, false) {
                begin -= 1;
            }
            while end < size && !stop(end, true) {
                end += 1;
            }
            Ok(reg(Region::new(begin, end)))
        }
        "view.find" => {
            let pattern = s(p, "pattern")?;
            let start = point_param(p, "start_point")?;
            let flags = p.get("flags").and_then(Value::as_u64).unwrap_or(0);
            let buf = doc.view().buffer();
            let opts = find_options(doc, flags);
            let reverse = flags & REVERSE != 0;
            Ok(
                match hl_search::find::find_next(buf, pattern, start.min(buf.len()), &opts, reverse)
                {
                    Some(r) => reg(r),
                    None => json!([-1, -1]),
                },
            )
        }
        "view.find_all" => {
            let pattern = s(p, "pattern")?;
            let flags = p.get("flags").and_then(Value::as_u64).unwrap_or(0);
            let buf = doc.view().buffer();
            let rs = hl_search::find::find_all(buf, pattern, &find_options(doc, flags), None);
            Ok(json!(rs.iter().map(|r| reg(*r)).collect::<Vec<_>>()))
        }
        "view.extract_scope" => {
            // The extent of the scope at `point`, searched within the line
            // only (as the Python side did before this was served here).
            let buf = doc.view().buffer();
            let pt = point_param(p, "point")?.min(buf.len());
            let scope = doc.scope_or_base(pt);
            let fl = buf.full_line_region(buf.line_of(pt));
            let mut begin = pt;
            while begin > fl.a && doc.scope_or_base(begin - 1) == scope {
                begin -= 1;
            }
            let mut end = pt;
            while end < fl.b && doc.scope_or_base(end) == scope {
                end += 1;
            }
            Ok(reg(Region::new(begin, end)))
        }
        "view.context_backtrace" => {
            // The highlighter's scope stack, outermost first, as the parts of
            // the scope name.
            let buf = doc.view().buffer();
            let pt = point_param(p, "point")?.min(buf.len());
            let scope = doc.scope_or_base(pt);
            Ok(json!(scope.split_whitespace().collect::<Vec<_>>()))
        }
        "view.find_by_selector" => {
            // All regions whose scope matches the selector, scanned in one
            // highlighter pass; adjacent matched tokens are merged (a
            // matched token at a line's end takes the newline with it).
            let sel = s(p, "selector")?;
            let buf = doc.view().buffer();
            let hl = hl_syntax::Highlighter::new(&doc.syntaxes, doc.syntax, doc.scheme());
            let mut out: Vec<Region> = Vec::new();
            for (line, range, scope) in hl.scope_ranges(buf, 0..buf.line_count()) {
                if !hl_syntax::matches_selector(&scope, sel) {
                    continue;
                }
                let lr = buf.line_region(line);
                let mut end = lr.a + range.end;
                if range.end == lr.size() {
                    end = buf.full_line_region(line).b;
                }
                let r = Region::new(lr.a + range.start, end);
                match out.last_mut() {
                    Some(last) if last.end() == r.begin() => {
                        *last = Region::new(last.begin(), r.end())
                    }
                    _ => out.push(r),
                }
            }
            Ok(json!(out.iter().map(|r| reg(*r)).collect::<Vec<_>>()))
        }
        "view.meta_info" => {
            // The `.tmPreferences` setting `key` as it applies at `point`
            // (null when the syntax sets nothing for it).
            let pt = point_param(p, "point")?.min(doc.view().buffer().len());
            let meta = doc.syntaxes.metadata_for_scope(&doc.scope_or_base(pt));
            let text = |v: &Option<String>| v.as_ref().map_or(Value::Null, |t| json!(t));
            Ok(match s(p, "key")? {
                "shellVariables" if !meta.shell_variables.is_empty() => json!(
                    meta.shell_variables
                        .iter()
                        .map(|(k, v)| json!({"name": k, "value": v}))
                        .collect::<Vec<_>>()
                ),
                "increaseIndentPattern" => text(&meta.increase_indent_pattern),
                "decreaseIndentPattern" => text(&meta.decrease_indent_pattern),
                "bracketIndentNextLinePattern" => text(&meta.bracket_indent_next_line_pattern),
                "disableIndentNextLinePattern" => text(&meta.disable_indent_next_line_pattern),
                "unIndentedLinePattern" => text(&meta.unindented_line_pattern),
                "indentParens" => meta.indent_parens.map_or(Value::Null, |b| json!(b)),
                _ => Value::Null,
            })
        }
        "view.style" => Ok(super::export_html::view_style(doc)),
        "view.export_html" => {
            let opts = super::export_html::Options {
                enclosing_tags: bool_param(p, "enclosing_tags", false),
                font_size: bool_param(p, "font_size", true),
                font_family: bool_param(p, "font_family", true),
            };
            Ok(json!(super::export_html::export(
                doc,
                &regions_param(p, "regions"),
                &opts
            )))
        }
        "view.style_for_scope" => {
            let style = doc.scheme().style_for_scope(s(p, "scope")?);
            let hex = |c: hl_style::Rgba| format!("#{:02x}{:02x}{:02x}", c.r, c.g, c.b);
            let mut m = Map::new();
            m.insert("foreground".into(), json!(hex(style.foreground)));
            if let Some(bg) = style.background {
                m.insert("background".into(), json!(hex(bg)));
            }
            if style.font_style.bold {
                m.insert("bold".into(), json!(true));
            }
            if style.font_style.italic {
                m.insert("italic".into(), json!(true));
            }
            Ok(Value::Object(m))
        }
        "view.indentation_level" => {
            let buf = doc.view().buffer();
            let pt = point_param(p, "point")?.min(buf.len());
            let tab = doc.view().settings().tab_size.max(1);
            let cols = hl_view::folds::indent_of(buf, tab, buf.line_of(pt)).unwrap_or(0);
            Ok(json!(cols / tab))
        }
        "view.indented_region" => {
            // The run of lines around `point` indented at least as deep as
            // its line (blank lines do not break the run), as full lines.
            let buf = doc.view().buffer();
            let pt = point_param(p, "point")?.min(buf.len());
            let tab = doc.view().settings().tab_size.max(1);
            let line = buf.line_of(pt);
            let ind = hl_view::folds::indent_of(buf, tab, line)
                .or_else(|| {
                    (0..line)
                        .rev()
                        .find_map(|l| hl_view::folds::indent_of(buf, tab, l))
                })
                .or_else(|| {
                    (line + 1..buf.line_count())
                        .find_map(|l| hl_view::folds::indent_of(buf, tab, l))
                })
                .unwrap_or(0);
            let deep = |l: usize| hl_view::folds::indent_of(buf, tab, l).is_none_or(|i| i >= ind);
            let mut first = line;
            while first > 0 && deep(first - 1) {
                first -= 1;
            }
            let mut last = line;
            while last + 1 < buf.line_count() && deep(last + 1) {
                last += 1;
            }
            Ok(reg(Region::new(
                buf.full_line_region(first).a,
                buf.full_line_region(last).b,
            )))
        }
        // Geometry without the window at hand (on_query_context): computed
        // from line height x row with a zero scroll; see plugins/geom.rs.
        "view.line_height"
        | "view.em_width"
        | "view.viewport_position"
        | "view.visible_region"
        | "view.viewport_extent"
        | "view.layout_extent"
        | "view.text_to_layout"
        | "view.layout_to_text"
        | "view.text_to_window"
        | "view.window_to_text" => {
            let g = super::geom::headless_geom(doc);
            super::geom::serve_read(doc, &g, m, p)
        }
        _ => Err(NOT_READ.into()),
    }
}
