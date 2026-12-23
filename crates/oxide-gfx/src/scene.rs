use crate::image::ImageDraw;
use crate::{Color, Point, Rect, TextKey};

const KIND_RECT_H: f32 = 0.0;
const KIND_RECT_V: f32 = 1.0;
const KIND_SHADOW: f32 = 2.0;
const KIND_SEGMENT: f32 = 3.0;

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
}

impl Quad {
    /// What it covers, unless it is invisible.
    pub fn covers(&self) -> Option<Rect> {
        // A shadow keeps what it leaves out in the other colours.
        let others = self.color2[3] > 0.0 || (self.border_color[3] > 0.0 && self.params[1] > 0.0);
        let visible = self.color[3] > 0.0 || (self.params[2] != KIND_SHADOW && others);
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
}

impl Scene {
    /// Empties the scene but keeps every allocation for the next frame.
    pub fn clear(&mut self) {
        self.layers.iter_mut().for_each(Layer::clear);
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
