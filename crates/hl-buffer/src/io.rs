//! Loading and saving: encoding detection and line-ending conversion.
//!
//! [`load_bytes`] decodes raw file bytes into a [`Buffer`] (always `\n`
//! internally) and reports the [`FileFormat`] needed to write the file back
//! the way it was found with [`save_bytes`].

use std::borrow::Cow;
use std::path::Path;

use encoding_rs::{Encoding, UTF_8, UTF_16BE, UTF_16LE, WINDOWS_1252};

use crate::{Buffer, normalize_newlines};

/// A file's line-ending convention.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LineEnding {
    /// `\n`
    #[default]
    Unix,
    /// `\r\n`
    Windows,
    /// `\r` (classic Mac)
    Mac,
}

impl LineEnding {
    /// The line terminator as a string.
    pub fn as_str(self) -> &'static str {
        match self {
            LineEnding::Unix => "\n",
            LineEnding::Windows => "\r\n",
            LineEnding::Mac => "\r",
        }
    }

    /// Detect from the first line break in `text`; [`LineEnding::Unix`] if none.
    pub fn detect(text: &str) -> LineEnding {
        let bytes = text.as_bytes();
        match bytes.iter().position(|&b| b == b'\n' || b == b'\r') {
            None => LineEnding::Unix,
            Some(i) if bytes[i] == b'\n' => LineEnding::Unix,
            Some(i) if bytes.get(i + 1) == Some(&b'\n') => LineEnding::Windows,
            Some(_) => LineEnding::Mac,
        }
    }
}

/// How a file was encoded on disk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileFormat {
    /// The character encoding.
    pub encoding: &'static Encoding,
    /// Whether the file started with a byte-order mark (rewritten on save).
    pub bom: bool,
    /// The line-ending convention.
    pub line_ending: LineEnding,
}

impl Default for FileFormat {
    fn default() -> Self {
        FileFormat {
            encoding: UTF_8,
            bom: false,
            line_ending: LineEnding::Unix,
        }
    }
}

/// The default fallback for bytes that are not valid UTF-8.
pub fn default_fallback() -> &'static Encoding {
    WINDOWS_1252
}

/// Decode `bytes` into a buffer.
///
/// A UTF-8 or UTF-16 BOM selects that encoding. Otherwise valid UTF-8 is
/// used, and anything else is decoded with `fallback` (pass
/// [`default_fallback`] for windows-1252). Malformed sequences in UTF-16 or
/// the fallback become U+FFFD. Line endings are detected from the first line
/// break and normalised to `\n`.
pub fn load_bytes(bytes: &[u8], fallback: &'static Encoding) -> (Buffer, FileFormat) {
    let (encoding, bom, body) = match Encoding::for_bom(bytes) {
        Some((enc, n)) => (enc, true, &bytes[n..]),
        None if std::str::from_utf8(bytes).is_ok() => (UTF_8, false, bytes),
        None => (fallback, false, bytes),
    };
    let text: Cow<str> = encoding.decode_without_bom_handling(body).0;
    let line_ending = LineEnding::detect(&text);
    let buffer = Buffer::from_str(&text);
    (
        buffer,
        FileFormat {
            encoding,
            bom,
            line_ending,
        },
    )
}

/// Read `path` and decode it with [`load_bytes`].
pub fn load_file(
    path: impl AsRef<Path>,
    fallback: &'static Encoding,
) -> std::io::Result<(Buffer, FileFormat)> {
    Ok(load_bytes(&std::fs::read(path)?, fallback))
}

/// Encode the buffer for writing: line endings converted, BOM restored.
///
/// Characters the target encoding cannot represent are written as HTML numeric
/// character references (`&#NNN;`), which is what `encoding_rs` does.
pub fn save_bytes(buffer: &Buffer, format: &FileFormat) -> Vec<u8> {
    let mut text = String::with_capacity(buffer.len());
    for chunk in buffer.chunks() {
        text.push_str(chunk);
    }
    if format.line_ending != LineEnding::Unix {
        text = text.replace('\n', format.line_ending.as_str());
    }
    let mut out = Vec::new();
    let enc = format.encoding;
    if enc == UTF_16LE || enc == UTF_16BE {
        let le = enc == UTF_16LE;
        let unit = |u: u16| if le { u.to_le_bytes() } else { u.to_be_bytes() };
        if format.bom {
            out.extend_from_slice(&unit(0xFEFF));
        }
        for u in text.encode_utf16() {
            out.extend_from_slice(&unit(u));
        }
        return out;
    }
    if format.bom && enc == UTF_8 {
        out.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
    }
    out.extend_from_slice(&enc.encode(&text).0);
    out
}

/// Normalise newlines for callers who only have a `&str`; see [`crate::normalize_newlines`].
pub fn normalized(s: &str) -> Cow<'_, str> {
    normalize_newlines(s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use encoding_rs::SHIFT_JIS;

    fn rt(bytes: &[u8]) -> (Buffer, FileFormat) {
        let (b, f) = load_bytes(bytes, default_fallback());
        assert_eq!(save_bytes(&b, &f), bytes, "round trip");
        (b, f)
    }

    #[test]
    fn plain_utf8() {
        let (b, f) = rt("héllo\n".as_bytes());
        assert_eq!(b.text(), "héllo\n");
        assert_eq!(f, FileFormat::default());
    }

    #[test]
    fn empty_file() {
        let (b, f) = rt(b"");
        assert!(b.is_empty());
        assert_eq!(f, FileFormat::default());
    }

    #[test]
    fn line_endings() {
        let (b, f) = rt(b"a\r\nb\r\n");
        assert_eq!(f.line_ending, LineEnding::Windows);
        assert_eq!(b.text(), "a\nb\n");
        let (b, f) = rt(b"a\rb\rc");
        assert_eq!(f.line_ending, LineEnding::Mac);
        assert_eq!(b.text(), "a\nb\nc");
        let (_, f) = rt(b"no breaks");
        assert_eq!(f.line_ending, LineEnding::Unix);
    }

    #[test]
    fn mixed_endings_use_first_and_normalise() {
        let (b, f) = load_bytes(b"a\nb\r\nc\rd", default_fallback());
        assert_eq!(f.line_ending, LineEnding::Unix);
        assert_eq!(b.text(), "a\nb\nc\nd");
        assert_eq!(b.line_count(), 4);
        let (b, f) = load_bytes(b"a\r\nb\nc", default_fallback());
        assert_eq!(f.line_ending, LineEnding::Windows);
        assert_eq!(save_bytes(&b, &f), b"a\r\nb\r\nc");
    }

    #[test]
    fn utf8_bom() {
        let (b, f) = rt(b"\xEF\xBB\xBFhi");
        assert!(f.bom && f.encoding == UTF_8);
        assert_eq!(b.text(), "hi");
    }

    #[test]
    fn utf16_boms() {
        let le = [0xFF, 0xFE, b'h', 0, 0xE9, 0, 0x3D, 0xD8, 0x00, 0xDE]; // "hé😀"
        let (b, f) = rt(&le);
        assert!(f.bom && f.encoding == UTF_16LE);
        assert_eq!(b.text(), "hé😀");
        let be = [0xFE, 0xFF, 0, b'h', 0, 0xE9, 0xD8, 0x3D, 0xDE, 0x00];
        let (b, f) = rt(&be);
        assert!(f.bom && f.encoding == UTF_16BE);
        assert_eq!(b.text(), "hé😀");
    }

    #[test]
    fn utf16_crlf_round_trip() {
        let mut bytes = vec![0xFF, 0xFE];
        for u in "a\r\nb".encode_utf16() {
            bytes.extend_from_slice(&u.to_le_bytes());
        }
        let (b, f) = rt(&bytes);
        assert_eq!(f.line_ending, LineEnding::Windows);
        assert_eq!(b.text(), "a\nb");
    }

    #[test]
    fn invalid_utf8_falls_back() {
        let (b, f) = rt(b"caf\xE9\n");
        assert_eq!(f.encoding, WINDOWS_1252);
        assert!(!f.bom);
        assert_eq!(b.text(), "café\n");
        let sj = [0x93, 0xFA]; // 日 in Shift_JIS
        let (b, f) = load_bytes(&sj, SHIFT_JIS);
        assert_eq!(f.encoding, SHIFT_JIS);
        assert_eq!(b.text(), "日");
        assert_eq!(save_bytes(&b, &f), sj);
    }

    #[test]
    fn truncated_utf8_falls_back() {
        let (_, f) = load_bytes(b"ok \xE6\x97", default_fallback());
        assert_eq!(f.encoding, WINDOWS_1252);
    }

    #[test]
    fn load_file_works() {
        let p = std::env::temp_dir().join(format!("hl-buffer-test-{}.txt", std::process::id()));
        std::fs::write(&p, b"x\r\ny").unwrap();
        let (b, f) = load_file(&p, default_fallback()).unwrap();
        std::fs::remove_file(&p).ok();
        assert_eq!(b.text(), "x\ny");
        assert_eq!(f.line_ending, LineEnding::Windows);
    }
}
