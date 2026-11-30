//! Snippet insertion and the snippet field session.
//!
//! `insert_snippet` expands a snippet (see [`hl_snippets`]) once per cursor,
//! selects field 1 (its placeholder and every plain mirror, one selection
//! each) and starts a *session*. While a session is active:
//!
//! - `next_field` / `prev_field` select the next / previous field (the
//!   numbered fields in ascending order). `next_field` on the last field puts
//!   the carets at `$0` (or the end of the snippet) and ends the session;
//!   `prev_field` on the first field stays there.
//! - Editing inside the current field updates its mirrors after every edit:
//!   each mirror is replaced by the (transformed) text of the placeholder, as
//!   part of the same undo step as the edit itself.
//! - Editing over a nested field (for example replacing the default of
//!   `${1:foo ${2:bar}}`) removes the nested field.
//! - The session ends on `clear_fields`, on undo/redo, and as soon as a
//!   command leaves a selection outside the current field.
//!
//! Inserting a snippet while a session is active replaces that session.
//!
//! `commit_completion {"prefix": p, "text": t | "snippet": s}` replaces the
//! prefix before each cursor (or the selection) with text or a snippet.

use hl_snippets::{Expansion, Snippet, SnippetContext, Transform};
use hl_text::{Bias, Change, Point, Region};
use hl_undo::Edit;
use serde_json::Value;

use crate::commands::Item;
use crate::{CommandResult, View, motion};

const FINAL: u32 = u32::MAX;

#[derive(Clone, Debug)]
enum Kind {
    Primary,
    Mirror(Option<Transform>),
    Final,
}

#[derive(Clone, Debug)]
struct Slot {
    field: u32,
    a: Point,
    b: Point,
    kind: Kind,
}

#[derive(Clone, Debug)]
struct Instance {
    slots: Vec<Slot>,
}

/// An active snippet session (see the module docs).
#[derive(Clone, Debug)]
pub(crate) struct Session {
    instances: Vec<Instance>,
    stops: Vec<u32>,
    current: u32,
}

impl Session {
    fn new(expansions: &[Expansion], starts: &[Point]) -> Session {
        let mut instances = Vec::new();
        let mut stops: Vec<u32> = Vec::new();
        for (e, &base) in expansions.iter().zip(starts) {
            let mut slots = Vec::new();
            for f in &e.fields {
                if let Some(p) = &f.primary {
                    slots.push(Slot {
                        field: f.number,
                        a: base + p.start,
                        b: base + p.end,
                        kind: Kind::Primary,
                    });
                    if !stops.contains(&f.number) {
                        stops.push(f.number);
                    }
                }
                for m in &f.mirrors {
                    slots.push(Slot {
                        field: f.number,
                        a: base + m.range.start,
                        b: base + m.range.end,
                        kind: Kind::Mirror(m.transform.clone()),
                    });
                }
            }
            slots.push(Slot {
                field: FINAL,
                a: base + e.end,
                b: base + e.end,
                kind: Kind::Final,
            });
            instances.push(Instance { slots });
        }
        stops.sort_unstable();
        let current = stops.first().copied().unwrap_or(FINAL);
        Session {
            instances,
            stops,
            current,
        }
    }

    /// Selections for `field`: placeholders and untransformed mirrors.
    fn selection_for(&self, field: u32) -> Vec<Item> {
        let mut out = Vec::new();
        for inst in &self.instances {
            for s in &inst.slots {
                let wanted = s.field == field
                    && matches!(s.kind, Kind::Primary | Kind::Mirror(None) | Kind::Final);
                if wanted {
                    out.push((Region::new(s.a, s.b), None));
                }
            }
        }
        out
    }

    /// Map slots through a buffer change.
    fn apply_change(&mut self, c: &Change) {
        let cur = self.current;
        let mut dead: Vec<u32> = Vec::new();
        for inst in &mut self.instances {
            let active = inst
                .slots
                .iter()
                .find(|s| s.field == cur && matches!(s.kind, Kind::Primary))
                .map(|s| (s.a, s.b));
            for s in &mut inst.slots {
                // Fields that contain the active placeholder grow with it.
                let ancestor =
                    active.is_some_and(|(pa, pb)| s.a <= pa && pb <= s.b && (s.a < pa || pb < s.b));
                if s.field == cur || ancestor {
                    s.a = c.map_point(s.a, Bias::Before);
                    s.b = c.map_point(s.b, Bias::After);
                } else {
                    // A change that overlaps the slot but does not lie inside
                    // it (it covers or cuts the slot) removes the field. A
                    // change inside the slot belongs to a nested field.
                    let end = c.pos + c.removed;
                    let inside = c.pos >= s.a && end <= s.b;
                    let overlaps = if c.removed == 0 {
                        c.pos > s.a && c.pos < s.b
                    } else {
                        c.pos < s.b && end > s.a
                    };
                    let touched = s.b > s.a && overlaps && !inside;
                    if touched && s.field != FINAL {
                        dead.push(s.field);
                    }
                    let a = c.map_point(s.a, Bias::After);
                    let b = if s.a == s.b {
                        a
                    } else {
                        c.map_point(s.b, Bias::Before)
                    };
                    s.a = a;
                    s.b = b.max(a);
                }
            }
        }
        if !dead.is_empty() {
            for inst in &mut self.instances {
                inst.slots.retain(|s| !dead.contains(&s.field));
            }
            self.stops.retain(|n| !dead.contains(n));
        }
    }

    /// True if every selection lies inside a slot of the current field.
    fn contains_selection(&self, regions: &[Region]) -> bool {
        regions.iter().all(|r| {
            self.instances.iter().any(|inst| {
                inst.slots.iter().any(|s| {
                    s.field == self.current
                        && !matches!(s.kind, Kind::Final)
                        && s.a <= r.begin()
                        && r.end() <= s.b
                })
            })
        })
    }
}

fn word_at(line: &[char], col: usize) -> String {
    let is = |c: char| c.is_alphanumeric() || c == '_';
    let mut s = col.min(line.len());
    let mut e = s;
    while s > 0 && is(line[s - 1]) {
        s -= 1;
    }
    while e < line.len() && is(line[e]) {
        e += 1;
    }
    line[s..e].iter().collect()
}

impl View {
    /// Tell the view where its document lives (for `$TM_FILENAME` and
    /// `$TM_FILEPATH`).
    pub fn set_file_path(&mut self, path: Option<String>) {
        self.file_path = path;
    }

    /// Set the function that maps an `insert_snippet {"name": ...}` argument
    /// (for instance a `Packages/.../x.sublime-snippet` path) to snippet
    /// contents.
    pub fn set_snippet_resolver(&mut self, resolver: Option<crate::SnippetResolver>) {
        self.snippet_resolver = resolver;
    }

    /// True while a snippet session has a later field (the keymap context for
    /// binding Tab to `next_field`). `next_field` on the last field ends the
    /// session at `$0`.
    pub fn has_next_field(&self) -> bool {
        self.snippet.is_some()
    }

    /// True while a snippet session has an earlier field (Shift+Tab).
    pub fn has_prev_field(&self) -> bool {
        self.snippet
            .as_ref()
            .is_some_and(|s| s.stops.first().is_some_and(|f| *f != s.current))
    }

    /// The identifier characters directly before the last cursor: the prefix
    /// to complete.
    pub fn completion_prefix(&self) -> String {
        let Some(r) = self.selection.last() else {
            return String::new();
        };
        let caret = r.begin();
        let line = self.buffer.line_of(caret);
        let start = self.buffer.line_region(line).a;
        let text = self.buffer.substr(Region::new(start, caret));
        hl_snippets::prefix_at(&text, text.chars().count())
    }

    pub(crate) fn cmd_insert_snippet(&mut self, args: &Value) -> CommandResult {
        let contents = match args.get("contents").and_then(Value::as_str) {
            Some(c) => c.to_string(),
            None => match args.get("name").and_then(Value::as_str) {
                Some(name) => match self.snippet_resolver.as_ref().and_then(|f| f(name)) {
                    Some(c) => c,
                    None => return CommandResult::Error(format!("unknown snippet {name:?}")),
                },
                None => {
                    return CommandResult::Error(
                        "insert_snippet needs \"contents\" or \"name\"".into(),
                    );
                }
            },
        };
        match Snippet::parse(&contents) {
            Ok(snip) => {
                let regs = self.regions();
                self.insert_snippet_at(&regs, &snip, true);
                CommandResult::Handled
            }
            Err(e) => CommandResult::Error(e.to_string()),
        }
    }

    /// Replace each region with the snippet's expansion and start a session.
    /// With `use_selection` false `$SELECTION` is empty (completions).
    fn insert_snippet_at(&mut self, regs: &[Region], snip: &Snippet, use_selection: bool) {
        self.snippet = None;
        let tab = self.tab();
        let expansions: Vec<Expansion> = regs
            .iter()
            .map(|r| {
                let line = self.buffer.line_of(r.begin());
                let line_text = self.buffer.substr(self.buffer.line_region(line));
                let chars: Vec<char> = line_text.chars().collect();
                let col = r.begin() - self.buffer.line_region(line).a;
                let ctx = SnippetContext {
                    selection: if use_selection {
                        self.buffer.substr(*r)
                    } else {
                        String::new()
                    },
                    filename: self
                        .file_path
                        .as_ref()
                        .map(|p| p.rsplit(['/', '\\']).next().unwrap_or(p).to_string()),
                    filepath: self.file_path.clone(),
                    line_index: col,
                    line_number: line + 1,
                    current_line: line_text,
                    current_word: word_at(&chars, col),
                    soft_tabs: self.settings.translate_tabs_to_spaces,
                    tab_size: tab,
                    indent: motion::leading_ws(&self.buffer, line),
                    translate_tabs_to_spaces: self.settings.translate_tabs_to_spaces,
                    extra: Default::default(),
                };
                snip.expand(&ctx)
            })
            .collect();
        let specs: Vec<(Region, String)> = regs
            .iter()
            .zip(&expansions)
            .map(|(r, e)| (*r, e.text.clone()))
            .collect();
        let mut session = None;
        self.edit("insert_snippet", specs, |ap, _| {
            let s = Session::new(&expansions, &ap.starts);
            let items = if s.stops.is_empty() {
                s.selection_for(FINAL)
            } else {
                s.selection_for(s.current)
            };
            if !s.stops.is_empty() {
                session = Some(s);
            }
            items
        });
        self.snippet = session;
    }

    /// `next_field` / `prev_field`.
    pub(crate) fn cmd_next_field(&mut self, forward: bool) -> CommandResult {
        let Some(s) = self.snippet.as_mut() else {
            return CommandResult::Handled;
        };
        let items;
        if forward {
            match s.stops.iter().find(|n| **n > s.current).copied() {
                Some(n) => {
                    s.current = n;
                    items = s.selection_for(n);
                }
                None => {
                    items = s.selection_for(FINAL);
                    self.snippet = None;
                }
            }
        } else {
            if let Some(n) = s.stops.iter().rev().find(|n| **n < s.current).copied() {
                s.current = n;
            }
            items = s.selection_for(s.current);
        }
        self.set_regions(items);
        CommandResult::Handled
    }

    /// `commit_completion {"prefix", "text" | "snippet"}`.
    pub(crate) fn cmd_commit_completion(&mut self, args: &Value) -> CommandResult {
        let n = args
            .get("prefix")
            .and_then(Value::as_str)
            .map_or(0, |p| p.chars().count());
        let regs: Vec<Region> = self
            .regions()
            .into_iter()
            .map(|r| {
                if r.is_empty() {
                    Region::new(r.a.saturating_sub(n), r.a)
                } else {
                    r
                }
            })
            .collect();
        if let Some(text) = args.get("text").and_then(Value::as_str) {
            self.snippet = None;
            let specs = regs.iter().map(|r| (*r, text.to_string())).collect();
            self.edit("insert", specs, |ap, _| {
                ap.starts
                    .iter()
                    .zip(&ap.lens)
                    .map(|(&s, &l)| (Region::point(s + l), None))
                    .collect()
            });
            CommandResult::Handled
        } else if let Some(src) = args.get("snippet").and_then(Value::as_str) {
            match Snippet::parse(src) {
                Ok(snip) => {
                    self.insert_snippet_at(&regs, &snip, false);
                    CommandResult::Handled
                }
                Err(e) => CommandResult::Error(e.to_string()),
            }
        } else {
            CommandResult::Error("commit_completion needs \"text\" or \"snippet\"".into())
        }
    }

    /// Called by `edit` after the edit's own changes: keep the session's
    /// slots in step and refresh mirrors. Mirror edits join the open undo
    /// transaction.
    pub(crate) fn snippet_after_edit(&mut self, changes: &[Change]) {
        let Some(mut s) = self.snippet.take() else {
            return;
        };
        for c in changes {
            s.apply_change(c);
        }
        let mut guard = 0;
        loop {
            guard += 1;
            if guard > 10_000 {
                break;
            }
            let Some((a, b, new)) = self.stale_mirror(&s) else {
                break;
            };
            let region = Region::new(a, b);
            let removed = self.buffer.substr(region);
            self.buffer.replace(region, &new);
            self.history.record(Edit::new(a, removed, new.clone()));
            let ch = Change::replace(a, b - a, new.chars().count());
            s.apply_change(&ch);
            let mut sel = self.selection.clone();
            sel.map_through(&[ch]);
            self.selection = sel;
        }
        self.snippet = Some(s);
    }

    /// A mirror of the current field whose text differs from what it should
    /// show.
    fn stale_mirror(&self, s: &Session) -> Option<(Point, Point, String)> {
        for inst in &s.instances {
            let Some(primary) = inst
                .slots
                .iter()
                .find(|x| x.field == s.current && matches!(x.kind, Kind::Primary))
            else {
                continue;
            };
            let ptext = self.buffer.substr(Region::new(primary.a, primary.b));
            for m in &inst.slots {
                let Kind::Mirror(t) = &m.kind else { continue };
                if m.field != s.current {
                    continue;
                }
                let want = t
                    .as_ref()
                    .map_or_else(|| ptext.clone(), |t| t.apply(&ptext));
                if self.buffer.substr(Region::new(m.a, m.b)) != want {
                    return Some((m.a, m.b, want));
                }
            }
        }
        None
    }

    /// Called after every command: end the session when it no longer applies.
    pub(crate) fn snippet_validate(&mut self, name: &str) {
        let Some(s) = &self.snippet else { return };
        let history_cmd = matches!(name, "undo" | "redo" | "soft_undo" | "soft_redo");
        if history_cmd || !s.contains_selection(&self.regions()) {
            self.snippet = None;
        }
    }
}
