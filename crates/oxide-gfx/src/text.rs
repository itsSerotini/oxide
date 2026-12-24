use std::collections::HashMap;
use std::hash::{Hash, Hasher};

use glyphon::{
    Attrs, Buffer, Family, FontSystem, Metrics, Shaping, Style, SwashCache, TextArea, TextAtlas, TextBounds, TextRenderer, Viewport,
    Weight, Wrap,
};

use crate::TextItem;

/// Which typeface family a run uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FontRole {
    /// Chrome labels: Inter / SF Pro / Segoe UI Variable.
    Ui,
    /// URLs, DevTools, perf badges: JetBrains Mono / Geist Mono / Cascadia Mono.
    Mono,
    /// A web page's `font-family` stack, resolved by [`TextSystem::resolve_family`].
    Family(u16),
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
    pub italic: bool,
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
    /// Distance from the top of the first line box to its baseline.
    pub baseline: f32,
}

/// A resolved font family.
#[derive(Debug, Clone, PartialEq, Eq)]
enum FamilyName {
    Named(String),
    Serif,
    SansSerif,
}

struct Entry {
    size: f32,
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
    /// Width-only measurements for layout (no buffer kept).
    widths: HashMap<u64, TextMetrics>,
    scratch: Option<Buffer>,
    frame: u64,
    ui_family: String,
    mono_family: String,
    /// Installed families, lower-cased → real name.
    installed: HashMap<String, String>,
    families: Vec<FamilyName>,
    family_ids: HashMap<String, u16>,
    /// Web fonts already added (kept alive, compared by address).
    web_fonts: Vec<std::sync::Arc<Vec<u8>>>,
}

const UI_FAMILIES: &[&str] = &["Inter", "Inter Variable", "SF Pro Text", "Segoe UI Variable Text", "Segoe UI", "Cantarell"];
const MONO_FAMILIES: &[&str] =
    &["JetBrains Mono", "Geist Mono", "SF Mono", "Cascadia Mono", "Cascadia Code", "Consolas", "DejaVu Sans Mono"];

/// Common web fonts that aren't installed, mapped to a close local metric match.
/// Text with larger glyphs than this, in screen px, isn't drawn: the atlas couldn't hold it.
const MAX_GLYPHS: f32 = 2048.0;

const ALIASES: &[(&str, &str)] = &[
    ("helvetica", "Arial"),
    ("helvetica neue", "Arial"),
    ("roboto", "Segoe UI"),
    ("sans", "Arial"),
    ("times", "Times New Roman"),
    ("linux libertine", "Georgia"),
    ("georgia", "Georgia"),
    ("menlo", "Consolas"),
    ("monaco", "Consolas"),
    ("sfmono-regular", "Consolas"),
    ("courier", "Courier New"),
];

impl TextSystem {
    pub fn new() -> Self {
        let font_system = FontSystem::new();
        let mut installed = HashMap::new();
        for f in font_system.db().faces() {
            for (fam, _) in &f.families {
                installed.entry(fam.to_lowercase()).or_insert_with(|| fam.clone());
            }
        }
        let pick = |wanted: &[&str], fallback: &str| -> String {
            wanted.iter().find_map(|n| installed.get(&n.to_lowercase()).cloned()).unwrap_or_else(|| fallback.to_string())
        };
        let ui_family = pick(UI_FAMILIES, "sans-serif");
        let mono_family = pick(MONO_FAMILIES, "monospace");
        tracing::info!(ui = %ui_family, mono = %mono_family, families = installed.len(), "fonts selected");
        Self {
            font_system,
            swash: SwashCache::new(),
            entries: HashMap::new(),
            widths: HashMap::new(),
            scratch: None,
            frame: 0,
            ui_family,
            mono_family,
            installed,
            families: Vec::new(),
            family_ids: HashMap::new(),
            web_fonts: Vec::new(),
        }
    }

    pub fn ui_family(&self) -> &str {
        &self.ui_family
    }

    pub fn mono_family(&self) -> &str {
        &self.mono_family
    }

    /// Adds a web font (TrueType/OpenType data) that pages call `css_family`. Returns
    /// false if it was already added or isn't a font. Stacks naming it resolve again.
    pub fn add_font(&mut self, css_family: &str, data: std::sync::Arc<Vec<u8>>) -> bool {
        if self.web_fonts.iter().any(|d| std::sync::Arc::ptr_eq(d, &data)) {
            return false;
        }
        self.web_fonts.push(data.clone());
        let ids = self.font_system.db_mut().load_font_source(glyphon::fontdb::Source::Binary(data));
        let name = ids.first().and_then(|id| self.font_system.db().face(*id)).and_then(|f| f.families.first().map(|(n, _)| n.clone()));
        let Some(name) = name else { return false };
        self.installed.insert(css_family.trim().to_lowercase(), name);
        // Stacks resolved before the font arrived may pick it now.
        self.family_ids.clear();
        true
    }

    /// Changes whenever a web font is added.
    pub fn fonts_version(&self) -> usize {
        self.web_fonts.len()
    }

    /// Resolves a CSS `font-family` stack to the first family that is installed.
    pub fn resolve_family(&mut self, stack: &[String]) -> FontRole {
        let key = stack.join(",");
        if let Some(&id) = self.family_ids.get(&key) {
            return FontRole::Family(id);
        }
        let mut chosen = None;
        for name in stack {
            let lower = name.trim().to_lowercase();
            let f = match lower.as_str() {
                "serif" | "ui-serif" => Some(FamilyName::Serif),
                "sans-serif" => Some(FamilyName::SansSerif),
                "monospace" | "ui-monospace" => Some(FamilyName::Named(self.mono_family.clone())),
                "system-ui" | "-apple-system" | "blinkmacsystemfont" | "ui-sans-serif" | "segoe ui" => {
                    Some(FamilyName::Named(self.ui_family.clone()))
                }
                "cursive" | "fantasy" | "math" | "emoji" | "fangsong" => Some(FamilyName::SansSerif),
                _ => self
                    .installed
                    .get(&lower)
                    .cloned()
                    .or_else(|| ALIASES.iter().find(|(a, _)| *a == lower).and_then(|(_, t)| self.installed.get(&t.to_lowercase()).cloned()))
                    .map(FamilyName::Named),
            };
            if f.is_some() {
                chosen = f;
                break;
            }
        }
        let fam = chosen.unwrap_or(FamilyName::Serif);
        let id = self.families.iter().position(|f| *f == fam).unwrap_or_else(|| {
            self.families.push(fam);
            self.families.len() - 1
        }) as u16;
        self.family_ids.insert(key, id);
        FontRole::Family(id)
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
        style.italic.hash(&mut h);
        h.finish()
    }

    fn shape_into(&mut self, buffer: &mut Buffer, style: &TextStyle, text: &str) -> TextMetrics {
        buffer.set_metrics(Metrics::new(style.size.max(0.1), style.line_height.max(0.1)));
        buffer.set_wrap(if style.wrap.is_some() { Wrap::WordOrGlyph } else { Wrap::None });
        buffer.set_size(style.wrap, None);
        let family = match style.role {
            FontRole::Ui => Family::Name(&self.ui_family),
            FontRole::Mono => Family::Name(&self.mono_family),
            FontRole::Family(i) => match self.families.get(i as usize) {
                Some(FamilyName::Named(n)) => Family::Name(n),
                Some(FamilyName::SansSerif) => Family::SansSerif,
                _ => Family::Serif,
            },
        };
        let attrs = Attrs::new()
            .family(family)
            .weight(Weight(style.weight))
            .style(if style.italic { Style::Italic } else { Style::Normal })
            .letter_spacing(style.tracking);
        buffer.set_text(text, &attrs, Shaping::Advanced, None);
        buffer.shape_until_scroll(&mut self.font_system, false);
        let mut width: f32 = 0.0;
        let mut lines = 0;
        let mut baseline = None;
        for run in buffer.layout_runs() {
            width = width.max(run.line_w);
            baseline.get_or_insert(run.line_y - run.line_top);
            lines += 1;
        }
        TextMetrics {
            width,
            height: style.line_height * lines.max(1) as f32,
            baseline: baseline.unwrap_or(style.line_height * 0.5 + style.size * 0.3),
        }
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
        let mut buffer = Buffer::new(&mut self.font_system, Metrics::new(style.size.max(0.1), style.line_height.max(0.1)));
        let metrics = self.shape_into(&mut buffer, style, text);
        self.entries.insert(key, Entry { buffer, metrics, size: style.size, last_used: frame });
        (TextKey(key), metrics)
    }

    pub fn measure(&mut self, style: &TextStyle, text: &str) -> TextMetrics {
        self.layout(style, text).1
    }

    /// Measures without keeping a shaped buffer: for page layout, which measures far more
    /// words than it ever paints at once.
    pub fn measure_width(&mut self, style: &TextStyle, text: &str) -> TextMetrics {
        let key = Self::key(style, text);
        if let Some(m) = self.widths.get(&key) {
            return *m;
        }
        if let Some(e) = self.entries.get(&key) {
            return e.metrics;
        }
        let mut buffer = self.scratch.take().unwrap_or_else(|| Buffer::new(&mut self.font_system, Metrics::new(16.0, 20.0)));
        let m = self.shape_into(&mut buffer, style, text);
        self.scratch = Some(buffer);
        if self.widths.len() > 200_000 {
            self.widths.clear();
        }
        self.widths.insert(key, m);
        m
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
            if e.size * scale > MAX_GLYPHS {
                return None;
            }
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
        if let Err(err) = renderer.prepare(device, queue, &mut self.font_system, atlas, viewport, areas, &mut self.swash) {
            tracing::warn!(?err, "text prepare failed");
        }
    }

    /// Advances the frame counter and drops shaping nobody has used for a while.
    pub(crate) fn end_frame(&mut self) {
        self.frame += 1;
        if self.entries.len() > 4096 {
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

#[cfg(test)]
mod web_font_tests {
    use super::*;

    #[test]
    fn web_fonts_resolve_under_their_css_name() {
        let mut ts = TextSystem::new();
        // Use an installed monospace font's file as the "web font".
        let mono = ts.mono_family().to_string();
        let path = ts.font_system.db().faces().find_map(|f| match &f.source {
            glyphon::fontdb::Source::File(p) if f.families.iter().any(|(n, _)| *n == mono) => Some(p.clone()),
            _ => None,
        });
        let Some(path) = path else { return }; // no file-backed mono font on this machine
        let data = std::sync::Arc::new(std::fs::read(path).unwrap());
        let stack = |s: &str| vec![s.to_string(), "serif".to_string()];
        let before = ts.resolve_family(&stack("Brand Code"));
        assert!(ts.add_font("Brand Code", data.clone()));
        assert!(!ts.add_font("Brand Code", data), "added once");
        let after = ts.resolve_family(&stack("Brand Code"));
        assert_ne!(before, after, "the stack now resolves to the web font");
        let style = |role| TextStyle { size: 16.0, line_height: 20.0, weight: 400, role, tracking: 0.0, wrap: None, italic: false };
        let web = ts.measure_width(&style(after), "iiii").width;
        let installed = ts.measure_width(&style(FontRole::Mono), "iiii").width;
        assert!((web - installed).abs() < 0.01, "same font, same width: {web} vs {installed}");
    }
}
