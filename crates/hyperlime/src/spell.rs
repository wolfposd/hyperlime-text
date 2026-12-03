//! Spell checking through a separately installed provider.
//!
//! Hyperlime ships no dictionaries and no checker: a spell check *provider*
//! is an addon the user downloads separately. It is a program that speaks
//! newline-delimited JSON on stdin / stdout (the same message shape as the
//! plugin host, see `docs/spell-check-provider.md`), named by the
//! `spell_check_provider` setting. Running it as its own process keeps the
//! editor free of unsafe dynamic loading, lets the addon be written in any
//! language, and a crash of it cannot take the editor down.
//!
//! The editor side ([`SpellChecker`]) runs the provider on a worker thread:
//! words to check are batched and their answers cached (a word is asked
//! about once per session), suggestions are asked on demand. Which words
//! are checked (visible text in scopes matching `spelling_selector`, see
//! [`words_in`]) and how misspellings are shown live in the session.

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

/// How long `initialize` and `check` may take.
const CALL_TIMEOUT: Duration = Duration::from_secs(5);
/// Words sent per `check` request.
const BATCH: usize = 500;

/// Sublime's default `spelling_selector`: prose in markup, strings and
/// comments, not code.
pub const DEFAULT_SELECTOR: &str = "markup.raw, source string.quoted - punctuation - meta.preprocessor.include, source comment - source comment.block.preprocessor, -(source, constant, keyword, storage, support, variable, markup.underline.link, meta.tag)";

/// Wakes the window (redraw with new answers).
pub type Wake = Arc<dyn Fn() + Send + Sync>;

/// What the provider said about words: `true` = correct.
type Verdicts = Arc<Mutex<HashMap<String, bool>>>;

enum Req {
    Check(Vec<String>),
    Suggest {
        word: String,
        max: usize,
        reply: Sender<Vec<String>>,
    },
    AddWord(String),
}

/// The window's connection to the provider (see the [module docs](self)).
pub struct SpellChecker {
    tx: Sender<Req>,
    verdicts: Verdicts,
    /// Words sent and not answered yet.
    asked: HashSet<String>,
    /// Bumped by the worker when answers arrive.
    version: Arc<std::sync::atomic::AtomicU64>,
    /// The provider's name, once it answered `initialize`.
    name: Arc<Mutex<Option<String>>>,
}

impl std::fmt::Debug for SpellChecker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SpellChecker").finish_non_exhaustive()
    }
}

impl SpellChecker {
    /// Starts `command` (program and arguments) and initializes it with
    /// `dictionaries` (the `dictionary` setting, resolved to paths) and
    /// `added` words. Errors if the command is empty or cannot start.
    pub fn start(
        command: &[String],
        dictionaries: Vec<String>,
        added: Vec<String>,
        wake: Option<Wake>,
    ) -> Result<SpellChecker, String> {
        let (prog, args) = command
            .split_first()
            .ok_or("spell_check_provider is empty")?;
        let mut cmd = std::process::Command::new(prog);
        cmd.args(args);
        let w = wake.clone();
        let proc = hl_ipc::HostProcess::spawn(
            cmd,
            Arc::new(move || {
                if let Some(w) = &w {
                    w();
                }
            }),
            Arc::new(|line: &str| crate::app_event::log(&format!("spell provider: {line}"))),
        )
        .map_err(|e| format!("cannot start the spell check provider {prog}: {e}"))?;
        let (tx, rx) = mpsc::channel();
        let verdicts: Verdicts = Arc::new(Mutex::new(HashMap::new()));
        let version = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let name = Arc::new(Mutex::new(None));
        let worker = Worker {
            proc,
            rx,
            verdicts: verdicts.clone(),
            version: version.clone(),
            name: name.clone(),
            wake,
        };
        std::thread::Builder::new()
            .name("hl-spell".into())
            .spawn(move || worker.run(dictionaries, added))
            .map_err(|e| e.to_string())?;
        Ok(SpellChecker {
            tx,
            verdicts,
            asked: HashSet::new(),
            version,
            name,
        })
    }

    /// Whether `word` is spelled correctly: `None` if not known yet (it is
    /// queued for the provider; [`version`](Self::version) changes when the
    /// answer arrives).
    pub fn verdict(&mut self, word: &str) -> Option<bool> {
        let known = self.verdicts.lock().ok().and_then(|v| v.get(word).copied());
        if known.is_none() && self.asked.insert(word.to_owned()) {
            let _ = self.tx.send(Req::Check(vec![word.to_owned()]));
        }
        known
    }

    /// Asks about several words at once (cheaper than one by one).
    pub fn prefetch(&mut self, words: impl IntoIterator<Item = String>) {
        let known = self.verdicts.lock().map(|v| v.clone()).unwrap_or_default();
        let new: Vec<String> = words
            .into_iter()
            .filter(|w| !known.contains_key(w) && self.asked.insert(w.clone()))
            .collect();
        for chunk in new.chunks(BATCH) {
            let _ = self.tx.send(Req::Check(chunk.to_vec()));
        }
    }

    /// Bumped whenever answers arrived.
    pub fn version(&self) -> u64 {
        self.version.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// The provider's name (`initialize`'s answer), once known.
    pub fn provider_name(&self) -> Option<String> {
        self.name.lock().ok().and_then(|n| n.clone())
    }

    /// Up to `max` suggestions for `word`, waiting at most `timeout`.
    pub fn suggest(&self, word: &str, max: usize, timeout: Duration) -> Vec<String> {
        let (reply, rx) = mpsc::channel();
        let req = Req::Suggest {
            word: word.to_owned(),
            max,
            reply,
        };
        if self.tx.send(req).is_err() {
            return Vec::new();
        }
        rx.recv_timeout(timeout).unwrap_or_default()
    }

    /// Adds `word` to the provider's user dictionary; it counts as correct
    /// from now on.
    pub fn add_word(&mut self, word: &str) {
        if let Ok(mut v) = self.verdicts.lock() {
            v.insert(word.to_owned(), true);
        }
        self.version
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let _ = self.tx.send(Req::AddWord(word.to_owned()));
    }
}

struct Worker {
    proc: hl_ipc::HostProcess,
    rx: Receiver<Req>,
    verdicts: Verdicts,
    version: Arc<std::sync::atomic::AtomicU64>,
    name: Arc<Mutex<Option<String>>>,
    wake: Option<Wake>,
}

impl Worker {
    fn call(&mut self, method: &str, params: Value) -> Option<Value> {
        match self
            .proc
            .peer
            .call(method, params, CALL_TIMEOUT, &mut |m, _| {
                Err(format!("the editor serves no requests ({m})"))
            }) {
            Ok(v) => Some(v),
            Err(e) => {
                crate::app_event::log(&format!("spell provider {method}: {e}"));
                None
            }
        }
    }

    fn run(mut self, dictionaries: Vec<String>, added: Vec<String>) {
        let init = self.call(
            "initialize",
            json!({"dictionaries": dictionaries, "added_words": added}),
        );
        if let Ok(mut n) = self.name.lock() {
            *n = Some(
                init.as_ref()
                    .and_then(|v| v.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or("spell check provider")
                    .to_owned(),
            );
        }
        while let Ok(req) = self.rx.recv() {
            match req {
                Req::Check(mut words) => {
                    // Take whatever else is queued too, up to a batch.
                    let mut later = Vec::new();
                    while let Ok(more) = self.rx.try_recv() {
                        match more {
                            Req::Check(w) if words.len() < BATCH => words.extend(w),
                            other => later.push(other),
                        }
                    }
                    self.check_words(words);
                    for r in later {
                        self.handle_other(r);
                    }
                }
                other => self.handle_other(other),
            }
            if self.proc.peer.is_closed() {
                crate::app_event::log("spell provider exited");
                return;
            }
        }
        self.proc.shutdown(Duration::from_millis(500));
    }

    /// Asks the provider about `words` and records the verdicts.
    fn check_words(&mut self, words: Vec<String>) {
        let res = self.call("check", json!({ "words": words }));
        let misspelled: HashSet<String> = res
            .as_ref()
            .and_then(|v| v.get("misspelled"))
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        if res.is_some()
            && let Ok(mut v) = self.verdicts.lock()
        {
            for w in words {
                let ok = !misspelled.contains(&w);
                v.insert(w, ok);
            }
        }
        self.version
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if let Some(w) = &self.wake {
            w();
        }
    }

    fn handle_other(&mut self, req: Req) {
        match req {
            Req::Suggest { word, max, reply } => {
                let s = self
                    .call("suggest", json!({"word": word, "max": max}))
                    .and_then(|v| v.get("suggestions").cloned())
                    .and_then(|v| v.as_array().cloned())
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default();
                let _ = reply.send(s);
            }
            Req::AddWord(w) => {
                let _ = self.proc.peer.notify("add_word", json!({ "word": w }));
            }
            Req::Check(w) => self.check_words(w),
        }
    }
}

/// The words to check in `text` (one line's segment in a spelling scope),
/// as `(char offset in text, word)`. A word is a run of letters, with
/// apostrophes inside (`don't`); words with digits or underscores are
/// skipped, as are camelCase / PascalCase names (a capital after the first
/// letter) and single letters. All-caps words (acronyms) are skipped too.
pub fn words_in(text: &str) -> Vec<(usize, String)> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if !chars[i].is_alphanumeric() && chars[i] != '_' {
            i += 1;
            continue;
        }
        let start = i;
        while i < chars.len()
            && (chars[i].is_alphanumeric()
                || chars[i] == '_'
                || (matches!(chars[i], '\'' | '\u{2019}')
                    && i + 1 < chars.len()
                    && chars[i + 1].is_alphabetic()
                    && i > start))
        {
            i += 1;
        }
        let w: String = chars[start..i].iter().collect();
        let letters = w.chars().filter(|c| c.is_alphabetic()).count();
        let plain = w
            .chars()
            .all(|c| c.is_alphabetic() || matches!(c, '\'' | '\u{2019}'));
        let inner_capital = w.chars().skip(1).any(char::is_uppercase);
        let all_caps = w
            .chars()
            .filter(|c| c.is_alphabetic())
            .all(char::is_uppercase);
        if plain && letters >= 2 && !(inner_capital && !all_caps) && !all_caps {
            out.push((start, w));
        }
    }
    out
}

#[cfg(test)]
pub(crate) mod tests;
