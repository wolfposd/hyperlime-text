//! Text transforms behind the case and permute commands.

/// Upper-cases the first letter of each word and lower-cases the rest.
/// Words are runs of alphanumerics and apostrophes (`don't` → `Don't`).
pub fn title_case(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_word = false;
    for c in s.chars() {
        if c.is_alphanumeric() || (in_word && (c == '\'' || c == '\u{2019}')) {
            if in_word {
                out.extend(c.to_lowercase());
            } else {
                out.extend(c.to_uppercase());
            }
            in_word = true;
        } else {
            out.push(c);
            in_word = false;
        }
    }
    out
}

/// Swaps upper and lower case letters.
pub fn swap_case(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if c.is_uppercase() {
            out.extend(c.to_lowercase());
        } else if c.is_lowercase() {
            out.extend(c.to_uppercase());
        } else {
            out.push(c);
        }
    }
    out
}

/// Shuffles `items` in place (Fisher–Yates, seeded from the process'
/// random hasher state; no cryptographic quality needed).
pub fn shuffle<T>(items: &mut [T]) {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_usize(items.len());
    let mut x = h.finish() | 1;
    for i in (1..items.len()).rev() {
        // xorshift64
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        let j = (x % (i as u64 + 1)) as usize;
        items.swap(i, j);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn title_and_swap() {
        assert_eq!(
            title_case("hello wORLD don't 3d-print"),
            "Hello World Don't 3d-Print"
        );
        assert_eq!(swap_case("Hello ÄÖ 1"), "hELLO äö 1");
    }

    #[test]
    fn shuffle_keeps_the_items() {
        let mut v: Vec<u32> = (0..50).collect();
        shuffle(&mut v);
        let mut s = v.clone();
        s.sort();
        assert_eq!(s, (0..50).collect::<Vec<_>>());
        let mut empty: Vec<u8> = Vec::new();
        shuffle(&mut empty);
    }
}

/// What [`detect_indentation`] found: spaces (with the indent width) or
/// tabs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Indentation {
    /// Indented with tabs.
    Tabs,
    /// Indented with this many spaces per level.
    Spaces(usize),
}

/// Guesses the indentation of `text` from its first `max_lines` lines:
/// tabs if more lines start with a tab than with spaces, else the most
/// common positive step (2, 3, 4 or 8) between the space indents of
/// consecutive non-blank lines. Lines starting with spaces and then `*`
/// (block comment bodies) are ignored. `None` if nothing is indented.
pub fn detect_indentation<'a>(
    lines: impl IntoIterator<Item = &'a str>,
    max_lines: usize,
) -> Option<Indentation> {
    let (mut tabs, mut spaces) = (0usize, 0usize);
    let mut steps = [0usize; 9];
    let mut prev = 0usize;
    for line in lines.into_iter().take(max_lines) {
        if line.trim().is_empty() {
            continue;
        }
        if line.starts_with('\t') {
            tabs += 1;
            continue;
        }
        let n = line.len() - line.trim_start_matches(' ').len();
        if n > 0 && line[n..].starts_with('*') {
            continue;
        }
        if n > 0 {
            spaces += 1;
        }
        if n > prev
            && let Some(s) = steps.get_mut(n - prev)
        {
            *s += 1;
        }
        prev = n;
    }
    if tabs == 0 && spaces == 0 {
        return None;
    }
    if tabs > spaces {
        return Some(Indentation::Tabs);
    }
    // The most common step, preferring the larger on ties (4 over 2 when a
    // file uses both equally means nested 2s are rarer than plain 4s).
    let best = [2usize, 3, 4, 8]
        .into_iter()
        .max_by_key(|&w| (steps[w], w))
        .filter(|&w| steps[w] > 0)?;
    Some(Indentation::Spaces(best))
}

#[cfg(test)]
mod detect_tests {
    use super::*;

    #[test]
    fn detects_tabs_and_space_widths() {
        let two = "fn a() {\n  if x {\n    y();\n  }\n}\n";
        assert_eq!(
            detect_indentation(two.lines(), 100),
            Some(Indentation::Spaces(2))
        );
        let four = "a:\n    b\n    c\n        d\n";
        assert_eq!(
            detect_indentation(four.lines(), 100),
            Some(Indentation::Spaces(4))
        );
        let tabs = "a\n\tb\n\t\tc\n  odd\n";
        assert_eq!(
            detect_indentation(tabs.lines(), 100),
            Some(Indentation::Tabs)
        );
        assert_eq!(detect_indentation("flat\ntext\n".lines(), 100), None);
        // Block comment bodies (" * ...") don't count as a 1-space indent.
        let doc = "/**\n * hi\n */\nfn f() {\n    x\n}\n";
        assert_eq!(
            detect_indentation(doc.lines(), 100),
            Some(Indentation::Spaces(4))
        );
    }
}
