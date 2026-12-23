//! Background syntax highlighting.
//!
//! The [`Highlighter`] lives on a worker thread together with a
//! [`BufferSnapshot`] of the text. The UI thread owns a [`Highlights`]
//! handle that never waits for the worker (except in the explicit blocking
//! methods used by the snapshot mode and tests):
//!
//! * [`Highlights::spans`] returns whatever is cached for the lines asked
//!   for (lines with nothing cached come back with no spans, i.e. plain
//!   text) and tells the worker which range is visible.
//! * The worker parses forward from the nearest checkpoint in small chunks,
//!   looking at its inbox between chunks, so a newer request (an edit, a
//!   scroll) pre-empts a long parse. When the visible range is done it sends
//!   the spans back, tagged with the epoch (syntax/scheme generation) and the
//!   buffer version they were computed for, and calls the wake callback so
//!   the event loop redraws. With nothing left to do it keeps parsing toward
//!   the end of the file, so later jumps are cheap.
//! * Queries ([`Highlights::scope_at`], [`Highlights::symbols`]) are extra
//!   request types answered on the worker from the same `Highlighter` and
//!   snapshot, over a one-shot channel, tagged with the buffer version they
//!   were computed for. They are *blocking with a timeout* on the UI side
//!   because their callers (the keymap's `selector` context, which the
//!   matcher evaluates synchronously during a key press) cannot wait for an
//!   event: [`SCOPE_TIMEOUT`] (20 ms) for scopes, [`SYMBOL_TIMEOUT`] for the
//!   full symbol pass. A scope answer is cached per (epoch, version, point)
//!   so a chord asking several `selector` conditions pays once, and an
//!   unanswered query is `None` (callers treat it as "unknown"). Requests
//!   are ordered behind the edit that precedes them, so an answer always
//!   describes the text the UI sent last; the version tag guards against a
//!   late answer for an older text.
//! * Edits send a fresh snapshot plus the line invalidation. Replies for any
//!   other epoch/version are dropped. Meanwhile the cache is *mapped*
//!   through the edit: lines before it keep their spans, an edit inside one
//!   line adjusts that line's span offsets, later lines shift; everything
//!   from the edit on, and the lines a branch point rewind could reach before
//!   it ([`Highlighter::first_affected_line`]), is marked not fresh until the
//!   worker confirms it.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use hl_buffer::{BufferSnapshot, LineSource};
use hl_style::StyledSpan;
use hl_syntax::{
    ColorScheme, Highlighter, Metadata, OutlineNode, Symbol, SymbolList, SyntaxId, Syntaxes,
};

/// Lines parsed between two looks at the worker's inbox: a scope lookup
/// (typing asks for one per keystroke) waits for the chunk in progress, so
/// keep it to a few milliseconds of parsing (1000 lines took ~75 ms for
/// Rust). Looking at the inbox is a `try_recv`, so small chunks cost
/// nothing measurable.
const CHUNK: usize = 64;
/// Cached lines kept at most; beyond it lines far from the viewport go.
const CACHE_LIMIT: usize = 8000;

/// How long the UI waits for a scope answer (see the module docs).
#[cfg(not(test))]
pub const SCOPE_TIMEOUT: Duration = Duration::from_millis(20);
/// Under test the machine may be loaded: wait generously.
#[cfg(test)]
pub const SCOPE_TIMEOUT: Duration = Duration::from_secs(10);
/// How long the UI waits for the symbol list of a document.
#[cfg(not(test))]
pub const SYMBOL_TIMEOUT: Duration = Duration::from_secs(3);
/// Under test: generous.
#[cfg(test)]
pub const SYMBOL_TIMEOUT: Duration = Duration::from_secs(60);
/// Scope answers remembered per document.
const SCOPE_CACHE: usize = 16;

/// Event posted to the UI loop when new spans have arrived.
#[derive(Clone, Copy, Debug)]
pub struct HighlightsReady;

type Wake = Arc<Mutex<Option<Box<dyn Fn() + Send>>>>;

enum Request {
    /// The text changed. `invalidate` is `(first changed line, line delta)`.
    Sync {
        snapshot: BufferSnapshot,
        invalidate: Option<(usize, isize)>,
    },
    /// New syntax and/or scheme; everything cached is void.
    Reset {
        epoch: u64,
        syntaxes: Syntaxes,
        syntax: SyntaxId,
        scheme: Box<ColorScheme>,
        snapshot: BufferSnapshot,
    },
    /// Highlight this line range next.
    Want(Range<usize>),
    /// The scope at a char offset; answered over `reply`.
    Scope {
        point: usize,
        reply: Sender<Answer<Option<String>>>,
    },
    /// The symbols of the buffer; answered over `reply`.
    Symbols {
        metadata: Box<Metadata>,
        reply: Sender<Answer<Vec<Symbol>>>,
    },
    /// The scopes of a range of lines (see
    /// [`Highlighter::scope_ranges`]).
    ScopeRanges {
        lines: Range<usize>,
        reply: Sender<Answer<ScopeRanges>>,
    },
    /// The index lists: `(definitions, references)`.
    IndexSymbols {
        metadata: Box<Metadata>,
        reply: Sender<Answer<IndexLists>>,
    },
    /// The nested outline of the buffer; answered over `reply`.
    Outline {
        metadata: Box<Metadata>,
        reply: Sender<Answer<Vec<OutlineNode>>>,
    },
    /// Turn background parsing past the viewport on or off.
    #[cfg_attr(not(test), allow(dead_code))] // only the benchmark turns it off
    Fill(bool),
}

/// A query answer with the buffer version it describes.
struct Answer<T> {
    version: u64,
    value: T,
}

struct Reply {
    epoch: u64,
    version: u64,
    first: usize,
    spans: Vec<Vec<StyledSpan>>,
}

// ---------------------------------------------------------------- worker

struct Worker {
    rx: Receiver<Request>,
    tx: Sender<Reply>,
    wake: Wake,
    /// Created on the worker thread: with the Oniguruma engine a
    /// `Highlighter` is not `Send`.
    hl: Highlighter,
    snap: BufferSnapshot,
    epoch: u64,
    want: Option<Range<usize>>,
    fill: bool,
    fill_done: bool,
}

impl Worker {
    fn apply(&mut self, req: Request) {
        match req {
            Request::Sync {
                snapshot,
                invalidate,
            } => {
                if let Some((line, delta)) = invalidate {
                    self.hl.invalidate_from_line(line, delta);
                }
                self.snap = snapshot;
                self.fill_done = false;
            }
            Request::Reset {
                epoch,
                syntaxes,
                syntax,
                scheme,
                snapshot,
            } => {
                self.hl.set_syntax(&syntaxes, syntax);
                self.hl.set_scheme(&scheme);
                self.epoch = epoch;
                self.snap = snapshot;
                self.fill_done = false;
            }
            Request::Want(r) => self.want = Some(r),
            Request::Scope { point, reply } => {
                // Parse (and keep) the states up to the line first: the
                // lookup itself stores nothing, so without this each lookup
                // past the parsed frontier re-parses everything before it.
                let line = self.snap.line_of(point);
                self.hl.highlight_lines(&self.snap, line..line);
                let value = self.hl.scope_at(&self.snap, point);
                let _ = reply.send(Answer {
                    version: self.snap.version(),
                    value,
                });
            }
            Request::ScopeRanges { lines, reply } => {
                self.hl
                    .highlight_lines(&self.snap, lines.start..lines.start);
                let value = self.hl.scope_ranges(&self.snap, lines);
                let _ = reply.send(Answer {
                    version: self.snap.version(),
                    value,
                });
            }
            Request::IndexSymbols { metadata, reply } => {
                let mut lists = self.hl.symbols_for_lists(
                    &self.snap,
                    &metadata,
                    &[SymbolList::Indexed, SymbolList::References],
                );
                let refs = lists.pop().unwrap_or_default();
                let defs = lists.pop().unwrap_or_default();
                let _ = reply.send(Answer {
                    version: self.snap.version(),
                    value: (defs, refs),
                });
            }
            Request::Symbols { metadata, reply } => {
                let value = self.hl.symbols(&self.snap, &metadata);
                let _ = reply.send(Answer {
                    version: self.snap.version(),
                    value,
                });
            }
            Request::Outline { metadata, reply } => {
                let value = self.hl.outline(&self.snap, &metadata);
                let _ = reply.send(Answer {
                    version: self.snap.version(),
                    value,
                });
            }
            Request::Fill(on) => {
                self.fill = on;
                self.fill_done = false;
            }
        }
    }

    /// Applies everything queued. `Err` if the UI side is gone.
    fn drain(&mut self) -> Result<bool, ()> {
        let mut any = false;
        loop {
            match self.rx.try_recv() {
                Ok(r) => {
                    self.apply(r);
                    any = true;
                }
                Err(TryRecvError::Empty) => return Ok(any),
                Err(TryRecvError::Disconnected) => return Err(()),
            }
        }
    }

    /// Parses (without collecting spans) up to `target`, in chunks. Returns
    /// false if a message arrived and interrupted it.
    fn advance_to(&mut self, target: usize) -> Result<bool, ()> {
        let mut pos = self.hl.frontier();
        while pos < target {
            pos = (pos + CHUNK).min(target);
            self.hl.highlight_lines(&self.snap, pos..pos);
            if self.drain()? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn run(mut self) {
        loop {
            let idle = self.want.is_none() && (!self.fill || self.fill_done);
            if idle {
                match self.rx.recv() {
                    Ok(r) => self.apply(r),
                    Err(_) => return,
                }
            }
            if self.drain().is_err() {
                return;
            }
            if let Some(range) = self.want.clone() {
                let n = self.snap.line_count();
                match self.advance_to(range.start.min(n)) {
                    Ok(true) => {}
                    Ok(false) => continue,
                    Err(()) => return,
                }
                let spans = self.hl.highlight_lines(&self.snap, range.clone());
                self.want = None;
                let reply = Reply {
                    epoch: self.epoch,
                    version: self.snap.version(),
                    first: range.start.min(n),
                    spans,
                };
                if self.tx.send(reply).is_err() {
                    return;
                }
                if let Ok(g) = self.wake.lock()
                    && let Some(f) = g.as_ref()
                {
                    f();
                }
            } else if self.fill && !self.fill_done {
                let n = self.snap.line_count();
                let target = (self.hl.frontier() + CHUNK).min(n);
                let before = self.hl.frontier();
                self.hl.highlight_lines(&self.snap, target..target);
                if target >= n || self.hl.frontier() <= before {
                    self.fill_done = true;
                }
            }
        }
    }
}

// ------------------------------------------------------------- UI handle

#[derive(Debug)]
struct CachedLine {
    spans: Vec<StyledSpan>,
    fresh: bool,
}

/// A single-line edit, for mapping cached spans through it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LineEdit {
    /// Column (chars) of the edit.
    pub col: usize,
    /// Chars removed.
    pub removed: usize,
    /// Chars inserted (none of them a newline).
    pub inserted: usize,
}

fn map_col(p: usize, e: LineEdit) -> usize {
    if p < e.col {
        p
    } else if p >= e.col + e.removed {
        p + e.inserted - e.removed
    } else {
        e.col
    }
}

fn map_spans(spans: &[StyledSpan], e: LineEdit) -> Vec<StyledSpan> {
    let mut out: Vec<StyledSpan> = Vec::with_capacity(spans.len() + 1);
    for s in spans {
        let (start, end) = (map_col(s.start, e), map_col(s.end, e));
        if start >= end {
            continue;
        }
        match out.last_mut() {
            Some(l) if l.style == s.style && l.end == start => l.end = end,
            _ => out.push(StyledSpan {
                start,
                end,
                style: s.style,
            }),
        }
    }
    out
}

/// A cached scope answer: `((epoch, version, point), scope)`.
type ScopeEntry = ((u64, u64, usize), Option<String>);
/// Cached symbols: `((epoch, version), symbols)`.
type SymbolEntry = ((u64, u64), Vec<Symbol>);
/// Scopes of a range of lines: `(line, char range in the line, scope)`.
pub type ScopeRanges = Vec<(usize, Range<usize>, String)>;
/// The project index's lists of a buffer: `(definitions, references)`.
pub type IndexLists = (Vec<Symbol>, Vec<Symbol>);
type IndexEntry = ((u64, u64), IndexLists);
type PendingIndex = ((u64, u64), Receiver<Answer<IndexLists>>);
/// Cached outline: `((epoch, version), nodes)`.
type OutlineEntry = ((u64, u64), Vec<OutlineNode>);
type PendingOutline = ((u64, u64), Receiver<Answer<Vec<OutlineNode>>>);

/// UI-side handle to the highlighter worker. See the [module docs](self).
pub struct Highlights {
    tx: Sender<Request>,
    rx: Receiver<Reply>,
    wake: Wake,
    lines: BTreeMap<usize, CachedLine>,
    epoch: u64,
    version: u64,
    /// The request last sent, with the stamp it was sent under.
    requested: Option<(Range<usize>, u64, u64)>,
    /// The range of the latest [`spans`](Self::spans) call.
    visible: Range<usize>,
    /// Recent scope answers `((epoch, version, point), scope)`, newest last.
    scope_cache: RefCell<Vec<ScopeEntry>>,
    /// A scope lookup that timed out and is still being worked on: until it
    /// is answered, new lookups don't wait (the worker is busy parsing a
    /// long way, e.g. to the middle of a large file just opened, and every
    /// keystroke would otherwise stall for the full timeout).
    late_scope: RefCell<Option<Receiver<Answer<Option<String>>>>>,
    /// The symbols of one `(epoch, version)`.
    symbol_cache: RefCell<Option<SymbolEntry>>,
    index_cache: RefCell<Option<IndexEntry>>,
    /// An index-symbols request still being worked on, for its `(epoch,
    /// version)`: a later call picks its answer up instead of asking again
    /// (and a caller that cannot wait finds it cached next time).
    index_pending: RefCell<Option<PendingIndex>>,
    /// The outline of one `(epoch, version)`, and the request for it still
    /// being worked on (see [`outline`](Self::outline)).
    outline_cache: RefCell<Option<OutlineEntry>>,
    outline_pending: RefCell<Option<PendingOutline>>,
}

impl std::fmt::Debug for Highlights {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Highlights")
            .field("cached", &self.lines.len())
            .field("epoch", &self.epoch)
            .field("version", &self.version)
            .finish_non_exhaustive()
    }
}

impl Highlights {
    /// Starts a worker for `snapshot`.
    pub fn new(
        syntaxes: &Syntaxes,
        syntax: SyntaxId,
        scheme: &ColorScheme,
        snapshot: BufferSnapshot,
    ) -> Highlights {
        let (tx, wrx) = mpsc::channel();
        let (wtx, rx) = mpsc::channel();
        let wake: Wake = Arc::new(Mutex::new(None));
        let version = snapshot.version();
        let (syntaxes, scheme) = (syntaxes.clone(), scheme.clone());
        let (wake2, snap) = (wake.clone(), snapshot);
        thread::Builder::new()
            .name("hl-highlight".into())
            .stack_size(8 << 20)
            .spawn(move || {
                Worker {
                    rx: wrx,
                    tx: wtx,
                    wake: wake2,
                    hl: Highlighter::new(&syntaxes, syntax, &scheme),
                    snap,
                    epoch: 0,
                    want: None,
                    fill: true,
                    fill_done: false,
                }
                .run()
            })
            .expect("spawn highlight worker");
        Highlights {
            tx,
            rx,
            wake,
            lines: BTreeMap::new(),
            epoch: 0,
            version,
            requested: None,
            visible: 0..0,
            scope_cache: RefCell::new(Vec::new()),
            late_scope: RefCell::new(None),
            symbol_cache: RefCell::new(None),
            index_cache: RefCell::new(None),
            index_pending: RefCell::new(None),
            outline_cache: RefCell::new(None),
            outline_pending: RefCell::new(None),
        }
    }

    /// Sets the callback the worker calls (from its thread) after it has
    /// sent new spans.
    pub fn set_wake(&self, f: impl Fn() + Send + 'static) {
        if let Ok(mut g) = self.wake.lock() {
            *g = Some(Box::new(f));
        }
    }

    /// Enables or disables parsing past the viewport while idle.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn set_background_fill(&self, on: bool) {
        let _ = self.tx.send(Request::Fill(on));
    }

    /// The text changed; `snapshot` is the new text. `line` is the first
    /// changed line and `delta` the change in line count. `simple`, if the
    /// edit was confined to `line`, lets the cached spans of that line be
    /// adjusted instead of dropped.
    pub fn edited(
        &mut self,
        snapshot: BufferSnapshot,
        line: usize,
        delta: isize,
        simple: Option<LineEdit>,
    ) {
        self.version = snapshot.version();
        self.map_cache(line, delta, simple);
        let _ = self.tx.send(Request::Sync {
            snapshot,
            invalidate: Some((line, delta)),
        });
    }

    /// Switches syntax and/or colour scheme: the cache is dropped.
    pub fn reset(
        &mut self,
        syntaxes: &Syntaxes,
        syntax: SyntaxId,
        scheme: &ColorScheme,
        snapshot: BufferSnapshot,
    ) {
        self.epoch += 1;
        self.version = snapshot.version();
        self.lines.clear();
        self.requested = None;
        self.scope_cache.borrow_mut().clear();
        *self.symbol_cache.borrow_mut() = None;
        *self.index_cache.borrow_mut() = None;
        *self.index_pending.borrow_mut() = None;
        *self.outline_cache.borrow_mut() = None;
        *self.outline_pending.borrow_mut() = None;
        let _ = self.tx.send(Request::Reset {
            epoch: self.epoch,
            syntaxes: syntaxes.clone(),
            syntax,
            scheme: Box::new(scheme.clone()),
            snapshot,
        });
    }

    fn map_cache(&mut self, line: usize, delta: isize, simple: Option<LineEdit>) {
        // A `fail` on the edited line may rewind to a branch point on an
        // earlier line: those lines keep their spans until the worker
        // confirms them.
        for (_, c) in self
            .lines
            .range_mut(Highlighter::first_affected_line(line)..line)
        {
            c.fresh = false;
        }
        let mut tail = self.lines.split_off(&line);
        let first = tail.remove(&line);
        if let (Some(c), Some(e)) = (first, simple) {
            self.lines.insert(
                line,
                CachedLine {
                    spans: map_spans(&c.spans, e),
                    fresh: false,
                },
            );
        }
        if delta < 0 {
            // Lines (line, line + |delta|] no longer exist.
            let gone = line + delta.unsigned_abs();
            tail = tail.split_off(&(gone + 1));
        }
        for (k, mut v) in tail {
            v.fresh = false;
            if let Some(k) = k.checked_add_signed(delta) {
                self.lines.insert(k, v);
            }
        }
    }

    /// Installs arrived replies; true if the cache changed. Never blocks.
    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        while let Ok(r) = self.rx.try_recv() {
            changed |= self.install(r);
        }
        changed
    }

    fn install(&mut self, r: Reply) -> bool {
        if r.epoch != self.epoch || r.version != self.version {
            return false; // stale
        }
        for (i, spans) in r.spans.into_iter().enumerate() {
            self.lines
                .insert(r.first + i, CachedLine { spans, fresh: true });
        }
        if self.lines.len() > CACHE_LIMIT {
            let lo = self.visible.start.saturating_sub(CACHE_LIMIT / 4);
            let hi = self.visible.end + CACHE_LIMIT / 4;
            self.lines.retain(|k, _| (lo..hi).contains(k));
        }
        true
    }

    fn is_fresh(&self, range: &Range<usize>) -> bool {
        range
            .clone()
            .all(|l| self.lines.get(&l).is_some_and(|c| c.fresh))
    }

    /// Spans for `range`, one `Vec` per line (empty for lines not highlighted
    /// yet: draw them plain), clamped like the highlighter to the number of
    /// lines available. Records `range` as the visible range and asks the
    /// worker for it if anything in it is missing or stale. Never blocks.
    pub fn spans(&mut self, range: Range<usize>, line_count: usize) -> Vec<Vec<StyledSpan>> {
        self.spans_filtered(range, line_count, |_| true)
    }

    /// Like [`spans`](Self::spans), but lines for which `keep` is false are
    /// returned empty without copying their spans (hidden folded lines).
    pub fn spans_filtered(
        &mut self,
        range: Range<usize>,
        line_count: usize,
        keep: impl Fn(usize) -> bool,
    ) -> Vec<Vec<StyledSpan>> {
        self.poll();
        let range = range.start.min(line_count)..range.end.min(line_count);
        self.visible = range.clone();
        if !self.is_fresh(&range) {
            let stamp = (range.clone(), self.epoch, self.version);
            if self.requested.as_ref() != Some(&stamp) {
                let _ = self.tx.send(Request::Want(range.clone()));
                self.requested = Some(stamp);
            }
        }
        range
            .map(|l| {
                if !keep(l) {
                    return Vec::new();
                }
                self.lines
                    .get(&l)
                    .map(|c| c.spans.clone())
                    .unwrap_or_default()
            })
            .collect()
    }

    /// The scope name at char offset `point` (see
    /// [`Highlighter::scope_at`]), asked of the worker and waited for at most
    /// `timeout`. `None` if the worker did not answer in time (or `point` is
    /// past the end): callers treat that as "unknown". Cached per
    /// (epoch, version, point).
    pub fn scope_at(&self, point: usize, timeout: Duration) -> Option<String> {
        let key = (self.epoch, self.version, point);
        if let Some((_, v)) = self.scope_cache.borrow().iter().find(|(k, _)| *k == key) {
            return v.clone();
        }
        let busy = {
            let mut late = self.late_scope.borrow_mut();
            match late.as_ref().map(Receiver::try_recv) {
                Some(Err(TryRecvError::Empty)) => true,
                Some(_) => {
                    *late = None;
                    false
                }
                None => false,
            }
        };
        if busy {
            return None;
        }
        let (reply, rx) = mpsc::channel();
        self.tx.send(Request::Scope { point, reply }).ok()?;
        let answer = match rx.recv_timeout(timeout) {
            Ok(a) => a,
            Err(RecvTimeoutError::Timeout) => {
                *self.late_scope.borrow_mut() = Some(rx);
                return None;
            }
            Err(RecvTimeoutError::Disconnected) => return None,
        };
        if answer.version != self.version {
            return None;
        }
        let mut cache = self.scope_cache.borrow_mut();
        if cache.len() >= SCOPE_CACHE {
            cache.remove(0);
        }
        cache.push((key, answer.value.clone()));
        answer.value
    }

    /// The symbols of the buffer for `metadata`, computed by the worker (a
    /// full pass: about 0.6 s for 90k lines) and waited for at most
    /// `timeout`; cached until the text or syntax changes. `None` on
    /// timeout. The cache assumes one `metadata` per syntax, which holds
    /// because the metadata derives from the syntax.
    pub fn symbols(&self, metadata: &Metadata, timeout: Duration) -> Option<Vec<Symbol>> {
        let key = (self.epoch, self.version);
        if let Some((k, v)) = &*self.symbol_cache.borrow()
            && *k == key
        {
            return Some(v.clone());
        }
        let (reply, rx) = mpsc::channel();
        self.tx
            .send(Request::Symbols {
                metadata: Box::new(metadata.clone()),
                reply,
            })
            .ok()?;
        let answer = rx.recv_timeout(timeout).ok()?;
        if answer.version != self.version {
            return None;
        }
        *self.symbol_cache.borrow_mut() = Some((key, answer.value.clone()));
        Some(answer.value)
    }

    /// The scopes of `lines`: `(line, char range in the line, scope)`, each
    /// line tiled (see [`Highlighter::scope_ranges`]). Waited for at most
    /// `timeout`; `None` if the worker is slower or the text changed.
    pub fn scope_ranges(&self, lines: Range<usize>, timeout: Duration) -> Option<ScopeRanges> {
        let (reply, rx) = mpsc::channel();
        self.tx.send(Request::ScopeRanges { lines, reply }).ok()?;
        let answer = rx.recv_timeout(timeout).ok()?;
        (answer.version == self.version).then_some(answer.value)
    }

    /// The buffer's lists for the project index (`showInIndexedSymbolList`
    /// definitions, `showInIndexedReferenceList` references), like
    /// [`symbols`](Self::symbols): waited for at most `timeout`, cached
    /// until the text or syntax changes.
    pub fn index_symbols(&self, metadata: &Metadata, timeout: Duration) -> Option<IndexLists> {
        let key = (self.epoch, self.version);
        if let Some((k, v)) = &*self.index_cache.borrow()
            && *k == key
        {
            return Some(v.clone());
        }
        let mut pending = self.index_pending.borrow_mut();
        if pending.as_ref().is_none_or(|(k, _)| *k != key) {
            let (reply, rx) = mpsc::channel();
            self.tx
                .send(Request::IndexSymbols {
                    metadata: Box::new(metadata.clone()),
                    reply,
                })
                .ok()?;
            *pending = Some((key, rx));
        }
        let answer = match pending.as_ref().map(|(_, rx)| rx.recv_timeout(timeout)) {
            Some(Ok(a)) => a,
            // Still being worked on: keep waiting for it next time.
            Some(Err(mpsc::RecvTimeoutError::Timeout)) => return None,
            _ => {
                *pending = None;
                return None;
            }
        };
        *pending = None;
        if answer.version != self.version {
            return None;
        }
        *self.index_cache.borrow_mut() = Some((key, answer.value.clone()));
        Some(answer.value)
    }

    /// The nested outline of the buffer for `metadata`, like
    /// [`index_symbols`](Self::index_symbols): waited for at most `timeout`
    /// and cached until the text or syntax changes. With a zero timeout
    /// this never blocks: `None` means the outline is being computed, and a
    /// later call (the shell polls on its tick) picks the answer up.
    pub fn outline(&self, metadata: &Metadata, timeout: Duration) -> Option<Vec<OutlineNode>> {
        let key = (self.epoch, self.version);
        if let Some((k, v)) = &*self.outline_cache.borrow()
            && *k == key
        {
            return Some(v.clone());
        }
        let mut pending = self.outline_pending.borrow_mut();
        if pending.as_ref().is_none_or(|(k, _)| *k != key) {
            let (reply, rx) = mpsc::channel();
            self.tx
                .send(Request::Outline {
                    metadata: Box::new(metadata.clone()),
                    reply,
                })
                .ok()?;
            *pending = Some((key, rx));
        }
        let answer = match pending.as_ref().map(|(_, rx)| rx.recv_timeout(timeout)) {
            Some(Ok(a)) => a,
            Some(Err(mpsc::RecvTimeoutError::Timeout)) => return None,
            _ => {
                *pending = None;
                return None;
            }
        };
        *pending = None;
        if answer.version != self.version {
            return None;
        }
        *self.outline_cache.borrow_mut() = Some((key, answer.value.clone()));
        Some(answer.value)
    }

    /// Spans already in the cache for `line` (empty if not
    /// highlighted yet), without recording a visible range or asking the
    /// worker for anything (the minimap uses this: background filling
    /// highlights it eventually).
    pub fn cached_line(&self, line: usize) -> &[StyledSpan] {
        self.lines.get(&line).map_or(&[], |c| c.spans.as_slice())
    }

    /// True if everything in the visible range is up to date.
    pub fn visible_is_fresh(&self) -> bool {
        self.is_fresh(&self.visible)
    }

    /// Blocks until the visible range (as of the latest [`spans`](Self::spans)
    /// call) is up to date. Only for the snapshot mode and tests.
    pub fn wait_visible(&mut self, timeout: Duration) -> bool {
        let deadline = std::time::Instant::now() + timeout;
        self.poll();
        while !self.visible_is_fresh() {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            match self.rx.recv_timeout(left) {
                Ok(r) => {
                    self.install(r);
                }
                Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => return false,
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hl_buffer::Buffer;
    use hl_text::Region;
    use std::time::Instant;

    const WAIT: Duration = Duration::from_secs(120);

    fn setup(text: &str) -> (Buffer, Highlights, Syntaxes, ColorScheme, SyntaxId) {
        let syn = Syntaxes::with_defaults();
        let scheme = ColorScheme::default_dark();
        let id = syn.for_first_line("#!/usr/bin/env python").expect("python");
        let buf = Buffer::from_str(text);
        let hs = Highlights::new(&syn, id, &scheme, buf.snapshot());
        (buf, hs, syn, scheme, id)
    }

    fn fresh_spans(
        syn: &Syntaxes,
        id: SyntaxId,
        scheme: &ColorScheme,
        buf: &Buffer,
        r: Range<usize>,
    ) -> Vec<Vec<StyledSpan>> {
        Highlighter::new(syn, id, scheme).highlight_lines(buf, r)
    }

    #[test]
    fn index_symbols_without_waiting_fills_the_cache_later() {
        // Large enough that the worker needs a while for the whole file.
        let text: String = (0..60_000)
            .map(|i| format!("def f{i}(x):\n    return g{i}(x)\n"))
            .collect();
        let (_buf, hs, syn, _scheme, _id) = setup(&text);
        let md = syn.metadata_for_scope("source.python");
        let t = Instant::now();
        let first = hs.index_symbols(&md, Duration::ZERO);
        assert!(
            t.elapsed() < Duration::from_millis(100),
            "no waiting: {:?}",
            t.elapsed()
        );
        // The one request keeps going; later calls pick its answer up.
        let end = Instant::now() + WAIT;
        let mut got = first;
        while got.is_none() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(20));
            got = hs.index_symbols(&md, Duration::ZERO);
        }
        let (defs, _refs) = got.expect("answer arrives");
        assert_eq!(defs.len(), 60_000);
        assert!(hs.index_pending.borrow().is_none());
        // Cached now: answered at once.
        assert!(hs.index_symbols(&md, Duration::ZERO).is_some());
    }

    #[test]
    fn outline_without_waiting_fills_the_cache_later() {
        let text = "class A:\n    def f(self):\n        pass\n\ndef g():\n    pass\n";
        let (mut buf, mut hs, syn, _scheme, _id) = setup(text);
        let md = syn.metadata_for_scope("source.python");
        let end = Instant::now() + WAIT;
        let mut got = hs.outline(&md, Duration::ZERO);
        while got.is_none() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(5));
            got = hs.outline(&md, Duration::ZERO);
        }
        let nodes = got.expect("answer arrives");
        assert_eq!(nodes.len(), 2);
        assert_eq!(nodes[0].name, "A");
        assert_eq!(nodes[0].children.len(), 1);
        assert_eq!(nodes[0].children[0].name, "f");
        // Cached: answered at once, and an edit makes it stale again.
        assert!(hs.outline(&md, Duration::ZERO).is_some());
        edit(&mut buf, &mut hs, Region::new(0, 0), "x");
        // (A fast worker may answer the first call already, so only the
        // content tells that the old outline is gone: "xclass A:" is no class.)
        let end = Instant::now() + WAIT;
        let mut got = hs.outline(&md, Duration::ZERO);
        while got.is_none() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(5));
            got = hs.outline(&md, Duration::ZERO);
        }
        let nodes = got.expect("refreshed");
        assert!(nodes.iter().all(|n| n.name != "A"), "{nodes:?}");
    }

    /// Applies an edit the way `Document` does.
    fn edit(buf: &mut Buffer, hs: &mut Highlights, region: Region, text: &str) {
        let before = buf.line_count();
        let c = buf.replace(region, text);
        let line = buf.line_of(c.pos);
        let delta = buf.line_count() as isize - before as isize;
        hs.edited(buf.snapshot(), line, delta, None);
    }

    fn sample(n: usize) -> String {
        let mut s = String::new();
        for i in 0..n {
            s.push_str(&format!("def f{i}(x):\n    return x + {i}  # c\n"));
        }
        s
    }

    #[test]
    fn scope_lookups_do_not_wait_while_a_late_one_is_parsing() {
        let text = sample(40_000);
        let (buf, hs, ..) = setup(&text);
        let far = buf.len() - 3;
        // Far past anything parsed: the worker cannot answer in 1 ms.
        assert_eq!(hs.scope_at(far, Duration::from_millis(1)), None);
        // While it is still at it, a new lookup returns at once.
        let t = Instant::now();
        assert_eq!(hs.scope_at(0, WAIT), None);
        assert!(t.elapsed() < Duration::from_secs(1), "{:?}", t.elapsed());
        // Once the late answer is in, lookups wait for answers again (and
        // the states it parsed are kept: the far lookup is quick now).
        let deadline = Instant::now() + WAIT;
        let scope = loop {
            if let Some(s) = hs.scope_at(far, WAIT) {
                break s;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        };
        assert!(scope.starts_with("source.python"), "{scope}");
    }

    #[test]
    fn an_edit_refreshes_lines_a_branch_point_reaches_back_to() {
        let syn = Syntaxes::with_defaults();
        let scheme = ColorScheme::default_dark();
        let id = syn.by_name("JavaScript").expect("js");
        let mut buf = Buffer::from_str("const g = (a,\n  b);\nlet z = 1;\n");
        let mut hs = Highlights::new(&syn, id, &scheme, buf.snapshot());
        let n = buf.line_count();
        hs.spans(0..n, n);
        assert!(hs.wait_visible(WAIT));
        let before = hs.cached_line(0).to_vec();
        // ` => a` on line 1 makes line 0's group the arrow function's
        // parameters: line 0 is refreshed although the edit is below it.
        let at = buf.line_region(1).a + "  b)".len();
        edit(&mut buf, &mut hs, Region::point(at), " => a");
        // Only line 0 is visible: it must still be asked for again.
        let n = buf.line_count();
        hs.spans(0..1, n);
        assert!(!hs.visible_is_fresh(), "line 0 is stale after the edit");
        assert!(hs.wait_visible(WAIT));
        let after = hs.spans(0..1, n);
        assert_ne!(after[0], before);
        assert_eq!(after, fresh_spans(&syn, id, &scheme, &buf, 0..1));
    }

    #[test]
    fn matches_fresh_highlighter_after_edits() {
        let text = sample(300);
        let (mut buf, mut hs, syn, scheme, id) = setup(&text);
        let n = buf.line_count();
        hs.spans(0..40, n);
        assert!(hs.wait_visible(WAIT));
        // A series of edits, incl. opening/closing a triple-quoted string.
        edit(&mut buf, &mut hs, Region::point(0), "\"\"\"");
        edit(&mut buf, &mut hs, Region::point(100), "x");
        edit(&mut buf, &mut hs, Region::new(10, 40), "");
        edit(&mut buf, &mut hs, Region::point(5), "\n\n");
        for range in [0..50usize, 100..140, 500..560] {
            let n = buf.line_count();
            let got = hs.spans(range.clone(), n);
            assert!(hs.wait_visible(WAIT));
            let got2 = hs.spans(range.clone(), n);
            assert_eq!(got2, fresh_spans(&syn, id, &scheme, &buf, range));
            drop(got);
        }
        edit(&mut buf, &mut hs, Region::point(0), "# ");
        let n = buf.line_count();
        hs.spans(0..30, n);
        assert!(hs.wait_visible(WAIT));
        assert_eq!(
            hs.spans(0..30, n),
            fresh_spans(&syn, id, &scheme, &buf, 0..30)
        );
    }

    #[test]
    fn stale_results_are_dropped() {
        let (mut buf, mut hs, _syn, _scheme, _id) = setup(&sample(50));
        let n = buf.line_count();
        hs.spans(0..10, n);
        // Make a reply for the old version arrive after an edit.
        let deadline = Instant::now() + WAIT;
        let old = loop {
            match hs.rx.recv_timeout(Duration::from_millis(50)) {
                Ok(r) => break r,
                Err(_) => assert!(Instant::now() < deadline),
            }
        };
        let c = buf.insert(0, "x");
        hs.edited(buf.snapshot(), buf.line_of(c.pos), 0, None);
        assert!(!hs.install(old), "stale reply must be ignored");
        assert!(hs.lines.values().all(|c| !c.fresh));
        // A reply from another epoch is ignored too.
        let reply = Reply {
            epoch: 99,
            version: hs.version,
            first: 0,
            spans: vec![Vec::new()],
        };
        assert!(!hs.install(reply));
    }

    #[test]
    fn ui_path_never_blocks() {
        // Big enough that parsing to the end takes much longer than the test.
        let text = sample(150_000);
        let (buf, mut hs, _syn, _scheme, _id) = setup(&text);
        let n = buf.line_count();
        let t = Instant::now();
        let spans = hs.spans(n - 50..n, n);
        let took = t.elapsed();
        assert_eq!(spans.len(), 50);
        assert!(spans.iter().all(Vec::is_empty), "plain until highlighted");
        assert!(took < Duration::from_millis(100), "took {took:?}");
        // And an edit followed by another frame is just as quick.
        let mut buf = buf;
        let t = Instant::now();
        let c = buf.insert(0, "x");
        hs.edited(buf.snapshot(), 0, 0, None);
        let _ = c;
        hs.spans(n - 50..n, n);
        assert!(t.elapsed() < Duration::from_millis(100));
        // A scroll back to the top pre-empts the long parse.
        hs.spans(0..50, n);
        assert!(hs.wait_visible(Duration::from_secs(60)));
        assert!(hs.spans(0..50, n).iter().any(|l| !l.is_empty()));
    }

    #[test]
    fn mapped_line_edit() {
        use hl_style::{Rgba, Style};
        let st = |c| Style {
            foreground: Rgba::rgb(c, 0, 0),
            ..Style::default()
        };
        let spans = vec![
            StyledSpan {
                start: 0,
                end: 3,
                style: st(1),
            },
            StyledSpan {
                start: 3,
                end: 8,
                style: st(2),
            },
        ];
        // Insert two chars at col 3: the first span grows, the second shifts.
        let m = map_spans(
            &spans,
            LineEdit {
                col: 3,
                removed: 0,
                inserted: 2,
            },
        );
        assert_eq!((m[0].start, m[0].end, m[1].start, m[1].end), (0, 5, 5, 10));
        // Delete cols 2..5.
        let m = map_spans(
            &spans,
            LineEdit {
                col: 2,
                removed: 3,
                inserted: 0,
            },
        );
        assert_eq!((m[0].start, m[0].end, m[1].start, m[1].end), (0, 2, 2, 5));
    }
}
