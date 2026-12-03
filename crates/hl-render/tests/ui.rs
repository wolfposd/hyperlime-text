//! Pixel tests for `UiRenderer`. They skip when no GPU adapter is available.

use hl_render::headless::{HeadlessUi, RgbaImage};
use hl_style::Rgba;
use hl_ui::widgets::Container;
use hl_ui::{DisplayList, DrawCmd, Point, Rect, TextMeasure, TextStyle, Ui};

const RED: Rgba = Rgba::rgb(255, 0, 0);
const BLUE: Rgba = Rgba::rgb(0, 0, 255);
const CLEAR: [u8; 4] = [0, 0, 0, 0];

fn head() -> Option<HeadlessUi> {
    let h = HeadlessUi::new();
    if h.is_none() {
        eprintln!("skipping: no GPU adapter");
    }
    h
}

fn rect(list: &mut DisplayList, r: Rect, color: Rgba, radius: f32) {
    list.push(DrawCmd::Rect {
        rect: r,
        color,
        radius,
    });
}

fn white_text(size: f32) -> TextStyle {
    TextStyle {
        color: Rgba::WHITE,
        size_px: size,
        family: None,
        bold: false,
        italic: false,
    }
}

/// Bounding box `(x0, y0, x1, y1)` (exclusive end) of pixels brighter than
/// `threshold` in the red channel, within `within`.
fn ink_bbox(
    img: &RgbaImage,
    within: (u32, u32, u32, u32),
    threshold: u8,
) -> Option<(u32, u32, u32, u32)> {
    let mut bb: Option<(u32, u32, u32, u32)> = None;
    for y in within.1..within.3.min(img.height) {
        for x in within.0..within.2.min(img.width) {
            if img.pixel(x, y)[0] > threshold {
                bb = Some(match bb {
                    None => (x, y, x + 1, y + 1),
                    Some((a, b, c, d)) => (a.min(x), b.min(y), c.max(x + 1), d.max(y + 1)),
                });
            }
        }
    }
    bb
}

#[test]
fn rect_has_its_colour() {
    let Some(mut h) = head() else { return };
    let mut list = DisplayList::default();
    rect(&mut list, Rect::new(10.0, 10.0, 20.0, 20.0), RED, 0.0);
    let img = h.render(&list, (40, 40), Rgba::TRANSPARENT);
    assert_eq!(img.pixel(20, 20), [255, 0, 0, 255]);
    assert_eq!(img.pixel(10, 10), [255, 0, 0, 255]);
    assert_eq!(img.pixel(29, 29), [255, 0, 0, 255]);
    assert_eq!(img.pixel(9, 9), CLEAR);
    assert_eq!(img.pixel(30, 30), CLEAR);
}

#[test]
fn rounded_corner_is_transparent_and_antialiased() {
    let Some(mut h) = head() else { return };
    let mut list = DisplayList::default();
    rect(&mut list, Rect::new(0.0, 0.0, 40.0, 40.0), RED, 12.0);
    let img = h.render(&list, (40, 40), Rgba::TRANSPARENT);
    assert_eq!(img.pixel(0, 0)[3], 0, "very corner must be transparent");
    assert_eq!(img.pixel(39, 39)[3], 0);
    assert_eq!(img.pixel(20, 0), [255, 0, 0, 255], "straight edge is solid");
    assert_eq!(img.pixel(20, 20), [255, 0, 0, 255]);
    // Somewhere along the arc there are partially covered pixels.
    let partial = (0..12)
        .flat_map(|y| (0..12).map(move |x| (x, y)))
        .filter(|&(x, y)| (1..255).contains(&img.pixel(x, y)[3]))
        .count();
    assert!(
        partial >= 4,
        "expected antialiased arc, got {partial} partial pixels"
    );
}

#[test]
fn clip_stops_rects_and_text_outside() {
    let Some(mut h) = head() else { return };
    let mut list = DisplayList::default();
    list.push(DrawCmd::PushClip(Rect::new(20.0, 10.0, 30.0, 30.0)));
    rect(&mut list, Rect::new(0.0, 0.0, 100.0, 50.0), RED, 0.0);
    list.text(Point::new(0.0, 5.0), "WWWWWWWWWWWW", white_text(30.0));
    list.push(DrawCmd::PopClip);
    rect(&mut list, Rect::new(60.0, 0.0, 10.0, 10.0), BLUE, 0.0);
    let img = h.render(&list, (100, 50), Rgba::BLACK);
    assert_eq!(img.pixel(25, 15)[0], 255);
    // Outside the clip nothing from the clipped commands was drawn.
    for (x, y) in [(5, 5), (19, 20), (50, 20), (70, 30), (25, 9), (25, 40)] {
        assert_eq!(img.pixel(x, y), [0, 0, 0, 255], "pixel {x},{y}");
    }
    // Text drawn inside the clip shows as white-ish pixels over red.
    let bb = ink_bbox(&img, (0, 0, 100, 50), 0).unwrap();
    assert!(
        bb.0 >= 20 && bb.2 <= 50 && bb.1 >= 10 && bb.3 <= 40,
        "{bb:?}"
    );
    assert_eq!(img.pixel(65, 5), [0, 0, 255, 255], "clip popped");
}

#[test]
fn rect_after_text_covers_it() {
    let Some(mut h) = head() else { return };
    let mut text_only = DisplayList::default();
    text_only.text(Point::new(5.0, 5.0), "Hello world", white_text(24.0));
    let img = h.render(&text_only, (200, 50), Rgba::BLACK);
    assert!(ink_bbox(&img, (0, 0, 200, 50), 128).is_some(), "text draws");

    let mut list = text_only.clone();
    rect(&mut list, Rect::new(0.0, 0.0, 200.0, 50.0), BLUE, 0.0);
    let img = h.render(&list, (200, 50), Rgba::BLACK);
    for y in 0..50 {
        for x in 0..200 {
            assert_eq!(img.pixel(x, y), [0, 0, 255, 255], "pixel {x},{y}");
        }
    }

    // And text after a rect is on top of it.
    let mut list = DisplayList::default();
    rect(&mut list, Rect::new(0.0, 0.0, 200.0, 50.0), BLUE, 0.0);
    list.text(Point::new(5.0, 5.0), "Hello world", white_text(24.0));
    let img = h.render(&list, (200, 50), Rgba::BLACK);
    assert!(ink_bbox(&img, (0, 0, 200, 50), 128).is_some());
}

#[test]
fn measure_grows_and_matches_drawn_extent() {
    let Some(mut h) = head() else { return };
    let style = white_text(32.0);
    let short = h.ui().measure("abc", &style);
    let long = h.ui().measure("abcabcabc", &style);
    assert!(long.w > short.w * 2.0, "{} vs {}", long.w, short.w);
    assert!(short.h >= 32.0);
    let bold = h.ui().measure(
        "abcabcabc",
        &TextStyle {
            bold: true,
            ..style.clone()
        },
    );
    assert!(bold.w >= long.w);
    let bigger = h.ui().measure("abc", &white_text(64.0));
    assert!(bigger.w > short.w * 1.8);

    let text = "Measure me";
    let m = h.ui().measure(text, &style);
    let mut list = DisplayList::default();
    list.text(Point::new(10.0, 10.0), text, style);
    let img = h.render(&list, (400, 80), Rgba::BLACK);
    let bb = ink_bbox(&img, (0, 0, 400, 80), 40).expect("ink");
    let ink_w = (bb.2 - bb.0) as f32;
    assert!(bb.0 >= 8, "ink starts near the origin: {bb:?}");
    assert!(
        ink_w <= m.w + 2.0,
        "ink {ink_w} must fit in advance {}",
        m.w
    );
    assert!(ink_w >= m.w * 0.85, "ink {ink_w} vs advance {}", m.w);
}

#[test]
fn embeds_are_recorded_in_order() {
    let Some(mut h) = head() else { return };
    let ui = Ui::new("window", Container);
    let node = ui.root();
    let mut list = DisplayList::default();
    rect(&mut list, Rect::new(0.0, 0.0, 10.0, 10.0), RED, 0.0);
    list.push(DrawCmd::Embed {
        node,
        rect: Rect::new(5.0, 6.0, 20.0, 30.0),
    });
    let _ = h.render(&list, (64, 64), Rgba::BLACK);
    assert_eq!(h.ui().embeds(), &[(node, Rect::new(5.0, 6.0, 20.0, 30.0))]);
}

#[test]
fn text_cache_is_reused() {
    let Some(mut h) = head() else { return };
    let style = white_text(20.0);
    h.ui().measure("cached", &style);
    let n = h.ui().cached_strings();
    h.ui().measure("cached", &style);
    assert_eq!(h.ui().cached_strings(), n);
    h.ui().measure(
        "cached",
        &TextStyle {
            color: RED,
            ..style
        },
    );
    assert_eq!(h.ui().cached_strings(), n, "colour is not part of the key");
}

#[test]
fn image_is_scaled_clipped_and_cached() {
    let Some(mut h) = head() else { return };
    // 2x1 image: opaque red | opaque blue.
    let image =
        std::sync::Arc::new(hl_ui::Image::new(2, 1, vec![255, 0, 0, 255, 0, 0, 255, 255]).unwrap());
    let mut list = DisplayList::default();
    list.push(DrawCmd::Image {
        rect: Rect::new(10.0, 10.0, 40.0, 20.0),
        image: image.clone(),
        opacity: 1.0,
    });
    // Clipped copy: only the left part of this one is visible.
    list.push(DrawCmd::PushClip(Rect::new(0.0, 40.0, 20.0, 20.0)));
    list.push(DrawCmd::Image {
        rect: Rect::new(0.0, 40.0, 40.0, 20.0),
        image,
        opacity: 1.0,
    });
    list.push(DrawCmd::PopClip);
    let img = h.render(&list, (60, 60), Rgba::BLACK);
    assert_eq!(img.pixel(15, 20), [255, 0, 0, 255], "left half red");
    assert_eq!(img.pixel(45, 20), [0, 0, 255, 255], "right half blue");
    assert_eq!(img.pixel(5, 20), [0, 0, 0, 255], "outside is clear");
    assert_eq!(img.pixel(5, 50), [255, 0, 0, 255]);
    assert_eq!(img.pixel(30, 50), [0, 0, 0, 255], "clipped away");
    assert_eq!(h.ui().cached_images(), 1, "same image uploads once");
}

/// A 3x3 texture: a red border around one green pixel.
fn bordered_texture() -> std::sync::Arc<hl_ui::Image> {
    let mut px = Vec::new();
    for i in 0..9 {
        px.extend_from_slice(if i == 4 {
            &[0, 255, 0, 255]
        } else {
            &[255, 0, 0, 255]
        });
    }
    std::sync::Arc::new(hl_ui::Image::new(3, 3, px).unwrap())
}

fn texture_cmd(rect: Rect, margin: f32, scale: f32, tint: Option<Rgba>) -> DrawCmd {
    DrawCmd::Texture {
        rect,
        path: "Packages/T/box.png".into(),
        inner_margin: hl_ui::Insets::all(margin * scale),
        tint,
        opacity: 1.0,
        scale,
    }
}

#[test]
fn texture_is_drawn_as_a_nine_patch() {
    let Some(mut h) = head() else { return };
    let tex = bordered_texture();
    h.ui()
        .set_texture_loader(Some(Box::new(move |path: &str, _scale: f32| {
            (path == "Packages/T/box.png").then(|| hl_render::LoadedTexture {
                image: tex.clone(),
                density: 1.0,
            })
        })));
    let mut list = DisplayList::default();
    // Margin 1 texture px drawn at scale 10: 10 px red border, green centre.
    list.push(texture_cmd(
        Rect::new(0.0, 0.0, 60.0, 40.0),
        1.0,
        10.0,
        None,
    ));
    let img = h.render(&list, (60, 40), Rgba::BLACK);
    // Bilinear sampling blends a little across slice seams.
    let near = |x: u32, y: u32, want: [u8; 4], what: &str| {
        let got = img.pixel(x, y);
        assert!(
            got.iter().zip(want).all(|(g, w)| g.abs_diff(w) <= 16),
            "{what}: got {got:?}, want {want:?}"
        );
    };
    near(5, 5, [255, 0, 0, 255], "corner keeps its colour");
    near(30, 4, [255, 0, 0, 255], "top edge");
    near(55, 20, [255, 0, 0, 255], "right edge");
    near(30, 20, [0, 255, 0, 255], "stretched centre");
    let p = img.pixel(15, 20);
    assert!(p[1] > p[0], "inside the left margin the centre wins: {p:?}");
}

#[test]
fn texture_tint_multiplies_and_missing_texture_draws_tint() {
    let Some(mut h) = head() else { return };
    let white = std::sync::Arc::new(hl_ui::Image::new(1, 1, vec![255; 4]).unwrap());
    h.ui()
        .set_texture_loader(Some(Box::new(move |path: &str, _| {
            (path == "Packages/T/box.png").then(|| hl_render::LoadedTexture {
                image: white.clone(),
                density: 1.0,
            })
        })));
    let mut list = DisplayList::default();
    list.push(texture_cmd(
        Rect::new(0.0, 0.0, 20.0, 20.0),
        0.0,
        1.0,
        Some(BLUE),
    ));
    list.push(DrawCmd::Texture {
        rect: Rect::new(20.0, 0.0, 20.0, 20.0),
        path: "Packages/T/missing.png".into(),
        inner_margin: hl_ui::Insets::default(),
        tint: Some(RED),
        opacity: 1.0,
        scale: 1.0,
    });
    let img = h.render(&list, (40, 20), Rgba::BLACK);
    assert_eq!(
        img.pixel(10, 10),
        [0, 0, 255, 255],
        "white texture tinted blue"
    );
    assert_eq!(img.pixel(30, 10), [255, 0, 0, 255], "fallback: the tint");
}
