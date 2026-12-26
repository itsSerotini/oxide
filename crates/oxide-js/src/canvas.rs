//! `<canvas>` 2D: each canvas's bitmap lives in the renderer (so `getImageData` reads
//! it back at once), rasterized with tiny-skia. The prelude keeps the context state
//! (styles, transform, current path) and hands this module device-space paths and
//! paints; pictures are drawn from [`Bitmaps`], which scripts know by number only. Text is drawn from system font outlines (fontdb + ttf-parser, without
//! shaping or font fallback). Changed bitmaps are published to the browser, which paints
//! them at the `<canvas>` box.
//!
//! Encodings used by the natives (flat number arrays, cheap to pass):
//! - path: `0 x y` move, `1 x y` line, `2 cx cy x y` quad, `3 c1x c1y c2x c2y x y` cubic,
//!   `4` close;
//! - paint: `kind blend alpha …`: kind 0 colour `r g b a`; 1 linear gradient
//!   `x0 y0 x1 y1 n (offset r g b a)×n`; 2 radial `x0 y0 r0 x1 y1 r1 n stops…`; 3 pattern
//!   `bitmap repeat-x repeat-y smooth a b c d e f`, placed by that matrix. `blend` indexes
//!   [`BLENDS`]; colours are 0–255 with alpha 0–1;
//! - shadow: nothing, or `r g b a blur dx dy`.
//!
//! What a page may not read (a picture of another origin's that didn't allow it) isn't
//! [`Bitmap::clean`], and neither is a canvas from the moment such a picture is used on it:
//! [`Canvas::read`] and [`Canvas::png`] have nothing for the page then. The browser says
//! what is clean, by the addresses the picture really came from.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;
use std::sync::Arc;

use oxide_html::NodeId;
use tiny_skia::{
    BlendMode, Color, FillRule, FilterQuality, GradientStop, LineCap, LineJoin, LinearGradient, Mask, Paint, Path, PathBuilder, Pattern,
    Pixmap, PixmapPaint, Point, PremultipliedColorU8, RadialGradient, Rect, Shader, SpreadMode, Stroke, StrokeDash, Transform,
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

/// Pixels to draw with: a picture's, what a video or a canvas shows, an `ImageBitmap`'s.
pub(crate) struct Bitmap {
    pixels: Arc<Pixmap>,
    /// Whether the page may read what it is.
    pub clean: bool,
    /// Half the size, a quarter, …, as they are needed.
    smaller: RefCell<Vec<Arc<Pixmap>>>,
}

impl Bitmap {
    fn new(pixels: Arc<Pixmap>, clean: bool) -> Rc<Self> {
        Rc::new(Self { pixels, clean, smaller: RefCell::default() })
    }

    /// Of premultiplied RGBA.
    pub fn from_pixels(w: u32, h: u32, rgba: Vec<u8>, clean: bool) -> Option<Rc<Self>> {
        let size = tiny_skia::IntSize::from_wh(w, h)?;
        (u64::from(w) * u64::from(h) <= MAX_PIXELS).then_some(())?;
        Some(Self::new(Arc::new(Pixmap::from_vec(rgba, size)?), clean))
    }

    pub fn size(&self) -> (u32, u32) {
        (self.pixels.width(), self.pixels.height())
    }

    /// The bytes it holds, with room for the smaller ones.
    pub fn bytes(&self) -> usize {
        let (mut w, mut h) = (self.pixels.width() as usize, self.pixels.height() as usize);
        let mut pixels = w * h;
        while w > 1 || h > 1 {
            (w, h) = ((w / 2).max(1), (h / 2).max(1));
            pixels += w * h;
        }
        pixels * 4
    }

    /// These pixels halved `times` times (as often as there is something to halve).
    fn level(&self, times: usize) -> Arc<Pixmap> {
        let mut smaller = self.smaller.borrow_mut();
        while smaller.len() < times {
            let last = smaller.last().unwrap_or(&self.pixels);
            let Some(half) = halve(last) else { break };
            smaller.push(Arc::new(half));
        }
        match times.min(smaller.len()) {
            0 => self.pixels.clone(),
            n => smaller[n - 1].clone(),
        }
    }
}

fn halve(of: &Pixmap) -> Option<Pixmap> {
    let (w, h) = (of.width(), of.height());
    if w <= 1 && h <= 1 {
        return None;
    }
    let (to_w, to_h) = ((w / 2).max(1), (h / 2).max(1));
    let mut out = Pixmap::new(to_w, to_h)?;
    let from = of.data();
    let at = |x: u32, y: u32| (y.min(h - 1) as usize * w as usize + x.min(w - 1) as usize) * 4;
    for (i, px) in out.data_mut().as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let (x, y) = (i as u32 % to_w * 2, i as u32 / to_w * 2);
        let four = [at(x, y), at(x + 1, y), at(x, y + 1), at(x + 1, y + 1)];
        for (k, v) in px.iter_mut().enumerate() {
            *v = ((four.iter().map(|p| u32::from(from[p + k])).sum::<u32>() + 2) / 4) as u8;
        }
    }
    Some(out)
}

/// What a bitmap is for: whether it may go when there are too many.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Use {
    /// For the one call that follows.
    Once,
    /// A pattern. One that is let go paints nothing.
    Pattern,
    /// An `ImageBitmap`.
    Kept,
}

/// Most bytes of bitmaps the documents of one renderer hold.
const MAX_BITMAPS: usize = 256 << 20;

/// The bitmaps scripts hold, by number: of every document on this thread, so that one
/// document's canvas can be drawn on another's. Scripts never get at the pixels but through
/// a canvas, which knows whether they may.
#[derive(Default)]
struct Bitmaps {
    all: BTreeMap<u32, (Rc<Bitmap>, Use, u64)>,
    last: u32,
    bytes: usize,
    /// The one that is there for a single call: there is only ever one.
    once: Option<u32>,
}

thread_local! {
    static BITMAPS: RefCell<Bitmaps> = RefCell::default();
    static OWNERS: Cell<u64> = const { Cell::new(0) };
}

/// A document's hold on its bitmaps, which go with it.
pub(crate) struct Owner(u64);

impl Default for Owner {
    fn default() -> Self {
        OWNERS.set(OWNERS.get() + 1);
        Self(OWNERS.get())
    }
}

impl Drop for Owner {
    fn drop(&mut self) {
        // (At the thread's end the bitmaps may have gone first.)
        let _ = BITMAPS.try_with(|b| {
            let mut b = b.borrow_mut();
            let gone: Vec<u32> = b.all.iter().filter(|(_, v)| v.2 == self.0).map(|(id, _)| *id).collect();
            gone.into_iter().for_each(|id| drop(b.forget(id)));
        });
    }
}

impl Owner {
    /// Its number, or `None` if there are too many; and the bytes that were let go for it.
    pub fn hold(&self, bitmap: Rc<Bitmap>, what: Use) -> Option<(u32, usize)> {
        BITMAPS.with_borrow_mut(|b| {
            if what == Use::Once {
                // (Pages can ask for them without a use for them.)
                if let Some(last) = b.once.take() {
                    b.forget(last);
                }
                b.last = b.last.checked_add(1)?;
                b.once = Some(b.last);
                b.all.insert(b.last, (bitmap, what, self.0));
                return Some((b.last, 0));
            }
            let (bytes, before) = (bitmap.bytes(), b.bytes);
            while b.bytes + bytes > MAX_BITMAPS {
                let oldest = b.all.iter().find(|(_, v)| v.1 == Use::Pattern).map(|(id, _)| *id)?;
                b.forget(oldest);
            }
            let freed = before - b.bytes;
            b.last = b.last.checked_add(1)?;
            b.bytes += bytes;
            b.all.insert(b.last, (bitmap, what, self.0));
            Some((b.last, freed))
        })
    }
}

impl Bitmaps {
    fn forget(&mut self, id: u32) -> Option<Rc<Bitmap>> {
        let (bitmap, what, _) = self.all.remove(&id)?;
        if what != Use::Once {
            self.bytes -= bitmap.bytes();
        }
        Some(bitmap)
    }
}

pub(crate) fn bitmap(id: u32) -> Option<Rc<Bitmap>> {
    BITMAPS.with_borrow(|b| b.all.get(&id).map(|v| v.0.clone()))
}

/// Lets go of one, if it was `held` or for one call as said, and says how many bytes it had.
pub(crate) fn forget(id: u32, held: bool) -> usize {
    BITMAPS.with_borrow_mut(|b| {
        let is = b.all.get(&id).is_some_and(|v| (v.1 != Use::Once) == held);
        is.then(|| b.forget(id)).flatten().map_or(0, |b| b.bytes())
    })
}

#[cfg(test)]
pub(crate) fn held() -> usize {
    BITMAPS.with_borrow(|b| b.all.len())
}

/// Pictures scripts have drawn, so that the browser is asked for them once: the most lately
/// used, up to so many bytes (and the last one, however large).
#[derive(Default)]
pub(crate) struct Pictures {
    all: Vec<(String, Rc<Bitmap>)>,
}

const MAX_PICTURES: usize = 96 << 20;

impl Pictures {
    pub fn get(&mut self, key: &str) -> Option<Rc<Bitmap>> {
        let i = self.all.iter().position(|(k, _)| k == key)?;
        let found = self.all.remove(i);
        self.all.push(found);
        self.all.last().map(|(_, b)| b.clone())
    }

    pub fn put(&mut self, key: String, bitmap: Rc<Bitmap>) {
        self.all.push((key, bitmap));
        let mut held: usize = self.all.iter().map(|(_, b)| b.bytes()).sum();
        while held > MAX_PICTURES && self.all.len() > 1 {
            held -= self.all.remove(0).1.bytes();
        }
    }
}

/// `shadowColor`, `shadowBlur` and the offsets.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Shadow {
    color: [f32; 4],
    /// The standard deviation of the blur, in pixels.
    sigma: f32,
    dx: f32,
    dy: f32,
}

/// The most a shadow is blurred, so that what is far outside a canvas costs little.
const MAX_SIGMA: f32 = 100.0;

impl Shadow {
    pub fn new(v: &[f64]) -> Option<Self> {
        let &[r, g, b, a, blur, dx, dy] = v else { return None };
        let ok = v.iter().all(|v| v.is_finite()) && a > 0.0 && (blur > 0.0 || dx != 0.0 || dy != 0.0);
        let part = |v: f64| (v / 255.0).clamp(0.0, 1.0) as f32;
        ok.then(|| Self {
            color: [part(r), part(g), part(b), a.min(1.0) as f32],
            sigma: (blur as f32 / 2.0).clamp(0.0, MAX_SIGMA),
            dx: dx as f32,
            dy: dy as f32,
        })
    }
}

/// Blurs `w` × `h` alpha values: three runs of a box each way come close to a Gaussian, and
/// take the same time for any `sigma`.
fn blur(alpha: &[u8], w: usize, h: usize, sigma: f32) -> Vec<u8> {
    let mut from: Vec<u16> = alpha.iter().map(|a| u16::from(*a) << 8).collect();
    let mut to = vec![0u16; from.len()];
    let width = (4.0 * sigma * sigma + 1.0).sqrt();
    let r = ((width - 1.0) / 2.0) as usize;
    // The box ends within a pixel.
    let edge = (width - 1.0) / 2.0 - r as f32;
    let (mut w, mut h) = (w, h);
    for _ in 0..2 {
        for _ in 0..3 {
            for (row, out) in from.chunks_exact(w).zip(to.chunks_exact_mut(w)) {
                let at = |i: Option<usize>| i.and_then(|i| row.get(i)).map_or(0, |v| u32::from(*v));
                let mut sum: u32 = (0..r.min(w)).map(|i| at(Some(i))).sum();
                for (i, out) in out.iter_mut().enumerate() {
                    sum += at(Some(i + r));
                    let ends = at(i.checked_sub(r + 1)) + at(Some(i + r + 1));
                    *out = ((sum as f32 + edge * ends as f32) / width) as u16;
                    sum -= at(i.checked_sub(r));
                }
            }
            std::mem::swap(&mut from, &mut to);
        }
        // Rows become columns.
        for (y, row) in from.chunks_exact(w).enumerate() {
            row.iter().enumerate().for_each(|(x, v)| to[x * h + y] = *v);
        }
        std::mem::swap(&mut from, &mut to);
        (w, h) = (h, w);
    }
    from.into_iter().map(|v| ((u32::from(v) + 128) >> 8).min(255) as u8).collect()
}

/// What a shape is painted with.
pub(crate) struct Ink<'a> {
    paint: Paint<'a>,
    /// Only here, if it is a pattern that doesn't repeat both ways.
    within: Option<Within>,
    clean: bool,
}

#[derive(Clone, Copy)]
struct Within {
    size: (f32, f32),
    repeat: (bool, bool),
    /// Where the pattern's own space is.
    place: Transform,
}

impl Within {
    /// The part of `w` × `h` pixels it covers, seen through `moved`, and `clip`.
    fn mask(&self, w: u32, h: u32, moved: Transform, clip: Option<&Mask>) -> Option<Mask> {
        let place = self.place.post_concat(moved);
        let mut corners = [(0.0, 0.0), (w as f32, 0.0), (0.0, h as f32), (w as f32, h as f32)].map(|(x, y)| Point::from_xy(x, y));
        place.invert()?.map_points(&mut corners);
        let ends = |v: [f32; 4]| (v.iter().copied().fold(f32::MAX, f32::min) - 1.0, v.iter().copied().fold(f32::MIN, f32::max) + 1.0);
        let along = |repeats: bool, size: f32, v: [f32; 4]| if repeats { ends(v) } else { (0.0, size) };
        let (x0, x1) = along(self.repeat.0, self.size.0, corners.map(|p| p.x));
        let (y0, y1) = along(self.repeat.1, self.size.1, corners.map(|p| p.y));
        let area = PathBuilder::from_rect(Rect::from_ltrb(x0, y0, x1, y1)?).transform(place)?;
        match clip {
            Some(m) => {
                let mut m = m.clone();
                m.intersect_path(&area, FillRule::Winding, true, Transform::identity());
                Some(m)
            }
            None => {
                let mut m = Mask::new(w, h)?;
                m.fill_path(&area, FillRule::Winding, true, Transform::identity());
                Some(m)
            }
        }
    }
}

/// A path to fill or stroke.
enum Shape<'a> {
    Fill(&'a Path, FillRule),
    Stroke(&'a Path, &'a Stroke),
}

impl Shape<'_> {
    fn paint(&self, on: &mut Pixmap, ink: &Ink, moved: Transform, clip: Option<&Mask>) {
        let own;
        let clip = match &ink.within {
            Some(within) => {
                let Some(m) = within.mask(on.width(), on.height(), moved, clip) else { return };
                own = m;
                Some(&own)
            }
            None => clip,
        };
        match self {
            Self::Fill(path, rule) => on.fill_path(path, &ink.paint, *rule, moved, clip),
            Self::Stroke(path, stroke) => on.stroke_path(path, &ink.paint, stroke, moved, clip),
        }
    }

    /// Everything it paints is in here.
    fn bounds(&self) -> [f32; 4] {
        let (path, more) = match self {
            Self::Fill(path, _) => (path, 1.0),
            Self::Stroke(path, s) => (path, s.width * s.miter_limit.max(2.0) + 1.0),
        };
        let b = path.bounds();
        [b.left() - more, b.top() - more, b.right() + more, b.bottom() + more]
    }
}

/// `drawImage`: the `from` part (x, y, width, height) of a bitmap that is said to be `own`
/// large, onto `to`, placed by `place`.
pub(crate) struct Drawn {
    pub own: (f32, f32),
    pub from: [f32; 4],
    pub to: [f32; 4],
    pub place: Transform,
    pub alpha: f32,
    pub blend: usize,
    pub smooth: bool,
}

pub(crate) struct Canvas {
    pixmap: Arc<Pixmap>,
    /// Whether the page may read it.
    clean: bool,
    /// Clip masks (`clip()`), innermost last; `save()` pushes a copy, `restore()` pops.
    clips: Vec<Option<Mask>>,
    pub dirty: bool,
}

impl Canvas {
    fn new(w: u32, h: u32) -> Option<Self> {
        if w == 0 || h == 0 || (w as u64) * (h as u64) > MAX_PIXELS {
            return None;
        }
        Some(Canvas { pixmap: Arc::new(Pixmap::new(w, h)?), clean: true, clips: vec![None], dirty: true })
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

/// The bitmap a paint takes, which has to outlive what [`paint`] makes of it.
pub(crate) fn paint_bitmap(p: &[f64]) -> Option<Rc<Bitmap>> {
    (*p.first()? == 3.0).then(|| bitmap(*p.get(3)? as u32)).flatten()
}

/// Decodes a paint (see the module docs).
pub(crate) fn paint<'a>(p: &[f64], bitmap: Option<&'a Bitmap>) -> Option<Ink<'a>> {
    let (&kind, rest) = p.split_first()?;
    let blend = BLENDS.get(*rest.first()? as usize).copied().unwrap_or(BlendMode::SourceOver);
    let alpha = *rest.get(1)?;
    let d = rest.get(2..)?;
    let stops = |s: &[f64]| -> Option<Vec<GradientStop>> {
        let n = *s.first()? as usize;
        let s = s.get(1..n.checked_mul(5)?.checked_add(1)?)?;
        Some(
            s.as_chunks::<5>()
                .0
                .iter()
                .map(|c| GradientStop::new(c[0].clamp(0.0, 1.0) as f32, color(c[1], c[2], c[3], c[4], alpha)))
                .collect(),
        )
    };
    let mut within = None;
    let shader = match kind as u8 {
        0 => Shader::SolidColor(color(*d.first()?, *d.get(1)?, *d.get(2)?, *d.get(3)?, alpha)),
        1 => {
            let [x0, y0, x1, y1] = [d.first()?, d.get(1)?, d.get(2)?, d.get(3)?].map(|v| *v as f32);
            let s = stops(d.get(4..)?)?;
            LinearGradient::new(Point::from_xy(x0, y0), Point::from_xy(x1, y1), s, SpreadMode::Pad, Transform::identity())
                // A degenerate gradient paints nothing (HTML canvas spec).
                .unwrap_or(Shader::SolidColor(Color::TRANSPARENT))
        }
        3 => {
            // (Whoever holds none any more paints nothing.)
            let pixels = &*bitmap?.pixels;
            let &[_, x, y, smooth, ref m @ ..] = d else { return None };
            let m: [f32; 6] = <[f64; 6]>::try_from(m).ok()?.map(|v| v as f32);
            let place = matrix(m)?;
            let repeat = (x != 0.0, y != 0.0);
            within = (repeat != (true, true)).then(|| Within { size: (pixels.width() as f32, pixels.height() as f32), repeat, place });
            let quality = if smooth != 0.0 { FilterQuality::Bilinear } else { FilterQuality::Nearest };
            Pattern::new(pixels.as_ref(), SpreadMode::Repeat, quality, alpha.clamp(0.0, 1.0) as f32, place)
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
    Some(Ink { paint, within, clean: bitmap.is_none_or(|b| b.clean) })
}

/// A transform, if it has an inverse.
pub(crate) fn matrix(m: [f32; 6]) -> Option<Transform> {
    let [a, b, c, d, e, f] = m;
    let t = Transform::from_row(a, b, c, d, e, f);
    (m.iter().all(|v| v.is_finite()) && t.invert().is_some()).then_some(t)
}

impl Canvas {
    /// Paints a shape, and its shadow under it.
    fn show(&mut self, shape: &Shape, ink: &Ink, shadow: Option<Shadow>) {
        self.clean &= ink.clean;
        let mask = self.clips.last().cloned().flatten();
        if let Some(s) = shadow {
            self.cast(shape, ink, s, mask.as_ref());
        }
        shape.paint(Arc::make_mut(&mut self.pixmap), ink, Transform::identity(), mask.as_ref());
        self.dirty = true;
    }

    fn cast(&mut self, shape: &Shape, ink: &Ink, s: Shadow, clip: Option<&Mask>) -> Option<()> {
        // What of the shape can reach the canvas once it is moved and blurred.
        let margin = (s.sigma * 3.0).ceil() + 1.0;
        let (w, h) = (self.pixmap.width() as f32, self.pixmap.height() as f32);
        let [x0, y0, x1, y1] = shape.bounds();
        let cut = |v: f32, size: f32| v.clamp(-margin, size + margin);
        let (x0, x1) = (cut((x0 + s.dx).floor() - margin, w), cut((x1 + s.dx).ceil() + margin, w));
        let (y0, y1) = (cut((y0 + s.dy).floor() - margin, h), cut((y1 + s.dy).ceil() + margin, h));
        let mut layer = Pixmap::new((x1 - x0) as u32, (y1 - y0) as u32)?;
        let opaque = Ink { paint: Paint { blend_mode: BlendMode::SourceOver, ..ink.paint.clone() }, ..*ink };
        shape.paint(&mut layer, &opaque, Transform::from_translate(s.dx - x0, s.dy - y0), None);
        let mut alpha: Vec<u8> = layer.pixels().iter().map(|p| p.alpha()).collect();
        if s.sigma > 0.0 {
            alpha = blur(&alpha, layer.width() as usize, layer.height() as usize, s.sigma);
        }
        let [r, g, b, a] = s.color;
        for (px, alpha) in layer.pixels_mut().iter_mut().zip(alpha) {
            let a = a * f32::from(alpha);
            let part = |v: f32| (v * a).round() as u8;
            *px = PremultipliedColorU8::from_rgba(part(r), part(g), part(b), a.round() as u8)?;
        }
        let paint = PixmapPaint { blend_mode: ink.paint.blend_mode, ..PixmapPaint::default() };
        Arc::make_mut(&mut self.pixmap).draw_pixmap(x0 as i32, y0 as i32, layer.as_ref(), &paint, Transform::identity(), clip);
        Some(())
    }

    pub fn fill(&mut self, path: &Path, ink: &Ink, even_odd: bool, shadow: Option<Shadow>) {
        let rule = if even_odd { FillRule::EvenOdd } else { FillRule::Winding };
        self.show(&Shape::Fill(path, rule), ink, shadow);
    }

    pub fn stroke(
        &mut self,
        path: &Path,
        ink: &Ink,
        (width, cap, join, miter): (f32, u8, u8, f32),
        (dashes, dash_offset): (&[f32], f32),
        shadow: Option<Shadow>,
    ) {
        let mut stroke = Stroke { width: width.clamp(0.0, 1e5), miter_limit: miter.max(1.0), ..Stroke::default() };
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
        self.show(&Shape::Stroke(path, &stroke), ink, shadow);
    }

    /// `clearRect`: the area becomes transparent (within the clip).
    pub fn clear(&mut self, path: &Path) {
        let paint = Paint { shader: Shader::SolidColor(Color::TRANSPARENT), blend_mode: BlendMode::Clear, ..Paint::default() };
        let mask = self.clips.last().cloned().flatten();
        Arc::make_mut(&mut self.pixmap).fill_path(path, &paint, FillRule::Winding, Transform::identity(), mask.as_ref());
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

    /// `getImageData`: un-premultiplied RGBA of a rectangle (outside the bitmap: 0), unless
    /// the page may not read it.
    pub fn read(&self, x: i64, y: i64, w: u32, h: u32) -> Option<Vec<u8>> {
        self.clean.then_some(())?;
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
        Some(out)
    }

    /// `putImageData`: writes un-premultiplied RGBA at (x, y), replacing (not blending).
    pub fn write(&mut self, rgba: &[u8], w: u32, h: u32, x: i64, y: i64) {
        let (pw, ph) = (self.pixmap.width() as i64, self.pixmap.height() as i64);
        let data = Arc::make_mut(&mut self.pixmap).data_mut();
        // Only what falls on the canvas: the sizes are whatever the page says.
        for row in (-y).max(0)..(ph - y).min(h as i64) {
            let dy = y + row;
            for col in (-x).max(0)..(pw - x).min(w as i64) {
                let dx = x + col;
                let s = (row as usize * w as usize + col as usize).saturating_mul(4);
                if s.saturating_add(3) >= rgba.len() {
                    return;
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

    /// `drawImage`.
    pub fn draw(&mut self, src: &Bitmap, d: &Drawn, shadow: Option<Shadow>) -> Option<()> {
        // (Even if nothing of it is seen.)
        self.clean &= src.clean;
        let (w, h) = src.size();
        let finite = |v: &[f32]| v.iter().all(|v| v.is_finite());
        (finite(&d.from) && finite(&d.to) && d.own.0 > 0.0 && d.own.1 > 0.0).then_some(())?;
        // Either may be given from another corner; the picture isn't turned around.
        let upright = |[x, y, w, h]: [f32; 4]| [x.min(x + w), y.min(y + h), w.abs(), h.abs()];
        let ([mut sx, mut sy, mut sw, mut sh], [mut dx, mut dy, mut dw, mut dh]) = (upright(d.from), upright(d.to));
        let (kx, ky) = (w as f32 / d.own.0, h as f32 / d.own.1);
        (sx, sy, sw, sh) = (sx * kx, sy * ky, sw * kx, sh * ky);
        (sw > 0.0 && sh > 0.0).then_some(())?;
        // Only what is there of it, and as much less of the place for it.
        let cut = |s: &mut f32, len: &mut f32, d: &mut f32, to: &mut f32, size: f32| {
            let (from, end) = (s.clamp(0.0, size), (*s + *len).clamp(0.0, size));
            let k = *to / *len;
            (*d, *to) = (*d + (from - *s) * k, (end - from) * k);
            (*s, *len) = (from, end - from);
        };
        cut(&mut sx, &mut sw, &mut dx, &mut dw, w as f32);
        cut(&mut sy, &mut sh, &mut dy, &mut dh, h as f32);
        (sw > 0.0 && sh > 0.0 && dw > 0.0 && dh > 0.0).then_some(())?;
        // Much smaller: from pixels that are averages already.
        let t = d.place;
        let grows = (t.sx.hypot(t.ky) * dw / sw).max(t.kx.hypot(t.sy) * dh / sh);
        let times = if d.smooth && grows > 0.0 { (1.0 / grows).log2().floor().clamp(0.0, 12.0) as usize } else { 0 };
        let level = src.level(times);
        let (kx, ky) = (level.width() as f32 / w as f32, level.height() as f32 / h as f32);
        (sx, sy, sw, sh) = (sx * kx, sy * ky, sw * kx, sh * ky);
        // What is beside the part doesn't shine into it.
        let (x0, y0) = (sx.floor() as u32, sy.floor() as u32);
        let (x1, y1) = (((sx + sw).ceil() as u32).min(level.width()), ((sy + sh).ceil() as u32).min(level.height()));
        let part = if (x0, y0, x1, y1) == (0, 0, level.width(), level.height()) {
            level
        } else {
            let mut part = Pixmap::new(x1.checked_sub(x0)?, y1.checked_sub(y0)?)?;
            let (row, whole) = (part.width() as usize * 4, level.width() as usize * 4);
            for (y, to) in part.data_mut().chunks_exact_mut(row).enumerate() {
                let at = (y0 as usize + y) * whole + x0 as usize * 4;
                to.copy_from_slice(&level.data()[at..at + row]);
            }
            Arc::new(part)
        };
        let place = t.pre_translate(dx, dy).pre_scale(dw / sw, dh / sh).pre_translate(x0 as f32 - sx, y0 as f32 - sy);
        let quality = if d.smooth { FilterQuality::Bilinear } else { FilterQuality::Nearest };
        let shader = Pattern::new((*part).as_ref(), SpreadMode::Pad, quality, d.alpha.clamp(0.0, 1.0), place);
        let paint = Paint { shader, blend_mode: BLENDS.get(d.blend).copied().unwrap_or(BlendMode::SourceOver), ..Paint::default() };
        let path = PathBuilder::from_rect(Rect::from_xywh(dx, dy, dw, dh)?).transform(t)?;
        self.show(&Shape::Fill(&path, FillRule::Winding), &Ink { paint, within: None, clean: src.clean }, shadow);
        Some(())
    }

    /// Unless the page may not read it.
    pub fn png(&self) -> Option<Vec<u8>> {
        self.clean.then(|| self.pixmap.encode_png().unwrap_or_default())
    }

    /// What it shows now, for drawing it elsewhere.
    pub fn bitmap(&self) -> Rc<Bitmap> {
        Bitmap::new(self.pixmap.clone(), self.clean)
    }

    #[cfg(test)]
    pub fn has_clip(&self) -> bool {
        self.mask().is_some()
    }
}

/// `createImageBitmap`: the `from` part of a bitmap that is said to be `own` large, as `w` ×
/// `h` pixels, upside down if `flip`.
pub(crate) fn resized(src: &Bitmap, own: (f32, f32), from: [f32; 4], (w, h): (u32, u32), flip: bool) -> Option<Rc<Bitmap>> {
    let mut to = Canvas::new(w, h)?;
    let place = if flip { Transform::from_row(1.0, 0.0, 0.0, -1.0, 0.0, h as f32) } else { Transform::identity() };
    let all = [0.0, 0.0, w as f32, h as f32];
    to.draw(src, &Drawn { own, from, to: all, place, alpha: 1.0, blend: 9, smooth: true }, None);
    Some(Bitmap::new(to.pixmap, src.clean))
}

/// Of un-premultiplied RGBA, as in an `ImageData`.
pub(crate) fn of_data(rgba: &[u8], w: u32, h: u32) -> Option<Rc<Bitmap>> {
    let mut c = Canvas::new(w, h)?;
    c.write(rgba, w, h, 0, 0);
    Some(c.bitmap())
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
        let red = paint(&[0.0, 0.0, 1.0, 255.0, 0.0, 0.0, 1.0], None).unwrap();
        c.save();
        c.clip(&path(&[0.0, 0.0, 0.0, 1.0, 2.0, 0.0, 1.0, 2.0, 4.0, 1.0, 0.0, 4.0, 4.0]).unwrap(), false);
        c.fill(&path(&[0.0, 0.0, 0.0, 1.0, 4.0, 0.0, 1.0, 4.0, 4.0, 1.0, 0.0, 4.0, 4.0]).unwrap(), &red, false, None);
        c.restore();
        assert!(!c.has_clip());
        let px = c.read(0, 0, 4, 1).unwrap();
        assert_eq!(&px[0..4], &[255, 0, 0, 255], "inside the clip");
        assert_eq!(&px[12..16], &[0, 0, 0, 0], "outside the clip");
        c.write(&[0, 0, 255, 128], 1, 1, 3, 3);
        assert_eq!(c.read(3, 3, 1, 1).unwrap(), [0, 0, 255, 128], "put/get round-trips (premultiplication aside)");
        c.clear(&path(&[0.0, 0.0, 0.0, 1.0, 1.0, 0.0, 1.0, 1.0, 1.0, 1.0, 0.0, 1.0, 4.0]).unwrap());
        assert_eq!(c.read(0, 0, 1, 1).unwrap(), [0, 0, 0, 0]);
        let frames = cs.take_frames();
        assert_eq!(frames.len(), 1);
        assert!(cs.take_frames().is_empty(), "only changed canvases are sent");
    }
}
