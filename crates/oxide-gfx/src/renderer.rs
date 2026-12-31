use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context, Result};
use glyphon::{Cache, ColorMode, Resolution, TextAtlas, TextRenderer, Viewport};
use winit::window::Window;

use crate::damage::{self, Area, Damage, Item};
use crate::image::{Behind, ImagePipeline};
use crate::quad::QuadPipeline;
use crate::{Color, Quad, Rect, Scene, Scroller, TextSystem};

#[derive(Debug, Clone, Copy, Default)]
pub struct FrameStats {
    /// CPU time spent encoding and submitting the frame.
    pub encode_ms: f32,
    pub quads: usize,
    pub texts: usize,
    /// How much of the window was painted (0 to 1); the rest of the picture stayed.
    pub painted: f32,
    pub presented: bool,
}

/// Most things in a picture that are made of what is behind them: painting stops for each.
/// The others aren't seen, or cover what they would be mixed with.
const MAX_BEHIND: usize = 200;

/// Paints scenes into textures.
struct Painter {
    device: wgpu::Device,
    queue: wgpu::Queue,
    format: wgpu::TextureFormat,
    quads: QuadPipeline,
    images: ImagePipeline,
    scratch: Vec<Quad>,
    atlas: TextAtlas,
    viewport: Viewport,
    text_renderers: Vec<TextRenderer>,
    kept: Option<Kept>,
    /// Makes a hash of what is painted that pages can't foresee.
    seed: u64,
}

/// The last picture, and what it is of.
struct Kept {
    picture: wgpu::Texture,
    /// The one before it: a moved picture is copied there, and back the next time.
    other: Option<wgpu::Texture>,
    items: Vec<Item>,
    scrollers: Vec<Scroller>,
    scale: f32,
    clear: Color,
    /// The fonts its text was shaped with.
    fonts: usize,
}

/// The GPU context for one window.
pub struct Gfx {
    instance: wgpu::Instance,
    surface: wgpu::Surface<'static>,
    painter: Painter,
    config: wgpu::SurfaceConfiguration,
    scale: f32,
    pub text: TextSystem,
    adapter_info: wgpu::AdapterInfo,
    /// Whether the next frame is to be kept, and the last one that was.
    capture: bool,
    captured: Option<(u32, u32, Vec<u8>)>,
    // Dropped last: the surface must not outlive the window.
    window: Arc<Window>,
}

impl Gfx {
    pub async fn new(window: Arc<Window>) -> Result<Self> {
        let size = window.inner_size();
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_with_display_handle(Box::new(window.clone())));
        let surface = instance.create_surface(window.clone()).context("create surface")?;
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                compatible_surface: Some(&surface),
                force_fallback_adapter: false,
                ..Default::default()
            })
            .await
            .context("no suitable GPU adapter")?;
        let adapter_info = adapter.get_info();
        tracing::info!(name = %adapter_info.name, backend = ?adapter_info.backend, "GPU adapter");
        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor {
                label: Some("oxide device"),
                // (By default the blocks memory is taken in are made for games: 230 MB for a small page.)
                memory_hints: wgpu::MemoryHints::MemoryUsage,
                ..Default::default()
            })
            .await
            .context("request device")?;

        let caps = surface.get_capabilities(&adapter);
        // Composite in sRGB space like the web platform does: prefer a non-sRGB view.
        let format = caps
            .formats
            .iter()
            .copied()
            .find(|f| matches!(f, wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Rgba8Unorm))
            .unwrap_or(caps.formats[0]);
        // Vsync-paced: animations run at the display refresh rate (120 Hz+ where available).
        let present_mode = wgpu::PresentMode::Fifo;
        let alpha_mode = if caps.alpha_modes.contains(&wgpu::CompositeAlphaMode::Opaque) {
            wgpu::CompositeAlphaMode::Opaque
        } else {
            caps.alpha_modes[0]
        };
        // The picture is kept between frames and copied to the window. Where that can't be,
        // each frame is painted from nothing.
        let copy = caps.usages & wgpu::TextureUsages::COPY_DST;
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | copy,
            format,
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode,
            alpha_mode,
            view_formats: vec![],
            desired_maximum_frame_latency: 1,
            color_space: wgpu::SurfaceColorSpace::Auto,
        };
        surface.configure(&device, &config);
        tracing::info!(?format, ?present_mode, "surface configured");

        Ok(Self {
            instance,
            surface,
            painter: Painter::new(device, queue, format),
            config,
            scale: window.scale_factor() as f32,
            text: TextSystem::new(),
            adapter_info,
            capture: false,
            captured: None,
            window,
        })
    }

    pub fn adapter_info(&self) -> &wgpu::AdapterInfo {
        &self.adapter_info
    }

    pub fn scale(&self) -> f32 {
        self.scale
    }

    /// Size in logical pixels.
    pub fn logical_size(&self) -> (f32, f32) {
        (self.config.width as f32 / self.scale, self.config.height as f32 / self.scale)
    }

    pub fn resize(&mut self, width: u32, height: u32, scale: f32) {
        self.scale = scale;
        if width == 0 || height == 0 {
            return;
        }
        self.config.width = width;
        self.config.height = height;
        self.surface.configure(&self.painter.device, &self.config);
    }

    /// Keeps the next presented frame's pixels for [`Gfx::take_capture`].
    pub fn capture_next_frame(&mut self) {
        if !self.config.usage.contains(wgpu::TextureUsages::COPY_SRC) {
            self.config.usage |= wgpu::TextureUsages::COPY_SRC;
            self.surface.configure(&self.painter.device, &self.config);
        }
        self.capture = true;
    }

    /// The captured frame: width, height and RGBA pixels.
    pub fn take_capture(&mut self) -> Option<(u32, u32, Vec<u8>)> {
        self.captured.take()
    }

    /// Lets go of the pictures that the last frame didn't show.
    pub fn trim_images(&mut self) {
        self.painter.images.trim();
    }

    /// Paints `scene` and presents it.
    pub fn render(&mut self, scene: &Scene, clear: Color) -> FrameStats {
        let start = Instant::now();
        let mut stats = FrameStats::default();

        let frame = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(f) => f,
            wgpu::CurrentSurfaceTexture::Suboptimal(f) => {
                self.surface.configure(&self.painter.device, &self.config);
                f
            }
            wgpu::CurrentSurfaceTexture::Timeout | wgpu::CurrentSurfaceTexture::Occluded => {
                return stats;
            }
            wgpu::CurrentSurfaceTexture::Outdated => {
                self.surface.configure(&self.painter.device, &self.config);
                return stats;
            }
            wgpu::CurrentSurfaceTexture::Lost => {
                match self.instance.create_surface(self.window.clone()) {
                    Ok(s) => {
                        self.surface = s;
                        self.surface.configure(&self.painter.device, &self.config);
                    }
                    Err(err) => tracing::error!(?err, "surface recreation failed"),
                }
                return stats;
            }
            wgpu::CurrentSurfaceTexture::Validation => {
                tracing::error!("surface validation error");
                return stats;
            }
        };

        let size = (self.config.width, self.config.height);
        let mut encoder;
        if self.config.usage.contains(wgpu::TextureUsages::COPY_DST) && frame.texture.format() == self.painter.format {
            let picture;
            (encoder, picture) = self.painter.next(&mut self.text, scene, size, self.scale, clear, &mut stats);
            encoder.copy_texture_to_texture(picture.as_image_copy(), frame.texture.as_image_copy(), picture.size());
        } else {
            let all = Damage::all(size).areas;
            self.painter.images.begin_frame();
            self.painter.groups(&mut self.text, scene, self.scale, &mut HashMap::new());
            encoder = self.painter.encoder();
            self.painter.paint(&mut encoder, &mut self.text, scene, (&all, None), &frame.texture, size, self.scale, clear, &mut stats);
        }
        let copy = std::mem::take(&mut self.capture).then(|| self.painter.copy_frame(&frame.texture, &mut encoder));
        self.painter.queue.submit(Some(encoder.finish()));
        if let Some((buffer, stride)) = copy {
            self.captured = self.painter.read_frame(&buffer, stride, size).map(|pixels| (size.0, size.1, pixels));
        }
        self.window.pre_present_notify();
        self.painter.queue.present(frame);
        self.painter.atlas.trim();
        self.text.end_frame();

        stats.presented = true;
        stats.encode_ms = start.elapsed().as_secs_f32() * 1000.0;
        stats
    }
}

impl Painter {
    fn new(device: wgpu::Device, queue: wgpu::Queue, format: wgpu::TextureFormat) -> Self {
        let cache = Cache::new(&device);
        let viewport = Viewport::new(&device, &cache);
        let color_mode = if format.is_srgb() { ColorMode::Accurate } else { ColorMode::Web };
        let atlas = TextAtlas::with_color_mode(&device, &queue, &cache, format, color_mode);
        let quads = QuadPipeline::new(&device, format);
        let images = ImagePipeline::new(&device, format, quads.globals_layout());
        let scratch = Vec::with_capacity(1024);
        let seed = std::hash::BuildHasher::hash_one(&std::hash::RandomState::new(), 0);
        Self { device, queue, format, quads, images, scratch, atlas, viewport, text_renderers: Vec::new(), kept: None, seed }
    }

    fn encoder(&self) -> wgpu::CommandEncoder {
        self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("oxide frame") })
    }

    fn picture(&self, (width, height): (u32, u32)) -> wgpu::Texture {
        self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("oxide picture"),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: self.format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        })
    }

    /// Paints the pictures of `scene`'s groups that aren't there yet. `numbers` gets one
    /// for what is in each.
    fn groups(&mut self, text: &mut TextSystem, scene: &Scene, scale: f32, numbers: &mut HashMap<u64, u64>) {
        if !scene.groups.is_empty() {
            self.images.coarse = crate::scene::coarseness(scene, scale, self.device.limits().max_texture_dimension_2d);
            self.paint_groups(text, scene, scale, numbers);
        }
        self.images.trim_groups();
    }

    fn paint_groups(&mut self, text: &mut TextSystem, scene: &Scene, scale: f32, numbers: &mut HashMap<u64, u64>) {
        let side = self.device.limits().max_texture_dimension_2d;
        for g in &scene.groups {
            if numbers.len() >= crate::scene::MAX_GROUPS {
                return;
            }
            let (scale, size) = crate::scene::raster(g.size, scale * g.by * self.images.coarse, side);
            self.paint_groups(text, &g.scene, scale, numbers);
            let mut items = Vec::new();
            damage::items(&g.scene, text, scale, self.seed, numbers, &mut items);
            // (Text looks different when other fonts are there.)
            let number = damage::number(&items, size, scale, self.seed ^ text.fonts_version() as u64);
            numbers.insert(g.id, number);
            // Pictures in it stay, painted again or not.
            g.scene.layers().iter().flat_map(|l| &l.images).for_each(|(_, d)| self.images.seen(d.id));
            let Some(picture) = self.images.target(&self.device, g.id, size, number) else { continue };
            // On its own: what is uploaded for it goes in the same places as for others.
            let mut encoder = self.encoder();
            let all = Damage::all(size).areas;
            let stats = &mut FrameStats::default();
            self.paint(&mut encoder, text, &g.scene, (&all, None), &picture, size, scale, Color::TRANSPARENT, stats);
            self.queue.submit(Some(encoder.finish()));
        }
    }

    /// Records what makes the last picture into one of `scene`, and returns it.
    fn next(
        &mut self,
        text: &mut TextSystem,
        scene: &Scene,
        size: (u32, u32),
        scale: f32,
        clear: Color,
        stats: &mut FrameStats,
    ) -> (wgpu::CommandEncoder, wgpu::Texture) {
        self.images.begin_frame();
        let mut numbers = HashMap::new();
        self.groups(text, scene, scale, &mut numbers);
        let mut encoder = self.encoder();
        let mut kept = self.kept.take().filter(|k| (k.picture.width(), k.picture.height()) == size);
        let mut items = Vec::new();
        damage::items(scene, text, scale, self.seed, &numbers, &mut items);
        // A see-through window's areas can't be wiped by painting over them.
        let usable = kept.as_mut().filter(|k| k.scale == scale && k.clear == clear && clear.a >= 1.0 && k.fonts == text.fonts_version());
        let mut damage = match &usable {
            Some(k) => damage::compare((&k.items, &k.scrollers), (&items, &scene.scrollers), size, scale),
            None => Damage::all(size),
        };
        let draws = scene.layers().iter().flat_map(|l| &l.images);
        let through = draws.filter(|(_, d)| d.behind == Some(Behind::Seen)).filter_map(|(_, d)| d.area(scale, size));
        let through: Vec<Area> = through.take(MAX_BEHIND).collect();
        damage.with_whole(&through, size);
        if let Some(k) = usable.filter(|_| !damage.moved.is_empty()) {
            let to = k.other.take().unwrap_or_else(|| self.picture(size));
            let mut copy = |a: Area, (dx, dy): (i32, i32)| {
                let at = |x: u32, y: u32, texture| wgpu::TexelCopyTextureInfo {
                    texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d { x, y, z: 0 },
                    aspect: wgpu::TextureAspect::All,
                };
                let from = at(a.x0.saturating_add_signed(-dx), a.y0.saturating_add_signed(-dy), &k.picture);
                let extent = wgpu::Extent3d { width: a.x1 - a.x0, height: a.y1 - a.y0, depth_or_array_layers: 1 };
                encoder.copy_texture_to_texture(from, at(a.x0, a.y0, &to), extent);
            };
            // What moved, and all that is around it.
            damage.moved.iter().for_each(|m| copy(m.to, m.by));
            damage.stays(size).into_iter().for_each(|a| copy(a, (0, 0)));
            k.other = Some(std::mem::replace(&mut k.picture, to));
        }
        let (picture, other) = match kept {
            Some(k) => (k.picture, k.other),
            None => (self.picture(size), None),
        };
        if !damage.areas.is_empty() {
            self.paint(&mut encoder, text, scene, (&damage.areas, Some(&items)), &picture, size, scale, clear, stats);
        }
        let fonts = text.fonts_version();
        self.kept = Some(Kept { picture: picture.clone(), other, items, scrollers: scene.scrollers.clone(), scale, clear, fonts });
        (encoder, picture)
    }

    /// Records a copy of the frame into a buffer that can be read; also its row stride.
    fn copy_frame(&self, frame: &wgpu::Texture, encoder: &mut wgpu::CommandEncoder) -> (wgpu::Buffer, u32) {
        let stride = (frame.width() * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("oxide copy"),
            size: stride as u64 * frame.height() as u64,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let layout = wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(stride), rows_per_image: None };
        encoder.copy_texture_to_buffer(frame.as_image_copy(), wgpu::TexelCopyBufferInfo { buffer: &buffer, layout }, frame.size());
        (buffer, stride)
    }

    /// Waits for the copy and unpacks it.
    fn read_frame(&self, buffer: &wgpu::Buffer, stride: u32, (w, h): (u32, u32)) -> Option<Vec<u8>> {
        buffer.slice(..).map_async(wgpu::MapMode::Read, |_| {});
        self.device.poll(wgpu::PollType::wait_indefinitely()).ok()?;
        let data = buffer.slice(..).get_mapped_range().ok()?;
        let bgra = matches!(self.format, wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb);
        let mut out = Vec::with_capacity((w * h * 4) as usize);
        for row in data.chunks(stride as usize).take(h as usize) {
            for p in row[..(w * 4) as usize].chunks(4) {
                out.extend(if bgra { [p[2], p[1], p[0], 255] } else { [p[0], p[1], p[2], 255] });
            }
        }
        Some(out)
    }

    /// Records the painting of `areas` of `scene` into `picture`. With the scene's `items`,
    /// those elsewhere are left out.
    #[allow(clippy::too_many_arguments)]
    fn paint(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        text: &mut TextSystem,
        scene: &Scene,
        (areas, items): (&[Area], Option<&[Item]>),
        picture: &wgpu::Texture,
        size: (u32, u32),
        scale: f32,
        clear: Color,
        stats: &mut FrameStats,
    ) {
        let prepare = tracing::trace_span!("gfx.prepare").entered();
        self.viewport.update(&self.queue, Resolution { width: size.0, height: size.1 });
        let whole = areas == [Area::all(size)];
        // Asked once for each item, in the order of `damage::items`.
        let mut next = items.filter(|_| !whole).map(|i| i.iter());
        let mut wanted = || next.as_mut().is_none_or(|n| n.next().is_none_or(|i| i.in_any(areas)));

        // One instance buffer for the whole frame, and what to draw in order.
        enum Step {
            Quads(std::ops::Range<u32>),
            Image(u64, u32),
            /// What is behind it, this blurred.
            Behind(Area, f32, u32),
            /// Mixed with what is behind it.
            Mixed(Area, u64, u32),
            Text(usize),
        }
        let mut steps = Vec::new();
        // (Not every window's picture can be read.)
        let mut readable = if picture.usage().contains(wgpu::TextureUsages::COPY_SRC) { MAX_BEHIND } else { 0 };
        let mut images = Vec::new();
        let mut texts = Vec::new();
        self.scratch.clear();
        // Wipes an area before it is painted again.
        self.scratch.push(Quad::rect(Rect::new(-1.0, -1.0, size.0 as f32 / scale + 2.0, size.1 as f32 / scale + 2.0), clear));
        for layer in scene.layers() {
            let mut start = self.scratch.len() as u32;
            let mut marked = layer.images.iter().peekable();
            for i in 0..=layer.under.len() {
                while let Some((_, d)) = marked.next_if(|(mark, _)| *mark <= i) {
                    // The cache keeps what is on the screen, painted again or not.
                    self.images.seen(d.id);
                    if wanted() {
                        let end = self.scratch.len() as u32;
                        steps.push(Step::Quads(start..end));
                        let index = images.len() as u32;
                        match (d.behind, d.area(scale, size)) {
                            (None, _) => steps.push(Step::Image(d.id, index)),
                            (Some(Behind::Mixed(_)), Some(_)) if readable == 0 => steps.push(Step::Image(d.id, index)),
                            (Some(_), Some(_)) if readable == 0 => {}
                            (Some(how), Some(area)) => {
                                readable -= 1;
                                steps.push(match how {
                                    Behind::Seen => Step::Behind(area, d.filter.map_or(0.0, |f| f.blur * scale), index),
                                    Behind::Mixed(_) => Step::Mixed(area.grown(size), d.id, index),
                                });
                            }
                            (Some(_), None) => {}
                        }
                        images.push(d);
                        start = end;
                    }
                }
                if let Some(q) = layer.under.get(i)
                    && wanted()
                {
                    self.scratch.push(*q);
                }
            }
            steps.push(Step::Quads(start..self.scratch.len() as u32));
            texts.clear();
            texts.extend(layer.text.iter().filter(|_| wanted()).copied());
            // Many layers have no text: only the others need a renderer.
            if !texts.is_empty() {
                let i = steps.iter().filter(|s| matches!(s, Step::Text(_))).count();
                if self.text_renderers.len() <= i {
                    self.text_renderers.push(TextRenderer::new(&mut self.atlas, &self.device, wgpu::MultisampleState::default(), None));
                }
                stats.texts += texts.len();
                text.prepare(&mut self.text_renderers[i], &self.device, &self.queue, &mut self.atlas, &self.viewport, &texts, scale);
                steps.push(Step::Text(i));
            }
            let start = self.scratch.len() as u32;
            self.scratch.extend(layer.over.iter().filter(|_| wanted()));
            steps.push(Step::Quads(start..self.scratch.len() as u32));
        }
        self.quads.upload(&self.device, &self.queue, &self.scratch, size, scale);
        self.images.prepare((&self.device, &self.queue), images.into_iter(), (scale, size), self.quads.globals());
        drop(prepare);

        let _encode = tracing::trace_span!("gfx.encode").entered();
        let view = &picture.create_view(&wgpu::TextureViewDescriptor::default());
        let begin = |encoder: &mut wgpu::CommandEncoder, load, a: &Area| {
            let mut pass = encoder
                .begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("oxide main pass"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations { load, store: wgpu::StoreOp::Store },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                })
                .forget_lifetime();
            if !whole {
                pass.set_scissor_rect(a.x0, a.y0, a.x1 - a.x0, a.y1 - a.y0);
            }
            pass
        };
        let load = if whole { wgpu::LoadOp::Clear(clear.to_wgpu()) } else { wgpu::LoadOp::Load };
        let mut pass = begin(encoder, load, areas.first().unwrap_or(&Area::all(size)));
        for a in areas {
            if !whole {
                pass.set_scissor_rect(a.x0, a.y0, a.x1 - a.x0, a.y1 - a.y0);
                self.quads.draw(&mut pass, 0..1);
            }
            for step in &steps {
                match step {
                    Step::Quads(range) => self.quads.draw(&mut pass, range.clone()),
                    Step::Image(id, index) => self.images.draw(&mut pass, self.quads.globals(), *id, *index),
                    Step::Behind(..) | Step::Mixed(..) => {
                        // It is read, so nothing can be painted there for as long.
                        let (part, seen) = match step {
                            Step::Behind(of, blur, _) => (of.within(a).map(|_| *of), Some(*blur)),
                            Step::Mixed(of, ..) => (of.within(a), None),
                            _ => continue,
                        };
                        let Some(part) = part else { continue };
                        drop(pass);
                        let globals = self.quads.globals();
                        let copy = self.images.copy(&self.device, encoder, (picture, &part), seen, globals);
                        pass = begin(encoder, wgpu::LoadOp::Load, a);
                        match step {
                            Step::Behind(_, _, index) => self.images.draw_behind(&mut pass, globals, copy, *index),
                            Step::Mixed(_, id, index) => self.images.draw_mixed(&mut pass, globals, copy, (*id, *index)),
                            _ => {}
                        }
                    }
                    Step::Text(i) => {
                        if let Err(err) = self.text_renderers[*i].render(&self.atlas, &self.viewport, &mut pass) {
                            tracing::warn!(?err, "text render failed");
                        }
                    }
                }
            }
        }
        stats.quads = self.scratch.len() - 1;
        stats.painted = areas.iter().map(Area::pixels).sum::<u64>() as f32 / Area::all(size).pixels().max(1) as f32;
    }
}

/// Paints without a window, to measure and to compare pictures.
pub struct Offscreen {
    painter: Painter,
    target: Option<wgpu::Texture>,
    size: (u32, u32),
    pub scale: f32,
    pub text: TextSystem,
    pub adapter: String,
}

impl Offscreen {
    /// `software`: without the GPU, for how it would be on a very slow one. `None`: there
    /// is none to use.
    pub async fn new(width: u32, height: u32, scale: f32, software: bool) -> Option<Self> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let options = wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            force_fallback_adapter: software,
            ..Default::default()
        };
        let adapter = instance.request_adapter(&options).await.ok()?;
        let (device, queue) = adapter.request_device(&wgpu::DeviceDescriptor::default()).await.ok()?;
        let format = wgpu::TextureFormat::Bgra8Unorm;
        let adapter = adapter.get_info().name;
        let size = (width, height);
        Some(Self { painter: Painter::new(device, queue, format), target: None, size, scale, text: TextSystem::new(), adapter })
    }

    /// Paints `scene` and waits until the GPU is done with it. `encode_ms` in the stats is
    /// without the waiting.
    pub fn render(&mut self, scene: &Scene, clear: Color) -> FrameStats {
        let start = Instant::now();
        let mut stats = FrameStats::default();
        let (encoder, picture) = self.painter.next(&mut self.text, scene, self.size, self.scale, clear, &mut stats);
        self.target = Some(picture);
        self.painter.queue.submit(Some(encoder.finish()));
        stats.encode_ms = start.elapsed().as_secs_f32() * 1000.0;
        self.painter.atlas.trim();
        self.text.end_frame();
        stats.presented = self.painter.device.poll(wgpu::PollType::wait_indefinitely()).is_ok();
        stats
    }

    /// Lets go of the pictures that the last frame didn't show.
    pub fn trim_images(&mut self) {
        self.painter.images.trim();
    }

    /// Paints the next frame from nothing.
    pub fn forget(&mut self) {
        self.painter.kept = None;
    }

    /// The pixels (RGBA) of the last frame.
    pub fn pixels(&self) -> Option<Vec<u8>> {
        let mut encoder = self.painter.device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        let (buffer, stride) = self.painter.copy_frame(self.target.as_ref()?, &mut encoder);
        self.painter.queue.submit(Some(encoder.finish()));
        self.painter.read_frame(&buffer, stride, self.size)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Cut, FontRole, ImageDraw, TextItem, TextStyle};

    struct Random(u64);

    impl Random {
        fn below(&mut self, n: u32) -> u32 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((self.0 >> 33) as u32) % n
        }

        fn color(&mut self) -> Color {
            let a = [1.0, 1.0, 0.5][self.below(3) as usize];
            Color::rgba(self.below(256) as f32 / 255.0, self.below(256) as f32 / 255.0, self.below(256) as f32 / 255.0, a)
        }
    }

    /// Something on a page of 300 by 2000 px, or fixed over it.
    #[derive(Clone)]
    struct Thing {
        at: (f32, f32),
        fixed: bool,
        clip: Option<Rect>,
        what: What,
    }

    #[derive(Clone)]
    enum What {
        Quad(Quad),
        Text(TextStyle, String, Color),
        Image(ImageDraw),
    }

    fn thing(r: &mut Random) -> Thing {
        let part = |r: &mut Random| r.below(4) as f32 * 0.25;
        let at = (r.below(280) as f32 + part(r), r.below(2000) as f32 + part(r));
        let (w, h) = (4.0 + r.below(120) as f32 + part(r), 2.0 + r.below(90) as f32 + part(r));
        let rect = Rect::new(0.0, 0.0, w, h);
        let (c, c2, corner) = (r.color(), r.color(), r.below(12) as f32);
        let what = match r.below(11) {
            10 => What::Quad(Quad::sides(rect, [corner; 4], [3.0, 1.0, 6.0, 0.0], [true, r.below(2) == 0, false, true], c)),
            9 => {
                let hole = (rect.translate(r.below(9) as f32 - 4.0, 3.0), [corner + 1.0; 4]);
                What::Quad(Quad::inset(rect, [corner; 4], hole, r.below(9) as f32, c))
            }
            0 | 1 => What::Quad(Quad::rect(rect, c)),
            2 => What::Quad(Quad::rect(rect, c).radius(corner).border(1.0 + r.below(3) as f32 * 0.5, c2)),
            3 => What::Quad(Quad::rect(rect, c).radius(corner).gradient_v(c2)),
            4 => What::Quad(Quad::shadow(rect, corner, 1.0 + r.below(20) as f32, c)),
            // What is behind it, blurred or in other colours.
            5 if r.below(3) == 0 => {
                let mut matrix = crate::Filter::PLAIN;
                matrix.swap(0, r.below(3) as usize);
                let blur = [0.0, 3.0, 12.0][r.below(3) as usize];
                What::Image(ImageDraw {
                    behind: Some(Behind::Seen),
                    filter: Some(crate::Filter { matrix, blur, fade: None }),
                    radii: [[0.0, 9.0][r.below(2) as usize]; 4],
                    ..picture(0, 1, |_, _| [0; 4], Rect::new(0.0, 0.0, w, h))
                })
            }
            5 => What::Image(ImageDraw {
                behind: None,
                id: 1 + r.below(3) as u64,
                version: 0,
                width: 2,
                height: 2,
                pixels: [255u8, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 90, 90, 90, 90].into(),
                rect,
                uv: [0.0, 0.0, 1.0 + r.below(3) as f32, 1.0],
                clip: Rect::EVERYTHING,
                round: rect,
                cut: Cut::NONE,
                radii: [corner; 4],
                opacity: 1.0,
                mask: (r.below(3) == 0).then_some(c),
                filter: None,
                turn: None,
            }),
            _ => {
                let size = 8.0 + r.below(40) as f32;
                let role = if r.below(2) == 0 { FontRole::Ui } else { FontRole::Mono };
                let style = TextStyle {
                    size,
                    line_height: size,
                    weight: 400,
                    role,
                    tracking: 0.0,
                    wrap: None,
                    italic: r.below(3) == 0,
                    features: 0,
                };
                What::Text(style, ["Hello fj", "A\u{0301}\u{0302}\u{0303}gy", "ÅÇ|_", "words"][r.below(4) as usize].into(), c)
            }
        };
        let clip = (r.below(3) == 0).then(|| Rect::new(at.0 + part(r), at.1 + 5.0, w * 0.7, h * 0.7));
        Thing { at, fixed: r.below(12) == 0, clip, what }
    }

    fn add_scrolled(
        scene: &mut Scene,
        text: &mut TextSystem,
        things: &[Thing],
        scroller: Scroller,
        back: Option<Color>,
        base_layer: usize,
    ) {
        let (frame, scroll) = (scroller.area, scroller.at);
        if let Some(c) = back {
            scene.layer(base_layer).under.push(Quad::rect(frame, c));
        }
        scene.scrollers.push(scroller);
        for (i, t) in things.iter().enumerate() {
            let (dx, dy) = if t.fixed {
                (frame.x - (t.at.0 - t.at.0 % 100.0), frame.y - (t.at.1 - t.at.1 % 100.0))
            } else {
                (frame.x - scroll.0, frame.y - scroll.1)
            };
            let (x, y) = (t.at.0 + dx, t.at.1 + dy);
            let clip = t.clip.map_or(frame, |c| c.translate(dx, dy).intersect(&frame));
            let layer = scene.layer(base_layer + i * 4 / things.len());
            match &t.what {
                What::Quad(q) => layer.under.push(q.at(x, y).clip(clip)),
                What::Image(d) => layer.images.push((
                    layer.under.len(),
                    ImageDraw {
                        rect: d.rect.translate(x, y),
                        round: d.round.translate(x, y),
                        cut: d.cut.translate(x, y),
                        clip,
                        ..d.clone()
                    },
                )),
                What::Text(style, words, color) => {
                    let key = text.layout(style, words).0;
                    layer.text.push(TextItem { key, x, y, clip, color: *color });
                }
            }
        }
    }

    fn build(scene: &mut Scene, text: &mut TextSystem, things: &[Thing], scroll: f32, frame: Rect) {
        scene.clear();
        add_scrolled(scene, text, things, Scroller { id: 9, area: frame, at: (0.0, scroll) }, Some(Color::WHITE), 0);
    }

    /// The colours of a 64 x 64 window with `scene` in it.
    fn paint(gfx: &mut Offscreen, scene: &Scene) -> impl Fn(usize, usize) -> [u8; 4] + use<> {
        gfx.render(scene, Color::WHITE);
        let p = gfx.pixels().unwrap();
        move |x, y| p[(y * 64 + x) * 4..][..4].try_into().unwrap()
    }

    fn picture(id: u64, side: u32, at: impl Fn(u32, u32) -> [u8; 4], rect: Rect) -> ImageDraw {
        let pixels: Vec<u8> = (0..side * side).flat_map(|i| at(i % side, i / side)).collect();
        let (uv, clip) = ([0.0, 0.0, 1.0, 1.0], Rect::EVERYTHING);
        let pixels = pixels.into();
        ImageDraw {
            id,
            version: 0,
            width: side,
            height: side,
            pixels,
            rect,
            uv,
            clip,
            round: rect,
            cut: Cut::NONE,
            radii: [0.0; 4],
            opacity: 1.0,
            mask: None,
            filter: None,
            turn: None,
            behind: None,
        }
    }

    #[test]
    fn shrunk_pictures_corners_and_inner_shadows() {
        let _one = ALONE.lock().unwrap_or_else(|e| e.into_inner());
        let Some(mut gfx) = pollster::block_on(Offscreen::new(64, 64, 1.0, true)) else { return };
        let all = Rect::new(0.0, 0.0, 64.0, 64.0);
        let mut scene = Scene::default();
        // One white line in sixteen: read by a few pixels only, it would come and go.
        let lines = |x: u32, _| if x.is_multiple_of(16) { [255; 4] } else { [0, 0, 0, 255] };
        let mut lined = picture(1, 1024, lines, all);
        scene.layer(0).images.push((0, lined.clone()));
        let at = paint(&mut gfx, &scene);
        for x in 1..63 {
            assert!((12..20).contains(&at(x, 9)[0]), "{x}: {:?}", at(x, 9));
        }
        let full = 1024 * 1024 * 4;
        assert_eq!(gfx.painter.images.held(), full * 4 / 3 - 1);
        // Another frame of it goes in the same texture, small copies and all.
        lined.version = 1;
        lined.pixels = [200, 200, 200, 255].repeat(full as usize / 4).into();
        scene.clear();
        scene.layer(0).images.push((0, lined));
        assert_eq!(paint(&mut gfx, &scene)(30, 30)[0], 200);
        assert_eq!((gfx.painter.images.held(), gfx.painter.images.count()), (full * 4 / 3 - 1, 1));

        // The other side doesn't show at the edges, and corners are cut off where they are.
        let two = |x: u32, _| if x == 0 { [255, 0, 0, 255] } else { [0, 0, 255, 255] };
        let mut two = picture(2, 2, two, all);
        two.radii = [32.0, 0.0, 0.0, 0.0];
        scene.clear();
        scene.layer(0).images.push((0, two));
        let at = paint(&mut gfx, &scene);
        assert_eq!((at(0, 40), at(63, 40)), ([255, 0, 0, 255], [0, 0, 255, 255]));
        assert_eq!((at(1, 1), at(62, 1), at(1, 62)), ([255; 4], [0, 0, 255, 255], [255, 0, 0, 255]));
        // What isn't shown any more is let go.
        gfx.trim_images();
        assert_eq!(gfx.painter.images.count(), 1);

        // An inner shadow: dark at the edges, nothing in the middle or outside.
        scene.clear();
        let hole = (Rect::new(14.0, 14.0, 36.0, 36.0), [0.0; 4]);
        scene.layer(0).under.push(Quad::inset(Rect::new(4.0, 4.0, 56.0, 56.0), [0.0; 4], hole, 4.0, Color::BLACK));
        let at = paint(&mut gfx, &scene);
        assert_eq!((at(5, 32)[0], at(32, 32)[0], at(2, 32)[0]), (0, 255, 255));
        assert!((100..156).contains(&at(14, 32)[0]), "{:?}", at(14, 32));
    }

    /// A scene with `inside` in a picture of its own, 32 by 16 px, turned by `m` and put at
    /// (x, y).
    fn grouped(scene: &mut Scene, id: u64, m: [f32; 4], (x, y): (f32, f32), inside: impl FnOnce(&mut Scene)) {
        scene.begin_group();
        inside(scene);
        let (inner, size) = (scene.end_group(), (32.0, 16.0));
        let turn = Some(crate::Turn { m, by: 1.0 });
        let rect = Rect::new(x, y, size.0, size.1);
        let clip = Rect::EVERYTHING;
        let d = ImageDraw { id, turn, clip, pixels: [].into(), ..picture(id, 1, |_, _| [0; 4], rect) };
        let mark = scene.layer(0).under.len();
        scene.layer(0).images.push((mark, d));
        scene.groups.push(crate::Group { id, scene: inner, size, by: 1.0 });
    }

    #[test]
    fn sides_of_a_border_meet_in_its_corners() {
        let _one = ALONE.lock().unwrap_or_else(|e| e.into_inner());
        let Some(mut gfx) = pollster::block_on(Offscreen::new(64, 64, 1.0, true)) else { return };
        let mut scene = Scene::default();
        let (red, blue) = (Color::rgba(1.0, 0.0, 0.0, 1.0), Color::rgba(0.0, 0.0, 1.0, 1.0));
        let (r, b, w) = ([255, 0, 0, 255], [0, 0, 255, 255], [255; 4]);
        let (box_, top) = (Rect::new(0.0, 0.0, 40.0, 40.0), [true, false, false, false]);
        // A ring that is red at the top.
        scene.layer(0).under.push(Quad::sides(box_, [20.0; 4], [4.0; 4], top, red));
        scene.layer(0).under.push(Quad::sides(box_, [20.0; 4], [4.0; 4], top.map(|t| !t), blue));
        let at = paint(&mut gfx, &scene);
        assert_eq!((at(20, 1), at(1, 20), at(38, 20), at(20, 38)), (r, b, b, b));
        assert_eq!((at(1, 1), at(20, 20), at(20, 5), at(10, 4), at(4, 10)), (w, w, w, r, b));
        // Wide ones without anything between them are triangles.
        scene.clear();
        scene.layer(0).under.push(Quad::sides(box_, [0.0; 4], [20.0; 4], top, red));
        let at = paint(&mut gfx, &scene);
        assert_eq!((at(20, 1), at(4, 1), at(20, 17), at(4, 8), at(20, 22)), (r, r, r, w, w));
    }

    #[test]
    fn groups_are_painted_apart_and_turned() {
        let _one = ALONE.lock().unwrap_or_else(|e| e.into_inner());
        let Some(mut gfx) = pollster::block_on(Offscreen::new(64, 64, 1.0, true)) else { return };
        let mut scene = Scene::default();
        let (red, blue) = (Color::rgba(1.0, 0.0, 0.0, 1.0), Color::rgba(0.0, 0.0, 1.0, 0.5));
        let left = Rect::new(0.0, 0.0, 16.0, 16.0);
        let both = |s: &mut Scene| {
            s.layer(0).under.push(Quad::rect(left, red));
            s.layer(0).under.push(Quad::rect(left.translate(16.0, 0.0), blue));
        };
        // A quarter turn: its left is at the top, its top on the right.
        grouped(&mut scene, 1 << 60, [0.0, 1.0, -1.0, 0.0], (40.0, 8.0), both);
        let at = paint(&mut gfx, &scene);
        assert_eq!((at(25, 9), at(38, 22), at(41, 9)), ([255, 0, 0, 255], [255, 0, 0, 255], [255; 4]));
        assert!((126..=129).contains(&at(38, 26)[0]) && at(38, 26)[2] == 255, "half see-through: {:?}", at(38, 26));
        assert_eq!((at(23, 9), at(30, 7), at(30, 41)), ([255; 4], [255; 4], [255; 4]));
        let took = |gfx: &mut Offscreen, scene: &Scene| gfx.render(scene, Color::WHITE).painted;
        assert_eq!(took(&mut gfx, &scene), 0.0, "nothing changed");
        // Another thing in it is seen, and one in a group in it.
        let mut inner = |third: Color| {
            scene.clear();
            grouped(&mut scene, 1 << 60, [0.0, 1.0, -1.0, 0.0], (40.0, 8.0), |s| {
                both(s);
                grouped(s, 1 << 61, [-1.0, 0.0, 0.0, 1.0], (32.0, 0.0), |s| s.layer(0).under.push(Quad::rect(left, third)));
            });
            paint(&mut gfx, &scene)(30, 30)
        };
        assert_eq!((inner(red), inner(Color::BLACK)), ([255, 0, 0, 255], [0, 0, 0, 255]));
        // An eighth of a turn, with smooth edges.
        let (s, white) = (0.5f32.sqrt(), Color::rgba(0.0, 0.0, 0.0, 1.0));
        scene.clear();
        grouped(&mut scene, 1 << 60, [s, s, -s, s], (32.0, 10.0), |s| s.layer(0).under.push(Quad::rect(left.inset(1.0), white)));
        let at = paint(&mut gfx, &scene);
        assert_eq!((at(32, 20)[0], at(26, 12)[0], at(38, 12)[0]), (0, 255, 255));
        let edge = (24..32).filter(|x| (20..236).contains(&at(*x, 18)[0])).count();
        assert!((1..=3).contains(&edge), "{edge}");
        gfx.trim_images();
        assert_eq!(gfx.painter.images.count(), 1);
    }

    #[test]
    fn groups_are_seen_through_filters() {
        let _one = ALONE.lock().unwrap_or_else(|e| e.into_inner());
        let Some(mut gfx) = pollster::block_on(Offscreen::new(64, 64, 1.0, true)) else { return };
        let mut seen = |filter: crate::Filter| {
            let mut scene = Scene::default();
            let red = Color::rgba(1.0, 0.0, 0.0, 1.0);
            grouped(&mut scene, 1 << 60, [1.0, 0.0, 0.0, 1.0], (16.0, 16.0), |s| {
                s.layer(0).under.push(Quad::rect(Rect::new(8.0, 0.0, 16.0, 16.0), red));
            });
            scene.layer(0).images[0].1.filter = Some(filter);
            let at = paint(&mut gfx, &scene);
            [at(32, 24), at(23, 24), at(12, 24)]
        };
        let plain = crate::Filter { matrix: crate::Filter::PLAIN, blur: 0.0, fade: None };
        assert_eq!(seen(plain), [[255, 0, 0, 255], [255; 4], [255; 4]]);
        // Red becomes green.
        let mut matrix = [[0.0; 4]; 3];
        matrix[1][0] = 1.0;
        assert_eq!(seen(crate::Filter { matrix, ..plain })[0], [0, 255, 0, 255]);
        // A mask hides the left side of it.
        let stops = [(0.0, 0.0), (0.5, 0.0), (0.5, 1.0), (1.0, 1.0)];
        let fade = Some(crate::Fade { line: [1.0, 0.0, 0.0], stops });
        assert_eq!(seen(crate::Filter { fade, ..plain })[0], [255, 0, 0, 255]);
        let fade = Some(crate::Fade { line: [-1.0, 0.0, 1.0], stops });
        assert_eq!(seen(crate::Filter { fade, ..plain })[0], [255; 4]);
        // Soft edges reach over the box.
        let [middle, beside, far] = seen(crate::Filter { blur: 2.0, ..plain });
        assert!(middle[1] < 40 && (60..240).contains(&beside[1]) && far[1] > 250, "{middle:?} {beside:?} {far:?}");
    }

    #[test]
    fn what_is_behind_is_blurred_and_mixed() {
        let _one = ALONE.lock().unwrap_or_else(|e| e.into_inner());
        let Some(mut gfx) = pollster::block_on(Offscreen::new(64, 64, 1.0, true)) else { return };
        let (red, half) = (Color::rgba(1.0, 0.0, 0.0, 1.0), Color::rgba(0.5, 0.5, 0.5, 1.0));
        let plain = crate::Filter { matrix: crate::Filter::PLAIN, blur: 0.0, fade: None };
        // Red on the left, white on the right, and a box over the middle.
        let mut scene = Scene::default();
        scene.layer(0).under.push(Quad::rect(Rect::new(0.0, 0.0, 32.0, 64.0), red));
        let seen = |filter| ImageDraw {
            behind: Some(Behind::Seen),
            filter: Some(filter),
            ..picture(5, 1, |_, _| [0; 4], Rect::new(16.0, 16.0, 32.0, 32.0))
        };
        scene.layer(0).images.push((1, seen(crate::Filter { blur: 5.0, ..plain })));
        let at = paint(&mut gfx, &scene);
        assert_eq!((at(30, 8), at(33, 8)), ([255, 0, 0, 255], [255; 4]), "around it nothing changes");
        assert!((90..165).contains(&at(32, 32)[1]) && at(18, 32)[1] < 30 && at(46, 32)[1] > 225, "{:?}", at(32, 32));
        let mut matrix = [[0.0; 4]; 3];
        matrix[2][0] = 1.0;
        scene.layer(0).images[0].1 = seen(crate::Filter { matrix, ..plain });
        assert_eq!(paint(&mut gfx, &scene)(20, 32), [0, 0, 255, 255]);
        // Grey over red and white, mixed.
        let mut mixed = |how| {
            scene.clear();
            scene.layer(0).under.push(Quad::rect(Rect::new(0.0, 0.0, 32.0, 64.0), red));
            grouped(&mut scene, 1 << 60, [1.0, 0.0, 0.0, 1.0], (16.0, 16.0), |s| {
                s.layer(0).under.push(Quad::rect(Rect::new(0.0, 0.0, 32.0, 32.0), half));
            });
            let (mark, d) = &mut scene.layer(0).images[0];
            (*mark, d.filter, d.behind) = (1, Some(plain), Some(Behind::Mixed(how)));
            let at = paint(&mut gfx, &scene);
            assert_eq!((at(8, 24), at(56, 24)), ([255, 0, 0, 255], [255; 4]));
            let near = |[r, g, b, _]: [u8; 4]| [r, g, b].map(|v| ((v as f32 / 51.0).round() * 51.0) as u8);
            (near(at(24, 24)), near(at(40, 24)))
        };
        use crate::Blend;
        let grey = [153; 3];
        assert_eq!(mixed(Blend::Multiply), ([153, 0, 0], grey));
        assert_eq!(mixed(Blend::Screen), ([255, 153, 153], [255; 3]));
        assert_eq!(mixed(Blend::Darken), ([153, 0, 0], grey));
        assert_eq!(mixed(Blend::PlusLighter), ([255, 153, 153], [255; 3]));
        // As bright as what is behind it, without its colour.
        assert_eq!(mixed(Blend::Color), ([51; 3], [255; 3]));
    }

    #[test]
    fn groups_that_are_too_much_are_coarser() {
        let _one = ALONE.lock().unwrap_or_else(|e| e.into_inner());
        let Some(mut gfx) = pollster::block_on(Offscreen::new(64, 64, 1.0, true)) else { return };
        let red = Color::rgba(1.0, 0.0, 0.0, 1.0);
        // 100 pictures of 16 MB.
        let mut scene = Scene::default();
        for i in 0..100 {
            let size = (2000.0, 2000.0);
            scene.begin_group();
            scene.layer(0).under.push(Quad::rect(Rect::new(0.0, 0.0, 1000.0, 2000.0), red));
            let (inner, id) = (scene.end_group(), 1 << 60 | i);
            let turn = Some(crate::Turn { m: [0.0, 1.0, -1.0, 0.0], by: 1.0 });
            let rect = Rect::new(50.0, -980.0, size.0, size.1);
            let d = ImageDraw { id, turn, clip: Rect::EVERYTHING, pixels: [].into(), ..picture(id, 1, |_, _| [0; 4], rect) };
            scene.layer(0).images.push((0, d));
            scene.groups.push(crate::Group { id, scene: inner, size, by: 1.0 });
        }
        let at = paint(&mut gfx, &scene);
        assert_eq!((at(20, 5), at(20, 40), at(60, 5)), ([255, 0, 0, 255], [255; 4], [255; 4]), "each is where it was");
        assert!(gfx.painter.images.held() <= crate::scene::GROUPS_MOST);
        // The next ones take their place at once.
        scene.groups.iter_mut().for_each(|g| g.id += 1000);
        scene.layer(0).images.iter_mut().for_each(|(_, d)| d.id += 1000);
        let _ = paint(&mut gfx, &scene);
        assert!(gfx.painter.images.held() <= 2 * crate::scene::GROUPS_MOST);
        scene.clear();
        let _ = paint(&mut gfx, &scene);
        assert!(gfx.painter.images.held() <= crate::scene::GROUPS_MOST);
    }

    /// Scrolls and changes random scenes; each picture made from the last one has to be
    /// the one painted from nothing.
    #[test]
    fn kept_pictures_are_like_new_ones() {
        let seeds = std::env::var("OXIDE_SEEDS").ok().and_then(|s| s.parse().ok()).unwrap_or(12);
        // On one thread: Windows' software renderer (`d3d10warp.dll`) crashes when several
        // devices of one process paint at the same time.
        let list: Vec<u64> = (0..seeds).collect();
        compare_pictures(&list);
        compare_nested_pictures(&list);
    }

    /// (See [`kept_pictures_are_like_new_ones`]: only one test paints at a time.)
    static ALONE: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn compare_pictures(seeds: &[u64]) {
        let _one = ALONE.lock().unwrap_or_else(|e| e.into_inner());
        let (w, h, frames) = (330, 260, seeds.len() as u32 * 14);
        let make = || pollster::block_on(Offscreen::new(w, h, 1.0, true));
        let Some((mut kept, mut new)) = make().zip(make()) else { return };
        let (mut scene, mut stayed) = (Scene::default(), 0);
        for &seed in seeds {
            let r = &mut Random(seed);
            let scale = [1.0, 1.0, 1.25, 1.5][r.below(4) as usize];
            (kept.scale, new.scale) = (scale, scale);
            let frame = Rect::new(8.0, 12.0, 240.0, 150.0);
            let mut things: Vec<Thing> = (0..5 + r.below(150)).map(|_| thing(r)).collect();
            let mut scroll = 0.0f32;
            for step in 0..14 {
                match r.below(6) {
                    0 => scroll = r.below(1800) as f32,
                    1..=3 => scroll = (scroll + (r.below(81) as f32 - 30.0) * if r.below(2) == 0 { 1.0 } else { 0.8 }).clamp(0.0, 1800.0),
                    _ => {}
                }
                if r.below(3) == 0 {
                    let (i, j) = (r.below(things.len() as u32) as usize, r.below(things.len() as u32) as usize);
                    match r.below(4) {
                        0 => things[i] = thing(r),
                        1 => things.swap(i, j),
                        2 => things.insert(i, thing(r)),
                        _ if things.len() > 2 => drop(things.remove(i)),
                        _ => {}
                    }
                }
                build(&mut scene, &mut kept.text, &things, scroll, frame);
                let clear = Color::rgba(0.2, 0.3, 0.4, 1.0);
                stayed += (kept.render(&scene, clear).painted < 1.0) as u32;
                build(&mut scene, &mut new.text, &things, scroll, frame);
                new.forget();
                new.render(&scene, clear);
                let (a, b) = (kept.pixels().unwrap(), new.pixels().unwrap());
                let wrong = a.iter().zip(&b).position(|(a, b)| a.abs_diff(*b) > 2);
                if let Some(i) = wrong {
                    let (x, y, count) = (i as u32 / 4 % w, i as u32 / 4 / w, a.iter().zip(&b).filter(|(a, b)| a.abs_diff(**b) > 2).count());
                    panic!("seed {seed}, step {step}, scale {scale}: {count} values differ, the first at {x}, {y}: {} for {}", a[i], b[i]);
                }
            }
        }
        assert!(stayed >= frames / 4, "only {stayed} frames kept any of the last");
    }

    /// An inner scrolling part inside an outer one, both moving at once with various offsets
    /// (vertical, horizontal, diagonal, opposite, and fractional).
    fn compare_nested_pictures(seeds: &[u64]) {
        let _one = ALONE.lock().unwrap_or_else(|e| e.into_inner());
        let (w, h, frames) = (330, 260, seeds.len() as u32 * 14);
        let make = || pollster::block_on(Offscreen::new(w, h, 1.0, true));
        let Some((mut kept, mut new)) = make().zip(make()) else { return };
        let (mut scene, mut stayed) = (Scene::default(), 0);
        for &seed in seeds {
            let r = &mut Random(seed ^ 0x51a7_cafe);
            let scale = [1.0, 1.0, 1.25, 1.5][r.below(4) as usize];
            (kept.scale, new.scale) = (scale, scale);
            let outer = Rect::new(8.0, 12.0, 240.0, 180.0);
            let inner = match r.below(4) {
                0 => Rect::new(56.0, 44.0, 120.0, 96.0),
                1 => Rect::new(8.0, 44.0, 110.0, 100.0),
                2 => Rect::new(48.5, 36.5, 131.0, 101.0),
                _ => Rect::new(28.0, 24.0, 196.0, 148.0),
            };
            let inner_back = [Some(Color::WHITE), Some(Color::rgba(0.95, 0.95, 1.0, 0.6)), None][r.below(3) as usize];
            let inner_layer = if seed.is_multiple_of(2) { 4 } else { 0 };
            let mut outer_things: Vec<Thing> = (0..5 + r.below(80)).map(|_| thing(r)).collect();
            let mut inner_things: Vec<Thing> = (0..5 + r.below(60)).map(|_| thing(r)).collect();
            let (mut s_out, mut s_in) = ((0.0f32, 0.0f32), (0.0f32, 0.0f32));
            let delta = |r: &mut Random| {
                let d = r.below(61) as f32 - 30.0;
                if r.below(5) == 0 { d * 0.8 } else { d }
            };
            for step in 0..14 {
                // Move both at once with varied vertical, horizontal, and diagonal steps.
                match r.below(5) {
                    0 => {
                        s_out.1 = (s_out.1 + delta(r)).clamp(0.0, 1800.0);
                        s_in.1 = (s_in.1 + delta(r)).clamp(0.0, 1800.0);
                    }
                    1 => {
                        s_out.0 = (s_out.0 + delta(r)).clamp(0.0, 200.0);
                        s_in.0 = (s_in.0 + delta(r)).clamp(0.0, 200.0);
                    }
                    2 => {
                        s_out = ((s_out.0 + delta(r)).clamp(0.0, 200.0), (s_out.1 + delta(r)).clamp(0.0, 1800.0));
                        s_in = ((s_in.0 + delta(r)).clamp(0.0, 200.0), (s_in.1 + delta(r)).clamp(0.0, 1800.0));
                    }
                    3 => {
                        // Outer moves far (small kept strip), inner moves a little (larger kept area).
                        s_out.1 = (s_out.1 + 100.0).rem_euclid(1800.0);
                        s_in.1 = (s_in.1 + 8.0).clamp(0.0, 1800.0);
                    }
                    _ => {
                        s_out.1 = (s_out.1 - 12.0).clamp(0.0, 1800.0);
                        s_in.1 = (s_in.1 + 16.0).clamp(0.0, 1800.0);
                    }
                }
                if r.below(3) == 0 {
                    let list = if r.below(2) == 0 { &mut outer_things } else { &mut inner_things };
                    let (i, j) = (r.below(list.len() as u32) as usize, r.below(list.len() as u32) as usize);
                    match r.below(4) {
                        0 => list[i] = thing(r),
                        1 => list.swap(i, j),
                        2 => list.insert(i, thing(r)),
                        _ if list.len() > 2 => drop(list.remove(i)),
                        _ => {}
                    }
                }
                let build_both = |scene: &mut Scene, text: &mut TextSystem| {
                    scene.clear();
                    add_scrolled(scene, text, &outer_things, Scroller { id: 1, area: outer, at: s_out }, Some(Color::WHITE), 0);
                    add_scrolled(scene, text, &inner_things, Scroller { id: 2, area: inner, at: s_in }, inner_back, inner_layer);
                };
                let clear = Color::rgba(0.2, 0.3, 0.4, 1.0);
                build_both(&mut scene, &mut kept.text);
                stayed += (kept.render(&scene, clear).painted < 1.0) as u32;
                build_both(&mut scene, &mut new.text);
                new.forget();
                new.render(&scene, clear);
                let (a, b) = (kept.pixels().unwrap(), new.pixels().unwrap());
                let wrong = a.iter().zip(&b).position(|(a, b)| a.abs_diff(*b) > 2);
                if let Some(i) = wrong {
                    let (x, y, count) = (i as u32 / 4 % w, i as u32 / 4 / w, a.iter().zip(&b).filter(|(a, b)| a.abs_diff(**b) > 2).count());
                    panic!(
                        "nested seed {seed}, step {step}, scale {scale}, s_out {s_out:?}, s_in {s_in:?}: {count} values differ, the first at {x}, {y}: {} for {}",
                        a[i], b[i]
                    );
                }
            }
        }
        assert!(stayed >= frames / 4, "nested: only {stayed} frames kept any of the last");
    }
}
