//! The textured-quad pipeline behind `DrawCmd::Image` and `DrawCmd::Texture`
//! in [`UiRenderer`](crate::UiRenderer).
//!
//! Decoded images are uploaded once into an `Rgba8Unorm(Srgb)` texture and
//! cached by [`hl_ui::Image::key`]; each quad samples a sub-rect (`uv`) of
//! its image bilinearly, optionally tinted. Consecutive quads of one image
//! (the slices of a nine-patch) are one instanced draw. Entries not used for
//! a while are evicted.

use std::collections::HashMap;

use bytemuck::{Pod, Zeroable};
use hl_ui::Image;
use wgpu::util::DeviceExt;

/// One image quad in physical pixels.
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
#[repr(C)]
pub(crate) struct ImageInstance {
    pub pos: [f32; 2],
    pub size: [f32; 2],
    /// Texture rect `[u0, v0, u1, v1]`.
    pub uv: [f32; 4],
    /// Tint colour (target colour space); its alpha is the tint weight, 0 =
    /// untinted.
    pub tint: [f32; 4],
    pub opacity: f32,
}

struct GpuImage {
    bind_group: wgpu::BindGroup,
    last_used: u64,
}

/// Evict cached textures unused for this many frames once the cache holds
/// more than [`KEEP_AT_LEAST`] images.
const EVICT_AFTER: u64 = 600;
const KEEP_AT_LEAST: usize = 32;

pub(crate) struct UiImagePipeline {
    pipeline: wgpu::RenderPipeline,
    globals: wgpu::BindGroup,
    uniform: wgpu::Buffer,
    tex_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    instances: wgpu::Buffer,
    capacity: usize,
    srgb: bool,
    cache: HashMap<u64, GpuImage>,
    generation: u64,
}

const INITIAL_CAPACITY: usize = 16;

impl UiImagePipeline {
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("hl-render ui image shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("ui_image.wgsl").into()),
        });
        let uniform = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("hl-render ui image uniform"),
            contents: bytemuck::cast_slice(&[1.0f32, 1.0, 0.0, 0.0]),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });
        let globals_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("hl-render ui image globals bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let globals = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("hl-render ui image globals"),
            layout: &globals_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform.as_entire_binding(),
            }],
        });
        let tex_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("hl-render ui image texture bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("hl-render ui image sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("hl-render ui image layout"),
            bind_group_layouts: &[Some(&globals_layout), Some(&tex_layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("hl-render ui image pipeline"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<ImageInstance>() as u64,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &wgpu::vertex_attr_array![
                        0 => Float32x2, 1 => Float32x2, 2 => Float32x4, 3 => Float32x4, 4 => Float32
                    ],
                })],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleStrip,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });
        Self {
            pipeline,
            globals,
            uniform,
            tex_layout,
            sampler,
            instances: Self::make_instances(device, INITIAL_CAPACITY),
            capacity: INITIAL_CAPACITY,
            srgb: format.is_srgb(),
            cache: HashMap::new(),
            generation: 0,
        }
    }

    fn make_instances(device: &wgpu::Device, capacity: usize) -> wgpu::Buffer {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("hl-render ui image instances"),
            size: (capacity * std::mem::size_of::<ImageInstance>()) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
    }

    /// Start a frame: ages the cache.
    pub fn begin(&mut self) {
        self.generation += 1;
        if self.cache.len() > KEEP_AT_LEAST {
            let now = self.generation;
            self.cache.retain(|_, g| g.last_used + EVICT_AFTER >= now);
        }
    }

    /// Make sure `image` is on the GPU. Returns false when it cannot be
    /// (larger than the device's texture limit).
    pub fn ensure(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, image: &Image) -> bool {
        if let Some(g) = self.cache.get_mut(&image.key) {
            g.last_used = self.generation;
            return true;
        }
        let max = device.limits().max_texture_dimension_2d;
        if image.width > max || image.height > max {
            return false;
        }
        let size = wgpu::Extent3d {
            width: image.width,
            height: image.height,
            depth_or_array_layers: 1,
        };
        let format = if self.srgb {
            wgpu::TextureFormat::Rgba8UnormSrgb
        } else {
            wgpu::TextureFormat::Rgba8Unorm
        };
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("hl-render ui image"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &image.rgba,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(image.width * 4),
                rows_per_image: None,
            },
            size,
        );
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("hl-render ui image bind group"),
            layout: &self.tex_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
            ],
        });
        self.cache.insert(
            image.key,
            GpuImage {
                bind_group,
                last_used: self.generation,
            },
        );
        true
    }

    /// Number of textures currently cached.
    pub fn cached(&self) -> usize {
        self.cache.len()
    }

    pub fn upload(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        size: (u32, u32),
        quads: &[ImageInstance],
    ) {
        queue.write_buffer(
            &self.uniform,
            0,
            bytemuck::cast_slice(&[size.0 as f32, size.1 as f32, 0.0, 0.0]),
        );
        if quads.len() > self.capacity {
            self.capacity = quads.len().next_power_of_two();
            self.instances = Self::make_instances(device, self.capacity);
        }
        if !quads.is_empty() {
            queue.write_buffer(&self.instances, 0, bytemuck::cast_slice(quads));
        }
    }

    /// Draw quads `range` with the texture of `key`.
    pub fn draw(&self, pass: &mut wgpu::RenderPass<'_>, key: u64, range: std::ops::Range<u32>) {
        let Some(g) = self.cache.get(&key) else {
            return;
        };
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.globals, &[]);
        pass.set_bind_group(1, &g.bind_group, &[]);
        pass.set_vertex_buffer(0, self.instances.slice(..));
        pass.draw(0..4, range);
    }
}
