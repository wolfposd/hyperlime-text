//! `.sublime-snippet` (XML) and `.sublime-completions` (JSON) files, and a
//! [`Library`] collecting all of them from a [`PackageSet`].

use hl_resources::PackageSet;
use hl_resources::format::parse_json;
use serde_json::Value;

use crate::completions::{CompletionItem, Insert, Kind};

/// A parsed `.sublime-snippet` file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnippetFile {
    /// Virtual path (`Packages/Pkg/foo.sublime-snippet`) or empty.
    pub path: String,
    /// The snippet body.
    pub content: String,
    /// Text that expands the snippet when Tab is pressed.
    pub tab_trigger: Option<String>,
    /// Scope selector the snippet applies to (`None`: everywhere).
    pub scope: Option<String>,
    /// Human-readable description (defaults to the file name in menus).
    pub description: Option<String>,
}

/// One entry of a `.sublime-completions` file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompletionEntry {
    /// Text typed to match this entry.
    pub trigger: String,
    /// Text shown next to the trigger.
    pub annotation: String,
    /// The kind badge, if any.
    pub kind: Option<Kind>,
    /// Longer description.
    pub details: String,
    /// What to insert: a snippet body (`$` and `\` escapes apply).
    pub contents: String,
}

/// A parsed `.sublime-completions` file.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct CompletionsFile {
    /// Virtual path or empty.
    pub path: String,
    /// Scope selector the entries apply to (`None`: everywhere).
    pub scope: Option<String>,
    /// The entries.
    pub completions: Vec<CompletionEntry>,
}

/// Everything loaded from a package set.
#[derive(Clone, Debug, Default)]
pub struct Library {
    /// Snippet files.
    pub snippets: Vec<SnippetFile>,
    /// Completions files.
    pub completions: Vec<CompletionsFile>,
    /// Files that failed to parse: `(virtual path, message)`.
    pub errors: Vec<(String, String)>,
}

fn decode_entities(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

fn strip_comments(xml: &str) -> String {
    let mut out = String::with_capacity(xml.len());
    let mut rest = xml;
    while let Some(i) = rest.find("<!--") {
        // Keep CDATA sections that happen to contain a comment opener.
        if let Some(c) = rest.find("<![CDATA[")
            && c < i
        {
            let end = rest[c..].find("]]>").map_or(rest.len(), |e| c + e + 3);
            out.push_str(&rest[..end]);
            rest = &rest[end..];
            continue;
        }
        out.push_str(&rest[..i]);
        match rest[i..].find("-->") {
            Some(e) => rest = &rest[i + e + 3..],
            None => {
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

/// Text of the first `<tag>...</tag>` element. CDATA sections are taken
/// verbatim, other text has its XML entities decoded.
fn element(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}");
    let mut from = 0;
    let body_start = loop {
        let i = from + xml[from..].find(&open)?;
        let after = i + open.len();
        match xml[after..].chars().next()? {
            '>' => break after + 1,
            c if c.is_whitespace() => {
                let gt = xml[after..].find('>')?;
                if xml[..after + gt].ends_with('/') {
                    return None;
                }
                break after + gt + 1;
            }
            '/' => return None,
            _ => from = after,
        }
    };
    let close = format!("</{tag}>");
    let body = &xml[body_start..];
    let mut out = String::new();
    let mut rest = body;
    loop {
        let c = rest.find("<![CDATA[");
        let e = rest.find(&close)?;
        match c {
            Some(c) if c < e => {
                out.push_str(&decode_entities(&rest[..c]));
                let data = &rest[c + 9..];
                let end = data.find("]]>")?;
                out.push_str(&data[..end]);
                rest = &data[end + 3..];
            }
            _ => {
                out.push_str(&decode_entities(&rest[..e]));
                return Some(out);
            }
        }
    }
}

fn nonempty(s: Option<String>) -> Option<String> {
    s.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

/// Parse the XML of a `.sublime-snippet` file.
pub fn parse_snippet_xml(xml: &str) -> Result<SnippetFile, String> {
    let xml = strip_comments(xml);
    let content = element(&xml, "content").ok_or("missing <content>")?;
    Ok(SnippetFile {
        path: String::new(),
        content,
        tab_trigger: nonempty(element(&xml, "tabTrigger")),
        scope: nonempty(element(&xml, "scope")),
        description: nonempty(element(&xml, "description")),
    })
}

fn split_annotation(s: &str) -> (String, String) {
    match s.split_once('\t') {
        Some((t, a)) => (t.to_string(), a.to_string()),
        None => (s.to_string(), String::new()),
    }
}

/// A `kind`: a category name or `[category, letter, name]`.
fn kind_of(v: &Value) -> Option<Kind> {
    match v {
        Value::String(s) => Some(Kind::named(s)),
        Value::Array(a) => {
            let cat = a.first().and_then(|x| x.as_str())?;
            let at = |i: usize| a.get(i).and_then(|x| x.as_str()).unwrap_or("");
            let mut k = Kind::named(cat);
            if !at(1).is_empty() {
                k.letter = at(1).to_owned();
            }
            if !at(2).is_empty() {
                k.name = at(2).to_owned();
            }
            Some(k)
        }
        _ => None,
    }
}

/// Parse the JSON of a `.sublime-completions` file.
pub fn parse_completions(text: &str) -> Result<CompletionsFile, String> {
    let v = parse_json(text).map_err(|e| e.to_string())?;
    let scope = v
        .get("scope")
        .and_then(Value::as_str)
        .map(str::to_string)
        .filter(|s| !s.trim().is_empty());
    let mut completions = Vec::new();
    let items = v
        .get("completions")
        .and_then(Value::as_array)
        .ok_or("missing \"completions\" array")?;
    for item in items {
        match item {
            Value::String(s) => {
                let (trigger, annotation) = split_annotation(s);
                completions.push(CompletionEntry {
                    contents: trigger.clone(),
                    trigger,
                    annotation,
                    kind: None,
                    details: String::new(),
                });
            }
            Value::Object(o) => {
                let Some(trigger) = o.get("trigger").and_then(Value::as_str) else {
                    continue;
                };
                let (trigger, tab_ann) = split_annotation(trigger);
                let text = |k: &str| o.get(k).and_then(Value::as_str).map(str::to_string);
                let contents = text("contents").unwrap_or_else(|| trigger.clone());
                completions.push(CompletionEntry {
                    annotation: text("annotation").unwrap_or(tab_ann),
                    kind: o.get("kind").and_then(kind_of),
                    details: text("details").unwrap_or_default(),
                    contents,
                    trigger,
                });
            }
            _ => {}
        }
    }
    Ok(CompletionsFile {
        path: String::new(),
        scope,
        completions,
    })
}

/// A snippet body needs the snippet engine only if it contains `$` or `\`.
fn insert_for(contents: &str) -> Insert {
    if contents.contains('$') || contents.contains('\\') {
        Insert::Snippet(contents.to_string())
    } else {
        Insert::Text(contents.to_string())
    }
}

impl CompletionEntry {
    /// The entry as a completion item.
    pub fn to_item(&self) -> CompletionItem {
        CompletionItem {
            trigger: self.trigger.clone(),
            annotation: self.annotation.clone(),
            kind: self.kind.clone(),
            details: self.details.clone(),
            insert: insert_for(&self.contents),
            keep_prefix: false,
        }
    }
}

impl SnippetFile {
    /// The snippet as a completion item, if it has a tab trigger.
    pub fn to_item(&self) -> Option<CompletionItem> {
        let trigger = self.tab_trigger.clone()?;
        let name = self.path.rsplit('/').next().unwrap_or("");
        let name = name.strip_suffix(".sublime-snippet").unwrap_or(name);
        Some(CompletionItem {
            trigger,
            annotation: self.description.clone().unwrap_or_else(|| name.to_string()),
            kind: Some(Kind::named("snippet")),
            details: String::new(),
            insert: Insert::Snippet(self.content.clone()),
            keep_prefix: false,
        })
    }
}

impl Library {
    /// Load every `*.sublime-snippet` and `*.sublime-completions` resource of
    /// `packages`. Broken files are recorded in [`errors`](Self::errors).
    pub fn load(packages: &PackageSet) -> Library {
        let mut lib = Library::default();
        for path in packages.find_resources("*.sublime-snippet") {
            match packages.load_resource(&path) {
                Ok(text) => match parse_snippet_xml(&text) {
                    Ok(mut s) => {
                        s.path = path;
                        lib.snippets.push(s);
                    }
                    Err(e) => lib.errors.push((path, e)),
                },
                Err(e) => lib.errors.push((path, e.to_string())),
            }
        }
        for path in packages.find_resources("*.sublime-completions") {
            match packages.load_resource(&path) {
                Ok(text) => match parse_completions(&text) {
                    Ok(mut c) => {
                        c.path = path;
                        lib.completions.push(c);
                    }
                    Err(e) => lib.errors.push((path, e)),
                },
                Err(e) => lib.errors.push((path, e.to_string())),
            }
        }
        lib
    }

    /// The snippet body for a resource path (`Packages/X/y.sublime-snippet`).
    pub fn snippet_by_path(&self, path: &str) -> Option<&str> {
        self.snippets
            .iter()
            .find(|s| s.path == path)
            .map(|s| s.content.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const XML: &str = r#"<snippet>
    <!-- <content>ignored</content> -->
    <content><![CDATA[
for ${1:i} in ${2:xs} { $0 }
]]></content>
    <tabTrigger>forx</tabTrigger>
    <scope>source.rust</scope>
    <description>For &amp; loop</description>
</snippet>"#;

    #[test]
    fn xml_snippet() {
        let s = parse_snippet_xml(XML).unwrap();
        assert_eq!(s.content, "\nfor ${1:i} in ${2:xs} { $0 }\n");
        assert_eq!(s.tab_trigger.as_deref(), Some("forx"));
        assert_eq!(s.scope.as_deref(), Some("source.rust"));
        assert_eq!(s.description.as_deref(), Some("For & loop"));
    }

    #[test]
    fn xml_without_cdata_and_optional_fields() {
        let s = parse_snippet_xml(
            "<snippet><content>a &lt; b</content><tabTrigger/><scope></scope></snippet>",
        )
        .unwrap();
        assert_eq!(s.content, "a < b");
        assert_eq!(s.tab_trigger, None);
        assert_eq!(s.scope, None);
        assert!(parse_snippet_xml("<snippet></snippet>").is_err());
    }

    #[test]
    fn completions_json() {
        let c = parse_completions(
            r#"{
            // comment
            "scope": "source.python",
            "completions": [
                "print",
                "len\tbuiltin",
                {"trigger": "def", "contents": "def ${1:f}():\n\t$0",
                 "annotation": "function", "kind": "keyword", "details": "<b>d</b>"},
                {"trigger": "x\tnote"},
                {"nothing": 1},
                {"trigger": "k", "kind": ["variable", "v", "Variable"]},
            ]}"#,
        )
        .unwrap();
        assert_eq!(c.scope.as_deref(), Some("source.python"));
        assert_eq!(c.completions.len(), 5);
        assert_eq!(c.completions[0].trigger, "print");
        assert_eq!(c.completions[1].trigger, "len");
        assert_eq!(c.completions[1].annotation, "builtin");
        assert_eq!(c.completions[2].kind, Some(Kind::named("keyword")));
        assert_eq!(c.completions[3].annotation, "note");
        assert_eq!(c.completions[4].kind, Some(Kind::named("variable")));
        assert_eq!(c.completions[4].kind.as_ref().unwrap().letter, "v");
        assert_eq!(
            c.completions[0].to_item().insert,
            Insert::Text("print".into())
        );
        assert!(matches!(
            c.completions[2].to_item().insert,
            Insert::Snippet(_)
        ));
        assert!(parse_completions("{}").is_err());
    }

    #[test]
    fn load_from_package_set() {
        let mut ps =
            hl_resources::PackageSet::scan(&hl_resources::PackageRoots::default()).unwrap();
        ps.add_embedded(
            "Test",
            &[
                ("a.sublime-snippet", XML.as_bytes()),
                ("sub/b.sublime-completions", br#"{"completions": ["abc"]}"#),
                ("bad.sublime-snippet", b"<snippet/>"),
            ],
        );
        let lib = Library::load(&ps);
        assert_eq!(lib.snippets.len(), 1);
        assert_eq!(lib.snippets[0].path, "Packages/Test/a.sublime-snippet");
        assert_eq!(lib.completions.len(), 1);
        assert_eq!(lib.completions[0].scope, None);
        assert_eq!(lib.errors.len(), 1);
        assert!(
            lib.snippet_by_path("Packages/Test/a.sublime-snippet")
                .is_some()
        );
        let item = lib.snippets[0].to_item().unwrap();
        assert_eq!(item.trigger, "forx");
        assert_eq!(item.annotation, "For & loop");
    }
}
