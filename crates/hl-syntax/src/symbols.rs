//! Symbol extraction (Goto Symbol, `@` in Goto Anything).

use std::collections::HashMap;
use std::ops::Range;

use hl_buffer::LineSource;
use syntect::parsing::Scope;

use crate::highlighter::{Highlighter, scopes_string};
use crate::metadata::{Metadata, SymbolList, Transform};

/// Coarse classification of a symbol, derived from its `entity.name.*` scope.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SymbolKind {
    /// `entity.name.function`, methods.
    Function,
    /// `entity.name.class`.
    Class,
    /// `entity.name.struct`, `union`.
    Struct,
    /// `entity.name.enum`.
    Enum,
    /// `entity.name.trait`, `interface`.
    Trait,
    /// `entity.name.module`, `namespace`.
    Module,
    /// `entity.name.type` (type aliases and other types), `impl`.
    Type,
    /// `entity.name.constant`.
    Constant,
    /// Headings: `entity.name.section`, `markup.heading`.
    Section,
}

/// One entry of a symbol list.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Symbol {
    /// Display name, after `symbolTransformation`.
    pub name: String,
    /// Where it is in the buffer, in chars.
    pub region: Range<usize>,
    /// Classification, if the scope tells.
    pub kind: Option<SymbolKind>,
    /// Scope name at the start of the symbol.
    pub scope: String,
}

fn kind_of(stack: &[String]) -> Option<SymbolKind> {
    for s in stack.iter().rev() {
        let kind = match s.as_str() {
            s if s.starts_with("entity.name.function") || s.starts_with("entity.name.method") => {
                SymbolKind::Function
            }
            s if s.starts_with("entity.name.class") => SymbolKind::Class,
            s if s.starts_with("entity.name.struct") || s.starts_with("entity.name.union") => {
                SymbolKind::Struct
            }
            s if s.starts_with("entity.name.enum") => SymbolKind::Enum,
            s if s.starts_with("entity.name.trait") || s.starts_with("entity.name.interface") => {
                SymbolKind::Trait
            }
            s if s.starts_with("entity.name.module") || s.starts_with("entity.name.namespace") => {
                SymbolKind::Module
            }
            s if s.starts_with("entity.name.type") || s.starts_with("entity.name.impl") => {
                SymbolKind::Type
            }
            s if s.starts_with("entity.name.constant") => SymbolKind::Constant,
            s if s.starts_with("entity.name.section") || s.starts_with("markup.heading") => {
                SymbolKind::Section
            }
            _ => continue,
        };
        return Some(kind);
    }
    None
}

struct Resolved<'a> {
    shown: bool,
    transform: Option<&'a Transform>,
    kind: Option<SymbolKind>,
    scope: String,
}

/// A symbol run being extended over adjacent pieces of one line.
struct Run<'a, E> {
    name: String,
    line: usize,
    /// Byte offset where the run ends in its line.
    end: usize,
    char_start: usize,
    chars: usize,
    transform: Option<&'a Transform>,
    kind: Option<SymbolKind>,
    scope: String,
    extra: E,
}

/// Turns the pieces of text (one scope stack each, in buffer order) into
/// symbols: runs of adjacent pieces on one line whose scope stack the
/// metadata's symbol rules show, transformed and trimmed. `E` is extra data
/// recorded with each symbol, taken from the run's first piece.
pub(crate) struct RunCollector<'a, E> {
    buf: &'a dyn LineSource,
    metadata: &'a Metadata,
    lists: Vec<SymbolList>,
    cache: HashMap<Vec<Scope>, Vec<Resolved<'a>>>,
    runs: Vec<Option<Run<'a, E>>>,
    out: Vec<Vec<(Symbol, E)>>,
}

impl<'a, E> RunCollector<'a, E> {
    pub(crate) fn new(
        buf: &'a dyn LineSource,
        metadata: &'a Metadata,
        lists: &[SymbolList],
    ) -> Self {
        RunCollector {
            buf,
            metadata,
            lists: lists.to_vec(),
            cache: HashMap::new(),
            runs: lists.iter().map(|_| None).collect(),
            out: lists.iter().map(|_| Vec::new()).collect(),
        }
    }

    /// Adds the piece `bytes` of `text` (line `line`, newline included) whose
    /// scope stack is `scopes`. `extra` is called only if the piece starts a
    /// run.
    pub(crate) fn piece(
        &mut self,
        line: usize,
        text: &str,
        bytes: Range<usize>,
        scopes: &[Scope],
        extra: &dyn Fn() -> E,
    ) {
        if !self.cache.contains_key(scopes) {
            let strings: Vec<String> = scopes.iter().map(|s| s.build_string()).collect();
            let refs: Vec<&str> = strings.iter().map(String::as_str).collect();
            let metadata = self.metadata;
            let resolved = self
                .lists
                .iter()
                .map(|&list| {
                    let (shown, transform) = metadata.resolve_symbol(&refs, list);
                    Resolved {
                        shown,
                        transform,
                        kind: if shown { kind_of(&strings) } else { None },
                        scope: if shown {
                            scopes_string(scopes)
                        } else {
                            String::new()
                        },
                    }
                })
                .collect();
            self.cache.insert(scopes.to_vec(), resolved);
        }
        let Self {
            buf,
            cache,
            runs,
            out,
            ..
        } = self;
        let content_end = bytes
            .end
            .min(text.strip_suffix('\n').map_or(text.len(), str::len));
        for (i, res) in cache[scopes].iter().enumerate() {
            let run = &mut runs[i];
            let continues = run
                .as_ref()
                .is_some_and(|r| r.line == line && r.end == bytes.start);
            if !res.shown || !continues {
                close(run.take(), &mut out[i]);
            }
            if !res.shown || bytes.start >= content_end {
                continue;
            }
            let piece = &text[bytes.start..content_end];
            match run.as_mut() {
                Some(r) => {
                    r.name.push_str(piece);
                    r.end = bytes.end;
                    r.chars += piece.chars().count();
                }
                None => {
                    let line_start = buf.full_line_region(line).begin();
                    *run = Some(Run {
                        name: piece.to_owned(),
                        line,
                        end: bytes.end,
                        char_start: line_start + text[..bytes.start].chars().count(),
                        chars: piece.chars().count(),
                        transform: res.transform,
                        kind: res.kind,
                        scope: res.scope.clone(),
                        extra: extra(),
                    });
                }
            }
        }
    }

    /// Closes the open runs and returns, per list, its symbols in position
    /// order.
    pub(crate) fn finish(self) -> Vec<Vec<(Symbol, E)>> {
        let mut out = self.out;
        for (i, run) in self.runs.into_iter().enumerate() {
            close(run, &mut out[i]);
        }
        out
    }
}

fn close<E>(run: Option<Run<'_, E>>, out: &mut Vec<(Symbol, E)>) {
    let Some(r) = run else { return };
    let name = match r.transform {
        Some(t) => t.apply(&r.name),
        None => r.name,
    };
    let name = name.trim().to_owned();
    if !name.is_empty() {
        out.push((
            Symbol {
                name,
                region: r.char_start..r.char_start + r.chars,
                kind: r.kind,
                scope: r.scope,
            },
            r.extra,
        ));
    }
}

impl Highlighter {
    /// The symbols of the buffer for the local symbol list
    /// (`showInSymbolList`). See [`symbols_for`](Self::symbols_for).
    pub fn symbols(&self, buf: &dyn LineSource, metadata: &Metadata) -> Vec<Symbol> {
        self.symbols_for(buf, metadata, SymbolList::Local)
    }

    /// The symbols for the project index (`showInIndexedSymbolList`).
    pub fn indexed_symbols(&self, buf: &dyn LineSource, metadata: &Metadata) -> Vec<Symbol> {
        self.symbols_for(buf, metadata, SymbolList::Indexed)
    }

    /// The references for the project index (`showInIndexedReferenceList`).
    pub fn indexed_references(&self, buf: &dyn LineSource, metadata: &Metadata) -> Vec<Symbol> {
        self.symbols_for(buf, metadata, SymbolList::References)
    }

    /// Scans the whole buffer once (from the first checkpoint; nothing is
    /// cached, run it on the worker thread) and collects the contiguous runs
    /// of text, within one line, whose scope stack the metadata's symbol
    /// rules show. Names are passed through the matching transformation;
    /// symbols whose transformed name is empty are dropped. Ordered by
    /// position.
    pub fn symbols_for(
        &self,
        buf: &dyn LineSource,
        metadata: &Metadata,
        list: SymbolList,
    ) -> Vec<Symbol> {
        self.symbols_for_lists(buf, metadata, &[list])
            .pop()
            .unwrap_or_default()
    }

    /// [`symbols_for`](Self::symbols_for) for several lists in one pass
    /// (one parse of the buffer): one result per entry of `lists`.
    pub fn symbols_for_lists(
        &self,
        buf: &dyn LineSource,
        metadata: &Metadata,
        lists: &[SymbolList],
    ) -> Vec<Vec<Symbol>> {
        let mut collector = RunCollector::new(buf, metadata, lists);
        self.scan(buf, 0..buf.line_count(), |line, text, bytes, path| {
            collector.piece(line, text, bytes, path.as_slice(), &|| ());
        });
        collector
            .finish()
            .into_iter()
            .map(|v| v.into_iter().map(|(sym, ())| sym).collect())
            .collect()
    }
}
