use std::ops::Range;

/// Sublime's default `word_separators` setting.
pub const DEFAULT_WORD_SEPARATORS: &str = "./\\()\"'-:,.;<>~!@#$%^&*|+=[]{}`~?";

/// Options of the Find panel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FindOptions {
    /// Treat the pattern as a (Perl-like) regular expression.
    pub regex: bool,
    /// Match case exactly. Default `false`.
    pub case_sensitive: bool,
    /// Only match at word boundaries. A "word character" is a char that is
    /// neither whitespace nor in [`word_separators`](Self::word_separators),
    /// the same definition hl-view uses for word motion. A boundary exists
    /// between a word and a non-word char, or at the text edge.
    pub whole_word: bool,
    /// Wrap around the end (or start) of the text in `find_next`.
    pub wrap: bool,
    /// Caller hint: restrict to the selections (pass them as `within`).
    pub in_selection: bool,
    /// Make the replacement follow the capitalisation of the match
    /// (see [`crate::replace`]).
    pub preserve_case: bool,
    /// Caller hint: highlight all matches.
    pub highlight_matches: bool,
    /// Characters that separate words, for `whole_word`.
    pub word_separators: String,
}

impl Default for FindOptions {
    fn default() -> Self {
        FindOptions {
            regex: false,
            case_sensitive: false,
            whole_word: false,
            wrap: true,
            in_selection: false,
            preserve_case: false,
            highlight_matches: true,
            word_separators: DEFAULT_WORD_SEPARATORS.to_string(),
        }
    }
}

/// Which regex engine a [`Pattern`] uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Engine {
    /// The `regex` crate: fast, linear time.
    Fast,
    /// `fancy-regex`: backtracking; supports lookaround and backreferences.
    Fancy,
}

/// Why a pattern could not be used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FindError {
    /// The pattern is empty.
    Empty,
    /// The pattern failed to compile in both engines.
    Invalid(String),
}

impl std::fmt::Display for FindError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FindError::Empty => f.write_str("empty pattern"),
            FindError::Invalid(e) => write!(f, "invalid pattern: {e}"),
        }
    }
}

impl std::error::Error for FindError {}

/// Capture group spans in byte offsets; index 0 is the whole match.
pub(crate) type Caps = Vec<Option<(usize, usize)>>;

#[derive(Clone, Debug)]
enum Compiled {
    Fast(regex::Regex),
    Fancy(Box<fancy_regex::Regex>),
}

/// A compiled search pattern.
#[derive(Clone, Debug)]
pub struct Pattern {
    compiled: Compiled,
    whole_word: bool,
    seps: String,
    names: Vec<Option<String>>,
}

impl Pattern {
    /// Compile `pattern` according to `opts` (`regex`, `case_sensitive`,
    /// `whole_word`, `word_separators`).
    ///
    /// `^` and `$` match at line boundaries and `.` does not match a newline.
    pub fn new(pattern: &str, opts: &FindOptions) -> Result<Pattern, FindError> {
        if pattern.is_empty() {
            return Err(FindError::Empty);
        }
        let src = if opts.regex {
            pattern.to_string()
        } else {
            regex::escape(pattern)
        };
        let full = format!(
            "{}{src}",
            if opts.case_sensitive { "(?m)" } else { "(?mi)" }
        );
        let (compiled, names) = match regex::RegexBuilder::new(&full).size_limit(64 << 20).build() {
            Ok(r) => {
                let names = r.capture_names().map(|n| n.map(str::to_string)).collect();
                (Compiled::Fast(r), names)
            }
            Err(e) if !opts.regex => return Err(FindError::Invalid(e.to_string())),
            Err(_) => match fancy_regex::RegexBuilder::new(&full).build() {
                Ok(r) => {
                    let names = r.capture_names().map(|n| n.map(str::to_string)).collect();
                    (Compiled::Fancy(Box::new(r)), names)
                }
                Err(e) => return Err(FindError::Invalid(e.to_string())),
            },
        };
        Ok(Pattern {
            compiled,
            whole_word: opts.whole_word,
            seps: opts.word_separators.clone(),
            names,
        })
    }

    /// The engine selected for this pattern.
    pub fn engine(&self) -> Engine {
        match self.compiled {
            Compiled::Fast(_) => Engine::Fast,
            Compiled::Fancy(_) => Engine::Fancy,
        }
    }

    /// Number of capture groups, excluding the whole match.
    pub fn group_count(&self) -> usize {
        self.names.len() - 1
    }

    pub(crate) fn group_index(&self, name: &str) -> Option<usize> {
        self.names.iter().position(|n| n.as_deref() == Some(name))
    }

    fn raw_find(&self, text: &str, from: usize) -> Option<Range<usize>> {
        match &self.compiled {
            Compiled::Fast(r) => r.find_at(text, from).map(|m| m.range()),
            Compiled::Fancy(r) => r
                .find_from_pos(text, from)
                .ok()
                .flatten()
                .map(|m| m.range()),
        }
    }

    pub(crate) fn captures_at(&self, text: &str, from: usize) -> Option<Caps> {
        match &self.compiled {
            Compiled::Fast(r) => r.captures_at(text, from).map(|c| {
                (0..c.len())
                    .map(|i| c.get(i).map(|m| (m.start(), m.end())))
                    .collect()
            }),
            Compiled::Fancy(r) => r.captures_from_pos(text, from).ok().flatten().map(|c| {
                (0..c.len())
                    .map(|i| c.get(i).map(|m| (m.start(), m.end())))
                    .collect()
            }),
        }
    }

    fn is_word(&self, c: char) -> bool {
        !c.is_whitespace() && !self.seps.contains(c)
    }

    fn boundary_ok(&self, text: &str, m: &Range<usize>) -> bool {
        if m.is_empty() {
            return true;
        }
        let first = text[m.start..].chars().next().unwrap_or(' ');
        let last = text[..m.end].chars().next_back().unwrap_or(' ');
        let before = text[..m.start].chars().next_back();
        let after = text[m.end..].chars().next();
        let start_ok = !self.is_word(first) || before.is_none_or(|c| !self.is_word(c));
        let end_ok = !self.is_word(last) || after.is_none_or(|c| !self.is_word(c));
        start_ok && end_ok
    }

    /// The first match starting at or after byte `from` (a char boundary),
    /// honouring `whole_word`. Context before `from` is visible to lookbehind
    /// and `\b`.
    pub(crate) fn find_from(&self, text: &str, mut from: usize) -> Option<Range<usize>> {
        loop {
            if from > text.len() {
                return None;
            }
            let m = self.raw_find(text, from)?;
            if !self.whole_word || self.boundary_ok(text, &m) {
                return Some(m);
            }
            from = next_boundary(text, m.start);
        }
    }

    /// Call `f(start, end)` for each successive non-overlapping match from
    /// byte `from`; stop when `f` returns `false`.
    pub(crate) fn for_each_match(
        &self,
        text: &str,
        from: usize,
        mut f: impl FnMut(usize, usize) -> bool,
    ) {
        let mut pos = from;
        let mut prev_end: Option<usize> = None;
        while pos <= text.len() {
            let Some(m) = self.find_from(text, pos) else {
                return;
            };
            if m.is_empty() && prev_end == Some(m.start) {
                // No empty match glued to the end of the previous one.
                pos = next_boundary(text, m.start);
                prev_end = None;
                continue;
            }
            if !f(m.start, m.end) {
                return;
            }
            prev_end = Some(m.end);
            pos = if m.is_empty() {
                next_boundary(text, m.end)
            } else {
                m.end
            };
        }
    }
}

/// The byte offset of the char boundary after `at` (or `len + 1` past the end).
fn next_boundary(text: &str, at: usize) -> usize {
    match text[at.min(text.len())..].chars().next() {
        Some(c) => at + c.len_utf8(),
        None => text.len() + 1,
    }
}
