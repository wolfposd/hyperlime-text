//! `close_tag`: inserts the closing tag of the nearest tag that is still
//! open before each caret.

use hl_text::Region;

use crate::{CommandResult, View};

/// HTML elements that never have a closing tag.
const VOID: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source",
    "track", "wbr",
];

/// Elements whose content is not markup.
const RAW: &[&str] = &["script", "style"];

fn is_name_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, ':' | '.' | '_' | '-')
}

/// The name of the innermost tag in `text` that is opened and not closed
/// (comments, CDATA, processing instructions, doctypes, void and
/// self-closing elements and the contents of `script` / `style` are
/// skipped; a closing tag closes the nearest open tag of that name).
fn open_tag(text: &[char]) -> Option<String> {
    let mut stack: Vec<String> = Vec::new();
    let mut i = 0;
    let starts = |i: usize, s: &str| {
        s.chars()
            .enumerate()
            .all(|(k, c)| text.get(i + k) == Some(&c))
    };
    let find = |from: usize, s: &str| (from..text.len()).find(|&k| starts(k, s));
    while i < text.len() {
        if text[i] != '<' {
            i += 1;
            continue;
        }
        if starts(i, "<!--") {
            i = find(i + 4, "-->").map_or(text.len(), |k| k + 3);
        } else if starts(i, "<![CDATA[") {
            i = find(i + 9, "]]>").map_or(text.len(), |k| k + 3);
        } else if starts(i, "<?") || starts(i, "<!") {
            i = find(i + 2, ">").map_or(text.len(), |k| k + 1);
        } else if starts(i, "</") {
            let name: String = text[i + 2..]
                .iter()
                .copied()
                .take_while(|&c| is_name_char(c))
                .collect();
            let Some(end) = find(i + 2, ">") else {
                break;
            };
            if let Some(at) = stack.iter().rposition(|n| *n == name) {
                stack.truncate(at);
            }
            i = end + 1;
        } else if text.get(i + 1).is_some_and(|c| c.is_alphabetic()) {
            let name: String = text[i + 1..]
                .iter()
                .copied()
                .take_while(|&c| is_name_char(c))
                .collect();
            // To the end of the tag, skipping quoted attribute values.
            let mut j = i + 1 + name.chars().count();
            let mut quote: Option<char> = None;
            let mut closed = false;
            while j < text.len() {
                let c = text[j];
                match quote {
                    Some(q) if c == q => quote = None,
                    Some(_) => {}
                    None if c == '"' || c == '\'' => quote = Some(c),
                    None if c == '>' => {
                        closed = true;
                        break;
                    }
                    None => {}
                }
                j += 1;
            }
            if !closed {
                break; // the caret is inside this tag
            }
            let self_closing = j > 0 && text[j - 1] == '/';
            let lower = name.to_ascii_lowercase();
            if !self_closing && !VOID.contains(&lower.as_str()) {
                if RAW.contains(&lower.as_str()) {
                    let close = format!("</{lower}");
                    let end = (j + 1..text.len()).find(|&k| {
                        close.chars().enumerate().all(|(n, c)| {
                            text.get(k + n).is_some_and(|t| t.eq_ignore_ascii_case(&c))
                        })
                    });
                    match end {
                        Some(k) => {
                            i = find(k, ">").map_or(text.len(), |e| e + 1);
                            continue;
                        }
                        None => {
                            // The caret is inside the element: it is the open one.
                            stack.push(name);
                            break;
                        }
                    }
                }
                stack.push(name);
            }
            i = j + 1;
        } else {
            i += 1;
        }
    }
    stack.pop()
}

impl View {
    /// `close_tag`: inserts `</name>` for the nearest open tag before each
    /// caret. With `insert_slash` and a `<` right before the caret only
    /// `/name>` is inserted, so `<` followed by the command closes the tag.
    pub(crate) fn cmd_close_tag(&mut self, insert_slash: bool) -> CommandResult {
        let regs = self.regions();
        let mut specs: Vec<(Region, String)> = Vec::new();
        let mut any = false;
        for r in &regs {
            let at = r.begin();
            let slash = insert_slash && at > 0 && self.buffer.char_at(at - 1) == Some('<');
            let upto = if slash { at - 1 } else { at };
            let text: Vec<char> = self.buffer.substr(Region::new(0, upto)).chars().collect();
            // A caret with no open tag gets an empty insertion, so it stays.
            let ins = match open_tag(&text) {
                Some(name) if slash => format!("/{name}>"),
                Some(name) => format!("</{name}>"),
                None => String::new(),
            };
            any |= !ins.is_empty();
            specs.push((Region::point(at), ins));
        }
        if !any {
            return CommandResult::Handled;
        }
        self.edit("close_tag", specs, |ap, _| {
            (0..ap.starts.len())
                .map(|k| crate::commands::caret(ap.starts[k] + ap.lens[k]))
                .collect()
        });
        CommandResult::Handled
    }
}

#[cfg(test)]
mod tests {
    use super::open_tag;

    fn open(s: &str) -> Option<String> {
        open_tag(&s.chars().collect::<Vec<_>>())
    }

    #[test]
    fn finds_the_innermost_open_tag() {
        assert_eq!(open("<div><p>text"), Some("p".into()));
        assert_eq!(open("<div><p>text</p>"), Some("div".into()));
        assert_eq!(open("<div></div>"), None);
        assert_eq!(open(""), None);
    }

    #[test]
    fn skips_void_self_closing_and_markup_that_is_not_a_tag() {
        assert_eq!(open("<ul><li>a<br><img src='x'><hr/>"), Some("li".into()));
        assert_eq!(
            open("<a><!-- <b> --><?php x ?><!DOCTYPE html>"),
            Some("a".into())
        );
        assert_eq!(open("<x><![CDATA[ <y> ]]>"), Some("x".into()));
        assert_eq!(open("<svg><path d='M0'/>"), Some("svg".into()));
    }

    #[test]
    fn quoted_attribute_values_may_contain_angle_brackets() {
        assert_eq!(open("<a title=\"1 > 0\" href='<'>"), Some("a".into()));
    }

    #[test]
    fn script_and_style_contents_are_not_markup() {
        assert_eq!(
            open("<body><script>if (a<b) { x('<div>') }</script>"),
            Some("body".into())
        );
        assert_eq!(open("<head><STYLE>a>b{}</style>"), Some("head".into()));
        assert_eq!(
            open("<body><script>var x = '<p>'"),
            Some("script".into()),
            "still inside the script"
        );
    }

    #[test]
    fn an_unfinished_tag_before_the_caret_is_ignored() {
        assert_eq!(open("<div><span class=\"a"), Some("div".into()));
    }

    #[test]
    fn a_stray_closing_tag_closes_the_nearest_matching_open_one() {
        assert_eq!(open("<a><b><c></b>"), Some("a".into()));
        assert_eq!(open("<a></zzz>"), Some("a".into()));
        assert_eq!(open("<ns:tag><x-y>"), Some("x-y".into()));
    }
}
