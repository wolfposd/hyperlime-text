//! Loading the pictures of `<img src="...">`.
//!
//! Two kinds of `src` are understood:
//! - `res://Packages/...`: the bytes come from the embedder's resource
//!   loader ([`set_resource_loader`]), typically the package set;
//! - `data:image/png;base64,...`: decoded in place.
//!
//! Only PNG is decoded (the `png` crate is already in the tree for icons and
//! theme textures); other formats (jpeg, gif, svg) are left out and render
//! nothing. Decoded images are kept in a small per-thread cache keyed by
//! `src`, so re-rendering a document does not decode again, and the
//! renderer's texture cache is keyed by the pixels ([`hl_ui::Image::key`]).

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;
use std::sync::Arc;

use hl_ui::Image;

/// A resource loader: `Packages/Name/file.png` (the part after `res://`) to
/// the file's bytes.
pub type ResourceLoader = Rc<dyn Fn(&str) -> Option<Vec<u8>>>;

/// Largest image edge accepted, in pixels.
const MAX_EDGE: u32 = 8192;
/// Decoded images kept in the cache before it is flushed.
const CACHE_LIMIT: usize = 64;

thread_local! {
    static LOADER: RefCell<Option<ResourceLoader>> = const { RefCell::new(None) };
    static CACHE: RefCell<HashMap<String, (Arc<Image>, f32)>> = RefCell::new(HashMap::new());
}

/// Installs the loader for `res://` sources on this thread (`None` removes
/// it) and drops the decoded-image cache, so changed files are re-read.
pub fn set_resource_loader(loader: Option<ResourceLoader>) {
    LOADER.with(|l| *l.borrow_mut() = loader);
    CACHE.with(|c| c.borrow_mut().clear());
}

/// Loads the image named by `src`: the pixels and the number of image pixels
/// per CSS px (`0.5` for a `@2x` file name, else `1`). `None` for unknown
/// schemes, missing files and undecodable data.
pub fn load(src: &str) -> Option<(Arc<Image>, f32)> {
    let src = src.trim();
    // Data URIs can be large; key them by hash.
    let key = if src.starts_with("data:") {
        let mut h = DefaultHasher::new();
        src.hash(&mut h);
        format!("data:{:x}", h.finish())
    } else {
        src.to_owned()
    };
    if let Some(hit) = CACHE.with(|c| c.borrow().get(&key).cloned()) {
        return Some(hit);
    }
    let (bytes, density) = if let Some(path) = src.strip_prefix("res://") {
        let loader = LOADER.with(|l| l.borrow().clone())?;
        (loader(path)?, density_of(path))
    } else {
        (decode_data_uri(src.strip_prefix("data:")?)?, 1.0)
    };
    let image = Arc::new(decode_png(&bytes)?);
    CACHE.with(|c| {
        let mut c = c.borrow_mut();
        if c.len() >= CACHE_LIMIT {
            c.clear();
        }
        c.insert(key, (image.clone(), density));
    });
    Some((image, density))
}

/// `0.5` for `name@2x.ext`, a third for `@3x`, else `1`.
fn density_of(path: &str) -> f32 {
    let stem = path.rsplit('/').next().unwrap_or(path);
    let stem = stem.rsplit_once('.').map_or(stem, |(s, _)| s);
    if stem.ends_with("@2x") {
        0.5
    } else if stem.ends_with("@3x") {
        1.0 / 3.0
    } else {
        1.0
    }
}

/// The payload of a `data:` URI (after the `data:`): only `;base64` payloads
/// of `image/png` (or a missing media type) are accepted.
fn decode_data_uri(rest: &str) -> Option<Vec<u8>> {
    let (meta, payload) = rest.split_once(',')?;
    let mut parts = meta.split(';').map(str::trim);
    let mime = parts.next().unwrap_or("");
    if !(mime.is_empty() || mime.eq_ignore_ascii_case("image/png")) {
        return None;
    }
    if !parts.any(|p| p.eq_ignore_ascii_case("base64")) {
        return None;
    }
    base64_decode(payload)
}

/// Standard base64 (RFC 4648) with optional padding; ASCII whitespace is
/// skipped. `None` on any other character.
pub fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => break,
            b' ' | b'\t' | b'\r' | b'\n' => continue,
            _ => return None,
        };
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

/// Decodes a PNG (any colour type and depth) into straight RGBA8.
pub fn decode_png(bytes: &[u8]) -> Option<Image> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().ok()?;
    let info = reader.info();
    if info.width == 0 || info.height == 0 || info.width > MAX_EDGE || info.height > MAX_EDGE {
        return None;
    }
    let mut buf = vec![0; reader.output_buffer_size()?];
    let frame = reader.next_frame(&mut buf).ok()?;
    let data = &buf[..frame.buffer_size()];
    let rgba: Vec<u8> = match frame.color_type {
        png::ColorType::Rgba => data.to_vec(),
        png::ColorType::Rgb => data
            .as_chunks::<3>()
            .0
            .iter()
            .flat_map(|p| [p[0], p[1], p[2], 255])
            .collect(),
        png::ColorType::GrayscaleAlpha => data
            .as_chunks::<2>()
            .0
            .iter()
            .flat_map(|p| [p[0], p[0], p[0], p[1]])
            .collect(),
        png::ColorType::Grayscale => data.iter().flat_map(|&g| [g, g, g, 255]).collect(),
        png::ColorType::Indexed => return None,
    };
    Image::new(frame.width, frame.height, rgba)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A `w` x `h` RGBA PNG filled with `px`.
    pub fn png_bytes(w: u32, h: u32, px: [u8; 4]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut enc = png::Encoder::new(&mut out, w, h);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc.write_header().unwrap();
        let data: Vec<u8> = px
            .iter()
            .copied()
            .cycle()
            .take((w * h * 4) as usize)
            .collect();
        writer.write_image_data(&data).unwrap();
        writer.finish().unwrap();
        out
    }

    pub fn base64_encode(bytes: &[u8]) -> String {
        const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut s = String::new();
        for c in bytes.chunks(3) {
            let n = (u32::from(c[0]) << 16)
                | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
                | u32::from(*c.get(2).unwrap_or(&0));
            for i in 0..4 {
                if i <= c.len() {
                    s.push(T[((n >> (18 - 6 * i)) & 63) as usize] as char);
                } else {
                    s.push('=');
                }
            }
        }
        s
    }

    pub fn data_uri(w: u32, h: u32, px: [u8; 4]) -> String {
        format!(
            "data:image/png;base64,{}",
            base64_encode(&png_bytes(w, h, px))
        )
    }

    #[test]
    fn base64_roundtrip_and_errors() {
        for n in 0..9u8 {
            let v: Vec<u8> = (0..n).map(|i| i.wrapping_mul(37)).collect();
            assert_eq!(base64_decode(&base64_encode(&v)).unwrap(), v);
        }
        assert_eq!(base64_decode("aGk=\n").unwrap(), b"hi");
        assert_eq!(base64_decode("aGk").unwrap(), b"hi");
        assert!(base64_decode("a*b").is_none());
    }

    #[test]
    fn png_decodes_to_rgba() {
        let img = decode_png(&png_bytes(3, 2, [10, 20, 30, 40])).unwrap();
        assert_eq!((img.width, img.height), (3, 2));
        assert_eq!(&img.rgba[..4], &[10, 20, 30, 40]);
        assert!(decode_png(b"not a png").is_none());
    }

    #[test]
    fn data_uri_loads_and_is_cached() {
        let uri = data_uri(4, 4, [255, 0, 0, 255]);
        let (a, d) = load(&uri).unwrap();
        assert_eq!((a.width, d), (4, 1.0));
        let (b, _) = load(&uri).unwrap();
        assert!(Arc::ptr_eq(&a, &b), "second load is a cache hit");
        assert!(load("data:text/plain;base64,aGk=").is_none());
        assert!(load("data:image/png,rawbytes").is_none());
        assert!(load("http://example.com/a.png").is_none());
    }

    #[test]
    fn res_sources_use_the_loader_and_density() {
        let png = png_bytes(8, 8, [0, 0, 0, 255]);
        set_resource_loader(Some(Rc::new(move |p| {
            (p == "Packages/X/a@2x.png").then(|| png.clone())
        })));
        let (img, d) = load("res://Packages/X/a@2x.png").unwrap();
        assert_eq!((img.width, d), (8, 0.5));
        assert!(load("res://Packages/X/missing.png").is_none());
        set_resource_loader(None);
        assert!(load("res://Packages/X/a@2x.png").is_none(), "cache cleared");
    }
}
