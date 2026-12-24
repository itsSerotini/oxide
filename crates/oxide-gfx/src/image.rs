//! Textured quads for images, CSS background images and masks, with a GPU texture cache
//! keyed by the image's id.

use std::collections::HashMap;
use std::sync::Arc;

use crate::{Color, Rect};

/// One image draw, in logical pixels.
#[derive(Debug, Clone)]
pub struct ImageDraw {
    /// Stable id of the decoded image (keys the texture cache).
    pub id: u64,
    /// Content version for images that change in place (video): a new version re-uploads
    /// into the cached texture instead of creating one per frame.
    pub version: u64,
    pub width: u32,
    pub height: u32,
    /// Premultiplied RGBA8.
    pub pixels: Arc<[u8]>,
    /// Destination rectangle.
    pub rect: Rect,
    /// Texture coordinates at the rect's corners; values outside 0..1 tile.
    pub uv: [f32; 4],
    pub clip: Rect,
    /// Corner radius of the destination.
    pub radius: f32,
    pub opacity: f32,
    /// Mask mode: the image's alpha cuts out this colour.
    pub mask: Option<Color>,
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Instance {
    rect: [f32; 4],
    uv: [f32; 4],
    clip: [f32; 4],
    tint: [f32; 4],
    params: [f32; 4],
}

/// How many bytes of images stay on the GPU (more only while that much is on the screen).
const TEXTURES_MOST: u64 = 256 << 20;

struct GpuTexture {
    bind_group: wgpu::BindGroup,
    texture: wgpu::Texture,
    size: (u32, u32),
    version: u64,
    /// The frame it was last on the screen.
    last_used: u64,
}

pub(crate) struct ImagePipeline {
    pipeline: wgpu::RenderPipeline,
    tex_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    instances: wgpu::Buffer,
    capacity: usize,
    /// Instances uploaded for this frame.
    count: u32,
    textures: HashMap<u64, GpuTexture>,
    frame: u64,
}

const ATTRS: [wgpu::VertexAttribute; 5] =
    wgpu::vertex_attr_array![0 => Float32x4, 1 => Float32x4, 2 => Float32x4, 3 => Float32x4, 4 => Float32x4];

impl ImagePipeline {
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat, globals_layout: &wgpu::BindGroupLayout) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("oxide image shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("image.wgsl").into()),
        });
        let tex_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("oxide image texture"),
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
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("oxide image pipeline layout"),
            bind_group_layouts: &[Some(globals_layout), Some(&tex_layout)],
            ..Default::default()
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("oxide image pipeline"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<Instance>() as u64,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &ATTRS,
                })],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleStrip, ..Default::default() },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            cache: None,
            multiview_mask: None,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("oxide image sampler"),
            address_mode_u: wgpu::AddressMode::Repeat,
            address_mode_v: wgpu::AddressMode::Repeat,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let capacity = 64;
        let instances = Self::alloc(device, capacity);
        Self { pipeline, tex_layout, sampler, instances, capacity, count: 0, textures: HashMap::new(), frame: 0 }
    }

    fn alloc(device: &wgpu::Device, capacity: usize) -> wgpu::Buffer {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("oxide image instances"),
            size: (capacity * std::mem::size_of::<Instance>()) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
    }

    /// Image `id` is on the screen, whether it is painted again or not.
    pub fn seen(&mut self, id: u64) {
        if let Some(t) = self.textures.get_mut(&id) {
            t.last_used = self.frame + 1;
        }
    }

    /// Uploads instance data and any textures not yet on the GPU.
    pub fn prepare<'a>(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, draws: impl Iterator<Item = &'a ImageDraw>) -> usize {
        self.frame += 1;
        let side = device.limits().max_texture_dimension_2d;
        let most = device.limits().max_buffer_size as usize / std::mem::size_of::<Instance>();
        let mut inst = Vec::new();
        for d in draws {
            let stale = self.textures.get(&d.id).is_some_and(|t| t.version != d.version);
            if stale
                && let Some(t) = self.textures.get_mut(&d.id)
                && t.size == (d.width, d.height)
                && d.pixels.len() >= (d.width * d.height * 4) as usize
            {
                // Same size: write the new content into the texture we have.
                write(queue, &t.texture, d);
                t.version = d.version;
            } else if stale {
                self.textures.remove(&d.id);
            }
            if !self.textures.contains_key(&d.id) {
                if d.width == 0 || d.height == 0 || d.width.max(d.height) > side || d.pixels.len() < (d.width * d.height * 4) as usize {
                    // Keep indices aligned with a fully transparent draw.
                    inst.push(Instance { rect: [0.0; 4], uv: [0.0; 4], clip: [0.0; 4], tint: [0.0; 4], params: [0.0, 0.0, 0.0, 0.0] });
                    continue;
                }
                self.upload(device, queue, d);
            }
            if let Some(t) = self.textures.get_mut(&d.id) {
                t.last_used = self.frame;
            }
            let (tint, mode) = match d.mask {
                Some(c) => (c.to_array(), 1.0),
                None => ([0.0; 4], 0.0),
            };
            inst.push(Instance {
                rect: [d.rect.x, d.rect.y, d.rect.w, d.rect.h],
                uv: d.uv,
                clip: [d.clip.x, d.clip.y, d.clip.right(), d.clip.bottom()],
                tint,
                params: [d.radius, d.opacity, mode, 0.0],
            });
        }
        // Pages say how many there are: past the most a buffer holds, the last are left out.
        inst.truncate(most);
        self.count = inst.len() as u32;
        if inst.len() > self.capacity {
            self.capacity = inst.len().next_power_of_two().min(most);
            self.instances = Self::alloc(device, self.capacity);
        }
        if !inst.is_empty() {
            queue.write_buffer(&self.instances, 0, bytemuck::cast_slice(&inst));
        }
        self.make_room();
        inst.len()
    }

    /// Drops the textures that were off the screen the longest when all of them are too
    /// much. Those come from the decoded images again when they are back.
    fn make_room(&mut self) {
        let bytes = |t: &GpuTexture| t.size.0 as u64 * t.size.1 as u64 * 4;
        let mut all: u64 = self.textures.values().map(bytes).sum();
        if all <= TEXTURES_MOST && self.textures.len() <= 4096 {
            return;
        }
        let mut old: Vec<(u64, u64)> =
            self.textures.iter().filter(|(_, t)| t.last_used < self.frame).map(|(id, t)| (t.last_used, *id)).collect();
        old.sort_unstable();
        for (_, id) in old {
            if all <= TEXTURES_MOST / 2 && self.textures.len() <= 2048 {
                break;
            }
            all -= self.textures.remove(&id).as_ref().map_or(0, bytes);
        }
    }

    fn upload(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, d: &ImageDraw) {
        let size = wgpu::Extent3d { width: d.width, height: d.height, depth_or_array_layers: 1 };
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("oxide image"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        write(queue, &texture, d);
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("oxide image bind group"),
            layout: &self.tex_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.sampler) },
            ],
        });
        self.textures
            .insert(d.id, GpuTexture { bind_group, texture, size: (d.width, d.height), version: d.version, last_used: self.frame });
    }

    /// Draws instance `index` (as uploaded by `prepare`) for image `id`.
    pub fn draw(&self, pass: &mut wgpu::RenderPass<'_>, globals: &wgpu::BindGroup, id: u64, index: u32) {
        let Some(t) = self.textures.get(&id).filter(|_| index < self.count) else { return };
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, globals, &[]);
        pass.set_bind_group(1, &t.bind_group, &[]);
        pass.set_vertex_buffer(0, self.instances.slice(..));
        pass.draw(0..4, index..index + 1);
    }
}

/// Uploads `d`'s pixels into `texture` (which has `d`'s size).
fn write(queue: &wgpu::Queue, texture: &wgpu::Texture, d: &ImageDraw) {
    queue.write_texture(
        wgpu::TexelCopyTextureInfo { texture, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
        &d.pixels[..(d.width * d.height * 4) as usize],
        wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4 * d.width), rows_per_image: Some(d.height) },
        wgpu::Extent3d { width: d.width, height: d.height, depth_or_array_layers: 1 },
    );
}
