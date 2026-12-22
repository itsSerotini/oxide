//! Fragments (layout output, relative coordinates) and their flattening into a display
//! list in page coordinates: painting order (CSS 2.1 Appendix E, simplified), overflow
//! clips, opacity, and link hit-regions.

use std::sync::Arc;

use oxide_css::style::BgSize;
use oxide_css::values::{LengthPercentage as LP, Rgba};
use oxide_html::NodeId;

use crate::Rect;
use crate::text::FontSpec;

/// Corner radii in px: top-left, top-right, bottom-right, bottom-left.
pub type Radii = [f32; 4];

#[derive(Debug, Clone)]
pub struct Background {
    pub color: Rgba,
    pub radius: Radii,
}

/// A background or mask image layer.
#[derive(Debug, Clone)]
pub struct BgImage {
    /// Absolute URL (stylesheet URLs are resolved when sheets load).
    pub url: Arc<str>,
    pub size: BgSize,
    pub position: (LP, LP),
    pub repeat: (bool, bool),
    /// `Some(colour)` for `mask-image`: the image's alpha cuts out this colour.
    pub mask: Option<Rgba>,
    pub radius: Radii,
}

/// An outer `box-shadow` layer, resolved.
#[derive(Debug, Clone, PartialEq)]
pub struct ShadowPaint {
    pub x: f32,
    pub y: f32,
    pub blur: f32,
    pub spread: f32,
    pub color: Rgba,
}

/// A gradient background with its colours resolved.
#[derive(Debug, Clone, PartialEq)]
pub struct GradientPaint {
    pub shape: oxide_css::paint::GradientShape,
    pub stops: Vec<(Rgba, Option<LP>)>,
    pub repeating: bool,
    pub radius: Radii,
}

/// Scale and translation in page coordinates: `p ' = p * s + t`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Xf {
    pub sx: f32,
    pub sy: f32,
    pub tx: f32,
    pub ty: f32,
}

impl Xf {
    pub fn rect(&self, r: Rect) -> Rect {
        let (x0, y0) = (r.x * self.sx + self.tx, r.y * self.sy + self.ty);
        let (x1, y1) = (r.right() * self.sx + self.tx, r.bottom() * self.sy + self.ty);
        Rect::new(x0.min(x1), y0.min(y1), (x1 - x0).abs(), (y1 - y0).abs())
    }

    fn item(&self, it: &mut PaintItem) {
        let s = (self.sx.abs() + self.sy.abs()) * 0.5;
        match it {
            PaintItem::Rect { rect, radius, .. } => {
                *rect = self.rect(*rect);
                *radius = radius.map(|r| r * s);
            }
            PaintItem::Border { rect, paint } => {
                *rect = self.rect(*rect);
                paint.widths = paint.widths.map(|w| w * s);
                paint.radius = paint.radius.map(|r| r * s);
            }
            PaintItem::Shadow { rect, radius, blur, .. } => {
                *rect = self.rect(*rect);
                *radius = radius.map(|r| r * s);
                *blur *= s;
            }
            PaintItem::Text { x, y, width, font, baseline, .. } => {
                *x = *x * self.sx + self.tx;
                *y = *y * self.sy + self.ty;
                *width *= self.sx.abs();
                if (self.sy - 1.0).abs() > 1e-4 {
                    let mut f = font.clone();
                    f.size *= self.sy.abs();
                    f.line_height *= self.sy.abs();
                    f.letter_spacing *= self.sx.abs();
                    *font = f;
                    *baseline *= self.sy.abs();
                }
            }
            PaintItem::Placeholder { rect } | PaintItem::Image { rect, .. } | PaintItem::BackgroundImage { rect, .. } => {
                *rect = self.rect(*rect)
            }
            PaintItem::Gradient { rect, .. } => *rect = self.rect(*rect),
            PaintItem::PushClip(r) => *r = self.rect(*r),
            PaintItem::PushScroll(r, _) => *r = self.rect(*r),
            PaintItem::PopClip => {}
        }
    }
}

#[derive(Debug, Clone)]
pub struct BorderPaint {
    /// top, right, bottom, left
    pub widths: [f32; 4],
    pub colors: [Rgba; 4],
    pub radius: Radii,
}

/// Content painted by a fragment, in its local (border-box) coordinates.
#[derive(Debug, Clone)]
pub enum Item {
    Text {
        x: f32,
        /// Top of the run's own line box (`font.line_height` tall).
        y: f32,
        width: f32,
        text: String,
        font: FontSpec,
        color: Rgba,
        /// Baseline offset from `y`.
        baseline: f32,
        decoration: u8,
        decoration_color: Rgba,
        link: Hit,
    },
    Rect {
        rect: Rect,
        color: Rgba,
        radius: Radii,
    },
    Border {
        rect: Rect,
        paint: BorderPaint,
    },
    /// An `<img>`; the painter looks up its decoded image by element.
    Image {
        rect: Rect,
        node: NodeId,
    },
    /// An embedded object that isn't rendered (video, iframe…).
    Placeholder {
        rect: Rect,
    },
    /// Where a text field's characters are (not painted: for caret placement).
    Field(Box<TextField>),
}

impl Item {
    pub fn translate(&mut self, dx: f32, dy: f32) {
        match self {
            Item::Text { x, y, .. } => {
                *x += dx;
                *y += dy;
            }
            Item::Rect { rect, .. } | Item::Border { rect, .. } | Item::Placeholder { rect } | Item::Image { rect, .. } => {
                *rect = rect.translate(dx, dy)
            }
            Item::Field(f) => f.translate(dx, dy),
        }
    }
}

/// One visual line of a text field.
#[derive(Debug, Clone, PartialEq)]
pub struct FieldLine {
    /// Where the line's first character starts (after the field's scrolling).
    pub x: f32,
    pub y: f32,
    pub height: f32,
    /// Index (in chars) of the line's first character in the field's value.
    pub start: usize,
    /// Each character boundary's offset from `x` (one more entry than characters).
    pub xs: Vec<f32>,
}

/// A text field's character geometry, so a click can place the caret and the UI can
/// find the caret (for IME). Page coordinates, unscrolled by scroll containers.
#[derive(Debug, Clone, PartialEq)]
pub struct TextField {
    pub node: NodeId,
    /// The field's content box (its visible text area).
    pub rect: Rect,
    pub lines: Vec<FieldLine>,
    /// The scroll container it's inside, if any.
    pub scroller: Option<usize>,
}

impl TextField {
    fn translate(&mut self, dx: f32, dy: f32) {
        self.rect = self.rect.translate(dx, dy);
        for l in &mut self.lines {
            l.x += dx;
            l.y += dy;
        }
    }

    /// The character boundary nearest to page point (x, y): lines by y (clamped to the
    /// first and last), then the boundary by x.
    pub fn caret_at(&self, x: f32, y: f32) -> usize {
        let Some(line) = self.lines.iter().find(|l| y < l.y + l.height).or(self.lines.last()) else { return 0 };
        let i =
            line.xs.iter().enumerate().min_by(|a, b| (line.x + a.1 - x).abs().total_cmp(&(line.x + b.1 - x).abs())).map_or(0, |(i, _)| i);
        line.start + i
    }

    /// Where the caret before character `caret` is drawn: (x, top, height).
    pub fn caret_rect(&self, caret: usize) -> Option<Rect> {
        let line = self.lines.iter().rev().find(|l| l.start <= caret)?;
        let x = line.xs.get(caret - line.start).or(line.xs.last())?;
        Some(Rect::new(line.x + x, line.y, 1.0, line.height))
    }
}

#[derive(Debug, Clone, Default)]
pub struct Fragment {
    /// Border box, relative to the parent fragment's border box.
    pub rect: Rect,
    /// `position: relative` offset, applied when painting.
    pub rel: (f32, f32),
    pub items: Vec<Item>,
    pub children: Vec<Fragment>,
    pub background: Option<Background>,
    pub border: Option<BorderPaint>,
    /// `outline`, drawn outside the border box (offset by `.1`) after the content.
    pub outline: Option<(BorderPaint, f32)>,
    pub background_image: Option<BgImage>,
    pub gradient: Option<Arc<GradientPaint>>,
    pub shadows: Vec<ShadowPaint>,
    /// `transform` and its origin, resolved against the border box when painting.
    pub transform: Option<(oxide_css::paint::Transform, (LP, LP))>,
    /// Clip descendants to the padding box (`overflow` other than visible).
    pub clip: Option<Rect>,
    /// The clip scrolls its content (`overflow-y: auto | scroll`).
    pub scrollable: bool,
    pub positioned: bool,
    pub z: i32,
    pub opacity: f32,
    pub visible: bool,
    /// `pointer-events: none`: painted, but the pointer goes through it.
    pub no_hit: bool,
    pub node: Option<NodeId>,
    pub link: Option<NodeId>,
    /// First line's baseline from the border-box top.
    pub baseline: Option<f32>,
    /// Bottom margin collapsed through from the last child (margin collapsing).
    pub collapsed_bottom: Option<f32>,
    /// Where this box's out-of-flow children would have been (layout's own use).
    pub(crate) statics: Vec<StaticPosition>,
    /// The box is the containing block of the absolutely positioned boxes in it.
    pub(crate) contains_absolute: bool,
}

/// The static position of an absolutely positioned box: where it goes on an axis it has
/// no offsets on. `rect` (in its parent's border box) is the space it is aligned in, at
/// `align` (0: start, 1: end) on each axis. Empty in block layout: just a point.
#[derive(Debug, Clone, Copy)]
pub(crate) struct StaticPosition {
    /// Address of the box, which identifies it.
    pub of: usize,
    pub rect: Rect,
    pub align: (f32, f32),
}

impl Fragment {
    pub fn new() -> Self {
        Self { opacity: 1.0, visible: true, ..Default::default() }
    }

    /// Moves everything inside the fragment down (table-cell vertical alignment,
    /// buttons).
    pub fn shift_content(&mut self, dy: f32) {
        if dy == 0.0 {
            return;
        }
        for it in &mut self.items {
            it.translate(0.0, dy);
        }
        for c in &mut self.children {
            c.rect.y += dy;
        }
        for s in &mut self.statics {
            s.rect.y += dy;
        }
        if let Some(b) = &mut self.baseline {
            *b += dy;
        }
    }
}

/// What the painter draws, in page coordinates.
#[derive(Debug, Clone)]
pub enum PaintItem {
    Rect {
        rect: Rect,
        color: Rgba,
        radius: Radii,
    },
    Border {
        rect: Rect,
        paint: BorderPaint,
    },
    Text {
        x: f32,
        y: f32,
        width: f32,
        text: String,
        font: FontSpec,
        color: Rgba,
        baseline: f32,
    },
    Placeholder {
        rect: Rect,
    },
    Image {
        rect: Rect,
        node: NodeId,
    },
    /// A background (or mask) image painted over `rect`, the box's border box.
    BackgroundImage {
        rect: Rect,
        image: BgImage,
    },
    /// A gradient background over `rect` (the border box).
    Gradient {
        rect: Rect,
        paint: Arc<GradientPaint>,
    },
    /// A blurred outer box shadow (drawn under the box).
    Shadow {
        rect: Rect,
        radius: Radii,
        blur: f32,
        color: Rgba,
    },
    PushClip(Rect),
    /// A clip that also scrolls its contents by scroller `.1`'s offset (ended by `PopClip`).
    PushScroll(Rect, usize),
    PopClip,
}

impl PaintItem {
    /// Vertical extent, for culling (clips are never culled).
    pub fn y_range(&self) -> Option<(f32, f32)> {
        match self {
            PaintItem::Rect { rect, .. }
            | PaintItem::Border { rect, .. }
            | PaintItem::Placeholder { rect }
            | PaintItem::Image { rect, .. }
            | PaintItem::BackgroundImage { rect, .. }
            | PaintItem::Gradient { rect, .. } => Some((rect.y, rect.bottom())),
            PaintItem::Shadow { rect, blur, .. } => Some((rect.y - blur, rect.bottom() + blur)),
            PaintItem::Text { y, font, .. } => Some((*y, y + font.line_height.max(font.size * 1.3))),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct DisplayList {
    /// The [`Document::revision`](oxide_html::Document) laid out.
    pub revision: u64,
    pub items: Vec<PaintItem>,
    pub links: Vec<(Rect, NodeId)>,
    /// Element regions in paint order, for hit testing (later entries are on top).
    pub hits: Vec<(Rect, NodeId)>,
    /// Element boxes that can't be hit (`visibility: hidden`, or empty) but still have
    /// geometry: pages measure them and observe them entering the viewport.
    pub boxes: Vec<(Rect, NodeId)>,
    /// What inline elements reach around: the boxes and text of the elements in them.
    pub inlines: Vec<(Rect, NodeId)>,
    /// The scroll container each link and hit region is inside (parallel to `links` and
    /// `hits`), if any.
    pub link_scrollers: Vec<Option<usize>>,
    pub hit_scrollers: Vec<Option<usize>>,
    /// Scroll containers (`overflow: auto | scroll`), outer ones first.
    pub scrollers: Vec<Scroller>,
    pub width: f32,
    pub height: f32,
    /// The canvas background (propagated from the root or body element).
    pub background: Option<Rgba>,
    /// Text fields' character geometry.
    pub fields: Vec<TextField>,
}

/// A scroll container: its clip (padding box, page coordinates, unscrolled), how far its
/// content reaches, and the scroller it sits in.
#[derive(Debug, Clone, PartialEq)]
pub struct Scroller {
    pub node: Option<NodeId>,
    pub clip: Rect,
    pub content_bottom: f32,
    pub parent: Option<usize>,
}

impl Scroller {
    /// How far it can scroll.
    pub fn max_offset(&self) -> f32 {
        (self.content_bottom - self.clip.bottom()).max(0.0)
    }
}

impl DisplayList {
    /// Each element's border box in page coordinates: the union of its hit regions (an
    /// inline split over lines has several), or for elements that can't be hit
    /// (`visibility: hidden`, empty) their boxes. What scripts see as an element's geometry.
    pub fn element_boxes(&self) -> Vec<(NodeId, [f32; 4])> {
        let mut boxes: std::collections::HashMap<NodeId, [f32; 4]> = std::collections::HashMap::new();
        let hit: std::collections::HashSet<NodeId> = self.hits.iter().map(|(_, n)| *n).collect();
        let unhit = self.boxes.iter().filter(|(_, n)| !hit.contains(n));
        for (r, n) in self.hits.iter().chain(unhit).chain(&self.inlines) {
            boxes
                .entry(*n)
                .and_modify(|b| {
                    let (x0, y0) = (b[0].min(r.x), b[1].min(r.y));
                    let (x1, y1) = ((b[0] + b[2]).max(r.x + r.w), (b[1] + b[3]).max(r.y + r.h));
                    *b = [x0, y0, x1 - x0, y1 - y0];
                })
                .or_insert([r.x, r.y, r.w, r.h]);
        }
        boxes.into_iter().collect()
    }

    /// The total offset applied to content inside scroller `i` (its own and its ancestors').
    pub fn scroll_offset(&self, i: Option<usize>, offset: &dyn Fn(&Scroller) -> f32) -> f32 {
        let mut total = 0.0;
        let mut cur = i;
        while let Some(k) = cur {
            let s = &self.scrollers[k];
            total += offset(s).clamp(0.0, s.max_offset());
            cur = s.parent;
        }
        total
    }

    /// Whether a page point is visible through scroller `i`'s clip (and its ancestors').
    fn inside(&self, i: Option<usize>, x: f32, y: f32, offset: &dyn Fn(&Scroller) -> f32) -> bool {
        let mut cur = i;
        while let Some(k) = cur {
            let s = &self.scrollers[k];
            let c = s.clip.translate(0.0, -self.scroll_offset(s.parent, offset));
            if !c.contains(x, y) {
                return false;
            }
            cur = s.parent;
        }
        true
    }

    /// [`DisplayList::hit_at`] with scroll containers scrolled by `offset`.
    pub fn hit_at_scrolled(&self, x: f32, y: f32, offset: &dyn Fn(&Scroller) -> f32) -> Option<NodeId> {
        self.hits.iter().enumerate().rev().find_map(|(k, (r, n))| {
            let sc = self.hit_scrollers.get(k).copied().flatten();
            let dy = self.scroll_offset(sc, offset);
            (r.translate(0.0, -dy).contains(x, y) && self.inside(sc, x, y, offset)).then_some(*n)
        })
    }

    /// [`DisplayList::link_at`] with scroll containers scrolled by `offset`.
    pub fn link_at_scrolled(&self, x: f32, y: f32, offset: &dyn Fn(&Scroller) -> f32) -> Option<NodeId> {
        self.links.iter().enumerate().rev().find_map(|(k, (r, n))| {
            let sc = self.link_scrollers.get(k).copied().flatten();
            let dy = self.scroll_offset(sc, offset);
            (r.translate(0.0, -dy).contains(x, y) && self.inside(sc, x, y, offset)).then_some(*n)
        })
    }

    /// The caret a click at page point (x, y) puts in text field `node`, with scroll
    /// containers scrolled by `offset`.
    pub fn caret_at(&self, node: NodeId, x: f32, y: f32, offset: &dyn Fn(&Scroller) -> f32) -> Option<usize> {
        let f = self.fields.iter().rev().find(|f| f.node == node)?;
        Some(f.caret_at(x, y + self.scroll_offset(f.scroller, offset)))
    }

    /// A text field's geometry.
    pub fn field(&self, node: NodeId) -> Option<&TextField> {
        self.fields.iter().rev().find(|f| f.node == node)
    }

    /// The innermost scroll container under a page point, then its ancestors.
    pub fn scrollers_at(&self, x: f32, y: f32, offset: &dyn Fn(&Scroller) -> f32) -> Vec<usize> {
        let inner = (0..self.scrollers.len()).rev().find(|&i| self.inside(Some(i), x, y, offset));
        let mut out = Vec::new();
        let mut cur = inner;
        while let Some(k) = cur {
            out.push(k);
            cur = self.scrollers[k].parent;
        }
        out
    }

    /// The link under a page-coordinate point, topmost first.
    pub fn link_at(&self, x: f32, y: f32) -> Option<NodeId> {
        self.links.iter().rev().find(|(r, _)| r.contains(x, y)).map(|(_, n)| *n)
    }

    /// The topmost element under a page-coordinate point (text resolves to its parent).
    pub fn hit_at(&self, x: f32, y: f32) -> Option<NodeId> {
        self.hits.iter().rev().find(|(r, _)| r.contains(x, y)).map(|(_, n)| *n)
    }
}

/// What a text run belongs to: the enclosing link (if any) and its parent element.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Hit {
    pub link: Option<NodeId>,
    pub node: Option<NodeId>,
}

fn fade(c: Rgba, opacity: f32) -> Rgba {
    Rgba { a: (c.a as f32 * opacity).round() as u8, ..c }
}

/// A positioned fragment painted after its stacking context: its parent origin, opacity,
/// and the transforms of the ancestors it escapes (outermost first).
/// Positions in the output lists: items, hits, links, boxes.
type Mark = (usize, usize, usize, usize);

/// A positioned box painted later with its stacking context: its origin, opacity, the
/// transforms of the ancestors it escapes, and their clips (an `overflow` clip applies
/// to the positioned boxes it contains, which hang off their containing block).
type Deferred<'f> = (&'f Fragment, (f32, f32), f32, Vec<Xf>, Vec<Rect>);

struct Flattener {
    out: DisplayList,
    /// The scroll containers being painted into, innermost last.
    scroll_stack: Vec<usize>,
}

impl Flattener {
    /// Paints `f` at `origin` (its parent's border-box origin in page coordinates).
    /// Positioned descendants are collected into `deferred` with their origins.
    fn hit(&mut self, r: Rect, n: NodeId) {
        self.out.hits.push((r, n));
        self.out.hit_scrollers.push(self.scroll_stack.last().copied());
    }

    fn link(&mut self, r: Rect, n: NodeId) {
        self.out.links.push((r, n));
        self.out.link_scrollers.push(self.scroll_stack.last().copied());
    }

    fn mark(&self) -> Mark {
        (self.out.items.len(), self.out.hits.len(), self.out.links.len(), self.out.boxes.len())
    }

    /// Applies `xf` to everything painted since `from`.
    fn transform_since(&mut self, from: Mark, xf: &Xf) {
        for it in &mut self.out.items[from.0..] {
            xf.item(it);
        }
        for (r, _) in &mut self.out.hits[from.1..] {
            *r = xf.rect(*r);
        }
        for (r, _) in &mut self.out.links[from.2..] {
            *r = xf.rect(*r);
        }
        for (r, _) in &mut self.out.boxes[from.3..] {
            *r = xf.rect(*r);
        }
    }

    /// With `content`, records where this box's own content starts (after its background,
    /// borders and clip): negative z-index descendants are moved there.
    #[allow(clippy::too_many_arguments)] // the paint state of one recursion step
    fn paint<'f>(
        &mut self,
        f: &'f Fragment,
        origin: (f32, f32),
        opacity: f32,
        chain: &[Xf],
        clips: &[Rect],
        deferred: &mut Vec<Deferred<'f>>,
        content: Option<&mut Mark>,
    ) {
        let x = origin.0 + f.rect.x + f.rel.0;
        let y = origin.1 + f.rect.y + f.rel.1;
        let opacity = opacity * f.opacity;
        // Transparent boxes paint nothing, but pages measure them and the pointer hits them.
        let painted = f.visible && opacity > 0.0;
        let r = Rect::new(x, y, f.rect.w, f.rect.h);
        let start = self.mark();
        // This box's transform, about its origin, applied to everything it paints.
        let xf = f.transform.map(|(t, (ox, oy))| {
            let (px, py) = (x + ox.resolve(r.w), y + oy.resolve(r.h));
            Xf { sx: t.sx, sy: t.sy, tx: px * (1.0 - t.sx) + t.tx.resolve(r.w), ty: py * (1.0 - t.sy) + t.ty.resolve(r.h) }
        });
        let child_chain: Vec<Xf> = chain.iter().copied().chain(xf).collect();
        if painted {
            // The first shadow is on top.
            for s in f.shadows.iter().rev() {
                let rect = Rect::new(r.x + s.x - s.spread, r.y + s.y - s.spread, r.w + 2.0 * s.spread, r.h + 2.0 * s.spread);
                let base = f.background.as_ref().map_or_else(|| f.border.as_ref().map_or([0.0; 4], |b| b.radius), |b| b.radius);
                let radius = base.map(|v| if v > 0.0 { (v + s.spread).max(0.0) } else { 0.0 });
                self.out.items.push(PaintItem::Shadow { rect, radius, blur: s.blur, color: fade(s.color, opacity) });
            }
            if let Some(bg) = &f.background {
                self.out.items.push(PaintItem::Rect { rect: r, color: fade(bg.color, opacity), radius: bg.radius });
            }
            if let Some(g) = &f.gradient {
                self.out.items.push(PaintItem::Gradient { rect: r, paint: g.clone() });
            }
            if let Some(img) = &f.background_image {
                self.out.items.push(PaintItem::BackgroundImage { rect: r, image: img.clone() });
            }
            if let Some(b) = &f.border {
                let mut paint = b.clone();
                for c in &mut paint.colors {
                    *c = fade(*c, opacity);
                }
                self.out.items.push(PaintItem::Border { rect: r, paint });
            }
        }
        if let Some(link) = f.link
            && f.node == Some(link)
            && r.w > 0.0
            && r.h > 0.0
        {
            self.link(r, link);
        }
        if let Some(n) = f.node {
            if f.visible && !f.no_hit && r.w > 0.0 && r.h > 0.0 {
                self.hit(r, n);
            } else {
                self.out.boxes.push((r, n));
            }
        }
        let clipped = f.clip.map(|c| c.translate(x, y));
        // `overflow: auto | scroll` clips become scroll containers.
        let scroller = match clipped {
            Some(c) if f.scrollable => {
                let idx = self.out.scrollers.len();
                self.out.scrollers.push(Scroller {
                    node: f.node,
                    clip: c,
                    content_bottom: c.bottom(),
                    parent: self.scroll_stack.last().copied(),
                });
                self.out.items.push(PaintItem::PushScroll(c, idx));
                self.scroll_stack.push(idx);
                Some((idx, self.out.items.len(), self.out.hits.len()))
            }
            Some(c) => {
                self.out.items.push(PaintItem::PushClip(c));
                None
            }
            None => None,
        };
        if let Some(c) = content {
            *c = self.mark();
        }
        let child_clips: Vec<Rect> = match clipped {
            Some(c) if !f.scrollable => clips.iter().copied().chain([c]).collect(),
            _ => clips.to_vec(),
        };
        if f.visible {
            for it in &f.items {
                self.item(it, x, y, opacity);
            }
        }
        for c in &f.children {
            if c.positioned {
                deferred.push((c, (x, y), opacity, child_chain.clone(), child_clips.clone()));
            } else {
                self.paint(c, (x, y), opacity, &child_chain, &child_clips, deferred, None);
            }
        }
        if let Some((idx, from, hits_from)) = scroller {
            // How far the content reaches: the bottom of everything painted or hittable inside.
            let painted = self.out.items[from..].iter().filter_map(PaintItem::y_range).map(|(_, b)| b);
            let bottom = painted.chain(self.out.hits[hits_from..].iter().map(|(r, _)| r.bottom())).fold(0.0f32, f32::max);
            let s = &mut self.out.scrollers[idx];
            s.content_bottom = s.content_bottom.max(bottom);
            self.scroll_stack.pop();
        }
        if clipped.is_some() {
            self.out.items.push(PaintItem::PopClip);
        }
        if painted && let Some((o, offset)) = &f.outline {
            let d = offset + o.widths[0];
            let mut paint = o.clone();
            for c in &mut paint.colors {
                *c = fade(*c, opacity);
            }
            for r in &mut paint.radius {
                if *r > 0.0 {
                    *r += d.max(0.0);
                }
            }
            let rect = Rect::new(r.x - d, r.y - d, r.w + 2.0 * d, r.h + 2.0 * d);
            self.out.items.push(PaintItem::Border { rect, paint });
        }
        if let Some(xf) = xf {
            self.transform_since(start, &xf);
        }
    }

    fn item(&mut self, it: &Item, x: f32, y: f32, opacity: f32) {
        let from = self.out.items.len();
        match it {
            Item::Text { x: tx, y: ty, width, text, font, color, baseline, decoration, decoration_color, link } => {
                let (ax, ay) = (x + tx, y + ty);
                self.out.items.push(PaintItem::Text {
                    x: ax,
                    y: ay,
                    width: *width,
                    text: text.clone(),
                    font: font.clone(),
                    color: fade(*color, opacity),
                    baseline: *baseline,
                });
                if *decoration != 0 {
                    let t = (font.size / 14.0).max(1.0);
                    let base = ay + baseline;
                    let dc = fade(*decoration_color, opacity);
                    use oxide_css::style::{DECORATION_LINE_THROUGH, DECORATION_OVERLINE, DECORATION_UNDERLINE};
                    for (bit, dy) in [
                        (DECORATION_UNDERLINE, font.size * 0.12),
                        (DECORATION_OVERLINE, -font.size * 0.9),
                        (DECORATION_LINE_THROUGH, -font.size * 0.3),
                    ] {
                        if decoration & bit != 0 {
                            let r = Rect::new(ax, (base + dy).round(), *width, t);
                            self.out.items.push(PaintItem::Rect { rect: r, color: dc, radius: [0.0; 4] });
                        }
                    }
                }
                let r = Rect::new(ax, ay, *width, font.line_height);
                if let Some(l) = link.link {
                    self.link(r, l);
                }
                if let Some(n) = link.node {
                    self.hit(r, n);
                }
            }
            Item::Rect { rect, color, radius } => {
                self.out.items.push(PaintItem::Rect { rect: rect.translate(x, y), color: fade(*color, opacity), radius: *radius })
            }
            Item::Border { rect, paint } => self.out.items.push(PaintItem::Border { rect: rect.translate(x, y), paint: paint.clone() }),
            Item::Placeholder { rect } => self.out.items.push(PaintItem::Placeholder { rect: rect.translate(x, y) }),
            Item::Image { rect, node } => self.out.items.push(PaintItem::Image { rect: rect.translate(x, y), node: *node }),
            Item::Field(f) => {
                let mut f = (**f).clone();
                f.translate(x, y);
                f.scroller = self.scroll_stack.last().copied();
                self.out.fields.push(f);
            }
        }
        if opacity <= 0.0 {
            self.out.items.truncate(from);
        }
    }

    /// Paints the positioned descendants of a box (each one stacks its own): those with a
    /// negative z-index under the box's content (`content`, from [`Flattener::paint`]),
    /// the rest above it; each group by z-index, then in tree order.
    fn paint_positioned(&mut self, list: Vec<Deferred<'_>>, content: Mark) {
        let (mut below, mut above): (Vec<_>, Vec<_>) = list.into_iter().partition(|(f, ..)| f.z < 0);
        below.sort_by_key(|(f, ..)| f.z);
        above.sort_by_key(|(f, ..)| f.z);
        if !below.is_empty() {
            let start = self.mark();
            for d in below {
                self.paint_stacked(d);
            }
            self.move_since(start, content);
        }
        for d in above {
            self.paint_stacked(d);
        }
    }

    fn paint_stacked(&mut self, (f, origin, opacity, chain, clips): Deferred<'_>) {
        let mut nested = Vec::new();
        let start = self.mark();
        for c in &clips {
            self.out.items.push(PaintItem::PushClip(*c));
        }
        let mut content = self.mark();
        self.paint(f, origin, opacity, &chain, &clips, &mut nested, Some(&mut content));
        // Transforms of the ancestors it escaped, innermost first.
        for xf in chain.iter().rev() {
            self.transform_since(start, xf);
        }
        if !nested.is_empty() {
            self.paint_positioned(nested, content);
        }
        for _ in &clips {
            self.out.items.push(PaintItem::PopClip);
        }
    }

    /// Moves everything painted since `from` back to `to` (an earlier mark), keeping
    /// hit and link regions in paint order with it.
    fn move_since(&mut self, from: Mark, to: Mark) {
        fn rotate<T>(v: &mut [T], from: usize, to: usize) {
            if to < from {
                let n = v.len() - from;
                v[to..].rotate_right(n);
            }
        }
        rotate(&mut self.out.items, from.0, to.0);
        rotate(&mut self.out.hits, from.1, to.1);
        rotate(&mut self.out.hit_scrollers, from.1, to.1);
        rotate(&mut self.out.links, from.2, to.2);
        rotate(&mut self.out.link_scrollers, from.2, to.2);
        rotate(&mut self.out.boxes, from.3, to.3);
    }
}

pub fn flatten(root: &Fragment, width: f32, height: f32, background: Option<Rgba>) -> DisplayList {
    let mut fl = Flattener { out: DisplayList { width, height, background, ..Default::default() }, scroll_stack: Vec::new() };
    let mut deferred = Vec::new();
    let mut content = (0, 0, 0, 0);
    fl.paint(root, (0.0, 0.0), 1.0, &[], &[], &mut deferred, Some(&mut content));
    fl.paint_positioned(deferred, content);
    // The scrollable height covers overflowing content (e.g. `html { height: 100% }`).
    // Content inside clips (and scroll containers) only counts up to the clip.
    let mut depth = 0usize;
    let mut bottom = 0.0f32;
    for it in &fl.out.items {
        match it {
            PaintItem::PushClip(r) | PaintItem::PushScroll(r, _) => {
                if depth == 0 {
                    bottom = bottom.max(r.bottom());
                }
                depth += 1;
            }
            PaintItem::PopClip => depth = depth.saturating_sub(1),
            _ if depth == 0 => {
                if let Some((_, b)) = it.y_range() {
                    bottom = bottom.max(b);
                }
            }
            _ => {}
        }
    }
    fl.out.height = fl.out.height.max(bottom);
    fl.out
}
