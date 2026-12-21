//! Nested outline: the symbols of [`Highlighter::symbols`] arranged in a tree.
//!
//! One pass over the buffer tracks the scope frames themselves (each push
//! gets an id, so two frames of the same scope are told apart). A symbol
//! records the container frames (`meta.class`, `meta.function`, ...) open at
//! its first piece. A symbol encloses a later symbol when the later symbol
//! lies in the container opened for it, or in a container frame opened
//! after it and before the next symbol. Where the scopes give no nesting at
//! all, the outline falls back to indentation, or to heading levels for
//! Markdown-like headings. `outlineNesting` in a tmPreferences file forces
//! one strategy.

use std::cmp::min;
use std::collections::HashMap;
use std::ops::Range;

use hl_buffer::LineSource;
use syntect::parsing::{ClearAmount, Scope, ScopeStackOp};

use crate::highlighter::Highlighter;
use crate::metadata::{Metadata, OutlineNesting, SymbolList};
use crate::symbols::{RunCollector, Symbol, SymbolKind};

/// Scope prefixes whose frames delimit a symbol's container.
const CONTAINERS: &[&str] = &[
    "meta.class",
    "meta.struct",
    "meta.union",
    "meta.enum",
    "meta.interface",
    "meta.trait",
    "meta.impl",
    "meta.namespace",
    "meta.module",
    "meta.function",
    "meta.method",
];

/// A node of the outline tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutlineNode {
    /// Display name (see [`Symbol::name`]).
    pub name: String,
    /// Where it is in the buffer, in chars.
    pub region: Range<usize>,
    /// Classification, if the scope tells.
    pub kind: Option<SymbolKind>,
    /// Nested symbols, in position order.
    pub children: Vec<OutlineNode>,
}

/// Per-line facts recorded with each piece.
#[derive(Clone, Copy)]
struct Site {
    indent: usize,
    heading: Option<usize>,
}

/// A symbol with what the nesting needs.
struct Item {
    sym: Symbol,
    /// Ids of the container frames open at the symbol's first piece.
    chain: Vec<u64>,
    site: Site,
}

impl Item {
    /// The innermost container frame at the name. For a symbol that opens a
    /// container (class, function, namespace) this is that container.
    fn own(&self) -> Option<u64> {
        self.chain.last().copied()
    }

    /// Whether the symbol can have children. Fields and other kind-less
    /// symbols cannot.
    fn parentable(&self) -> bool {
        self.sym.kind.is_some()
    }

    fn level(&self) -> usize {
        self.site.heading.unwrap_or(usize::MAX)
    }
}

#[derive(Clone, Copy)]
struct Frame {
    id: u64,
    scope: Scope,
    container: bool,
}

/// The scope stack, with frame identities. Mirrors `ScopeStack::apply`.
#[derive(Default)]
struct Frames {
    next_id: u64,
    stack: Vec<Frame>,
    /// `stack`'s scopes, kept contiguous for the run collector.
    scopes: Vec<Scope>,
    cleared: Vec<Vec<Frame>>,
}

impl Frames {
    fn push(&mut self, frame: Frame) {
        self.scopes.push(frame.scope);
        self.stack.push(frame);
    }

    fn apply(&mut self, op: &ScopeStackOp, memo: &mut HashMap<Scope, bool>) {
        match *op {
            ScopeStackOp::Push(scope) => {
                let container = *memo
                    .entry(scope)
                    .or_insert_with(|| is_container(&scope.build_string()));
                self.next_id += 1;
                let id = self.next_id;
                self.push(Frame {
                    id,
                    scope,
                    container,
                });
            }
            ScopeStackOp::Pop(count) => {
                for _ in 0..count {
                    self.stack.pop();
                    self.scopes.pop();
                }
            }
            ScopeStackOp::Clear(amount) => {
                let keep = match amount {
                    ClearAmount::TopN(n) => self.stack.len() - min(n, self.stack.len()),
                    ClearAmount::All => 0,
                };
                let cleared = self.stack.split_off(keep);
                self.scopes.truncate(keep);
                self.cleared.push(cleared);
            }
            // A restored frame keeps its id: it was hidden, not closed.
            ScopeStackOp::Restore => {
                if let Some(frames) = self.cleared.pop() {
                    for frame in frames {
                        self.push(frame);
                    }
                }
            }
            ScopeStackOp::Noop => {}
        }
    }

    fn chain(&self) -> Vec<u64> {
        self.stack
            .iter()
            .filter(|f| f.container)
            .map(|f| f.id)
            .collect()
    }
}

fn is_container(scope: &str) -> bool {
    CONTAINERS.iter().any(|p| {
        scope
            .strip_prefix(p)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
    })
}

/// Leading whitespace width, tabs counting 4.
fn indent_width(text: &str) -> usize {
    text.chars()
        .take_while(|c| matches!(c, ' ' | '\t'))
        .map(|c| if c == '\t' { 4 } else { 1 })
        .sum()
}

/// The `#` count of an ATX heading line (1 to 6).
fn heading_level(text: &str) -> Option<usize> {
    let hashes = text.trim_start().bytes().take_while(|&b| b == b'#').count();
    (1..=6).contains(&hashes).then_some(hashes)
}

/// Each item's parent (`None` for roots). Open items form a stack; an open
/// item stays open while it `encloses` the next item. Only `parentable`
/// items are pushed.
fn stack_parents(
    items: &[Item],
    parentable: impl Fn(&Item) -> bool,
    encloses: impl Fn(&Item, &Item) -> bool,
) -> Vec<Option<usize>> {
    let mut open: Vec<usize> = Vec::new();
    let mut parents = Vec::with_capacity(items.len());
    for (t, item) in items.iter().enumerate() {
        while let Some(&p) = open.last() {
            if encloses(&items[p], item) {
                break;
            }
            open.pop();
        }
        parents.push(open.last().copied());
        if parentable(item) {
            open.push(t);
        }
    }
    parents
}

fn scope_parents(items: &[Item]) -> Vec<Option<usize>> {
    let mut names: Vec<u64> = items
        .iter()
        .filter(|i| i.parentable())
        .filter_map(Item::own)
        .collect();
    names.sort_unstable();
    stack_parents(items, Item::parentable, |open, item| {
        let Some(own) = open.own() else {
            return false;
        };
        // The ids up to the next symbol's frame belong to `open`.
        let next = names
            .get(names.partition_point(|&n| n <= own))
            .copied()
            .unwrap_or(u64::MAX);
        item.chain
            .iter()
            .any(|&f| f == own || (own < f && f < next))
    })
}

fn indentation_parents(items: &[Item]) -> Vec<Option<usize>> {
    stack_parents(
        items,
        |_| true,
        |open, item| open.site.indent < item.site.indent,
    )
}

fn heading_parents(items: &[Item]) -> Vec<Option<usize>> {
    stack_parents(items, |_| true, |open, item| open.level() < item.level())
}

/// The parent of each item, under the strategy `forced` or, when it is
/// `None`, the automatic choice.
fn parents_for(items: &[Item], forced: Option<OutlineNesting>) -> Vec<Option<usize>> {
    let all_headings = !items.is_empty()
        && items
            .iter()
            .all(|i| i.sym.kind == Some(SymbolKind::Section) && i.site.heading.is_some());
    match forced {
        Some(OutlineNesting::Scope) => scope_parents(items),
        Some(OutlineNesting::Indentation) => indentation_parents(items),
        Some(OutlineNesting::Heading) => heading_parents(items),
        None if all_headings => heading_parents(items),
        None => {
            let parents = scope_parents(items);
            let same_indent = items
                .windows(2)
                .all(|w| w[0].site.indent == w[1].site.indent);
            if parents.iter().all(Option::is_none) && !same_indent {
                indentation_parents(items)
            } else {
                parents
            }
        }
    }
}

fn build(i: usize, syms: &mut [Option<Symbol>], kids: &[Vec<usize>]) -> OutlineNode {
    let sym = syms[i].take().expect("each symbol is built once");
    OutlineNode {
        name: sym.name,
        region: sym.region,
        kind: sym.kind,
        children: kids[i].iter().map(|&c| build(c, syms, kids)).collect(),
    }
}

impl Highlighter {
    /// The outline of the buffer for the local symbol list: the symbols of
    /// [`symbols`](Self::symbols) nested by their scopes (classes, functions,
    /// namespaces), by indentation, or by heading level. The strategy is
    /// `outlineNesting` from the metadata when set. One pass over the buffer.
    pub fn outline(&self, buf: &dyn LineSource, metadata: &Metadata) -> Vec<OutlineNode> {
        let mut memo: HashMap<Scope, bool> = HashMap::new();
        let mut frames = Frames::default();
        let mut collector = RunCollector::new(buf, metadata, &[SymbolList::Local]);
        self.replay(buf, 0..buf.line_count(), |line, text, ops, _| {
            let site = Site {
                indent: indent_width(text),
                heading: heading_level(text),
            };
            let mut prev = 0;
            for (idx, op) in ops {
                if *idx > prev {
                    collector.piece(line, text, prev..*idx, &frames.scopes, &|| {
                        (frames.chain(), site)
                    });
                    prev = *idx;
                }
                frames.apply(op, &mut memo);
            }
            if prev < text.len() {
                collector.piece(line, text, prev..text.len(), &frames.scopes, &|| {
                    (frames.chain(), site)
                });
            }
        });
        let items: Vec<Item> = collector
            .finish()
            .pop()
            .unwrap_or_default()
            .into_iter()
            .map(|(sym, (chain, site))| {
                // Only headings carry a level; other symbols sit under the
                // nearest heading by the heading strategy.
                let heading = if sym.kind == Some(SymbolKind::Section) {
                    site.heading
                } else {
                    None
                };
                Item {
                    sym,
                    chain,
                    site: Site { heading, ..site },
                }
            })
            .collect();

        let parents = parents_for(&items, metadata.outline_nesting);
        let mut kids: Vec<Vec<usize>> = vec![Vec::new(); items.len()];
        let mut roots = Vec::new();
        for (i, parent) in parents.iter().enumerate() {
            match parent {
                Some(p) => kids[*p].push(i),
                None => roots.push(i),
            }
        }
        let mut syms: Vec<Option<Symbol>> = items.into_iter().map(|i| Some(i.sym)).collect();
        roots
            .into_iter()
            .map(|i| build(i, &mut syms, &kids))
            .collect()
    }
}
