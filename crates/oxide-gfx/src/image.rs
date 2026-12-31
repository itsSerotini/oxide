//! Textured quads for images, CSS background images and masks, with a GPU texture cache
//! keyed by the image's id.

use std::collections::HashMap;
use std::sync::Arc;

use crate::{Color, Cut, Rect};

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
    /// A rounded rectangle that cuts it off too, unless its corners (top left, top right,
    /// bottom right, bottom left) are all square.
    pub round: Rect,
    pub radii: [f32; 4],
    /// Another one: that of what is around it.
    pub cut: Cut,
    pub opacity: f32,
    /// Mask mode: the image's alpha cuts out this colour.
    pub mask: Option<Color>,
    /// What its colours become, and how blurred it is. Only of a turned one.
    pub filter: Option<Filter>,
    /// It is the picture of a [`Group`](crate::Group) with this id, turned.
    pub turn: Option<Turn>,
}

/// What changes the picture of a group.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Filter {
    /// What red, green and blue become: how much of each of them, and what is added.
    pub matrix: [[f32; 4]; 3],
    /// The standard deviation, in the group's own px.
    pub blur: f32,
    pub fade: Option<Fade>,
}

/// A mask over the picture of a group.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fade {
    /// How far along something is: its share of the picture's width times the first, that of
    /// its height times the second, and the third.
    pub line: [f32; 3],
    /// Places on that line, and how much is seen there.
    pub stops: [(f32, f32); 4],
}

impl Fade {
    fn floats(fade: Option<Fade>) -> [[f32; 4]; 3] {
        let Some(Fade { line: [x, y, more], stops }) = fade else { return [[0.0; 4]; 3] };
        [[x, y, more, 1.0], stops.map(|s| s.0), stops.map(|s| s.1)]
    }
}

impl Filter {
    /// Colours stay as they are.
    pub const PLAIN: [[f32; 4]; 3] = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0]];
}

/// How the picture of a group is shown.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Turn {
    /// What is (x, y) from its corner is (m0·x + m2·y, m1·x + m3·y) from the corner of the
    /// draw's `rect`, which has the picture's size.
    pub m: [f32; 4],
    /// How many of its pixels go on one of the screen's.
    pub by: f32,
}

impl Turn {
    /// Its pixels are the screen's.
    fn is_square(&self) -> bool {
        self.by == 1.0 && self.m.iter().all(|v| [0.0, 1.0, -1.0].contains(v))
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default, bytemuck::Pod, bytemuck::Zeroable)]
struct Instance {
    rect: [f32; 4],
    uv: [f32; 4],
    clip: [f32; 4],
    tint: [f32; 4],
    params: [f32; 4],
    round: [f32; 4],
    radii: [f32; 4],
    turn: [f32; 4],
    cut: [[f32; 4]; 2],
    colors: [[f32; 4]; 3],
    fade: [[f32; 4]; 3],
}

/// Pictures drawn at less than one over this of their size are read from smaller copies
/// (mipmaps): otherwise some of their pixels would be left out, others as they move.
const SHRUNK: f32 = 1.5;

const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

/// How many bytes of images stay on the GPU (more only while that much is on the screen).
const TEXTURES_MOST: u64 = 256 << 20;

impl ImageDraw {
    /// Where it is, whatever cuts it off.
    pub fn bounds(&self) -> Rect {
        let Some(Turn { m: [a, b, c, d], .. }) = self.turn else { return self.rect };
        let Rect { x, y, w, h } = self.rect;
        let (across, down) = ([0.0, a * w, c * h, a * w + c * h], [0.0, b * w, d * h, b * w + d * h]);
        let least = |v: [f32; 4]| v.into_iter().fold(f32::INFINITY, f32::min);
        let most = |v: [f32; 4]| v.into_iter().fold(f32::NEG_INFINITY, f32::max);
        Rect::new(x + least(across), y + least(down), most(across) - least(across), most(down) - least(down))
    }

    /// How many of its pixels go on one of the screen's, as a power of two: which mipmap
    /// it is read from. 0 for none.
    fn level(&self, scale: f32) -> f32 {
        let [u0, v0, u1, v1] = self.uv;
        let x = (u1 - u0).abs() * self.width as f32 / (self.rect.w * scale);
        let y = (v1 - v0).abs() * self.height as f32 / (self.rect.h * scale);
        let by = x.max(y);
        if by > SHRUNK && by.is_finite() { by.log2().min(16.0) } else { 0.0 }
    }

    /// Whether all its pixels are there, and it isn't larger than a texture can be.
    fn is_whole(&self, side: u32) -> bool {
        let bytes = self.width as u64 * self.height as u64 * 4;
        bytes > 0 && self.width.max(self.height) <= side && self.pixels.len() as u64 >= bytes
    }
}

struct GpuTexture {
    bind_group: wgpu::BindGroup,
    texture: wgpu::Texture,
    size: (u32, u32),
    /// How many sizes of it there are.
    levels: u32,
    version: u64,
    /// The frame it was last on the screen.
    last_used: u64,
}

/// What a texture takes, with its smaller copies.
fn bytes(t: &GpuTexture) -> u64 {
    let side = |v: u32, level: u32| u64::from((v >> level).max(1));
    (0..t.levels.min(32)).map(|l| side(t.size.0, l) * side(t.size.1, l) * 4).sum()
}

pub(crate) struct ImagePipeline {
    pipeline: wgpu::RenderPipeline,
    /// Makes a mipmap from the next larger one.
    halve: wgpu::RenderPipeline,
    tex_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    instances: wgpu::Buffer,
    capacity: usize,
    /// Instances uploaded for this frame.
    count: u32,
    textures: HashMap<u64, GpuTexture>,
    frame: u64,
    /// What groups are painted in.
    format: wgpu::TextureFormat,
    /// How much coarser than wanted groups are painted, so that there is room for all.
    pub coarse: f32,
}

const ATTRS: [wgpu::VertexAttribute; 16] = wgpu::vertex_attr_array![0 => Float32x4, 1 => Float32x4, 2 => Float32x4, 3 => Float32x4, 4 => Float32x4, 5 => Float32x4, 6 => Float32x4, 7 => Float32x4, 8 => Float32x4, 9 => Float32x4, 10 => Float32x4, 11 => Float32x4, 12 => Float32x4, 13 => Float32x4, 14 => Float32x4, 15 => Float32x4];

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
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("oxide mipmap shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("mip.wgsl").into()),
        });
        let halve = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("oxide mipmap pipeline"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                targets: &[Some(FORMAT.into())],
                compilation_options: Default::default(),
            }),
            primitive: Default::default(),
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
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            ..Default::default()
        });
        let capacity = 64;
        let instances = Self::alloc(device, capacity);
        Self {
            pipeline,
            halve,
            tex_layout,
            sampler,
            instances,
            capacity,
            count: 0,
            textures: HashMap::new(),
            frame: 0,
            format,
            coarse: 1.0,
        }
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
            t.last_used = self.frame;
        }
    }

    /// Another frame begins.
    pub fn begin_frame(&mut self) {
        self.frame += 1;
    }

    /// Where to paint the picture of group `id`, unless there is one of this size and
    /// version.
    pub fn target(&mut self, device: &wgpu::Device, id: u64, size: (u32, u32), version: u64) -> Option<wgpu::TextureView> {
        let frame = self.frame;
        if let Some(t) = self.textures.get_mut(&id).filter(|t| t.size == size) {
            t.last_used = frame;
            return (std::mem::replace(&mut t.version, version) != version).then(|| t.texture.create_view(&Default::default()));
        }
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("oxide group"),
            size: wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: self.format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let view = texture.create_view(&Default::default());
        let bind_group = self.bind(device, &view);
        self.textures.insert(id, GpuTexture { bind_group, texture, size, levels: 1, version, last_used: frame });
        Some(view)
    }

    /// Uploads instance data and any textures not yet on the GPU.
    pub fn prepare<'a>(
        &mut self,
        (device, queue): (&wgpu::Device, &wgpu::Queue),
        draws: impl Iterator<Item = &'a ImageDraw>,
        scale: f32,
        globals: &wgpu::BindGroup,
    ) -> usize {
        let side = device.limits().max_texture_dimension_2d;
        let most = device.limits().max_buffer_size as usize / std::mem::size_of::<Instance>();
        let mut inst = Vec::new();
        for d in draws {
            if let Some(turn) = d.turn {
                inst.push(self.turned(d, turn, scale, side));
                continue;
            }
            let level = d.level(scale);
            let whole = d.is_whole(side);
            if let Some(t) = self.textures.get(&d.id) {
                let changed = t.version != d.version;
                if t.size != (d.width, d.height) || (level > 0.0 && t.levels < 2 && t.size != (1, 1)) || (changed && !whole) {
                    self.textures.remove(&d.id);
                } else if changed {
                    // Same size: write the new content into the texture we have.
                    write(queue, &t.texture, d);
                    self.halve(device, queue, &t.texture, globals);
                    self.textures.entry(d.id).and_modify(|t| t.version = d.version);
                }
            }
            if !self.textures.contains_key(&d.id) {
                if !whole {
                    // Keep indices aligned with a fully transparent draw.
                    inst.push(Instance::default());
                    continue;
                }
                self.upload(device, queue, d, level > 0.0, globals);
            }
            if let Some(t) = self.textures.get_mut(&d.id) {
                t.last_used = self.frame;
            }
            let tiled = |axis: usize| [d.uv[axis], d.uv[axis + 2]].iter().any(|v| !(0.0..=1.0).contains(v));
            let (tint, mode) = match d.mask {
                Some(c) => (c.to_array(), 1.0),
                None => ([0.0; 4], 0.0),
            };
            inst.push(Instance {
                rect: [d.rect.x, d.rect.y, d.rect.w, d.rect.h],
                uv: d.uv,
                clip: [d.clip.x, d.clip.y, d.clip.right(), d.clip.bottom()],
                tint,
                params: [d.opacity, mode, level, f32::from(tiled(0)) + 2.0 * f32::from(tiled(1))],
                round: [d.round.x, d.round.y, d.round.w, d.round.h],
                radii: d.radii,
                turn: [1.0, 0.0, 0.0, 1.0],
                cut: d.cut.floats(),
                colors: Filter::PLAIN,
                fade: Fade::floats(None),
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

    /// The picture of a group, painted before.
    fn turned(&mut self, d: &ImageDraw, turn: Turn, scale: f32, side: u32) -> Instance {
        let Some(t) = self.textures.get_mut(&d.id) else { return Instance::default() };
        t.last_used = self.frame;
        // Its last pixels may be more than it was to be.
        let (by, px) = crate::scene::raster((d.rect.w, d.rect.h), scale * turn.by * self.coarse, side);
        let (mut x, mut y) = (d.rect.x, d.rect.y);
        if turn.is_square() {
            // Sharp: each of its pixels on one of the screen's.
            (x, y) = ((x * scale).round() / scale, (y * scale).round() / scale);
        }
        Instance {
            rect: [x, y, px.0 as f32 / by, px.1 as f32 / by],
            uv: [0.0, 0.0, 1.0, 1.0],
            clip: [d.clip.x, d.clip.y, d.clip.right(), d.clip.bottom()],
            // (2 and 3 are an image and a mask through a filter.)
            params: match d.filter {
                Some(f) => [d.opacity, if d.mask.is_some() { 3.0 } else { 2.0 }, f.blur * by, 0.0],
                None => [d.opacity, if d.mask.is_some() { 1.0 } else { 0.0 }, 0.0, 0.0],
            },
            tint: d.mask.map_or([0.0; 4], Color::to_array),
            colors: d.filter.map_or(Filter::PLAIN, |f| f.matrix),
            fade: Fade::floats(d.filter.and_then(|f| f.fade)),
            turn: turn.m,
            cut: d.cut.floats(),
            ..Instance::default()
        }
    }

    /// Drops what the last frame didn't show.
    pub fn trim(&mut self) {
        let frame = self.frame;
        self.textures.retain(|_, t| t.last_used >= frame);
    }

    /// Drops the pictures of groups that this frame doesn't show, if they are too much with
    /// the others.
    pub fn trim_groups(&mut self) {
        let of_group = |t: &GpuTexture| !t.texture.usage().contains(wgpu::TextureUsages::COPY_DST);
        let all: u64 = self.textures.values().filter(|t| of_group(t)).map(bytes).sum();
        if all > crate::scene::GROUPS_MOST {
            let frame = self.frame;
            self.textures.retain(|_, t| !of_group(t) || t.last_used >= frame);
        }
    }

    /// How many bytes the textures take.
    #[cfg(test)]
    pub(crate) fn held(&self) -> u64 {
        self.textures.values().map(bytes).sum()
    }

    #[cfg(test)]
    pub(crate) fn count(&self) -> usize {
        self.textures.len()
    }

    /// Drops the textures that were off the screen the longest when all of them are too
    /// much. Those come from the decoded images again when they are back.
    fn make_room(&mut self) {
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

    /// Makes the smaller copies of `texture` from its first.
    fn halve(&self, device: &wgpu::Device, queue: &wgpu::Queue, texture: &wgpu::Texture, globals: &wgpu::BindGroup) {
        if texture.mip_level_count() < 2 {
            return;
        }
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("oxide mipmaps") });
        let view = |level| {
            texture.create_view(&wgpu::TextureViewDescriptor { base_mip_level: level, mip_level_count: Some(1), ..Default::default() })
        };
        for level in 1..texture.mip_level_count() {
            let from = self.bind(device, &view(level - 1));
            let to = view(level);
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("oxide mipmap"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &to,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
                })],
                ..Default::default()
            });
            pass.set_pipeline(&self.halve);
            pass.set_bind_group(0, globals, &[]);
            pass.set_bind_group(1, &from, &[]);
            pass.draw(0..3, 0..1);
        }
        queue.submit([encoder.finish()]);
    }

    fn bind(&self, device: &wgpu::Device, view: &wgpu::TextureView) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("oxide image bind group"),
            layout: &self.tex_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(view) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.sampler) },
            ],
        })
    }

    fn upload(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, d: &ImageDraw, small: bool, globals: &wgpu::BindGroup) {
        let levels = if small { d.width.max(d.height).ilog2() + 1 } else { 1 };
        let mut usage = wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST;
        if levels > 1 {
            usage |= wgpu::TextureUsages::RENDER_ATTACHMENT;
        }
        let size = wgpu::Extent3d { width: d.width, height: d.height, depth_or_array_layers: 1 };
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("oxide image"),
            size,
            mip_level_count: levels,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: FORMAT,
            usage,
            view_formats: &[],
        });
        write(queue, &texture, d);
        self.halve(device, queue, &texture, globals);
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let bind_group = self.bind(device, &view);
        self.textures
            .insert(d.id, GpuTexture { bind_group, texture, size: (d.width, d.height), levels, version: d.version, last_used: self.frame });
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
        &d.pixels[..d.width as usize * d.height as usize * 4],
        wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4 * d.width), rows_per_image: Some(d.height) },
        wgpu::Extent3d { width: d.width, height: d.height, depth_or_array_layers: 1 },
    );
}
