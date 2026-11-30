/// Derives a command name from a Sublime class name.
///
/// A trailing `Command` is removed (unless that would leave nothing), then the
/// remainder is converted from CamelCase to snake_case. An underscore is
/// inserted before an uppercase letter that follows a lowercase letter or a
/// digit, or that ends an acronym (uppercase followed by lowercase), so
/// `FooBarCommand` gives `foo_bar` and `HTMLPrettifyCommand` gives
/// `html_prettify`. Existing underscores are kept.
pub fn command_name_from_class(class: &str) -> String {
    let base = match class.strip_suffix("Command") {
        Some(b) if !b.is_empty() => b,
        _ => class,
    };
    let chars: Vec<char> = base.chars().collect();
    let mut out = String::with_capacity(base.len() + 4);
    for (i, &c) in chars.iter().enumerate() {
        if c.is_uppercase() {
            if i > 0 {
                let prev = chars[i - 1];
                let next_lower = chars.get(i + 1).is_some_and(|n| n.is_lowercase());
                if prev != '_'
                    && (prev.is_lowercase()
                        || prev.is_ascii_digit()
                        || (prev.is_uppercase() && next_lower))
                {
                    out.push('_');
                }
            }
            out.extend(c.to_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::command_name_from_class as n;

    #[test]
    fn conversions() {
        assert_eq!(n("DuplicateLineCommand"), "duplicate_line");
        assert_eq!(n("FooBarCommand"), "foo_bar");
        assert_eq!(n("HTMLPrettifyCommand"), "html_prettify");
        assert_eq!(n("X"), "x");
        assert_eq!(n("XCommand"), "x");
        assert_eq!(n("Command"), "command");
        assert_eq!(n("NoSuffix"), "no_suffix");
        assert_eq!(n("Foo2BarCommand"), "foo2_bar");
        assert_eq!(n("Already_snakeCommand"), "already_snake");
        assert_eq!(n("ParseXMLCommand"), "parse_xml");
        assert_eq!(n(""), "");
    }
}
