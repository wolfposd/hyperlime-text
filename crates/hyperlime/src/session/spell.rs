//! The window's spell checking (see [`crate::spell`]): starts the
//! separately installed provider when a view turns `spell_check` on, marks
//! the misspelled words of the visible lines with squiggly underlines (the
//! region key `"spell"`), and carries out the spelling commands:
//! `next_misspelling`, `prev_misspelling`, `spell_suggestions` (a quick
//! panel of replacements), `add_word` and `ignore_word`.
//!
//! Settings (Sublime's names): `spell_check` (per view, default off),
//! `dictionary` (passed to the provider, `Packages/...` resolved to a
//! path), `added_words`, `ignored_words`, `spelling_selector`; and
//! Hyperlime's `spell_check_provider` (the addon's command: a string or
//! `[program, args...]`).

use std::ops::Range;
use std::time::Duration;

use hl_text::Region;
use serde_json::{Value, json};

use super::Session;
use crate::frame::region_flags as rf;
use crate::spell::{self, SpellChecker};
use crate::window::DocId;

/// Region key of the misspellings.
pub const SPELL_KEY: &str = "spell";

/// How long marking the visible lines waits for their scopes.
const SCOPES_TIMEOUT: Duration = Duration::from_millis(30);

/// The window's spelling state.
#[derive(Debug, Default)]
pub(super) struct Spell {
    checker: Option<SpellChecker>,
    /// The provider command the checker runs (or failed to run).
    command: Option<Vec<String>>,
    /// What the visible marks were computed from: tab, text version, lines,
    /// answers version, settings.
    marked: Option<(DocId, u64, Range<usize>, u64, String)>,
}

fn string_list(v: Option<Value>) -> Vec<String> {
    match v {
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(|x| x.as_str().map(str::to_owned))
            .collect(),
        Some(Value::String(s)) if !s.is_empty() => vec![s],
        _ => Vec::new(),
    }
}

impl Session {
    /// The active view's spelling settings: on?, selector, words to skip.
    fn spell_settings(&self) -> (bool, String, Vec<String>) {
        let Some(st) = self.doc.settings() else {
            return (false, String::new(), Vec::new());
        };
        let on = st.get_bool("spell_check", false);
        let sel = st.get_str("spelling_selector", spell::DEFAULT_SELECTOR);
        let mut skip = string_list(st.get("added_words"));
        skip.extend(string_list(st.get("ignored_words")));
        (on, sel, skip)
    }

    /// Starts (or stops) the provider as the settings ask. Cheap when
    /// nothing changed; a provider that fails to start is reported once.
    fn sync_spell_checker(&mut self) -> bool {
        let (on, _, _) = self.spell_settings();
        if !on {
            return false;
        }
        let vs = self.store.view_settings(None);
        let command = string_list(vs.get("spell_check_provider"));
        if self.spell.command.as_ref() == Some(&command) {
            return self.spell.checker.is_some();
        }
        self.spell.command = Some(command.clone());
        self.spell.checker = None;
        self.spell.marked = None;
        if command.is_empty() {
            self.messages.push(
                "Spell check needs a provider: install one and set \"spell_check_provider\"".into(),
            );
            return false;
        }
        let packages = self.dirs.packages();
        let dictionaries: Vec<String> = string_list(vs.get("dictionary"))
            .into_iter()
            .map(|d| match d.strip_prefix("Packages/") {
                Some(rest) => packages.join(rest).to_string_lossy().into_owned(),
                None => d,
            })
            .collect();
        let added = string_list(vs.get("added_words"));
        match SpellChecker::start(&command, dictionaries, added, self.wake.clone()) {
            Ok(c) => {
                self.spell.checker = Some(c);
                true
            }
            Err(e) => {
                self.messages.push(e);
                false
            }
        }
    }

    /// The words to check on `lines` of the active document: `(region,
    /// word)` in scopes matching `spelling_selector`, minus added and
    /// ignored words. `None` if the scopes are not ready.
    fn spell_words(
        &mut self,
        lines: Range<usize>,
        timeout: Duration,
    ) -> Option<Vec<(Region, String)>> {
        let (_, sel, skip) = self.spell_settings();
        let ranges = self.doc.scope_ranges(lines, timeout)?;
        let buf = self.doc.view().buffer();
        let mut out = Vec::new();
        for (line, range, scope) in ranges {
            if !hl_syntax::matches_selector(&scope, &sel) {
                continue;
            }
            let start = buf.line_region(line).a + range.start;
            let text = buf.substr(Region::new(start, start + range.len()));
            for (off, w) in spell::words_in(&text) {
                if skip.iter().any(|s| s.eq_ignore_ascii_case(&w)) {
                    continue;
                }
                let a = start + off;
                out.push((Region::new(a, a + w.chars().count()), w));
            }
        }
        Some(out)
    }

    /// Marks the misspellings among `lines` (the visible ones) of the
    /// active document. Called by the window when it draws; does nothing
    /// unless the text, the lines, the provider's answers or the settings
    /// changed.
    /// True if the marks changed (the frame must be rebuilt).
    pub fn update_spelling(&mut self, lines: Range<usize>) -> bool {
        let (on, sel, skip) = self.spell_settings();
        if !on || !self.sync_spell_checker() {
            self.spell.marked = None;
            return self.doc.erase_plugin_regions(SPELL_KEY).is_some();
        }
        let version = self.spell.checker.as_ref().map_or(0, SpellChecker::version);
        let key = (
            self.active_id,
            self.doc.view().buffer().change_count(),
            lines.clone(),
            version,
            format!("{sel}|{skip:?}"),
        );
        if self.spell.marked.as_ref() == Some(&key) {
            return false;
        }
        let Some(words) = self.spell_words(lines, SCOPES_TIMEOUT) else {
            return false; // scopes not ready: try at the next draw
        };
        let Some(checker) = self.spell.checker.as_mut() else {
            return false;
        };
        checker.prefetch(words.iter().map(|(_, w)| w.clone()));
        let bad: Vec<Region> = words
            .iter()
            .filter(|(_, w)| checker.verdict(w) == Some(false))
            .map(|(r, _)| *r)
            .collect();
        let current = self.doc.plugin_regions_mapped(SPELL_KEY);
        self.spell.marked = Some(key);
        if current != bad {
            self.set_spell_regions(bad);
            return true;
        }
        false
    }

    fn set_spell_regions(&mut self, regions: Vec<Region>) {
        self.doc.add_plugin_regions(
            SPELL_KEY.to_owned(),
            regions,
            "region.redish invalid.illegal.spelling".to_owned(),
            String::new(),
            rf::DRAW_SQUIGGLY_UNDERLINE | rf::DRAW_NO_FILL | rf::DRAW_NO_OUTLINE,
            Vec::new(),
            String::new(),
            None,
            None,
        );
    }

    /// The misspelled words of the whole document (for the navigation
    /// commands), waiting up to 2 s for the provider.
    fn all_misspellings(&mut self) -> Vec<Region> {
        let n = self.doc.view().buffer().line_count();
        let Some(words) = self.spell_words(0..n, Duration::from_secs(2)) else {
            return Vec::new();
        };
        let Some(checker) = self.spell.checker.as_mut() else {
            return Vec::new();
        };
        checker.prefetch(words.iter().map(|(_, w)| w.clone()));
        let end = std::time::Instant::now() + Duration::from_secs(2);
        while words.iter().any(|(_, w)| checker.verdict(w).is_none())
            && std::time::Instant::now() < end
        {
            std::thread::sleep(Duration::from_millis(5));
        }
        words
            .iter()
            .filter(|(_, w)| checker.verdict(w) == Some(false))
            .map(|(r, _)| *r)
            .collect()
    }

    /// Carries out a spelling command; false if `name` is none.
    pub(super) fn spell_command(&mut self, name: &str, args: &Value) -> bool {
        match name {
            "next_misspelling" | "prev_misspelling" => {
                if !self.spell_settings().0 || !self.sync_spell_checker() {
                    self.messages.push("Spell check is off".into());
                    return true;
                }
                let all = self.all_misspellings();
                let caret = self.doc.view().selection().last().map_or(0, |r| r.end());
                let pick = if name == "next_misspelling" {
                    all.iter().find(|r| r.begin() >= caret).or(all.first())
                } else {
                    let begin = self.doc.view().selection().last().map_or(0, |r| r.begin());
                    all.iter().rev().find(|r| r.end() < begin).or(all.last())
                };
                match pick {
                    Some(r) => {
                        let r = *r;
                        self.doc
                            .view_mut()
                            .set_selection(hl_selection::Selection::from_regions([r]));
                    }
                    None => self.messages.push("No misspellings".into()),
                }
            }
            "spell_suggestions" => {
                let (word, start) = {
                    let caret = self.doc.view().selection().last().map_or(0, |r| r.begin());
                    self.doc.word_at(caret)
                };
                if word.is_empty() || !self.sync_spell_checker() {
                    return true;
                }
                let suggestions = self
                    .spell
                    .checker
                    .as_ref()
                    .map(|c| c.suggest(&word, 8, Duration::from_secs(2)))
                    .unwrap_or_default();
                if suggestions.is_empty() {
                    let from = self
                        .spell
                        .checker
                        .as_ref()
                        .and_then(SpellChecker::provider_name)
                        .unwrap_or_else(|| "the provider".into());
                    self.messages
                        .push(format!("No suggestions for {word} from {from}"));
                }
                let end = start + word.chars().count();
                self.shell_requests.push((
                    "show_suggestions".into(),
                    json!({"word": word, "a": start, "b": end, "suggestions": suggestions}),
                ));
            }
            "spell_replace" => {
                let n = |k: &str| args.get(k).and_then(Value::as_u64).map(|v| v as usize);
                if let (Some(a), Some(b), Some(text)) =
                    (n("a"), n("b"), args.get("text").and_then(Value::as_str))
                {
                    self.doc
                        .view_mut()
                        .set_selection(hl_selection::Selection::from_regions([Region::new(a, b)]));
                    self.run_command("insert", &json!({ "characters": text }));
                }
            }
            "add_word" | "ignore_word" => {
                let word = args
                    .get("word")
                    .and_then(Value::as_str)
                    .map_or_else(|| self.doc.word_at_caret(), str::to_owned);
                if word.is_empty() {
                    return true;
                }
                if name == "add_word" {
                    // Kept in the User Preferences, like Sublime.
                    let vs = self.store.view_settings(None);
                    let mut words = string_list(vs.get("added_words"));
                    if !words.contains(&word) {
                        words.push(word.clone());
                        if let Err(e) = self.save_preference("added_words", &json!(words)) {
                            self.messages
                                .push(format!("Could not save added_words: {e}"));
                        }
                    }
                    if let Some(c) = self.spell.checker.as_mut() {
                        c.add_word(&word);
                    }
                } else if let Some(st) = self.doc.settings() {
                    let mut words = string_list(st.get("ignored_words"));
                    if !words.contains(&word) {
                        words.push(word);
                        st.set("ignored_words", json!(words));
                    }
                }
                self.spell.marked = None;
            }
            _ => return false,
        }
        true
    }
}

#[cfg(test)]
mod tests;
