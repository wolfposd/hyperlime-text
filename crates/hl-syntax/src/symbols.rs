//! Symbol extraction (Goto Symbol, `@` in Goto Anything).

use std::collections::HashMap;
use std::ops::Range;

use hl_buffer::LineSource;
use syntect::parsing::Scope;

use crate::highlighter::{Highlighter, scope_string};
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

struct Run<'a> {
    name: String,
    line: usize,
    /// Byte offset where the run ends in its line.
    end: usize,
    char_start: usize,
    chars: usize,
    transform: Option<&'a Transform>,
    kind: Option<SymbolKind>,
    scope: String,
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
        let mut cache: HashMap<Vec<Scope>, Vec<Resolved<'_>>> = HashMap::new();
        let mut out: Vec<Vec<Symbol>> = vec![Vec::new(); lists.len()];
        let mut runs: Vec<Option<Run<'_>>> = (0..lists.len()).map(|_| None).collect();

        let finish = |run: Option<Run<'_>>, out: &mut Vec<Symbol>| {
            let Some(r) = run else { return };
            let name = match r.transform {
                Some(t) => t.apply(&r.name),
                None => r.name,
            };
            let name = name.trim().to_owned();
            if !name.is_empty() {
                out.push(Symbol {
                    name,
                    region: r.char_start..r.char_start + r.chars,
                    kind: r.kind,
                    scope: r.scope,
                });
            }
        };

        self.scan(buf, 0..buf.line_count(), |line, text, bytes, path| {
            let key = path.as_slice();
            if !cache.contains_key(key) {
                let strings: Vec<String> = key.iter().map(|s| s.build_string()).collect();
                let refs: Vec<&str> = strings.iter().map(String::as_str).collect();
                let resolved = lists
                    .iter()
                    .map(|&list| {
                        let (shown, transform) = metadata.resolve_symbol(&refs, list);
                        Resolved {
                            shown,
                            transform,
                            kind: if shown { kind_of(&strings) } else { None },
                            scope: if shown {
                                scope_string(path)
                            } else {
                                String::new()
                            },
                        }
                    })
                    .collect();
                cache.insert(key.to_vec(), resolved);
            }
            let content_end = bytes
                .end
                .min(text.strip_suffix('\n').map_or(text.len(), str::len));
            for (i, res) in cache[key].iter().enumerate() {
                let run = &mut runs[i];
                let continues = run
                    .as_ref()
                    .is_some_and(|r| r.line == line && r.end == bytes.start);
                if !res.shown || !continues {
                    finish(run.take(), &mut out[i]);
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
                        });
                    }
                }
            }
        });
        for (i, run) in runs.into_iter().enumerate() {
            finish(run, &mut out[i]);
        }
        out
    }
}
