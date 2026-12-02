use hl_buffer::Buffer;
use hl_style::StyledSpan;
use hl_syntax::{ColorScheme, Highlighter, Syntaxes};

struct Env {
    syntaxes: Syntaxes,
    scheme: ColorScheme,
    rust: hl_syntax::SyntaxId,
}

fn env() -> Env {
    let syntaxes = Syntaxes::with_defaults();
    let rust = syntaxes.by_name("Rust").unwrap();
    Env {
        syntaxes,
        scheme: ColorScheme::default_dark(),
        rust,
    }
}

fn line_text(buf: &Buffer, line: usize) -> String {
    buf.substr(buf.line_region(line))
}

fn assert_tiles(buf: &Buffer, spans: &[Vec<StyledSpan>], first_line: usize) {
    for (i, line_spans) in spans.iter().enumerate() {
        let len = line_text(buf, first_line + i).chars().count();
        let mut pos = 0;
        for s in line_spans {
            assert_eq!(
                s.start,
                pos,
                "line {} gap/overlap: {line_spans:?}",
                first_line + i
            );
            assert!(s.end > s.start);
            pos = s.end;
        }
        assert_eq!(pos, len, "line {} not covered", first_line + i);
        for w in line_spans.windows(2) {
            assert_ne!(w[0].style, w[1].style, "unmerged adjacent spans");
        }
    }
}

fn fresh(e: &Env, buf: &Buffer, range: std::ops::Range<usize>) -> Vec<Vec<StyledSpan>> {
    Highlighter::new(&e.syntaxes, e.rust, &e.scheme).highlight_lines(buf, range)
}

#[test]
fn keyword_gets_keyword_colour_and_spans_tile() {
    let e = env();
    let buf = Buffer::from_str("fn main() {\n    if true { 42 }\n}\n");
    let mut h = Highlighter::new(&e.syntaxes, e.rust, &e.scheme);
    let spans = h.highlight_lines(&buf, 0..buf.line_count());
    assert_eq!(spans.len(), 4);
    assert_tiles(&buf, &spans, 0);
    assert!(spans[3].is_empty());

    let storage = e
        .scheme
        .style_for_scope("source.rust keyword.declaration.function");
    assert_ne!(storage.foreground, e.scheme.view_colors().foreground);
    let fn_span = spans[0][0];
    assert_eq!((fn_span.start, fn_span.end), (0, 2));
    assert_eq!(fn_span.style, storage);

    let kw = e.scheme.style_for_scope("source.rust keyword.control");
    let if_span = spans[1]
        .iter()
        .find(|s| s.start == 4)
        .expect("span at `if`");
    assert_eq!(if_span.end, 6);
    assert_eq!(if_span.style, kw);

    let num = e.scheme.style_for_scope("source.rust constant.numeric");
    assert!(
        spans[1]
            .iter()
            .any(|s| s.start == 14 && s.end == 16 && s.style == num)
    );
}

#[test]
fn multibyte_offsets_are_chars() {
    let e = env();
    let buf = Buffer::from_str("let s = \"héllo → 日本\"; // ünï\nlet n = 1;\n");
    let mut h = Highlighter::new(&e.syntaxes, e.rust, &e.scheme);
    let spans = h.highlight_lines(&buf, 0..2);
    assert_tiles(&buf, &spans, 0);
    let string = e.scheme.style_for_scope("source.rust string.quoted.double");
    let chars: Vec<char> = line_text(&buf, 0).chars().collect();
    let open = chars.iter().position(|&c| c == '"').unwrap();
    let close = chars.iter().rposition(|&c| c == '"').unwrap();
    // The string content span starts after the opening quote and ends at the closing quote.
    assert!(
        spans[0]
            .iter()
            .any(|s| s.style == string && s.start <= open + 1 && s.end > close - 1)
    );
    let comment = e.scheme.style_for_scope("source.rust comment.line");
    let c = spans[0].last().unwrap();
    assert_eq!(c.style, comment);
    assert_eq!(c.end, chars.len());
    assert_eq!(chars[c.start], '/');
}

#[test]
fn ranges_clamp_and_no_trailing_newline() {
    let e = env();
    let buf = Buffer::from_str("let a = 1;\nlet b = 2;");
    let mut h = Highlighter::new(&e.syntaxes, e.rust, &e.scheme);
    let spans = h.highlight_lines(&buf, 1..50);
    assert_eq!(spans.len(), 1);
    assert_tiles(&buf, &spans, 1);
    assert!(h.highlight_lines(&buf, 5..9).is_empty());
    assert!(h.highlight_lines(&buf, 1..1).is_empty());
    // Requesting out of order or repeatedly is stable.
    assert_eq!(h.highlight_lines(&buf, 0..2), fresh(&e, &buf, 0..2));
    assert_eq!(h.highlight_lines(&buf, 1..2), fresh(&e, &buf, 1..2));
}

#[test]
fn multiline_state_carries_across_lines() {
    let e = env();
    let buf = Buffer::from_str("/* start\nfn inside() {}\nend */ fn real() {}\n");
    let mut h = Highlighter::new(&e.syntaxes, e.rust, &e.scheme);
    // Ask for line 1 only: must still know it is in a block comment.
    let spans = h.highlight_lines(&buf, 1..2);
    let comment = e.scheme.style_for_scope("source.rust comment.block");
    assert_eq!(spans[0].len(), 1);
    assert_eq!(spans[0][0].style, comment);
}

fn program(functions: usize) -> String {
    let mut s = String::new();
    for i in 0..functions {
        s.push_str(&format!(
            "fn f{i}(a: u32) -> u32 {{\n    let x = a + {i};\n    println!(\"hi {i}\");\n    x\n}}\n\n"
        ));
    }
    s
}

#[test]
fn edit_inside_a_function_converges_quickly() {
    let e = env();
    let mut buf = Buffer::from_str(&program(400)); // 2400 lines
    let n = buf.line_count();
    let mut h = Highlighter::new(&e.syntaxes, e.rust, &e.scheme);
    let all = h.highlight_lines(&buf, 0..n);
    assert_tiles(&buf, &all, 0);
    let full_cost = h.lines_parsed();
    assert!(full_cost >= n as u64);

    let pos = buf.text_point(1201, 12);
    let ch = buf.insert(pos, "y");
    h.edit(&ch, &buf);
    let r = h.revalidate(&buf);
    assert!(r.converged, "{r:?}");
    assert!(r.lines_parsed < 100, "re-parsed too much: {r:?}");
    assert_eq!(h.highlight_lines(&buf, 0..n), fresh(&e, &buf, 0..n));
    // Highlighting after convergence is cheap: only the requested lines.
    let before = h.lines_parsed();
    h.highlight_lines(&buf, 2000..2010);
    assert!(h.lines_parsed() - before < 50);
}

#[test]
fn opening_a_block_comment_reparses_to_eof() {
    let e = env();
    let mut buf = Buffer::from_str(&program(300));
    let n = buf.line_count();
    let mut h = Highlighter::new(&e.syntaxes, e.rust, &e.scheme);
    h.highlight_lines(&buf, 0..n);

    let pos = buf.text_point(10, 0);
    let ch = buf.insert(pos, "/*");
    h.edit(&ch, &buf);
    let r = h.revalidate(&buf);
    assert!(!r.converged, "{r:?}");
    assert!(r.lines_parsed >= n - 10 - 1, "should reach EOF: {r:?}");
    assert_eq!(h.highlight_lines(&buf, 0..n), fresh(&e, &buf, 0..n));

    // Closing it flips every later state back, so that re-parses to EOF too.
    let pos = buf.text_point(40, 0);
    let ch = buf.insert(pos, "*/");
    h.edit(&ch, &buf);
    let r = h.revalidate(&buf);
    assert!(!r.converged && r.lines_parsed >= n - 41, "{r:?}");
    assert_eq!(h.highlight_lines(&buf, 0..n), fresh(&e, &buf, 0..n));

    // A self-contained comment changes nothing after its line: converges.
    let pos = buf.text_point(200, 0);
    let ch = buf.insert(pos, "/* x */ ");
    h.edit(&ch, &buf);
    let r = h.revalidate(&buf);
    assert!(r.converged && r.lines_parsed < 100, "{r:?}");
    assert_eq!(h.highlight_lines(&buf, 0..n), fresh(&e, &buf, 0..n));
}

#[test]
fn lazy_highlight_only_parses_what_is_asked() {
    let e = env();
    let buf = Buffer::from_str(&program(300));
    let mut h = Highlighter::new(&e.syntaxes, e.rust, &e.scheme);
    h.highlight_lines(&buf, 1000..1020);
    assert!(h.lines_parsed() <= 1020);
    let before = h.lines_parsed();
    // Scrolling by a few lines reuses a checkpoint instead of starting over.
    h.highlight_lines(&buf, 1010..1030);
    assert!(
        h.lines_parsed() - before < 70,
        "{}",
        h.lines_parsed() - before
    );
}

/// Tiny deterministic LCG so the test needs no extra dependencies.
struct Rng(u64);
impl Rng {
    fn next(&mut self, n: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        ((self.0 >> 33) as usize) % n
    }
}

#[test]
fn random_edits_always_match_fresh_highlighting() {
    let e = env();
    let mut buf = Buffer::from_str(&program(60));
    let mut h = Highlighter::new(&e.syntaxes, e.rust, &e.scheme);
    let mut rng = Rng(7);
    let snippets = [
        "/*",
        "*/",
        "\n",
        "\"",
        "//",
        "{",
        "}",
        "fn x() {}\n",
        "é日",
        "\n\n",
        "'",
    ];
    h.highlight_lines(&buf, 0..buf.line_count());

    for step in 0..300 {
        let len = buf.len();
        let change = if rng.next(3) == 0 && len > 10 {
            let a = rng.next(len);
            let b = (a + rng.next(40)).min(len);
            buf.erase(hl_text::Region::new(a, b))
        } else {
            let pos = rng.next(len + 1);
            buf.insert(pos, snippets[rng.next(snippets.len())])
        };
        h.edit(&change, &buf);
        let n = buf.line_count();
        match rng.next(3) {
            0 => {
                h.revalidate(&buf);
            }
            1 => {
                let a = rng.next(n);
                let b = (a + 1 + rng.next(30)).min(n);
                assert_eq!(
                    h.highlight_lines(&buf, a..b),
                    fresh(&e, &buf, a..b),
                    "step {step} range {a}..{b}"
                );
            }
            _ => {}
        }
        if step % 25 == 0 {
            assert_eq!(
                h.highlight_lines(&buf, 0..n),
                fresh(&e, &buf, 0..n),
                "step {step} full"
            );
        }
    }
    let n = buf.line_count();
    assert_eq!(h.highlight_lines(&buf, 0..n), fresh(&e, &buf, 0..n));
}

#[test]
fn switching_scheme_or_syntax_resets() {
    let e = env();
    let buf = Buffer::from_str("fn a() {}\n");
    let mut h = Highlighter::new(&e.syntaxes, e.rust, &e.scheme);
    let a = h.highlight_lines(&buf, 0..1);
    h.set_syntax(&e.syntaxes, e.syntaxes.plain_text());
    let plain = h.highlight_lines(&buf, 0..1);
    assert_eq!(plain[0].len(), 1);
    assert_ne!(a, plain);
    h.set_syntax(&e.syntaxes, e.rust);
    assert_eq!(h.highlight_lines(&buf, 0..1), a);
    let light = ColorScheme::from_sublime_color_scheme(r##"{"globals":{"background":"#fff"},"rules":[{"scope":"keyword.declaration","foreground":"#123456"}]}"##).unwrap();
    h.set_scheme(&light);
    let b = h.highlight_lines(&buf, 0..1);
    assert_eq!(
        b[0][0].style.foreground,
        hl_style::Rgba::rgb(0x12, 0x34, 0x56)
    );
}

#[test]
#[ignore = "perf: run with `cargo test -p hl-syntax --release -- --ignored --nocapture`"]
fn perf_50k_lines() {
    use std::time::Instant;
    let e = env();
    let mut src = String::new();
    let mut i = 0;
    while src.matches('\n').count() < 50_000 {
        src.push_str(&format!(
            "/// Doc for item {i}\npub fn item_{i}(a: &str, b: u32) -> Option<String> {{\n    let s = format!(\"{{}}-{{}}\", a, b + {i});\n    // comment {i}\n    if b > 10 {{ return Some(s); }}\n    match a.len() {{\n        0 => None,\n        n => Some(\"x\".repeat(n)),\n    }}\n}}\n\n"
        ));
        i += 1;
    }
    let mut buf = Buffer::from_str(&src);
    let n = buf.line_count();
    let mut h = Highlighter::new(&e.syntaxes, e.rust, &e.scheme);
    let t = Instant::now();
    let spans = h.highlight_lines(&buf, 0..n);
    let full = t.elapsed();
    assert_eq!(spans.len(), n);

    let pos = buf.text_point(5, 10);
    let ch = buf.insert(pos, "z");
    h.edit(&ch, &buf);
    let t = Instant::now();
    let r = h.revalidate(&buf);
    let revalidate = t.elapsed();
    let t = Instant::now();
    let visible = h.highlight_lines(&buf, 0..60);
    let visible_t = t.elapsed();
    assert_eq!(visible.len(), 60);
    eprintln!(
        "PERF lines={n} full={full:?} ({:.0} lines/ms) edit-revalidate={revalidate:?} ({r:?}) visible-60-lines={visible_t:?}",
        n as f64 / full.as_secs_f64() / 1000.0
    );
}

#[test]
fn scope_ranges_tiles_lines_and_matches_per_line() {
    let e = env();
    let buf = Buffer::from_str("fn main() {\n    let s = \"hi\";\n}\n");
    let h = Highlighter::new(&e.syntaxes, e.rust, &e.scheme);
    let n = buf.line_count();
    let all = h.scope_ranges(&buf, 0..n);
    // Every line's content is tiled exactly, adjacent equal scopes merged.
    for line in 0..n {
        let mut pos = 0;
        for (l, range, scope) in &all {
            if *l != line {
                continue;
            }
            assert_eq!(range.start, pos, "line {line}");
            assert!(range.end > range.start);
            pos = range.end;
            assert!(scope.starts_with("source.rust "), "{scope}");
        }
        let len = line_text(&buf, line).chars().count();
        assert_eq!(pos, len, "line {line} not covered");
    }
    // The keyword and the string have their own scopes.
    assert!(all.iter().any(|(l, r, s)| *l == 0
        && r.start == 0
        && s.contains("keyword.declaration.function.rust")));
    assert!(
        all.iter()
            .any(|(l, _, s)| *l == 1 && s.contains("string.quoted.double.rust"))
    );
    // Per-line view agrees with the batched one.
    for line in 0..n {
        let one: Vec<_> = h
            .scope_ranges(&buf, line..line + 1)
            .into_iter()
            .map(|(_, r, s)| (r, s))
            .collect();
        let batched: Vec<_> = all
            .iter()
            .filter(|(l, _, _)| *l == line)
            .map(|(_, r, s)| (r.clone(), s.clone()))
            .collect();
        assert_eq!(one, batched, "line {line}");
        assert_eq!(one, h.scope_ranges_for_line(&buf, line));
    }
    // Clamped range.
    assert!(h.scope_ranges(&buf, 100..200).is_empty());
}

fn js(e: &Env) -> hl_syntax::SyntaxId {
    e.syntaxes.by_name("JavaScript").unwrap()
}

/// The scope of the first `word` on `line`.
fn scope_of(h: &Highlighter, buf: &Buffer, line: usize, word: &str) -> String {
    let col = line_text(buf, line).find(word).expect("word on line");
    h.scope_at(buf, buf.line_region(line).a + col).unwrap()
}

#[test]
fn branch_points_resolve_across_lines() {
    let e = env();
    // `(a,` is a parenthesised group or arrow function parameters: the
    // JavaScript syntax decides at `=>`, a line later.
    let buf = Buffer::from_str("const f = (a,\n  b) => a + b;\nconst g = (a,\n  b);\n");
    let mut h = Highlighter::new(&e.syntaxes, js(&e), &e.scheme);
    assert!(scope_of(&h, &buf, 0, "a").contains("variable.parameter"));
    assert!(scope_of(&h, &buf, 1, "b").contains("variable.parameter"));
    assert!(scope_of(&h, &buf, 2, "a").contains("meta.group"));
    // Spans agree with the scopes: the parameters share a colour that the
    // group's `a` does not have.
    let spans = h.highlight_lines(&buf, 0..buf.line_count());
    let style_at = |line: usize, word: &str| {
        let col = line_text(&buf, line).find(word).unwrap();
        spans[line]
            .iter()
            .find(|s| s.start <= col && col < s.end)
            .unwrap()
            .style
    };
    assert_eq!(style_at(0, "a"), style_at(1, "b"));
    assert_ne!(style_at(0, "a"), style_at(2, "a"));
    // Asked line by line from a fresh highlighter, the first line already
    // knows (the parser reads ahead to settle the branch).
    let first = fresh_js(&e, &buf, 0..1);
    assert_eq!(first[0], spans[0]);
}

fn fresh_js(e: &Env, buf: &Buffer, range: std::ops::Range<usize>) -> Vec<Vec<StyledSpan>> {
    Highlighter::new(&e.syntaxes, js(e), &e.scheme).highlight_lines(buf, range)
}

#[test]
fn an_edit_can_rehighlight_lines_before_it() {
    let e = env();
    let mut buf = Buffer::from_str("const g = (a,\n  b);\nlet z = 1;\n");
    let mut h = Highlighter::new(&e.syntaxes, js(&e), &e.scheme);
    let before = h.highlight_lines(&buf, 0..buf.line_count());
    assert!(scope_of(&h, &buf, 0, "a").contains("meta.group"));
    // Typing ` => a` on line 1 turns line 0's group into parameters.
    let at = buf.line_region(1).a + "  b)".len();
    let change = buf.insert(at, " => a");
    h.edit(&change, &buf);
    assert!(Highlighter::first_affected_line(1) == 0);
    let n = buf.line_count();
    let after = h.highlight_lines(&buf, 0..n);
    assert_ne!(
        after[0], before[0],
        "line 0 changes with the edit on line 1"
    );
    assert_eq!(after, fresh_js(&e, &buf, 0..n));
    assert!(scope_of(&h, &buf, 0, "a").contains("variable.parameter"));
}

#[test]
fn random_edits_with_branch_points_match_fresh_highlighting() {
    let e = env();
    let mut text = String::new();
    for i in 0..40 {
        text.push_str(&format!(
            "const f{i} = (a,\n  b{i}) => a + b{i};\nconst g{i} = (x,\n  y{i});\nfunction h{i}(p) {{ return p; }}\n"
        ));
    }
    let mut buf = Buffer::from_str(&text);
    let mut h = Highlighter::new(&e.syntaxes, js(&e), &e.scheme);
    let mut rng = Rng(11);
    let snippets = [
        "=>", " => x", "(", ")", "\n", ",\n", "/*", "*/", "`", "{", "}",
    ];
    h.highlight_lines(&buf, 0..buf.line_count());
    for step in 0..200 {
        let len = buf.len();
        let change = if rng.next(3) == 0 && len > 10 {
            let a = rng.next(len);
            let b = (a + rng.next(20)).min(len);
            buf.erase(hl_text::Region::new(a, b))
        } else {
            let pos = rng.next(len + 1);
            buf.insert(pos, snippets[rng.next(snippets.len())])
        };
        h.edit(&change, &buf);
        let n = buf.line_count();
        match rng.next(3) {
            0 => {
                h.revalidate(&buf);
            }
            1 => {
                let a = rng.next(n);
                let b = (a + 1 + rng.next(30)).min(n);
                assert_eq!(
                    h.highlight_lines(&buf, a..b),
                    fresh_js(&e, &buf, a..b),
                    "step {step} range {a}..{b}"
                );
            }
            _ => {}
        }
        if step % 20 == 0 {
            assert_eq!(
                h.highlight_lines(&buf, 0..n),
                fresh_js(&e, &buf, 0..n),
                "step {step} full"
            );
        }
    }
}

#[test]
#[ignore = "perf; run with --release -- --ignored --nocapture"]
fn perf_javascript_branch_points() {
    let e = env();
    let mut text = String::new();
    for i in 0..5000 {
        text.push_str(&format!(
            "const f{i} = (a,\n  b) => a + b * {i};\nconst g{i} = (x, y) => ({{ x, y }});\nlet v{i} = (f{i}(1,\n  2), g{i});\nfunction h{i}(p = () => 1) {{ return p() + `t${{{i}}}`; }}\n\n"
        ));
    }
    let mut buf = Buffer::from_str(&text);
    let n = buf.line_count();
    let mut h = Highlighter::new(&e.syntaxes, js(&e), &e.scheme);
    let t = std::time::Instant::now();
    let spans = h.highlight_lines(&buf, 0..n);
    let full = t.elapsed();
    assert_eq!(spans.len(), n);
    let at = buf.line_region(n / 2).a;
    let change = buf.insert(at, "x");
    h.edit(&change, &buf);
    let t = std::time::Instant::now();
    let r = h.revalidate(&buf);
    let revalidate = t.elapsed();
    let t = std::time::Instant::now();
    let visible = h.highlight_lines(&buf, n / 2..n / 2 + 60);
    let visible_t = t.elapsed();
    assert_eq!(visible.len(), 60);
    eprintln!(
        "PERF-JS lines={n} full={full:?} ({} lines/ms) edit-revalidate={revalidate:?} ({r:?}) visible-60-lines={visible_t:?}",
        n as u128 / full.as_millis().max(1)
    );
}
