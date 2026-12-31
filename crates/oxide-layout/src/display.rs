//! Fragments (layout output, relative coordinates) and their flattening into a display
//! list in page coordinates: painting order (CSS 2.1 Appendix E, simplified), overflow
//! clips, opacity, and link hit-regions.

use oxide_css::usual::{HasUsual, Usual};
use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

use oxide_css::ComputedStyle;
use oxide_css::animate::Composited;
use oxide_css::look::{Fade, Filtered, LineStyle, Shape};
use oxide_css::paint::{ImageSource, Shadow};
use oxide_css::style::{BgRepeat, BgSize, ObjectFit};
use oxide_css::transform::{Affine, Transform};
use oxide_css::values::{ColorValue, LengthPercentage as LP, Rgba};
use oxide_html::NodeId;

use crate::Rect;
use crate::geometry::{Geometry, Metrics, Region, RegionKind, Scrolled, Space, SpaceKind, bounds};
use crate::text::FontSpec;

/// Corner radii in px: top-left, top-right, bottom-right, bottom-left.
pub type Radii = [f32; 4];

#[derive(Debug, Clone)]
pub struct Background {
    pub color: Rgba,
    pub radius: Radii,
    /// How far inside the border box it ends (`background-clip`), on each side.
    pub inset: [f32; 4],
}

/// One layer of a box's background, or its mask.
#[derive(Debug, Clone, PartialEq)]
pub struct Layer {
    pub image: ImageSource,
    /// What `currentcolor` is in it.
    pub current: Rgba,
    pub size: BgSize,
    pub position: (LP, LP),
    pub repeat: (BgRepeat, BgRepeat),
    /// `background-attachment: fixed`: placed in the viewport, whatever `area` is.
    pub fixed: bool,
    /// `Some(colour)` for `mask-image`: the image's alpha cuts out this colour.
    pub mask: Option<Rgba>,
    /// How far inside the border box it is placed, and is cut off.
    pub origin: [f32; 4],
    pub clip: [f32; 4],
}

/// How a picture sits in its box.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fit {
    pub fit: ObjectFit,
    pub position: (LP, LP),
    /// The corners of the box.
    pub radius: Radii,
}

/// `r` without `by` on each side (top, right, bottom, left).
pub fn inset(r: Rect, by: [f32; 4]) -> Rect {
    let [t, rt, b, l] = by;
    Rect::new(r.x + l.min(r.w), r.y + t.min(r.h), (r.w - l - rt).max(0.0), (r.h - t - b).max(0.0))
}

/// The corners of a box, `by` inside it.
pub fn inner_radii(radius: Radii, [t, r, b, l]: [f32; 4]) -> Radii {
    let [tl, tr, br, bl] = radius;
    [(tl, t, l), (tr, t, r), (br, b, r), (bl, b, l)].map(|(v, x, y)| (v - x.max(y)).max(0.0))
}

/// Scale and translation in page coordinates: `p ' = p * s + t`. (What turns or mirrors
/// makes a space of its own: [`SpaceKind::Turned`].)
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Xf {
    pub sx: f32,
    pub sy: f32,
    pub tx: f32,
    pub ty: f32,
}

impl Xf {
    pub const IDENTITY: Xf = Xf { sx: 1.0, sy: 1.0, tx: 0.0, ty: 0.0 };

    /// `t` of a box about its origin.
    fn of(t: &Transform, origin: (LP, LP), r: Rect) -> Xf {
        let m = about(t, origin, r);
        Xf { sx: m.a, sy: m.d, tx: m.e, ty: m.f }
    }

    pub fn affine(&self) -> Affine {
        Affine { e: self.tx, f: self.ty, ..Affine::scale(self.sx, self.sy) }
    }

    /// Does `inner` first, then this.
    pub fn after(&self, inner: &Xf) -> Xf {
        Xf { sx: self.sx * inner.sx, sy: self.sy * inner.sy, tx: inner.tx * self.sx + self.tx, ty: inner.ty * self.sy + self.ty }
    }

    /// What undoes it (`None`: it makes everything too small to tell apart).
    fn undone(&self) -> Option<Xf> {
        let (x, y) = (1.0 / self.sx, 1.0 / self.sy);
        (self.sx.abs() > 1e-3 && self.sy.abs() > 1e-3).then_some(Xf { sx: x, sy: y, tx: -self.tx * x, ty: -self.ty * y })
    }

    /// `it` transformed and faded.
    pub fn shown(&self, it: &PaintItem, opacity: f32) -> PaintItem {
        let mut it = it.clone();
        self.item(&mut it);
        if opacity < 1.0 {
            it.fade(opacity);
        }
        it
    }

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
            PaintItem::Behind { rect, radius, filter, .. } => {
                *rect = self.rect(*rect);
                *radius = radius.map(|r| r * s);
                Arc::make_mut(filter).blur *= s;
            }
            PaintItem::Border { rect, paint } => {
                *rect = self.rect(*rect);
                paint.widths = paint.widths.map(|w| w * s);
                paint.radius = paint.radius.map(|r| r * s);
            }
            PaintItem::Shadow { rect, radius, blur, around, .. } | PaintItem::Inset { rect, radius, blur, around, .. } => {
                *around = (self.rect(around.0), around.1.map(|r| r * s));
                *rect = self.rect(*rect);
                *radius = radius.map(|r| r * s);
                *blur *= s;
            }
            PaintItem::Text { x, y, width, font, baseline, look, .. } => {
                if let Some(look) = look {
                    let l = Arc::make_mut(look);
                    for g in &mut l.shadows {
                        (g.x, g.y, g.blur) = (g.x * self.sx, g.y * self.sy, g.blur * s);
                    }
                    if let Some(f) = &mut l.fill {
                        f.0 = self.rect(f.0);
                    }
                }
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
            PaintItem::Placeholder { rect } => *rect = self.rect(*rect),
            PaintItem::Image { rect, fit, scale, .. } => {
                *rect = self.rect(*rect);
                fit.radius = fit.radius.map(|r| r * s);
                *scale = (scale.0 * self.sx.abs(), scale.1 * self.sy.abs());
            }
            PaintItem::BackgroundImage { rect, area, radius, scale, .. } => {
                *rect = self.rect(*rect);
                *area = self.rect(*area);
                *radius = radius.map(|r| r * s);
                *scale = (scale.0 * self.sx.abs(), scale.1 * self.sy.abs());
            }
            // The space itself is transformed (`Flattener::transform_since`).
            PaintItem::PushSpace { .. } | PaintItem::PopSpace => {}
            PaintItem::PushEffect(_) | PaintItem::PopEffect => {}
        }
    }
}

/// `t` of a box about its origin.
fn about(t: &Transform, origin: (LP, LP), r: Rect) -> Affine {
    t.about(origin, (r.x, r.y), (r.w, r.h))
}

/// A box the painter moves or fades at each frame, with all that is in it
/// ([`oxide_css::animate::Composited`]).
#[derive(Debug, Clone)]
pub struct Effect {
    pub of: Composited,
    /// Its border box, before any transform.
    rect: Rect,
    /// Its transform in the display list.
    base: Xf,
    /// What the transforms around it do.
    place: Xf,
    /// The space it moves with.
    pub space: Option<usize>,
    /// The first of the spaces that can be in it.
    pub first_space: usize,
    /// How far what is in it reaches, as in the display list.
    pub bounds: Rect,
    /// It is turned: by this space, which the painter gives another [`Self::turned`].
    pub turn: Option<usize>,
}

impl Effect {
    /// What its space does, for this transform.
    pub fn turned(&self, t: &Transform, origin: (LP, LP)) -> Affine {
        self.place.affine().after(&about(t, origin, self.rect))
    }

    /// Where to put the contents, as they are in the display list, for this transform.
    pub fn placed(&self, t: &Transform, origin: (LP, LP)) -> Xf {
        let (Some(base), Some(place)) = (self.base.undone(), self.place.undone()) else { return Xf::IDENTITY };
        self.place.after(&Xf::of(t, origin, self.rect)).after(&base).after(&place)
    }
}

#[derive(Debug, Clone)]
pub struct BorderPaint {
    /// top, right, bottom, left
    pub widths: [f32; 4],
    pub colors: [Rgba; 4],
    pub radius: Radii,
    /// What each side is drawn with. A wavy one is only a line of text.
    pub lines: [LineStyle; 4],
}

impl BorderPaint {
    /// The same on each side.
    pub fn plain(width: f32, color: Rgba, radius: Radii) -> Self {
        Self { widths: [width; 4], colors: [color; 4], radius, lines: [LineStyle::Solid; 4] }
    }
}

/// The lines at a run of text (`text-decoration`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Deco {
    /// `DECORATION_…` bits.
    pub lines: u8,
    pub color: Rgba,
    pub style: LineStyle,
    /// In px, or [`Deco::BY_FONT`].
    pub width: f32,
    /// How far an underline is from the baseline, or [`Deco::BY_FONT`].
    pub offset: f32,
}

impl Deco {
    pub const NONE: Self =
        Self { lines: 0, color: Rgba::TRANSPARENT, style: LineStyle::Solid, width: Self::BY_FONT, offset: Self::BY_FONT };
    /// (No length is that long. Every word has one of these: they are kept small.)
    const BY_FONT: f32 = f32::INFINITY;

    pub(crate) fn of(s: &ComputedStyle) -> Self {
        let px = |l: Option<LP>| l.map_or(Self::BY_FONT, |l| l.resolve(s.font_size));
        Self {
            lines: s.text_decoration_line,
            color: s.resolve_color(s.text_decoration_color),
            style: s.look.line_style,
            width: px(s.look.line_width),
            offset: px(s.text_look.underline_offset),
        }
    }

    /// Paints the lines of a run that starts at `x`, `width` wide.
    fn paint(&self, x: f32, base: f32, width: f32, size: f32, opacity: f32, out: &mut Vec<PaintItem>) {
        use oxide_css::style::{DECORATION_LINE_THROUGH, DECORATION_OVERLINE, DECORATION_UNDERLINE};
        let or = |l: f32, by_font: f32| if l == Self::BY_FONT { by_font } else { l };
        let t = or(self.width, size / 14.0).max(1.0);
        let color = fade(self.color, opacity);
        let under = or(self.offset, size * 0.12);
        for (bit, dy) in
            [(DECORATION_UNDERLINE, under), (DECORATION_OVERLINE, -size * 0.9), (DECORATION_LINE_THROUGH, -size * 0.3 - (t - 1.0) / 2.0)]
        {
            if self.lines & bit == 0 {
                continue;
            }
            let y = (base + dy).round();
            let mut line = |y: f32, h: f32| {
                let rect = Rect::new(x, y, width, h);
                out.push(match self.style {
                    LineStyle::Solid | LineStyle::Double => PaintItem::Rect { rect, color, radius: [0.0; 4] },
                    style => {
                        let clear = Rgba::TRANSPARENT;
                        let paint = BorderPaint {
                            widths: [h, 0.0, 0.0, 0.0],
                            colors: [color, clear, clear, clear],
                            radius: [0.0; 4],
                            lines: [style; 4],
                        };
                        PaintItem::Border { rect, paint }
                    }
                });
            };
            line(y, t);
            if self.style == LineStyle::Double {
                line(y + 2.0 * t, t);
            }
        }
    }
}

/// What a run of text has that most don't.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TextPaint {
    /// Behind it; the first is on top.
    pub shadows: Vec<Glow>,
    /// It shows this, placed in that box, wherever its own colour lets it (`background-clip:
    /// text`), and how opaque.
    pub fill: Option<(Rect, Arc<Layer>, f32)>,
}

/// A shadow of text.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Glow {
    pub x: f32,
    pub y: f32,
    pub blur: f32,
    pub color: Rgba,
}

impl TextPaint {
    pub(crate) fn of(s: &ComputedStyle, opacity: f32) -> Option<Arc<Self>> {
        if s.text_look.shadows.is_empty() {
            return None;
        }
        let glow = |g: &Shadow| Glow { x: g.x, y: g.y, blur: g.blur, color: fade(s.resolve_color(g.color), opacity) };
        let shadows: Vec<Glow> = s.text_look.shadows.iter().take(MAX_GLOWS).map(glow).filter(|g| g.color.a > 0).collect();
        (!shadows.is_empty()).then(|| Arc::new(Self { shadows, fill: None }))
    }

    fn fade(&mut self, by: f32) {
        self.shadows.iter_mut().for_each(|g| g.color = fade(g.color, by));
        if let Some(f) = &mut self.fill {
            f.2 *= by;
        }
    }
}

/// Most shadows of a run of text that are painted.
const MAX_GLOWS: usize = 16;

/// What cuts a box off, with all that is in it.
#[derive(Debug, Clone, PartialEq)]
pub enum Cutting {
    /// `clip-path`.
    Shape(Arc<Shape>),
    /// `clip`: where its top, right, bottom and left are, from the corner of the box.
    Sides([Option<f32>; 4]),
}

impl Cutting {
    /// What is left of a box at `r`.
    fn of(&self, r: Rect) -> (Rect, Radii) {
        match self {
            Cutting::Shape(s) => {
                let ([x, y, w, h], radii) = s.cut((r.w, r.h));
                let most = w.min(h) / 2.0;
                (Rect::new(r.x + x, r.y + y, w, h), radii.map(|v| v.min(most)))
            }
            Cutting::Sides([t, rt, b, l]) => {
                // (A side that isn't said is as far as anything goes.)
                let far = 1e6;
                let (x0, y0) = (l.unwrap_or(-far), t.unwrap_or(-far));
                let (x1, y1) = (rt.unwrap_or(far), b.unwrap_or(far));
                (Rect::new(r.x + x0, r.y + y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0)), [0.0; 4])
            }
        }
    }
}

/// Where in the page's document a run of text comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    /// The text node.
    pub node: NodeId,
    /// Which character of the node's text the first one shown is.
    pub start: u32,
    /// Where the two stop going together (white space that is shown as one space, say):
    /// from this character shown on, it is this one of the node.
    jumps: Option<Box<[(u32, u32)]>>,
}

impl Source {
    pub(crate) fn new(node: NodeId, start: u32, jumps: Vec<(u32, u32)>) -> Self {
        Self { node, start, jumps: (!jumps.is_empty()).then(|| jumps.into()) }
    }

    /// The character of the node that the `shown`th one of the run is.
    pub fn char_of(&self, shown: usize) -> usize {
        let jumps = self.jumps.as_deref().unwrap_or(&[]);
        let i = jumps.partition_point(|j| j.0 as usize <= shown);
        let (at, is) = i.checked_sub(1).map_or((0, self.start), |i| jumps[i]);
        is as usize + (shown - at as usize)
    }

    /// Where the node's `of`th character is in the run, of `len` characters: the first one
    /// that isn't before it.
    pub fn shown(&self, of: usize, len: usize) -> usize {
        let (mut lo, mut hi) = (0, len);
        while lo < hi {
            let mid = (lo + hi) / 2;
            if self.char_of(mid) < of { lo = mid + 1 } else { hi = mid }
        }
        lo
    }
}

/// What is between a run of text and the one before it in the same block.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub enum Join {
    /// Nothing: a word goes on.
    #[default]
    Nothing,
    /// White space that isn't in either.
    Space,
    /// Something that isn't text: a picture, a box of its own.
    Object,
    /// A new line.
    Break,
}

impl Join {
    /// This, and then that.
    pub(crate) fn and(self, then: Join) -> Join {
        self.max(then)
    }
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
        deco: Deco,
        look: Option<Arc<TextPaint>>,
        link: Hit,
        source: Option<Source>,
        before: Join,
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
    /// A picture behind an inline element, whose border box is `rect`.
    Layer {
        rect: Rect,
        radius: Radii,
        layer: Arc<Layer>,
        opacity: f32,
    },
    /// What the text after it that is in `rect` is painted in, up to the next of these.
    Fill {
        rect: Rect,
        layer: Arc<Layer>,
    },
    /// An `<img>`; the painter looks up its decoded image by element.
    Image {
        rect: Rect,
        node: NodeId,
        fit: Fit,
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
            Item::Rect { rect, .. }
            | Item::Border { rect, .. }
            | Item::Layer { rect, .. }
            | Item::Fill { rect, .. }
            | Item::Placeholder { rect }
            | Item::Image { rect, .. } => *rect = rect.translate(dx, dy),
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
/// find the caret (for IME). Page coordinates, before any scrolling.
#[derive(Debug, Clone, PartialEq)]
pub struct TextField {
    pub node: NodeId,
    /// The field's content box (its visible text area).
    pub rect: Rect,
    pub lines: Vec<FieldLine>,
    /// The [`Space`] it's inside, if any.
    pub space: Option<usize>,
}

impl TextField {
    fn translate(&mut self, dx: f32, dy: f32) {
        self.rect = self.rect.translate(dx, dy);
        for l in &mut self.lines {
            l.x += dx;
            l.y += dy;
        }
    }

    fn transform(&mut self, xf: &Xf) {
        self.rect = xf.rect(self.rect);
        for l in &mut self.lines {
            (l.x, l.y, l.height) = (l.x * xf.sx + xf.tx, l.y * xf.sy + xf.ty, l.height * xf.sy);
            for x in &mut l.xs {
                *x *= xf.sx;
            }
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

/// What a fragment holds. Shared between the copies of a fragment.
#[derive(Debug, Clone, Default)]
pub struct Inside {
    pub items: Vec<Item>,
    pub children: Vec<Fragment>,
    /// How far it all reaches ([`Fragment::reach`]), once that was needed.
    reach: OnceLock<(f32, f32)>,
}

#[derive(Debug, Clone, Default)]
pub struct Fragment {
    /// Border box, relative to the parent fragment's border box.
    pub rect: Rect,
    /// `position: relative` offset, applied when painting.
    pub rel: (f32, f32),
    pub(crate) inside: Arc<Inside>,
    /// What few boxes have ([`FragmentRare`]); its fields are read and written as ones of this.
    pub rare: Usual<FragmentRare>,
    pub background: Option<Background>,
    pub border: Option<BorderPaint>,
    /// It is turned away from the user, and isn't seen then.
    pub away: bool,
    /// It scrolls without scrollbars.
    pub no_bars: bool,
    /// Clip descendants to the padding box (`overflow` other than visible).
    pub clip: Option<Rect>,
    /// The clip can scroll its content (`overflow` other than `clip`): whether the user
    /// may, horizontally and vertically (`auto | scroll`, not `hidden`).
    pub scrolls: Option<(bool, bool)>,
    /// Its corners.
    pub radius: Radii,
    /// Border and padding widths: top, right, bottom, left.
    pub border_widths: [f32; 4],
    pub padding: [f32; 4],
    /// How far a text control's text reaches.
    pub(crate) content: (f32, f32),
    /// The box's place in tree order: which of two with the same `z-index` is on top.
    /// The `shift`s of the fragments around it and its own come on top.
    pub order: u32,
    /// How many boxes came before it since it was laid out (it may wrap around).
    pub(crate) shift: u32,
    /// `position: fixed`: stays in place when the page scrolls.
    pub fixed: bool,
    /// What cuts it off all the same, and what it is stacked in ([`crate::boxes::Attrs`]).
    pub cut_by: Option<NodeId>,
    pub stacked_in: Option<NodeId>,
    /// A box that is only there for what is in it, and doesn't hold sticky boxes.
    pub loose: bool,
    pub positioned: bool,
    /// CSS `zoom` (0: none).
    pub zoom: f32,
    /// `position: absolute | fixed`: out of its parent's flow.
    pub absolute: bool,
    pub z: i32,
    /// Its positioned descendants stack within it (a stacking context: a `z-index`, or
    /// fixed or sticky). Opacity and transforms make one too, whatever this says.
    pub stacks: bool,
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

/// What few boxes of a page have, kept apart so that every other one stays small. A write to
/// one of these makes the box its own copy: write only what isn't there already.
#[derive(Debug, Clone, Default)]
pub struct FragmentRare {
    /// `outline`, drawn outside the border box (offset by `.1`) after the content.
    pub outline: Option<Box<(BorderPaint, f32)>>,
    /// The first is on top.
    pub layers: Vec<Arc<Layer>>,
    /// What its text is painted in (`background-clip: text`).
    pub text_fill: Option<Arc<Layer>>,
    /// What it is cut off by, with all that is in it.
    pub shape: Option<Cutting>,
    /// It is painted apart, and shown through this.
    pub filter: Option<Arc<Filtered>>,
    /// What is behind it is seen through this.
    pub behind: Option<Arc<Filtered>>,
    /// The gradient that masks it, and its colour.
    pub fade: Option<(Arc<oxide_css::paint::Gradient>, Rgba)>,
    /// `box-shadow`, and its `currentcolor`.
    pub shadows: Option<(Arc<[Shadow]>, Rgba)>,
    /// `transform` and its origin, resolved against the border box when painting.
    pub transform: Option<Box<(Transform, (LP, LP))>>,
    /// The painter moves or fades it.
    pub effect: Option<Composited>,
    /// `position: sticky`: how far from each edge of what scrolls it stays (top, right,
    /// bottom, left).
    pub sticky: Option<Box<[Option<f32>; 4]>>,
    /// Whose `::backdrop` this is.
    pub backdrop_of: Option<NodeId>,
    /// The size of its content box, if what is in it can ask for that (`container-type`).
    pub(crate) container: Option<(f32, f32)>,
    /// The tracks it has as a grid.
    pub(crate) grid: Option<std::sync::Arc<oxide_css::grid::Tracks>>,
}

impl std::ops::Deref for Fragment {
    type Target = FragmentRare;

    fn deref(&self) -> &FragmentRare {
        &self.rare
    }
}

impl std::ops::DerefMut for Fragment {
    fn deref_mut(&mut self) -> &mut FragmentRare {
        self.rare.make_mut()
    }
}

impl HasUsual for FragmentRare {
    fn usual() -> &'static Self {
        static USUAL: std::sync::LazyLock<FragmentRare> = std::sync::LazyLock::new(Default::default);
        &USUAL
    }
}

/// The static position of an absolutely positioned box: where it goes on an axis it has
/// no offsets on. `rect` (in its parent's border box) is the space it is aligned in, at
/// `align` (0: start, 1: end) on each axis. Empty in block layout: just a point.
#[derive(Debug, Clone, Copy)]
pub(crate) struct StaticPosition {
    /// The box's number in tree order.
    pub of: u32,
    pub rect: Rect,
    pub align: (f32, f32),
}

impl Fragment {
    pub fn new() -> Self {
        Self { opacity: 1.0, visible: true, ..Default::default() }
    }

    pub fn items(&self) -> &[Item] {
        &self.inside.items
    }

    pub fn children(&self) -> &[Fragment] {
        &self.inside.children
    }

    /// What is in the fragment, to change it.
    pub fn inside(&mut self) -> &mut Inside {
        let inside = Arc::make_mut(&mut self.inside);
        inside.reach.take();
        inside
    }

    /// How far the contents reach, right and down from the border box's corner.
    fn reach(&self) -> (f32, f32) {
        *self.inside.reach.get_or_init(|| {
            let mut reach = (0.0f32, 0.0f32);
            let mut add = |r: Rect| reach = (reach.0.max(r.right()), reach.1.max(r.bottom()));
            for it in self.items() {
                match it {
                    Item::Text { x, y, width, font, .. } => add(Rect::new(*x, *y, *width, font.line_height)),
                    Item::Rect { rect, .. }
                    | Item::Border { rect, .. }
                    | Item::Layer { rect, .. }
                    | Item::Fill { rect, .. }
                    | Item::Placeholder { rect }
                    | Item::Image { rect, .. } => add(*rect),
                    // A text field scrolls by itself.
                    Item::Field(_) => {}
                }
            }
            let [_, pr, pb, _] = self.padding;
            // A text control has said how far its text reaches.
            add(Rect::new(0.0, 0.0, self.content.0 + pr, self.content.1 + pb));
            for c in self.children().iter().filter(|c| !c.fixed) {
                let mut r = c.extent();
                if let Some((t, origin)) = c.transform.as_deref().copied() {
                    r = bounds(&about(&t, origin, Rect::new(0.0, 0.0, c.rect.w, c.rect.h)), r);
                }
                let mut r = r.translate(c.rect.x + c.rel.0, c.rect.y + c.rel.1);
                // A scroll container's padding comes after its content.
                if self.scrolls.is_some() && !c.absolute {
                    r.w += pr;
                    r.h += pb;
                }
                add(r);
            }
            reach
        })
    }

    /// The size of what the padding box could scroll to.
    pub(crate) fn scroll_size(&self) -> (f32, f32) {
        let ([bt, br, bb, bl], reach) = (self.border_widths, self.reach());
        ((self.rect.w - br).max(reach.0) - bl, (self.rect.h - bb).max(reach.1) - bt)
    }

    /// The area it adds to what its parent could scroll to, relative to its border box.
    fn extent(&self) -> Rect {
        let reach = if self.clip.is_some() { (0.0, 0.0) } else { self.reach() };
        Rect::new(0.0, 0.0, self.rect.w.max(reach.0), self.rect.h.max(reach.1))
    }

    /// Moves everything inside the fragment down (table-cell vertical alignment,
    /// buttons).
    pub fn shift_content(&mut self, dy: f32) {
        if dy == 0.0 {
            return;
        }
        let inside = self.inside();
        for it in &mut inside.items {
            it.translate(0.0, dy);
        }
        for c in &mut inside.children {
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
        look: Option<Arc<TextPaint>>,
        /// `None`: it is in no text node (a list's bullets, a text field's value).
        source: Option<Source>,
        before: Join,
        /// The runs of one block of text have the same number, and follow each other.
        block: u32,
    },
    Placeholder {
        rect: Rect,
    },
    Image {
        rect: Rect,
        node: NodeId,
        opacity: f32,
        fit: Fit,
        /// How large its own px are.
        scale: (f32, f32),
    },
    /// A background (or mask) image, placed in `area` and cut off at `rect`.
    BackgroundImage {
        rect: Rect,
        radius: Radii,
        area: Rect,
        layer: Arc<Layer>,
        opacity: f32,
        /// How large its own px are.
        scale: (f32, f32),
    },
    /// What is painted so far, seen through a filter.
    Behind {
        rect: Rect,
        radius: Radii,
        filter: Arc<Filtered>,
        opacity: f32,
    },
    /// An inner box shadow: `around` is painted, but for a blurred hole at `rect`.
    Inset {
        rect: Rect,
        radius: Radii,
        blur: f32,
        color: Rgba,
        around: (Rect, Radii),
    },
    /// A blurred outer box shadow (drawn under the box).
    Shadow {
        rect: Rect,
        radius: Radii,
        blur: f32,
        color: Rgba,
        /// The box it belongs to: nothing is drawn inside (it may be transparent).
        around: (Rect, Radii),
    },
    /// What follows is inside `spaces[space]` (cut off and moved by it) until the matching
    /// `PopSpace`. `own`: it opens here, and shows its
    /// scrollbars this opaque; otherwise a positioned box goes back into it.
    PushSpace {
        space: usize,
        own: Option<f32>,
    },
    PopSpace,
    /// What follows is in `effects[…]` until the matching `PopEffect`.
    PushEffect(usize),
    PopEffect,
}

impl PaintItem {
    fn fade(&mut self, by: f32) {
        match self {
            PaintItem::Text { color, look, .. } => {
                *color = fade(*color, by);
                if let Some(look) = look {
                    Arc::make_mut(look).fade(by);
                }
            }
            PaintItem::Rect { color, .. } | PaintItem::Shadow { color, .. } | PaintItem::Inset { color, .. } => *color = fade(*color, by),
            PaintItem::Border { paint, .. } => paint.colors = paint.colors.map(|c| fade(c, by)),
            PaintItem::Image { opacity, .. } | PaintItem::BackgroundImage { opacity, .. } | PaintItem::Behind { opacity, .. } => {
                *opacity *= by
            }
            _ => {}
        }
    }

    /// About where it is.
    fn area(&self) -> Option<Rect> {
        match self {
            PaintItem::Text { x, y, width, font, .. } => Some(Rect::new(*x, *y, *width, font.line_height.max(font.size * 1.3))),
            PaintItem::Shadow { rect, blur, .. } => Some(Rect::new(rect.x - blur, rect.y - blur, rect.w + 2.0 * blur, rect.h + 2.0 * blur)),
            PaintItem::Rect { rect, .. }
            | PaintItem::Border { rect, .. }
            | PaintItem::Placeholder { rect }
            | PaintItem::Image { rect, .. }
            | PaintItem::Behind { rect, .. }
            | PaintItem::Inset { around: (rect, _), .. }
            | PaintItem::BackgroundImage { rect, .. } => Some(*rect),
            _ => None,
        }
    }

    /// Vertical extent, for culling (clips are never culled).
    pub fn y_range(&self) -> Option<(f32, f32)> {
        match self {
            PaintItem::Rect { rect, .. }
            | PaintItem::Border { rect, .. }
            | PaintItem::Placeholder { rect }
            | PaintItem::Image { rect, .. }
            | PaintItem::Behind { rect, .. }
            | PaintItem::Inset { around: (rect, _), .. }
            | PaintItem::BackgroundImage { rect, .. } => Some((rect.y, rect.bottom())),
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
    /// The version of the page's pictures it knows the sizes of (set by the browser).
    pub pictures: u64,
    pub items: Vec<PaintItem>,
    pub links: Vec<Region>,
    /// Where elements are, for hit testing and for scripts.
    pub geometry: Arc<Geometry>,
    pub width: f32,
    pub height: f32,
    /// The height its content alone gives it: it is at least as high as the viewport.
    pub content_height: f32,
    /// Whether anything but `height` depends on how high the viewport is.
    pub follows_height: bool,
    /// The canvas background (propagated from the root or body element).
    pub background: Option<Rgba>,
    /// The page is shown dark: so is what is behind it.
    pub dark: bool,
    /// Text fields' character geometry.
    pub fields: Vec<TextField>,
    /// What the painter moves or fades.
    pub effects: Vec<Effect>,
    /// What these of the spaces are shown through.
    pub filters: std::collections::HashMap<usize, Arc<Filtered>>,
    /// How large the elements with a `container-type` are.
    pub containers: Vec<(NodeId, (f32, f32))>,
}

impl DisplayList {
    /// Whether the page, laid out for a viewport `from` high, looks the same in one `to`
    /// high.
    pub fn same_at_height(&self, from: f32, to: f32) -> bool {
        from == to || !self.follows_height && self.content_height >= from.max(to)
    }

    /// The first thing that is not the same in `other`, apart from rounding.
    pub fn difference(&self, other: &DisplayList) -> Option<String> {
        /// Compares two descriptions, numbers by their value.
        fn same(a: &str, b: &str) -> bool {
            let number = |c: char| c.is_ascii_digit() || matches!(c, '.' | '-' | 'e');
            let part = |s: &str| s.split(|c| !number(c)).map(str::to_owned).collect::<Vec<_>>();
            let words = |s: &str| s.replace(number, "");
            let close = |(a, b): (&String, &String)| {
                a == b || a.parse().ok().zip(b.parse().ok()).is_some_and(|(a, b): (f32, f32)| (a - b).abs() < 0.05)
            };
            a == b || words(a) == words(b) && part(a).iter().zip(&part(b)).all(close)
        }
        fn list<T: std::fmt::Debug>(what: &str, a: &[T], b: &[T]) -> Option<String> {
            let text = |v: &[T], i: usize| v.get(i).map_or_else(|| "nothing".to_owned(), |x| format!("{x:?}"));
            (0..a.len().max(b.len()))
                .map(|i| (i, text(a, i), text(b, i)))
                .find(|(_, a, b)| !same(a, b))
                .map(|(i, a, b)| format!("{what} {i} is {a}, not {b}"))
        }
        let (g, h) = (&self.geometry, &other.geometry);
        list("size", &[self.width, self.height], &[other.width, other.height])
            .or_else(|| list("background", &[self.background], &[other.background]))
            .or_else(|| list("item", &self.items, &other.items))
            .or_else(|| list("link", &self.links, &other.links))
            .or_else(|| list("field", &self.fields, &other.fields))
            .or_else(|| list("effect", &self.effects, &other.effects))
            .or_else(|| (self.filters != other.filters).then(|| "the filters differ".to_owned()))
            .or_else(|| list("container", &self.containers, &other.containers))
            .or_else(|| list("hit region", &g.hits, &h.hits))
            .or_else(|| list("box", &g.boxes, &h.boxes))
            .or_else(|| list("inline box", &g.inlines, &h.inlines))
            .or_else(|| list("space", &g.spaces, &h.spaces))
            .or_else(|| list("metrics", &g.metrics, &h.metrics))
            .or_else(|| list("grid", &g.grids, &h.grids))
            .or_else(|| list("lock", &[g.locked_x, g.locked], &[h.locked_x, h.locked]))
    }

    /// The link under page point (x, y), topmost first.
    pub fn link_at_scrolled(&self, x: f32, y: f32, s: &Scrolled<'_>) -> Option<NodeId> {
        self.geometry.under(x, y, s).topmost(&self.links).next()
    }

    /// See [`Geometry::hit_at_scrolled`].
    pub fn hit_at_scrolled(&self, x: f32, y: f32, s: &Scrolled<'_>) -> Option<NodeId> {
        self.geometry.hit_at_scrolled(x, y, s)
    }

    /// The caret a click at page point (x, y) puts in text field `node`.
    pub fn caret_at(&self, node: NodeId, x: f32, y: f32, s: &Scrolled<'_>) -> Option<usize> {
        let f = self.fields.iter().rev().find(|f| f.node == node)?;
        let (x, y) = self.geometry.in_space(f.space, x, y, s)?;
        Some(f.caret_at(x, y))
    }

    /// A text field's geometry.
    pub fn field(&self, node: NodeId) -> Option<&TextField> {
        self.fields.iter().rev().find(|f| f.node == node)
    }

    /// The link under a point of the unscrolled page.
    pub fn link_at(&self, x: f32, y: f32) -> Option<NodeId> {
        self.link_at_scrolled(x, y, &Scrolled::NOT)
    }

    /// The topmost element under a point of the unscrolled page.
    pub fn hit_at(&self, x: f32, y: f32) -> Option<NodeId> {
        self.hit_at_scrolled(x, y, &Scrolled::NOT)
    }

    /// See [`Geometry::element_boxes`].
    pub fn element_boxes(&self) -> Vec<(NodeId, [f32; 4])> {
        self.geometry.element_boxes().into_iter().map(|(n, b)| (n, [b.rect.x, b.rect.y, b.rect.w, b.rect.h])).collect()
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

/// Positions in the output lists.
#[derive(Clone, Copy, Default)]
struct Mark {
    items: usize,
    hits: usize,
    links: usize,
    boxes: usize,
    spaces: usize,
    fields: usize,
    effects: usize,
}

/// Where a fragment is painted: its parent's border box (page coordinates), the opacity
/// it inherits, and the space around it.
#[derive(Clone, Copy)]
struct Place {
    parent: Rect,
    /// How far sticky boxes may move: the parent's box, or all it scrolls to.
    reach: Rect,
    opacity: f32,
    space: Option<usize>,
    /// What to add to a fragment's `order`.
    shift: u32,
}

/// A positioned box painted later with its stacking context: where, and the transforms
/// of the ancestors it escapes (outermost first). It hangs off its containing block, so
/// the spaces around that one hold it too.
type Deferred<'f> = (&'f Fragment, Place, Vec<Xf>);

/// Most steps (items painted, and moved by a transform or z-index afterwards) one page
/// may take. Boxes in each other multiply them; past it the rest isn't painted.
const MAX_WORK: usize = 300_000_000;
/// Most items in a display list.
const MAX_ITEMS: usize = 4_000_000;

struct Flattener<'f> {
    out: DisplayList,
    geo: Geometry,
    /// Steps taken so far.
    work: usize,
    /// Boxes with text so far.
    blocks: u32,
    /// For each space, the innermost turned one that it is in, or is.
    turned: Vec<Option<usize>>,
    /// Fixed boxes that wait for the element they are stacked in.
    strays: std::collections::HashMap<NodeId, Vec<Deferred<'f>>>,
    /// The spaces of elements with a `clip-path`.
    shaped: std::collections::HashMap<NodeId, usize>,
    /// The boxes under a mask, by their spaces.
    masked: std::collections::HashMap<usize, Rect>,
    /// The turned box being painted.
    turn: Option<usize>,
    /// What text is painted in: a box, and what is in that.
    fill: Option<(Rect, Arc<Layer>)>,
}

/// A turned box whose space is still open, and whether one is around that to move it.
type Turn = (usize, bool);

impl<'f> Flattener<'f> {
    fn region(rect: Rect, node: NodeId, space: Option<usize>, kind: RegionKind) -> Region {
        Region { rect, node, space: space.map(|s| s as u32), kind }
    }

    fn mark(&self) -> Mark {
        Mark {
            items: self.out.items.len(),
            hits: self.geo.hits.len(),
            links: self.out.links.len(),
            boxes: self.geo.boxes.len(),
            spaces: self.geo.spaces.len(),
            fields: self.out.fields.len(),
            effects: self.out.effects.len(),
        }
    }

    fn full(&self) -> bool {
        self.work > MAX_WORK || self.out.items.len() > MAX_ITEMS
    }

    /// Applies `xf` to everything painted since `from`. (What is in a turned box stays: its
    /// space is moved.)
    fn transform_since(&mut self, from: Mark, xf: &Xf) {
        self.work += (self.out.items.len() - from.items) + (self.geo.hits.len() - from.hits) + (self.geo.boxes.len() - from.boxes);
        let turned = &self.turned;
        let apart = |space: Option<usize>| space.and_then(|s| turned[s]).is_some_and(|t| t >= from.spaces);
        // How many spaces deep it is in a turned one.
        let mut deep = 0;
        for it in &mut self.out.items[from.items..] {
            match it {
                PaintItem::PushSpace { space, .. } if deep > 0 || apart(Some(*space)) => deep += 1,
                PaintItem::PopSpace if deep > 0 => deep -= 1,
                _ if deep > 0 => {}
                _ => xf.item(it),
            }
        }
        let regions = self.geo.hits[from.hits..].iter_mut().chain(&mut self.out.links[from.links..]);
        for r in regions.chain(&mut self.geo.boxes[from.boxes..]).filter(|r| !apart(r.space.map(|s| s as usize))) {
            r.rect = xf.rect(r.rect);
        }
        for s in self.geo.spaces[from.spaces..].iter_mut().filter(|s| !apart(s.parent)) {
            s.transform(xf);
        }
        for f in self.out.fields[from.fields..].iter_mut().filter(|f| !apart(f.space)) {
            f.transform(xf);
        }
        for e in self.out.effects[from.effects..].iter_mut().filter(|e| !apart(e.space)) {
            e.place = xf.after(&e.place);
        }
    }

    /// The box around what the items from `from` on paint, wherever scrolling puts it.
    fn reach_since(&mut self, from: usize) -> Rect {
        /// Where scrolled things may be: anywhere in the clip.
        fn cut(a: Rect, b: Option<Rect>) -> Rect {
            b.map_or(a, |b| a.intersect(&b))
        }
        self.work += self.out.items.len() - from;
        let mut all: Option<Rect> = None;
        let mut add = |r: Rect| all = Some(all.map_or(r, |a: Rect| a.union(&r)));
        // For each open space: where it puts things, and what cuts them off.
        let mut open: Vec<(Option<Affine>, Option<Rect>)> = Vec::new();
        let mut now: (Option<Affine>, Option<Rect>) = (None, None);
        let mut inside = 0;
        for it in &self.out.items[from..] {
            match it {
                PaintItem::PushSpace { .. } if inside > 0 => inside += 1,
                PaintItem::PopSpace if inside > 0 => inside -= 1,
                _ if inside > 0 => {}
                PaintItem::PushSpace { space, .. } => {
                    let sp = &self.geo.spaces[*space];
                    let clip = now.0.map_or(sp.clip, |m| bounds(&m, sp.clip));
                    match &sp.kind {
                        SpaceKind::Scroll { .. } => {
                            add(cut(clip, now.1));
                            inside = 1;
                            continue;
                        }
                        SpaceKind::Clip => {
                            open.push(now);
                            now.1 = Some(cut(clip, now.1));
                        }
                        SpaceKind::Turned { to } => {
                            open.push(now);
                            now.0 = Some(now.0.map_or(*to, |m| m.after(to)));
                        }
                        SpaceKind::Fixed | SpaceKind::Sticky { .. } => open.push(now),
                    }
                }
                PaintItem::PopSpace => now = open.pop().unwrap_or((None, None)),
                it => {
                    if let Some(r) = it.area() {
                        add(cut(now.0.map_or(r, |m| bounds(&m, r)), now.1));
                    }
                }
            }
        }
        all.unwrap_or_default()
    }

    /// Ends a turned box.
    fn close(&mut self, (turn, moving): Turn, from: usize) {
        let items = &self.out.items[from..];
        let moves = |i: &PaintItem| matches!(i, PaintItem::PushEffect(e) if self.out.effects[*e].of.moves);
        // What moves in it may go anywhere.
        let all = Rect::new(-1e7, -1e7, 2e7, 2e7);
        let mut reach = if items.iter().any(moves) { all } else { self.reach_since(from) };
        if let Some(f) = self.out.filters.get(&turn)
            && reach.w < 1e6
        {
            let d = f.reach();
            reach = Rect::new(reach.x - d, reach.y - d, reach.w + 2.0 * d, reach.h + 2.0 * d);
        }
        // (Nothing is seen outside of a mask.)
        if let Some(r) = self.masked.get(&turn) {
            reach = if reach.w < 1e6 { reach.intersect(r) } else { *r };
        }
        self.geo.spaces[turn].clip = reach;
        self.out.items.push(PaintItem::PopSpace);
        if moving {
            self.out.items.push(PaintItem::PopSpace);
        }
    }

    /// Paints a box that stacks its own, up to what [`Self::paint_positioned`] is to paint
    /// in it: that, and where it goes. In a turned box, all of it is painted.
    fn paint_whole(&mut self, f: &'f Fragment, at: Place, chain: &[Xf]) -> (Vec<Deferred<'f>>, Mark) {
        let (mut nested, mut content) = (Vec::new(), self.mark());
        let from = self.out.items.len();
        if let Some(turn) = self.paint(f, at, chain, &mut nested, Some(&mut content)) {
            let around = self.turn.replace(turn.0);
            self.paint_positioned(std::mem::take(&mut nested), content);
            self.turn = around;
            self.close_from(turn, from);
        }
        (nested, content)
    }

    /// What was painted since `from` shows its back to the user: it is only measured.
    fn put_away(&mut self, from: Mark) {
        let hits = self.geo.hits.split_off(from.hits);
        self.geo.boxes.extend(hits.into_iter().filter(|r| r.kind == RegionKind::Box));
        self.out.links.truncate(from.links);
    }

    /// Ends a turned box whose first item is after `from`.
    fn close_from(&mut self, turn: Turn, from: usize) {
        let opens = |i: &PaintItem| matches!(i, PaintItem::PushSpace { space, own: Some(_) } if *space == turn.0);
        let from = self.out.items[from..].iter().position(opens).map_or(self.out.items.len(), |i| from + i + 1);
        self.close(turn, from);
    }

    /// Starts painting `f`'s effect, if it has one: `paint(f)` is to follow at once.
    fn begin_effect(&mut self, f: &Fragment, space: Option<usize>) -> Option<(usize, usize)> {
        let of = f.effect?;
        let i = self.out.effects.len();
        let (rect, first_space) = (Rect::default(), self.geo.spaces.len());
        self.out.effects.push(Effect { of, rect, base: Xf::IDENTITY, place: Xf::IDENTITY, space, first_space, bounds: rect, turn: None });
        self.out.items.push(PaintItem::PushEffect(i));
        Some((i, self.out.items.len()))
    }

    fn end_effect(&mut self, effect: Option<(usize, usize)>) {
        let Some((i, from)) = effect else { return };
        // What is in a turned one is where its space says: that is what the painter asks.
        let turn = self.out.effects[i].turn;
        self.out.effects[i].bounds = match turn {
            Some(t) => self.geo.spaces[t].clip,
            None => self.reach_since(from),
        };
        self.out.items.push(PaintItem::PopEffect);
    }

    /// Paints `f` in its place. Positioned descendants are collected into `deferred`.
    /// With `content`, records where this box's own content starts (after its background,
    /// borders and clip): negative z-index descendants are moved there.
    /// Returns the space it made if it is turned: that is still open.
    fn paint(
        &mut self,
        f: &'f Fragment,
        at: Place,
        chain: &[Xf],
        deferred: &mut Vec<Deferred<'f>>,
        content: Option<&mut Mark>,
    ) -> Option<Turn> {
        if self.full() {
            if let Some(c) = content {
                *c = self.mark();
            }
            return None;
        }
        self.work += 1 + chain.len();
        let (content_size, shift) = (f.scroll_size(), at.shift.wrapping_add(f.shift));
        let x = at.parent.x + f.rect.x + f.rel.0;
        let y = at.parent.y + f.rect.y + f.rel.1;
        let opacity = if f.away { 0.0 } else { at.opacity * f.opacity };
        // Transparent boxes paint nothing, but pages measure them and the pointer hits them.
        let painted = f.visible && opacity > 0.0;
        let r = Rect::new(x, y, f.rect.w, f.rect.h);
        let start = self.mark();
        // This box's transform, about its origin, applied to everything it paints.
        // (What is seen through a filter is painted apart, like something turned; and so is what
        // gets narrower but not lower, with the letters in it.)
        let transform = f.transform.as_deref().copied();
        let turned = transform.is_some_and(|(t, _)| !t.is_upright() || (t.m[0] - t.m[3]).abs() > 1e-3)
            || f.effect.is_some_and(|e| e.turns)
            || f.filter.is_some()
            || f.fade.is_some();
        let mut xf = transform.filter(|_| !turned).map(|(t, origin)| Xf::of(&t, origin, r));
        if f.effect.is_some()
            && let Some(e) = self.out.effects.last_mut()
        {
            // What is scaled to nothing couldn't be brought back.
            xf = xf.filter(|xf| xf.undone().is_some());
            (e.rect, e.base) = (r, xf.unwrap_or(Xf::IDENTITY));
        }
        // (Those around a turned box move its space.)
        let child_chain: Vec<Xf> = if turned { Vec::new() } else { chain.iter().copied().chain(xf).collect() };
        // Fixed and sticky boxes move on their own when things scroll.
        let mut space = at.space;
        let moves = if f.fixed {
            Some(SpaceKind::Fixed)
        } else {
            f.sticky.as_deref().map(|&inset| SpaceKind::Sticky { rect: r, within: at.reach, inset })
        };
        let moving = moves.is_some();
        if let Some(kind) = moves {
            space =
                Some(self.open(
                    Space { node: f.node, kind, clip: r, round: [0.0; 4], max: (0.0, 0.0), scale: (1.0, 1.0), parent: at.space },
                    0.0,
                ));
            if f.effect.is_some()
                && let Some(e) = self.out.effects.last_mut()
            {
                e.space = space;
            }
        }
        let mask = f.fade.as_ref().and_then(|(g, c)| Fade::of(g, *c, (r.x, r.y), (r.w, r.h)));
        // (Under all of it, and not a part of what is painted apart. Where something turned
        // is seen through, what is behind it stays as it is.)
        if let Some(behind) = f.behind.as_ref().filter(|_| painted && !(turned && transform.is_some())) {
            let filter = if mask.is_some() { Arc::new(Filtered { fade: mask, ..(**behind).clone() }) } else { behind.clone() };
            self.out.items.push(PaintItem::Behind { rect: r, radius: f.radius, filter, opacity });
        }
        let mut turn = None;
        if turned {
            let to = transform.map_or(Affine::IDENTITY, |(t, origin)| about(&t, origin, r));
            let kind = SpaceKind::Turned { to };
            let i =
                self.open(Space { node: f.node, kind, clip: r, round: [0.0; 4], max: (0.0, 0.0), scale: (1.0, 1.0), parent: space }, 0.0);
            (space, turn) = (Some(i), Some((i, moving)));
            if f.effect.is_some()
                && let Some(e) = self.out.effects.last_mut()
            {
                e.turn = Some(i);
            }
            let fade = mask;
            if fade.is_some() {
                let own = f.filter.as_ref().map_or(Filtered::NOTHING, |f| (**f).clone());
                self.out.filters.insert(i, Arc::new(Filtered { fade, ..own }));
                self.masked.insert(i, r);
            } else if let Some(filter) = &f.filter {
                self.out.filters.insert(i, filter.clone());
            }
        }
        if let Some(shape) = &f.shape {
            let (clip, round) = shape.of(r);
            space = Some(
                self.open(Space { node: None, kind: SpaceKind::Clip, clip, round, max: (0.0, 0.0), scale: (1.0, 1.0), parent: space }, 0.0),
            );
            self.shaped.extend(f.node.zip(space));
        }
        if painted {
            // The first shadow is on top.
            self.shadows(f, r, opacity, false);
            if let Some(bg) = &f.background {
                let (rect, radius) = (inset(r, bg.inset), inner_radii(bg.radius, bg.inset));
                self.out.items.push(PaintItem::Rect { rect, color: fade(bg.color, opacity), radius });
            }
            self.work += f.layers.len();
            for layer in f.layers.iter().rev() {
                self.out.items.push(PaintItem::BackgroundImage {
                    rect: inset(r, layer.clip),
                    radius: inner_radii(f.radius, layer.clip),
                    area: inset(r, layer.origin),
                    layer: layer.clone(),
                    opacity,
                    scale: (1.0, 1.0),
                });
            }
            self.shadows(f, r, opacity, true);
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
            self.out.links.push(Self::region(r, link, space, RegionKind::Box));
        }
        if let Some(n) = f.backdrop_of
            && f.visible
            && !f.no_hit
        {
            self.geo.hits.push(Self::region(r, n, space, RegionKind::Backdrop));
        }
        if let Some(size) = f.container {
            self.out.containers.extend(f.node.map(|n| (n, size)));
        }
        if let Some((n, g)) = f.node.zip(f.grid.as_ref()) {
            self.geo.grids.push((n, g.clone()));
        }
        if let Some(n) = f.node {
            if f.visible && !f.no_hit && r.w > 0.0 && r.h > 0.0 {
                self.geo.hits.push(Self::region(r, n, space, RegionKind::Box));
            } else {
                self.geo.boxes.push(Self::region(r, n, space, RegionKind::Box));
            }
            if f.border_widths != [0.0; 4]
                || f.positioned
                || content_size.0 > r.w
                || content_size.1 > r.h
                || f.contains_absolute
                || f.fixed
                || f.zoom != 0.0
            {
                self.geo.metrics.push((
                    n,
                    Metrics {
                        border: f.border_widths,
                        content: content_size,
                        positioned: f.positioned || f.contains_absolute,
                        fixed: f.fixed,
                        zoom: f.zoom,
                    },
                ));
            }
        }
        if let Some(c) = f.clip {
            let kind = f.scrolls.map_or(SpaceKind::Clip, |user| SpaceKind::Scroll { user });
            let max = ((content_size.0 - c.w).max(0.0), (content_size.1 - c.h).max(0.0));
            space = Some(self.open(
                Space {
                    node: f.node,
                    kind,
                    clip: c.translate(x, y),
                    round: inner_radii(f.radius, f.border_widths),
                    max,
                    scale: (1.0, 1.0),
                    parent: space,
                },
                if f.visible && !f.no_bars { opacity } else { 0.0 },
            ));
        }
        if let Some(c) = content {
            *c = self.mark();
        }
        let fill = f.text_fill.as_ref().map(|l| (r, l.clone()));
        let around = fill.is_some().then(|| std::mem::replace(&mut self.fill, fill));
        if f.visible {
            self.blocks += 1;
            // (An inline element's only goes as far as the text beside it.)
            let block = self.fill.clone();
            for it in f.items() {
                self.item(it, x, y, opacity, space);
            }
            self.fill = block;
        }
        // (An anonymous box holds nothing back.)
        let mut reach = if f.loose { at.reach } else { r };
        if f.scrolls.is_some() {
            reach = r.union(&Rect::new(r.x, r.y, content_size.0, content_size.1).translate(f.border_widths[3], f.border_widths[0]));
        }
        let inside = Place { parent: r, reach, opacity, space, shift };
        for c in f.children() {
            if c.positioned {
                // A fixed box is only in the viewport (or the root is turned).
                let space = if c.fixed { space.and_then(|s| self.turned[s]) } else { space };
                let d = (c, Place { space, ..inside }, child_chain.clone());
                match c.stacked_in {
                    // (What stacks comes after everything that doesn't.)
                    Some(n) => self.strays.entry(n).or_default().push(d),
                    None => deferred.push(d),
                }
            } else {
                let from = self.out.items.len();
                let start = self.mark();
                if let Some(turn) = self.paint(c, inside, &child_chain, deferred, None) {
                    self.close_from(turn, from);
                }
                if c.away {
                    self.put_away(start);
                }
            }
        }
        if let Some(around) = around {
            self.fill = around;
        }
        if f.clip.is_some() {
            self.out.items.push(PaintItem::PopSpace);
        }
        if painted && let Some((o, offset)) = f.outline.as_deref() {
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
        if f.shape.is_some() {
            self.out.items.push(PaintItem::PopSpace);
        }
        if turn.is_some() {
            return turn;
        }
        if moving {
            self.out.items.push(PaintItem::PopSpace);
        }
        if let Some(xf) = xf {
            self.transform_since(start, &xf);
        }
        None
    }

    /// Paints the outer or the inner shadows of `f`, a box at `r`.
    fn shadows(&mut self, f: &Fragment, r: Rect, opacity: f32, inner: bool) {
        let Some((shadows, current)) = &f.shadows else { return };
        if self.full() {
            return;
        }
        // (Boxes share the list: there can be many of both.)
        self.work += shadows.len();
        // The first is on top.
        for s in shadows.iter().rev().filter(|s| s.inset == inner) {
            if self.full() {
                return;
            }
            let color = match s.color {
                ColorValue::Rgba(c) => c,
                ColorValue::CurrentColor => *current,
            };
            let color = fade(color, opacity);
            let grown = |radius: Radii, by: f32| radius.map(|v| if v > 0.0 { (v + by).max(0.0) } else { 0.0 });
            if inner {
                let around = (inset(r, f.border_widths), inner_radii(f.radius, f.border_widths));
                let rect = inset(around.0, [s.spread; 4]).translate(s.x, s.y);
                self.out.items.push(PaintItem::Inset { rect, radius: grown(around.1, -s.spread), blur: s.blur, color, around });
            } else {
                let rect = Rect::new(r.x + s.x - s.spread, r.y + s.y - s.spread, r.w + 2.0 * s.spread, r.h + 2.0 * s.spread);
                self.out.items.push(PaintItem::Shadow {
                    rect,
                    radius: grown(f.radius, s.spread),
                    blur: s.blur,
                    color,
                    around: (r, f.radius),
                });
            }
        }
    }

    /// Starts a space: what is painted until `PopSpace` is in it.
    fn open(&mut self, s: Space, bars: f32) -> usize {
        let space = self.geo.spaces.len();
        let is_turn = matches!(s.kind, SpaceKind::Turned { .. });
        self.turned.push(if is_turn { Some(space) } else { s.parent.and_then(|p| self.turned[p]) });
        self.geo.spaces.push(s);
        self.out.items.push(PaintItem::PushSpace { space, own: Some(bars) });
        space
    }

    fn item(&mut self, it: &Item, x: f32, y: f32, opacity: f32, space: Option<usize>) {
        let from = self.out.items.len();
        match it {
            Item::Text { x: tx, y: ty, width, text, font, color, baseline, deco, look, link, source, before } => {
                let (ax, ay) = (x + tx, y + ty);
                let mut look = look.clone();
                if opacity < 1.0
                    && let Some(l) = &mut look
                {
                    Arc::make_mut(l).fade(opacity);
                }
                let at = (ax + width / 2.0, ay + baseline / 2.0);
                let inside = |r: &Rect| at.0 >= r.x && at.0 <= r.right() && at.1 >= r.y - 4.0 && at.1 <= r.bottom() + 4.0;
                if color.a < 255
                    && let Some((r, layer)) = self.fill.as_ref().filter(|f| inside(&f.0))
                {
                    Arc::make_mut(look.get_or_insert_default()).fill = Some((*r, layer.clone(), opacity));
                }
                self.out.items.push(PaintItem::Text {
                    x: ax,
                    y: ay,
                    width: *width,
                    text: text.clone(),
                    font: font.clone(),
                    color: fade(*color, opacity),
                    baseline: *baseline,
                    look,
                    source: source.clone(),
                    before: *before,
                    block: self.blocks,
                });
                deco.paint(ax, ay + baseline, *width, font.size, opacity, &mut self.out.items);
                let r = Rect::new(ax, ay, *width, font.line_height);
                if let Some(l) = link.link {
                    self.out.links.push(Self::region(r, l, space, RegionKind::Text));
                }
                if let Some(n) = link.node {
                    self.geo.hits.push(Self::region(r, n, space, RegionKind::Text));
                }
            }
            Item::Rect { rect, color, radius } => {
                self.out.items.push(PaintItem::Rect { rect: rect.translate(x, y), color: fade(*color, opacity), radius: *radius })
            }
            Item::Border { rect, paint } => {
                let mut paint = paint.clone();
                for c in &mut paint.colors {
                    *c = fade(*c, opacity);
                }
                self.out.items.push(PaintItem::Border { rect: rect.translate(x, y), paint })
            }
            Item::Layer { rect, radius, layer, opacity: own } => {
                self.work += 1;
                let r = rect.translate(x, y);
                self.out.items.push(PaintItem::BackgroundImage {
                    rect: inset(r, layer.clip),
                    radius: inner_radii(*radius, layer.clip),
                    area: inset(r, layer.origin),
                    layer: layer.clone(),
                    opacity: opacity * own,
                    scale: (1.0, 1.0),
                });
            }
            Item::Fill { rect, layer } => self.fill = Some((rect.translate(x, y), layer.clone())),
            Item::Placeholder { rect } => self.out.items.push(PaintItem::Placeholder { rect: rect.translate(x, y) }),
            Item::Image { rect, node, fit } => {
                self.out.items.push(PaintItem::Image { rect: rect.translate(x, y), node: *node, opacity, fit: *fit, scale: (1.0, 1.0) })
            }
            Item::Field(f) => {
                let mut f = (**f).clone();
                f.translate(x, y);
                f.space = space;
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
    ///
    /// A positioned box that is no stacking context is painted as if it were one, but the
    /// positioned boxes in it stack beside it.
    fn paint_positioned(&mut self, list: Vec<Deferred<'f>>, content: Mark) {
        // In painting order; the count tells boxes without a place of their own apart.
        let mut queue = BTreeMap::new();
        let mut count = 0usize;
        let mut add = |queue: &mut BTreeMap<_, _>, d: Deferred<'f>| {
            count += 1;
            let order = d.0.order.wrapping_add(d.0.shift).wrapping_add(d.1.shift);
            queue.insert((d.0.z, order, count), d);
        };
        for d in list {
            add(&mut queue, d);
        }
        // Where the next box below the content goes: above the ones already there.
        let mut under = content;
        while let Some(((z, ..), d)) = queue.pop_first() {
            let start = self.mark();
            for n in self.paint_stacked(d) {
                add(&mut queue, n);
            }
            if z < 0 {
                let end = self.mark();
                self.move_since(start, under);
                under.items += end.items - start.items;
                under.hits += end.hits - start.hits;
                under.links += end.links - start.links;
                under.boxes += end.boxes - start.boxes;
            }
        }
    }

    /// Paints a positioned box. Returns the positioned boxes in it that stack beside it.
    fn paint_stacked(&mut self, d: Deferred<'f>) -> Vec<Deferred<'f>> {
        let (from, away) = (self.mark(), d.0.away);
        let beside = self.paint_beside(d);
        if away {
            self.put_away(from);
        }
        beside
    }

    fn paint_beside(&mut self, (f, mut at, chain): Deferred<'f>) -> Vec<Deferred<'f>> {
        if self.full() {
            return Vec::new();
        }
        if let Some(&cut) = f.cut_by.and_then(|n| self.shaped.get(&n)) {
            at.space = Some(cut);
        }
        let start = self.mark();
        // (A turned box paints what is in it while it is open.)
        let around: Vec<usize> = self.geo.around(at.space).take_while(|s| Some(*s) != self.turn).collect();
        for &space in around.iter().rev() {
            self.out.items.push(PaintItem::PushSpace { space, own: None });
        }
        let effect = self.begin_effect(f, at.space);
        let (mut nested, content) = self.paint_whole(f, at, &chain);
        if let Some(strays) = f.node.and_then(|n| self.strays.remove(&n)) {
            let opacity = if f.away { 0.0 } else { at.opacity * f.opacity };
            nested.extend(strays.into_iter().map(|(s, p, c)| (s, Place { opacity, ..p }, c)));
        }
        if effect.is_some() {
            // All that is in it goes with it.
            for xf in chain.iter().rev() {
                self.transform_since(start, xf);
            }
            self.paint_positioned(nested, content);
            self.end_effect(effect);
            for _ in &around {
                self.out.items.push(PaintItem::PopSpace);
            }
            return Vec::new();
        }
        for _ in &around {
            self.out.items.push(PaintItem::PopSpace);
        }
        // Transforms of the ancestors it escaped, innermost first.
        for xf in chain.iter().rev() {
            self.transform_since(start, xf);
        }
        if !(f.stacks || f.opacity < 1.0 || f.transform.is_some() || f.shape.is_some()) {
            return nested;
        }
        if !nested.is_empty() {
            self.paint_positioned(nested, content);
        }
        Vec::new()
    }

    /// Moves everything painted since `from` back to `to` (an earlier mark), keeping
    /// hit and link regions in paint order with it.
    fn move_since(&mut self, from: Mark, to: Mark) {
        self.work += (self.out.items.len() - to.items) + (self.geo.hits.len() - to.hits) + (self.geo.boxes.len() - to.boxes);
        fn rotate<T>(v: &mut [T], from: usize, to: usize) {
            if to < from {
                let n = v.len() - from;
                v[to..].rotate_right(n);
            }
        }
        rotate(&mut self.out.items, from.items, to.items);
        rotate(&mut self.geo.hits, from.hits, to.hits);
        rotate(&mut self.out.links, from.links, to.links);
        rotate(&mut self.geo.boxes, from.boxes, to.boxes);
    }
}

pub fn flatten(root: &Fragment, width: f32, height: f32, background: Option<Rgba>) -> DisplayList {
    // The page scrolls to whatever overflows (e.g. `html { height: 100% }`).
    let height = height.max(root.extent().bottom() + root.rect.y);
    let out = DisplayList { width, height, background, ..Default::default() };
    let mut fl = Flattener {
        out,
        geo: Geometry::default(),
        work: 0,
        blocks: 0,
        turned: Vec::new(),
        strays: Default::default(),
        shaped: Default::default(),
        masked: Default::default(),
        turn: None,
        fill: None,
    };
    let all = Place { parent: Rect::default(), reach: Rect::default(), opacity: 1.0, space: None, shift: 0 };
    let effect = fl.begin_effect(root, None);
    let (nested, content) = fl.paint_whole(root, all, &[]);
    fl.paint_positioned(nested, content);
    // (Of elements without a box of their own.)
    let mut left: Vec<Deferred<'_>> = std::mem::take(&mut fl.strays).into_values().flatten().collect();
    if !left.is_empty() {
        left.sort_by_key(|d| d.0.order.wrapping_add(d.0.shift));
        let end = fl.mark();
        fl.paint_positioned(left, end);
    }
    fl.end_effect(effect);
    fl.out.geometry = Arc::new(fl.geo);
    fl.out
}

#[cfg(test)]
mod size_tests {
    use super::*;

    #[test]
    fn a_box_stays_small_and_needs_nothing_of_its_own_for_being_made() {
        assert!(std::mem::size_of::<Fragment>() <= 320, "{}", std::mem::size_of::<Fragment>());
        assert!(Fragment::new().rare.is_usual());
    }
}
