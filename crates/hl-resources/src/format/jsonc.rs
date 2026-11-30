use crate::{Error, Result};
use serde_json::Value;

/// Parses Sublime-flavoured JSON: standard JSON plus `//` and `/* */`
/// comments and trailing commas in objects and arrays.
///
/// Key order is preserved. Comment-like text inside strings is untouched.
/// Comments and trailing commas are blanked out with spaces (newlines kept),
/// so reported line/column positions refer to the original text.
pub fn parse_json(text: &str) -> Result<Value> {
    let text = super::strip_bom(text);
    let clean = sanitize(text)?;
    serde_json::from_str(&clean).map_err(|e| {
        let (line, column) = char_pos(text, e.line(), e.column());
        Error::Parse {
            format: "json",
            line,
            column,
            message: e.to_string(),
        }
    })
}

fn err_at(text: &str, offset: usize, message: &str) -> Error {
    let before = &text[..offset];
    let line = before.matches('\n').count() + 1;
    let column = before.rsplit('\n').next().unwrap_or("").chars().count() + 1;
    Error::Parse {
        format: "json",
        line,
        column,
        message: message.to_owned(),
    }
}

/// Converts serde_json's byte column into a character column.
fn char_pos(text: &str, line: usize, byte_col: usize) -> (usize, usize) {
    if line == 0 {
        return (0, 0);
    }
    let l = text.split('\n').nth(line - 1).unwrap_or("");
    let mut end = byte_col.saturating_sub(1).min(l.len());
    while !l.is_char_boundary(end) {
        end -= 1;
    }
    (line, l[..end].chars().count() + 1)
}

fn blank(out: &mut [u8], from: usize, to: usize) {
    for b in &mut out[from..to] {
        if *b != b'\n' {
            *b = b' ';
        }
    }
}

fn sanitize(text: &str) -> Result<String> {
    let src = text.as_bytes();
    let mut out = src.to_vec();
    let mut i = 0;
    let mut in_str = false;
    let mut pending_comma: Option<usize> = None;
    while i < src.len() {
        let c = src[i];
        if in_str {
            match c {
                b'\\' => i += 1,
                b'"' => in_str = false,
                _ => {}
            }
            i += 1;
            continue;
        }
        match c {
            b'"' => {
                in_str = true;
                pending_comma = None;
            }
            b'/' if src.get(i + 1) == Some(&b'/') => {
                let end = src[i..]
                    .iter()
                    .position(|&b| b == b'\n')
                    .map_or(src.len(), |p| i + p);
                blank(&mut out, i, end);
                i = end;
                continue;
            }
            b'/' if src.get(i + 1) == Some(&b'*') => {
                let Some(p) = text[i + 2..].find("*/") else {
                    return Err(err_at(text, i, "unterminated block comment"));
                };
                let end = i + 2 + p + 2;
                blank(&mut out, i, end);
                i = end;
                continue;
            }
            b',' => pending_comma = Some(i),
            b'}' | b']' => {
                if let Some(p) = pending_comma.take() {
                    out[p] = b' ';
                }
            }
            b' ' | b'\t' | b'\r' | b'\n' => {}
            _ => pending_comma = None,
        }
        i += 1;
    }
    // Only ASCII bytes were replaced by ASCII, or comment bytes (possibly
    // multi-byte) by spaces, so the result is valid UTF-8.
    String::from_utf8(out).map_err(|_| Error::Utf8("json".into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use serde_json::json;

    #[test]
    fn comments_and_trailing_commas() {
        let v = parse_json(
            "{\n // line\n \"a\": 1, /* block\n spanning */ \"b\": [1, 2, /*x*/ ],\n \"c\": {\"d\": null,},\n}\n",
        )
        .unwrap();
        assert_eq!(v, json!({"a": 1, "b": [1, 2], "c": {"d": null}}));
    }

    #[test]
    fn comment_like_text_in_strings_is_kept() {
        let v = parse_json(
            r#"{"u": "http://x/*y*/", "q": "a\"//b", "e": "\\", // real
 "z": ",}"}"#,
        )
        .unwrap();
        assert_eq!(
            v,
            json!({"u": "http://x/*y*/", "q": "a\"//b", "e": "\\", "z": ",}"})
        );
    }

    #[test]
    fn preserves_key_order() {
        let v = parse_json(r#"{"z":1,"a":2,"m":3}"#).unwrap();
        let keys: Vec<_> = v.as_object().unwrap().keys().cloned().collect();
        assert_eq!(keys, ["z", "a", "m"]);
    }

    #[test]
    fn bom_and_scalars() {
        assert_eq!(parse_json("\u{feff}// c\n[true, ]").unwrap(), json!([true]));
    }

    fn pos(r: Result<Value>) -> (usize, usize) {
        match r.unwrap_err() {
            Error::Parse { line, column, .. } => (line, column),
            e => panic!("{e}"),
        }
    }

    #[test]
    fn error_positions_refer_to_original_text() {
        // The stray `x` is on line 3 after a multi-line comment.
        let t = "{\n/* a\n b */ x: 1}";
        assert_eq!(pos(parse_json(t)).0, 3);
        let t = "// héllo\n{\"a\": é}";
        assert_eq!(pos(parse_json(t)), (2, 7));
        let t = "{\"a\": 1} /* c */ 2";
        assert_eq!(pos(parse_json(t)), (1, 18));
    }

    #[test]
    fn unterminated_block_comment() {
        assert_eq!(pos(parse_json("[1,\n  /* oops")), (2, 3));
    }

    fn sprinkle(s: &str, seed: &[u8]) -> String {
        let mut out = String::new();
        let (mut in_str, mut esc) = (false, false);
        let mut last_sig = ' ';
        let mut n = 0usize;
        let mut pick = || {
            n += 1;
            seed[n % seed.len()]
        };
        for c in s.chars() {
            if in_str {
                out.push(c);
                if esc {
                    esc = false;
                } else if c == '\\' {
                    esc = true;
                } else if c == '"' {
                    in_str = false;
                }
                continue;
            }
            if c == '}' || c == ']' {
                if !matches!(last_sig, '{' | '[' | ',') && pick() % 2 == 0 {
                    out.push(',');
                }
                if pick() % 2 == 0 {
                    out.push_str("/* t */");
                }
            }
            out.push(c);
            if !c.is_whitespace() {
                last_sig = c;
            }
            if c == '"' {
                in_str = true;
            }
            if matches!(c, '{' | '[' | ',' | ':') {
                match pick() % 3 {
                    0 => out.push_str(" /* c // \"x\" */ "),
                    1 => out.push_str(" // line \"c\" /* \n"),
                    _ => {}
                }
            }
        }
        out
    }

    fn arb_value() -> impl Strategy<Value = Value> {
        let leaf = prop_oneof![
            Just(Value::Null),
            any::<bool>().prop_map(Value::Bool),
            any::<i64>().prop_map(Value::from),
            "[ -~é\\\\\"/*,}\\]\n]{0,12}".prop_map(Value::String),
        ];
        leaf.prop_recursive(4, 32, 4, |inner| {
            prop_oneof![
                prop::collection::vec(inner.clone(), 0..4).prop_map(Value::Array),
                prop::collection::vec(("[a-z/*]{0,4}", inner), 0..4)
                    .prop_map(|kv| Value::Object(kv.into_iter().collect())),
            ]
        })
    }

    proptest! {
        #[test]
        fn sprinkled_roundtrip(v in arb_value(), pretty in any::<bool>(),
                               seed in prop::collection::vec(any::<u8>(), 1..16)) {
            let s = if pretty { serde_json::to_string_pretty(&v) } else { serde_json::to_string(&v) }.unwrap();
            let noisy = sprinkle(&s, &seed);
            prop_assert_eq!(parse_json(&noisy).unwrap(), v);
        }
    }
}
