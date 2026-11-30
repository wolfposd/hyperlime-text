//! Find (and replace) in files.
//!
//! [`search_files`] walks the roots in parallel (the `ignore` crate's
//! parallel walker), honours `.gitignore` files (also outside a git
//! repository), skips binary files, applies a [`WhereFilter`], searches each
//! file's whole text (so multi-line patterns work) and streams one
//! [`FileResult`] per file with matches to a sink, from worker threads.
//!
//! File text is decoded as UTF-8 (lossily if invalid) and `\r\n`/`\r` are
//! normalised to `\n`, exactly like `hl_buffer::Buffer` does, so the char
//! offsets in results are valid for a buffer the app opens from the file.
//!
//! # Find Results format
//!
//! [`format_find_results`] renders (width of the number column is at least 4):
//!
//! ```text
//! Searching 12 files for "foo" (case sensitive)
//!
//! /path/a.rs:
//!    11   context line
//!    12:  matching line
//!    13   context line
//!  ..
//!    40:  another match
//!
//! /path/b.rs:
//!     3:  match
//!
//! 3 matches across 2 files
//! ```
//!
//! Matching lines use `NNNN:` followed by two spaces, context lines `NNNN`
//! followed by three spaces, and non-adjacent hunks in one file are separated
//! by ` ..`. A line with several matches appears once. The parenthesised
//! option list (`regex`, `case sensitive`, `whole word`) is only present when
//! an option is on. The exact spacing follows our reading of Sublime's public
//! behaviour and may differ in details.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use hl_text::Region;
use ignore::{WalkBuilder, WalkState};

use crate::filter::WhereFilter;
use crate::find::{Edit, replace_all_in};
use crate::haystack::Haystack;
use crate::pattern::{FindError, FindOptions, Pattern};

/// What to search for and where.
#[derive(Clone, Debug)]
pub struct FilesRequest {
    /// The pattern.
    pub pattern: String,
    /// Find options (`regex`, `case_sensitive`, `whole_word`, ...).
    pub options: FindOptions,
    /// Directories or files to search. Callers resolve `<open files>` etc.
    /// (see [`WhereFilter::specials`]) into roots.
    pub roots: Vec<PathBuf>,
    /// The parsed "Where" filter.
    pub filter: WhereFilter,
    /// Honour `.gitignore`, `.ignore` and git excludes. Default `true`.
    pub respect_gitignore: bool,
    /// Search hidden files and directories. Default `false`.
    pub include_hidden: bool,
    /// Search files that look binary (contain a NUL in the first 8 KiB).
    /// Default `false`.
    pub search_binary: bool,
    /// Follow symlinks. Default `false`.
    pub follow_links: bool,
    /// Skip files larger than this many bytes. Default 32 MiB.
    pub max_file_size: Option<u64>,
    /// Context lines before each match.
    pub before_context: usize,
    /// Context lines after each match.
    pub after_context: usize,
    /// Worker threads; `0` lets the walker decide.
    pub threads: usize,
    /// Set to `true` to stop the search.
    pub cancel: Arc<AtomicBool>,
}

impl FilesRequest {
    /// A request with defaults for everything but pattern, options and roots.
    pub fn new(pattern: &str, options: FindOptions, roots: Vec<PathBuf>) -> Self {
        FilesRequest {
            pattern: pattern.to_string(),
            options,
            roots,
            filter: WhereFilter::default(),
            respect_gitignore: true,
            include_hidden: false,
            search_binary: false,
            follow_links: false,
            max_file_size: Some(32 << 20),
            before_context: 0,
            after_context: 0,
            threads: 0,
            cancel: Arc::new(AtomicBool::new(false)),
        }
    }
}

/// A context line next to a match.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContextLine {
    /// One-based line number.
    pub line: usize,
    /// Text without the newline.
    pub text: String,
}

/// One match in a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileMatch {
    /// One-based line of the match start.
    pub line: usize,
    /// Zero-based start column in chars.
    pub col_start: usize,
    /// End column in chars; clamped to the line end for multi-line matches.
    pub col_end: usize,
    /// The matching line without its newline.
    pub line_text: String,
    /// Match span as char offsets in the (normalised) file text.
    pub region: Region,
    /// Context lines before the match.
    pub before: Vec<ContextLine>,
    /// Context lines after the match.
    pub after: Vec<ContextLine>,
}

/// All matches of one file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileResult {
    /// The file.
    pub path: PathBuf,
    /// Matches in file order (never empty when streamed).
    pub matches: Vec<FileMatch>,
}

/// Counters for a finished search.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SearchSummary {
    /// Files read and searched.
    pub files_searched: usize,
    /// Files skipped as binary.
    pub files_skipped_binary: usize,
    /// Files skipped for size or read errors.
    pub files_skipped_other: usize,
    /// Total matches.
    pub matches: usize,
    /// Files with at least one match.
    pub files_with_matches: usize,
    /// The search was cancelled.
    pub cancelled: bool,
}

/// Edits for one file, from [`replace_in_files`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileEdits {
    /// The file.
    pub path: PathBuf,
    /// Edits in ascending order, as char regions of the normalised text.
    pub edits: Vec<Edit>,
}

const BINARY_SNIFF: usize = 8192;

fn load(path: &Path, req: &FilesRequest, sum: &Counters) -> Option<String> {
    if let Some(max) = req.max_file_size
        && std::fs::metadata(path).is_ok_and(|m| m.len() > max)
    {
        sum.other.fetch_add(1, Ordering::Relaxed);
        return None;
    }
    let Ok(bytes) = std::fs::read(path) else {
        sum.other.fetch_add(1, Ordering::Relaxed);
        return None;
    };
    if !req.search_binary && bytes[..bytes.len().min(BINARY_SNIFF)].contains(&0) {
        sum.binary.fetch_add(1, Ordering::Relaxed);
        return None;
    }
    let text = match String::from_utf8(bytes) {
        Ok(s) => s,
        Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
    };
    sum.searched.fetch_add(1, Ordering::Relaxed);
    Some(hl_buffer::normalize_newlines(&text).into_owned())
}

#[derive(Default)]
struct Counters {
    searched: AtomicUsize,
    binary: AtomicUsize,
    other: AtomicUsize,
    matches: AtomicUsize,
    with_matches: AtomicUsize,
}

/// Walk the roots in parallel, calling `per_file(path, text)` and handing
/// `Some` results to `sink`.
fn walk<T: Send>(
    req: &FilesRequest,
    sum: &Counters,
    per_file: &(dyn Fn(&Path, String) -> Option<T> + Sync),
    sink: &(dyn Fn(T) + Sync),
) {
    let Some(first) = req.roots.first() else {
        return;
    };
    let mut b = WalkBuilder::new(first);
    for r in &req.roots[1..] {
        b.add(r);
    }
    let ig = req.respect_gitignore;
    b.hidden(!req.include_hidden)
        .git_ignore(ig)
        .git_global(ig)
        .git_exclude(ig)
        .ignore(ig)
        .parents(ig)
        .require_git(false)
        .follow_links(req.follow_links)
        .threads(req.threads);
    let filter = req.filter.clone();
    let roots = req.roots.clone();
    b.filter_entry(move |e| {
        e.depth() == 0
            || !e.file_type().is_some_and(|t| t.is_dir())
            || !filter.excludes_dir(e.path(), root_of(&roots, e.path()))
    });
    b.build_parallel().run(|| {
        Box::new(|entry| {
            if req.cancel.load(Ordering::Relaxed) {
                return WalkState::Quit;
            }
            let Ok(entry) = entry else {
                return WalkState::Continue;
            };
            if !entry.file_type().is_some_and(|t| t.is_file())
                || !req
                    .filter
                    .allows_file(entry.path(), root_of(&req.roots, entry.path()))
            {
                return WalkState::Continue;
            }
            if let Some(text) = load(entry.path(), req, sum)
                && let Some(t) = per_file(entry.path(), text)
            {
                sink(t);
            }
            WalkState::Continue
        })
    });
}

/// The search root containing `path` (the longest matching one).
fn root_of<'a>(roots: &'a [PathBuf], path: &Path) -> &'a Path {
    roots
        .iter()
        .filter(|r| path.starts_with(r))
        .max_by_key(|r| r.as_os_str().len())
        .map_or(Path::new(""), PathBuf::as_path)
}

fn summary(sum: &Counters, req: &FilesRequest) -> SearchSummary {
    SearchSummary {
        files_searched: sum.searched.load(Ordering::Relaxed),
        files_skipped_binary: sum.binary.load(Ordering::Relaxed),
        files_skipped_other: sum.other.load(Ordering::Relaxed),
        matches: sum.matches.load(Ordering::Relaxed),
        files_with_matches: sum.with_matches.load(Ordering::Relaxed),
        cancelled: req.cancel.load(Ordering::Relaxed),
    }
}

fn line_text(text: &str, start: usize) -> &str {
    let end = text[start..].find('\n').map_or(text.len(), |i| start + i);
    &text[start..end]
}

fn search_text(path: &Path, text: &str, pat: &Pattern, req: &FilesRequest) -> Option<FileResult> {
    let hay = Haystack::from_text(text);
    let ctx = req.before_context > 0 || req.after_context > 0;
    let mut line_starts: Vec<usize> = Vec::new();
    let mut matches = Vec::new();
    let (mut line, mut line_start, mut scanned) = (1usize, 0usize, 0usize);
    pat.for_each_match(text, 0, |s, e| {
        if req.cancel.load(Ordering::Relaxed) {
            return false;
        }
        // Advance the line cursor to the line containing `s`.
        for (i, b) in text.as_bytes()[scanned..s].iter().enumerate() {
            if *b == b'\n' {
                line += 1;
                line_start = scanned + i + 1;
            }
        }
        scanned = s;
        let lt = line_text(text, line_start);
        let line_end = line_start + lt.len();
        let col_start = text[line_start..s].chars().count();
        let col_end = col_start + text[s..e.min(line_end).max(s)].chars().count();
        let (mut before, mut after) = (Vec::new(), Vec::new());
        if ctx {
            if line_starts.is_empty() {
                line_starts.push(0);
                line_starts.extend(
                    text.bytes()
                        .enumerate()
                        .filter(|(_, b)| *b == b'\n')
                        .map(|(i, _)| i + 1),
                );
                if text.ends_with('\n') {
                    line_starts.pop(); // no phantom line after the final newline
                }
            }
            let get = |n: usize| ContextLine {
                line: n,
                text: line_text(text, line_starts[n - 1]).to_string(),
            };
            before = (line.saturating_sub(req.before_context).max(1)..line)
                .map(get)
                .collect();
            after = (line + 1..=(line + req.after_context).min(line_starts.len()))
                .map(get)
                .collect();
        }
        matches.push(FileMatch {
            line,
            col_start,
            col_end,
            line_text: lt.to_string(),
            region: Region::new(hay.byte_to_char(s), hay.byte_to_char(e)),
            before,
            after,
        });
        true
    });
    (!matches.is_empty()).then(|| FileResult {
        path: path.to_path_buf(),
        matches,
    })
}

/// Search the request's roots, streaming each file's result to `sink`
/// (called concurrently from worker threads, in no particular order; see
/// [`search_files_collect`] for sorted output). Returns counters; returns
/// early with `cancelled` set when `request.cancel` is raised.
pub fn search_files(
    request: &FilesRequest,
    sink: &(dyn Fn(FileResult) + Sync),
) -> Result<SearchSummary, FindError> {
    let pat = Pattern::new(&request.pattern, &request.options)?;
    let sum = Counters::default();
    walk(
        request,
        &sum,
        &|path, text| {
            let r = search_text(path, &text, &pat, request)?;
            sum.matches.fetch_add(r.matches.len(), Ordering::Relaxed);
            sum.with_matches.fetch_add(1, Ordering::Relaxed);
            Some(r)
        },
        sink,
    );
    Ok(summary(&sum, request))
}

/// [`search_files`] collecting results sorted by path.
pub fn search_files_collect(
    request: &FilesRequest,
) -> Result<(Vec<FileResult>, SearchSummary), FindError> {
    let out = Mutex::new(Vec::new());
    let sum = search_files(request, &|r| out.lock().unwrap().push(r))?;
    let mut v = out.into_inner().unwrap();
    v.sort_by(|a, b| a.path.cmp(&b.path));
    Ok((v, sum))
}

/// Compute replacement edits for every file (nothing is written; the app
/// opens, edits and saves). Files without matches are omitted; the result is
/// sorted by path. `replacement` follows [`crate::replace`].
pub fn replace_in_files(
    request: &FilesRequest,
    replacement: &str,
) -> Result<Vec<FileEdits>, FindError> {
    let pat = Pattern::new(&request.pattern, &request.options)?;
    let sum = Counters::default();
    let out = Mutex::new(Vec::new());
    walk(
        request,
        &sum,
        &|path, text| {
            let hay = Haystack::from_text(text);
            let edits = replace_all_in(
                &hay,
                &pat,
                replacement,
                &request.options,
                None,
                Some(&request.cancel),
            );
            (!edits.is_empty()).then(|| FileEdits {
                path: path.to_path_buf(),
                edits,
            })
        },
        &|e| out.lock().unwrap().push(e),
    );
    let mut v = out.into_inner().unwrap();
    v.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(v)
}

/// Render results as Sublime's "Find Results" text (see the module docs).
/// `files_searched` is the `N` of the header; `results` should be sorted
/// (see [`search_files_collect`]).
pub fn format_find_results(
    pattern: &str,
    options: &FindOptions,
    files_searched: usize,
    results: &[FileResult],
) -> String {
    let mut flags = Vec::new();
    if options.regex {
        flags.push("regex");
    }
    if options.case_sensitive {
        flags.push("case sensitive");
    }
    if options.whole_word {
        flags.push("whole word");
    }
    let mut out = format!(
        "Searching {files_searched} file{} for \"{pattern}\"",
        if files_searched == 1 { "" } else { "s" }
    );
    if !flags.is_empty() {
        let _ = write!(out, " ({})", flags.join(", "));
    }
    out.push('\n');
    let max_line = results
        .iter()
        .flat_map(|r| r.matches.iter())
        .flat_map(|m| m.after.iter().map(|c| c.line).chain([m.line]))
        .max()
        .unwrap_or(0);
    let width = max_line.to_string().len().max(4);
    let mut total = 0;
    let mut nfiles = 0;
    for r in results {
        if r.matches.is_empty() {
            continue;
        }
        nfiles += 1;
        total += r.matches.len();
        let _ = write!(out, "\n{}:\n", r.path.display());
        // line -> (text, is_match)
        let mut lines: BTreeMap<usize, (&str, bool)> = BTreeMap::new();
        for m in &r.matches {
            for c in m.before.iter().chain(&m.after) {
                lines.entry(c.line).or_insert((&c.text, false));
            }
            lines.insert(m.line, (&m.line_text, true));
        }
        let mut prev: Option<usize> = None;
        for (n, (text, is_match)) in lines {
            if prev.is_some_and(|p| n > p + 1) {
                out.push_str(" ..\n");
            }
            prev = Some(n);
            let sep = if is_match { ':' } else { ' ' };
            let _ = writeln!(out, "{n:>width$}{sep}  {text}");
        }
    }
    let _ = write!(
        out,
        "\n{total} match{} across {nfiles} file{}\n",
        if total == 1 { "" } else { "es" },
        if nfiles == 1 { "" } else { "s" }
    );
    out
}
