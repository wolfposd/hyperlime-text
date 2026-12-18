//! Inline build errors: a phantom under every line of an open file that the
//! build output mentions (Sublime's `show_errors_inline`).
//!
//! The source is the `exec` output panel. Both the built-in runner and a
//! plugin's `exec` look-alike (`Default.exec`) write their output there and
//! set its `result_*` settings, so one pass over that panel covers both. The
//! pass runs from [`Session::poll_background`], but only when the panel's
//! text, the set of open tabs or the setting changed, so an idle editor does
//! no work. A new build empties the panel, which clears the phantoms; later
//! edits move them with the text, like any phantom.
//!
//! The phantoms live in the set `exec` (Sublime's own key), so a plugin can
//! erase them with `view.erase_phantoms("exec")`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use super::Session;
use crate::phantoms::LAYOUT_BELOW;
use crate::window::DocId;

/// The phantom set key, as Sublime's `exec` uses it.
const KEY: &str = "exec";

/// The most phantoms one file gets; a broken build can print thousands.
const MAX_PER_FILE: usize = 100;

/// One phantom: 0-based row, 0-based column, message.
type Entry = (usize, usize, String);

/// What the last pass looked at; an equal state needs no new pass.
#[derive(PartialEq)]
struct Seen {
    /// The `exec` panel and its change count.
    panel: Option<(DocId, u64)>,
    /// The open documents.
    docs: Vec<DocId>,
    /// The `show_errors_inline` setting.
    enabled: bool,
}

/// What the build state remembers about the phantoms it put up.
#[derive(Default)]
pub(super) struct ResultPhantoms {
    seen: Option<Seen>,
    /// Hidden by `hide_build_errors` (or by closing the build panel) until
    /// the next build or `show_build_errors`.
    hidden: bool,
    /// The phantoms each document currently shows from this module.
    applied: HashMap<DocId, Vec<Entry>>,
}

/// The path as the file system names it, so `./src/a.rs` and `src/a.rs`
/// meet; a path that does not exist stays as written.
fn canonical(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// `#rrggbb` as three bytes.
fn parse_hex(hex: &str) -> Option<[u8; 3]> {
    let h = hex.trim().strip_prefix('#')?;
    if h.len() != 6 {
        return None;
    }
    let n = u32::from_str_radix(h, 16).ok()?;
    Some([(n >> 16) as u8, (n >> 8) as u8, n as u8])
}

/// True when `rgb` is a clearly coloured hue within 20 degrees of `target`.
fn near_hue(rgb: [u8; 3], target: f32) -> bool {
    let [r, g, b] = rgb.map(|v| v as f32 / 255.0);
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let d = max - min;
    if d < 0.25 {
        return false;
    }
    let h = if max == r {
        ((g - b) / d).rem_euclid(6.0)
    } else if max == g {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    } * 60.0;
    let diff = (h - target).abs();
    diff.min(360.0 - diff) <= 20.0
}

/// The colour for an error (`orange` false) or a warning: the scheme's own
/// `--redish` / `--orangish` when that is really red or orange (a scheme
/// with no such colour makes the variable fall back to its nearest hue,
/// which can be grey), else a red or orange that suits its background.
fn colour(vars: &std::collections::HashMap<String, String>, orange: bool) -> String {
    let (name, target) = if orange {
        ("--orangish", 30.0)
    } else {
        ("--redish", 0.0)
    };
    if let Some(c) = vars.get(name).and_then(|v| parse_hex(v))
        && near_hue(c, target)
    {
        return format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2]);
    }
    let dark = vars
        .get("--background")
        .and_then(|v| parse_hex(v))
        .is_some_and(|[r, g, b]| (r as u32 * 30 + g as u32 * 59 + b as u32 * 11) / 100 < 128);
    match (orange, dark) {
        (false, false) => "#c03030",
        (false, true) => "#ff6b6b",
        (true, false) => "#b86a10",
        (true, true) => "#e8a050",
    }
    .to_owned()
}

/// The minihtml of one phantom: the message's first line on a tinted box in
/// red, or orange for a warning. The text sits in a `span`, because text
/// directly in a block would paint the block's background once per word.
fn content(message: &str, vars: &std::collections::HashMap<String, String>) -> String {
    let first = message.lines().next().unwrap_or("").trim();
    let c = colour(vars, first.to_ascii_lowercase().starts_with("warning"));
    format!(
        "<body id=\"hl-build-error\"><div style=\"background-color: color({c} alpha(0.14)); \
         border-radius: 4px; padding: 2px 8px;\"><span style=\"color: {c};\">{}</span></div></body>",
        escape(first)
    )
}

impl Session {
    /// `show_build_errors` / `hide_build_errors`: shows or hides the boxes
    /// without forgetting the build output, so they can come back.
    pub fn set_build_errors_shown(&mut self, shown: bool) {
        self.build.phantoms.hidden = !shown;
    }

    /// Brings the inline error phantoms up to date with the `exec` panel.
    /// True if any document's phantoms changed.
    pub(super) fn sync_result_phantoms(&mut self) -> bool {
        let panel = self.find_output_panel("exec");
        let panel_key = panel.and_then(|id| {
            self.document(id)
                .map(|d| (id, d.view().buffer().change_count()))
        });
        let enabled = !self.build.phantoms.hidden
            && self
                .doc
                .settings()
                .is_none_or(|s| s.get_bool("show_errors_inline", true));
        let ids = self.doc_ids();
        let seen = Seen {
            panel: panel_key,
            docs: ids.clone(),
            enabled,
        };
        if self.build.phantoms.seen.as_ref() == Some(&seen) {
            return false;
        }
        self.build.phantoms.seen = Some(seen);

        let errors = match (panel, enabled) {
            (Some(id), true) => self.panel_errors(id),
            _ => Vec::new(),
        };
        let mut by_file: HashMap<PathBuf, Vec<Entry>> = HashMap::new();
        for (_, e) in errors {
            let Some(line) = e.line else { continue };
            let entry = (
                line.saturating_sub(1),
                e.column.unwrap_or(1).saturating_sub(1),
                e.message,
            );
            let list = by_file.entry(canonical(&e.file)).or_default();
            if list.len() < MAX_PER_FILE && !list.contains(&entry) {
                list.push(entry);
            }
        }

        let vars = self.doc.scheme().minihtml_vars();
        self.build.phantoms.applied.retain(|id, _| ids.contains(id));
        let mut changed = false;
        for id in ids {
            let wanted = if by_file.is_empty() {
                Vec::new()
            } else {
                self.document(id)
                    .and_then(|d| d.path())
                    .and_then(|p| by_file.get(&canonical(p)))
                    .cloned()
                    .unwrap_or_default()
            };
            let shown = self
                .build
                .phantoms
                .applied
                .get(&id)
                .map(Vec::as_slice)
                .unwrap_or_default();
            if shown == wanted.as_slice() {
                continue;
            }
            let Some(doc) = self.document_mut(id) else {
                continue;
            };
            doc.erase_plugin_phantoms(KEY);
            for (row, col, message) in &wanted {
                let pt = doc.view().buffer().text_point(*row, *col);
                doc.add_plugin_phantom(
                    KEY.to_owned(),
                    hl_text::Region::point(pt),
                    content(message, &vars),
                    LAYOUT_BELOW,
                    None,
                );
            }
            if wanted.is_empty() {
                self.build.phantoms.applied.remove(&id);
            } else {
                self.build.phantoms.applied.insert(id, wanted);
            }
            changed = true;
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::paths::DataDirs;

    /// A session on `dir/a.txt` (three lines) with an `exec` panel that
    /// parses `file:line:col: message`.
    fn setup() -> (tempfile::TempDir, Session, DocId) {
        let t = tempfile::tempdir().unwrap();
        let file = t.path().join("a.txt");
        std::fs::write(&file, "one\ntwo\nthree\n").unwrap();
        let mut s = Session::new(DataDirs::at(t.path().join("data")), Some(&file), false).unwrap();
        let panel = s.create_output_panel("exec", true);
        let dir = t.path().to_string_lossy().into_owned();
        s.reset_exec_panel(panel, r"^(.+?):(\d+):(\d+): (.*)$", "", &dir);
        (t, s, panel)
    }

    fn shown(s: &Session) -> Vec<(usize, String)> {
        s.doc
            .plugin_phantoms_mapped_ref()
            .into_iter()
            .map(|p| (s.doc.view().buffer().line_of(p.region.a), p.content))
            .collect()
    }

    #[test]
    fn build_errors_show_under_their_lines_and_clear_with_the_next_build() {
        let (t, mut s, panel) = setup();
        assert!(!s.sync_result_phantoms(), "an empty panel shows nothing");
        let file = t.path().join("a.txt");
        s.append_panel_line(panel, &format!("{}:2:2: bad <thing>", file.display()));
        s.append_panel_line(panel, &format!("{}:2:2: bad <thing>", file.display()));
        s.append_panel_line(panel, &format!("{}:3:1: warning: meh", file.display()));
        s.append_panel_line(panel, "other.txt:1:1: elsewhere");
        assert!(s.sync_result_phantoms());
        let got = shown(&s);
        assert_eq!(got.len(), 2, "the repeated error shows once: {got:?}");
        assert_eq!(got[0].0, 1);
        assert!(got[0].1.contains("bad &lt;thing&gt;"), "{}", got[0].1);
        assert!(got[0].1.contains("background-color"), "{}", got[0].1);
        assert_eq!(got[1].0, 2);
        assert_ne!(got[0].1, got[1].1, "warnings look different");
        assert!(!s.sync_result_phantoms(), "nothing changed, nothing to do");

        // The next build empties the panel.
        let dir = t.path().to_string_lossy().into_owned();
        s.reset_exec_panel(panel, r"^(.+?):(\d+):(\d+): (.*)$", "", &dir);
        assert!(s.sync_result_phantoms());
        assert!(shown(&s).is_empty());
    }

    #[test]
    fn colours_come_from_the_scheme_unless_it_has_no_red_or_orange() {
        let vars = |pairs: &[(&str, &str)]| {
            pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect::<std::collections::HashMap<_, _>>()
        };
        // A real red is used as it is.
        let v = vars(&[("--redish", "#d03020"), ("--background", "#ffffff")]);
        assert_eq!(colour(&v, false), "#d03020");
        // A grey `--redish` (the scheme has no red rule) is replaced, by a
        // light or dark variant depending on the background.
        let v = vars(&[("--redish", "#444444"), ("--background", "#ffffff")]);
        assert_eq!(colour(&v, false), "#c03030");
        let v = vars(&[("--redish", "#dddddd"), ("--background", "#101010")]);
        assert_eq!(colour(&v, false), "#ff6b6b");
        // A red `--orangish` is not orange.
        let v = vars(&[("--orangish", "#d03020"), ("--background", "#101010")]);
        assert_eq!(colour(&v, true), "#e8a050");
    }

    #[test]
    fn the_setting_turns_inline_errors_off() {
        let (t, mut s, panel) = setup();
        let file = t.path().join("a.txt");
        s.append_panel_line(panel, &format!("{}:1:1: oops", file.display()));
        s.doc
            .settings()
            .unwrap()
            .set("show_errors_inline", json!(false));
        s.sync_result_phantoms();
        assert!(shown(&s).is_empty());
        s.doc
            .settings()
            .unwrap()
            .set("show_errors_inline", json!(true));
        s.sync_result_phantoms();
        assert_eq!(shown(&s).len(), 1);
    }
}
