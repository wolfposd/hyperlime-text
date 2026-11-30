//! In-buffer find and replace.
//!
//! All positions in and out are char offsets ([`Point`]). Nothing here
//! mutates a buffer: replacements come back as [`Edit`] lists that the caller
//! applies as one undo transaction. (Apply them back to front, or map them
//! through the returned changes, as the edits are in ascending order and
//! refer to the original text.)
//!
//! The free functions taking a `&Buffer` copy its text once per call; for
//! incremental find, keep a [`crate::TextCache`] and call the `*_in` variants on its
//! [`crate::Haystack`]. Invalid or empty patterns find nothing; use [`Pattern::new`]
//! to get the error.
//!
//! Matches in `find_all` are non-overlapping and may be empty (for example
//! `^`). In-selection matching requires the match to lie fully inside a
//! region; lookaround and `\b` at region edges see the surrounding text.

use std::sync::atomic::{AtomicBool, Ordering};

use hl_buffer::Buffer;
use hl_text::{Point, Region};

use crate::haystack::Haystack;
use crate::pattern::{FindOptions, Pattern};
pub use crate::replace::Edit;
use crate::replace::{Replacement, preserve_case};

/// Result of a bounded [`find_all_in`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FindAll {
    /// Matches found, in ascending order.
    pub matches: Vec<Region>,
    /// The match cap was reached before the end.
    pub truncated: bool,
    /// The cancel flag was raised.
    pub cancelled: bool,
}

/// Bounds for a long-running search.
#[derive(Clone, Copy, Debug)]
pub struct FindLimits<'a> {
    /// Stop after this many matches.
    pub max_matches: usize,
    /// Stop when this becomes `true`.
    pub cancel: Option<&'a AtomicBool>,
}

impl Default for FindLimits<'_> {
    fn default() -> Self {
        FindLimits {
            max_matches: usize::MAX,
            cancel: None,
        }
    }
}

/// The next match from `from` (forward) or the previous match ending at or
/// before `from` (`reverse`). Wraps if `opts.wrap`. Ignores `in_selection`;
/// see [`find_next_within`].
pub fn find_next(
    buf: &Buffer,
    pattern: &str,
    from: Point,
    opts: &FindOptions,
    reverse: bool,
) -> Option<Region> {
    let pat = Pattern::new(pattern, opts).ok()?;
    find_next_in(&Haystack::from_buffer(buf), &pat, from, opts.wrap, reverse)
}

/// [`find_next`] on a prepared haystack and pattern.
pub fn find_next_in(
    hay: &Haystack,
    pat: &Pattern,
    from: Point,
    wrap: bool,
    reverse: bool,
) -> Option<Region> {
    let text = hay.as_str();
    let from_b = hay.char_to_byte(from);
    let range = if reverse {
        find_prev(pat, text, from_b).or_else(|| {
            if wrap {
                find_prev(pat, text, text.len())
            } else {
                None
            }
        })
    } else {
        pat.find_from(text, from_b)
            .or_else(|| if wrap { pat.find_from(text, 0) } else { None })
    }?;
    Some(Region::new(
        hay.byte_to_char(range.start),
        hay.byte_to_char(range.end),
    ))
}

/// Last match ending at or before `limit` (bytes), scanning backwards in
/// growing windows so the cost is proportional to the distance found.
fn find_prev(pat: &Pattern, text: &str, limit: usize) -> Option<std::ops::Range<usize>> {
    let mut window = 4096usize;
    loop {
        let mut ws = limit.saturating_sub(window);
        if ws > 0 {
            ws = text[..ws].rfind('\n').map_or(0, |i| i + 1);
        }
        let mut last = None;
        pat.for_each_match(text, ws, |s, e| {
            if e > limit {
                return false;
            }
            last = Some(s..e);
            true
        });
        if last.is_some() || ws == 0 {
            return last;
        }
        window *= 4;
    }
}

/// Like [`find_next`] but only matches fully inside `regions` count
/// (Find in Selection).
pub fn find_next_within(
    buf: &Buffer,
    pattern: &str,
    from: Point,
    opts: &FindOptions,
    reverse: bool,
    regions: &[Region],
) -> Option<Region> {
    let pat = Pattern::new(pattern, opts).ok()?;
    let hay = Haystack::from_buffer(buf);
    let all = find_all_in(&hay, &pat, Some(regions), &FindLimits::default()).matches;
    if reverse {
        all.iter()
            .rev()
            .find(|r| r.end() <= from)
            .or_else(|| all.last().filter(|_| opts.wrap))
            .copied()
    } else {
        all.iter()
            .find(|r| r.begin() >= from)
            .or_else(|| all.first().filter(|_| opts.wrap))
            .copied()
    }
}

/// All matches, optionally restricted to `within` regions.
pub fn find_all(
    buf: &Buffer,
    pattern: &str,
    opts: &FindOptions,
    within: Option<&[Region]>,
) -> Vec<Region> {
    find_all_limited(buf, pattern, opts, within, &FindLimits::default()).matches
}

/// [`find_all`] with a match cap and cancel flag, for huge files.
pub fn find_all_limited(
    buf: &Buffer,
    pattern: &str,
    opts: &FindOptions,
    within: Option<&[Region]>,
    limits: &FindLimits<'_>,
) -> FindAll {
    match Pattern::new(pattern, opts) {
        Ok(pat) => find_all_in(&Haystack::from_buffer(buf), &pat, within, limits),
        Err(_) => FindAll::default(),
    }
}

/// Byte ranges to search for `within` (the whole text if `None`).
fn ranges(hay: &Haystack, within: Option<&[Region]>) -> Vec<(usize, usize)> {
    match within {
        None => vec![(0, hay.as_str().len())],
        Some(rs) => {
            let mut v: Vec<_> = rs
                .iter()
                .filter(|r| !r.is_empty())
                .map(|r| (hay.char_to_byte(r.begin()), hay.char_to_byte(r.end())))
                .collect();
            v.sort_unstable();
            v
        }
    }
}

/// Walk matches inside `within`; `f(start, end)` returns `false` to stop.
fn each_in(
    hay: &Haystack,
    pat: &Pattern,
    within: Option<&[Region]>,
    cancel: Option<&AtomicBool>,
    cancelled: &mut bool,
    mut f: impl FnMut(usize, usize) -> bool,
) {
    let text = hay.as_str();
    for (rs, re) in ranges(hay, within) {
        let mut go = true;
        pat.for_each_match(text, rs, |s, e| {
            if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                *cancelled = true;
                go = false;
                return false;
            }
            if s > re {
                return false;
            }
            if e > re {
                return true;
            }
            go = f(s, e);
            go
        });
        if !go {
            return;
        }
    }
}

/// [`find_all_limited`] on a prepared haystack and pattern.
pub fn find_all_in(
    hay: &Haystack,
    pat: &Pattern,
    within: Option<&[Region]>,
    limits: &FindLimits<'_>,
) -> FindAll {
    let mut out = FindAll::default();
    let mut cancelled = false;
    let mut truncated = false;
    let mut matches = Vec::new();
    each_in(hay, pat, within, limits.cancel, &mut cancelled, |s, e| {
        if matches.len() >= limits.max_matches {
            truncated = true;
            return false;
        }
        matches.push(Region::new(hay.byte_to_char(s), hay.byte_to_char(e)));
        true
    });
    out.matches = matches;
    out.truncated = truncated;
    out.cancelled = cancelled;
    out
}

fn template(pat: &Pattern, replacement: &str, opts: &FindOptions) -> Replacement {
    if opts.regex {
        Replacement::parse(replacement, pat.group_count(), |n| pat.group_index(n))
    } else {
        Replacement::literal(replacement)
    }
}

fn make_edit(
    hay: &Haystack,
    pat: &Pattern,
    tpl: &Replacement,
    opts: &FindOptions,
    s: usize,
    e: usize,
) -> Edit {
    let text = hay.as_str();
    let mut out = String::new();
    if tpl.uses_captures() {
        let caps = pat.captures_at(text, s);
        tpl.expand(text, caps.as_ref(), &mut out);
    } else {
        tpl.expand(text, None, &mut out);
    }
    if opts.preserve_case {
        out = preserve_case(&text[s..e], &out);
    }
    Edit {
        region: Region::new(hay.byte_to_char(s), hay.byte_to_char(e)),
        text: out,
    }
}

/// The edit replacing the next match from `from` (wrapping per `opts.wrap`).
/// See [`crate::replace`] for the replacement syntax.
pub fn replace_one(
    buf: &Buffer,
    pattern: &str,
    replacement: &str,
    opts: &FindOptions,
    from: Point,
) -> Option<Edit> {
    let pat = Pattern::new(pattern, opts).ok()?;
    let hay = Haystack::from_buffer(buf);
    let text = hay.as_str();
    let from_b = hay.char_to_byte(from);
    let m = pat.find_from(text, from_b).or_else(|| {
        if opts.wrap {
            pat.find_from(text, 0)
        } else {
            None
        }
    })?;
    let tpl = template(&pat, replacement, opts);
    Some(make_edit(&hay, &pat, &tpl, opts, m.start, m.end))
}

/// Edits replacing every match (optionally only inside `within`), in
/// ascending order, all relative to the current text.
pub fn replace_all(
    buf: &Buffer,
    pattern: &str,
    replacement: &str,
    opts: &FindOptions,
    within: Option<&[Region]>,
) -> Vec<Edit> {
    match Pattern::new(pattern, opts) {
        Ok(pat) => replace_all_in(
            &Haystack::from_buffer(buf),
            &pat,
            replacement,
            opts,
            within,
            None,
        ),
        Err(_) => Vec::new(),
    }
}

/// [`replace_all`] on a prepared haystack and pattern, with an optional
/// cancel flag (a cancelled run returns the edits produced so far).
pub fn replace_all_in(
    hay: &Haystack,
    pat: &Pattern,
    replacement: &str,
    opts: &FindOptions,
    within: Option<&[Region]>,
    cancel: Option<&AtomicBool>,
) -> Vec<Edit> {
    let tpl = template(pat, replacement, opts);
    let mut edits = Vec::new();
    let mut cancelled = false;
    each_in(hay, pat, within, cancel, &mut cancelled, |s, e| {
        edits.push(make_edit(hay, pat, &tpl, opts, s, e));
        true
    });
    edits
}
