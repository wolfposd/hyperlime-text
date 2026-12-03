//! Loading the pictures of `<img src="...">`.
//!
//! Two kinds of `src` are understood:
//! - `res://Packages/...`: the bytes come from the embedder's resource
//!   loader ([`set_resource_loader`]), typically the package set;
//! - `data:image/...;base64,...`: decoded in place.
//!
//! The format is sniffed from the bytes themselves (magic numbers for PNG,
//! JPEG and GIF; a `<svg` tag in the leading markup for SVG), not from the
//! file name or the data-URI media type. PNG, JPEG and the first frame of a
//! GIF decode to pixels; an SVG is parsed into a [`SvgImage`] and rasterised
//! by the layout at the size it needs, at the display scale. Undecodable
//! data renders nothing. Decoded images are kept in a small per-thread
//! cache keyed by `src`, so re-rendering a document does not decode again,
//! and the renderer's texture cache is keyed by the pixels
//! ([`hl_ui::Image::key`]).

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
    static CACHE: RefCell<HashMap<String, (ImageSource, f32)>> = RefCell::new(HashMap::new());
}

/// Installs the loader for `res://` sources on this thread (`None` removes
/// it) and drops the decoded-image cache, so changed files are re-read.
pub fn set_resource_loader(loader: Option<ResourceLoader>) {
    LOADER.with(|l| *l.borrow_mut() = loader);
    CACHE.with(|c| c.borrow_mut().clear());
}

/// What the bytes of an image source decoded to.
#[derive(Clone, Debug)]
pub enum ImageSource {
    /// Decoded pixels (PNG, JPEG, the first frame of a GIF).
    Pixels(Arc<Image>),
    /// A parsed SVG, rasterised later at the size the layout gives it (see
    /// [`SvgImage::rasterize`]).
    Svg(Arc<SvgImage>),
}

impl ImageSource {
    /// The intrinsic size in image pixels (an SVG's `width`/`height` or
    /// `viewBox`; always at least 1 px).
    pub fn intrinsic_size(&self) -> (f32, f32) {
        match self {
            ImageSource::Pixels(p) => (p.width as f32, p.height as f32),
            ImageSource::Svg(s) => s.size(),
        }
    }

    /// The decoded pixels, when the source is not an SVG.
    pub fn pixels(&self) -> Option<&Arc<Image>> {
        match self {
            ImageSource::Pixels(p) => Some(p),
            ImageSource::Svg(_) => None,
        }
    }
}

/// A parsed SVG document: kept whole and rasterised at whatever size the
/// layout needs, at the display scale. Text elements are not rendered (the
/// `usvg` `text` feature is off to keep the dependency tree small).
#[derive(Clone, Debug)]
pub struct SvgImage {
    tree: usvg::Tree,
    size: (f32, f32),
}

impl SvgImage {
    /// Parses `bytes` as SVG; `None` when they are not a usable SVG.
    pub fn new(bytes: &[u8]) -> Option<SvgImage> {
        let tree = usvg::Tree::from_data(bytes, &usvg::Options::default()).ok()?;
        let size = tree.size();
        let (w, h) = (size.width(), size.height());
        if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
            return None;
        }
        Some(SvgImage { tree, size: (w, h) })
    }

    /// The intrinsic size in px: the SVG's `width`/`height`, else its
    /// `viewBox`, else usvg's default size.
    pub fn size(&self) -> (f32, f32) {
        self.size
    }

    /// Rasterises the document into `width` x `height` pixels (rounded,
    /// clamped to `[1, MAX_EDGE]`) as straight (non-premultiplied) RGBA8.
    pub fn rasterize(&self, width: f32, height: f32) -> Option<Image> {
        let w = edge_px(width);
        let h = edge_px(height);
        let mut pixmap = tiny_skia::Pixmap::new(w, h)?;
        let (sw, sh) = self.size;
        let transform = tiny_skia::Transform::from_scale(w as f32 / sw, h as f32 / sh);
        resvg::render(&self.tree, transform, &mut pixmap.as_mut());
        Image::new(w, h, unpremultiply(pixmap.data()))
    }
}

/// Rounds a layout length to a pixel edge in `[1, MAX_EDGE]`.
fn edge_px(v: f32) -> u32 {
    if !v.is_finite() {
        return 1;
    }
    (v.round() as i64).clamp(1, MAX_EDGE as i64) as u32
}

/// Converts tiny-skia's premultiplied RGBA8 to straight alpha.
fn unpremultiply(premul: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(premul.len());
    for p in premul.as_chunks::<4>().0 {
        let a = u32::from(p[3]);
        if a == 0 {
            out.extend_from_slice(&[0, 0, 0, 0]);
        } else if a == 255 {
            out.extend_from_slice(p);
        } else {
            for &c in &p[..3] {
                out.push(((u32::from(c) * 255 + a / 2) / a).min(255) as u8);
            }
            out.push(p[3]);
        }
    }
    out
}

/// Loads the image named by `src`: its source and the number of image pixels
/// per CSS px (`0.5` for a `@2x` file name, else `1`). `None` for unknown
/// schemes, missing files and undecodable data.
pub fn load(src: &str) -> Option<(ImageSource, f32)> {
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
    let source = decode(&bytes)?;
    CACHE.with(|c| {
        let mut c = c.borrow_mut();
        if c.len() >= CACHE_LIMIT {
            c.clear();
        }
        c.insert(key, (source.clone(), density));
    });
    Some((source, density))
}

/// The image formats recognised in `bytes`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Format {
    Png,
    Jpeg,
    Gif,
    Svg,
}

/// Sniffs the format of `bytes`: magic numbers for the raster formats; for
/// SVG, a `<svg` tag within the first KiB of markup (after any BOM,
/// whitespace, XML declaration or comments).
fn sniff(bytes: &[u8]) -> Option<Format> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        Some(Format::Png)
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some(Format::Jpeg)
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some(Format::Gif)
    } else {
        let head = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
        let head = trim_start_ascii(head);
        if head.first() == Some(&b'<') {
            let window = &head[..head.len().min(1024)];
            if window.to_ascii_lowercase().windows(4).any(|w| w == b"<svg") {
                return Some(Format::Svg);
            }
        }
        None
    }
}

/// `bytes` without leading ASCII whitespace.
fn trim_start_ascii(mut bytes: &[u8]) -> &[u8] {
    while let [first, rest @ ..] = bytes {
        if first.is_ascii_whitespace() {
            bytes = rest;
        } else {
            break;
        }
    }
    bytes
}

/// Decodes the bytes of an image file (PNG, JPEG, GIF or SVG, sniffed from
/// the content) into an image source; `None` when they are none of those
/// or do not decode. Not cached.
pub fn decode_bytes(bytes: &[u8]) -> Option<ImageSource> {
    decode(bytes)
}

/// Decodes `bytes` into an image source, sniffing the format.
fn decode(bytes: &[u8]) -> Option<ImageSource> {
    match sniff(bytes)? {
        Format::Png => decode_png(bytes).map(|i| ImageSource::Pixels(Arc::new(i))),
        Format::Jpeg => decode_jpeg(bytes).map(|i| ImageSource::Pixels(Arc::new(i))),
        Format::Gif => decode_gif(bytes).map(|i| ImageSource::Pixels(Arc::new(i))),
        Format::Svg => SvgImage::new(bytes).map(|s| ImageSource::Svg(Arc::new(s))),
    }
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
/// with an `image/*` (or missing) media type are accepted. The format is
/// sniffed from the decoded bytes, so the media type need not name it.
fn decode_data_uri(rest: &str) -> Option<Vec<u8>> {
    let (meta, payload) = rest.split_once(',')?;
    let mut parts = meta.split(';').map(str::trim);
    let mime = parts.next().unwrap_or("");
    let is_image = mime.is_empty()
        || mime
            .get(..6)
            .is_some_and(|p| p.eq_ignore_ascii_case("image/"));
    if !is_image {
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

/// Decodes a JPEG (RGB or grayscale) into straight RGBA8.
pub fn decode_jpeg(bytes: &[u8]) -> Option<Image> {
    let mut decoder = jpeg_decoder::Decoder::new(std::io::Cursor::new(bytes));
    decoder.read_info().ok()?;
    let info = decoder.info()?;
    let (w, h) = (u32::from(info.width), u32::from(info.height));
    if w == 0 || h == 0 || w > MAX_EDGE || h > MAX_EDGE {
        return None;
    }
    let data = decoder.decode().ok()?;
    let rgba: Vec<u8> = match info.pixel_format {
        jpeg_decoder::PixelFormat::RGB24 => data
            .as_chunks::<3>()
            .0
            .iter()
            .flat_map(|p| [p[0], p[1], p[2], 255])
            .collect(),
        jpeg_decoder::PixelFormat::L8 => data.iter().flat_map(|&g| [g, g, g, 255]).collect(),
        // 16-bit luminance is big-endian; keep the high byte.
        jpeg_decoder::PixelFormat::L16 => data
            .as_chunks::<2>()
            .0
            .iter()
            .map(|p| p[0])
            .flat_map(|g| [g, g, g, 255])
            .collect(),
        // Adobe CMYK JPEGs store inverted ink: r = raw_c * raw_k / 255.
        jpeg_decoder::PixelFormat::CMYK32 => data
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|p| {
                let conv = |c: u8, k: u8| ((u32::from(c) * u32::from(k)) / 255) as u8;
                [conv(p[0], p[3]), conv(p[1], p[3]), conv(p[2], p[3]), 255]
            })
            .collect(),
    };
    Image::new(w, h, rgba)
}

/// Decodes the first frame of a GIF, composited onto the logical screen at
/// the frame's offset, into straight RGBA8.
pub fn decode_gif(bytes: &[u8]) -> Option<Image> {
    let mut options = gif::DecodeOptions::new();
    options.set_color_output(gif::ColorOutput::RGBA);
    let mut reader = options.read_info(std::io::Cursor::new(bytes)).ok()?;
    let (sw, sh) = (u32::from(reader.width()), u32::from(reader.height()));
    if sw == 0 || sh == 0 || sw > MAX_EDGE || sh > MAX_EDGE {
        return None;
    }
    let frame = reader.next_frame_info().ok()??;
    let (left, top, fw, fh) = (
        u32::from(frame.left),
        u32::from(frame.top),
        u32::from(frame.width),
        u32::from(frame.height),
    );
    let mut buf = vec![0u8; reader.buffer_size()];
    reader.fill_buffer(&mut buf).ok()?;
    // A frame can be smaller than the screen and sit at an offset; the rest
    // of the canvas stays transparent.
    let x0 = left.min(sw);
    let y0 = top.min(sh);
    let cols = fw.min(sw - x0);
    let rows = fh.min(sh - y0);
    let mut rgba = vec![0u8; (sw * sh * 4) as usize];
    for row in 0..rows {
        let dst = ((y0 + row) * sw + x0) as usize * 4;
        let src = (row * fw) as usize * 4;
        let n = cols as usize * 4;
        rgba[dst..dst + n].copy_from_slice(&buf[src..src + n]);
    }
    Image::new(sw, sh, rgba)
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

    /// A 5x4 red JPEG (generated locally for this test, not downloaded).
    const TINY_JPEG_B64: &str = "/9j/4AAQSkZJRgABAgAAAQABAAD//gAQTGF2YzYzLjI0LjEwMAD/2wBDAAgEBAQEBAUFBQUFBQYGBgYGBgYGBgYGBgYHBwcICAgHBwcGBgcHCAgICAkJCQgICAgJCQoKCgwMCwsODg4RERT/xABMAAEBAAAAAAAAAAAAAAAAAAAABgEBAQAAAAAAAAAAAAAAAAAABgcQAQAAAAAAAAAAAAAAAAAAAAARAQAAAAAAAAAAAAAAAAAAAAD/wAARCAAEAAUDASIAAhEAAxEA/9oADAMBAAIRAxEAPwCLAE1/f//Z";

    /// A 6x3 two-frame GIF whose first frame is solid green (generated
    /// locally for this test, not downloaded).
    const TINY_GIF_B64: &str = "R0lGODlhBgADAIAAAAAAAAD/ACH5BAAKAAAALAAAAAAGAAMAAAIEjI95BQAh+QQACgAAACwAAAAABgADAAACBISPeQUAOw==";

    /// A 10x6 SVG: an opaque red left half and a half-transparent blue right
    /// half.
    pub(crate) const TINY_SVG: &str = "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"10\" height=\"6\" viewBox=\"0 0 10 6\"><rect width=\"5\" height=\"6\" fill=\"#ff0000\"/><rect x=\"5\" width=\"5\" height=\"6\" fill=\"#0000ff\" fill-opacity=\"0.5\"/></svg>";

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
    fn jpeg_decodes_to_rgba() {
        let img = decode_jpeg(&base64_decode(TINY_JPEG_B64).unwrap()).unwrap();
        assert_eq!((img.width, img.height), (5, 4));
        // Lossy, but a solid red 5x4 stays red.
        let px = &img.rgba[..4];
        assert!(
            px[0] > 200 && px[1] < 60 && px[2] < 60 && px[3] == 255,
            "{px:?}"
        );
        assert!(decode_jpeg(b"not a jpeg").is_none());
        assert!(decode_jpeg(&png_bytes(2, 2, [0, 0, 0, 255])).is_none());
    }

    #[test]
    fn gif_decodes_first_frame_only() {
        let img = decode_gif(&base64_decode(TINY_GIF_B64).unwrap()).unwrap();
        assert_eq!((img.width, img.height), (6, 3));
        // The second frame is black; the first (green) must win.
        assert_eq!(&img.rgba[..4], &[0, 255, 0, 255]);
        assert!(decode_gif(b"GIF89a but broken").is_none());
    }

    #[test]
    fn svg_parses_and_rasterizes_at_the_requested_size() {
        let svg = SvgImage::new(TINY_SVG.as_bytes()).unwrap();
        assert_eq!(svg.size(), (10.0, 6.0));
        let img = svg.rasterize(20.0, 12.0).unwrap();
        assert_eq!((img.width, img.height), (20, 12));
        // Left half red, right half half-transparent blue (straight alpha:
        // premultiplied b == a un-premultiplies back to full blue).
        assert_eq!(&img.rgba[..4], &[255, 0, 0, 255]);
        let right = &img.rgba[img.rgba.len() - 4..];
        assert!(
            (100..160).contains(&right[3]) && right[2] > 150 && right[0] < 100,
            "half-transparent blue, straight alpha: {right:?}"
        );
        // Scaling down keeps the geometry proportional.
        let small = svg.rasterize(5.0, 3.0).unwrap();
        assert_eq!((small.width, small.height), (5, 3));
        assert_eq!(&small.rgba[..4], &[255, 0, 0, 255]);
        assert!(SvgImage::new(b"<svg").is_none());
        assert!(SvgImage::new(b"<html></html>").is_none());
        // Out-of-range sizes are clamped, not fatal.
        let big = svg.rasterize(100_000.0, 0.0).unwrap();
        assert_eq!((big.width, big.height), (MAX_EDGE, 1));
    }

    #[test]
    fn sniff_detects_the_format_from_content() {
        assert_eq!(sniff(&png_bytes(1, 1, [0, 0, 0, 255])), Some(Format::Png));
        assert_eq!(
            sniff(&base64_decode(TINY_JPEG_B64).unwrap()),
            Some(Format::Jpeg)
        );
        assert_eq!(
            sniff(&base64_decode(TINY_GIF_B64).unwrap()),
            Some(Format::Gif)
        );
        assert_eq!(sniff(TINY_SVG.as_bytes()), Some(Format::Svg));
        // Leading XML declaration, comment, whitespace and BOM still sniff.
        let with_prolog = format!(
            "\u{feff}  <?xml version=\"1.0\"?>\n<!-- a -->\n{}",
            TINY_SVG
        );
        assert_eq!(sniff(with_prolog.as_bytes()), Some(Format::Svg));
        // SVG markup further than 1 KiB in is not sniffed as SVG.
        let far = format!("<div>{}</div>", "x".repeat(2048));
        assert_eq!(sniff(far.as_bytes()), None);
        assert_eq!(sniff(b""), None);
        assert_eq!(sniff(b"just some text"), None);
        assert_eq!(sniff(b"GIF87a"), Some(Format::Gif));
    }

    #[test]
    fn data_uri_loads_and_is_cached() {
        let uri = data_uri(4, 4, [255, 0, 0, 255]);
        let (a, d) = load(&uri).unwrap();
        assert_eq!((a.pixels().unwrap().width, d), (4, 1.0));
        let (b, _) = load(&uri).unwrap();
        assert!(
            Arc::ptr_eq(a.pixels().unwrap(), b.pixels().unwrap()),
            "second load is a cache hit"
        );
        assert!(load("data:text/plain;base64,aGk=").is_none());
        assert!(load("data:image/png,rawbytes").is_none());
        assert!(load("http://example.com/a.png").is_none());
    }

    #[test]
    fn data_uris_of_every_format_load_by_content() {
        // The media type is not trusted: jpeg bytes under an image/png URI
        // still decode as JPEG.
        let uri = format!("data:image/png;base64,{TINY_JPEG_B64}");
        let (src, _) = load(&uri).unwrap();
        let (w, h) = src.intrinsic_size();
        assert_eq!((w, h), (5.0, 4.0), "sniffed as JPEG, not PNG");
        assert!(src.pixels().is_some());
        let uri = format!("data:image/jpeg;base64,{TINY_GIF_B64}");
        let (src, _) = load(&uri).unwrap();
        assert_eq!(src.intrinsic_size(), (6.0, 3.0), "sniffed as GIF");
        let uri = format!(
            "data:image/svg+xml;base64,{}",
            base64_encode(TINY_SVG.as_bytes())
        );
        let (src, _) = load(&uri).unwrap();
        assert!(matches!(src, ImageSource::Svg(_)));
        assert_eq!(src.intrinsic_size(), (10.0, 6.0));
        // A non-image media type is still refused.
        assert!(load("data:application/pdf;base64,aGk=").is_none());
    }

    #[test]
    fn res_sources_use_the_loader_and_density() {
        let png = png_bytes(8, 8, [0, 0, 0, 255]);
        let gif = base64_decode(TINY_GIF_B64).unwrap();
        let svg = TINY_SVG.as_bytes().to_vec();
        set_resource_loader(Some(Rc::new(move |p| {
            if p == "Packages/X/a@2x.png" {
                Some(png.clone())
            } else if p == "Packages/X/b.gif" {
                Some(gif.clone())
            } else if p == "Packages/X/c.svg" {
                Some(svg.clone())
            } else {
                None
            }
        })));
        let (img, d) = load("res://Packages/X/a@2x.png").unwrap();
        assert_eq!((img.pixels().unwrap().width, d), (8, 0.5));
        let (img, d) = load("res://Packages/X/b.gif").unwrap();
        assert_eq!((img.pixels().unwrap().width, d), (6, 1.0));
        let (img, d) = load("res://Packages/X/c.svg").unwrap();
        assert!(matches!(img, ImageSource::Svg(_)));
        assert_eq!(d, 1.0);
        // The extension does not decide the format: a .png that holds SVG.
        let svg_as_png = TINY_SVG.as_bytes().to_vec();
        set_resource_loader(Some(Rc::new(move |p| {
            (p == "Packages/X/d.png").then(|| svg_as_png.clone())
        })));
        let (img, _) = load("res://Packages/X/d.png").unwrap();
        assert!(matches!(img, ImageSource::Svg(_)), "sniffed by content");
        assert!(load("res://Packages/X/missing.png").is_none());
        set_resource_loader(None);
        assert!(load("res://Packages/X/a@2x.png").is_none(), "cache cleared");
    }
}
