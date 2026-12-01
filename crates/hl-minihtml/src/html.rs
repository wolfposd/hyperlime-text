//! A forgiving parser for the minihtml HTML subset.
//!
//! The parser never fails: unknown tags are kept (their children render),
//! unclosed tags are closed at the end, and stray text outside any tag is
//! kept. `<style>` and `<script>` contents are raw text (no markup inside);
//! entities in text and attribute values are decoded.

/// One DOM node.
#[derive(Clone, Debug, PartialEq)]
pub enum Node {
    /// An element with a tag name, attributes and children.
    El(Element),
    /// Character data (entities already decoded).
    Text(String),
}

/// An element.
#[derive(Clone, Debug, PartialEq)]
pub struct Element {
    /// Lower-cased tag name.
    pub tag: String,
    /// Attributes, lower-cased names, in source order.
    pub attrs: Vec<(String, String)>,
    /// Children.
    pub children: Vec<Node>,
}

impl Element {
    /// The value of attribute `name`, if present.
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }

    /// The element's classes (the `class` attribute split on whitespace).
    pub fn classes(&self) -> Vec<&str> {
        self.attr("class")
            .map(|c| c.split_whitespace().collect())
            .unwrap_or_default()
    }
}

/// Tags whose content is raw text (no child elements).
const RAW_TEXT: &[&str] = &["style", "script"];

/// Tags that never have children.
const VOID: &[&str] = &["br", "img", "hr", "meta", "link", "input", "wbr"];

/// Parses `src` into a list of top-level nodes.
pub fn parse(src: &str) -> Vec<Node> {
    let mut p = Parser {
        s: src.as_bytes(),
        pos: 0,
    };
    let mut roots: Vec<Node> = Vec::new();
    let mut stack: Vec<Element> = Vec::new();
    while !p.at_end() {
        if p.peek() == b'<' && p.starts_with("<!--") {
            p.skip_comment();
        } else if p.peek() == b'<' && (p.starts_with("<!") || p.starts_with("<?")) {
            // Doctype, processing instructions, ...: skip to '>'.
            p.skip_until(b'>');
        } else if p.peek() == b'<' && p.starts_with("</") {
            let name = p.close_tag();
            // Close the nearest matching open tag (attaching everything
            // popped on the way into its parent); ignore stray closers.
            if let Some(i) = stack.iter().rposition(|e| e.tag == name) {
                while stack.len() > i {
                    let el = stack.pop().expect("len > i");
                    let node = Node::El(el);
                    if let Some(top) = stack.last_mut() {
                        top.children.push(node);
                    } else {
                        roots.push(node);
                    }
                }
            }
        } else if p.peek() == b'<' && p.peek_at(1).is_some_and(|c| c.is_ascii_alphabetic()) {
            let (mut el, self_closing) = p.open_tag();
            if RAW_TEXT.contains(&el.tag.as_str()) {
                // Raw-text elements are closed by their own end tag.
                let text = p.raw_text_until_close(&el.tag);
                if !text.is_empty() {
                    el.children.push(Node::Text(text));
                }
                if let Some(top) = stack.last_mut() {
                    top.children.push(Node::El(el));
                } else {
                    roots.push(Node::El(el));
                }
            } else if self_closing || VOID.contains(&el.tag.as_str()) {
                if let Some(top) = stack.last_mut() {
                    top.children.push(Node::El(el));
                } else {
                    roots.push(Node::El(el));
                }
            } else {
                stack.push(el);
            }
        } else {
            let text = p.text_until_tag();
            let node = Node::Text(decode_entities(&text));
            if let Some(top) = stack.last_mut() {
                top.children.push(node);
            } else {
                roots.push(node);
            }
        }
    }
    // Attach unclosed elements: the innermost becomes a child of the one
    // below it, the outermost lands on the root list.
    while let Some(el) = stack.pop() {
        let node = Node::El(el);
        if let Some(top) = stack.last_mut() {
            top.children.push(node);
        } else {
            roots.push(node);
        }
    }
    roots
}

struct Parser<'a> {
    s: &'a [u8],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn at_end(&self) -> bool {
        self.pos >= self.s.len()
    }
    fn peek(&self) -> u8 {
        self.s.get(self.pos).copied().unwrap_or(b'<')
    }
    fn peek_at(&self, n: usize) -> Option<u8> {
        self.s.get(self.pos + n).copied()
    }
    fn starts_with(&self, pat: &str) -> bool {
        self.s[self.pos..].starts_with(pat.as_bytes())
    }
    fn skip_until(&mut self, c: u8) {
        while !self.at_end() && self.peek() != c {
            self.pos += 1;
        }
        if !self.at_end() {
            self.pos += 1;
        }
    }
    fn skip_comment(&mut self) {
        self.pos += 4;
        while !self.at_end() && !self.starts_with("-->") {
            self.pos += 1;
        }
        self.pos = (self.pos + 3).min(self.s.len());
    }

    /// Reads text up to the next `<`; the caller consumes the tag itself.
    fn text_until_tag(&mut self) -> String {
        let start = self.pos;
        while !self.at_end() && self.peek() != b'<' {
            self.pos += 1;
        }
        String::from_utf8_lossy(&self.s[start..self.pos]).into_owned()
    }

    /// Raw text until the matching `</tag` (for `<style>`/`<script>`).
    fn raw_text_until_close(&mut self, tag: &str) -> String {
        let close = format!("</{tag}").to_ascii_lowercase();
        let start = self.pos;
        let lower: Vec<u8> = self.s[self.pos..]
            .iter()
            .map(|c| c.to_ascii_lowercase())
            .collect();
        let mut end = lower.len();
        for i in 0..lower.len().saturating_sub(close.len()) {
            if lower[i..].starts_with(close.as_bytes()) {
                end = i;
                break;
            }
        }
        let text = String::from_utf8_lossy(&self.s[start..start + end]).into_owned();
        self.pos = (start + end + close.len()).min(self.s.len());
        // Skip to the `>` of the close tag.
        self.skip_until(b'>');
        text
    }

    /// Reads `</name ...>`; returns the lower-cased name.
    fn close_tag(&mut self) -> String {
        self.pos += 2;
        let start = self.pos;
        while !self.at_end() && self.peek() != b'>' && !self.peek().is_ascii_whitespace() {
            self.pos += 1;
        }
        let name = String::from_utf8_lossy(&self.s[start..self.pos]).to_ascii_lowercase();
        self.skip_until(b'>');
        name
    }

    /// Reads `<name attr="v" ...>`; returns the element and whether it was
    /// self-closing (`/>`).
    fn open_tag(&mut self) -> (Element, bool) {
        self.pos += 1; // '<'
        let start = self.pos;
        while !self.at_end()
            && (self.peek().is_ascii_alphanumeric() || self.peek() == b'-' || self.peek() == b':')
        {
            self.pos += 1;
        }
        let tag = String::from_utf8_lossy(&self.s[start..self.pos]).to_ascii_lowercase();
        let mut attrs = Vec::new();
        let mut self_closing = false;
        loop {
            self.skip_ws();
            if self.at_end() {
                break;
            }
            match self.peek() {
                b'>' => {
                    self.pos += 1;
                    break;
                }
                b'/' if self.peek_at(1) == Some(b'>') => {
                    self_closing = true;
                    self.pos += 2;
                    break;
                }
                _ => {
                    let (name, value) = self.attr();
                    attrs.push((name, value));
                }
            }
        }
        (
            Element {
                tag,
                attrs,
                children: Vec::new(),
            },
            self_closing,
        )
    }

    fn skip_ws(&mut self) {
        while !self.at_end() && self.peek().is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    /// One `name`, `name="value"`, `name='value'` or `name=value`.
    fn attr(&mut self) -> (String, String) {
        let start = self.pos;
        while !self.at_end()
            && !self.peek().is_ascii_whitespace()
            && self.peek() != b'='
            && self.peek() != b'>'
            && self.peek() != b'/'
        {
            self.pos += 1;
        }
        let name = String::from_utf8_lossy(&self.s[start..self.pos]).to_ascii_lowercase();
        self.skip_ws();
        if self.peek() != b'=' {
            return (name, String::new());
        }
        self.pos += 1;
        self.skip_ws();
        if self.at_end() {
            return (name, String::new());
        }
        let value = match self.peek() {
            q @ (b'"' | b'\'') => {
                self.pos += 1;
                let start = self.pos;
                while !self.at_end() && self.peek() != q {
                    self.pos += 1;
                }
                let v = String::from_utf8_lossy(&self.s[start..self.pos]).into_owned();
                if !self.at_end() {
                    self.pos += 1;
                }
                v
            }
            _ => {
                let start = self.pos;
                while !self.at_end() && !self.peek().is_ascii_whitespace() && self.peek() != b'>' {
                    self.pos += 1;
                }
                String::from_utf8_lossy(&self.s[start..self.pos]).into_owned()
            }
        };
        (name, decode_entities(&value))
    }
}

/// Decodes the entities minihtml documents (`&amp;`, `&lt;`, `&gt;`,
/// `&quot;`, `&apos;`, `&nbsp;`) plus numeric `&#NN;` / `&#xNN;`.
pub fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        let Some(end) = after.find(';') else {
            out.push('&');
            rest = after;
            continue;
        };
        let body = &after[..end];
        let decoded = match body {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some('\u{00a0}'),
            _ => {
                if let Some(num) = body.strip_prefix('#') {
                    let code = if let Some(hex) =
                        num.strip_prefix('x').or_else(|| num.strip_prefix('X'))
                    {
                        u32::from_str_radix(hex, 16).ok()
                    } else {
                        num.parse::<u32>().ok()
                    };
                    code.and_then(char::from_u32)
                } else {
                    None
                }
            }
        };
        match decoded {
            Some(c) => out.push(c),
            None => {
                out.push('&');
                out.push_str(body);
                out.push(';');
            }
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tags(nodes: &[Node]) -> Vec<String> {
        nodes
            .iter()
            .map(|n| match n {
                Node::El(e) => e.tag.clone(),
                Node::Text(t) => format!("text:{t}"),
            })
            .collect()
    }

    #[test]
    fn simple_tree() {
        let d = parse("<html><body><p>hi <b>bold</b></p></body></html>");
        assert_eq!(d.len(), 1);
        let html = match &d[0] {
            Node::El(e) => e.clone(),
            _ => panic!(),
        };
        assert_eq!(html.tag, "html");
        let body = match &html.children[0] {
            Node::El(e) => e.clone(),
            _ => panic!(),
        };
        assert_eq!(body.tag, "body");
        let p = match &body.children[0] {
            Node::El(e) => e.clone(),
            _ => panic!(),
        };
        assert_eq!(p.tag, "p");
        assert_eq!(tags(&p.children), ["text:hi ", "b"]);
        let b = match &p.children[1] {
            Node::El(e) => e.clone(),
            _ => panic!(),
        };
        assert_eq!(tags(&b.children), ["text:bold"]);
    }

    #[test]
    fn forgiving_unclosed_and_stray() {
        let d = parse("<div><p>one<p>two</div>tail");
        assert_eq!(tags(&d), ["div", "text:tail"]);
        let div = match &d[0] {
            Node::El(e) => e.clone(),
            _ => panic!(),
        };
        // The second <p> is nested inside the first (HTML-style implicit
        // close is not implemented; forgiving parse keeps it as a child).
        assert!(tags(&div.children).contains(&"p".to_string()));
        let d = parse("</div><span>x");
        assert_eq!(tags(&d), ["span"]);
    }

    #[test]
    fn void_and_self_closing() {
        let d = parse("<div>a<br>b<img src=\"x.png\"/>c<hr></div>");
        let div = match &d[0] {
            Node::El(e) => e.clone(),
            _ => panic!(),
        };
        assert_eq!(
            tags(&div.children),
            ["text:a", "br", "text:b", "img", "text:c", "hr"]
        );
        let img = match &div.children[3] {
            Node::El(e) => e.clone(),
            _ => panic!(),
        };
        assert_eq!(img.attr("src"), Some("x.png"));
        assert!(img.children.is_empty());
    }

    #[test]
    fn attributes_forms() {
        let d = parse("<a href='https://x' id=main class=\"a b\" disabled>t</a>");
        let a = match &d[0] {
            Node::El(e) => e.clone(),
            _ => panic!(),
        };
        assert_eq!(a.attr("href"), Some("https://x"));
        assert_eq!(a.attr("id"), Some("main"));
        assert_eq!(a.classes(), ["a", "b"]);
        assert_eq!(a.attr("disabled"), Some(""));
    }

    #[test]
    fn entities() {
        assert_eq!(decode_entities("a &amp; b"), "a & b");
        assert_eq!(decode_entities("&lt;&gt;&quot;&apos;"), "<>\"'");
        assert_eq!(decode_entities("x&nbsp;y"), "x\u{00a0}y");
        assert_eq!(decode_entities("&#65;&#x42;"), "AB");
        assert_eq!(decode_entities("&#x1F600;"), "\u{1f600}");
        assert_eq!(decode_entities("&unknown; &"), "&unknown; &");
        let d = parse("<p title=\"a &amp; b\">1 &lt; 2</p>");
        let p = match &d[0] {
            Node::El(e) => e.clone(),
            _ => panic!(),
        };
        assert_eq!(p.attr("title"), Some("a & b"));
        assert_eq!(tags(&p.children), ["text:1 < 2"]);
    }

    #[test]
    fn style_is_raw_text() {
        let d = parse("<style>p > b { color: red }</style><p>x</p>");
        let st = match &d[0] {
            Node::El(e) => e.clone(),
            _ => panic!(),
        };
        assert_eq!(st.tag, "style");
        assert_eq!(tags(&st.children), ["text:p > b { color: red }"]);
        assert_eq!(tags(&d[1..]), ["p"]);
    }

    #[test]
    fn comments_and_doctype() {
        let d = parse("<!DOCTYPE html><!-- hi --><div>x</div><!-- <p> -->");
        assert_eq!(tags(&d), ["div"]);
    }

    #[test]
    fn unknown_tags_keep_children() {
        let d = parse("<table><tr><td>cell</td></tr></table>");
        assert_eq!(tags(&d), ["table"]);
    }

    #[test]
    fn case_insensitive_tags() {
        let d = parse("<DIV CLASS=\"X\">y</DIV>");
        let div = match &d[0] {
            Node::El(e) => e.clone(),
            _ => panic!(),
        };
        assert_eq!(div.tag, "div");
        assert_eq!(div.classes(), ["X"]);
    }
}
