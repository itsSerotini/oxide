use crate::image::ImageDraw;
use crate::{Color, Cut, Point, Rect, TextKey};

const KIND_RECT_H: f32 = 0.0;
const KIND_RECT_V: f32 = 1.0;
const KIND_SHADOW: f32 = 2.0;
const KIND_SEGMENT: f32 = 3.0;
const KIND_INSET: f32 = 4.0;
const KIND_SIDES: f32 = 5.0;

/// One GPU instance: a rounded rect, soft shadow or capsule stroke, evaluated as an SDF.
#[repr(C)]
#[derive(Debug, Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Quad {
    rect: [f32; 4],
    color: [f32; 4],
    color2: [f32; 4],
    border_color: [f32; 4],
    clip: [f32; 4],
    /// radius, border width, kind, extra (blur or stroke width)
    params: [f32; 4],
    /// Segment endpoints for strokes; corner radii (top-left, top-right, bottom-right,
    /// bottom-left) for rects and shadows.
    line: [f32; 4],
    /// A rounded rect around it that cuts it off (x, y, width, height), and its corners.
    cut: [[f32; 4]; 2],
}

/// A quad's places apart from the rest of it, to compare it with others elsewhere.
pub(crate) struct Parts {
    pub rect: Rect,
    /// Left, top, right, bottom.
    pub clip: [f32; 4],
    /// A stroke's ends, or the corners of what a shadow leaves out (others: of its rect).
    pub more: [f32; 4],
    /// What stays the same wherever it is.
    pub style: [f32; 16],
    /// How far it paints past its rect.
    pub reach: f32,
    /// One colour, edge to edge.
    pub plain: bool,
}

impl Quad {
    pub(crate) fn parts(&self) -> Parts {
        let [x, y, w, h] = self.rect;
        let (shadow, segment) = (self.is_shadow(), self.params[2] == KIND_SEGMENT);
        let [bx, by, bw, bh] = self.border_color;
        let (more, border, line) = match (shadow && self.params[1] > 0.0, segment) {
            (true, _) => ([bx, by, bx + bw, by + bh], [0.0; 4], self.line),
            (_, true) => (self.line, self.border_color, [0.0; 4]),
            _ => ([x, y, x + w, y + h], self.border_color, self.line),
        };
        let mut style = [0.0; 16];
        for (to, from) in style.chunks_mut(4).zip([self.color, self.color2, border, line]) {
            to.copy_from_slice(&from);
        }
        let mut parts = Parts { rect: Rect::new(x, y, w, h), clip: self.clip, more, style, reach: 0.0, plain: false };
        parts.plain = !shadow
            && !segment
            && self.params[2] != KIND_SIDES
            && self.color == self.color2
            && self.params[1] == 0.0
            && self.line == [0.0; 4]
            && self.cut[1] == [0.0; 4];
        parts.reach = if self.params[2] == KIND_SHADOW { self.params[3] } else { 0.0 };
        parts
    }

    /// An outer or an inner one.
    fn is_shadow(&self) -> bool {
        self.params[2] == KIND_SHADOW || self.params[2] == KIND_INSET
    }

    /// The same thing `z` times as large, from the window's corner. (Its clip isn't: it is
    /// set last.)
    pub fn zoomed(mut self, z: f32) -> Self {
        let shadow = self.is_shadow();
        let all = |v: &mut [f32; 4]| v.iter_mut().for_each(|v| *v *= z);
        all(&mut self.rect);
        all(&mut self.line);
        if shadow && self.params[1] > 0.0 {
            // What it leaves out.
            all(&mut self.border_color);
            all(&mut self.color2);
        }
        if self.params[2] == KIND_SIDES {
            // How wide they are.
            all(&mut self.color2);
        }
        self.params[0] *= z;
        if !shadow {
            self.params[1] *= z;
        }
        self.params[3] *= z;
        self
    }

    /// The same thing elsewhere, with what cuts it off.
    fn moved(mut self, dx: f32, dy: f32) -> Self {
        (self.rect[0], self.rect[1]) = (self.rect[0] + dx, self.rect[1] + dy);
        let edges = |v: &mut [f32; 4]| *v = [v[0] + dx, v[1] + dy, v[2] + dx, v[3] + dy];
        edges(&mut self.clip);
        (self.cut[0][0], self.cut[0][1]) = (self.cut[0][0] + dx, self.cut[0][1] + dy);
        if self.params[2] == KIND_SEGMENT {
            edges(&mut self.line);
        }
        if self.is_shadow() && self.params[1] > 0.0 {
            // What it leaves out.
            (self.border_color[0], self.border_color[1]) = (self.border_color[0] + dx, self.border_color[1] + dy);
        }
        self
    }

    /// The same rect with its corner at (x, y).
    #[cfg(test)]
    pub(crate) fn at(mut self, x: f32, y: f32) -> Self {
        (self.rect[0], self.rect[1]) = (x, y);
        self
    }

    /// Border width, kind and extra: the numbers [`Parts::style`] doesn't have.
    pub(crate) fn numbers(&self) -> [f32; 4] {
        self.params
    }

    /// Its rectangle and (first) colour.
    pub fn looks(&self) -> (Rect, [f32; 4]) {
        let [x, y, w, h] = self.rect;
        (Rect::new(x, y, w, h), self.color)
    }

    /// What it covers, unless it is invisible.
    pub fn covers(&self) -> Option<Rect> {
        // A shadow keeps what it leaves out in the other colours.
        let others = (self.color2[3] > 0.0 && self.params[2] != KIND_SIDES) || (self.border_color[3] > 0.0 && self.params[1] > 0.0);
        let visible = self.color[3] > 0.0 || (!self.is_shadow() && others);
        let [x, y, w, h] = self.rect;
        let [cx, cy, cw, ch] = self.clip;
        visible.then(|| Rect::new(x, y, w, h).intersect(&Rect::new(cx, cy, cw, ch)))
    }

    fn base(rect: Rect, color: Color, kind: f32) -> Self {
        let c = color.to_array();
        let e = Rect::EVERYTHING;
        Quad {
            rect: [rect.x, rect.y, rect.w, rect.h],
            color: c,
            color2: c,
            border_color: [0.0; 4],
            clip: [e.x, e.y, e.right(), e.bottom()],
            params: [0.0, 0.0, kind, 0.0],
            line: [0.0; 4],
            cut: [[0.0; 4]; 2],
        }
    }

    /// A filled rectangle.
    pub fn rect(rect: Rect, color: Color) -> Self {
        Self::base(rect, color, KIND_RECT_H)
    }

    /// A soft shadow under a rounded rect. Only floating overlays use these.
    pub fn shadow(rect: Rect, radius: f32, blur: f32, color: Color) -> Self {
        let mut q = Self::base(rect, color, KIND_SHADOW);
        q.params[0] = radius;
        q.line = [radius; 4];
        q.params[3] = blur;
        q
    }

    /// Leaves a rounded rect out of a shadow, with corners as in [`Self::radii`].
    pub fn except(mut self, inner: Rect, radii: [f32; 4]) -> Self {
        self.border_color = [inner.x, inner.y, inner.w, inner.h];
        self.color2 = radii;
        self.params[1] = 1.0;
        self
    }

    /// An inner shadow: `rect` is painted but for a hole, blurred at its edges. Corners as
    /// in [`Self::radii`].
    pub fn inset(rect: Rect, radii: [f32; 4], hole: (Rect, [f32; 4]), blur: f32, color: Color) -> Self {
        let mut q = Self::base(rect, color, KIND_INSET).radii(radii).except(hole.0, hole.1);
        q.params[3] = blur;
        q
    }

    /// Some sides of the border of a box with these corners (as in [`Self::radii`]) and
    /// widths: top, right, bottom, left. Where a side meets the next, each has its half.
    pub fn sides(rect: Rect, radii: [f32; 4], widths: [f32; 4], which: [bool; 4], color: Color) -> Self {
        let mut q = Self::base(rect, color, KIND_SIDES).radii(radii);
        q.color2 = widths;
        q.border_color = which.map(|w| if w { 1.0 } else { 0.0 });
        q
    }

    /// A round-capped stroke from `a` to `b`.
    pub fn segment(a: Point, b: Point, width: f32, color: Color) -> Self {
        let pad = width;
        let r = Rect::new(a.x.min(b.x) - pad, a.y.min(b.y) - pad, (a.x - b.x).abs() + 2.0 * pad, (a.y - b.y).abs() + 2.0 * pad);
        let mut q = Self::base(r, color, KIND_SEGMENT);
        q.params[3] = width;
        q.line = [a.x, a.y, b.x, b.y];
        q
    }

    pub fn radius(mut self, r: f32) -> Self {
        self.params[0] = r;
        self.line = [r; 4];
        self
    }

    /// Per-corner radii: top-left, top-right, bottom-right, bottom-left.
    pub fn radii(mut self, r: [f32; 4]) -> Self {
        self.params[0] = r.iter().copied().fold(0.0, f32::max);
        self.line = r;
        self
    }

    /// An inside border; widths are snapped to whole device pixels (min 1).
    pub fn border(mut self, width: f32, color: Color) -> Self {
        self.params[1] = width;
        self.border_color = color.to_array();
        self
    }

    /// Left-to-right gradient ending in `to`.
    pub fn gradient_h(mut self, to: Color) -> Self {
        self.color2 = to.to_array();
        self.params[2] = KIND_RECT_H;
        self
    }

    /// Top-to-bottom gradient ending in `to`.
    pub fn gradient_v(mut self, to: Color) -> Self {
        self.color2 = to.to_array();
        self.params[2] = KIND_RECT_V;
        self
    }

    /// A rounded box around it cuts it off. As with its clip, set it last.
    pub fn cut(mut self, cut: Cut) -> Self {
        self.cut = cut.floats();
        self
    }

    /// The box that [`Self::cut`] set, from the corner of its own, and its corners.
    pub(crate) fn cut_from(&self) -> Option<[f32; 8]> {
        let [[x, y, w, h], [a, b, c, d]] = self.cut;
        (self.cut[1] != [0.0; 4]).then(|| [x - self.rect[0], y - self.rect[1], w, h, a, b, c, d])
    }

    pub fn clip(mut self, clip: Rect) -> Self {
        self.clip = [clip.x, clip.y, clip.right(), clip.bottom()];
        self
    }
}

/// A run of shaped text placed in the scene; the shaped buffer lives in the text cache.
#[derive(Debug, Clone, Copy)]
pub struct TextItem {
    pub key: TextKey,
    pub x: f32,
    pub y: f32,
    pub clip: Rect,
    pub color: Color,
}

/// Paint order within a layer: `under` quads, then text, then `over` quads
/// (used for fade-out masks that sit on top of truncated text).
#[derive(Debug, Default)]
pub struct Layer {
    pub under: Vec<Quad>,
    /// Images, each drawn after the first `mark` quads of `under`.
    pub images: Vec<(usize, ImageDraw)>,
    pub text: Vec<TextItem>,
    pub over: Vec<Quad>,
}

impl Layer {
    fn clear(&mut self) {
        self.under.clear();
        self.text.clear();
        self.over.clear();
        self.images.clear();
    }

    pub fn is_empty(&self) -> bool {
        self.under.is_empty() && self.images.is_empty() && self.text.is_empty() && self.over.is_empty()
    }
}

/// A frame's worth of drawing, painted layer by layer.
#[derive(Debug, Default)]
pub struct Scene {
    layers: Vec<Layer>,
    /// What scrolls, and how far it has: a hint for keeping most of the last picture.
    pub scrollers: Vec<crate::Scroller>,
    /// What is painted into pictures of their own first: [`Turn`](crate::Turn)s show them.
    pub groups: Vec<Group>,
    /// The scene this one is to be a group of.
    around: Option<Box<Scene>>,
}

/// Part of a scene that is painted apart, and shown by an image with the same id.
#[derive(Debug)]
pub struct Group {
    pub id: u64,
    /// Its picture's corner is (0, 0).
    pub scene: Scene,
    /// How large the picture is, and how many of its pixels go on one of the screen's.
    pub size: (f32, f32),
    pub by: f32,
}

/// The scale to paint a picture of a group with, and its size in pixels: no longer than
/// `side`.
pub(crate) fn raster((w, h): (f32, f32), scale: f32, side: u32) -> (f32, (u32, u32)) {
    let scale = scale * (side as f32 / (w.max(h) * scale).max(1.0)).min(1.0);
    let px = |v: f32| ((v * scale - 0.01).ceil() as u32).clamp(1, side);
    (scale, (px(w), px(h)))
}

/// Bytes the pictures of all groups may take: if they would take more, they are coarser.
pub(crate) const GROUPS_MOST: u64 = 256 << 20;
/// Most groups in a scene: the others aren't painted.
pub(crate) const MAX_GROUPS: usize = 10_000;

/// How many bytes the pictures of `scene`'s groups take.
fn groups_size(scene: &Scene, scale: f32, coarse: f32, side: u32) -> u64 {
    let size = |g: &Group| {
        let (scale, px) = raster(g.size, scale * g.by * coarse, side);
        u64::from(px.0) * u64::from(px.1) * 4 + groups_size(&g.scene, scale, coarse, side)
    };
    scene.groups.iter().map(size).sum()
}

/// How much coarser the groups have to be to have room. In steps, so that pictures stay
/// while things move.
pub(crate) fn coarseness(scene: &Scene, scale: f32, side: u32) -> f32 {
    // (A pixel each is the least there is, and there are only so many of them.)
    let steps = std::iter::successors(Some(1.0f32), |c| Some(c * 0.75)).take(24);
    let mut last = 1.0;
    for coarse in steps {
        last = coarse;
        if groups_size(scene, scale, coarse, side) <= GROUPS_MOST {
            break;
        }
    }
    last
}

impl Scene {
    /// Empties the scene but keeps every allocation for the next frame.
    pub fn clear(&mut self) {
        self.layers.iter_mut().for_each(Layer::clear);
        self.scrollers.clear();
        self.groups.clear();
        self.around = None;
    }

    /// From here on, things go in a scene of their own.
    pub fn begin_group(&mut self) {
        let around = std::mem::take(self);
        self.around = Some(Box::new(around));
    }

    /// The scene since [`Self::begin_group`].
    pub fn end_group(&mut self) -> Scene {
        let around = self.around.take().map(|a| *a).unwrap_or_default();
        std::mem::replace(self, around)
    }

    /// The box around all that it paints.
    pub fn reach(&self, text: &mut crate::TextSystem) -> Option<Rect> {
        let mut all: Option<Rect> = None;
        let mut add = |r: Rect| {
            if r.w > 0.0 && r.h > 0.0 {
                let a = all.unwrap_or(r);
                let (x, y) = (a.x.min(r.x), a.y.min(r.y));
                all = Some(Rect::new(x, y, a.right().max(r.right()) - x, a.bottom().max(r.bottom()) - y));
            }
        };
        for l in &self.layers {
            for q in l.under.iter().chain(&l.over).filter(|q| q.covers().is_some()) {
                let p = q.parts();
                let [x0, y0, x1, y1] = p.clip;
                add(p.rect.inset(-p.reach).intersect(&Rect::new(x0, y0, x1 - x0, y1 - y0)));
            }
            l.images.iter().for_each(|(_, d)| add(d.bounds().intersect(&d.clip)));
            for t in &l.text {
                add(text.ink(t.key).rect.translate(t.x, t.y).inset(-1.0).intersect(&t.clip));
            }
        }
        all
    }

    /// Puts everything elsewhere.
    pub fn shift(&mut self, dx: f32, dy: f32) {
        for l in &mut self.layers {
            l.under.iter_mut().chain(&mut l.over).for_each(|q| *q = q.moved(dx, dy));
            for (_, d) in &mut l.images {
                (d.rect, d.clip, d.round) = (d.rect.translate(dx, dy), d.clip.translate(dx, dy), d.round.translate(dx, dy));
                d.cut = d.cut.translate(dx, dy);
            }
            for t in &mut l.text {
                (t.x, t.y, t.clip) = (t.x + dx, t.y + dy, t.clip.translate(dx, dy));
            }
        }
    }

    pub fn layer(&mut self, i: usize) -> &mut Layer {
        if self.layers.len() <= i {
            self.layers.resize_with(i + 1, Layer::default);
        }
        &mut self.layers[i]
    }

    pub fn layers(&self) -> &[Layer] {
        &self.layers
    }

    pub fn quad_count(&self) -> usize {
        self.layers.iter().map(|l| l.under.len() + l.over.len()).sum()
    }
}
