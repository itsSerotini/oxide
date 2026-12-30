use std::collections::HashMap;
use std::hash::{Hash, Hasher};

use glyphon::{
    Attrs, Buffer, Family, FontSystem, Metrics, Shaping, Style, SwashCache, TextArea, TextAtlas, TextBounds, TextRenderer, Viewport,
    Weight, Wrap,
};

use crate::{Rect, TextItem};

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
        // (There may be no room at all.)
        self.wrap = Some(width.max(1.0));
        self
    }
}

/// Handle to a shaped buffer in the [`TextSystem`] cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TextKey(pub(crate) u64);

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

/// The fonts pages get where they name none, or only a kind (empty: Oxide's choice).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PageFonts {
    pub serif: String,
    pub sans: String,
    pub mono: String,
}

struct Entry {
    size: f32,
    buffer: Buffer,
    metrics: TextMetrics,
    last_used: u64,
    /// Where its glyphs can be, from its top-left corner (worked out when asked for).
    ink: Option<Ink>,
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
    /// What the user chose for the window instead of them.
    own_ui: Option<String>,
    own_mono: Option<String>,
    page_fonts: std::sync::Arc<PageFonts>,
    /// New whenever the window's or the pages' fonts are.
    version: usize,
    /// Installed families, lower-cased → real name.
    installed: HashMap<String, String>,
    /// Web fonts: what pages call them, lower-cased → the name they have here.
    web: HashMap<String, String>,
    families: Vec<FamilyName>,
    family_ids: HashMap<String, u16>,
    /// Web fonts already added (kept alive, compared by address).
    web_fonts: Vec<std::sync::Arc<Vec<u8>>>,
    /// The box around all of each font's glyphs, in em: left, bottom, right, top.
    boxes: HashMap<glyphon::fontdb::ID, [f32; 4]>,
}

/// Where a text's glyphs can be, from its top-left corner: at least as large as what they
/// paint.
#[derive(Clone, Copy, Default)]
pub(crate) struct Ink {
    pub rect: Rect,
    /// Where the glyphs that aren't on the line (accents on letters) are from there, the
    /// highest and the lowest.
    pub raised: (f32, f32),
    /// The height of its lines.
    pub height: f32,
}

/// For fonts that don't say.
const TYPICAL_BOX: [f32; 4] = [-0.5, -0.5, 1.5, 1.2];

/// The box around all glyphs of a font, in em (its `head` table).
fn glyph_box(data: &[u8], offset: u32) -> Option<[f32; 4]> {
    let u16_at = |i: usize| Some(u16::from_be_bytes(data.get(i..i + 2)?.try_into().ok()?));
    let start = offset as usize;
    let tables = u16_at(start.checked_add(4)?)? as usize;
    let table = (0..tables).map(|i| start + 12 + i * 16).find(|&i| data.get(i..i + 4) == Some(b"head"))?;
    let head = u32::from_be_bytes(data.get(table + 8..table + 12)?.try_into().ok()?) as usize;
    let em = u16_at(head.checked_add(18)?)?.max(1) as f32;
    let side = |i: usize| Some((u16_at(head + 36 + i * 2)? as i16) as f32 / em);
    let b = [side(0)?, side(1)?, side(2)?, side(3)?];
    (b[0] < b[2] && b[1] < b[3]).then_some(b)
}

/// The pixels a clip lets text through to: left, top, right, bottom.
fn bounds(c: &Rect, scale: f32) -> TextBounds {
    TextBounds {
        left: (c.x * scale + NUDGE).floor() as i32,
        top: (c.y * scale + NUDGE).floor() as i32,
        right: (c.right() * scale - NUDGE).ceil() as i32,
        bottom: (c.bottom() * scale - NUDGE).ceil() as i32,
    }
}

/// Whether any line of a text is drawn. One that isn't in its clip is left out, even if
/// some of its glyphs reach into it.
pub(crate) fn has_lines(ink: &Ink, y: f32, clip: &Rect, scale: f32) -> bool {
    let (b, top) = (bounds(clip, scale), on_pixel(y * scale));
    clip.w > 0.0 && clip.h > 0.0 && top <= b.bottom as f32 && b.top as f32 <= top + ink.height * scale
}

/// Puts what is computed to be just beside the middle of a pixel, or its edge, always on
/// the same side of it.
const NUDGE: f32 = 1.0 / 1024.0;

/// The nearest whole pixel: the same one wherever the text is scrolled to.
fn on_pixel(v: f32) -> f32 {
    (v + 0.5 + NUDGE).floor()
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
        Self::with_fonts(FontSystem::new())
    }

    fn with_fonts(font_system: FontSystem) -> Self {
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
            own_ui: None,
            own_mono: None,
            page_fonts: Default::default(),
            version: 0,
            installed,
            web: HashMap::new(),
            families: Vec::new(),
            family_ids: HashMap::new(),
            web_fonts: Vec::new(),
            boxes: HashMap::new(),
        }
    }

    pub fn ui_family(&self) -> &str {
        self.own_ui.as_ref().unwrap_or(&self.ui_family)
    }

    pub fn mono_family(&self) -> &str {
        self.own_mono.as_ref().unwrap_or(&self.mono_family)
    }

    /// The names of the fonts that are installed, in order.
    pub fn families(&self) -> Vec<String> {
        let mut v: Vec<String> = self.installed.iter().filter(|(k, name)| **k == name.to_lowercase()).map(|(_, n)| n.clone()).collect();
        v.sort_by_key(|n| n.to_lowercase());
        v
    }

    fn installed(&self, name: &str) -> Option<String> {
        self.installed.get(&name.trim().to_lowercase()).cloned()
    }

    /// The fonts of the window's own text (empty, or not installed: Oxide's choice).
    pub fn set_ui_fonts(&mut self, ui: &str, mono: &str) {
        let new = (self.installed(ui), self.installed(mono));
        if new != (self.own_ui.clone(), self.own_mono.clone()) {
            (self.own_ui, self.own_mono) = new;
            self.version += 1;
        }
    }

    pub fn page_fonts(&self) -> &std::sync::Arc<PageFonts> {
        &self.page_fonts
    }

    /// The fonts pages get where they name only a kind. Stacks resolve again.
    pub fn set_page_fonts(&mut self, fonts: &std::sync::Arc<PageFonts>) {
        if self.page_fonts != *fonts {
            self.page_fonts = fonts.clone();
            self.family_ids.clear();
            self.widths.clear();
            self.version += 1;
        }
    }

    /// Adds a web font (TrueType/OpenType data) that pages call `css_family`. Returns
    /// false if it was already added or isn't a font. Stacks naming it resolve again.
    pub fn add_font(&mut self, css_family: &str, data: std::sync::Arc<Vec<u8>>) -> bool {
        if self.web_fonts.iter().any(|d| std::sync::Arc::ptr_eq(d, &data)) {
            return false;
        }
        self.web_fonts.push(data.clone());
        // A name of its own: whatever the file says it is called, neither the window nor other
        // pages get it in place of an installed font.
        let css = css_family.trim().to_lowercase();
        let db = self.font_system.db_mut();
        let mut name = None;
        for id in db.load_font_source(glyphon::fontdb::Source::Binary(data)) {
            let Some(mut face) = db.face(id).cloned() else { continue };
            db.remove_face(id);
            let own = face.families.first().map_or("", |(n, _)| n.as_str());
            let (own, lang) = (format!("web font {css}: {own}"), face.families.first().map(|f| f.1));
            let Some(lang) = lang else { continue };
            face.families = vec![(own.clone(), lang)];
            db.push_face_info(face);
            name.get_or_insert(own);
        }
        let Some(name) = name else { return false };
        self.web.insert(css, name);
        // Stacks resolved before the font arrived may pick it now, and what was measured
        // may measure otherwise.
        self.family_ids.clear();
        self.widths.clear();
        self.version += 1;
        true
    }

    /// Changes whenever a web font is added, or the user chooses others.
    pub fn fonts_version(&self) -> usize {
        self.version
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
            let own = |wanted: &str| self.installed(wanted).map(FamilyName::Named);
            let f = match lower.as_str() {
                "serif" | "ui-serif" => own(&self.page_fonts.serif).or(Some(FamilyName::Serif)),
                "sans-serif" => own(&self.page_fonts.sans).or(Some(FamilyName::SansSerif)),
                "monospace" | "ui-monospace" => own(&self.page_fonts.mono).or_else(|| Some(FamilyName::Named(self.mono_family.clone()))),
                "system-ui" | "-apple-system" | "blinkmacsystemfont" | "ui-sans-serif" | "segoe ui" => {
                    Some(FamilyName::Named(self.ui_family.clone()))
                }
                "cursive" | "fantasy" | "math" | "emoji" | "fangsong" => Some(FamilyName::SansSerif),
                _ => self
                    .web
                    .get(&lower)
                    .or_else(|| self.installed.get(&lower))
                    .cloned()
                    .or_else(|| ALIASES.iter().find(|(a, _)| *a == lower).and_then(|(_, t)| self.installed.get(&t.to_lowercase()).cloned()))
                    .map(FamilyName::Named),
            };
            if f.is_some() {
                chosen = f;
                break;
            }
        }
        let fam = chosen.or_else(|| self.installed(&self.page_fonts.serif).map(FamilyName::Named)).unwrap_or(FamilyName::Serif);
        let id = self.families.iter().position(|f| *f == fam).unwrap_or_else(|| {
            self.families.push(fam);
            self.families.len() - 1
        }) as u16;
        self.family_ids.insert(key, id);
        FontRole::Family(id)
    }

    fn key(&self, style: &TextStyle, text: &str) -> u64 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        // Another weight of a page's font shapes the same text otherwise, and so does another
        // font for the window. (What was shaped before keeps its key: a scene may refer to it.)
        match style.role {
            FontRole::Family(_) => self.web_fonts.len().hash(&mut h),
            FontRole::Ui => self.own_ui.hash(&mut h),
            FontRole::Mono => self.own_mono.hash(&mut h),
        }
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
            FontRole::Ui => Family::Name(self.own_ui.as_ref().unwrap_or(&self.ui_family)),
            FontRole::Mono => Family::Name(self.own_mono.as_ref().unwrap_or(&self.mono_family)),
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
        let key = self.key(style, text);
        let frame = self.frame;
        if let Some(e) = self.entries.get_mut(&key) {
            e.last_used = frame;
            return (TextKey(key), e.metrics);
        }
        let _span = tracing::trace_span!("text.shape", len = text.len()).entered();
        let mut buffer = Buffer::new(&mut self.font_system, Metrics::new(style.size.max(0.1), style.line_height.max(0.1)));
        let metrics = self.shape_into(&mut buffer, style, text);
        self.entries.insert(key, Entry { buffer, metrics, size: style.size, last_used: frame, ink: None });
        (TextKey(key), metrics)
    }

    pub fn measure(&mut self, style: &TextStyle, text: &str) -> TextMetrics {
        self.layout(style, text).1
    }

    /// Measures without keeping a shaped buffer: for page layout, which measures far more
    /// words than it ever paints at once.
    pub fn measure_width(&mut self, style: &TextStyle, text: &str) -> TextMetrics {
        let key = self.key(style, text);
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

    /// How wide each of `letters` is on its own, in px.
    pub fn advances(&mut self, style: &TextStyle, letters: impl Iterator<Item = char>) -> Vec<f32> {
        // (Shaped at once, with spaces between them that keep them apart. A space is what is
        // between two others.)
        let mut text = String::from("x");
        let at: Vec<usize> = letters
            .map(|c| {
                text.push(' ');
                text.push(c);
                text.len() - c.len_utf8()
            })
            .collect();
        text.push_str(" x");
        let mut buffer = self.scratch.take().unwrap_or_else(|| Buffer::new(&mut self.font_system, Metrics::new(16.0, 20.0)));
        self.shape_into(&mut buffer, style, &text);
        let mut wide = vec![0.0; text.len()];
        for g in buffer.layout_runs().flat_map(|r| r.glyphs.iter()) {
            wide[g.start] += g.w;
        }
        self.scratch = Some(buffer);
        at.into_iter().map(|i| wide[i]).collect()
    }

    pub(crate) fn ink(&mut self, key: TextKey) -> Ink {
        let Some(e) = self.entries.get_mut(&key.0) else { return Ink::default() };
        if let Some(ink) = e.ink {
            return ink;
        }
        let (mut x0, mut y0, mut x1, mut y1) = (0.0f32, 0.0f32, e.metrics.width, e.metrics.height);
        let mut raised = (0.0f32, 0.0f32);
        for run in e.buffer.layout_runs() {
            for g in run.glyphs {
                let from_line = g.y - g.y_offset * g.font_size;
                raised = (raised.0.min(from_line), raised.1.max(from_line));
                let boxes = &mut self.boxes;
                let fonts = &mut self.font_system;
                let b = *boxes.entry(g.font_id).or_insert_with(|| {
                    let font = fonts.get_font(g.font_id, g.font_weight);
                    font.and_then(|f| glyph_box(f.as_swash().data, f.as_swash().offset)).unwrap_or(TYPICAL_BOX)
                });
                // Slanted and emboldened glyphs reach a little further than the font says.
                let (x, y, s) = (g.x + g.x_offset * g.font_size, run.line_y + g.y - g.y_offset * g.font_size, g.font_size);
                (x0, x1) = (x0.min(x + (b[0].min(0.0) - 0.3) * s), x1.max(x + (b[2].max(1.0) + 0.3) * s));
                (y0, y1) = (y0.min(y - (b[3].max(1.0) + 0.1) * s), y1.max(y - (b[1].min(-0.3) - 0.1) * s));
            }
        }
        let ink = Ink { rect: Rect::new(x0, y0, x1 - x0, y1 - y0), raised, height: e.buffer.layout_runs().map(|r| r.line_height).sum() };
        e.ink = Some(ink);
        ink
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
            if e.size * scale > MAX_GLYPHS || it.clip.w <= 0.0 || it.clip.h <= 0.0 {
                return None;
            }
            let c = it.clip;
            Some(TextArea {
                buffer: &e.buffer,
                left: on_pixel(it.x * scale),
                top: on_pixel(it.y * scale),
                scale,
                bounds: bounds(&c, scale),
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
        assert!(!ts.families().iter().any(|f| f.to_lowercase().contains("brand code")), "the user can't choose it");
    }

    /// A page's font called like an installed one, in its file too, is the page's only.
    #[test]
    fn a_web_font_stays_out_of_the_window() {
        let file = |name: &str| std::fs::read(format!("C:/Windows/Fonts/{name}")).ok().map(std::sync::Arc::new);
        let (Some(arial), Some(courier)) = (file("arial.ttf"), file("cour.ttf")) else { return };
        let mut ts = TextSystem::new();
        let style = |role| TextStyle { size: 16.0, line_height: 20.0, weight: 400, role, tracking: 0.0, wrap: None, italic: false };
        ts.set_ui_fonts("Arial", "");
        let (all, was) = (ts.families(), ts.measure_width(&style(FontRole::Ui), "iiiWWW").width);
        let faces = |ts: &TextSystem| ts.font_system.db().faces().filter(|f| f.families.iter().any(|(n, _)| n == "Arial")).count();
        let n = faces(&ts);
        assert!(ts.add_font("Arial", courier));
        ts.set_ui_fonts("", "");
        ts.set_ui_fonts("Arial", "");
        assert_eq!(ts.ui_family(), "Arial");
        assert_eq!(ts.measure_width(&style(FontRole::Ui), "iiiWWW").width, was);
        let page = ts.resolve_family(&["Arial".into()]);
        assert_ne!(ts.measure_width(&style(page), "iiiWWW").width, was, "the page has its own");
        assert!(ts.add_font("Other", arial));
        assert_eq!((ts.families(), faces(&ts)), (all, n));
    }

    #[test]
    fn the_user_chooses_fonts_for_the_window_and_for_pages() {
        let mut ts = TextSystem::new();
        if !["arial", "courier new"].iter().all(|f| ts.installed.contains_key(*f)) {
            return;
        }
        assert!(ts.families().iter().any(|f| f == "Arial"));
        let style = |role| TextStyle { size: 16.0, line_height: 20.0, weight: 400, role, tracking: 0.0, wrap: None, italic: false };
        let own = ts.measure(&style(FontRole::Ui), "iiiWWW").width;
        let serif = ts.resolve_family(&["serif".into()]);
        ts.set_ui_fonts("courier NEW", "no such font");
        let wide = ts.measure(&style(FontRole::Ui), "iiiWWW").width;
        assert!(wide != own && ts.ui_family() == "Courier New" && ts.own_mono.is_none());
        let v = ts.fonts_version();
        ts.set_page_fonts(&std::sync::Arc::new(PageFonts { serif: "Courier New".into(), ..Default::default() }));
        assert!(ts.fonts_version() > v);
        for stack in [&["serif".to_string()][..], &[], &["Nothing Like It".to_string()]] {
            let now = ts.resolve_family(stack);
            assert_ne!(now, serif);
            assert_eq!(ts.measure_width(&style(now), "iiiWWW").width, wide);
        }
        ts.set_ui_fonts("", "");
        ts.set_page_fonts(&Default::default());
        assert_eq!(ts.resolve_family(&["serif".into()]), serif);
        assert_eq!(ts.measure(&style(FontRole::Ui), "iiiWWW").width, own);
    }

    #[test]
    fn a_weight_that_comes_late_changes_what_was_measured_without_it() {
        let file = |name: &str| std::fs::read(format!("C:/Windows/Fonts/{name}")).ok().map(std::sync::Arc::new);
        let (Some(regular), Some(bold)) = (file("arial.ttf"), file("arialbd.ttf")) else { return };
        // (No other fonts: installed ones could have the weight.)
        let none = || TextSystem::with_fonts(FontSystem::new_with_locale_and_db("en-US".into(), glyphon::fontdb::Database::new()));
        let stack = ["Brand".to_string()];
        let style = |role| TextStyle { size: 40.0, line_height: 50.0, weight: 700, role, tracking: 0.0, wrap: None, italic: false };
        let mut at_once = none();
        at_once.add_font("Brand", regular.clone());
        at_once.add_font("Brand", bold.clone());
        let s = style(at_once.resolve_family(&stack));
        let (wide, shaped) = (at_once.measure_width(&s, "million").width, at_once.layout(&s, "billion").1.width);

        let mut late = none();
        late.add_font("Brand", regular);
        let s = style(late.resolve_family(&stack));
        let before = (late.measure_width(&s, "million").width, late.layout(&s, "billion"));
        assert_ne!(before.0, wide, "the two weights must differ for this test");
        late.add_font("Brand", bold);
        let s = style(late.resolve_family(&stack));
        assert_eq!(late.measure_width(&s, "million").width, wide, "measured with the weight that came");
        let after = late.layout(&s, "billion");
        assert_eq!(after.1.width, shaped, "shaped with it, too");
        assert!(late.entries.contains_key(&before.1.0.0), "what this frame already refers to stays");
    }
}
