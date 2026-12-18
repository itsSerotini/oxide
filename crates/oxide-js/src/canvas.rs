//! `<canvas>` 2D: each canvas's bitmap lives in the renderer (so `getImageData` reads
//! it back at once), rasterized with tiny-skia. The prelude keeps the context state
//! (styles, transform, current path) and hands this module device-space paths and
//! paints; text is drawn from system font outlines (fontdb + ttf-parser, without
//! shaping or font fallback). Changed bitmaps are published to the browser, which paints
//! them at the `<canvas>` box.
//!
//! Encodings used by the natives (flat number arrays, cheap to pass):
//! - path: `0 x y` move, `1 x y` line, `2 cx cy x y` quad, `3 c1x c1y c2x c2y x y` cubic,
//!   `4` close;
//! - paint: `kind blend alpha …`: kind 0 colour `r g b a`; 1 linear gradient
//!   `x0 y0 x1 y1 n (offset r g b a)×n`; 2 radial `x0 y0 r0 x1 y1 r1 n stops…`. `blend`
//!   indexes [`BLENDS`]; colours are 0–255 with alpha 0–1.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

use oxide_html::NodeId;
use tiny_skia::{
    BlendMode, Color, FillRule, GradientStop, LineCap, LineJoin, LinearGradient, Mask, Paint, Path, PathBuilder, Pixmap, Point,
    RadialGradient, Shader, SpreadMode, Stroke, StrokeDash, Transform,
};

/// The largest canvas bitmap (in pixels) a page may have.
pub const MAX_PIXELS: u64 = 4096 * 4096;

/// `globalCompositeOperation` values, in the order the prelude indexes them.
const BLENDS: [BlendMode; 26] = [
    BlendMode::SourceOver,
    BlendMode::SourceIn,
    BlendMode::SourceOut,
    BlendMode::SourceAtop,
    BlendMode::DestinationOver,
    BlendMode::DestinationIn,
    BlendMode::DestinationOut,
    BlendMode::DestinationAtop,
    BlendMode::Plus,
    BlendMode::Source,
    BlendMode::Xor,
    BlendMode::Multiply,
    BlendMode::Screen,
    BlendMode::Overlay,
    BlendMode::Darken,
    BlendMode::Lighten,
    BlendMode::ColorDodge,
    BlendMode::ColorBurn,
    BlendMode::HardLight,
    BlendMode::SoftLight,
    BlendMode::Difference,
    BlendMode::Exclusion,
    BlendMode::Hue,
    BlendMode::Saturation,
    BlendMode::Color,
    BlendMode::Luminosity,
];

pub(crate) struct Canvas {
    pub pixmap: Pixmap,
    /// Clip masks (`clip()`), innermost last; `save()` pushes a copy, `restore()` pops.
    clips: Vec<Option<Mask>>,
    pub dirty: bool,
}

impl Canvas {
    fn new(w: u32, h: u32) -> Option<Self> {
        if w == 0 || h == 0 || (w as u64) * (h as u64) > MAX_PIXELS {
            return None;
        }
        Some(Canvas { pixmap: Pixmap::new(w, h)?, clips: vec![None], dirty: true })
    }

    #[cfg(test)]
    fn mask(&self) -> Option<&Mask> {
        self.clips.last().and_then(Option::as_ref)
    }
}

/// Every canvas of the page, by element.
#[derive(Default)]
pub(crate) struct Canvases {
    map: HashMap<NodeId, Canvas>,
}

impl Canvases {
    /// Gives `node` a fresh, transparent `w`×`h` bitmap (what setting `width` or `height`
    /// does). Too large or empty sizes leave it without one (nothing draws).
    pub fn reset(&mut self, node: NodeId, w: u32, h: u32) {
        match Canvas::new(w, h) {
            Some(c) => {
                self.map.insert(node, c);
            }
            None => {
                self.map.remove(&node);
            }
        }
    }

    pub fn get_mut(&mut self, node: NodeId) -> Option<&mut Canvas> {
        self.map.get_mut(&node)
    }

    /// Bitmaps that changed since the last call: (element, width, height, premultiplied
    /// RGBA).
    pub fn take_frames(&mut self) -> Vec<(NodeId, u32, u32, Vec<u8>)> {
        let mut out = Vec::new();
        for (n, c) in &mut self.map {
            if std::mem::take(&mut c.dirty) {
                out.push((*n, c.pixmap.width(), c.pixmap.height(), c.pixmap.data().to_vec()));
            }
        }
        out
    }
}

/// Builds a path from its flat encoding (`None` if empty or malformed).
pub(crate) fn path(cmds: &[f64]) -> Option<Path> {
    let mut b = PathBuilder::new();
    let f = |v: f64| v as f32;
    let mut i = 0;
    while i < cmds.len() {
        let need = match cmds[i] as u8 {
            0 | 1 => 3,
            2 => 5,
            3 => 7,
            _ => 1,
        };
        let a = cmds.get(i..i + need)?;
        if a.iter().any(|v| !v.is_finite()) {
            return None;
        }
        match a[0] as u8 {
            0 => b.move_to(f(a[1]), f(a[2])),
            1 => b.line_to(f(a[1]), f(a[2])),
            2 => b.quad_to(f(a[1]), f(a[2]), f(a[3]), f(a[4])),
            3 => b.cubic_to(f(a[1]), f(a[2]), f(a[3]), f(a[4]), f(a[5]), f(a[6])),
            _ => b.close(),
        }
        i += need;
    }
    b.finish()
}

fn color(r: f64, g: f64, b: f64, a: f64, alpha: f64) -> Color {
    let c = |v: f64| v.clamp(0.0, 255.0) as u8;
    let a = (a * alpha).clamp(0.0, 1.0);
    Color::from_rgba8(c(r), c(g), c(b), (a * 255.0).round() as u8)
}

/// Decodes a paint (see the module docs).
pub(crate) fn paint(p: &[f64]) -> Option<Paint<'static>> {
    let (&kind, rest) = p.split_first()?;
    let blend = BLENDS.get(*rest.first()? as usize).copied().unwrap_or(BlendMode::SourceOver);
    let alpha = *rest.get(1)?;
    let d = rest.get(2..)?;
    let stops = |s: &[f64]| -> Option<Vec<GradientStop>> {
        let n = *s.first()? as usize;
        let s = s.get(1..1 + n * 5)?;
        Some(s.chunks(5).map(|c| GradientStop::new(c[0].clamp(0.0, 1.0) as f32, color(c[1], c[2], c[3], c[4], alpha))).collect())
    };
    let shader = match kind as u8 {
        0 => Shader::SolidColor(color(*d.first()?, *d.get(1)?, *d.get(2)?, *d.get(3)?, alpha)),
        1 => {
            let [x0, y0, x1, y1] = [d.first()?, d.get(1)?, d.get(2)?, d.get(3)?].map(|v| *v as f32);
            let s = stops(d.get(4..)?)?;
            LinearGradient::new(Point::from_xy(x0, y0), Point::from_xy(x1, y1), s, SpreadMode::Pad, Transform::identity())
                // A degenerate gradient paints nothing (HTML canvas spec).
                .unwrap_or(Shader::SolidColor(Color::TRANSPARENT))
        }
        _ => {
            let v: Vec<f32> = d.get(..6)?.iter().map(|v| *v as f32).collect();
            let s = stops(d.get(6..)?)?;
            RadialGradient::new(
                Point::from_xy(v[0], v[1]),
                v[2],
                Point::from_xy(v[3], v[4]),
                v[5],
                s,
                SpreadMode::Pad,
                Transform::identity(),
            )
            // A degenerate gradient paints nothing (HTML canvas spec).
            .unwrap_or(Shader::SolidColor(Color::TRANSPARENT))
        }
    };
    let mut paint = Paint { shader, blend_mode: blend, ..Paint::default() };
    paint.anti_alias = true;
    Some(paint)
}

impl Canvas {
    pub fn fill(&mut self, path: &Path, paint: &Paint, even_odd: bool) {
        let rule = if even_odd { FillRule::EvenOdd } else { FillRule::Winding };
        let mask = self.clips.last().cloned().flatten();
        self.pixmap.fill_path(path, paint, rule, Transform::identity(), mask.as_ref());
        self.dirty = true;
    }

    #[allow(clippy::too_many_arguments)]
    pub fn stroke(&mut self, path: &Path, paint: &Paint, width: f32, cap: u8, join: u8, miter: f32, dashes: &[f32], dash_offset: f32) {
        let mut stroke = Stroke { width: width.max(0.0), miter_limit: miter.max(1.0), ..Stroke::default() };
        stroke.line_cap = match cap {
            1 => LineCap::Round,
            2 => LineCap::Square,
            _ => LineCap::Butt,
        };
        stroke.line_join = match join {
            1 => LineJoin::Round,
            2 => LineJoin::Bevel,
            _ => LineJoin::Miter,
        };
        if !dashes.is_empty() {
            // An odd-length list repeats (as the spec says).
            let mut d = dashes.to_vec();
            if d.len() % 2 == 1 {
                d.extend_from_slice(dashes);
            }
            stroke.dash = StrokeDash::new(d, dash_offset);
        }
        let mask = self.clips.last().cloned().flatten();
        self.pixmap.stroke_path(path, paint, &stroke, Transform::identity(), mask.as_ref());
        self.dirty = true;
    }

    /// `clearRect`: the area becomes transparent (within the clip).
    pub fn clear(&mut self, path: &Path) {
        let paint = Paint { shader: Shader::SolidColor(Color::TRANSPARENT), blend_mode: BlendMode::Clear, ..Paint::default() };
        let mask = self.clips.last().cloned().flatten();
        self.pixmap.fill_path(path, &paint, FillRule::Winding, Transform::identity(), mask.as_ref());
        self.dirty = true;
    }

    pub fn clip(&mut self, path: &Path, even_odd: bool) {
        let rule = if even_odd { FillRule::EvenOdd } else { FillRule::Winding };
        let (w, h) = (self.pixmap.width(), self.pixmap.height());
        let top = self.clips.last_mut().expect("the clip stack is never empty");
        match top {
            Some(m) => m.intersect_path(path, rule, true, Transform::identity()),
            None => {
                if let Some(mut m) = Mask::new(w, h) {
                    m.fill_path(path, rule, true, Transform::identity());
                    *top = Some(m);
                }
            }
        }
    }

    pub fn save(&mut self) {
        let top = self.clips.last().cloned().flatten();
        if self.clips.len() < 1024 {
            self.clips.push(top);
        }
    }

    pub fn restore(&mut self) {
        if self.clips.len() > 1 {
            self.clips.pop();
        }
    }

    /// `getImageData`: un-premultiplied RGBA of a rectangle (outside the bitmap: 0).
    pub fn read(&self, x: i64, y: i64, w: u32, h: u32) -> Vec<u8> {
        let mut out = vec![0u8; (w as usize) * (h as usize) * 4];
        let (pw, ph) = (self.pixmap.width() as i64, self.pixmap.height() as i64);
        let data = self.pixmap.data();
        for row in 0..h as i64 {
            let sy = y + row;
            if sy < 0 || sy >= ph {
                continue;
            }
            for col in 0..w as i64 {
                let sx = x + col;
                if sx < 0 || sx >= pw {
                    continue;
                }
                let s = ((sy * pw + sx) * 4) as usize;
                let d = ((row * w as i64 + col) * 4) as usize;
                let a = data[s + 3];
                for k in 0..3 {
                    out[d + k] = if a == 0 { 0 } else { ((data[s + k] as u32 * 255 + a as u32 / 2) / a as u32).min(255) as u8 };
                }
                out[d + 3] = a;
            }
        }
        out
    }

    /// `putImageData`: writes un-premultiplied RGBA at (x, y), replacing (not blending).
    pub fn write(&mut self, rgba: &[u8], w: u32, h: u32, x: i64, y: i64) {
        let (pw, ph) = (self.pixmap.width() as i64, self.pixmap.height() as i64);
        let data = self.pixmap.data_mut();
        for row in 0..h as i64 {
            let dy = y + row;
            if dy < 0 || dy >= ph {
                continue;
            }
            for col in 0..w as i64 {
                let dx = x + col;
                let s = ((row * w as i64 + col) * 4) as usize;
                if dx < 0 || dx >= pw || s + 3 >= rgba.len() {
                    continue;
                }
                let d = ((dy * pw + dx) * 4) as usize;
                let a = rgba[s + 3] as u32;
                for k in 0..3 {
                    data[d + k] = ((rgba[s + k] as u32 * a + 127) / 255) as u8;
                }
                data[d + 3] = a as u8;
            }
        }
        self.dirty = true;
    }

    /// `drawImage` of another canvas: its (sx, sy, sw, sh) part into the destination
    /// rectangle, under `xf` (the context's transform).
    #[allow(clippy::too_many_arguments)]
    pub fn draw(&mut self, src: &Pixmap, s: [f32; 4], d: [f32; 4], xf: [f32; 6], alpha: f32, blend: usize) {
        let [sx, sy, sw, sh] = s;
        let [dx, dy, dw, dh] = d;
        if sw <= 0.0 || sh <= 0.0 || dw <= 0.0 || dh <= 0.0 {
            return;
        }
        let ctm = Transform::from_row(xf[0], xf[1], xf[2], xf[3], xf[4], xf[5]);
        let place = ctm.pre_translate(dx, dy).pre_scale(dw / sw, dh / sh).pre_translate(-sx, -sy);
        let pattern =
            tiny_skia::Pattern::new(src.as_ref(), SpreadMode::Pad, tiny_skia::FilterQuality::Bilinear, alpha.clamp(0.0, 1.0), place);
        let paint = Paint { shader: pattern, blend_mode: BLENDS.get(blend).copied().unwrap_or(BlendMode::SourceOver), ..Paint::default() };
        let Some(rect) = tiny_skia::Rect::from_xywh(dx, dy, dw, dh) else { return };
        let mask = self.clips.last().cloned().flatten();
        let path = PathBuilder::from_rect(rect);
        self.pixmap.fill_path(&path, &paint, FillRule::Winding, ctm, mask.as_ref());
        self.dirty = true;
    }

    pub fn png(&self) -> Option<Vec<u8>> {
        self.pixmap.encode_png().ok()
    }

    /// A bitmap copy (for drawing one canvas onto another).
    pub fn snapshot(&self) -> Pixmap {
        self.pixmap.clone()
    }

    #[cfg(test)]
    pub fn has_clip(&self) -> bool {
        self.mask().is_some()
    }
}

// ---------------------------------------------------------------------------------------
// Text

/// A parsed CSS `font` value.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Font {
    pub size: f32,
    pub weight: u16,
    pub italic: bool,
    pub families: Vec<String>,
}

/// Parses a CSS `font` shorthand (`italic bold 16px/1.2 "Inter", sans-serif`).
pub(crate) fn parse_font(s: &str) -> Option<Font> {
    let mut font = Font { size: 10.0, weight: 400, italic: false, families: Vec::new() };
    let mut rest = s.trim();
    loop {
        let (word, tail) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
        let lw = word.to_ascii_lowercase();
        match lw.as_str() {
            "italic" | "oblique" => font.italic = true,
            "bold" | "bolder" => font.weight = 700,
            "lighter" => font.weight = 300,
            "normal" | "small-caps" => {}
            w if w.len() == 3 && w.parse::<u16>().is_ok() => font.weight = w.parse().ok()?,
            _ => {
                let size = lw.split('/').next()?;
                let (num, unit) = size.split_at(size.find(|c: char| c.is_ascii_alphabetic() || c == '%').unwrap_or(size.len()));
                let n: f32 = num.parse().ok()?;
                font.size = match unit {
                    "px" | "" => n,
                    "pt" => n * 4.0 / 3.0,
                    "em" | "rem" => n * 16.0,
                    "%" => n / 100.0 * 16.0,
                    _ => return None,
                };
                font.families = tail.split(',').map(|f| f.trim().trim_matches(['"', '\'']).to_string()).filter(|f| !f.is_empty()).collect();
                if font.families.is_empty() {
                    font.families.push("sans-serif".into());
                }
                return (font.size.is_finite() && font.size > 0.0).then_some(font);
            }
        }
        if tail.is_empty() {
            return None;
        }
        rest = tail.trim_start();
    }
}

struct Fonts {
    db: fontdb::Database,
    /// Loaded font files, by face.
    data: HashMap<fontdb::ID, (Arc<Vec<u8>>, u32)>,
}

thread_local! {
    static FONTS: RefCell<Option<Fonts>> = const { RefCell::new(None) };
}

/// Runs `f` with the face that best matches `font` (system fonts, loaded on first use).
fn with_face<R>(font: &Font, f: impl FnOnce(&ttf_parser::Face) -> R) -> Option<R> {
    FONTS.with_borrow_mut(|fonts| {
        let fonts = fonts.get_or_insert_with(|| {
            let mut db = fontdb::Database::new();
            db.load_system_fonts();
            Fonts { db, data: HashMap::new() }
        });
        let families: Vec<fontdb::Family> = font
            .families
            .iter()
            .map(|f| match f.to_ascii_lowercase().as_str() {
                "serif" => fontdb::Family::Serif,
                "monospace" => fontdb::Family::Monospace,
                "cursive" => fontdb::Family::Cursive,
                "fantasy" => fontdb::Family::Fantasy,
                "sans-serif" | "system-ui" => fontdb::Family::SansSerif,
                _ => fontdb::Family::Name(f),
            })
            .chain(std::iter::once(fontdb::Family::SansSerif))
            .collect();
        let query = fontdb::Query {
            families: &families,
            weight: fontdb::Weight(font.weight),
            style: if font.italic { fontdb::Style::Italic } else { fontdb::Style::Normal },
            ..Default::default()
        };
        let id = fonts.db.query(&query).or_else(|| fonts.db.faces().next().map(|f| f.id))?;
        if !fonts.data.contains_key(&id) {
            let face = fonts.db.face(id)?;
            let bytes = match &face.source {
                fontdb::Source::File(path) => std::fs::read(path).ok()?,
                fontdb::Source::Binary(b) => b.as_ref().as_ref().to_vec(),
                fontdb::Source::SharedFile(_, b) => b.as_ref().as_ref().to_vec(),
            };
            fonts.data.insert(id, (Arc::new(bytes), face.index));
        }
        let (bytes, index) = fonts.data.get(&id)?;
        let face = ttf_parser::Face::parse(bytes, *index).ok()?;
        Some(f(&face))
    })
}

struct Outline(PathBuilder, f32, f32, f32);

impl ttf_parser::OutlineBuilder for Outline {
    fn move_to(&mut self, x: f32, y: f32) {
        self.0.move_to(self.1 + x * self.3, self.2 - y * self.3);
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.0.line_to(self.1 + x * self.3, self.2 - y * self.3);
    }
    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        self.0.quad_to(self.1 + x1 * self.3, self.2 - y1 * self.3, self.1 + x * self.3, self.2 - y * self.3);
    }
    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        let s = self.3;
        self.0.cubic_to(self.1 + x1 * s, self.2 - y1 * s, self.1 + x2 * s, self.2 - y2 * s, self.1 + x * s, self.2 - y * s);
    }
    fn close(&mut self) {
        self.0.close();
    }
}

/// Text metrics: (width, ascent, descent) in px.
pub(crate) fn measure(font: &Font, text: &str) -> (f32, f32, f32) {
    with_face(font, |face| {
        let scale = font.size / face.units_per_em() as f32;
        let width: f32 =
            text.chars().map(|c| face.glyph_index(c).and_then(|g| face.glyph_hor_advance(g)).unwrap_or(0) as f32 * scale).sum();
        (width, face.ascender() as f32 * scale, -(face.descender() as f32) * scale)
    })
    // No fonts at all: an estimate, so layouts still work.
    .unwrap_or((text.chars().count() as f32 * font.size * 0.55, font.size * 0.8, font.size * 0.2))
}

/// The outline of `text` with its baseline origin at (x, y) after alignment
/// (`align`: 0 start/left, 1 center, 2 end/right; `baseline`: 0 alphabetic, 1 top,
/// 2 middle, 3 bottom, 4 hanging), squeezed to `max_width`, then transformed by `xf`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn text_path(
    font: &Font,
    text: &str,
    x: f32,
    y: f32,
    align: u8,
    baseline: u8,
    max_width: Option<f32>,
    xf: [f32; 6],
) -> Option<Path> {
    with_face(font, |face| {
        let scale = font.size / face.units_per_em() as f32;
        let (ascent, descent) = (face.ascender() as f32 * scale, -(face.descender() as f32) * scale);
        let width: f32 =
            text.chars().map(|c| face.glyph_index(c).and_then(|g| face.glyph_hor_advance(g)).unwrap_or(0) as f32 * scale).sum();
        let squeeze = max_width.filter(|m| *m > 0.0 && width > *m).map_or(1.0, |m| m / width);
        let start = match align {
            1 => -width * squeeze / 2.0,
            2 => -width * squeeze,
            _ => 0.0,
        };
        let base = match baseline {
            1 => ascent,
            2 => (ascent - descent) / 2.0,
            3 => -descent,
            4 => ascent * 0.8,
            _ => 0.0,
        };
        let mut out = Outline(PathBuilder::new(), 0.0, 0.0, scale);
        let mut pen = 0.0;
        for c in text.chars() {
            let Some(g) = face.glyph_index(c) else { continue };
            out.1 = pen;
            out.2 = 0.0;
            face.outline_glyph(g, &mut out);
            pen += face.glyph_hor_advance(g).unwrap_or(0) as f32 * scale;
        }
        let path = out.0.finish()?;
        let place =
            Transform::from_row(xf[0], xf[1], xf[2], xf[3], xf[4], xf[5]).pre_translate(x + start, y + base).pre_scale(squeeze, 1.0);
        path.transform(place)
    })
    .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn font_shorthands_parse() {
        assert_eq!(
            parse_font("10px sans-serif"),
            Some(Font { size: 10.0, weight: 400, italic: false, families: vec!["sans-serif".into()] })
        );
        let f = parse_font("italic bold 12pt/1.5 \"Fira Sans\", serif").unwrap();
        assert_eq!((f.size, f.weight, f.italic), (16.0, 700, true));
        assert_eq!(f.families, ["Fira Sans", "serif"]);
        assert_eq!(parse_font("600 2em monospace").map(|f| (f.weight, f.size)), Some((600, 32.0)));
        assert_eq!(parse_font("bold"), None, "a size is required");
    }

    #[test]
    fn fills_clips_and_reads_back() {
        let mut cs = Canvases::default();
        let n = NodeId(1);
        cs.reset(n, 4, 4);
        let c = cs.get_mut(n).unwrap();
        let red = paint(&[0.0, 0.0, 1.0, 255.0, 0.0, 0.0, 1.0]).unwrap();
        c.save();
        c.clip(&path(&[0.0, 0.0, 0.0, 1.0, 2.0, 0.0, 1.0, 2.0, 4.0, 1.0, 0.0, 4.0, 4.0]).unwrap(), false);
        c.fill(&path(&[0.0, 0.0, 0.0, 1.0, 4.0, 0.0, 1.0, 4.0, 4.0, 1.0, 0.0, 4.0, 4.0]).unwrap(), &red, false);
        c.restore();
        assert!(!c.has_clip());
        let px = c.read(0, 0, 4, 1);
        assert_eq!(&px[0..4], &[255, 0, 0, 255], "inside the clip");
        assert_eq!(&px[12..16], &[0, 0, 0, 0], "outside the clip");
        c.write(&[0, 0, 255, 128], 1, 1, 3, 3);
        assert_eq!(c.read(3, 3, 1, 1), [0, 0, 255, 128], "put/get round-trips (premultiplication aside)");
        c.clear(&path(&[0.0, 0.0, 0.0, 1.0, 1.0, 0.0, 1.0, 1.0, 1.0, 1.0, 0.0, 1.0, 4.0]).unwrap());
        assert_eq!(c.read(0, 0, 1, 1), [0, 0, 0, 0]);
        let frames = cs.take_frames();
        assert_eq!(frames.len(), 1);
        assert!(cs.take_frames().is_empty(), "only changed canvases are sent");
    }
}
