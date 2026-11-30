//! Variable expansion for build systems, following Sublime's documented rules.
//!
//! Supported variables: `$file`, `$file_path`, `$file_name`, `$file_extension`,
//! `$file_base_name`, `$folder`, `$project`, `$project_path`, `$project_name`,
//! `$project_base_name`, `$packages` and `$platform`. On top of plain `$var`
//! there are the braced forms `${var}`, `${var:default}` (used when the
//! variable is unset or empty) and `${var/regex/replace/flags}` (regex
//! substitution on the variable's value; `flags` may contain `i` for
//! case-insensitive matching). `\$` escapes a literal dollar sign. Unknown or
//! unset variables expand to the empty string, and an invalid substitution
//! regex leaves the whole `${...}` untouched.

use regex::RegexBuilder;
use std::fmt;
use std::path::{Path, PathBuf};

/// The platform `$platform` expands to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Platform {
    /// Microsoft Windows (`"windows"`).
    Windows,
    /// Linux (`"linux"`).
    Linux,
    /// macOS (`"osx"`, the name Sublime uses).
    Osx,
}

impl Platform {
    /// The platform this binary was compiled for.
    pub fn current() -> Platform {
        if cfg!(windows) {
            Platform::Windows
        } else if cfg!(target_os = "macos") {
            Platform::Osx
        } else {
            Platform::Linux
        }
    }

    /// The value `$platform` expands to.
    pub fn as_str(self) -> &'static str {
        match self {
            Platform::Windows => "windows",
            Platform::Linux => "linux",
            Platform::Osx => "osx",
        }
    }
}

impl Default for Platform {
    fn default() -> Self {
        Platform::current()
    }
}

impl fmt::Display for Platform {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Everything needed to expand `$variables`; filled in by the app.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BuildContext {
    /// The active file (`$file` and friends); `None` when no file is open.
    pub file: Option<PathBuf>,
    /// The folder the file belongs to (`$folder`).
    pub folder: Option<PathBuf>,
    /// Path of the `.sublime-project` file (`$project` and friends).
    pub project: Option<PathBuf>,
    /// The `Packages` directory (`$packages`).
    pub packages: Option<PathBuf>,
    /// The current platform (`$platform`).
    pub platform: Platform,
}

impl BuildContext {
    /// An empty context on the current platform.
    pub fn new() -> Self {
        BuildContext::default()
    }

    /// Looks up one of the documented variables. Returns `None` for unknown
    /// names and for known names whose context field is unset.
    pub fn variable(&self, name: &str) -> Option<String> {
        fn path_str(p: &Path) -> String {
            p.to_string_lossy().into_owned()
        }
        fn name_of(p: &Path) -> Option<String> {
            p.file_name().map(|n| n.to_string_lossy().into_owned())
        }
        match name {
            "file" => self.file.as_deref().map(path_str),
            "file_path" => self.file.as_deref().and_then(Path::parent).map(path_str),
            "file_name" => self.file.as_deref().and_then(name_of),
            "file_extension" => self
                .file
                .as_deref()
                .and_then(Path::extension)
                .map(|e| e.to_string_lossy().into_owned()),
            "file_base_name" => self
                .file
                .as_deref()
                .and_then(Path::file_stem)
                .map(|s| s.to_string_lossy().into_owned()),
            "folder" => self.folder.as_deref().map(path_str),
            "project" => self.project.as_deref().map(path_str),
            "project_path" => self.project.as_deref().and_then(Path::parent).map(path_str),
            "project_name" => self.project.as_deref().and_then(name_of),
            "project_base_name" => self
                .project
                .as_deref()
                .and_then(Path::file_stem)
                .map(|s| s.to_string_lossy().into_owned()),
            "packages" => self.packages.as_deref().map(path_str),
            "platform" => Some(self.platform.as_str().to_owned()),
            _ => None,
        }
    }

    /// Expands every `$variable` in `input`; see the module documentation for
    /// the supported forms.
    pub fn expand(&self, input: &str) -> String {
        let bytes = input.as_bytes();
        let mut out = String::with_capacity(input.len());
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'\\' && i + 1 < bytes.len() && bytes[i + 1] == b'$' {
                out.push('$');
                i += 2;
                continue;
            }
            if bytes[i] != b'$' {
                let ch = input[i..].chars().next().expect("i is a char boundary");
                out.push(ch);
                i += ch.len_utf8();
                continue;
            }
            if i + 1 < bytes.len() && bytes[i + 1] == b'{' {
                match find_closing_brace(input, i + 2) {
                    Some((content, end)) => {
                        out.push_str(&self.expand_braced(&content));
                        i = end;
                    }
                    None => {
                        // Unterminated `${`: keep the rest verbatim.
                        out.push_str(&input[i..]);
                        break;
                    }
                }
                continue;
            }
            // Plain $name: the longest run of name characters wins, so
            // `$file_path` never expands as `$file` + `_path`.
            let mut j = i + 1;
            while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_') {
                j += 1;
            }
            if j == i + 1 {
                out.push('$');
                i += 1;
            } else {
                out.push_str(&self.variable(&input[i + 1..j]).unwrap_or_default());
                i = j;
            }
        }
        out
    }

    /// Expands the inside of a `${...}` (already stripped of the braces).
    fn expand_braced(&self, content: &str) -> String {
        let name_len = content
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(content.len());
        let (name, rest) = content.split_at(name_len);
        let value = self.variable(name);
        if rest.is_empty() {
            return value.unwrap_or_default();
        }
        if let Some(default) = rest.strip_prefix(':') {
            return match &value {
                Some(v) if !v.is_empty() => v.clone(),
                _ => default.to_owned(),
            };
        }
        if let Some(body) = rest.strip_prefix('/') {
            if let Some((regex_src, replace_src, flags)) = parse_substitution(body) {
                return match RegexBuilder::new(&regex_src)
                    .case_insensitive(flags.contains('i'))
                    .build()
                {
                    Ok(re) => {
                        let replacement = expand_backrefs(&replace_src);
                        re.replace_all(&value.unwrap_or_default(), replacement.as_str())
                            .into_owned()
                    }
                    // Invalid regex: keep the whole ${...} literal.
                    Err(_) => format!("${{{content}}}"),
                };
            }
        }
        format!("${{{content}}}")
    }
}

/// Expands every `$variable` in `input` using `ctx`.
pub fn expand(input: &str, ctx: &BuildContext) -> String {
    ctx.expand(input)
}

/// Finds the `}` closing a `${` whose body starts at `start`. Returns the body
/// (with `\}` and `\\` unescaped) and the index just past the `}`.
fn find_closing_brace(input: &str, start: usize) -> Option<(String, usize)> {
    let bytes = input.as_bytes();
    let mut content = String::new();
    let mut i = start;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' if i + 1 < bytes.len() && (bytes[i + 1] == b'}' || bytes[i + 1] == b'\\') => {
                content.push(bytes[i + 1] as char);
                i += 2;
            }
            b'}' => return Some((content, i + 1)),
            _ => {
                let ch = input[i..].chars().next().expect("i is a char boundary");
                content.push(ch);
                i += ch.len_utf8();
            }
        }
    }
    None
}

/// Parses the body of a substitution form: `regex/replace` or
/// `regex/replace/flags`, where `\/` escapes a literal slash.
fn parse_substitution(body: &str) -> Option<(String, String, String)> {
    let (regex_src, rest) = split_unescaped_slash(body)?;
    let (replace_src, flags) = match split_unescaped_slash(&rest) {
        Some((replace, flags)) => (replace, flags),
        None => (rest, String::new()),
    };
    Some((regex_src, replace_src, flags))
}

/// Splits at the first `/` that is not escaped as `\/`; both halves get `\/`
/// turned into a literal `/`.
fn split_unescaped_slash(s: &str) -> Option<(String, String)> {
    let bytes = s.as_bytes();
    let mut part = String::new();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' if i + 1 < bytes.len() && bytes[i + 1] == b'/' => {
                part.push('/');
                i += 2;
            }
            b'/' => return Some((part, s[i + 1..].to_owned())),
            _ => {
                let ch = s[i..].chars().next().expect("i is a char boundary");
                part.push(ch);
                i += ch.len_utf8();
            }
        }
    }
    None
}

/// Turns Sublime-style `\1`..`\9` backreferences in a replacement string into
/// the `$1`..`$9` form the `regex` crate understands. Other backslashes are
/// left alone.
fn expand_backrefs(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some(d) if d.is_ascii_digit() => {
                    out.push('$');
                    out.push(d);
                }
                Some(d) => {
                    out.push('\\');
                    out.push(d);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx() -> BuildContext {
        BuildContext {
            file: Some(PathBuf::from("/home/u/proj/src/main.rs")),
            folder: Some(PathBuf::from("/home/u/proj")),
            project: Some(PathBuf::from("/home/u/proj/app.sublime-project")),
            packages: Some(PathBuf::from("/home/u/Packages")),
            platform: Platform::Osx,
        }
    }

    #[test]
    fn expands_all_documented_variables() {
        let c = ctx();
        assert_eq!(c.expand("$file"), "/home/u/proj/src/main.rs");
        assert_eq!(c.expand("$file_path"), "/home/u/proj/src");
        assert_eq!(c.expand("$file_name"), "main.rs");
        assert_eq!(c.expand("$file_extension"), "rs");
        assert_eq!(c.expand("$file_base_name"), "main");
        assert_eq!(c.expand("$folder"), "/home/u/proj");
        assert_eq!(c.expand("$project"), "/home/u/proj/app.sublime-project");
        assert_eq!(c.expand("$project_path"), "/home/u/proj");
        assert_eq!(c.expand("$project_name"), "app.sublime-project");
        assert_eq!(c.expand("$project_base_name"), "app");
        assert_eq!(c.expand("$packages"), "/home/u/Packages");
        assert_eq!(c.expand("$platform"), "osx");
        assert_eq!(
            c.expand("cargo build --manifest-path $project_path/Cargo.toml -- $file"),
            "cargo build --manifest-path /home/u/proj/Cargo.toml -- /home/u/proj/src/main.rs"
        );
    }

    #[test]
    fn longest_name_wins() {
        let c = ctx();
        // `$file_path` must not expand as `$file` followed by `_path`.
        assert_eq!(c.expand("$file_path"), "/home/u/proj/src");
        assert_eq!(c.expand("$file_path_extra"), "");
        assert_eq!(c.expand("$fileX"), "");
    }

    #[test]
    fn unset_variables_expand_to_empty() {
        let c = BuildContext::new();
        assert_eq!(c.expand("[$file]"), "[]");
        assert_eq!(c.expand("a${missing}b"), "ab");
        assert_eq!(c.expand("$unknown_var!"), "!");
    }

    #[test]
    fn braced_default_form() {
        let c = ctx();
        assert_eq!(c.expand("${file_base_name}"), "main");
        assert_eq!(c.expand("${file_base_name:fallback}"), "main");
        assert_eq!(c.expand("${missing:fallback}"), "fallback");
        assert_eq!(c.expand("${missing}"), "");
        // An empty (but set) variable also gets the default.
        let empty = BuildContext {
            file: Some(PathBuf::from("/x/.hidden")),
            ..Default::default()
        };
        assert_eq!(empty.expand("${file_extension:d}"), "d");
    }

    #[test]
    fn braced_substitution_form() {
        let c = ctx();
        assert_eq!(c.expand("${file/\\.rs$/.txt}"), "/home/u/proj/src/main.txt");
        assert_eq!(c.expand("${file_base_name/^(main)/lib/}"), "lib");
        assert_eq!(c.expand("${file_base_name/main/MAIN/}"), "MAIN");
        // Case-insensitive flag:
        assert_eq!(c.expand("${file_base_name/MAIN/x/i}"), "x");
        // `\/` escapes a slash inside the regex:
        assert_eq!(c.expand("${file_path/proj\\/src/P/}"), "/home/u/P");
        // Backreferences, Sublime-style `\1`:
        assert_eq!(
            c.expand("${file/(main)\\.rs/\\1.txt}"),
            "/home/u/proj/src/main.txt"
        );
        // No match leaves the value unchanged:
        assert_eq!(c.expand("${file_base_name/zzz/Q/}"), "main");
        // Unknown variable substitutes on the empty string:
        assert_eq!(c.expand("${missing/a/b/}"), "");
        assert_eq!(c.expand("${missing/^/x/}"), "x");
        // Invalid regex keeps the literal:
        assert_eq!(c.expand("${file/([/x/}"), "${file/([/x/}");
    }

    #[test]
    fn dollar_escaping() {
        let c = ctx();
        assert_eq!(c.expand("\\$file"), "$file");
        assert_eq!(c.expand("cost: \\$5"), "cost: $5");
        assert_eq!(c.expand("\\$"), "$");
        assert_eq!(c.expand("a$"), "a$");
        assert_eq!(c.expand("$"), "$");
        // A lone `$` followed by a non-name character stays literal:
        assert_eq!(c.expand("$-x"), "$-x");
        // Escaped dollar inside braces stays a literal dollar:
        assert_eq!(c.expand("${file_base_name}\\$file"), "main$file");
    }

    #[test]
    fn unicode_passes_through() {
        let c = ctx();
        assert_eq!(c.expand("héllo $file_base_name wörld"), "héllo main wörld");
        assert_eq!(c.expand("${file_base_name}/üñí.rs"), "main/üñí.rs");
    }

    #[test]
    fn free_function_matches_method() {
        let c = ctx();
        assert_eq!(expand("$file_name", &c), c.expand("$file_name"));
    }

    #[test]
    fn platform_names() {
        assert_eq!(Platform::Windows.as_str(), "windows");
        assert_eq!(Platform::Linux.as_str(), "linux");
        assert_eq!(Platform::Osx.as_str(), "osx");
        assert_eq!(Platform::current().as_str(), Platform::default().as_str());
        assert_eq!(Platform::Osx.to_string(), "osx");
    }
}
