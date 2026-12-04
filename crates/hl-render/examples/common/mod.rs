//! Sample frame shared by the `snapshot` and `window` examples.
#![allow(dead_code)]

use hl_render::{FontConfig, FrameLine, TextViewFrame};
use hl_style::{FontStyle, Rgba, Style, StyledSpan, ViewColors};

const SOURCE: &str = "// Hyperlime: emoji 🦀 🎉 and CJK 你好，世界
use std::collections::HashMap;

#[derive(Debug)]
struct Point { x: f64, y: f64 }

fn main() {
\tlet name = \"wörld\"; // tab-indented
    let greeting = format!(\"Hello, {name}! 🎉\");
    let mut map: HashMap<String, i32> = HashMap::new();
    for i in 0..3 {
        println!(\"{i}: {greeting} 日本語のテキスト\");
        map.insert(name.to_string(), 42 + i);
    }
}
";

const KEYWORDS: &[&str] = &[
    "fn", "let", "mut", "for", "in", "use", "struct", "pub", "impl", "match",
];

/// Naive Rust-ish tokenizer producing spans, good enough for a demo.
fn highlight(line: &str) -> Vec<StyledSpan> {
    let kw = Style {
        foreground: Rgba::rgb(0xc6, 0x78, 0xdd),
        font_style: FontStyle {
            bold: true,
            ..Default::default()
        },
        ..Default::default()
    };
    let string = Style {
        foreground: Rgba::rgb(0x98, 0xc3, 0x79),
        ..Default::default()
    };
    let comment = Style {
        foreground: Rgba::rgb(0x7f, 0x84, 0x8e),
        font_style: FontStyle {
            italic: true,
            ..Default::default()
        },
        ..Default::default()
    };
    let number = Style {
        foreground: Rgba::rgb(0xd1, 0x9a, 0x66),
        ..Default::default()
    };
    let ty = Style {
        foreground: Rgba::rgb(0xe5, 0xc0, 0x7b),
        font_style: FontStyle {
            underline: line.contains("Point"),
            ..Default::default()
        },
        ..Default::default()
    };
    let chars: Vec<char> = line.chars().collect();
    let mut spans = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let (j, style) = if c == '/' && chars.get(i + 1) == Some(&'/') {
            (chars.len(), Some(comment))
        } else if c == '"' {
            let mut j = i + 1;
            while j < chars.len() && chars[j] != '"' {
                j += 1;
            }
            ((j + 1).min(chars.len()), Some(string))
        } else if c.is_alphanumeric() || c == '_' {
            let mut j = i;
            while j < chars.len() && (chars[j].is_alphanumeric() || chars[j] == '_') {
                j += 1;
            }
            let word: String = chars[i..j].iter().collect();
            let s = if KEYWORDS.contains(&word.as_str()) {
                Some(kw)
            } else if word.chars().all(|c| c.is_ascii_digit()) {
                Some(number)
            } else if word.chars().next().is_some_and(|c| c.is_ascii_uppercase()) {
                Some(ty)
            } else {
                None
            };
            (j, s)
        } else {
            (i + 1, None)
        };
        if let Some(style) = style {
            spans.push(StyledSpan {
                start: i,
                end: j,
                style,
            });
        }
        i = j;
    }
    spans
}

/// Build the demo frame at the given size/scale, scrolled `scroll_y` pixels.
pub fn sample_frame(size_px: (u32, u32), scale: f32, scroll_y: f32) -> TextViewFrame {
    let font = FontConfig::default();
    let lh = hl_render::TextViewRenderer::line_height_px(&font, scale);
    let first = (scroll_y / lh).floor().max(0.0) as usize;
    let sub = scroll_y - first as f32 * lh;
    let all: Vec<&str> = SOURCE.lines().collect();
    let visible = (size_px.1 as f32 / lh).ceil() as usize + 1;
    let lines = all
        .iter()
        .enumerate()
        .skip(first)
        .take(visible)
        .map(|(n, text)| {
            let len = text.chars().count();
            let mut l = FrameLine::plain(n, *text);
            l.spans = highlight(text);
            l.highlighted = n == 2;
            match n {
                6 => l.carets.push(3),
                8 => {
                    l.selections.push((8, len));
                    l.selection_eol = true;
                    l.carets.push(len);
                }
                9 => {
                    l.selections.push((0, len));
                    l.selection_eol = true;
                }
                10 => {
                    l.selections.push((0, 14));
                    l.carets.push(14);
                }
                _ => {}
            }
            l
        })
        .collect();
    TextViewFrame {
        size_px,
        scale_factor: scale,
        colors: ViewColors {
            background: Rgba::rgb(0x28, 0x2c, 0x34),
            foreground: Rgba::rgb(0xab, 0xb2, 0xbf),
            caret: Some(Rgba::rgb(0xff, 0xcc, 0x00)),
            selection: Some(Rgba::new(0x3e, 0x7b, 0xd8, 0x70)),
            line_highlight: Some(Rgba::new(0xff, 0xff, 0xff, 0x12)),
            gutter: Some(Rgba::rgb(0x21, 0x25, 0x2b)),
            gutter_foreground: Some(Rgba::rgb(0x63, 0x6d, 0x83)),
            ..Default::default()
        },
        font,
        scroll_px: (0.0, sub),
        gutter: true,
        gutter_min_digits: 0,
        lines,
        fold_buttons: false,
        fold_hover: false,
        minimap: None,
        scrollbar: None,
        hscrollbar: None,
    }
}
