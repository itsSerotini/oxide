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
        }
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
    /// Clip descendants to the padding box (`overflow` other than visible).
    pub clip: Option<Rect>,
    pub positioned: bool,
    pub z: i32,
    pub opacity: f32,
    pub visible: bool,
    pub node: Option<NodeId>,
    pub link: Option<NodeId>,
    /// First line's baseline from the border-box top.
    pub baseline: Option<f32>,
    /// Bottom margin collapsed through from the last child (margin collapsing).
    pub collapsed_bottom: Option<f32>,
}

impl Fragment {
    pub fn new() -> Self {
        Self { opacity: 1.0, visible: true, ..Default::default() }
    }

    /// Moves everything inside the fragment down (table-cell vertical alignment).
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
    PushClip(Rect),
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
            | PaintItem::BackgroundImage { rect, .. } => Some((rect.y, rect.bottom())),
            PaintItem::Text { y, font, .. } => Some((*y, y + font.line_height.max(font.size * 1.3))),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct DisplayList {
    pub items: Vec<PaintItem>,
    pub links: Vec<(Rect, NodeId)>,
    /// Element regions in paint order, for hit testing (later entries are on top).
    pub hits: Vec<(Rect, NodeId)>,
    pub width: f32,
    pub height: f32,
    /// The canvas background (propagated from the root or body element).
    pub background: Option<Rgba>,
}

impl DisplayList {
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

struct Flattener {
    out: DisplayList,
}

impl Flattener {
    /// Paints `f` at `origin` (its parent's border-box origin in page coordinates).
    /// Positioned descendants are collected into `deferred` with their origins.
    fn paint<'f>(&mut self, f: &'f Fragment, origin: (f32, f32), opacity: f32, deferred: &mut Vec<(&'f Fragment, (f32, f32), f32)>) {
        let x = origin.0 + f.rect.x + f.rel.0;
        let y = origin.1 + f.rect.y + f.rel.1;
        let opacity = opacity * f.opacity;
        if opacity <= 0.0 {
            return;
        }
        let r = Rect::new(x, y, f.rect.w, f.rect.h);
        if f.visible {
            if let Some(bg) = &f.background {
                self.out.items.push(PaintItem::Rect { rect: r, color: fade(bg.color, opacity), radius: bg.radius });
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
            self.out.links.push((r, link));
        }
        if let Some(n) = f.node
            && f.visible
            && r.w > 0.0
            && r.h > 0.0
        {
            self.out.hits.push((r, n));
        }
        let clipped = f.clip.map(|c| c.translate(x, y));
        if let Some(c) = clipped {
            self.out.items.push(PaintItem::PushClip(c));
        }
        if f.visible {
            for it in &f.items {
                self.item(it, x, y, opacity);
            }
        }
        for c in &f.children {
            if c.positioned {
                deferred.push((c, (x, y), opacity));
            } else {
                self.paint(c, (x, y), opacity, deferred);
            }
        }
        if clipped.is_some() {
            self.out.items.push(PaintItem::PopClip);
        }
        if f.visible
            && let Some((o, offset)) = &f.outline
        {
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
    }

    fn item(&mut self, it: &Item, x: f32, y: f32, opacity: f32) {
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
                    self.out.links.push((r, l));
                }
                if let Some(n) = link.node {
                    self.out.hits.push((r, n));
                }
            }
            Item::Rect { rect, color, radius } => {
                self.out.items.push(PaintItem::Rect { rect: rect.translate(x, y), color: fade(*color, opacity), radius: *radius })
            }
            Item::Border { rect, paint } => self.out.items.push(PaintItem::Border { rect: rect.translate(x, y), paint: paint.clone() }),
            Item::Placeholder { rect } => self.out.items.push(PaintItem::Placeholder { rect: rect.translate(x, y) }),
            Item::Image { rect, node } => self.out.items.push(PaintItem::Image { rect: rect.translate(x, y), node: *node }),
        }
    }

    fn paint_positioned(&mut self, mut list: Vec<(&Fragment, (f32, f32), f32)>) {
        // Negative z first, then z = 0 / auto, then positive, each in tree order.
        list.sort_by_key(|(f, _, _)| f.z);
        for (f, origin, opacity) in list {
            let mut nested = Vec::new();
            self.paint(f, origin, opacity, &mut nested);
            if !nested.is_empty() {
                self.paint_positioned(nested);
            }
        }
    }
}

pub fn flatten(root: &Fragment, width: f32, height: f32, background: Option<Rgba>) -> DisplayList {
    let mut fl = Flattener { out: DisplayList { width, height, background, ..Default::default() } };
    let mut deferred = Vec::new();
    fl.paint(root, (0.0, 0.0), 1.0, &mut deferred);
    fl.paint_positioned(deferred);
    // The scrollable height covers overflowing content (e.g. `html { height: 100% }`).
    let bottom = fl.out.items.iter().filter_map(PaintItem::y_range).map(|(_, b)| b).fold(0.0, f32::max);
    fl.out.height = fl.out.height.max(bottom);
    fl.out
}
