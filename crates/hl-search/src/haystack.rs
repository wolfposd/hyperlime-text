use hl_buffer::Buffer;
use hl_text::Point;

const STRIDE: usize = 128;

/// Contiguous text with fast char-offset <-> byte-offset conversion.
///
/// Building one from a [`Buffer`] copies the text once (a memcpy of the rope
/// chunks). For incremental find, keep a [`TextCache`] so the copy is redone
/// only when the buffer's `change_count` changes.
#[derive(Clone, Debug, Default)]
pub struct Haystack {
    text: String,
    chars: usize,
    ascii: bool,
    /// Byte offset of char `i * STRIDE` (empty for ASCII text).
    checkpoints: Vec<usize>,
}

impl Haystack {
    /// Build from a string (taken as-is; no newline normalisation).
    pub fn from_text(text: impl Into<String>) -> Self {
        let text: String = text.into();
        let ascii = text.is_ascii();
        let mut checkpoints = Vec::new();
        let chars = if ascii {
            text.len()
        } else {
            let mut n = 0;
            for (b, _) in text.char_indices() {
                if n % STRIDE == 0 {
                    checkpoints.push(b);
                }
                n += 1;
            }
            n
        };
        Haystack {
            text,
            chars,
            ascii,
            checkpoints,
        }
    }

    /// Copy the whole buffer text.
    pub fn from_buffer(buf: &Buffer) -> Self {
        let mut s = String::with_capacity(buf.len());
        for c in buf.chunks() {
            s.push_str(c);
        }
        Self::from_text(s)
    }

    /// The text.
    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// Length in chars.
    pub fn len_chars(&self) -> usize {
        self.chars
    }

    /// Byte offset of char offset `pt` (clamped to the end).
    pub fn char_to_byte(&self, pt: Point) -> usize {
        if pt >= self.chars {
            return self.text.len();
        }
        if self.ascii {
            return pt;
        }
        let cp = self.checkpoints[pt / STRIDE];
        let skip = pt % STRIDE;
        if skip == 0 {
            return cp;
        }
        cp + self.text[cp..]
            .char_indices()
            .nth(skip)
            .map_or(self.text.len() - cp, |(b, _)| b)
    }

    /// Char offset of byte offset `byte`, which must be on a char boundary
    /// (clamped to the end).
    pub fn byte_to_char(&self, byte: usize) -> Point {
        if byte >= self.text.len() {
            return self.chars;
        }
        if self.ascii {
            return byte;
        }
        let i = self.checkpoints.partition_point(|&c| c <= byte) - 1;
        i * STRIDE + self.text[self.checkpoints[i]..byte].chars().count()
    }
}

/// A one-slot cache of a buffer's [`Haystack`], keyed by
/// [`Buffer::change_count`] and length. Use one cache **per buffer**.
///
/// Trade-off: the cache costs one extra copy of the text per buffer while it
/// lives, but makes every keystroke of incremental find O(search) instead of
/// O(copy + search).
#[derive(Clone, Debug, Default)]
pub struct TextCache {
    key: Option<(u64, usize)>,
    hay: Haystack,
}

impl TextCache {
    /// An empty cache.
    pub fn new() -> Self {
        Self::default()
    }

    /// The haystack for `buf`, rebuilt only if the buffer changed.
    pub fn get(&mut self, buf: &Buffer) -> &Haystack {
        let key = (buf.change_count(), buf.len());
        if self.key != Some(key) {
            self.hay = Haystack::from_buffer(buf);
            self.key = Some(key);
        }
        &self.hay
    }
}
