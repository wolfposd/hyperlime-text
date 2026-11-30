//! Fuzzy matching for Goto Anything and the command palette.
//!
//! The matching itself is delegated to [`nucleo-matcher`], configured for
//! file paths or for plain captions. On top of it this crate adds:
//!
//! - Smart case: a query containing any uppercase letter is matched
//!   case-sensitively, otherwise case-insensitively.
//! - Whitespace splits the query into words that must all match (AND).
//! - Match indices as character offsets, for highlighting.
//! - Ranking of a slice of items with a result limit.
//!
//! [`nucleo-matcher`]: https://crates.io/crates/nucleo-matcher

use nucleo_matcher::pattern::{AtomKind, CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher as NucleoMatcher, Utf32Str};

/// A successful match of a query against one candidate string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Match {
    /// Ranking score; higher is a better match.
    pub score: u32,
    /// Character indices into the candidate that matched, sorted and
    /// deduplicated. Suitable for highlighting.
    pub indices: Vec<usize>,
}

/// An item returned by [`Matcher::rank`], borrowing from the input slice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ranked<'a, T> {
    /// The matched item, borrowed from the slice passed to `rank`.
    pub item: &'a T,
    /// Ranking score; higher is a better match.
    pub score: u32,
    /// Character indices into the item's key that matched, sorted and
    /// deduplicated.
    pub indices: Vec<usize>,
}

/// A fuzzy matcher with a fixed scoring configuration.
///
/// Create one with [`Matcher::for_paths`] or [`Matcher::for_text`] and reuse
/// it across queries; it keeps internal allocations between calls.
pub struct Matcher {
    inner: NucleoMatcher,
}

impl std::fmt::Debug for Matcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Matcher").finish_non_exhaustive()
    }
}

impl Matcher {
    /// Creates a matcher tuned for file paths: matches at path separators and
    /// at the start of the filename score higher.
    pub fn for_paths() -> Self {
        Self {
            inner: NucleoMatcher::new(Config::DEFAULT.match_paths()),
        }
    }

    /// Creates a matcher tuned for plain captions such as command names.
    pub fn for_text() -> Self {
        Self {
            inner: NucleoMatcher::new(Config::DEFAULT),
        }
    }

    /// Matches `query` against `candidate`.
    ///
    /// Returns `None` if any word of the query does not match. An empty
    /// query matches every candidate with score 0 and no indices.
    pub fn score(&mut self, query: &str, candidate: &str) -> Option<Match> {
        let pattern = build_pattern(query);
        match_with(&pattern, &mut self.inner, candidate)
    }

    /// Returns the best `limit` items for `query`, best first.
    ///
    /// `key` extracts the text to match from each item. Items are ordered by
    /// score descending, then by shorter key, then by original position. An
    /// empty query returns the first `limit` items in their original order.
    pub fn rank<'a, T>(
        &mut self,
        query: &str,
        items: &'a [T],
        key: impl Fn(&T) -> &str,
        limit: usize,
    ) -> Vec<Ranked<'a, T>> {
        let pattern = build_pattern(query);

        if pattern.atoms.is_empty() {
            return items
                .iter()
                .take(limit)
                .map(|item| Ranked {
                    item,
                    score: 0,
                    indices: Vec::new(),
                })
                .collect();
        }

        // Each entry carries (key length in chars, original position, result).
        let mut matched: Vec<(usize, usize, Ranked<'a, T>)> = items
            .iter()
            .enumerate()
            .filter_map(|(position, item)| {
                let text = key(item);
                let found = match_with(&pattern, &mut self.inner, text)?;
                let ranked = Ranked {
                    item,
                    score: found.score,
                    indices: found.indices,
                };
                Some((text.chars().count(), position, ranked))
            })
            .collect();

        matched.sort_by(|(len_a, pos_a, a), (len_b, pos_b, b)| {
            b.score
                .cmp(&a.score)
                .then(len_a.cmp(len_b))
                .then(pos_a.cmp(pos_b))
        });
        matched.truncate(limit);
        matched.into_iter().map(|(_, _, ranked)| ranked).collect()
    }
}

/// Builds a multi-word pattern with smart-case handling for the whole query.
fn build_pattern(query: &str) -> Pattern {
    let case = if query.chars().any(char::is_uppercase) {
        CaseMatching::Respect
    } else {
        CaseMatching::Ignore
    };
    Pattern::new(query, case, Normalization::Smart, AtomKind::Fuzzy)
}

/// Scores one candidate against a prepared pattern.
fn match_with(pattern: &Pattern, matcher: &mut NucleoMatcher, candidate: &str) -> Option<Match> {
    if pattern.atoms.is_empty() {
        return Some(Match {
            score: 0,
            indices: Vec::new(),
        });
    }
    let mut buf = Vec::new();
    let haystack = Utf32Str::new(candidate, &mut buf);
    let mut raw = Vec::new();
    let score = pattern.indices(haystack, matcher, &mut raw)?;
    let mut indices: Vec<usize> = raw.into_iter().map(|i| i as usize).collect();
    indices.sort_unstable();
    indices.dedup();
    Some(Match { score, indices })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths() -> Matcher {
        Matcher::for_paths()
    }

    #[test]
    fn basic_subsequence_matches() {
        let m = paths().score("gar", "src/game/render.rs").expect("match");
        assert!(m.score > 0);
        // g, a, r appear in order in the candidate.
        let chars: Vec<char> = "src/game/render.rs".chars().collect();
        let picked: String = m.indices.iter().map(|&i| chars[i]).collect();
        assert_eq!(picked.to_lowercase(), "gar");
    }

    #[test]
    fn no_match_returns_none() {
        assert!(paths().score("xyz", "src/lib.rs").is_none());
        assert!(paths().score("rsl", "src/lib.rs").is_none());
    }

    #[test]
    fn indices_are_char_offsets_for_multibyte_candidates() {
        let candidate = "café/naïve.rs";
        let m = Matcher::for_text()
            .score("naive", candidate)
            .expect("match");
        let chars: Vec<char> = candidate.chars().collect();
        assert_eq!(m.indices.len(), 5);
        assert_eq!(m.indices, vec![5, 6, 7, 8, 9]);
        let picked: String = m.indices.iter().map(|&i| chars[i]).collect();
        assert_eq!(picked, "naïve");
    }

    #[test]
    fn indices_skip_multibyte_characters_correctly() {
        let candidate = "été/x.rs";
        let m = Matcher::for_text().score("x", candidate).expect("match");
        assert_eq!(m.indices, vec![4]);
        let picked = candidate.chars().nth(m.indices[0]);
        assert_eq!(picked, Some('x'));
    }

    #[test]
    fn smart_case_lowercase_query_ignores_case() {
        assert!(Matcher::for_text().score("readme", "README.md").is_some());
    }

    #[test]
    fn smart_case_uppercase_query_respects_case() {
        assert!(Matcher::for_text().score("README", "readme.md").is_none());
        assert!(Matcher::for_text().score("README", "README.md").is_some());
        assert!(Matcher::for_text().score("Read", "read.md").is_none());
    }

    #[test]
    fn multi_word_query_requires_all_words() {
        let mut m = Matcher::for_paths();
        assert!(m.score("set user", "settings/user.json").is_some());
        assert!(m.score("set user", "settings/theme.json").is_none());
        assert!(m.score("user set", "settings/user.json").is_some());
    }

    #[test]
    fn multi_word_indices_are_sorted_and_deduplicated() {
        // Both words match the same characters of "xaxbx", so the raw indices
        // repeat; the result must still be unique and sorted.
        let m = Matcher::for_text()
            .score("ab ab", "xaxbx")
            .expect("both words match");
        assert_eq!(m.indices, vec![1, 3]);
        let mut sorted = m.indices.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(m.indices, sorted);
    }

    #[test]
    fn rank_orders_by_score_then_length_then_position() {
        let items = vec![
            "library/other/x.rs".to_string(),
            "src/lib.rs".to_string(),
            "lib".to_string(),
            "src/lib.rs".to_string(),
        ];
        let ranked = Matcher::for_paths().rank("lib", &items, |s| s.as_str(), 10);
        assert_eq!(ranked.len(), 4);
        // Scores are non-increasing.
        assert!(ranked.windows(2).all(|w| w[0].score >= w[1].score));
        // Among equal scores, the shorter key wins.
        for w in ranked.windows(2) {
            if w[0].score == w[1].score {
                assert!(w[0].item.len() <= w[1].item.len());
            }
        }
    }

    #[test]
    fn rank_limit_truncates_results() {
        let items: Vec<String> = (0..20).map(|i| format!("file{i}.rs")).collect();
        let ranked = Matcher::for_text().rank("file", &items, |s| s.as_str(), 5);
        assert_eq!(ranked.len(), 5);
        let none = Matcher::for_text().rank("file", &items, |s| s.as_str(), 0);
        assert!(none.is_empty());
    }

    #[test]
    fn rank_drops_non_matching_items() {
        let items = vec![
            "alpha".to_string(),
            "beta".to_string(),
            "alphabet".to_string(),
        ];
        let ranked = Matcher::for_text().rank("alp", &items, |s| s.as_str(), 10);
        let names: Vec<&str> = ranked.iter().map(|r| r.item.as_str()).collect();
        assert_eq!(names.len(), 2);
        assert!(names.contains(&"alpha"));
        assert!(names.contains(&"alphabet"));
    }

    #[test]
    fn rank_borrows_items_from_input_slice() {
        let items = vec![(1, "one"), (2, "two")];
        let ranked = Matcher::for_text().rank("two", &items, |&(_, s)| s, 10);
        assert_eq!(ranked.len(), 1);
        assert!(std::ptr::eq(ranked[0].item, &items[1]));
        assert_eq!(ranked[0].item.0, 2);
    }

    #[test]
    fn empty_query_matches_everything_in_original_order() {
        let items = vec!["zeta".to_string(), "a".to_string(), "middle".to_string()];
        let ranked = Matcher::for_text().rank("", &items, |s| s.as_str(), 10);
        let names: Vec<&str> = ranked.iter().map(|r| r.item.as_str()).collect();
        assert_eq!(names, vec!["zeta", "a", "middle"]);
        assert!(ranked.iter().all(|r| r.score == 0 && r.indices.is_empty()));

        let m = Matcher::for_text()
            .score("", "anything")
            .expect("empty matches");
        assert_eq!(m.score, 0);
        assert!(m.indices.is_empty());
    }

    #[test]
    fn whitespace_only_query_behaves_like_empty() {
        let items = vec!["b".to_string(), "a".to_string()];
        let ranked = Matcher::for_text().rank("   ", &items, |s| s.as_str(), 10);
        let names: Vec<&str> = ranked.iter().map(|r| r.item.as_str()).collect();
        assert_eq!(names, vec!["b", "a"]);
    }

    #[test]
    fn paths_filename_match_scores_like_directory_prefix() {
        // Observed nucleo behaviour: "lib" at the start of a path segment gets
        // the same boundary bonus whether that segment is a filename ("lib.rs")
        // or a directory ("library"), so the two candidates tie on score.
        // Ranking then falls back to the shorter key, putting "src/lib.rs"
        // first. The test records that rather than asserting a filename bonus.
        let mut m = Matcher::for_paths();
        let file = m.score("lib", "src/lib.rs").expect("match").score;
        let dir = m.score("lib", "library/other/x.rs").expect("match").score;
        assert_eq!(file, dir);

        let items = vec!["library/other/x.rs".to_string(), "src/lib.rs".to_string()];
        let ranked: Vec<&str> = Matcher::for_paths()
            .rank("lib", &items, |s| s.as_str(), 10)
            .into_iter()
            .map(|r| r.item.as_str())
            .collect();
        assert_eq!(ranked, vec!["src/lib.rs", "library/other/x.rs"]);
    }
}
