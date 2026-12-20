//! [`UiRenderer`]: draws an [`hl_ui::DisplayList`] with wgpu and glyphon.
//!
//! # Frame loop
//!
//! ```ignore
//! let mut ui_renderer = UiRenderer::new(&device, &queue, format);
//! // layout: the renderer is the TextMeasure, so layout matches painting
//! ui.layout(&mut LayoutEnv { styles: &theme, text: &mut ui_renderer });
//! let list = ui.paint();
//! ui_renderer.prepare(&device, &queue, &list, (width_px, height_px));
//! // in a render pass on a target of `format`:
//! ui_renderer.render_with(&mut pass, |pass, node, rect| {
//!     // draw an editor into the embed's viewport (see below)
//! });
//! ```
//!
//! # Drawing model
//!
//! Commands are drawn in list order (painter's algorithm). Consecutive rects
//! with the same clip are one instanced draw; consecutive texts (whatever
//! clips lie between them) are one glyphon batch. A rect after a text starts
//! a new quad draw, and a text after a rect starts a new text batch, so a
//! rect drawn after text always covers it. Cost: one extra draw call and one
//! pooled glyphon `TextRenderer` per text/rect *alternation* (typically one
//! per element that has both a background and a label). All batches share one
//! glyph atlas, viewport, font system and shaped-text cache; the renderers are
//! pooled and reused between frames.
//!
//! # Clipping
//!
//! `PushClip`/`PopClip` maintain a stack of intersected rects. Rect draws are
//! clipped with a scissor rect (rounded outwards to whole pixels); text is
//! clipped with each `TextArea`'s `bounds`. A fully clipped-out command is
//! dropped. Rounded-rect antialiasing is computed against the unclipped
//! shape.
//!
//! # Embeds
//!
//! [`DrawCmd::Embed`] regions are recorded in [`UiRenderer::embeds`] and, with
//! [`render_with`](UiRenderer::render_with), the callback is invoked at the
//! embed's position in painter order (so overlays painted after it still cover
//! it). Inside the callback, call [`set_embed_viewport`] and then render a
//! [`TextViewRenderer`](crate::TextViewRenderer) prepared with a
//! [`TextViewFrame`](crate::TextViewFrame) whose `size_px` is the rect's size:
//! the render pass viewport maps the editor's own `(0, 0)..size_px`
//! coordinates onto the rect, so no offset support is needed in
//! `TextViewRenderer`. The embed rect must lie inside the target; afterwards
//! `UiRenderer` restores the full viewport and scissor itself. Without a
//! callback ([`render`](UiRenderer::render)) embeds are left empty and the
//! caller can draw them afterwards (on top of everything).
//!
//! # Textures
//!
//! `DrawCmd::Image` draws a decoded RGBA [`hl_ui::Image`] scaled to its rect
//! (bilinear, straight alpha times `opacity`, clipped like everything else).
//! Textures are uploaded once and cached by `Image::key`; the cache is aged
//! out when images stop being drawn (see
//! [`cached_images`](UiRenderer::cached_images)).
//!
//! `DrawCmd::Texture` (theme `layer*.texture` nine-patches) loads its PNG
//! through the [`TextureLoader`] installed with
//! [`set_texture_loader`](UiRenderer::set_texture_loader) (results, misses
//! included, are cached by path until the loader is replaced). The texture
//! is sliced by its `inner_margin` (see [`nine_patch`](crate::nine_patch)):
//! the margins are physical px in the destination and
//! `margin / scale × density` texture pixels in the source, where `density`
//! is the texture's pixels per logical px (2 for a `@2x` file). The tint
//! multiplies the texture colour weighted by its alpha; opacity multiplies
//! alpha. Without a loader, or when the texture cannot be loaded, the tint
//! (times opacity) is drawn as a plain rect instead.
//!
//! # Fonts and measurement
//!
//! The renderer owns its own `FontSystem`. Default UI family is the first of
//! a short preference list of installed sans fonts, else the generic
//! sans-serif. `TextMeasure::measure` shapes with exactly the buffers used for
//! drawing, so measured widths are the drawn advances. Text is one line,
//! unwrapped; the line height is `1.25 × size_px` rounded to whole pixels.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;
use std::sync::Arc;

use glyphon::{
    Attrs, Buffer, Cache, Color, ColorMode, Family, FontSystem, Metrics, Resolution, Shaping,
    Style as GStyle, SwashCache, TextArea, TextAtlas, TextBounds, TextRenderer, Viewport, Weight,
    Wrap,
};
use hl_style::Rgba;
use hl_ui::{DisplayList, DrawCmd, Image, Insets, NodeId, Rect, Size, TextMeasure, TextStyle};

use crate::ui_images::{ImageInstance, UiImagePipeline};
use crate::ui_rects::{UiRectInstance, UiRectPipeline};

/// Fonts `family: "monospace"` resolves to (the editor's own list first), for
/// HTML in a phantom or a popup, where the family is only a generic name.
const PREFERRED_MONO: &[&str] = &[
    "SF Mono",
    "Menlo",
    "Consolas",
    "DejaVu Sans Mono",
    "Liberation Mono",
];

/// Fonts preferred (in order) for UI text when a style names no family.
const PREFERRED_UI: &[&str] = &[
    "SF Pro Text",
    "SF Pro",
    "Helvetica Neue",
    "Segoe UI",
    "Inter",
    "Noto Sans",
    "DejaVu Sans",
    "Liberation Sans",
];

/// Line height as a multiple of the font size.
const LINE_HEIGHT: f32 = 1.25;

/// A theme texture as loaded by a [`TextureLoader`].
#[derive(Clone, Debug)]
pub struct LoadedTexture {
    /// The decoded pixels.
    pub image: Arc<Image>,
    /// Texture pixels per logical px: 1 for `name.png`, 2 for `name@2x.png`.
    pub density: f32,
}

/// Loads a `DrawCmd::Texture` resource: `(path, ui_scale)` to the texture,
/// e.g. preferring `name@2x.png` when `ui_scale` is 2. `None` when missing or
/// undecodable.
pub type TextureLoader = Box<dyn FnMut(&str, f32) -> Option<LoadedTexture>>;

struct Shaped {
    buffer: Buffer,
    width: f32,
    height: f32,
    last_used: u64,
}

struct TextItem {
    key: u64,
    left: f32,
    top: f32,
    bounds: TextBounds,
    color: Rgba,
}

type Scissor = [u32; 4];

enum Op {
    Quads {
        range: Range<u32>,
        scissor: Scissor,
    },
    Text(usize),
    /// Quads of one image (a `DrawCmd::Image`, or the slices of a
    /// `DrawCmd::Texture`): the cache key of its texture and the quads.
    Image {
        key: u64,
        range: Range<u32>,
        scissor: Scissor,
    },
    Embed(usize),
}

/// Draws a [`DisplayList`]. See the [module docs](self).
pub struct UiRenderer {
    font_system: FontSystem,
    swash: SwashCache,
    viewport: Viewport,
    atlas: TextAtlas,
    pool: Vec<TextRenderer>,
    rects: UiRectPipeline,
    images: UiImagePipeline,
    srgb: bool,
    default_family: Option<String>,
    mono_family: Option<String>,
    shaped: HashMap<u64, Shaped>,
    generation: u64,
    ops: Vec<Op>,
    embeds: Vec<(NodeId, Rect)>,
    size: (u32, u32),
    texture_loader: Option<TextureLoader>,
    /// Loaded theme textures by `(path, @2x wanted)`; `None` = load failed.
    textures: HashMap<(String, bool), Option<LoadedTexture>>,
}

impl std::fmt::Debug for UiRenderer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UiRenderer")
            .field("ops", &self.ops.len())
            .field("text_batches", &self.pool.len())
            .finish_non_exhaustive()
    }
}

impl UiRenderer {
    /// Create a renderer drawing into targets of `format`.
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue, format: wgpu::TextureFormat) -> Self {
        let font_system = FontSystem::new();
        let default_family = PREFERRED_UI.iter().find_map(|want| {
            font_system
                .db()
                .faces()
                .flat_map(|f| f.families.iter())
                .find(|(name, _)| name == want)
                .map(|(name, _)| name.clone())
        });
        let mono_family = PREFERRED_MONO.iter().find_map(|want| {
            font_system
                .db()
                .faces()
                .flat_map(|f| f.families.iter())
                .find(|(name, _)| name == want)
                .map(|(name, _)| name.clone())
        });
        let srgb = format.is_srgb();
        let cache = Cache::new(device);
        let viewport = Viewport::new(device, &cache);
        let mode = if srgb {
            ColorMode::Accurate
        } else {
            ColorMode::Web
        };
        let atlas = TextAtlas::with_color_mode(device, queue, &cache, format, mode);
        Self {
            font_system,
            swash: SwashCache::new(),
            viewport,
            atlas,
            pool: Vec::new(),
            rects: UiRectPipeline::new(device, format),
            images: UiImagePipeline::new(device, format),
            srgb,
            default_family,
            mono_family,
            shaped: HashMap::new(),
            generation: 0,
            ops: Vec::new(),
            embeds: Vec::new(),
            size: (1, 1),
            texture_loader: None,
            textures: HashMap::new(),
        }
    }

    /// Install the loader for `DrawCmd::Texture` resources (`None` removes
    /// it). Drops the cached textures, so changed files are re-read.
    pub fn set_texture_loader(&mut self, loader: Option<TextureLoader>) {
        self.texture_loader = loader;
        self.textures.clear();
    }

    /// The texture for `path` at `scale`, loading it on first use.
    fn texture(&mut self, path: &str, scale: f32) -> Option<LoadedTexture> {
        let loader = self.texture_loader.as_mut()?;
        let key = (path.to_owned(), scale > 1.5);
        self.textures
            .entry(key)
            .or_insert_with(|| loader(path, scale))
            .clone()
    }

    /// The embed regions of the last [`prepare`](Self::prepare), in list order.
    pub fn embeds(&self) -> &[(NodeId, Rect)] {
        &self.embeds
    }

    /// Number of image textures currently cached on the GPU.
    pub fn cached_images(&self) -> usize {
        self.images.cached()
    }

    /// Number of shaped strings currently cached.
    pub fn cached_strings(&self) -> usize {
        self.shaped.len()
    }

    /// Upload everything needed to draw `list` onto a target of `size_px`.
    /// Call once per frame before [`render`](Self::render).
    pub fn prepare(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        list: &DisplayList,
        size_px: (u32, u32),
    ) {
        let size = (size_px.0.max(1), size_px.1.max(1));
        self.size = size;
        self.generation += 1;
        self.atlas.trim();
        self.viewport.update(
            queue,
            Resolution {
                width: size.0,
                height: size.1,
            },
        );
        self.ops.clear();
        self.embeds.clear();
        self.images.begin();

        let full = Rect::new(0.0, 0.0, size.0 as f32, size.1 as f32);
        let mut clips: Vec<Option<Rect>> = Vec::new();
        let mut instances: Vec<UiRectInstance> = Vec::new();
        let mut quads: Vec<ImageInstance> = Vec::new();
        let mut batches: Vec<Vec<TextItem>> = Vec::new();

        for cmd in &list.cmds {
            let clip = clips.last().copied().unwrap_or(Some(full));
            match cmd {
                DrawCmd::PushClip(r) => clips.push(clip.and_then(|c| c.intersect(r))),
                DrawCmd::PopClip => {
                    clips.pop();
                }
                DrawCmd::Rect {
                    rect,
                    color,
                    radius,
                } => self.add_rect(&mut instances, clip, *rect, *color, *radius),
                DrawCmd::Texture {
                    rect,
                    path,
                    inner_margin,
                    tint,
                    opacity,
                    scale,
                } => {
                    let opacity = opacity.clamp(0.0, 1.0);
                    let Some(tex) = self.texture(path, *scale) else {
                        if let Some(t) = tint {
                            let a = (t.a as f32 * opacity).round() as u8;
                            self.add_rect(&mut instances, clip, *rect, t.with_alpha(a), 0.0);
                        }
                        continue;
                    };
                    let tint = match tint {
                        Some(t) => {
                            let c = self.target_color(*t);
                            [c[0], c[1], c[2], t.a as f32 / 255.0]
                        }
                        None => [1.0, 1.0, 1.0, 0.0],
                    };
                    let src = inner_margin.scaled(tex.density / scale.max(f32::EPSILON));
                    self.add_image(
                        device,
                        queue,
                        &mut quads,
                        clip,
                        *rect,
                        &tex.image,
                        (src, *inner_margin),
                        tint,
                        opacity,
                    );
                }
                DrawCmd::Image {
                    rect,
                    image,
                    opacity,
                } => self.add_image(
                    device,
                    queue,
                    &mut quads,
                    clip,
                    *rect,
                    image,
                    (Insets::default(), Insets::default()),
                    [1.0, 1.0, 1.0, 0.0],
                    opacity.clamp(0.0, 1.0),
                ),
                DrawCmd::Text {
                    origin,
                    text,
                    style,
                } => {
                    let Some(clip) = clip else { continue };
                    let key = self.shape(text, style);
                    let (w, h) = {
                        let s = &self.shaped[&key];
                        (s.width, s.height)
                    };
                    let bbox = Rect::new(origin.x, origin.y, w, h);
                    let Some(vis) = bbox.intersect(&clip) else {
                        continue;
                    };
                    let item = TextItem {
                        key,
                        left: origin.x,
                        top: origin.y,
                        bounds: TextBounds {
                            left: vis.x.floor() as i32,
                            top: vis.y.floor() as i32,
                            right: vis.right().ceil() as i32,
                            bottom: vis.bottom().ceil() as i32,
                        },
                        color: style.color,
                    };
                    let open = match self.ops.last() {
                        Some(Op::Text(i)) => Some(*i),
                        _ => None,
                    };
                    match open {
                        Some(i) => batches[i].push(item),
                        None => {
                            self.ops.push(Op::Text(batches.len()));
                            batches.push(vec![item]);
                        }
                    }
                }
                DrawCmd::Embed { node, rect } => {
                    self.ops.push(Op::Embed(self.embeds.len()));
                    self.embeds.push((*node, *rect));
                }
            }
        }
        self.rects.upload(device, queue, size, &instances);
        self.images.upload(device, queue, size, &quads);

        while self.pool.len() < batches.len() {
            self.pool.push(TextRenderer::new(
                &mut self.atlas,
                device,
                wgpu::MultisampleState::default(),
                None,
            ));
        }
        for (i, items) in batches.iter().enumerate() {
            let areas: Vec<TextArea<'_>> = items
                .iter()
                .map(|it| TextArea {
                    buffer: &self.shaped[&it.key].buffer,
                    left: it.left,
                    top: it.top,
                    scale: 1.0,
                    bounds: it.bounds,
                    default_color: to_glyphon(it.color),
                    custom_glyphs: &[],
                })
                .collect();
            if let Err(e) = self.pool[i].prepare(
                device,
                queue,
                &mut self.font_system,
                &mut self.atlas,
                &self.viewport,
                areas,
                &mut self.swash,
            ) {
                eprintln!("hl-render: ui text prepare failed: {e}");
            }
        }

        if self.shaped.len() > 4096 {
            let now = self.generation;
            self.shaped.retain(|_, s| s.last_used + 1 >= now);
        }
    }

    /// Draw the prepared list into `pass` (embeds are skipped). The target
    /// must have the format given to [`new`](Self::new); it is not cleared.
    pub fn render(&self, pass: &mut wgpu::RenderPass<'_>) {
        self.render_with(pass, |_, _, _| {});
    }

    /// Like [`render`](Self::render), calling `embed(pass, node, rect)` for
    /// every [`DrawCmd::Embed`] in painter order. See the
    /// [module docs](self#embeds). The viewport and scissor are reset after
    /// each call.
    pub fn render_with(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        mut embed: impl FnMut(&mut wgpu::RenderPass<'_>, NodeId, Rect),
    ) {
        let (w, h) = self.size;
        let reset = |pass: &mut wgpu::RenderPass<'_>| {
            pass.set_viewport(0.0, 0.0, w as f32, h as f32, 0.0, 1.0);
            pass.set_scissor_rect(0, 0, w, h);
        };
        reset(pass);
        for op in &self.ops {
            match op {
                Op::Quads { range, scissor } => {
                    pass.set_scissor_rect(scissor[0], scissor[1], scissor[2], scissor[3]);
                    self.rects.draw(pass, range.clone());
                }
                Op::Image {
                    key,
                    range,
                    scissor,
                } => {
                    pass.set_scissor_rect(scissor[0], scissor[1], scissor[2], scissor[3]);
                    self.images.draw(pass, *key, range.clone());
                }
                Op::Text(i) => {
                    pass.set_scissor_rect(0, 0, w, h);
                    if let Err(e) = self.pool[*i].render(&self.atlas, &self.viewport, pass) {
                        eprintln!("hl-render: ui text render failed: {e}");
                    }
                }
                Op::Embed(i) => {
                    let (node, rect) = self.embeds[*i];
                    embed(pass, node, rect);
                    reset(pass);
                }
            }
        }
    }

    /// Size of `text` as drawn: the shaped advance width and the line height.
    pub fn measure_text(&mut self, text: &str, style: &TextStyle) -> Size {
        let key = self.shape(text, style);
        let s = &self.shaped[&key];
        Size::new(s.width, s.height)
    }

    // ---- internals ----

    /// Queue `image` drawn into `rect`, nine-patch sliced by `margins`
    /// (`(source texture px, destination px)`), with a tint
    /// (`[r, g, b, weight]` in the target colour space) and opacity.
    #[allow(clippy::too_many_arguments)]
    fn add_image(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        quads: &mut Vec<ImageInstance>,
        clip: Option<Rect>,
        rect: Rect,
        image: &Arc<Image>,
        margins: (Insets, Insets),
        tint: [f32; 4],
        opacity: f32,
    ) {
        let Some(clip) = clip else { return };
        if rect.w <= 0.0 || rect.h <= 0.0 || rect.intersect(&clip).is_none() {
            return;
        }
        let Some(scissor) = scissor(clip, self.size) else {
            return;
        };
        if !self.images.ensure(device, queue, image) {
            return;
        }
        let slices = crate::nine_patch::slices(
            rect,
            image.width as f32,
            image.height as f32,
            margins.0,
            margins.1,
        );
        let start = quads.len() as u32;
        quads.extend(slices.iter().map(|s| ImageInstance {
            pos: [s.dst.x, s.dst.y],
            size: [s.dst.w, s.dst.h],
            uv: s.uv,
            tint,
            opacity,
        }));
        let end = quads.len() as u32;
        if end == start {
            return;
        }
        match self.ops.last_mut() {
            Some(Op::Image {
                key,
                range,
                scissor: s,
            }) if *key == image.key && *s == scissor && range.end == start => range.end = end,
            _ => self.ops.push(Op::Image {
                key: image.key,
                range: start..end,
                scissor,
            }),
        }
    }

    fn add_rect(
        &mut self,
        instances: &mut Vec<UiRectInstance>,
        clip: Option<Rect>,
        rect: Rect,
        color: Rgba,
        radius: f32,
    ) {
        let Some(clip) = clip else { return };
        if color.a == 0 || rect.w <= 0.0 || rect.h <= 0.0 || rect.intersect(&clip).is_none() {
            return;
        }
        let Some(scissor) = scissor(clip, self.size) else {
            return;
        };
        let c = self.target_color(color);
        let start = instances.len() as u32;
        instances.push(UiRectInstance {
            pos: [rect.x, rect.y],
            size: [rect.w, rect.h],
            color: [c[0], c[1], c[2], color.a as f32 / 255.0],
            radius: radius.max(0.0),
        });
        let end = start + 1;
        match self.ops.last_mut() {
            Some(Op::Quads { range, scissor: s }) if *s == scissor => range.end = end,
            _ => self.ops.push(Op::Quads {
                range: start..end,
                scissor,
            }),
        }
    }

    fn target_color(&self, c: Rgba) -> [f32; 3] {
        let f = c.to_f32();
        if self.srgb {
            let lin = |v: f32| {
                if v <= 0.04045 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            [lin(f[0]), lin(f[1]), lin(f[2])]
        } else {
            [f[0], f[1], f[2]]
        }
    }

    /// Shape (or fetch from the cache) `text` in `style`. The cache key
    /// covers the text, family, size, weight and slant but not the colour
    /// (colour is applied at draw time).
    fn shape(&mut self, text: &str, style: &TextStyle) -> u64 {
        let mut h = DefaultHasher::new();
        text.hash(&mut h);
        style.family.hash(&mut h);
        style.size_px.to_bits().hash(&mut h);
        style.bold.hash(&mut h);
        style.italic.hash(&mut h);
        let key = h.finish();
        if let Some(s) = self.shaped.get_mut(&key) {
            s.last_used = self.generation;
            return key;
        }
        let size = style.size_px.max(1.0);
        let height = (size * LINE_HEIGHT).round().max(1.0);
        let mut buffer = Buffer::new(&mut self.font_system, Metrics::new(size, height));
        buffer.set_wrap(Wrap::None);
        let generic_mono = style
            .family
            .as_deref()
            .is_some_and(|f| f.eq_ignore_ascii_case("monospace"));
        let family_name = if generic_mono {
            self.mono_family.clone()
        } else {
            style.family.clone().or_else(|| self.default_family.clone())
        };
        let mut attrs = Attrs::new().family(match &family_name {
            Some(n) => Family::Name(n),
            None if generic_mono => Family::Monospace,
            None => Family::SansSerif,
        });
        if style.bold {
            attrs = attrs.weight(Weight::BOLD);
        }
        if style.italic {
            attrs = attrs.style(GStyle::Italic);
        }
        buffer.set_text(text, &attrs, Shaping::Advanced, None);
        buffer.shape_until_scroll(&mut self.font_system, false);
        let width = buffer
            .layout_runs()
            .map(|r| r.line_w)
            .fold(0.0f32, f32::max);
        self.shaped.insert(
            key,
            Shaped {
                buffer,
                width,
                height,
                last_used: self.generation,
            },
        );
        key
    }
}

impl TextMeasure for UiRenderer {
    fn measure(&mut self, text: &str, style: &TextStyle) -> Size {
        self.measure_text(text, style)
    }
}

/// Point the render pass at an embed's rectangle so an editor renderer drawn
/// next uses `(0, 0)..rect size` as its coordinate space: sets the viewport to
/// `rect` and the scissor to its pixel bounds. Returns `false` (and changes
/// nothing) when the rect is empty or not inside the `target_px` target; the
/// caller should then skip drawing it.
pub fn set_embed_viewport(
    pass: &mut wgpu::RenderPass<'_>,
    rect: Rect,
    target_px: (u32, u32),
) -> bool {
    let (tw, th) = (target_px.0 as f32, target_px.1 as f32);
    if rect.w < 1.0 || rect.h < 1.0 || rect.x < 0.0 || rect.y < 0.0 {
        return false;
    }
    let (x, y) = (rect.x.round(), rect.y.round());
    let (w, h) = (rect.w.round(), rect.h.round());
    if x + w > tw || y + h > th {
        return false;
    }
    pass.set_viewport(x, y, w, h, 0.0, 1.0);
    pass.set_scissor_rect(x as u32, y as u32, w as u32, h as u32);
    true
}

fn scissor(r: Rect, size: (u32, u32)) -> Option<Scissor> {
    let x0 = r.x.floor().max(0.0) as u32;
    let y0 = r.y.floor().max(0.0) as u32;
    let x1 = (r.right().ceil().max(0.0) as u32).min(size.0);
    let y1 = (r.bottom().ceil().max(0.0) as u32).min(size.1);
    (x1 > x0 && y1 > y0).then_some([x0, y0, x1 - x0, y1 - y0])
}

fn to_glyphon(c: Rgba) -> Color {
    Color::rgba(c.r, c.g, c.b, c.a)
}
