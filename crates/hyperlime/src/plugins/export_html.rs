//! `View.export_to_html` and `View.style`: the view's text as HTML with the
//! colour scheme's styling, and the scheme's global colours.
//!
//! The HTML is valid for minihtml and for browsers alike: newlines are
//! `<br>`, runs of spaces and tabs are `&nbsp;`, every coloured run is a
//! `<span style="...">`.

use hl_style::Rgba;
use hl_syntax::Highlighter;
use hl_text::Region;
use serde_json::{Map, Value, json};

use crate::document::Document;

/// What the caller asked for.
pub struct Options {
    /// Wrap the text in a `<div>` with the view's colours.
    pub enclosing_tags: bool,
    /// Put the view's font size on that `<div>`.
    pub font_size: bool,
    /// Put the view's font family on that `<div>`.
    pub font_family: bool,
}

fn hex(c: Rgba) -> String {
    format!("#{:02x}{:02x}{:02x}", c.r, c.g, c.b)
}

/// `view.style()`: the scheme's global colours as `#rrggbb` strings.
pub fn view_style(doc: &Document) -> Value {
    let c = doc.scheme().view_colors();
    let mut m = Map::new();
    m.insert("background".into(), json!(hex(c.background)));
    m.insert("foreground".into(), json!(hex(c.foreground)));
    let optional = [
        ("caret", c.caret),
        ("selection", c.selection),
        ("selection_foreground", c.selection_foreground),
        ("line_highlight", c.line_highlight),
        ("gutter", c.gutter),
        ("gutter_foreground", c.gutter_foreground),
        ("guide", c.guide),
    ];
    for (k, v) in optional {
        if let Some(v) = v {
            m.insert(k.into(), json!(hex(v)));
        }
    }
    Value::Object(m)
}

/// Appends `text` (one line's worth, no newlines) as escaped HTML.
/// `prev_space` carries across runs of one line: a space after a space, or at
/// the line's start, is `&nbsp;` so it keeps its width.
fn escape(out: &mut String, text: &str, tab: usize, prev_space: &mut bool) {
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            ' ' => {
                out.push_str(if *prev_space { "&nbsp;" } else { " " });
                *prev_space = true;
                continue;
            }
            '\t' => {
                for _ in 0..tab {
                    out.push_str("&nbsp;");
                }
                *prev_space = true;
                continue;
            }
            c => out.push(c),
        }
        *prev_space = false;
    }
}

/// The HTML of `regions` (the whole buffer if empty), separated by `<br>`.
pub fn export(doc: &Document, regions: &[Region], opts: &Options) -> String {
    let buf = doc.view().buffer();
    let scheme = doc.scheme();
    let colors = scheme.view_colors();
    let tab = doc.view().settings().tab_size.max(1);
    let whole = [Region::new(0, buf.len())];
    let regions = if regions.is_empty() { &whole } else { regions };

    let hl = Highlighter::new(&doc.syntaxes, doc.syntax, scheme);
    let mut body = String::new();
    let mut first = true;
    for r in regions {
        let (a, b) = (r.begin().min(buf.len()), r.end().min(buf.len()));
        if a == b {
            continue;
        }
        if !first {
            body.push_str("<br>");
        }
        first = false;
        let (l0, l1) = (buf.line_of(a), buf.line_of(b));
        let ranges = hl.scope_ranges(buf, l0..l1 + 1);
        let mut at = 0;
        for line in l0..=l1 {
            let lr = buf.line_region(line);
            let (from, to) = (a.max(lr.a), b.min(lr.b));
            let mut prev_space = from == lr.a;
            let mut cur = from;
            // The scope runs of this line, then any text they leave out.
            while at < ranges.len() && ranges[at].0 == line {
                let (_, range, scope) = &ranges[at];
                at += 1;
                let (x, y) = ((lr.a + range.start).max(from), (lr.a + range.end).min(to));
                if x >= y {
                    continue;
                }
                if x > cur {
                    escape(
                        &mut body,
                        &buf.substr(Region::new(cur, x)),
                        tab,
                        &mut prev_space,
                    );
                }
                span(
                    &mut body,
                    &buf.substr(Region::new(x, y)),
                    scope,
                    doc,
                    tab,
                    &mut prev_space,
                );
                cur = y;
            }
            if cur < to {
                escape(
                    &mut body,
                    &buf.substr(Region::new(cur, to)),
                    tab,
                    &mut prev_space,
                );
            }
            // The line's newline, if the region reaches it.
            if b > lr.b && line < l1 {
                body.push_str("<br>");
            }
        }
    }
    if !opts.enclosing_tags {
        return body;
    }
    let mut css = format!(
        "color:{};background-color:{}",
        hex(colors.foreground),
        hex(colors.background)
    );
    let settings = doc.settings();
    if opts.font_family {
        let face = settings
            .map(|s| s.get_str("font_face", ""))
            .unwrap_or_default();
        if face.is_empty() {
            css.push_str(";font-family:monospace");
        } else {
            css.push_str(&format!(
                ";font-family:'{}',monospace",
                face.replace('\'', "")
            ));
        }
    }
    if opts.font_size {
        let size = settings.map_or(12.0, |s| s.get_f64("font_size", 12.0));
        css.push_str(&format!(";font-size:{size}pt"));
    }
    format!("<div style=\"{css}\">{body}</div>")
}

/// One styled run.
fn span(out: &mut String, text: &str, scope: &str, doc: &Document, tab: usize, prev: &mut bool) {
    let scheme = doc.scheme();
    let base = scheme.view_colors();
    let st = scheme.style_for_scope(scope);
    let mut css = String::new();
    if st.foreground != base.foreground {
        css.push_str(&format!("color:{};", hex(st.foreground)));
    }
    if let Some(bg) = st.background.filter(|&bg| bg != base.background) {
        css.push_str(&format!("background-color:{};", hex(bg)));
    }
    if st.font_style.bold {
        css.push_str("font-weight:bold;");
    }
    if st.font_style.italic {
        css.push_str("font-style:italic;");
    }
    if st.font_style.underline {
        css.push_str("text-decoration:underline;");
    }
    if css.is_empty() {
        escape(out, text, tab, prev);
        return;
    }
    out.push_str(&format!("<span style=\"{css}\">"));
    escape(out, text, tab, prev);
    out.push_str("</span>");
}
