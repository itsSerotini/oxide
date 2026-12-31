use std::collections::HashMap;
use std::hash::{Hash, Hasher};

use glyphon::cosmic_text::{FeatureTag, FontFeatures};
use glyphon::{
    Attrs, Buffer, Family, FontSystem, Metrics, Shaping, Style, SwashCache, TextArea, TextAtlas, TextBounds, TextRenderer, Viewport,
    Weight, Wrap,
};

use crate::faces::{self, Loaded, Member, Pick, WebFace};
use crate::{Color, Rect, TextItem};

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

/// Most sets of features kept apart (text of a set beyond them is shaped as usual).
const MAX_FEATURE_SETS: usize = 1000;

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
    /// What the font is asked for beyond the usual ([`TextSystem::features`]); 0 for nothing.
    pub features: u16,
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
    /// How much lower the shaped text has its baseline than its font alone would: letters of
    /// another font can be higher.
    drop: f32,
    /// Its letters are drawn twice, as its font has no bold.
    fake_bold: bool,
}

impl TextMetrics {
    /// The size of the same text on a scale that is `by` times as large.
    pub fn scaled(self, by: f32) -> Self {
        Self { width: self.width * by, height: self.height * by, baseline: self.baseline * by, drop: self.drop * by, ..self }
    }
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
    /// Whether it is a page's.
    paged: bool,
    /// Where its glyphs can be, from its top-left corner (worked out when asked for).
    ink: Option<Ink>,
}

/// For keys that [`TextSystem::key`] made: they are hashes already.
#[derive(Default, Clone, Copy)]
struct AsItIs(u64);

type Hashed = std::hash::BuildHasherDefault<AsItIs>;

impl Hasher for AsItIs {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        self.0 = bytes.iter().fold(self.0, |h, b| h.rotate_left(8) ^ u64::from(*b));
    }

    fn write_u64(&mut self, key: u64) {
        self.0 = key;
    }
}

/// Shaping cache. Text is shaped once and reused while it stays on screen, so steady-state
/// frames do no shaping and no string allocation.
pub struct TextSystem {
    font_system: FontSystem,
    swash: SwashCache,
    entries: HashMap<u64, Entry, Hashed>,
    /// Width-only measurements for layout (no buffer kept).
    widths: HashMap<u64, TextMetrics, Hashed>,
    scratch: Option<Buffer>,
    frame: u64,
    /// Sets of features of fonts that text was asked for with, from 1 on.
    features: Vec<Vec<([u8; 4], u32)>>,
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
    /// What [`FontRole::Family`] numbers mean.
    families: Vec<Vec<Member>>,
    family_ids: HashMap<(u32, String), u16>,
    /// The fonts for each weight and slant of a family.
    picks: HashMap<(u16, u16, bool), std::sync::Arc<Vec<Pick>>>,
    /// Web fonts, and where each is (by the address of its description).
    loaded: Vec<Loaded>,
    loaded_ids: HashMap<(usize, u64), Option<u32>>,
    /// Those that `loaded_ids` says no font was in: their addresses stay theirs.
    broken: Vec<WebFace>,
    /// The web fonts of the page that is laid out or painted now, and a number for them: each
    /// page has its own, though others may have some of the same name.
    scope: (u32, std::sync::Arc<[u32]>),
    scopes: HashMap<std::sync::Arc<[u32]>, u32>,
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

/// Text with larger glyphs than this, in screen px, isn't drawn: the atlas couldn't hold it.
const MAX_GLYPHS: f32 = 2048.0;

/// As many families of a list count.
const MAX_FAMILIES: usize = 16;

/// What Windows calls other fonts than it has.
const ALIASES: &[(&str, &str)] = &[
    ("helvetica", "Arial"),
    ("times", "Times New Roman"),
    ("courier", "Courier New"),
    ("ms shell dlg", "Microsoft Sans Serif"),
    ("ms sans serif", "Microsoft Sans Serif"),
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
            entries: HashMap::default(),
            widths: HashMap::default(),
            scratch: None,
            frame: 0,
            features: Vec::new(),
            ui_family,
            mono_family,
            own_ui: None,
            own_mono: None,
            page_fonts: Default::default(),
            version: 0,
            installed,
            families: Vec::new(),
            family_ids: HashMap::new(),
            picks: HashMap::new(),
            loaded: Vec::new(),
            loaded_ids: HashMap::new(),
            broken: Vec::new(),
            scope: (0, [].into()),
            scopes: HashMap::from([([].into(), 0)]),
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

    /// The web fonts of the page whose text follows. Those that weren't there are added.
    pub fn use_fonts(&mut self, faces: impl IntoIterator<Item = WebFace>) {
        let mut own: Vec<u32> = Vec::new();
        for f in faces {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            (&f.family, f.weight, f.italic, &f.ranges).hash(&mut h);
            let at = (std::sync::Arc::as_ptr(&f.data) as usize, h.finish());
            let id = match self.loaded_ids.get(&at) {
                Some(id) => *id,
                None => {
                    let number = self.loaded.len();
                    let id = match faces::load(self.font_system.db_mut(), f.clone(), number) {
                        Some(l) => {
                            self.loaded.push(l);
                            Some(number as u32)
                        }
                        None => {
                            self.broken.push(f);
                            None
                        }
                    };
                    self.loaded_ids.insert(at, id);
                    // What the shaping library knows of fonts is from before.
                    self.version += 1;
                    id
                }
            };
            own.extend(id);
        }
        if own[..] != self.scope.1[..] {
            let own: std::sync::Arc<[u32]> = own.into();
            let next = self.scopes.len() as u32;
            self.scope = (*self.scopes.entry(own.clone()).or_insert(next), own);
        }
    }

    /// Changes whenever a web font is added, or the user chooses others.
    pub fn fonts_version(&self) -> usize {
        self.version
    }

    /// The number of a set of features (their tags and what they are set to) for [`TextStyle`].
    pub fn features(&mut self, set: &[([u8; 4], u32)]) -> u16 {
        let known = self.features.iter().position(|f| f == set);
        let i = known.unwrap_or_else(|| {
            if self.features.len() < MAX_FEATURE_SETS {
                self.features.push(set.to_vec());
                self.features.len() - 1
            } else {
                usize::from(u16::MAX)
            }
        });
        (i + 1).try_into().unwrap_or(0)
    }

    /// Resolves a CSS `font-family` stack to those of its families that there are.
    pub fn resolve_family(&mut self, stack: &[String]) -> FontRole {
        let key = (self.scope.0, stack.join(","));
        if let Some(&id) = self.family_ids.get(&key) {
            return FontRole::Family(id);
        }
        let db = self.font_system.db();
        let usual = |family: Family| {
            let known = match family {
                Family::Serif => ["Times New Roman", "Liberation Serif", "DejaVu Serif", "Times"],
                _ => ["Arial", "Liberation Sans", "DejaVu Sans", "Helvetica"],
            };
            let any = || db.faces().find_map(|f| f.families.first().map(|n| n.0.clone()));
            self.installed(db.family_name(&family)).or_else(|| known.iter().find_map(|n| self.installed(n))).or_else(any)
        };
        let mut members: Vec<Member> = Vec::new();
        for name in stack {
            let lower = name.trim().to_lowercase();
            let web: Vec<u32> = self.scope.1.iter().copied().filter(|i| self.loaded[*i as usize].css == lower).collect();
            let installed = match lower.as_str() {
                _ if !web.is_empty() => {
                    members.push(Member::Web(web));
                    continue;
                }
                "serif" | "ui-serif" => self.installed(&self.page_fonts.serif).or(usual(Family::Serif)),
                "sans-serif" | "ui-sans-serif" | "ui-rounded" | "cursive" | "fantasy" => {
                    self.installed(&self.page_fonts.sans).or(usual(Family::SansSerif))
                }
                "monospace" | "ui-monospace" => {
                    self.installed(&self.page_fonts.mono).or_else(|| self.installed("Consolas")).or(Some(self.mono_family.clone()))
                }
                "system-ui" => self.installed("Segoe UI").or(Some(self.ui_family.clone())),
                _ => self.installed(&lower).or_else(|| ALIASES.iter().find(|(a, _)| *a == lower).and_then(|(_, t)| self.installed(t))),
            };
            members.extend(installed.map(Member::Installed));
        }
        // (What none of them has may be in the font for pages that name none.)
        members.extend(self.installed(&self.page_fonts.serif).or(usual(Family::Serif)).map(Member::Installed));
        members.truncate(MAX_FAMILIES);
        let id = self.families.iter().position(|f| *f == members).unwrap_or_else(|| {
            self.families.push(members);
            self.families.len() - 1
        }) as u16;
        self.family_ids.insert(key, id);
        FontRole::Family(id)
    }

    fn picks(&mut self, role: u16, weight: u16, italic: bool) -> std::sync::Arc<Vec<Pick>> {
        let key = (role, weight, italic);
        if let Some(p) = self.picks.get(&key) {
            return p.clone();
        }
        let members = self.families.get(role as usize).map_or(&[][..], |m| &m[..]);
        let picks = std::sync::Arc::new(faces::picks(self.font_system.db(), &self.loaded, members, weight, italic));
        self.picks.insert(key, picks.clone());
        picks
    }

    /// How high the lines of the first font for text of this style are.
    fn lines(&mut self, style: &TextStyle) -> Option<faces::Lines> {
        let FontRole::Family(role) = style.role else { return None };
        let picks = self.picks(role, style.weight, style.italic);
        picks.iter().find(|p| p.is_for_text()).and_then(|p| p.lines)
    }

    /// How far its lines reach above and below the baseline, and the gap between them, in em.
    pub fn line_parts(&mut self, style: &TextStyle) -> Option<[f32; 3]> {
        self.lines(style).map(|l| [l.ascent, l.descent, l.gap])
    }

    /// `line-height: normal` for text of this style.
    pub fn normal_line(&mut self, style: &TextStyle) -> f32 {
        self.lines(style).map_or(style.size * 1.2, |l| l.height(style.size))
    }

    /// How far letters of this style reach above and below the baseline.
    pub fn extent(&mut self, style: &TextStyle) -> (f32, f32) {
        self.lines(style).map_or((style.size * 0.92, style.size * 0.26), |l| l.extent(style.size))
    }

    fn key(&self, style: &TextStyle, text: &str) -> u64 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        // Another weight of a page's font shapes the same text otherwise, and so does another
        // font for the window. (What was shaped before keeps its key: a scene may refer to it.)
        match style.role {
            // (Its number is another when its fonts are.)
            FontRole::Family(_) => {}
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
        if style.features != 0 {
            style.features.hash(&mut h);
        }
        h.finish()
    }

    fn shape_into(&mut self, buffer: &mut Buffer, style: &TextStyle, text: &str) -> TextMetrics {
        buffer.set_metrics(Metrics::new(style.size.max(0.1), style.line_height.max(0.1)));
        buffer.set_wrap(if style.wrap.is_some() { Wrap::WordOrGlyph } else { Wrap::None });
        buffer.set_size(style.wrap, None);
        let mut fake_bold = false;
        let mut features = FontFeatures::new();
        for (tag, value) in usize::from(style.features).checked_sub(1).and_then(|i| self.features.get(i)).into_iter().flatten() {
            features.set(FeatureTag::new(tag), *value);
        }
        let attrs = |family, weight, style_| {
            let a = Attrs::new().family(family).weight(weight).style(style_).letter_spacing(style.tracking);
            a.font_features(features.clone())
        };
        let slant = if style.italic { Style::Italic } else { Style::Normal };
        match style.role {
            FontRole::Family(role) => {
                let picks = self.picks(role, style.weight, style.italic);
                let of = |p: &'_ Pick| (p.weight, p.style);
                let parts = faces::divide(text, &picks);
                let Some(first) = picks.first() else { return TextMetrics::default() };
                fake_bold = parts.iter().all(|(_, p)| picks[*p].fake_bold);
                let first = attrs(Family::Name(&first.name), of(first).0, of(first).1);
                if let [(_, 0)] = parts[..] {
                    buffer.set_text(text, &first, Shaping::Advanced, None);
                } else {
                    let spans = parts.iter().map(|(r, p)| {
                        let p = &picks[*p];
                        (&text[r.clone()], attrs(Family::Name(&p.name), of(p).0, of(p).1))
                    });
                    buffer.set_rich_text(spans, &first, Shaping::Advanced, None);
                }
            }
            FontRole::Ui | FontRole::Mono => {
                let name = match style.role {
                    FontRole::Ui => self.own_ui.as_ref().unwrap_or(&self.ui_family),
                    _ => self.own_mono.as_ref().unwrap_or(&self.mono_family),
                };
                buffer.set_text(text, &attrs(Family::Name(name), Weight(style.weight), slant), Shaping::Advanced, None);
            }
        }
        buffer.shape_until_scroll(&mut self.font_system, false);
        let mut width: f32 = 0.0;
        let mut lines = 0;
        let mut baseline = None;
        for run in buffer.layout_runs() {
            width = width.max(run.line_w);
            baseline.get_or_insert(run.line_y - run.line_top);
            lines += 1;
        }
        let shaped = baseline.unwrap_or(style.line_height * 0.5 + style.size * 0.3);
        // The baseline is that of the first font, whatever else is on the line, and on a whole
        // pixel of the page, as in other browsers.
        let baseline = self.lines(style).map_or(shaped, |l| {
            let (above, below) = l.extent(style.size);
            ((style.line_height - above - below) / 2.0).floor() + above
        });
        TextMetrics { width, height: style.line_height * lines.max(1) as f32, baseline, drop: shaped - baseline, fake_bold }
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
        self.entries.insert(
            key,
            Entry { buffer, metrics, size: style.size, last_used: frame, paged: matches!(style.role, FontRole::Family(_)), ink: None },
        );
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

    /// The fonts of the page that is measured now: another number for other ones.
    pub fn scope(&self) -> u32 {
        self.scope.0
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
                let (x, y, s) = (g.x + g.x_offset * g.font_size, run.line_y - e.metrics.drop + g.y - g.y_offset * g.font_size, g.font_size);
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
        let times = [(false, false), (true, false), (false, true), (true, true)];
        let areas = items.iter().flat_map(|it| times.map(|t| (it, t))).filter_map(|(it, (again, thicker))| {
            let e = entries.get(&it.key.0)?;
            if again && !e.metrics.fake_bold {
                return None;
            }
            let more = if thicker { Some(thickening(it.color)).filter(|m| e.paged && *m > 0.05)? } else { 1.0 };
            let aside = if again { (e.size * scale / 24.0).round().max(1.0) } else { 0.0 };
            if e.size * scale > MAX_GLYPHS || it.clip.w <= 0.0 || it.clip.h <= 0.0 {
                return None;
            }
            let c = it.clip;
            Some(TextArea {
                buffer: &e.buffer,
                left: on_pixel(it.x * scale) + aside,
                top: on_pixel(it.y * scale) - (e.metrics.drop * scale).round(),
                scale,
                bounds: bounds(&c, scale),
                default_color: Color { a: it.color.a * more, ..it.color }.to_glyphon(),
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

/// How opaque text of a colour is to be drawn a second time. Light text on dark looks thinner
/// than dark on light, and other browsers on Windows make up for it: what covers a part `a` of
/// a pixel then covers `a + m·a·(1 - a)`. (Measured with white and grey text in Edge.)
fn thickening(c: Color) -> f32 {
    let light = 0.2126 * c.r + 0.7152 * c.g + 0.0722 * c.b;
    (0.95 * light * light).min(1.0)
}

#[cfg(test)]
mod web_font_tests {
    use super::*;

    /// Adds a font to those of the page. `false`: it had it.
    fn add(ts: &mut TextSystem, family: &str, data: std::sync::Arc<Vec<u8>>, weight: u16) -> bool {
        let before = ts.scope.1.clone();
        let mut all: Vec<WebFace> = before.iter().map(|i| WebFace::clone(&ts.loaded[*i as usize].face)).collect();
        let new = WebFace { weight: Some((weight, weight)), ..WebFace::plain(family, data) };
        if all.contains(&new) {
            return false;
        }
        all.push(new);
        ts.use_fonts(all);
        ts.scope.1.len() > before.len()
    }

    fn file(name: &str) -> Option<std::sync::Arc<Vec<u8>>> {
        std::fs::read(format!("C:/Windows/Fonts/{name}")).ok().map(std::sync::Arc::new)
    }

    fn style(role: FontRole, weight: u16) -> TextStyle {
        TextStyle { size: 16.0, line_height: 20.0, weight, role, tracking: 0.0, wrap: None, italic: false, features: 0 }
    }

    /// One family in parts, for some characters each (as font services give them), and a
    /// weight between two that there are.
    #[test]
    fn a_family_can_be_in_several_files() {
        let (Some(arial), Some(bold), Some(courier)) = (file("arial.ttf"), file("arialbd.ttf"), file("cour.ttf")) else { return };
        let mut ts = TextSystem::new();
        let part = |data: &std::sync::Arc<Vec<u8>>, weight, ranges: &[(u32, u32)]| WebFace {
            weight: Some((weight, weight)),
            ranges: ranges.into(),
            ..WebFace::plain("Brand", data.clone())
        };
        ts.use_fonts([part(&arial, 400, &[(0, 0x7f)]), part(&courier, 400, &[(0x400, 0x4ff)]), part(&bold, 700, &[])]);
        let brand = ts.resolve_family(&["Brand".into()]);
        let [plain, fat, mono] = ["Arial", "Arial", "Courier New"].map(|n| ts.resolve_family(&[n.to_string()]));
        let mut w = |role, weight, text: &str| ts.measure_width(&style(role, weight), text).width;
        assert_eq!(w(brand, 400, "iiiWWW"), w(plain, 400, "iiiWWW"));
        assert_eq!(w(brand, 400, "жжж"), w(mono, 400, "жжж"));
        assert_eq!(w(brand, 400, "iiiжжж"), w(plain, 400, "iii") + w(mono, 400, "жжж"));
        assert_eq!(w(brand, 600, "iiiWWW"), w(fat, 700, "iiiWWW"), "600 is nearer to 700");
        assert_eq!(w(plain, 600, "iiiWWW"), w(fat, 700, "iiiWWW"), "also for installed fonts");
    }

    /// Two pages that call different fonts the same.
    #[test]
    fn each_page_has_its_own_fonts() {
        let (Some(arial), Some(courier)) = (file("arial.ttf"), file("cour.ttf")) else { return };
        let mut ts = TextSystem::new();
        let stack = ["Icons".to_string()];
        let mut on = |data: &std::sync::Arc<Vec<u8>>| {
            ts.use_fonts([WebFace::plain("Icons", data.clone())]);
            let role = ts.resolve_family(&stack);
            ts.measure_width(&style(role, 400), "iiiWWW").width
        };
        let (a, b) = (on(&arial), on(&courier));
        assert_ne!(a, b);
        assert_eq!(on(&arial), a);
        ts.use_fonts([]);
        let role = ts.resolve_family(&stack);
        let times = ts.resolve_family(&[]);
        assert_eq!(role, times, "a page without it has the usual font");
    }

    /// A sign that the first font lacks comes from the next in the list, on the same line.
    #[test]
    fn what_a_font_lacks_comes_from_the_next() {
        let (Some(arial), Some(symbols)) = (file("arial.ttf"), file("seguisym.ttf")) else { return };
        let mut ts = TextSystem::new();
        let sign = WebFace { ranges: [(0x2600, 0x26ff)].into(), ..WebFace::plain("Signs", symbols) };
        ts.use_fonts([sign, WebFace::plain("Brand", arial)]);
        let role = ts.resolve_family(&["Signs".into(), "Brand".into()]);
        let s = style(role, 400);
        let (alone, both) = (ts.measure_width(&s, "abc"), ts.measure_width(&s, "abc☂"));
        assert_eq!(both.baseline, alone.baseline);
        assert!(both.width > alone.width + 8.0);
        assert!((ts.normal_line(&s) - 18.0).abs() < 0.01, "Arial's lines at 16 px are 18 high: {}", ts.normal_line(&s));
    }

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
        assert!(add(&mut ts, "Brand Code", data.clone(), 400));
        assert!(!add(&mut ts, "Brand Code", data, 400), "added once");
        let after = ts.resolve_family(&stack("Brand Code"));
        assert_ne!(before, after, "the stack now resolves to the web font");
        let style =
            |role| TextStyle { size: 16.0, line_height: 20.0, weight: 400, role, tracking: 0.0, wrap: None, italic: false, features: 0 };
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
        let style =
            |role| TextStyle { size: 16.0, line_height: 20.0, weight: 400, role, tracking: 0.0, wrap: None, italic: false, features: 0 };
        ts.set_ui_fonts("Arial", "");
        let (all, was) = (ts.families(), ts.measure_width(&style(FontRole::Ui), "iiiWWW").width);
        let faces = |ts: &TextSystem| ts.font_system.db().faces().filter(|f| f.families.iter().any(|(n, _)| n == "Arial")).count();
        let n = faces(&ts);
        assert!(add(&mut ts, "Arial", courier, 400));
        ts.set_ui_fonts("", "");
        ts.set_ui_fonts("Arial", "");
        assert_eq!(ts.ui_family(), "Arial");
        assert_eq!(ts.measure_width(&style(FontRole::Ui), "iiiWWW").width, was);
        let page = ts.resolve_family(&["Arial".into()]);
        assert_ne!(ts.measure_width(&style(page), "iiiWWW").width, was, "the page has its own");
        assert!(add(&mut ts, "Other", arial, 400));
        assert_eq!((ts.families(), faces(&ts)), (all, n));
    }

    #[test]
    fn the_user_chooses_fonts_for_the_window_and_for_pages() {
        let mut ts = TextSystem::new();
        if !["arial", "courier new"].iter().all(|f| ts.installed.contains_key(*f)) {
            return;
        }
        assert!(ts.families().iter().any(|f| f == "Arial"));
        let style =
            |role| TextStyle { size: 16.0, line_height: 20.0, weight: 400, role, tracking: 0.0, wrap: None, italic: false, features: 0 };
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
        let style =
            |role| TextStyle { size: 40.0, line_height: 50.0, weight: 700, role, tracking: 0.0, wrap: None, italic: false, features: 0 };
        let mut at_once = none();
        add(&mut at_once, "Brand", regular.clone(), 400);
        add(&mut at_once, "Brand", bold.clone(), 700);
        let s = style(at_once.resolve_family(&stack));
        let (wide, shaped) = (at_once.measure_width(&s, "million").width, at_once.layout(&s, "billion").1.width);

        let mut late = none();
        add(&mut late, "Brand", regular, 400);
        let s = style(late.resolve_family(&stack));
        let before = (late.measure_width(&s, "million").width, late.layout(&s, "billion"));
        assert_ne!(before.0, wide, "the two weights must differ for this test");
        add(&mut late, "Brand", bold, 700);
        let s = style(late.resolve_family(&stack));
        assert_eq!(late.measure_width(&s, "million").width, wide, "measured with the weight that came");
        let after = late.layout(&s, "billion");
        assert_eq!(after.1.width, shaped, "shaped with it, too");
        assert!(late.entries.contains_key(&before.1.0.0), "what this frame already refers to stays");
    }

    #[test]
    fn there_is_a_font_whatever_the_page_names() {
        let mut ts = TextSystem::new();
        for name in ["serif", "sans-serif", "monospace", "system-ui", "cursive", "not installed"] {
            let role = ts.resolve_family(&[name.to_string()]);
            let s = TextStyle { role, weight: 400, size: 16.0, line_height: 20.0, tracking: 0.0, wrap: None, italic: false, features: 0 };
            assert!(ts.measure(&s, "text").width > 10.0, "{name}");
        }
    }
}
