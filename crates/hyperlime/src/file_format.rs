//! Names of encodings and line endings, as the encoding and line-ending
//! menus and the `set_encoding` / `set_line_endings` commands use them.

use encoding_rs::{Encoding, UTF_8, UTF_16BE, UTF_16LE, WINDOWS_1252};
use hl_buffer::io::{FileFormat, LineEnding};

/// The encodings the Encoding menu offers, in menu order.
pub const ENCODING_LABELS: &[&str] = &[
    "UTF-8",
    "UTF-8 with BOM",
    "UTF-16 LE",
    "UTF-16 LE with BOM",
    "UTF-16 BE",
    "UTF-16 BE with BOM",
    "Western (Windows 1252)",
];

/// The menu label of the encoding of `format` (`"UTF-8 with BOM"`,
/// `"Western (Windows 1252)"`, …).
pub fn encoding_label(format: &FileFormat) -> String {
    let bom = if format.bom { " with BOM" } else { "" };
    if format.encoding == UTF_8 {
        format!("UTF-8{bom}")
    } else if format.encoding == UTF_16LE {
        format!("UTF-16 LE{bom}")
    } else if format.encoding == UTF_16BE {
        format!("UTF-16 BE{bom}")
    } else if format.encoding == WINDOWS_1252 {
        format!("Western (Windows 1252){bom}")
    } else {
        format!("{}{bom}", format.encoding.name())
    }
}

/// Parses an encoding label: a menu label, or any WHATWG label (`utf-8`,
/// `windows-1252`, `shift_jis`, …). The flag says whether a BOM is written.
pub fn parse_encoding(label: &str) -> Option<(&'static Encoding, bool)> {
    let label = label.trim();
    let (name, bom) = match label.strip_suffix(" with BOM") {
        Some(n) => (n.trim(), true),
        None => (label, false),
    };
    let enc = match name.to_ascii_lowercase().as_str() {
        "utf-16 le" | "utf-16le" => UTF_16LE,
        "utf-16 be" | "utf-16be" => UTF_16BE,
        "western (windows 1252)" => WINDOWS_1252,
        _ => Encoding::for_label(name.as_bytes())?,
    };
    Some((enc, bom))
}

/// The menu name of a line ending.
pub fn line_ending_label(le: LineEnding) -> &'static str {
    match le {
        LineEnding::Unix => "Unix",
        LineEnding::Windows => "Windows",
        LineEnding::Mac => "Mac OS 9",
    }
}

/// Parses the `type` argument of `set_line_endings` (`unix`, `windows`,
/// `cr`; the menu captions work too).
pub fn parse_line_ending(s: &str) -> Option<LineEnding> {
    match s.trim().to_ascii_lowercase().as_str() {
        "unix" | "lf" => Some(LineEnding::Unix),
        "windows" | "crlf" => Some(LineEnding::Windows),
        "cr" | "mac" | "mac os 9" | "macos9" => Some(LineEnding::Mac),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_round_trip() {
        for label in ENCODING_LABELS {
            let (enc, bom) = parse_encoding(label).unwrap();
            let f = FileFormat {
                encoding: enc,
                bom,
                line_ending: LineEnding::Unix,
            };
            assert_eq!(&encoding_label(&f), label);
        }
    }

    #[test]
    fn whatwg_labels_and_unknowns() {
        assert_eq!(parse_encoding("windows-1252"), Some((WINDOWS_1252, false)));
        assert_eq!(parse_encoding("utf8"), Some((UTF_8, false)));
        assert_eq!(parse_encoding("nonsense"), None);
    }

    #[test]
    fn line_endings() {
        assert_eq!(parse_line_ending("windows"), Some(LineEnding::Windows));
        assert_eq!(parse_line_ending("CR"), Some(LineEnding::Mac));
        assert_eq!(parse_line_ending("Unix"), Some(LineEnding::Unix));
        assert_eq!(parse_line_ending("x"), None);
        assert_eq!(line_ending_label(LineEnding::Mac), "Mac OS 9");
    }
}
