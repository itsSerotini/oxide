use std::collections::HashMap;
use std::hash::{Hash, Hasher};

use glyphon::{
    Attrs, Buffer, Family, FontSystem, Metrics, Shaping, SwashCache, TextArea, TextAtlas,
    TextBounds, TextRenderer, Viewport, Weight, Wrap,
};

use crate::TextItem;

/// Which typeface family a run uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FontRole {
    /// Chrome labels: Inter / SF Pro / Segoe UI Variable.
    Ui,
    /// URLs, DevTools, perf badges: JetBrains Mono / Geist Mono / Cascadia Mono.
    Mono,
}

/// Everything that affects shaping. Sizes are logical pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextStyle {
    pub size: f32,
    pub line_height: f32,
    pub weight: u16,
    pub role: FontRole,
    /// Letter spacing in em.
    pub tracking: f32,
    /// Wrap width; `None` lays out a single unwrapped line.
    pub wrap: Option<f32>,
}

impl TextStyle {
    pub fn wrapped(mut self, width: f32) -> Self {
        self.wrap = Some(width);
        self
    }
}

/// Handle to a shaped buffer in the [`TextSystem`] cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TextKey(u64);

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct TextMetrics {
    pub width: f32,
    pub height: f32,
}

struct Entry {
    buffer: Buffer,
    metrics: TextMetrics,
    last_used: u64,
}

/// Shaping cache. Text is shaped once and reused while it stays on screen, so steady-state
/// frames do no shaping and no string allocation.
pub struct TextSystem {
    font_system: FontSystem,
    swash: SwashCache,
    entries: HashMap<u64, Entry>,
    frame: u64,
    ui_family: String,
    mono_family: String,
}

const UI_FAMILIES: &[&str] = &[
    "Inter",
    "Inter Variable",
    "SF Pro Text",
    "Segoe UI Variable Text",
    "Segoe UI",
    "Cantarell",
];
const MONO_FAMILIES: &[&str] = &[
    "JetBrains Mono",
    "Geist Mono",
    "SF Mono",
    "Cascadia Mono",
    "Cascadia Code",
    "Consolas",
    "DejaVu Sans Mono",
];

impl TextSystem {
    pub fn new() -> Self {
        let font_system = FontSystem::new();
        let pick = |wanted: &[&str], fallback: &str| -> String {
            let db = font_system.db();
            wanted
                .iter()
                .find(|name| {
                    db.faces().any(|f| f.families.iter().any(|(fam, _)| fam == *name))
                })
                .map_or_else(|| fallback.to_string(), |s| s.to_string())
        };
        let ui_family = pick(UI_FAMILIES, "sans-serif");
        let mono_family = pick(MONO_FAMILIES, "monospace");
        tracing::info!(ui = %ui_family, mono = %mono_family, "fonts selected");
        Self {
            font_system,
            swash: SwashCache::new(),
            entries: HashMap::new(),
            frame: 0,
            ui_family,
            mono_family,
        }
    }

    pub fn ui_family(&self) -> &str {
        &self.ui_family
    }

    pub fn mono_family(&self) -> &str {
        &self.mono_family
    }

    fn key(style: &TextStyle, text: &str) -> u64 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        text.hash(&mut h);
        style.size.to_bits().hash(&mut h);
        style.line_height.to_bits().hash(&mut h);
        style.weight.hash(&mut h);
        style.role.hash(&mut h);
        style.tracking.to_bits().hash(&mut h);
        style.wrap.map(f32::to_bits).hash(&mut h);
        h.finish()
    }

    /// Shapes `text` (or reuses the cached shaping) and returns its handle and size.
    pub fn layout(&mut self, style: &TextStyle, text: &str) -> (TextKey, TextMetrics) {
        let key = Self::key(style, text);
        let frame = self.frame;
        if let Some(e) = self.entries.get_mut(&key) {
            e.last_used = frame;
            return (TextKey(key), e.metrics);
        }
        let _span = tracing::trace_span!("text.shape", len = text.len()).entered();
        let mut buffer =
            Buffer::new(&mut self.font_system, Metrics::new(style.size, style.line_height));
        buffer.set_wrap(if style.wrap.is_some() { Wrap::WordOrGlyph } else { Wrap::None });
        buffer.set_size(style.wrap, None);
        let family = match style.role {
            FontRole::Ui => &self.ui_family,
            FontRole::Mono => &self.mono_family,
        };
        let attrs = Attrs::new()
            .family(Family::Name(family))
            .weight(Weight(style.weight))
            .letter_spacing(style.tracking);
        buffer.set_text(text, &attrs, Shaping::Advanced, None);
        buffer.shape_until_scroll(&mut self.font_system, false);
        let mut width: f32 = 0.0;
        let mut lines = 0;
        for run in buffer.layout_runs() {
            width = width.max(run.line_w);
            lines += 1;
        }
        let metrics = TextMetrics { width, height: style.line_height * lines.max(1) as f32 };
        self.entries.insert(key, Entry { buffer, metrics, last_used: frame });
        (TextKey(key), metrics)
    }

    pub fn measure(&mut self, style: &TextStyle, text: &str) -> TextMetrics {
        self.layout(style, text).1
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn prepare(
        &mut self,
        renderer: &mut TextRenderer,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        atlas: &mut TextAtlas,
        viewport: &Viewport,
        items: &[TextItem],
        scale: f32,
    ) {
        let entries = &self.entries;
        let areas = items.iter().filter_map(|it| {
            let e = entries.get(&it.key.0)?;
            let c = it.clip;
            Some(TextArea {
                buffer: &e.buffer,
                left: (it.x * scale).round(),
                top: (it.y * scale).round(),
                scale,
                bounds: TextBounds {
                    left: (c.x * scale).floor() as i32,
                    top: (c.y * scale).floor() as i32,
                    right: (c.right() * scale).ceil() as i32,
                    bottom: (c.bottom() * scale).ceil() as i32,
                },
                default_color: it.color.to_glyphon(),
                custom_glyphs: &[],
            })
        });
        if let Err(err) = renderer.prepare(
            device,
            queue,
            &mut self.font_system,
            atlas,
            viewport,
            areas,
            &mut self.swash,
        ) {
            tracing::warn!(?err, "text prepare failed");
        }
    }

    /// Advances the frame counter and drops shaping nobody has used for a while.
    pub(crate) fn end_frame(&mut self) {
        self.frame += 1;
        if self.entries.len() > 1024 {
            let frame = self.frame;
            self.entries.retain(|_, e| frame - e.last_used < 240);
        }
    }
}

impl Default for TextSystem {
    fn default() -> Self {
        Self::new()
    }
}
