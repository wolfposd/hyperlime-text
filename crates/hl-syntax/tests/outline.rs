//! Outline tree shapes for the bundled syntaxes.

use hl_buffer::Buffer;
use hl_syntax::{ColorScheme, Highlighter, OutlineNesting, OutlineNode, Syntaxes};

/// Renders names, two spaces per level.
fn render(nodes: &[OutlineNode], depth: usize, out: &mut String) {
    for n in nodes {
        out.push_str(&"  ".repeat(depth));
        out.push_str(&n.name);
        out.push('\n');
        render(&n.children, depth + 1, out);
    }
}

/// The outline of `text` under `syntax`, with `nesting` forced when given.
fn outline_of(syntax: &str, text: &str, nesting: Option<OutlineNesting>) -> Vec<OutlineNode> {
    let syntaxes = Syntaxes::with_defaults();
    let id = syntaxes
        .by_name(syntax)
        .unwrap_or_else(|| panic!("no syntax {syntax}"));
    let h = Highlighter::new(&syntaxes, id, &ColorScheme::default_dark());
    let buf = Buffer::from_str(text);
    let mut md = syntaxes.metadata_for_scope(&syntaxes.scope(id));
    md.outline_nesting = nesting;
    h.outline(&buf, &md)
}

fn tree(syntax: &str, text: &str) -> String {
    tree_with(syntax, text, None)
}

fn tree_with(syntax: &str, text: &str, nesting: Option<OutlineNesting>) -> String {
    let mut out = String::new();
    render(&outline_of(syntax, text, nesting), 0, &mut out);
    out
}

const JAVA: &str = "public class Foo {
    private int count;

    public void bar() {
        int x = 1;
    }

    public void baz() {
    }

    static class Inner {
        void qux() {}
    }
}
";

const RUST: &str = "struct Point {
    x: i32,
}

impl Point {
    fn new() -> Point {
        Point { x: 0 }
    }

    fn norm(&self) -> i32 {
        self.x
    }
}

fn free() {}
";

const CSHARP: &str = "namespace App {
    class Foo {
        void Bar() {
        }
    }
}
";

const TYPESCRIPT: &str = "class Foo {
    bar(): void {
    }
    baz(): number {
        return 1;
    }
}

function top(): void {
}
";

const PYTHON: &str = "class Foo:
    def bar(self):
        pass

    def baz(self):
        pass

def top():
    pass
";

const CPP: &str = "namespace app {
class Foo {
public:
    void bar();
};
}
";

const MARKDOWN: &str = "# A

## B

## C

# D
";

const JAVA_TREE: &str = "Foo
  count
  bar
  baz
  Inner
    qux
";

const RUST_TREE: &str = "Point
Point
  new
  norm
free
";

const CSHARP_TREE: &str = "App
  Foo
    Bar
";

const TYPESCRIPT_TREE: &str = "Foo
  bar
  baz
top
";

const PYTHON_TREE: &str = "Foo
  bar
  baz
top
";

const CPP_TREE: &str = "app
  Foo
    bar
";

const MARKDOWN_TREE: &str = "# A
  ## B
  ## C
# D
";

#[test]
fn java_nests_members_and_inner_class() {
    assert_eq!(tree("Java", JAVA), JAVA_TREE);
}

#[test]
fn rust_impl_groups_its_functions() {
    assert_eq!(tree("Rust", RUST), RUST_TREE);
}

#[test]
fn csharp_namespace_class_method() {
    assert_eq!(tree("C#", CSHARP), CSHARP_TREE);
}

#[test]
fn typescript_methods_under_class_top_level_function_apart() {
    assert_eq!(tree("TypeScript", TYPESCRIPT), TYPESCRIPT_TREE);
}

#[test]
fn python_defs_nest_by_indentation() {
    assert_eq!(tree("Python", PYTHON), PYTHON_TREE);
}

#[test]
fn cpp_namespace_class_method() {
    assert_eq!(tree("C++", CPP), CPP_TREE);
}

#[test]
fn markdown_headings_nest_by_level() {
    assert_eq!(tree("Markdown", MARKDOWN), MARKDOWN_TREE);
}

#[test]
fn forced_scope_flattens_python() {
    // Python's scopes cover only the header lines, so scope nesting finds
    // no relation at all.
    assert_eq!(
        tree_with("Python", PYTHON, Some(OutlineNesting::Scope)),
        "Foo\nbar\nbaz\ntop\n"
    );
}

#[test]
fn forced_indentation_nests_python() {
    assert_eq!(
        tree_with("Python", PYTHON, Some(OutlineNesting::Indentation)),
        PYTHON_TREE
    );
}

#[test]
fn forced_scope_nests_the_scope_languages() {
    assert_eq!(
        tree_with("Java", JAVA, Some(OutlineNesting::Scope)),
        JAVA_TREE
    );
    assert_eq!(
        tree_with("Rust", RUST, Some(OutlineNesting::Scope)),
        RUST_TREE
    );
    assert_eq!(
        tree_with("TypeScript", TYPESCRIPT, Some(OutlineNesting::Scope)),
        TYPESCRIPT_TREE
    );
    assert_eq!(tree_with("C++", CPP, Some(OutlineNesting::Scope)), CPP_TREE);
    assert_eq!(
        tree_with("C#", CSHARP, Some(OutlineNesting::Scope)),
        CSHARP_TREE
    );
}

#[test]
fn forced_heading_nests_markdown() {
    assert_eq!(
        tree_with("Markdown", MARKDOWN, Some(OutlineNesting::Heading)),
        MARKDOWN_TREE
    );
}

#[test]
fn regions_are_char_ranges_of_the_names() {
    let outline = outline_of("Java", JAVA, None);
    let chars: Vec<char> = JAVA.chars().collect();
    let foo = &outline[0];
    assert_eq!(foo.name, "Foo");
    assert_eq!(chars[foo.region.clone()].iter().collect::<String>(), "Foo");
    let qux = &foo.children[3].children[0];
    assert_eq!(qux.name, "qux");
    assert_eq!(chars[qux.region.clone()].iter().collect::<String>(), "qux");
}

#[test]
fn empty_buffer_has_no_outline() {
    assert!(outline_of("Rust", "", None).is_empty());
}
