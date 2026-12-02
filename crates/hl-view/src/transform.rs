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
