//! Offscreen rendering for tests, snapshots and tooling.

use std::cell::RefCell;
use std::rc::Rc;

use hl_style::Rgba;
use hl_ui::{DisplayList, NodeId};

use crate::{TextViewFrame, TextViewRenderer, UiRenderer, set_embed_viewport};

/// A rendered image: tightly packed 8-bit RGBA, row-major, top row first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RgbaImage {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// `width * height * 4` bytes.
    pub data: Vec<u8>,
}

impl RgbaImage {
    /// The `[r, g, b, a]` pixel at `(x, y)`.
    pub fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * self.width + x) * 4) as usize;
        [
            self.data[i],
            self.data[i + 1],
            self.data[i + 2],
            self.data[i + 3],
        ]
    }
}

/// A renderer bound to its own offscreen device (no window needed).
#[derive(Debug)]
pub struct HeadlessRenderer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    renderer: TextViewRenderer,
}

const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

impl HeadlessRenderer {
    /// Create one, or `None` when no GPU adapter is available.
    pub fn new() -> Option<Self> {
        let (device, queue) = request_device()?;
        let renderer = TextViewRenderer::new(&device, &queue, FORMAT);
        Some(Self {
            device,
            queue,
            renderer,
        })
    }

    /// The underlying renderer (for geometry queries and cache stats).
    pub fn renderer(&mut self) -> &mut TextViewRenderer {
        &mut self.renderer
    }

    /// Render `frame` to an RGBA image (`frame.size_px` pixels).
    pub fn render(&mut self, frame: &TextViewFrame) -> RgbaImage {
        let (w, h) = (frame.size_px.0.max(1), frame.size_px.1.max(1));
        self.renderer.prepare(&self.device, &self.queue, frame);
        let clear = self.renderer.clear_color(&frame.colors);
        let renderer = &self.renderer;
        offscreen(&self.device, &self.queue, (w, h), clear, |pass| {
            renderer.render(pass)
        })
    }
}

/// Render into a fresh `size` RGBA8 texture cleared to `clear`, running
/// `draw` inside the pass, and read the pixels back.
fn offscreen(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    size: (u32, u32),
    clear: wgpu::Color,
    draw: impl FnOnce(&mut wgpu::RenderPass<'_>),
) -> RgbaImage {
    let (w, h) = size;
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("hl-render offscreen"),
        size: wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    let padded = (w * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("hl-render readback"),
        size: padded as u64 * h as u64,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("hl-render offscreen pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(clear),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        draw(&mut pass);
    }
    encoder.copy_texture_to_buffer(
        texture.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &readback,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(padded),
                rows_per_image: Some(h),
            },
        },
        wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
    );
    queue.submit(Some(encoder.finish()));
    let slice = readback.slice(..);
    slice.map_async(wgpu::MapMode::Read, |r| r.expect("map readback"));
    device
        .poll(wgpu::PollType::wait_indefinitely())
        .expect("poll");
    let mapped = slice.get_mapped_range().expect("mapped range");
    let mut data = Vec::with_capacity((w * h * 4) as usize);
    for row in 0..h as usize {
        let s = row * padded as usize;
        data.extend_from_slice(&mapped[s..s + (w * 4) as usize]);
    }
    drop(mapped);
    readback.unmap();
    RgbaImage {
        width: w,
        height: h,
        data,
    }
}

fn request_device() -> Option<(wgpu::Device, wgpu::Queue)> {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter =
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
            .ok()?;
    pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).ok()
}

/// A [`UiRenderer`] (and an editor [`TextViewRenderer`]) bound to its own
/// offscreen device (no window needed). The renderers are shared handles
/// ([`ui_shared`](Self::ui_shared), [`editor_shared`](Self::editor_shared)) so
/// an app shell can lay out with them (the UI renderer is the
/// [`TextMeasure`](hl_ui::TextMeasure) to lay a UI out with, so measurement
/// matches what is drawn) while this type renders.
#[derive(Debug)]
pub struct HeadlessUi {
    device: wgpu::Device,
    queue: wgpu::Queue,
    renderer: Rc<RefCell<UiRenderer>>,
    editor: Rc<RefCell<TextViewRenderer>>,
}

impl HeadlessUi {
    /// Create one, or `None` when no GPU adapter is available.
    pub fn new() -> Option<Self> {
        let (device, queue) = request_device()?;
        let renderer = Rc::new(RefCell::new(UiRenderer::new(&device, &queue, FORMAT)));
        let editor = Rc::new(RefCell::new(TextViewRenderer::new(&device, &queue, FORMAT)));
        Some(Self {
            device,
            queue,
            renderer,
            editor,
        })
    }

    /// The renderer; it implements [`TextMeasure`](hl_ui::TextMeasure) for
    /// `Ui::layout`.
    ///
    /// # Panics
    ///
    /// If a handle from [`ui_shared`](Self::ui_shared) is alive.
    pub fn ui(&mut self) -> &mut UiRenderer {
        Rc::get_mut(&mut self.renderer)
            .expect("UiRenderer is shared; use ui_shared()")
            .get_mut()
    }

    /// A shared handle to the UI renderer.
    pub fn ui_shared(&self) -> Rc<RefCell<UiRenderer>> {
        self.renderer.clone()
    }

    /// A shared handle to the editor text renderer (the text metrics for
    /// building editor frames).
    pub fn editor_shared(&self) -> Rc<RefCell<TextViewRenderer>> {
        self.editor.clone()
    }

    fn clear_color(clear: Rgba) -> wgpu::Color {
        let c = clear.to_f32();
        // The target is not sRGB, so channel values go through unchanged.
        wgpu::Color {
            r: c[0] as f64,
            g: c[1] as f64,
            b: c[2] as f64,
            a: c[3] as f64,
        }
    }

    /// Render `list` onto a `size_px` image cleared to `clear`
    /// (`Rgba::TRANSPARENT` keeps rounded corners transparent). Embeds are
    /// left empty.
    pub fn render(&mut self, list: &DisplayList, size_px: (u32, u32), clear: Rgba) -> RgbaImage {
        let size = (size_px.0.max(1), size_px.1.max(1));
        self.renderer
            .borrow_mut()
            .prepare(&self.device, &self.queue, list, size);
        let renderer = self.renderer.borrow();
        offscreen(
            &self.device,
            &self.queue,
            size,
            Self::clear_color(clear),
            |pass| renderer.render(pass),
        )
    }

    /// Like [`render`](Self::render), drawing `frame` into the
    /// [`DrawCmd::Embed`](hl_ui::DrawCmd::Embed) region of `node` (in
    /// painter order, so overlays painted after the embed cover it). The
    /// frame's `size_px` should be the embed rect's size.
    pub fn render_embedding(
        &mut self,
        list: &DisplayList,
        size_px: (u32, u32),
        clear: Rgba,
        editor: Option<(NodeId, &TextViewFrame)>,
    ) -> RgbaImage {
        let editors: Vec<_> = editor.into_iter().collect();
        self.render_embeddings(list, size_px, clear, &editors)
    }

    /// Like [`render_embedding`](Self::render_embedding) for several embeds
    /// (editor groups): each `(node, frame)` is drawn into its node's region.
    pub fn render_embeddings(
        &mut self,
        list: &DisplayList,
        size_px: (u32, u32),
        clear: Rgba,
        editors: &[(NodeId, &TextViewFrame)],
    ) -> RgbaImage {
        let size = (size_px.0.max(1), size_px.1.max(1));
        self.renderer
            .borrow_mut()
            .prepare(&self.device, &self.queue, list, size);
        for (slot, (_, frame)) in editors.iter().enumerate() {
            self.editor
                .borrow_mut()
                .prepare_slot(slot, &self.device, &self.queue, frame);
        }
        let (ui, ed) = (self.renderer.borrow(), self.editor.borrow());
        offscreen(
            &self.device,
            &self.queue,
            size,
            Self::clear_color(clear),
            |pass| {
                ui.render_with(pass, |pass, node, rect| {
                    if let Some(slot) = editors.iter().position(|(n, _)| *n == node)
                        && set_embed_viewport(pass, rect, size)
                    {
                        ed.render_slot(slot, pass);
                    }
                });
            },
        )
    }
}

/// Render a UI display list offscreen onto a transparent `size_px` image.
/// `None` when no GPU adapter is available. Text is shaped by a fresh
/// renderer, so lay the UI out with [`HeadlessUi`] when you need matching
/// measurements.
pub fn render_ui_to_rgba(list: &DisplayList, size_px: (u32, u32)) -> Option<RgbaImage> {
    HeadlessUi::new().map(|mut r| r.render(list, size_px, Rgba::TRANSPARENT))
}

/// Render one frame offscreen. `None` when no GPU adapter is available.
pub fn render_to_rgba(frame: &TextViewFrame) -> Option<RgbaImage> {
    HeadlessRenderer::new().map(|mut r| r.render(frame))
}
