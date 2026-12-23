use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context, Result};
use glyphon::{Cache, ColorMode, Resolution, TextAtlas, TextRenderer, Viewport};
use winit::window::Window;

use crate::image::ImagePipeline;
use crate::quad::QuadPipeline;
use crate::{Color, Quad, Scene, TextSystem};

#[derive(Debug, Clone, Copy, Default)]
pub struct FrameStats {
    /// CPU time spent encoding and submitting the frame.
    pub encode_ms: f32,
    pub quads: usize,
    pub texts: usize,
    pub presented: bool,
}

/// The GPU context for one window.
pub struct Gfx {
    instance: wgpu::Instance,
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    scale: f32,
    quads: QuadPipeline,
    images: ImagePipeline,
    scratch: Vec<Quad>,
    pub text: TextSystem,
    atlas: TextAtlas,
    viewport: Viewport,
    text_renderers: Vec<TextRenderer>,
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
            .request_device(&wgpu::DeviceDescriptor { label: Some("oxide device"), ..Default::default() })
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
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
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

        let cache = Cache::new(&device);
        let viewport = Viewport::new(&device, &cache);
        let color_mode = if format.is_srgb() { ColorMode::Accurate } else { ColorMode::Web };
        let atlas = TextAtlas::with_color_mode(&device, &queue, &cache, format, color_mode);
        let quads = QuadPipeline::new(&device, format);
        let images = ImagePipeline::new(&device, format, quads.globals_layout());

        Ok(Self {
            instance,
            surface,
            device,
            queue,
            config,
            scale: window.scale_factor() as f32,
            quads,
            images,
            scratch: Vec::with_capacity(1024),
            text: TextSystem::new(),
            atlas,
            viewport,
            text_renderers: Vec::new(),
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
        self.surface.configure(&self.device, &self.config);
    }

    /// Keeps the next presented frame's pixels for [`Gfx::take_capture`].
    pub fn capture_next_frame(&mut self) {
        if !self.config.usage.contains(wgpu::TextureUsages::COPY_SRC) {
            self.config.usage |= wgpu::TextureUsages::COPY_SRC;
            self.surface.configure(&self.device, &self.config);
        }
        self.capture = true;
    }

    /// The captured frame: width, height and RGBA pixels.
    pub fn take_capture(&mut self) -> Option<(u32, u32, Vec<u8>)> {
        self.captured.take()
    }

    /// Records a copy of the frame into a buffer that can be read; also its row stride.
    fn copy_frame(&self, frame: &wgpu::Texture, encoder: &mut wgpu::CommandEncoder) -> (wgpu::Buffer, u32) {
        let stride = (frame.width() * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("oxide capture"),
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
        let bgra = matches!(self.config.format, wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb);
        let mut out = Vec::with_capacity((w * h * 4) as usize);
        for row in data.chunks(stride as usize).take(h as usize) {
            for p in row[..(w * 4) as usize].chunks(4) {
                out.extend(if bgra { [p[2], p[1], p[0], 255] } else { [p[0], p[1], p[2], 255] });
            }
        }
        Some(out)
    }

    /// Paints `scene` and presents it.
    pub fn render(&mut self, scene: &Scene, clear: Color) -> FrameStats {
        let start = Instant::now();
        let mut stats = FrameStats::default();

        let frame = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(f) => f,
            wgpu::CurrentSurfaceTexture::Suboptimal(f) => {
                self.surface.configure(&self.device, &self.config);
                f
            }
            wgpu::CurrentSurfaceTexture::Timeout | wgpu::CurrentSurfaceTexture::Occluded => {
                return stats;
            }
            wgpu::CurrentSurfaceTexture::Outdated => {
                self.surface.configure(&self.device, &self.config);
                return stats;
            }
            wgpu::CurrentSurfaceTexture::Lost => {
                match self.instance.create_surface(self.window.clone()) {
                    Ok(s) => {
                        self.surface = s;
                        self.surface.configure(&self.device, &self.config);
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

        let prepare = tracing::trace_span!("gfx.prepare").entered();
        let size = (self.config.width, self.config.height);
        self.viewport.update(&self.queue, Resolution { width: size.0, height: size.1 });

        // One instance buffer for the whole frame; remember each layer's ranges.
        self.scratch.clear();
        let mut ranges = Vec::with_capacity(scene.layers().len());
        for layer in scene.layers() {
            let a = self.scratch.len() as u32;
            self.scratch.extend_from_slice(&layer.under);
            let b = self.scratch.len() as u32;
            self.scratch.extend_from_slice(&layer.over);
            let c = self.scratch.len() as u32;
            ranges.push((a..b, b..c));
        }
        self.quads.upload(&self.device, &self.queue, &self.scratch, size, self.scale);
        self.images.prepare(&self.device, &self.queue, scene.layers().iter().flat_map(|l| l.images.iter().map(|(_, d)| d)));

        // Many layers have no text: only the others need a renderer, in order.
        for (i, layer) in scene.layers().iter().filter(|l| !l.text.is_empty()).enumerate() {
            if self.text_renderers.len() <= i {
                self.text_renderers.push(TextRenderer::new(&mut self.atlas, &self.device, wgpu::MultisampleState::default(), None));
            }
            stats.texts += layer.text.len();
            self.text.prepare(
                &mut self.text_renderers[i],
                &self.device,
                &self.queue,
                &mut self.atlas,
                &self.viewport,
                &layer.text,
                self.scale,
            );
        }
        drop(prepare);

        let _encode = tracing::trace_span!("gfx.encode").entered();
        let view = frame.texture.create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("oxide frame") });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("oxide main pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(clear.to_wgpu()), store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            let mut image_index = 0u32;
            let mut text_index = 0;
            for (i, layer) in scene.layers().iter().enumerate() {
                let (under, over) = ranges[i].clone();
                // Quads up to each image's mark, then the image, then the rest.
                let mut cursor = under.start;
                for (mark, draw) in &layer.images {
                    let end = (under.start + *mark as u32).min(under.end);
                    self.quads.draw(&mut pass, cursor..end);
                    self.images.draw(&mut pass, self.quads.globals(), draw.id, image_index);
                    image_index += 1;
                    cursor = end;
                }
                self.quads.draw(&mut pass, cursor..under.end);
                if !layer.text.is_empty() {
                    if let Err(err) = self.text_renderers[text_index].render(&self.atlas, &self.viewport, &mut pass) {
                        tracing::warn!(?err, "text render failed");
                    }
                    text_index += 1;
                }
                self.quads.draw(&mut pass, over);
            }
        }
        let copy = std::mem::take(&mut self.capture).then(|| self.copy_frame(&frame.texture, &mut encoder));
        self.queue.submit(Some(encoder.finish()));
        if let Some((buffer, stride)) = copy {
            self.captured = self.read_frame(&buffer, stride, size).map(|pixels| (size.0, size.1, pixels));
        }
        self.window.pre_present_notify();
        self.queue.present(frame);
        self.atlas.trim();
        self.text.end_frame();

        stats.quads = self.scratch.len();
        stats.presented = true;
        stats.encode_ms = start.elapsed().as_secs_f32() * 1000.0;
        stats
    }
}
