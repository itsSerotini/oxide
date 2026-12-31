//! The layout algorithms. Every box is laid out into a [`Fragment`] with coordinates
//! relative to its parent, so parents can position children after sizing them (flex,
//! tables, centring) without re-running layout. Only a flex or grid item whose container
//! settles on another height than its own, and whose contents depend on that, is laid
//! out a second time.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use oxide_css::container::ContainerType;
use oxide_css::counters::CounterStyles;
use oxide_css::look::LineStyle;
use oxide_css::style::{
    Alignment, BorderStyle, BoxSizing, Clear, Display, FlexDirection, FlexWrap, Float, ListStylePosition, ListStyleType, Overflow,
    Position, TextAlign, TextTransform, VerticalAlign, Visibility, WhiteSpace,
};
use oxide_css::values::{ContentSize, LengthPercentage as LP, LengthPercentageAuto as LPA, Rgba, clamp_length};
use oxide_css::{ComputedStyle, Styles};
use oxide_html::{Document, FormState, NodeId};

use crate::Rect;
use crate::boxes::{self, BoxKind, InlineItem, LayoutBox, Replaced};
use crate::display::{
    self, Background, BorderPaint, Deco, DisplayList, Fit, Fragment, Hit, Item, Join, Layer, Source, StaticPosition, TextPaint,
};
use crate::geometry::{Region, RegionKind};
use crate::text::{FontSpec, TextMeasurer};

mod columns;
#[cfg(test)]
mod control_tests;
mod controls;
mod field;
mod flex;
mod grid;
mod lines;
mod memo;

use lines::{Lift, balanced, keeps_spaces};
pub use memo::Layouter;
use memo::{Clamp, Given, Memo, Tall};

/// How long one layout may take. A page can ask for work that grows much faster than the
/// page does, and the window lays all its pages out on one thread: past this, the boxes
/// that are left stay empty.
const MAX_TIME: Duration = Duration::from_secs(if cfg!(debug_assertions) { 60 } else { 10 });

/// Words longer than this many characters are split in parts before they are fitted
/// into lines.
const LONG_WORD: usize = 512;

/// Extents noted for inline elements around others ([`inline_extents`]).
const MAX_INLINE_EXTENTS: usize = 1 << 20;

#[derive(Debug, Clone, Default)]
pub struct LayoutStats {
    pub boxes: usize,
    pub box_time: Duration,
    pub layout_time: Duration,
    /// Making the display list from it.
    pub flatten_time: Duration,
    pub paint_items: usize,
}

/// Lays out a styled document for a `viewport_w × viewport_h` viewport, with no form
/// state (default control values, nothing focused).
/// Writes one of the few things a box has, unless that would only say it has none (which
/// costs it a copy of its own).
macro_rules! put {
    ($field:expr, $value:expr) => {{
        let value = $value;
        if value.is_some() || $field.is_some() {
            $field = value;
        }
    }};
}

pub fn layout_document(
    doc: &Document,
    styles: &Styles,
    viewport_w: f32,
    viewport_h: f32,
    m: &mut dyn TextMeasurer,
    sizes: boxes::ImageSizes<'_>,
) -> (DisplayList, LayoutStats) {
    static NONE: std::sync::LazyLock<FormState> = std::sync::LazyLock::new(FormState::default);
    layout_document_with(doc, styles, &NONE, viewport_w, viewport_h, m, sizes)
}

/// Lays out a styled document; `form` supplies typed values and the focused field's caret.
/// To lay out the same page again after a change, a [`Layouter`] is faster.
pub fn layout_document_with(
    doc: &Document,
    styles: &Styles,
    form: &FormState,
    viewport_w: f32,
    viewport_h: f32,
    m: &mut dyn TextMeasurer,
    sizes: boxes::ImageSizes<'_>,
) -> (DisplayList, LayoutStats) {
    lay_out(&mut Layouter::default(), doc, styles, form, viewport_w, viewport_h, m, sizes)
}

#[allow(clippy::too_many_arguments)]
fn lay_out(
    known: &mut Layouter,
    doc: &Document,
    styles: &Styles,
    form: &FormState,
    viewport_w: f32,
    viewport_h: f32,
    m: &mut dyn TextMeasurer,
    sizes: boxes::ImageSizes<'_>,
) -> (DisplayList, LayoutStats) {
    let mut stats = LayoutStats::default();
    let t = Instant::now();
    let Some(mut root) = boxes::build(doc, styles, form, sizes, &mut known.anonymous) else {
        return (DisplayList { revision: doc.revision, width: viewport_w, height: viewport_h, ..Default::default() }, stats);
    };
    root.number(&mut 0);
    root.fit_letters(m);
    stats.boxes = root.count();
    // The root's `overflow`, or else the body's, is the viewport's (CSS Overflow §3.3).
    let is_body = |c: &&LayoutBox| c.node.and_then(|n| doc.element(n)).is_some_and(|e| &*e.name == "body");
    let body = root.children.iter().find(is_body);
    let says = |b: &LayoutBox| b.style.overflow_x != Overflow::Visible || b.style.overflow_y != Overflow::Visible;
    let from = std::iter::once(&root).chain(body).find(|b| says(b));
    let viewport_overflow = from.and_then(|b| b.node);
    let locks = |o: fn(&ComputedStyle) -> Overflow| from.is_some_and(|b| matches!(o(&b.style), Overflow::Hidden | Overflow::Clip));
    let (locked_x, locked) = (locks(|s| s.overflow_x), locks(|s| s.overflow_y));
    let memos = known.memos_for(&root, stats.boxes, viewport_overflow);
    let mut by_order = Vec::with_capacity(stats.boxes);
    root.in_order(&mut by_order);
    stats.box_time = t.elapsed();

    let t = Instant::now();
    let mut ctx = Ctx {
        m,
        memos,
        by_order,
        abs: Vec::new(),
        clamp: None,
        forced_h: None,
        tall: Tall::default(),
        tall_counts: false,
        tops: HashMap::new(),
        subgrids: HashMap::new(),
        grid_areas: HashMap::new(),
        redoing: 0,
        redone: 0,
        redo_limit: 4 * stats.boxes + 64,
        until: t + MAX_TIME,
        blocks: 0,
        late: false,
        viewport_overflow,
    };
    ctx.abs.push(AbsFrame::default());
    let mut bfc = Bfc::default();
    let m_root = margins(&root.style, viewport_w);
    let mut frag = ctx.block(&root, viewport_w, Some(viewport_h), &mut bfc, (m_root.l, m_root.t), None, false);
    frag.rect.x = m_root.l;
    frag.rect.y = m_root.t;
    // Absolutely positioned boxes whose containing block is the initial containing block.
    // Those inside them that are fixed join the queue.
    let icb = Rect::new(-frag.rect.x, -frag.rect.y, viewport_w, viewport_h);
    let mut follows_height = follows_height(&root.style, false);
    loop {
        let pending = std::mem::take(&mut ctx.abs[0].pending);
        if pending.is_empty() {
            break;
        }
        follows_height |= pending.iter().any(|b| self::follows_height(&b.style, true));
        ctx.absolutes(pending, icb, &mut frag);
    }
    let content_h = (frag.rect.bottom() + m_root.b).max(bfc.bottom());

    // Canvas background: the root's, else the body's (CSS Backgrounds §2.11.2).
    let has_own = root.style.background().a > 0 || !frag.layers.is_empty();
    let from = if has_own { Some(&root) } else { body };
    let canvas = from.map(|b| b.style.background()).filter(|c| c.a > 0);
    // Its images are placed in the root's box, whosever they are.
    let mut lent = Vec::new();
    if has_own {
        frag.background = None;
        lent = if frag.layers.is_empty() { Vec::new() } else { std::mem::take(&mut frag.layers) };
    } else if let Some(b) = body.filter(|b| b.node.is_some() && b.style.mask_image.is_none())
        && let Some(i) = frag.children().iter().position(|c| c.node == b.node)
    {
        let body = &mut frag.inside().children[i];
        body.background = None;
        lent = if body.layers.is_empty() { Vec::new() } else { std::mem::take(&mut body.layers) };
        let (bd, pd) = (border(&root.style), padding(&root.style, viewport_w));
        let boxes = |b| origin_box(b, [bd.t, bd.r, bd.b, bd.l], [pd.t, pd.r, pd.b, pd.l]);
        let shown = b.style.background_image.iter().enumerate().filter(|(_, image)| image.is_some());
        for (layer, (i, _)) in lent.iter_mut().zip(shown) {
            Arc::make_mut(layer).origin = boxes(*b.style.background_origin.get(i));
        }
    }
    stats.layout_time = t.elapsed();
    let t = Instant::now();
    // What was cut short isn't worth keeping.
    let whole = !ctx.late && ctx.may_redo();
    let memos = ctx.memos;
    let area = frag.rect;
    // What sticks out to the right can be scrolled to (but for less than a line of the screen).
    let reach = frag.rect.x + frag.border_widths[3] + frag.scroll_size().0;
    let content_w = if reach > viewport_w + 0.5 { reach } else { viewport_w };
    let mut list = display::flatten(&frag, content_w, content_h, canvas);
    list.dark = root.style.dark;
    let all = Rect::new(0.0, 0.0, list.width, list.height.max(viewport_h));
    let on_canvas = lent.into_iter().rev().map(|layer| display::PaintItem::BackgroundImage {
        rect: all,
        radius: [0.0; 4],
        area: display::inset(area, layer.origin),
        layer,
        opacity: 1.0,
        scale: (1.0, 1.0),
    });
    list.items.splice(0..0, on_canvas);
    list.revision = doc.revision;
    (list.content_height, list.follows_height) = (list.height, follows_height);
    list.height = list.height.max(viewport_h);
    let inlines = inline_extents(doc, styles, &list);
    let geometry = Arc::make_mut(&mut list.geometry);
    geometry.inlines = inlines;
    (geometry.locked_x, geometry.locked) = (locked_x, locked);
    stats.flatten_time = t.elapsed();
    stats.paint_items = list.items.len();
    if whole {
        known.keep(root, memos);
    }
    (list, stats)
}

// ---------------------------------------------------------------------------------------
// Box model helpers

#[derive(Debug, Clone, Copy, Default)]
struct Edges {
    t: f32,
    r: f32,
    b: f32,
    l: f32,
}

impl Edges {
    fn h(&self) -> f32 {
        self.l + self.r
    }
    fn v(&self) -> f32 {
        self.t + self.b
    }
}

fn border(s: &ComputedStyle) -> Edges {
    // Anonymous boxes skip the cascade's fixups, so honour `border-style: none` here.
    let w = |w: f32, st: BorderStyle| if matches!(st, BorderStyle::None | BorderStyle::Hidden) { 0.0 } else { w };
    let (bw, bs) = (&s.border_width, &s.border_style);
    Edges { t: w(bw.top, bs.top), r: w(bw.right, bs.right), b: w(bw.bottom, bs.bottom), l: w(bw.left, bs.left) }
}

fn padding(s: &ComputedStyle, cb_w: f32) -> Edges {
    let p = &s.padding;
    Edges { t: p.top.resolve(cb_w), r: p.right.resolve(cb_w), b: p.bottom.resolve(cb_w), l: p.left.resolve(cb_w) }
}

#[derive(Clone, Copy)]
struct Margins {
    t: f32,
    r: f32,
    b: f32,
    l: f32,
    auto_l: bool,
    auto_r: bool,
    auto_t: bool,
    auto_b: bool,
}

fn margins(s: &ComputedStyle, cb_w: f32) -> Margins {
    let r = |m: LPA| m.lp().map_or(0.0, |l| l.resolve(cb_w));
    Margins {
        t: r(s.margin.top),
        r: r(s.margin.right),
        b: r(s.margin.bottom),
        l: r(s.margin.left),
        auto_l: s.margin.left.is_auto(),
        auto_r: s.margin.right.is_auto(),
        auto_t: s.margin.top.is_auto(),
        auto_b: s.margin.bottom.is_auto(),
    }
}

/// Converts a specified `width` to a border-box width.
fn border_box_width(s: &ComputedStyle, w: LP, cb_w: f32) -> f32 {
    let v = w.resolve(cb_w).max(0.0);
    match s.box_sizing {
        BoxSizing::BorderBox => v,
        BoxSizing::ContentBox => v + border(s).h() + padding(s, cb_w).h(),
    }
}

fn border_box_height(s: &ComputedStyle, h: f32, cb_w: f32) -> f32 {
    match s.box_sizing {
        BoxSizing::BorderBox => h,
        BoxSizing::ContentBox => h + border(s).v() + padding(s, cb_w).v(),
    }
}

/// `row-gap` or `column-gap` in flex and grid: `normal` is none.
fn gap(g: Option<LP>) -> LP {
    g.unwrap_or(LP::ZERO)
}

/// The ratio a box that isn't replaced has, and the edges around what has it: its own px
/// around the content, or none (`box-sizing: border-box`).
fn ratio(b: &LayoutBox, cb_w: f32) -> Option<(f32, (f32, f32))> {
    if matches!(b.kind, BoxKind::Replaced(_) | BoxKind::Table | BoxKind::TableRow | BoxKind::TableCell) {
        return None;
    }
    let s = &*b.style;
    let (bd, pd) = (border(s), padding(s, cb_w));
    let around = match s.box_sizing {
        BoxSizing::BorderBox if !s.aspect_ratio.auto => (0.0, 0.0),
        _ => (bd.h() + pd.h(), bd.v() + pd.v()),
    };
    Some((s.aspect_ratio.value()?, around))
}

/// The width of a box `h` high, by its `aspect-ratio` (both of the border box).
fn width_by_ratio(b: &LayoutBox, h: f32, cb_w: f32) -> Option<f32> {
    let (r, (x, y)) = ratio(b, cb_w)?;
    Some(clamp_length((h - y).max(0.0) * r) + x)
}

/// The height of one `w` wide.
fn height_by_ratio(b: &LayoutBox, w: f32, cb_w: f32) -> Option<f32> {
    let (r, (x, y)) = ratio(b, cb_w)?;
    Some(clamp_length((w - x).max(0.0) / r) + y)
}

/// Whether a picture has a shape but no size: an `<svg>` with nothing but a `viewBox`. It
/// takes all the room there is, and asks for none where a box goes by what is in it.
fn fills(b: &LayoutBox) -> bool {
    matches!(b.kind, BoxKind::Replaced(Replaced::Image { fills: true, .. }))
}

/// The width a box gets from the height it says it has, if it says nothing of its width.
fn width_by_height(b: &LayoutBox, cb_w: f32, cb_h: Option<f32>) -> Option<f32> {
    let s = &*b.style;
    if let BoxKind::Replaced(Replaced::Image { ratio: Some(r), height, .. }) = b.kind {
        // (Its own size goes by heights in px already.)
        let (bd, pd) = (border(s), padding(s, cb_w));
        let percent = |l: &LP| l.percent != 0.0;
        let own = match s.height.lp().filter(|_| s.width.is_auto()) {
            Some(share) if percent(&share) => border_box_height(s, share.resolve(cb_h?), cb_w),
            None if s.width.is_auto()
                && height > 0.0
                && (s.max_height.as_ref().is_some_and(percent) || s.min_height.lp().is_some_and(|l| percent(&l))) =>
            {
                let own = height + bd.v() + pd.v();
                if (clamp_height(s, own, cb_w, Some(cb_h?)) - own).abs() < 0.5 {
                    return None;
                }
                own
            }
            _ => return None,
        };
        let h = clamp_height(s, own, cb_w, cb_h);
        return Some(clamp_length((h - bd.v() - pd.v()).max(0.0) * r) + bd.h() + pd.h());
    }
    if !s.width.is_auto() || s.aspect_ratio.ratio.is_none() {
        return None;
    }
    let h = border_box_height(s, definite(s.height, cb_h)?, cb_w);
    width_by_ratio(b, clamp_height(s, h, cb_w, cb_h), cb_w)
}

/// A definite length if it doesn't depend on an unknown percentage base.
fn definite(l: LPA, base: Option<f32>) -> Option<f32> {
    let l = l.lp()?;
    if l.percent != 0.0 { Some(l.resolve(base?)) } else { Some(l.px) }
}

/// Whether how high a box is, or where, depends on the height of its containing block.
fn follows_height(s: &ComputedStyle, absolute: bool) -> bool {
    let by = |l: LPA| l.lp().is_some_and(|l| l.percent != 0.0);
    let sizes = [s.height, s.min_height, s.max_height.map_or(LPA::Auto, LPA::Lp), s.inset.top, s.inset.bottom];
    sizes.into_iter().any(by) || absolute && !s.inset.bottom.is_auto()
}

/// Clamps a border-box height by `min-height` and `max-height`.
fn clamp_height(s: &ComputedStyle, h: f32, cb_w: f32, cb_h: Option<f32>) -> f32 {
    let outer = |l: LPA| definite(l, cb_h).map(|v| border_box_height(s, v, cb_w));
    let h = outer(s.max_height.map_or(LPA::Auto, LPA::Lp)).map_or(h, |max| h.min(max));
    outer(s.min_height).map_or(h, |min| h.max(min))
}

/// Whether a box with this `overflow` is a scroll container (`clip` only cuts off).
fn scrolls(overflow: Overflow) -> bool {
    !matches!(overflow, Overflow::Visible | Overflow::Clip)
}

/// Whether a container may set this box's height. Tables and replaced elements have
/// sizes of their own, except for text fields.
fn takes_height(b: &LayoutBox) -> bool {
    match &b.kind {
        BoxKind::Replaced(r) => matches!(r, Replaced::Control { .. }),
        kind => !matches!(kind, BoxKind::Table),
    }
}

/// Where `justify-content` starts `n` items with `free` space left over, and the space
/// it puts between them. Items that overflow (`free` < 0) aren't spread.
fn distribute(justify: Alignment, free: f32, n: usize) -> (f32, f32) {
    let k = n as f32;
    match justify {
        Alignment::FlexEnd | Alignment::End | Alignment::Right => (free, 0.0),
        Alignment::Center => (free / 2.0, 0.0),
        _ if free <= 0.0 => (0.0, 0.0),
        Alignment::SpaceBetween if n > 1 => (0.0, free / (k - 1.0)),
        Alignment::SpaceAround => (free / (2.0 * k), free / k),
        Alignment::SpaceEvenly => (free / (k + 1.0), free / (k + 1.0)),
        _ => (0.0, 0.0),
    }
}

/// The extents that inline elements get from the elements inside them (their own text
/// has regions already): `<span><a>text</a></span>` is as large as the link.
fn inline_extents(doc: &Document, styles: &Styles, list: &DisplayList) -> Vec<Region> {
    let mut out = Vec::new();
    for r in list.geometry.hits.iter().chain(&list.geometry.boxes) {
        let mut at = r.node;
        while !styles.get(at).is_some_and(|s| matches!(s.position, Position::Absolute | Position::Fixed))
            && let Some(p) = doc.parent_element(at)
            && styles.get(p).is_some_and(|s| s.display == Display::Inline)
            && r.rect.w > 0.0
            && out.len() < MAX_INLINE_EXTENTS
        {
            out.push(Region { node: p, kind: RegionKind::Inline, ..*r });
            at = p;
        }
    }
    out
}

/// How a flex or grid container `parent` aligns an out-of-flow `child` (see
/// [`StaticPosition`]).
fn static_align(parent: &ComputedStyle, child: &ComputedStyle) -> (f32, f32) {
    let share = |a: Alignment| match a {
        Alignment::Center | Alignment::SpaceAround | Alignment::SpaceEvenly => 0.5,
        Alignment::FlexEnd | Alignment::End | Alignment::SelfEnd | Alignment::Right => 1.0,
        _ => 0.0,
    };
    let or = |own: Alignment, items: Alignment| share(if own == Alignment::Auto { items } else { own });
    let cross = or(child.align_self, parent.align_items);
    if matches!(parent.display, Display::Grid | Display::InlineGrid) {
        return (or(child.justify_self, parent.justify_items), cross);
    }
    let main = share(parent.justify_content);
    match parent.flex_direction {
        FlexDirection::Row => (main, cross),
        FlexDirection::RowReverse => (1.0 - main, cross),
        FlexDirection::Column => (cross, main),
        FlexDirection::ColumnReverse => (cross, 1.0 - main),
    }
}

/// The static positions noted under `frag`, relative to its border box: all of them
/// (`all`), or only those of boxes `frag`'s contains.
fn collect_statics(frag: &Fragment, at: (f32, f32), shift: u32, all: bool, out: &mut HashMap<u32, StaticPosition>) {
    let shift = shift.wrapping_add(frag.shift);
    for s in &frag.statics {
        out.insert(s.of.wrapping_add(shift), StaticPosition { rect: s.rect.translate(at.0, at.1), ..*s });
    }
    for c in frag.children().iter().filter(|c| all || !c.contains_absolute) {
        collect_statics(c, (at.0 + c.rect.x + c.rel.0, at.1 + c.rect.y + c.rel.1), shift, all, out);
    }
}

/// The boxes directly in `b`, those in its lines included.
fn boxes_in(b: &LayoutBox) -> impl Iterator<Item = &LayoutBox> {
    let inline = if let BoxKind::Inline(items) = &b.kind { items.as_slice() } else { &[] };
    let atomics = inline.iter().filter_map(|i| if let InlineItem::Atomic { lbox, .. } = i { Some(&**lbox) } else { None });
    b.children.iter().chain(atomics)
}

/// Whether a child of `b` is as high as a share of it.
fn shares_height(b: &LayoutBox) -> bool {
    fn percent(s: &ComputedStyle) -> bool {
        let p = |l: LPA| l.lp().is_some_and(|l| l.percent != 0.0);
        p(s.height) || p(s.min_height) || s.max_height.is_some_and(|l| l.percent != 0.0)
    }
    boxes_in(b).any(|c| percent(&c.style) || (c.node.is_none() && shares_height(c)))
}

/// Whether anything inside `b` is laid out differently when its height changes.
fn uses_height(b: &LayoutBox) -> bool {
    fn positions(b: &LayoutBox) -> bool {
        boxes_in(b).any(|c| c.is_out_of_flow() || (c.style.position == Position::Static && positions(c)))
    }
    let s = &b.style;
    matches!(b.kind, BoxKind::Flex | BoxKind::Replaced(_))
        || s.overflow_x != Overflow::Visible
        || s.overflow_y != Overflow::Visible
        || shares_height(b)
        || (s.position != Position::Static && positions(b))
}

/// A flex item along the main axis; sizes are of its border box.
struct Flexible {
    base: f32,
    min: f32,
    max: f32,
    grow: f32,
    shrink: f32,
}

/// Shares `space` among flex items (CSS Flexbox §9.7).
fn flex_sizes(items: &[Flexible], space: f32) -> Vec<f32> {
    let hyp = |i: &Flexible| i.base.min(i.max).max(i.min);
    let growing = items.iter().map(hyp).sum::<f32>() < space;
    let factor = |i: &Flexible| if growing { i.grow } else { i.shrink * i.base };
    let mut sizes: Vec<f32> = items.iter().map(hyp).collect();
    let mut open: Vec<usize> = (0..items.len())
        .filter(|&k| {
            let i = &items[k];
            factor(i) > 0.0 && if growing { i.base <= sizes[k] } else { i.base >= sizes[k] }
        })
        .collect();
    let mut first_free = None;
    let mut is_open = vec![false; items.len()];
    open.iter().for_each(|&k| is_open[k] = true);
    // Each round settles at least one item. Many that settle one by one are cut short.
    for _ in 0..items.len().min(1000) {
        if open.is_empty() {
            break;
        }
        let used: f32 = (0..items.len()).map(|k| if is_open[k] { items[k].base } else { sizes[k] }).sum();
        let mut free = space - used;
        let initial = *first_free.get_or_insert(free);
        // Factors under 1 in all ask for only that part of the space.
        let asked: f32 = open.iter().map(|&k| if growing { items[k].grow } else { items[k].shrink }).sum();
        if asked < 1.0 && (initial * asked).abs() < free.abs() {
            free = initial * asked;
        }
        if (growing && free <= 0.0) || (!growing && free >= 0.0) {
            open.iter().for_each(|&k| sizes[k] = hyp(&items[k]));
            break;
        }
        let total: f32 = open.iter().map(|&k| factor(&items[k])).sum();
        let mut violation = 0.0;
        let tried: Vec<(usize, f32, f32)> = open
            .iter()
            .map(|&k| {
                let want = items[k].base + free * factor(&items[k]) / total;
                let got = want.min(items[k].max).max(items[k].min);
                violation += got - want;
                (k, want, got)
            })
            .collect();
        // Items that hit a limit keep it, and the rest share again.
        open.clear();
        for (k, want, got) in tried {
            sizes[k] = got;
            let settled = violation.abs() < 0.01 || (violation > 0.0 && got > want) || (violation < 0.0 && got < want);
            if !settled {
                open.push(k);
            }
            is_open[k] = !settled;
        }
    }
    sizes
}

fn collapse(a: f32, b: f32) -> f32 {
    if a >= 0.0 && b >= 0.0 {
        a.max(b)
    } else if a < 0.0 && b < 0.0 {
        a.min(b)
    } else {
        a + b
    }
}

fn establishes_bfc(b: &LayoutBox) -> bool {
    let s = &b.style;
    b.attrs.item
        || b.is_float()
        || b.is_out_of_flow()
        || s.overflow_x != Overflow::Visible
        || s.overflow_y != Overflow::Visible
        || matches!(
            s.display,
            Display::FlowRoot
                | Display::InlineBlock
                | Display::TableCell
                | Display::TableCaption
                | Display::Flex
                | Display::InlineFlex
                | Display::Grid
                | Display::InlineGrid
                | Display::Table
                | Display::InlineTable
        )
        || contained(b) != ContainerType::Normal
        || columns::has_columns(b)
        || matches!(b.kind, BoxKind::Flex | BoxKind::Table | BoxKind::TableCell | BoxKind::Replaced(_))
}

/// Which of its sizes a box doesn't get from what is in it, as what is in it asks for them
/// (`container-type`; tables always look inside).
fn contained(b: &LayoutBox) -> ContainerType {
    match b.style.container_type {
        ContainerType::Normal => ContainerType::Normal,
        _ if b.node.is_none() || matches!(b.kind, BoxKind::Table | BoxKind::TableRow | BoxKind::TableCell | BoxKind::Replaced(_)) => {
            ContainerType::Normal
        }
        kind => kind,
    }
}

/// The four corner radii of a box `w` wide (percentages resolve against the width).
fn radii(s: &ComputedStyle, w: f32) -> crate::display::Radii {
    s.border_radius.map(|r| r.resolve(w).max(0.0))
}

/// What browsers paint of a control that the page says nothing about: its own edges are
/// thinner than the room for them.
fn native_paint(f: &mut Fragment, s: &ComputedStyle) {
    let radius = [if s.border_style.top == BorderStyle::Outset { 3.0 } else { 2.0 }; 4];
    f.radius = radius;
    if let Some(bg) = &mut f.background {
        bg.radius = radius;
    }
    let edge = s.resolve_color(s.border_color.top);
    f.border = Some(BorderPaint::plain(1.0, edge, radius));
}

fn box_paint(f: &mut Fragment, s: &ComputedStyle, w: f32, pd: [f32; 4]) {
    let radius = radii(s, w);
    f.radius = radius;
    let bg = s.background();
    if bg.a > 0 {
        f.background = Some(Background { color: bg, radius, inset: [0.0; 4] });
    }
    let e = border(s);
    let bw = [e.t, e.r, e.b, e.l];
    let styles = [s.border_style.top, s.border_style.right, s.border_style.bottom, s.border_style.left];
    if s.native && bw.iter().all(|w| *w > 0.0) {
        native_paint(f, s);
    } else if bw.iter().any(|w| *w > 0.0) {
        // `first`: a top or left side.
        let c = |cv, st: BorderStyle, first: bool| {
            let c = s.resolve_color(cv);
            match st {
                BorderStyle::Inset => shaded(c, first),
                BorderStyle::Outset => shaded(c, !first),
                // (Those are half of each.)
                BorderStyle::Groove | BorderStyle::Ridge => Rgba { a: c.a.min(160), ..c },
                _ => c,
            }
        };
        f.border = Some(BorderPaint {
            widths: bw,
            colors: [
                c(s.border_color.top, styles[0], true),
                c(s.border_color.right, styles[1], false),
                c(s.border_color.bottom, styles[2], false),
                c(s.border_color.left, styles[3], true),
            ],
            radius,
            lines: styles.map(line_of),
        });
    }
    if !matches!(s.outline_style, BorderStyle::None | BorderStyle::Hidden) && s.outline_width > 0.0 {
        let c = s.resolve_color(s.outline_color);
        let paint = BorderPaint { lines: [line_of(s.outline_style); 4], ..BorderPaint::plain(s.outline_width, c, radius) };
        f.outline = Some(Box::new((paint, s.outline_offset)));
    }
    f.visible = s.visibility == Visibility::Visible;
    f.loose = f.node.is_none() || s.display == Display::Inline && s.position == Position::Static;
    f.no_hit = s.pointer_events == oxide_css::style::PointerEvents::None;
    put!(f.backdrop_of, s.backdrop_of);
    // What the painter fades is opaque here.
    f.opacity = if s.composited.is_some_and(|c| c.fades) { 1.0 } else { s.opacity };
    put!(f.effect, s.composited);
    f.away = s.look.is_hidden();
    f.no_bars = s.look.scrollbar == oxide_css::look::Scrollbar::None;
    put!(f.filter, s.filtered().map(Arc::new));
    put!(f.behind, s.behind().map(Arc::new));
    put!(f.fade, s.faded().map(|g| (g.clone(), s.color)));
    let shape = match (&s.look.clip_path, s.look.clip) {
        (Some(shape), _) => Some(display::Cutting::Shape(shape.clone())),
        (None, Some(sides)) => Some(display::Cutting::Sides(sides)),
        _ => None,
    };
    put!(f.shape, shape);
    if !s.box_shadow.is_empty() {
        f.shadows = Some((s.box_shadow.shared(), s.color));
    }
    let transform = Some(s)
        .filter(|s| s.is_transformed())
        .and_then(|s| s.whole_transform())
        .filter(|t| *t != oxide_css::transform::Transform::IDENTITY)
        .map(|t| Box::new((t, s.transform_origin)));
    put!(f.transform, transform);
    use oxide_css::paint::Gradient;
    use oxide_css::paint::ImageSource;
    use oxide_css::style::{BgAttachment, BgBox};
    use oxide_css::values::ColorValue;
    let boxes = |b| origin_box(b, bw, pd);
    if let Some(bg) = &mut f.background {
        let clip = *s.background_clip.get(s.background_image.iter().count() - 1);
        bg.inset = boxes(clip);
        if clip == BgBox::Text {
            // (Its text is painted in it.)
            let stop = || oxide_css::paint::ColorStop { color: ColorValue::Rgba(bg.color), position: None };
            let all = oxide_css::paint::GradientShape::Linear { angle: 0.0 };
            let plain = Gradient { shape: all, stops: vec![stop(), stop()], ..Gradient::default() };
            f.background = None;
            f.text_fill = Some(Arc::new(Layer {
                image: ImageSource::Gradient(Arc::new(plain)),
                current: s.color,
                size: oxide_css::style::BgSize::Auto,
                position: Default::default(),
                repeat: Default::default(),
                fixed: false,
                mask: None,
                origin: [0.0; 4],
                clip: [0.0; 4],
            }));
        }
    }
    if let Some(image) = &s.mask_image
        && image.url().is_some()
        // (What pictures and gradients are cut isn't drawn: a picture stays whole.)
        && !s.background_image.iter().flatten().any(|i| i.url().is_some())
    {
        // Masked boxes show their background colour only through the mask; those with a
        // gradient its first one.
        let gradient = s.background_image.iter().flatten().find_map(|i| match i {
            ImageSource::Gradient(g) => g.stops.first().map(|stop| match stop.color {
                oxide_css::values::ColorValue::Rgba(c) => c,
                oxide_css::values::ColorValue::CurrentColor => s.color,
            }),
            _ => None,
        });
        let Some(color) = f.background.take().map(|b| b.color).or(gradient) else { return };
        f.layers = vec![Arc::new(Layer {
            image: image.clone(),
            current: s.color,
            size: s.mask_size,
            position: s.mask_position,
            repeat: s.mask_repeat,
            fixed: false,
            mask: Some(color),
            origin: [0.0; 4],
            clip: [0.0; 4],
        })];
        return;
    }
    let layer = |(i, image): (usize, &Option<ImageSource>)| {
        Some(Arc::new(Layer {
            image: image.clone()?,
            current: s.color,
            size: *s.background_size.get(i),
            position: *s.background_position.get(i),
            repeat: *s.background_repeat.get(i),
            fixed: *s.background_attachment.get(i) == BgAttachment::Fixed,
            mask: None,
            origin: boxes(*s.background_origin.get(i)),
            clip: boxes(*s.background_clip.get(i)),
        }))
    };
    let in_text = |i: usize| *s.background_clip.get(i) == BgBox::Text;
    let layers: Vec<_> = s.background_image.iter().enumerate().filter(|(i, _)| !in_text(*i)).filter_map(layer).collect();
    if !layers.is_empty() || !f.layers.is_empty() {
        f.layers = layers;
    }
    let first = s.background_image.iter().enumerate().filter(|(i, _)| in_text(*i)).find_map(layer);
    if first.is_some() {
        f.text_fill = first;
    }
}

/// The colour of a side of something raised or sunk, in the dark or in the light.
fn shaded(c: Rgba, dark: bool) -> Rgba {
    let top = f32::from(c.r.max(c.g).max(c.b)) / 255.0;
    let far = |from: u8, than: u8| {
        [c.r, c.g, c.b].iter().map(|v| i32::from(v.abs_diff(from)).pow(2)).sum::<i32>() > 3 * i32::from(from.abs_diff(than)).pow(2)
    };
    let by = match dark {
        true if far(0, 0x20) => (top - 0.33) / top,
        false if top == 0.0 => return Rgba { r: 0x54, g: 0x54, b: 0x54, ..c },
        false if far(255, 0xeb) => ((top + 0.33) / top).min(1.0 / top),
        _ => return c,
    };
    let v = |v: u8| (f32::from(v) * by.max(0.0)) as u8;
    Rgba { r: v(c.r), g: v(c.g), b: v(c.b), ..c }
}

/// How a side is drawn, apart from its shades.
fn line_of(s: BorderStyle) -> LineStyle {
    match s {
        BorderStyle::Dotted => LineStyle::Dotted,
        BorderStyle::Dashed => LineStyle::Dashed,
        BorderStyle::Double => LineStyle::Double,
        _ => LineStyle::Solid,
    }
}

/// How far inside a border box one of its boxes is.
fn origin_box(b: oxide_css::style::BgBox, border: [f32; 4], padding: [f32; 4]) -> [f32; 4] {
    use oxide_css::style::BgBox;
    match b {
        BgBox::Border | BgBox::Text => [0.0; 4],
        BgBox::Padding => border,
        BgBox::Content => std::array::from_fn(|i| border[i] + padding[i]),
    }
}

// ----------------------------------------------------------------------------------
// Floats

#[derive(Debug, Clone, Copy, PartialEq)]
struct FloatBox {
    rect: Rect,
    left: bool,
}

/// Float exclusions of one block formatting context, in its coordinate space.
#[derive(Debug)]
struct Bfc {
    floats: Vec<FloatBox>,
    /// The highest place asked about: floats that end above it made no difference.
    top: f32,
}

impl Default for Bfc {
    fn default() -> Self {
        Self { floats: Vec::new(), top: f32::INFINITY }
    }
}

impl Bfc {
    /// The band available at `y..y+h` of a box `w` wide at `x`: where it starts in the
    /// box, and its width.
    fn line_space(&mut self, y: f32, h: f32, x: f32, w: f32) -> (f32, f32) {
        self.top = self.top.min(y);
        match Self::space_beside(&self.floats, y, h, x, x + w) {
            (l, r) if l == x && r == x + w => (0.0, w),
            (l, r) => (l - x, r - l),
        }
    }

    fn space_beside(floats: &[FloatBox], y: f32, h: f32, x0: f32, x1: f32) -> (f32, f32) {
        let (mut l, mut r) = (x0, x1);
        for f in floats {
            if f.rect.y < y + h.max(1.0) && f.rect.bottom() > y {
                if f.left {
                    l = l.max(f.rect.right());
                } else {
                    r = r.min(f.rect.x);
                }
            }
        }
        (l, r.max(l))
    }

    /// Where the first float ends that takes room beside `y..y+h`: what doesn't fit beside
    /// the floats goes there.
    fn next_end(&self, y: f32, h: f32) -> Option<f32> {
        let beside = self.floats.iter().filter(|f| f.rect.y < y + h.max(1.0) && f.rect.bottom() > y);
        beside.map(|f| f.rect.bottom()).min_by(f32::total_cmp)
    }

    fn place(&mut self, w: f32, h: f32, left: bool, y_min: f32, x0: f32, x1: f32) -> (f32, f32) {
        let mut y = y_min;
        self.top = self.top.min(y);
        // Floats stack below earlier floats on the same side (simplified rule 5).
        for f in &self.floats {
            if f.left == left {
                y = y.max(f.rect.y.min(y));
            }
        }
        // Those that end above don't matter: there can be thousands.
        let near: Vec<FloatBox> = self.floats.iter().filter(|f| f.rect.bottom() > y).copied().collect();
        let mut candidates: Vec<f32> = near.iter().map(|f| f.rect.bottom()).collect();
        candidates.sort_by(f32::total_cmp);
        candidates.insert(0, y);
        for cy in candidates.into_iter().take(1000) {
            let (l, r) = Self::space_beside(&near, cy, h, x0, x1);
            if r - l >= w - 0.01 || (l == x0 && r == x1) {
                let x = if left { l } else { r - w };
                self.floats.push(FloatBox { rect: Rect::new(x, cy, w, h), left });
                return (x, cy);
            }
        }
        let cy = self.bottom().max(y);
        let x = if left { x0 } else { x1 - w };
        self.floats.push(FloatBox { rect: Rect::new(x, cy, w, h), left });
        (x, cy)
    }

    /// The end of the floats that `clear` avoids, for a box at `y`.
    fn clear_y(&mut self, y: f32, clear: Clear) -> f32 {
        self.top = self.top.min(y);
        self.floats
            .iter()
            .filter(|f| match clear {
                Clear::Left => f.left,
                Clear::Right => !f.left,
                Clear::Both => true,
                Clear::None => false,
            })
            .map(|f| f.rect.bottom())
            .fold(f32::MIN, f32::max)
    }

    fn bottom(&self) -> f32 {
        self.floats.iter().map(|f| f.rect.bottom()).fold(0.0, f32::max)
    }
}

// ---------------------------------------------------------------------------------------
// Inline pieces

#[derive(Debug, Clone)]
enum Piece {
    Word {
        text: String,
        w: f32,
        style: Arc<ComputedStyle>,
        link: Hit,
        deco: Deco,
        of: Of,
    },
    Space {
        w: f32,
        style: Arc<ComputedStyle>,
        link: Hit,
        breakable: bool,
        deco: Deco,
        of: Of,
    },
    Break,
    /// A zero-width break opportunity inside a word; a line that ends there may get a hyphen.
    Soft {
        hyphen: bool,
    },
    Atomic {
        idx: usize,
    },
    /// Where a box out of flow would be.
    Out {
        idx: usize,
    },
    Start {
        style: Arc<ComputedStyle>,
        w: f32,
    },
    End {
        style: Arc<ComputedStyle>,
        w: f32,
    },
}

/// Which character of which text node a piece starts with (`None`: of no node).
type Of = Option<(NodeId, u32)>;

/// Which characters of `text` those of `shown` are, `text` after a [`transform`], if the
/// two don't go together one by one ("ß" is "SS").
fn chars_after_transform(text: &str, shown: &str) -> Option<Vec<u32>> {
    if text.chars().count() == shown.chars().count() {
        return None;
    }
    let mut of = Vec::new();
    let mut rest = shown;
    for (i, c) in text.chars().enumerate() {
        let (upper, lower) = (c.to_uppercase(), c.to_lowercase());
        let n = if upper.len() > 1 && rest.starts_with(&upper.to_string()) {
            c.to_uppercase().len()
        } else if lower.len() > 1 && rest.starts_with(&lower.to_string()) {
            c.to_lowercase().len()
        } else {
            1
        };
        of.extend(std::iter::repeat_n(i as u32, n));
        rest = rest.char_indices().nth(n).map_or("", |(b, _)| &rest[b..]);
    }
    Some(of)
}

/// A word that begins at the character `at` of what is shown, with that place. Where it is
/// longer than what it is the text of (`of`), a part of its own begins.
fn parts_of<'a>(mut word: &'a str, mut at: u32, of: Option<&[u32]>) -> Vec<(&'a str, u32)> {
    let mut parts = Vec::with_capacity(1);
    if let Some(v) = of {
        let mut left = word.chars().count();
        while let Some(cut) = (1..left).find(|&i| v.get(at as usize + i).is_some_and(|c| *c != v[at as usize] + i as u32)) {
            let (head, rest) = word.split_at(word.char_indices().nth(cut).map_or(word.len(), |c| c.0));
            parts.push((head, at));
            (word, at, left) = (rest, at + cut as u32, left - cut);
        }
    }
    if !word.is_empty() {
        parts.push((word, at));
    }
    parts
}

fn transform(text: &str, t: TextTransform, at_word_start: &mut bool) -> String {
    match t {
        TextTransform::None => text.to_string(),
        TextTransform::Uppercase => text.to_uppercase(),
        TextTransform::Lowercase => text.to_lowercase(),
        TextTransform::Capitalize => {
            let mut out = String::with_capacity(text.len());
            for c in text.chars() {
                if *at_word_start && c.is_alphabetic() {
                    out.extend(c.to_uppercase());
                    *at_word_start = false;
                } else {
                    if c.is_whitespace() {
                        *at_word_start = true;
                    } else if c.is_alphanumeric() {
                        *at_word_start = false;
                    }
                    out.push(c);
                }
            }
            out
        }
    }
}

/// A table cell placed on the table grid.
struct Slot<'t> {
    cell: &'t LayoutBox,
    row: usize,
    col: usize,
    colspan: usize,
    rowspan: usize,
}

/// What the cells of a column say about its width.
#[derive(Debug, Clone, Copy)]
enum Told {
    Nothing,
    Width,
    /// Of the table's: 1 is all of it.
    Share(f32),
}

impl Told {
    /// A share counts more than a width, and the largest one most.
    fn with(self, other: Self) -> Self {
        match (self, other) {
            (Told::Share(a), Told::Share(b)) => Told::Share(a.max(b)),
            (Told::Share(p), _) | (_, Told::Share(p)) => Told::Share(p),
            (Told::Width, _) | (_, Told::Width) => Told::Width,
            _ => Told::Nothing,
        }
    }
}

/// How wide a table can want to be: some of what its columns say needs one without end.
const MAX_WISH: f32 = 1e6;

/// Absolutely positioned boxes waiting for their containing block to be laid out.
#[derive(Default)]
struct AbsFrame<'t> {
    pending: Vec<&'t LayoutBox>,
    /// Those that are `position: fixed`, too: it is transformed.
    fixed: bool,
}

struct Ctx<'t, 'm> {
    m: &'m mut dyn TextMeasurer,
    /// What is known of each box, by its number, and the boxes themselves.
    memos: Vec<Memo>,
    by_order: Vec<&'t LayoutBox>,
    abs: Vec<AbsFrame<'t>>,
    /// The `-webkit-line-clamp` box being laid out.
    clamp: Option<Clamp>,
    /// The border-box height the next [`Ctx::block`] call gives its box.
    forced_h: Option<f32>,
    /// What is known of heights while intrinsic widths are looked for (else nothing), and
    /// whether that has counted.
    tall: Tall,
    tall_counts: bool,
    /// By box and the width around it: [`Ctx::collapsed_top`]. Asked at every level.
    tops: HashMap<(u32, u32), (f32, bool)>,
    /// The tracks that subgrids get, by the number of their box.
    subgrids: HashMap<u32, std::rc::Rc<grid::Around>>,
    /// Where the lines are that absolutely positioned children of a grid name (top, right,
    /// bottom, left, in the grid's border box), by the number of their box.
    grid_areas: HashMap<u32, [Option<f32>; 4]>,
    /// How many second passes the current box is inside of, the boxes laid out in such
    /// passes so far, and how many of those there may be.
    redoing: u32,
    redone: usize,
    redo_limit: usize,
    /// The element whose `overflow` the viewport took: its own box doesn't clip.
    viewport_overflow: Option<NodeId>,
    /// When to give up ([`MAX_TIME`]), how many boxes were laid out, and whether it is
    /// that late.
    until: Instant,
    blocks: usize,
    late: bool,
}

/// A text run being accumulated on a line.
type Run = Option<Running>;

struct Running {
    text: String,
    /// How many characters that is.
    chars: u32,
    x: f32,
    w: f32,
    style: Arc<ComputedStyle>,
    link: Hit,
    deco: Deco,
    /// Where it starts, and where it stops going together with its node.
    of: Of,
    jumps: Vec<(u32, u32)>,
    before: Join,
    lift: Lift,
}

impl Running {
    /// Whether more text with this style goes in the same run.
    fn goes_on(&self, style: &Arc<ComputedStyle>, link: &Hit, of: &Of) -> bool {
        Arc::ptr_eq(&self.style, style) && self.link == *link && self.of.map(|o| o.0) == of.map(|o| o.0)
    }

    fn add(&mut self, text: &str, w: f32, of: Of) {
        if let (Some((_, start)), Some((_, at))) = (self.of, of) {
            let (from, is) = self.jumps.last().copied().unwrap_or((0, start));
            if is + (self.chars - from) != at {
                self.jumps.push((self.chars, at));
            }
        }
        self.text.push_str(text);
        self.chars += text.chars().count() as u32;
        self.w += w;
    }
}

/// How much of a line's free space goes before its text.
fn line_share(a: TextAlign) -> f32 {
    match a {
        TextAlign::Center | TextAlign::WebkitCenter => 0.5,
        TextAlign::Right | TextAlign::End => 1.0,
        _ => 0.0,
    }
}

/// A positioned inline element, the containing block of what is out of flow in it.
struct Around<'t> {
    style: Arc<ComputedStyle>,
    /// Its padding box: from its start on its first line to its end on its last.
    rect: Rect,
    pending: Vec<&'t LayoutBox>,
}

fn atomic_box(items: &[InlineItem], idx: usize) -> &LayoutBox {
    match &items[idx] {
        InlineItem::Atomic { lbox, .. } => lbox,
        _ => unreachable!("piece index points at an atomic item"),
    }
}

impl<'t> Ctx<'t, '_> {
    /// [`Ctx::is_late`], looking at the clock only now and then: for what is asked at every line.
    fn runs_late(&mut self) -> bool {
        self.blocks += 1;
        self.late || self.blocks.is_multiple_of(16) && self.is_late()
    }

    /// Whether the layout has taken too long: what is left is to stay empty.
    fn is_late(&mut self) -> bool {
        self.late = self.late || Instant::now() > self.until;
        self.late
    }

    // ---- limits of widths --------------------------------------------------------------

    /// What a `width`, `min-width` or `max-width` other than `auto` makes of the border box.
    fn width_of(&mut self, b: &'t LayoutBox, l: LPA, cb_w: f32) -> Option<f32> {
        let room = || {
            let mg = margins(&b.style, cb_w);
            (cb_w - mg.l - mg.r).max(0.0)
        };
        let size = match l {
            LPA::Auto => return None,
            LPA::Lp(l) => return Some(border_box_width(&b.style, l, cb_w)),
            LPA::Content(ContentSize::Fill) => return Some(room()),
            LPA::Content(size) => size,
        };
        let (min, max) = self.content_intrinsic(b);
        Some(match size {
            ContentSize::Min => min,
            ContentSize::Max => max,
            ContentSize::Fit | ContentSize::Fill => max.min(room()).max(min),
        })
    }

    /// Clamps a width by `min-width` and `max-width`.
    fn clamp_width(&mut self, b: &'t LayoutBox, w: f32, cb_w: f32) -> f32 {
        let w = self.width_of(b, b.style.max_width, cb_w).map_or(w, |max| w.min(max));
        self.width_of(b, b.style.min_width, cb_w).map_or(w, |min| w.max(min))
    }

    /// The same for an intrinsic (min- or max-content) width.
    /// Percentages can't resolve while the containing block's width is what's being found,
    /// so they count as unset (CSS Sizing 3 §5.2.1). Resolving them against 0 made every
    /// `max-width: 100%` flex item 0 px wide (YouTube's results byline).
    fn clamp_intrinsic_width(&mut self, b: &'t LayoutBox, w: f32) -> f32 {
        let known = |l: LPA| match l {
            LPA::Lp(l) if l.percent != 0.0 => LPA::Auto,
            // (Whatever fits into any width.)
            LPA::Content(ContentSize::Fit | ContentSize::Fill) => LPA::Auto,
            l => l,
        };
        let w = self.width_of(b, known(b.style.max_width), 0.0).map_or(w, |max| w.min(max));
        self.width_of(b, known(b.style.min_width), 0.0).map_or(w, |min| w.max(min))
    }

    // ---- block layout ------------------------------------------------------------------

    /// Lays out a box whose border box sits at `at` in `bfc`'s coordinates.
    /// `forced_w` fixes the border-box width (flex items, cells, shrink-to-fit).
    /// `absorb_top`: the first child's top margin was already collapsed into ours.
    #[allow(clippy::too_many_arguments)]
    fn block(
        &mut self,
        b: &'t LayoutBox,
        cb_w: f32,
        cb_h: Option<f32>,
        bfc: &mut Bfc,
        at: (f32, f32),
        forced_w: Option<f32>,
        absorb_top: bool,
    ) -> Fragment {
        let forced_h = self.forced_h.take();
        self.blocks += 1;
        if self.late || self.blocks.is_multiple_of(64) && self.is_late() {
            return Fragment { node: b.node, order: b.order, link: b.link, ..Fragment::new() };
        }
        let own_bfc = establishes_bfc(b);
        let sub = if self.subgrids.is_empty() { 0 } else { self.subgrids.get(&b.order).map_or(0, |s| s.key()) };
        let given = Given { cb_w, cb_h, w: forced_w, h: forced_h, absorb_top, clamp: self.clamp.filter(|_| !own_bfc), sub };
        if let Some(f) = self.recall(b, &given, own_bfc, bfc, at) {
            return f;
        }
        let before = self.before(bfc);
        let f = self.block_anew(b, &given, own_bfc, bfc, at);
        self.keep(b, given, own_bfc, bfc, at, before, &f);
        f
    }

    fn block_anew(&mut self, b: &'t LayoutBox, given: &Given, new_bfc: bool, bfc: &mut Bfc, at: (f32, f32)) -> Fragment {
        let Given { cb_w, cb_h, w: forced_w, h: forced_h, absorb_top, .. } = *given;
        let s = &*b.style;
        let bd = border(s);
        let pd = padding(s, cb_w);
        let mg = margins(s, cb_w);
        let mut frag = Fragment::new();
        let mut clip_content = false;
        frag.node = b.node;
        frag.order = b.order;
        frag.link = b.link;

        // Width.
        let replaced_size = match &b.kind {
            BoxKind::Replaced(Replaced::Image { width, height, .. }) => Some((*width, *height)),
            BoxKind::Replaced(Replaced::Check { .. }) => Some((13.0, 13.0)),
            BoxKind::Replaced(Replaced::Slider { .. }) => Some((129.0, controls::THUMB)),
            BoxKind::Replaced(Replaced::Swatch { .. }) => Some((44.0, 21.0)),
            BoxKind::Replaced(Replaced::Gauge(g)) => Some(controls::gauge_size(g, s)),
            BoxKind::Replaced(Replaced::Files { many, .. }) => Some(self.file_size(*many, s)),
            BoxKind::Replaced(Replaced::Control { text, width, rows, picker, .. }) => {
                let font = FontSpec::of(s, self.m);
                let tw = if *width > 0.0 { *width } else { self.m.width(text, &font) + controls::around(*picker) };
                Some((tw, font.line_height * (*rows).max(1) as f32))
            }
            _ => None,
        };
        let mut bb_w = match forced_w {
            Some(w) => w,
            None => match (s.width.lp(), replaced_size) {
                (Some(w), _) => border_box_width(s, w, cb_w),
                _ if s.width == LPA::Content(ContentSize::Fill) => (cb_w - mg.l - mg.r).max(0.0),
                (None, Some((rw, _))) => width_by_height(b, cb_w, cb_h).unwrap_or(match fills(b) {
                    true => (cb_w - mg.l - mg.r).max(0.0),
                    false => rw + bd.h() + pd.h(),
                }),
                (None, None) if matches!(s.width, LPA::Content(_)) => self.shrink_to_fit(b, (cb_w - mg.l - mg.r).max(0.0), (cb_w, cb_h)),
                (None, None) => width_by_height(b, cb_w, cb_h).unwrap_or((cb_w - mg.l - mg.r).max(0.0)),
            },
        };
        if forced_w.is_none() {
            bb_w = self.clamp_width(b, bb_w, cb_w);
        }
        let mut content_w = (bb_w - bd.h() - pd.h()).max(0.0);
        if self.redoing > 0 {
            self.redone += 1;
        }

        let mut own_bfc = Bfc::default();
        let (bfc, origin) = if new_bfc { (&mut own_bfc, (0.0, 0.0)) } else { (bfc, at) };
        let content_origin = (origin.0 + bd.l + pd.l, origin.1 + bd.t + pd.t);
        let content_of = |h: f32| match s.box_sizing {
            BoxSizing::BorderBox => (h - bd.v() - pd.v()).max(0.0),
            BoxSizing::ContentBox => h,
        };
        let spec_h = match forced_h {
            Some(h) => Some((h - bd.v() - pd.v()).max(0.0)),
            None => definite(s.height, cb_h).map(content_of),
        };
        // `aspect-ratio` says how high it is, unless there is more in it.
        let by_ratio = (spec_h.is_none() && s.height.is_auto() && s.aspect_ratio.ratio.is_some())
            .then(|| height_by_ratio(b, bb_w, cb_w))
            .flatten()
            .map(|h| (clamp_height(s, h, cb_w, cb_h) - bd.v() - pd.v()).max(0.0));
        let spec_h = spec_h.or(by_ratio);

        // What is transformed, or moved by the painter, is a containing block too.
        let transformed = s.is_transformed() || s.composited.is_some_and(|c| c.moves) || s.holds_by_filter() || s.faded().is_some();
        let positioned = s.position != Position::Static || transformed;
        if positioned {
            self.abs.push(AbsFrame { pending: Vec::new(), fixed: transformed });
            frag.contains_absolute = true;
        }

        let off = (bd.l + pd.l, bd.t + pd.t);
        // Boxes with a formatting context of their own don't count for an outer clamp.
        let outer_clamp = new_bfc.then(|| {
            let lines = s.line_clamp.filter(|_| s.legacy_box && s.legacy_box_vertical);
            let more = given.clamp.is_some_and(|c| c.more);
            std::mem::replace(&mut self.clamp, lines.map(|left| Clamp { left, more, ..Clamp::default() }))
        });
        let mut content_h = match &b.kind {
            _ if columns::has_columns(b) => {
                let most = definite(s.max_height.map_or(LPA::Auto, LPA::Lp), cb_h).map(content_of);
                self.columns(b, content_w, spec_h.or(most), off, &mut frag)
            }
            BoxKind::Block | BoxKind::TableRow | BoxKind::TableCell => {
                let can_collapse_bottom = !new_bfc && bd.b + pd.b == 0.0 && spec_h.is_none();
                let (h, carried) = self.block_children(
                    b,
                    &b.children,
                    content_w,
                    spec_h,
                    bfc,
                    content_origin,
                    off,
                    absorb_top,
                    can_collapse_bottom,
                    &mut frag,
                );
                frag.collapsed_bottom = carried;
                h
            }
            BoxKind::Inline(items) => {
                // An anonymous box isn't a containing block: percentages look through it.
                let base_h = if b.node.is_none() { spec_h.or(cb_h) } else { spec_h };
                let (h, base) = self.inline(b, items, content_w, base_h, bfc, content_origin, off, &mut frag);
                frag.baseline = base;
                h
            }
            BoxKind::Flex => {
                // What `aspect-ratio` says is no more than what is in it needs.
                let grows = by_ratio.filter(|_| s.min_height.is_auto() && !scrolls(s.overflow_y));
                let spec_h = if grows.is_some() { None } else { spec_h };
                let h = self.flex_or_grid(b, content_w, spec_h, off, &mut frag);
                // `min-height` leaves space to share out as well (`min-height: 100vh` with
                // a growing middle).
                match definite(s.min_height, cb_h).map(content_of).or(grows) {
                    Some(min) if spec_h.is_none() && min > h + 0.5 && self.may_redo() => {
                        frag.inside().children.clear();
                        frag.statics.clear();
                        frag.baseline = None;
                        self.redo(|c| c.flex_or_grid(b, content_w, Some(min), off, &mut frag))
                    }
                    _ => h,
                }
            }
            BoxKind::Table => {
                let (w, h) = self.table(b, cb_w, content_w, forced_w.is_some() || s.width.lp().is_some(), off, &mut frag);
                content_w = w;
                h
            }
            BoxKind::Replaced(r) => {
                let (rw, rh) = replaced_size.unwrap_or((0.0, 0.0));
                // Keep the aspect ratio when the width was constrained (e.g. `max-width: 100%`).
                let h = spec_h.unwrap_or(match r {
                    Replaced::Image { ratio: Some(r), .. } if (content_w - rw).abs() > 0.5 => clamp_length(content_w / r),
                    _ => rh,
                });
                let h = match (r, forced_h) {
                    (Replaced::Image { .. }, None) => (clamp_height(s, h + bd.v() + pd.v(), cb_w, cb_h) - bd.v() - pd.v()).max(0.0),
                    _ => h,
                };
                match r {
                    Replaced::Image { by_node: true, node, .. } => {
                        frag.inside().items.push(Item::Image {
                            rect: Rect::new(off.0, off.1, content_w, h),
                            node: *node,
                            fit: Fit {
                                fit: s.object_fit,
                                position: s.object_position,
                                radius: display::inner_radii(radii(s, bb_w), [bd.t + pd.t, bd.r + pd.r, bd.b + pd.b, bd.l + pd.l]),
                            },
                        });
                    }
                    Replaced::Image { .. } if content_w >= 8.0 && h >= 8.0 => {
                        frag.inside().items.push(Item::Placeholder { rect: Rect::new(off.0, off.1, content_w, h) });
                    }
                    // (A page that draws its own says so.)
                    Replaced::Check { .. } if !s.appearance => {}
                    Replaced::Check { checked, radio, mixed } => {
                        self.check(b, s, (*checked, *radio, *mixed), Rect::new(off.0, off.1, content_w, h), &mut frag);
                    }
                    Replaced::Slider { place } => {
                        self.slider(s, *place, b.attrs.disabled, Rect::new(off.0, off.1, content_w, h), &mut frag)
                    }
                    Replaced::Gauge(g) => self.gauge(s, g, Rect::new(off.0, off.1, content_w, h), &mut frag),
                    Replaced::Swatch { color } => self.swatch(*color, Rect::new(off.0, off.1, content_w, h), &mut frag),
                    Replaced::Files { name, many } => {
                        clip_content = true;
                        self.file(b, s, (name, *many), Rect::new(off.0, off.1, content_w, h), &mut frag);
                    }
                    Replaced::Control { text, placeholder, rows, field, picker, .. } => {
                        clip_content |= self.text_control(
                            b,
                            s,
                            (text, *placeholder),
                            field.as_ref(),
                            *rows > 0,
                            off,
                            content_w - if picker.is_some() { controls::SIGN } else { 0.0 },
                            h,
                            &mut frag,
                        );
                        if let Some(p) = picker {
                            self.sign(*p, s.color, Rect::new(off.0, off.1, content_w, h), &mut frag);
                        }
                    }
                    _ => {}
                }
                h
            }
        };
        if let Some(outer) = outer_clamp
            && let Some(c) = std::mem::replace(&mut self.clamp, outer)
            && c.skipped
        {
            // What follows the last line is in another block: only now is it known that
            // the line has to end in an ellipsis.
            if !c.more && self.may_redo() {
                if positioned {
                    self.abs.pop();
                }
                let given = Given { clamp: Some(Clamp { more: true, ..c }), ..*given };
                return self.redo(|l| l.block_anew(b, &given, true, &mut Bfc::default(), at));
            }
            // It is as high as the lines it shows.
            content_h = content_h.min(c.end - bd.t - pd.t);
        }
        if new_bfc {
            // Formatting-context roots contain their floats.
            content_h = content_h.max(own_bfc.bottom() - (bd.t + pd.t));
        }
        let container = contained(b);
        if container == ContainerType::Size {
            content_h = 0.0;
        }
        let mut h = match by_ratio {
            Some(h) if s.min_height.is_auto() && !scrolls(s.overflow_y) => h.max(content_h),
            // A cell is never less high than what is in it.
            _ if matches!(b.kind, BoxKind::TableCell) => spec_h.unwrap_or(0.0).max(content_h),
            _ => spec_h.unwrap_or(content_h),
        };
        if forced_h.is_none() {
            if let Some(max) = definite(s.max_height.map_or(LPA::Auto, LPA::Lp), cb_h) {
                h = h.min(content_of(max));
            }
            if let Some(min) = definite(s.min_height, cb_h) {
                h = h.max(content_of(min));
            }
        }
        // A button centres its contents (HTML, "button layout").
        if h > content_h + 0.5 && matches!(b.kind, BoxKind::Block | BoxKind::Inline(_)) && Self::is_button(b) {
            frag.shift_content((h - content_h) / 2.0);
        }
        bb_w = content_w + bd.h() + pd.h();
        frag.rect.w = bb_w;
        frag.rect.h = h + bd.v() + pd.v();
        box_paint(&mut frag, s, bb_w, [pd.t, pd.r, pd.b, pd.l]);

        frag.border_widths = [bd.t, bd.r, bd.b, bd.l];
        frag.padding = [pd.t, pd.r, pd.b, pd.l];
        frag.zoom = if s.zoom == 1.0 { 0.0 } else { s.zoom };
        put!(frag.container, (container != ContainerType::Normal).then_some((content_w, h)));
        let (ox, oy) = (s.overflow_x, s.overflow_y);
        let overflow = (ox, oy) != (Overflow::Visible, Overflow::Visible) && (b.node.is_none() || b.node != self.viewport_overflow);
        if clip_content || overflow {
            frag.clip = Some(Rect::new(bd.l, bd.t, bb_w - bd.h(), frag.rect.h - bd.v()));
            // (An item that sticks out can't have the line stand on what isn't seen.)
            if matches!(b.kind, BoxKind::Flex) {
                frag.baseline = frag.baseline.map(|bl| bl.clamp(0.0, frag.rect.h));
            }
            if overflow && (scrolls(ox) || scrolls(oy)) {
                // Beside an axis that scrolls, `visible` is `auto` (CSS Overflow §3.1).
                let user = |o| matches!(o, Overflow::Visible | Overflow::Auto | Overflow::Scroll);
                frag.scrolls = Some((user(ox), user(oy)));
            }
        }
        if s.display == Display::ListItem {
            self.marker(b, &mut frag, off);
        }
        let mixed = s.look.blend != oxide_css::look::Blend::Normal || s.look.isolated;
        if s.composited.is_some() || s.look.clip_path.is_some() || mixed {
            (frag.positioned, frag.stacks) = (true, true);
        }
        if positioned {
            let cb = Rect::new(bd.l, bd.t, bb_w - bd.h(), frag.rect.h - bd.v());
            // (Fixed boxes in those join the queue.)
            while transformed && self.abs.last().is_some_and(|f| !f.pending.is_empty()) {
                let pending = std::mem::take(&mut self.abs.last_mut().expect("pushed above").pending);
                self.absolutes(pending, cb, &mut frag);
            }
            let frame = self.abs.pop().expect("pushed above");
            self.absolutes(frame.pending, cb, &mut frag);
            frag.positioned = true;
            if s.position != Position::Static {
                frag.z = s.z_index.unwrap_or(0);
                frag.stacks |= s.z_index.is_some();
            }
            frag.stacks |= transformed || s.position == Position::Sticky;
            if s.position == Position::Sticky {
                let px = |l: LPA| definite(l, None);
                let inset = [px(s.inset.top), px(s.inset.right), px(s.inset.bottom), px(s.inset.left)];
                put!(frag.sticky, inset.iter().any(Option::is_some).then(|| Box::new(inset)));
            }
            if s.position == Position::Fixed {
                (frag.cut_by, frag.stacked_in) = (b.attrs.cut_by, b.attrs.stacked_in);
            }
            if s.position == Position::Relative {
                let dx = match (s.inset.left.lp(), s.inset.right.lp()) {
                    (Some(l), _) => l.resolve(cb_w),
                    (None, Some(r)) => -r.resolve(cb_w),
                    _ => 0.0,
                };
                let dy = match (definite(s.inset.top, cb_h), definite(s.inset.bottom, cb_h)) {
                    (Some(t), _) => t,
                    (None, Some(bm)) => -bm,
                    _ => 0.0,
                };
                frag.rel = (dx, dy);
            }
        }
        frag
    }

    fn flex_or_grid(&mut self, b: &'t LayoutBox, content_w: f32, spec_h: Option<f32>, off: (f32, f32), frag: &mut Fragment) -> f32 {
        let h = if grid::is_grid(b) { self.grid(b, content_w, spec_h, off, frag) } else { self.flex(b, content_w, spec_h, off, frag) };
        // Out-of-flow children are placed as if each were the container's only item.
        let rect = Rect::new(off.0, off.1, content_w, spec_h.unwrap_or(h));
        for c in b.children.iter().filter(|c| c.is_out_of_flow()) {
            self.defer_absolute(c, StaticPosition { of: c.order, rect, align: static_align(&b.style, &c.style) }, frag);
        }
        h
    }

    /// Like [`Ctx::block`] for a box in a formatting context of its own whose border-box
    /// height its container has settled: percentages and stretched children inside it
    /// have that height to go by.
    fn block_at_height(&mut self, b: &'t LayoutBox, cb: (f32, Option<f32>), w: Option<f32>, h: f32) -> Fragment {
        self.forced_h = Some(h.max(0.0));
        self.block(b, cb.0, cb.1, &mut Bfc::default(), (0.0, 0.0), w, false)
    }

    /// Whether boxes may still be laid out twice. Nested containers can multiply such
    /// passes, so a document gets a fixed amount of them.
    fn may_redo(&self) -> bool {
        self.redone < self.redo_limit
    }

    /// Lays something out a second time. Its absolutely positioned boxes are waiting for
    /// their containing blocks already: the new entries are dropped.
    fn redo<R>(&mut self, layout: impl FnOnce(&mut Self) -> R) -> R {
        let before: Vec<usize> = self.abs.iter().map(|f| f.pending.len()).collect();
        self.redoing += 1;
        let r = layout(self);
        self.redoing -= 1;
        for (frame, n) in self.abs.iter_mut().zip(before) {
            for p in frame.pending.split_off(n) {
                if !frame.pending.iter().any(|q| std::ptr::eq(*q, p)) {
                    frame.pending.push(p);
                }
            }
        }
        r
    }

    /// Gives an item that was laid out at its own height (`f`) the height `h` its
    /// container settled on, laying it out again if anything inside depends on it.
    fn set_height(&mut self, b: &'t LayoutBox, cb: (f32, Option<f32>), w: Option<f32>, f: &mut Fragment, h: f32) {
        if (f.rect.h - h).abs() < 0.5 {
            // A height that only came from the contents was unknown to them until now.
            let unknown = b.style.height.lp().is_none_or(|l| l.percent != 0.0);
            if unknown && takes_height(b) && shares_height(b) && self.may_redo() {
                *f = self.redo(|c| c.block_at_height(b, cb, w, h));
            }
            return;
        }
        if !takes_height(b) {
            f.rect.h = h.max(f.rect.h);
        } else if uses_height(b) && self.may_redo() {
            *f = self.redo(|c| c.block_at_height(b, cb, w, h));
        } else {
            f.rect.h = h;
        }
    }

    /// The top margin of `b` after collapsing with its first in-flow child's. Of one with
    /// nothing in it, all its margins. And whether nothing is between the top and the bottom
    /// margin of `b`, so that they are one (CSS 2 §8.3.1).
    fn collapsed_top(&mut self, b: &LayoutBox, cb_w: f32) -> (f32, bool) {
        let own = margins(&b.style, cb_w);
        if !Self::can_absorb_top(b, cb_w) {
            return (own.t, false);
        }
        if b.children.is_empty() {
            let nothing = Self::ends_where_it_starts(b, cb_w);
            return (if nothing { collapse(own.t, own.b) } else { own.t }, nothing);
        }
        let key = (b.order, cb_w.to_bits());
        if let Some(known) = self.tops.get(&key) {
            return *known;
        }
        let (mut m, mut nothing) = (own.t, true);
        for c in b.children.iter().filter(|c| !c.is_out_of_flow() && !c.is_float()) {
            if matches!(c.kind, BoxKind::Inline(_)) && c.node.is_none() {
                nothing = false;
                break;
            }
            let (top, none) = self.collapsed_top(c, cb_w);
            m = collapse(m, top);
            if !none {
                nothing = false;
                break;
            }
        }
        nothing = nothing && Self::ends_where_it_starts(b, cb_w);
        let all = (if nothing { collapse(m, own.b) } else { m }, nothing);
        self.tops.insert(key, all);
        all
    }

    /// Whether `b` itself has no height, whatever is in it.
    fn ends_where_it_starts(b: &LayoutBox, cb_w: f32) -> bool {
        let s = &b.style;
        let none = |l: LPA| l.is_auto() || l.lp().is_some_and(|l| l.px == 0.0 && l.percent == 0.0);
        border(s).b + padding(s, cb_w).b == 0.0
            && none(s.height)
            && none(s.min_height)
            && s.clear == Clear::None
            && s.display == Display::Block
            && s.aspect_ratio.ratio.is_none()
    }

    fn can_absorb_top(b: &LayoutBox, cb_w: f32) -> bool {
        !establishes_bfc(b) && border(&b.style).t + padding(&b.style, cb_w).t == 0.0 && matches!(b.kind, BoxKind::Block)
    }

    /// Lays out block-level children. Returns (content height, margin carried out).
    #[allow(clippy::too_many_arguments)]
    fn block_children(
        &mut self,
        b: &'t LayoutBox,
        children: &'t [LayoutBox],
        content_w: f32,
        content_h: Option<f32>,
        bfc: &mut Bfc,
        origin: (f32, f32),
        off: (f32, f32),
        absorb_top: bool,
        carry_bottom: bool,
        frag: &mut Fragment,
    ) -> (f32, Option<f32>) {
        let mut y = 0.0f32;
        let mut pending = 0.0f32;
        let mut first = true;
        let center_children = b.style.text_align == TextAlign::WebkitCenter;
        for child in children {
            if child.is_out_of_flow() {
                let share = if child.style.from_line { line_share(b.style.text_align) } else { 0.0 };
                let rect = Rect::new(off.0 + content_w * share, off.1 + y + pending, 0.0, 0.0);
                self.defer_absolute(child, StaticPosition { of: child.order, rect, align: (0.0, 0.0) }, frag);
                continue;
            }
            if child.is_float() {
                let f = self.float(child, (content_w, content_h), bfc, origin, y + pending, off);
                frag.inside().children.push(f);
                continue;
            }
            let mg = margins(&child.style, content_w);
            let (top, nothing) = self.collapsed_top(child, content_w);
            let absorbed = first && absorb_top;
            let mut gap = if absorbed { 0.0 } else { collapse(pending, top) };
            if child.style.clear != Clear::None {
                let cy = bfc.clear_y(origin.1 + y + gap, child.style.clear) - origin.1;
                if y + gap < cy {
                    gap = cy - y;
                }
            }
            y += gap;
            first = false;
            let absorb = Self::can_absorb_top(child, content_w);
            // A box with its own formatting context must not overlap floats: narrow it, or
            // go below them.
            let own = establishes_bfc(child);
            let (mut band_x, mut band_w) = if own { bfc.line_space(origin.1 + y, 1.0, origin.0, content_w) } else { (0.0, content_w) };
            if band_w < content_w && !child.style.width.is_auto() {
                let w = self.shrink_to_fit(child, 0.0, (content_w, content_h)) + mg.l + mg.r;
                while w > band_w + 0.01
                    && band_w < content_w
                    && let Some(end) = bfc.next_end(origin.1 + y, 1.0)
                {
                    y = end - origin.1;
                    (band_x, band_w) = bfc.line_space(end, 1.0, origin.0, content_w);
                }
            }
            let mut forced = (band_w < content_w && child.style.width.is_auto() && !matches!(child.kind, BoxKind::Table))
                .then(|| (band_w - mg.l - mg.r).max(0.0));
            // A button is as wide as its contents, whatever its `display` (HTML, "button layout").
            if child.style.width.is_auto() && Self::is_button(child) {
                forced = Some(self.shrink_to_fit(child, (band_w - mg.l - mg.r).max(0.0), (content_w, content_h)));
            }
            let mut f = self.block(child, content_w, content_h, bfc, (origin.0 + band_x + mg.l, origin.1 + y), forced, absorb);
            // Horizontal placement: auto margins and legacy `-webkit-center`.
            // (`width: auto` leaves space too, with a `max-width` or in an image.)
            let spare = band_w - f.rect.w - mg.l - mg.r;
            let x = if spare > 0.0 {
                if mg.auto_l && mg.auto_r || (center_children && !mg.auto_l && !mg.auto_r) {
                    mg.l + spare / 2.0
                } else if mg.auto_l {
                    mg.l + spare
                } else {
                    mg.l
                }
            } else {
                mg.l
            };
            f.rect.x = off.0 + band_x + x;
            f.rect.y = off.1 + y;
            if f.rect.h == 0.0 && (top != 0.0 || absorbed) && nothing {
                // Its margins are one with those around them.
                (y, pending, first) = (y - gap, gap, absorbed);
            } else {
                y += f.rect.h;
                pending = collapse(mg.b, f.collapsed_bottom.unwrap_or(0.0));
            }
            if frag.baseline.is_none()
                && let Some(bl) = f.baseline
            {
                frag.baseline = Some(f.rect.y + bl);
            }
            frag.inside().children.push(f);
        }
        if carry_bottom { (y, Some(pending)) } else { (y + pending, None) }
    }

    fn float(
        &mut self,
        child: &'t LayoutBox,
        (content_w, content_h): (f32, Option<f32>),
        bfc: &mut Bfc,
        origin: (f32, f32),
        y: f32,
        off: (f32, f32),
    ) -> Fragment {
        let mg = margins(&child.style, content_w);
        let avail = (content_w - mg.l - mg.r).max(0.0);
        let w = self.shrink_to_fit(child, avail, (content_w, content_h));
        let mut f = self.block(child, content_w, content_h, &mut Bfc::default(), (0.0, 0.0), Some(w), false);
        let mut y_min = origin.1 + y;
        if child.style.clear != Clear::None {
            y_min = y_min.max(bfc.clear_y(y_min, child.style.clear));
        }
        let left = child.style.float == Float::Left;
        let (fx, fy) = bfc.place(f.rect.w + mg.l + mg.r, f.rect.h + mg.t + mg.b, left, y_min, origin.0, origin.0 + content_w);
        f.rect.x = off.0 + (fx - origin.0) + mg.l;
        f.rect.y = off.1 + (fy - origin.1) + mg.t;
        f
    }

    fn shrink_to_fit(&mut self, b: &'t LayoutBox, avail: f32, (cb_w, cb_h): (f32, Option<f32>)) -> f32 {
        if let Some(w) = b.style.width.lp() {
            return self.clamp_width(b, border_box_width(&b.style, w, cb_w), cb_w);
        }
        if b.style.width == LPA::Content(ContentSize::Fill) {
            return self.clamp_width(b, avail, cb_w);
        }
        if let Some(w) = width_by_height(b, cb_w, cb_h) {
            return self.clamp_width(b, w, cb_w);
        }
        let (min, max) = if fills(b) { (0.0, avail) } else { self.intrinsic_in(b, Tall { around: cb_h, own: None }) };
        let w = match b.style.width {
            LPA::Content(ContentSize::Min) => min,
            LPA::Content(ContentSize::Max) => max,
            _ => max.min(avail).max(min),
        };
        self.clamp_width(b, w, cb_w)
    }

    /// Items of flex and grid containers have a place in the stack without being positioned.
    fn stack_item(b: &LayoutBox, f: &mut Fragment) {
        if let Some(z) = b.style.z_index
            && b.style.position == Position::Static
        {
            (f.positioned, f.stacks, f.z) = (true, true, z);
        }
    }

    /// Leaves an absolutely positioned child of `frag`'s box to its containing block,
    /// noting where it would have been.
    fn defer_absolute(&mut self, child: &'t LayoutBox, at: StaticPosition, frag: &mut Fragment) {
        self.abs_frame(child).pending.push(child);
        frag.statics.push(at);
    }

    /// The boxes that wait for the same containing block as `b`.
    fn abs_frame(&mut self, b: &LayoutBox) -> &mut AbsFrame<'t> {
        let frame = match b.style.position {
            // (What is in the top layer is in nothing but the viewport.)
            Position::Fixed if b.style.top_layer > 0 => 0,
            Position::Fixed => self.fixed_frame(),
            _ => self.abs.len() - 1,
        };
        &mut self.abs[frame]
    }

    /// Where fixed boxes wait: for the viewport, or for a transformed box around them.
    fn fixed_frame(&self) -> usize {
        self.abs.iter().rposition(|f| f.fixed).unwrap_or(0)
    }

    /// Lays out the boxes that waited for `frag`'s, their containing block.
    fn absolutes(&mut self, mut pending: Vec<&'t LayoutBox>, cb: Rect, frag: &mut Fragment) {
        let by_statics = |b: &LayoutBox| {
            let i = &b.style.inset;
            i.left.is_auto() && i.right.is_auto() || i.top.is_auto() && i.bottom.is_auto()
        };
        pending.sort_by_key(|b| b.order);
        // Known only now that everything between the two has its place.
        let mut statics = HashMap::new();
        if pending.iter().any(|b| by_statics(b)) {
            // Only `position: fixed` looks past a nearer positioned box.
            let fixed = pending.iter().any(|b| b.style.position == Position::Fixed);
            collect_statics(frag, (0.0, 0.0), 0, fixed, &mut statics);
        }
        for b in pending {
            let at = statics.get(&b.order).copied();
            let cb = match self.grid_areas.remove(&b.order) {
                Some([t, r, bo, l]) => {
                    let (x, y) = (l.unwrap_or(cb.x), t.unwrap_or(cb.y));
                    Rect::new(x, y, (r.unwrap_or(cb.right()) - x).max(0.0), (bo.unwrap_or(cb.bottom()) - y).max(0.0))
                }
                None => cb,
            };
            let f = self.absolute(b, cb, at);
            frag.inside().children.push(f);
        }
    }

    /// Lays out an absolutely positioned box inside `cb` (its containing block's padding
    /// box, in the owner's border-box coordinates).
    fn absolute(&mut self, b: &'t LayoutBox, cb: Rect, at: Option<StaticPosition>) -> Fragment {
        let s = &*b.style;
        let mg = margins(s, cb.w);
        let l = s.inset.left.lp().map(|v| v.resolve(cb.w));
        let r = s.inset.right.lp().map(|v| v.resolve(cb.w));
        let t = definite(s.inset.top, Some(cb.h));
        let bo = definite(s.inset.bottom, Some(cb.h));
        let between = match (t, bo) {
            (Some(t), Some(bo)) if s.height.is_auto() => Some(cb.h - t - bo - mg.t - mg.b),
            _ => None,
        };
        // With an `aspect-ratio`, one of the two sizes makes the other.
        let has_ratio = s.width.is_auto() && ratio(b, cb.w).is_some();
        let high = match between {
            Some(h) => Some(clamp_height(s, h.max(0.0), cb.w, Some(cb.h))),
            None => definite(s.height, Some(cb.h)).map(|h| clamp_height(s, border_box_height(s, h, cb.w), cb.w, Some(cb.h))),
        };
        let wide = high.filter(|_| has_ratio && (l.is_none() || r.is_none())).and_then(|h| width_by_ratio(b, h, cb.w));
        let between = between.filter(|_| wide.is_some() || ratio(b, cb.w).is_none());
        let w = match (s.width.lp(), l, r) {
            // (There is none beside a width that is said.)
            (None, _, _) if wide.is_some() => self.clamp_width(b, wide.unwrap_or_default(), cb.w),
            (Some(w), _, _) => self.clamp_width(b, border_box_width(s, w, cb.w), cb.w),
            (None, Some(l), Some(r)) if s.width.is_auto() => self.clamp_width(b, (cb.w - l - r - mg.l - mg.r).max(0.0), cb.w),
            _ => {
                let avail = (cb.w - l.unwrap_or(0.0) - r.unwrap_or(0.0) - mg.l - mg.r).max(0.0);
                self.shrink_to_fit(b, avail, (cb.w, Some(cb.h)))
            }
        };
        let mut f = match between {
            Some(h) if takes_height(b) => {
                let h = clamp_height(s, h.max(0.0), cb.w, Some(cb.h));
                self.block_at_height(b, (cb.w, Some(cb.h)), Some(w), h)
            }
            _ => self.block(b, cb.w, Some(cb.h), &mut Bfc::default(), (0.0, 0.0), Some(w), false),
        };
        if let Some(h) = between {
            f.rect.h = f.rect.h.max(if takes_height(b) { 0.0 } else { h });
        }
        // Without offsets on an axis, the box goes where it would have been.
        let (rect, align) = at.map_or((Rect::default(), (0.0, 0.0)), |a| (a.rect, a.align));
        // `auto` margins share the room between two offsets (CSS 2.2 §10.3.7, §10.6.4).
        let auto = |a: bool, b: bool, free: f32| match (a, b) {
            (true, true) => free.max(0.0) / 2.0,
            (true, false) => free,
            _ => 0.0,
        };
        f.rect.x = match (l, r) {
            (Some(l), Some(r)) => cb.x + l + mg.l + auto(mg.auto_l, mg.auto_r, cb.w - l - r - mg.l - mg.r - f.rect.w),
            (Some(l), _) => cb.x + l + mg.l,
            (None, Some(r)) => cb.x + cb.w - r - mg.r - f.rect.w,
            _ => rect.x + (rect.w - mg.l - mg.r - f.rect.w) * align.0 + mg.l,
        };
        f.rect.y = match (t, bo) {
            (Some(t), Some(b)) => cb.y + t + mg.t + auto(mg.auto_t, mg.auto_b, cb.h - t - b - mg.t - mg.b - f.rect.h),
            (Some(t), _) => cb.y + t + mg.t,
            (None, Some(bo)) => cb.y + cb.h - bo - mg.b - f.rect.h,
            _ => rect.y + (rect.h - mg.t - mg.b - f.rect.h) * align.1 + mg.t,
        };
        f.positioned = true;
        f.absolute = true;
        // (In a transformed box they go with that.)
        f.fixed = s.position == Position::Fixed && self.abs.len() == 1;
        f.z = s.z_index.unwrap_or(0).min(i32::MAX - i32::from(u8::MAX));
        if s.top_layer > 0 {
            // In front of any `z-index`; a backdrop comes right before its dialog.
            f.z = i32::MAX - i32::from(u8::MAX - s.top_layer);
        }
        f.stacks = s.z_index.is_some() || s.position == Position::Fixed;
        f
    }

    fn marker(&mut self, b: &LayoutBox, frag: &mut Fragment, off: (f32, f32)) {
        let s = &b.style;
        // One inside is part of the text.
        if s.list_style_position == ListStylePosition::Inside {
            return;
        }
        let text = match (&b.attrs.marker, &s.list_style_type) {
            (_, ListStyleType::None) => return,
            _ if s.look.no_marker => return,
            (Some(marker), _) => marker.to_string(),
            (None, style) => CounterStyles::default().marker(1, style),
        };
        let font = FontSpec::of(s, self.m);
        let w = self.m.width(&text, &font);
        let base = self.m.baseline(&font);
        let line_base = frag.baseline.unwrap_or(off.1 + base);
        let color = s.look.marker.map_or(s.color, |c| s.resolve_color(c));
        if matches!(s.list_style_type, ListStyleType::Disc | ListStyleType::Circle | ListStyleType::Square) {
            // Browsers draw these signs themselves, by how high letters are.
            let high = self.m.extent(&FontSpec::from_style(s)).0.round();
            let rise = (high * 2.0 / 3.0).floor();
            let side = ((rise + 1.0) / 2.0).floor().max(1.0);
            let rect = Rect::new(off.0 - rise - 7.0, line_base - high + (3.0 * (high - rise) / 2.0).floor(), side, side);
            let round = [if s.list_style_type == ListStyleType::Square { 0.0 } else { side / 2.0 }; 4];
            frag.inside().items.push(if s.list_style_type == ListStyleType::Circle {
                Item::Border { rect, paint: BorderPaint::plain(1.0, color, round) }
            } else {
                Item::Rect { rect, color, radius: round }
            });
            return;
        }
        frag.inside().items.push(Item::Text {
            x: off.0 - w - font.size * 0.5,
            y: line_base - base,
            width: w,
            text,
            font,
            color,
            baseline: base,
            deco: Deco::NONE,
            look: None,
            link: Hit { link: None, node: b.node },
            source: None,
            before: Join::Break,
        });
    }

    // ---- inline layout -----------------------------------------------------------------

    fn pieces(&mut self, b: &'t LayoutBox, items: &'t [InlineItem]) -> Arc<Vec<Piece>> {
        if let Some(p) = &self.memos[b.order as usize].pieces {
            return p.clone();
        }
        let mut out = Vec::new();
        let mut last_space = true; // drop leading collapsible spaces
        let mut deco: Vec<Deco> = vec![Deco::of(&b.style)];
        let mut cap_start = true;
        for (idx, it) in items.iter().enumerate() {
            match it {
                InlineItem::Text { text, style, link, node } => {
                    let font = FontSpec::of(style, self.m);
                    let d =
                        deco.iter().fold(Deco::NONE, |all, d| if d.lines != 0 { Deco { lines: all.lines | d.lines, ..*d } } else { all });
                    let raw = text;
                    let text = transform(raw, style.text_transform, &mut cap_start);
                    let of_chars = if style.text_transform == TextTransform::None { None } else { chars_after_transform(raw, &text) };
                    // Characters so far, and which of the node's one is.
                    let mut at = 0u32;
                    let of = |at: u32| node.map(|n| (n, of_chars.as_ref().map_or(at, |v| v.get(at as usize).copied().unwrap_or(at))));
                    let space_w = self.m.width(" ", &font) + style.word_spacing;
                    let preserve = matches!(style.white_space, WhiteSpace::Pre | WhiteSpace::PreWrap | WhiteSpace::BreakSpaces);
                    let breakable = !matches!(style.white_space, WhiteSpace::Pre | WhiteSpace::Nowrap);
                    let newline_breaks = preserve || style.white_space == WhiteSpace::PreLine;
                    for (li, line) in text.split('\n').enumerate() {
                        if li > 0 {
                            if newline_breaks {
                                out.push(Piece::Break);
                                last_space = !preserve;
                            } else if !last_space {
                                out.push(Piece::Space { w: space_w, style: style.clone(), link: *link, breakable, deco: d, of: of(at) });
                                last_space = true;
                            }
                            at += 1;
                        }
                        if preserve {
                            // Keep every space; tabs become 8 spaces.
                            let mut word = String::new();
                            let mut start = at;
                            for ch in line.chars() {
                                if ch == ' ' || ch == '\t' {
                                    for (text, from) in parts_of(&word, start, of_chars.as_deref()) {
                                        let (style, w) = (style.clone(), self.m.width(text, &font));
                                        out.push(Piece::Word { text: text.into(), w, style, link: *link, deco: d, of: of(from) });
                                    }
                                    word.clear();
                                    for _ in 0..if ch == '\t' { 8 } else { 1 } {
                                        let style = style.clone();
                                        out.push(Piece::Space { w: space_w, style, link: *link, breakable, deco: d, of: of(at) });
                                    }
                                    start = at + 1;
                                } else {
                                    word.push(ch);
                                }
                                at += 1;
                            }
                            for (text, from) in parts_of(&word, start, of_chars.as_deref()) {
                                let (style, w) = (style.clone(), self.m.width(text, &font));
                                out.push(Piece::Word { text: text.into(), w, style, link: *link, deco: d, of: of(from) });
                            }
                            last_space = false;
                        } else {
                            let mut first = true;
                            for word in line.split([' ', '\t', '\r', '\x0C']) {
                                if !first && !last_space {
                                    let style = style.clone();
                                    out.push(Piece::Space { w: space_w, style, link: *link, breakable, deco: d, of: of(at) });
                                    last_space = true;
                                }
                                at += u32::from(!first);
                                first = false;
                                let length = word.chars().count() as u32;
                                if !word.is_empty() && style.word_break_all && breakable {
                                    for (ci, ch) in word.chars().enumerate() {
                                        if ci > 0 {
                                            out.push(Piece::Soft { hyphen: false });
                                        }
                                        let text = ch.to_string();
                                        let w = self.m.width(&text, &font);
                                        let of = of(at + ci as u32);
                                        out.push(Piece::Word { text, w, style: style.clone(), link: *link, deco: d, of });
                                    }
                                    last_space = false;
                                } else if !word.is_empty() {
                                    for (word, at, soft) in lines::divide(word, at, breakable) {
                                        if let Some(hyphen) = soft {
                                            out.push(Piece::Soft { hyphen });
                                        }
                                        for (text, from) in parts_of(word, at, of_chars.as_deref()) {
                                            let (style, w) = (style.clone(), self.m.width(text, &font));
                                            out.push(Piece::Word { text: text.into(), w, style, link: *link, deco: d, of: of(from) });
                                        }
                                    }
                                    last_space = false;
                                }
                                at += length;
                            }
                        }
                    }
                }
                InlineItem::Start { style, .. } => {
                    let cbw = 0.0;
                    let w = margins(style, cbw).l + style.border_width.left + style.padding.left.px;
                    deco.push(Deco::of(style));
                    out.push(Piece::Start { style: style.clone(), w });
                    if w > 0.0 {
                        last_space = false;
                    }
                }
                InlineItem::End { style, .. } => {
                    deco.pop();
                    let w = margins(style, 0.0).r + style.border_width.right + style.padding.right.px;
                    out.push(Piece::End { style: style.clone(), w });
                    if w > 0.0 {
                        last_space = false;
                    }
                }
                InlineItem::Atomic { lbox, .. } if lbox.is_out_of_flow() => out.push(Piece::Out { idx }),
                InlineItem::Atomic { .. } => {
                    out.push(Piece::Atomic { idx });
                    last_space = false;
                }
                InlineItem::Break { .. } => {
                    out.push(Piece::Break);
                    last_space = true;
                }
            }
        }
        let out = Arc::new(out);
        self.memos[b.order as usize].pieces = Some(out.clone());
        out
    }

    fn is_button(b: &LayoutBox) -> bool {
        b.attrs.button
    }

    /// Shortens a line until an ellipsis fits after it within `avail` (at least one
    /// character stays), and puts one there. Returns the line's width.
    fn end_in_ellipsis(&mut self, b: &LayoutBox, pieces: &mut Vec<Piece>, line: &mut Vec<(usize, f32)>, avail: f32) -> f32 {
        let font = FontSpec::of(&b.style, self.m);
        let dots = self.m.width("…", &font);
        let room = (avail - dots).max(0.0);
        let mut w = 0.0;
        let mut kept = Vec::new();
        // The ends (and starts) of spans past the cut stay, so that spans still balance.
        let mut edges = Vec::new();
        let mut full = false;
        for &(pi, pw) in line.iter() {
            let edge = matches!(pieces[pi], Piece::Start { .. } | Piece::End { .. });
            if full || w + pw > room + 0.01 {
                if edge {
                    edges.push((pi, 0.0));
                } else if !full && let Piece::Word { text, style, link, deco, of, .. } = &pieces[pi] {
                    let (style, link, deco, of) = (style.clone(), *link, *deco, *of);
                    let word = FontSpec::of(&style, self.m);
                    let mut head = text.clone();
                    let mut hw = pw;
                    while hw > room - w && head.pop().is_some() && !(head.chars().count() <= 1 && kept.is_empty()) {
                        hw = self.m.width(&head, &word);
                    }
                    if !head.is_empty() {
                        kept.push((pieces.len(), hw));
                        pieces.push(Piece::Word { text: head, w: hw, style, link, deco, of });
                        w += hw;
                    }
                }
                full |= !edge;
            } else {
                kept.push((pi, pw));
                w += pw;
            }
        }
        while let Some(&(pi, pw)) = kept.last()
            && matches!(pieces[pi], Piece::Space { .. })
        {
            kept.pop();
            w -= pw;
        }
        kept.push((pieces.len(), dots));
        let link = Hit { link: b.link, node: b.node };
        pieces.push(Piece::Word { text: "…".into(), w: dots, style: b.style.clone(), link, deco: Deco::NONE, of: None });
        kept.append(&mut edges);
        *line = kept;
        w + dots
    }

    /// Leaves a box out of flow, whose place in a line is `at`, to its containing block.
    fn mark(&mut self, child: &'t LayoutBox, at: (f32, f32), around: &mut [Around<'t>], frag: &mut Fragment) {
        let at = StaticPosition { of: child.order, rect: Rect::new(at.0, at.1, 0.0, 0.0), align: (0.0, 0.0) };
        match around.last_mut() {
            Some(a) if child.style.position == Position::Absolute => {
                a.pending.push(child);
                frag.statics.push(at);
            }
            _ => self.defer_absolute(child, at, frag),
        }
    }

    /// The edge of an inline element's padding box at `x`: a rectangle without width.
    fn span_edge(&mut self, s: &Arc<ComputedStyle>, x: f32, baseline: f32, lift: Lift, off: (f32, f32)) -> Rect {
        let (above, below) = self.m.extent(&FontSpec::from_style(s));
        let (top, bottom) = (s.padding.top.px, s.padding.bottom.px);
        Rect::new(off.0 + x + lift.by.0, off.1 + baseline - lift.up - above - top + lift.by.1, 0.0, above + below + top + bottom)
    }

    /// Lays out an inline formatting context. Returns (height, first baseline).
    #[allow(clippy::too_many_arguments)]
    fn inline(
        &mut self,
        b: &'t LayoutBox,
        items: &'t [InlineItem],
        content_w: f32,
        content_h: Option<f32>,
        bfc: &mut Bfc,
        origin: (f32, f32),
        off: (f32, f32),
        frag: &mut Fragment,
    ) -> (f32, Option<f32>) {
        let s = &*b.style;
        let shared = self.pieces(b, items);
        // Copied only if `overflow-wrap` has to split a word.
        let mut pieces: std::borrow::Cow<'_, [Piece]> = std::borrow::Cow::Borrowed(&shared[..]);
        let strut = FontSpec::of(s, self.m);
        let strut_a = self.m.baseline(&strut);
        let strut_d = strut.line_height - strut_a;
        let indent = s.text_indent.resolve(content_w);
        let wraps = !matches!(s.white_space, WhiteSpace::Nowrap | WhiteSpace::Pre);

        // Atomic inlines are laid out once, on first use.
        let mut atomics: HashMap<usize, (Fragment, Margins)> = HashMap::new();
        let mut y = 0.0f32;
        let mut first_baseline = None;
        let mut i = 0;
        let mut n = pieces.len();
        let mut first_line = true;
        let mut bgs: Vec<Item> = Vec::new();
        // Outlines of inline elements (focus rings) go over the text.
        let mut rings: Vec<Item> = Vec::new();
        let mut texts: Vec<Item> = Vec::new();
        // What the next run of text comes after.
        let mut before = Join::Break;
        // Inline spans open across line boundaries, and where they put their text.
        let mut open_spans: Vec<(Arc<ComputedStyle>, Lift)> = Vec::new();
        let balanced = if s.text_balance && wraps { balanced(&pieces, content_w - indent) } else { None };

        // What is out of flow in the lines: which of it has been met, and the elements around.
        let has_marks = pieces.iter().any(|p| matches!(p, Piece::Out { .. }));
        let mut marked: Vec<usize> = Vec::new();
        let mut around: Vec<Around<'t>> = Vec::new();
        // An overflowing line of a clipping box ends in an ellipsis.
        let ellipsis = s.text_ellipsis && (b.node.is_none() || s.overflow_x != Overflow::Visible);
        'lines: while i < n {
            // Skip collapsible spaces at the start of a line.
            while i < n && matches!(&pieces[i], Piece::Space { style, .. } if !keeps_spaces(style)) {
                i += 1;
                before = before.and(Join::Space);
            }
            if i >= n || self.runs_late() {
                break;
            }
            if let Some(c) = &mut self.clamp
                && c.left == 0
            {
                c.skipped |= pieces[i..n].iter().any(|p| matches!(p, Piece::Word { .. } | Piece::Atomic { .. }));
                break;
            }
            let (lx0, space) = bfc.line_space(origin.1 + y, strut.line_height, origin.0, content_w);
            let line_indent = if first_line { indent } else { 0.0 };
            let avail = (space - line_indent).max(0.0);
            let mut line: Vec<(usize, f32)> = Vec::new();
            let mut w = 0.0f32;
            let mut last_break: Option<usize> = None;
            let mut forced = false;
            // Whether there is more on it than marks of what is out of flow.
            let mut begun = false;
            while i < n {
                let pw = match &pieces[i] {
                    Piece::Break => {
                        i += 1;
                        forced = true;
                        break;
                    }
                    Piece::Word { w, .. } | Piece::Space { w, .. } | Piece::Start { w, .. } | Piece::End { w, .. } => *w,
                    Piece::Soft { .. } => 0.0,
                    Piece::Out { .. } => {
                        line.push((i, 0.0));
                        i += 1;
                        continue;
                    }
                    Piece::Atomic { idx, .. } => {
                        let idx = *idx;
                        atomics.entry(idx).or_insert_with(|| {
                            let ab = atomic_box(items, idx);
                            let mg = margins(&ab.style, content_w);
                            let aw = self.shrink_to_fit(ab, (content_w - mg.l - mg.r).max(0.0), (content_w, content_h));
                            let aw = if matches!(ab.kind, BoxKind::Replaced(_)) && ab.style.width.is_auto() { None } else { Some(aw) };
                            // The block container is the containing block: percentages resolve against it.
                            let f = self.block(ab, content_w, content_h, &mut Bfc::default(), (0.0, 0.0), aw, false);
                            (f, mg)
                        });
                        let (f, mg) = &atomics[&idx];
                        f.rect.w + mg.l + mg.r
                    }
                };
                // What doesn't fit beside floats, not even alone, goes below them.
                if space < content_w
                    && w + pw > avail + 0.01
                    && last_break.is_none()
                    && !matches!(pieces[i], Piece::Space { .. })
                    && let Some(end) = bfc.next_end(origin.1 + y, strut.line_height)
                    && end - origin.1 > y
                {
                    y = end - origin.1;
                    i = line.first().map_or(i, |l| l.0);
                    continue 'lines;
                }
                // `overflow-wrap`: a word too long for a line of its own is split where it
                // stops fitting.
                if !begun
                    && wraps
                    && pw > avail + 0.01
                    && let Piece::Word { text, style, link, deco, of, .. } = &pieces[i]
                    && style.overflow_wrap
                    && text.chars().count() > 1
                {
                    let (text, style, link, deco, of) = (text.clone(), style.clone(), *link, *deco, *of);
                    let later = |chars: usize| of.map(|(node, at)| (node, at + chars as u32));
                    let font = FontSpec::of(&style, self.m);
                    let bounds: Vec<usize> = text.char_indices().map(|(b, _)| b).skip(1).collect();
                    // Every line measures what is left of the word: a huge one goes in parts.
                    if bounds.len() > LONG_WORD {
                        let mut parts = Vec::new();
                        let mut from = 0;
                        let mut chars = 0;
                        for to in bounds.into_iter().skip(LONG_WORD - 1).step_by(LONG_WORD).chain([text.len()]) {
                            let part = text[from..to].to_string();
                            let w = self.m.width(&part, &font);
                            let count = part.chars().count();
                            parts.push(Piece::Word { text: part, w, style: style.clone(), link, deco, of: later(chars) });
                            chars += count;
                            parts.push(Piece::Soft { hyphen: false });
                            from = to;
                        }
                        parts.pop();
                        n += parts.len() - 1;
                        pieces.to_mut().splice(i..=i, parts);
                        continue;
                    }
                    // The longest prefix that fits (at least one character).
                    let (mut lo, mut hi) = (0usize, bounds.len() - 1);
                    while lo < hi {
                        let mid = (lo + hi).div_ceil(2);
                        if self.m.width(&text[..bounds[mid]], &font) <= avail { lo = mid } else { hi = mid - 1 }
                    }
                    let cut = bounds[lo];
                    let (head, tail) = (text[..cut].to_string(), text[cut..].to_string());
                    let (hw, tw) = (self.m.width(&head, &font), self.m.width(&tail, &font));
                    let v = pieces.to_mut();
                    v[i] = Piece::Word { text: head, w: hw, style: style.clone(), link, deco, of };
                    v.insert(i + 1, Piece::Soft { hyphen: false });
                    v.insert(i + 2, Piece::Word { text: tail, w: tw, style, link, deco, of: later(lo + 1) });
                    n += 2;
                    continue;
                }
                let is_space = matches!(pieces[i], Piece::Space { .. });
                // Atomic inlines are soft wrap opportunities on both sides (UAX #14 class ID).
                let is_atomic = matches!(pieces[i], Piece::Atomic { .. });
                if is_atomic && wraps && begun {
                    // (The margin and padding of elements that begin before it stay with it.)
                    let starts = line.iter().rev().take_while(|(p, _)| matches!(pieces[*p], Piece::Start { .. })).count();
                    if starts < line.len() {
                        last_break = Some(line.len() - starts);
                    }
                }
                if w + pw > balanced.unwrap_or(avail).min(avail) + 0.01
                    && begun
                    && !is_space
                    && let Some(bp) = last_break
                {
                    if bp < line.len() {
                        i = line[bp].0;
                        line.truncate(bp);
                    }
                    break;
                }
                line.push((i, pw));
                begun = true;
                w += pw;
                if let Piece::Space { breakable: true, .. } = pieces[i] {
                    last_break = Some(line.len());
                }
                if matches!(pieces[i], Piece::Soft { .. }) && wraps {
                    last_break = Some(line.len());
                }
                if is_atomic && wraps {
                    last_break = Some(line.len());
                }
                i += 1;
            }
            // A word that was divided at a soft hyphen shows one.
            if !forced
                && i < n
                && let Some(&(pi, _)) = line.last()
                && matches!(pieces[pi], Piece::Soft { hyphen: true })
                && let Some(Piece::Word { style, link, deco, .. }) =
                    line.iter().rev().map(|&(p, _)| &pieces[p]).find(|p| matches!(p, Piece::Word { .. }))
            {
                let (style, link, deco) = (style.clone(), *link, *deco);
                let font = FontSpec::of(&style, self.m);
                let hw = self.m.width("-", &font);
                line.push((pieces.len(), hw));
                w += hw;
                pieces.to_mut().push(Piece::Word { text: "-".into(), w: hw, style, link, deco, of: None });
            }
            // Trailing collapsible spaces don't count.
            let mut after = if forced { Join::Break } else { Join::Nothing };
            for at in (0..line.len()).rev() {
                match &pieces[line[at].0] {
                    Piece::Space { style, .. } if !keeps_spaces(style) => {
                        w -= line.remove(at).1;
                        after = after.and(Join::Space);
                    }
                    Piece::Out { .. } => {}
                    _ => break,
                }
            }
            let cut = match &mut self.clamp {
                Some(c) => {
                    c.left -= 1;
                    c.more |= c.left == 0 && pieces[i..n].iter().any(|p| matches!(p, Piece::Word { .. } | Piece::Atomic { .. }));
                    c.left == 0 && c.more
                }
                None => false,
            };
            if cut || ellipsis && w > avail + 0.5 {
                w = self.end_in_ellipsis(b, pieces.to_mut(), &mut line, avail);
            }
            if line.iter().all(|(pi, _)| matches!(pieces[*pi], Piece::Out { .. })) {
                for (pi, _) in line {
                    let Piece::Out { idx } = pieces[pi] else { continue };
                    let child = atomic_box(items, idx);
                    let x = if child.style.from_line { lx0 + line_indent + avail * line_share(s.text_align) } else { 0.0 };
                    marked.push(idx);
                    self.mark(child, (off.0 + x, off.1 + y), &mut around, frag);
                }
                if forced {
                    y += strut.line_height;
                }
                before = before.and(after);
                first_line = false;
                continue;
            }

            // Vertical metrics, and how far each piece is above the baseline of the block.
            let (mut max_a, mut max_d) = (strut_a, strut_d);
            let mut lifts: Vec<Lift> = Vec::with_capacity(line.len());
            let mut spans = open_spans.clone();
            // Those that go to the top or the bottom of the line, whatever it is.
            let mut to_edges: Vec<(usize, f32, bool)> = Vec::new();
            // The style of the text before and its place: words of one say nothing new.
            let mut met: Option<(&Arc<ComputedStyle>, f32)> = None;
            for &(pi, _) in &line {
                let (around, at) = spans.last().map_or((s, Lift::NONE), |(s, l)| (&**s, *l));
                let mut lift = at;
                match &pieces[pi] {
                    Piece::Word { style, .. } | Piece::Space { style, .. }
                        if met.is_some_and(|(s, up)| Arc::ptr_eq(s, style) && up == at.up) => {}
                    Piece::Word { style, .. } | Piece::Space { style, .. } => {
                        met = Some((style, at.up));
                        let f = FontSpec::of(style, self.m);
                        let a = self.m.baseline(&f);
                        max_a = max_a.max(a + at.up);
                        max_d = max_d.max(f.line_height - a - at.up);
                    }
                    Piece::Start { style, .. } => {
                        let f = FontSpec::of(style, self.m);
                        let a = self.m.baseline(&f);
                        lift = at.of_span(style, content_w, content_h);
                        lift.up += self.lift(style, around, (a, f.line_height - a), f.line_height);
                        max_a = max_a.max(a + lift.up);
                        max_d = max_d.max(f.line_height - a - lift.up);
                        spans.push((style.clone(), lift));
                    }
                    Piece::End { style, .. } => {
                        if let Some(pos) = spans.iter().rposition(|(s, _)| Arc::ptr_eq(s, style)) {
                            spans.remove(pos);
                        }
                    }
                    Piece::Atomic { idx, .. } => {
                        let (f, mg) = &atomics[idx];
                        let h = f.rect.h + mg.t + mg.b;
                        let ab = atomic_box(items, *idx);
                        let a = match f.baseline {
                            // (Only of blocks that cut off what is in them it is the bottom.)
                            Some(bl) if f.clip.is_none() || matches!(ab.kind, BoxKind::Flex) => mg.t + bl,
                            _ => h,
                        };
                        match ab.style.vertical_align {
                            VerticalAlign::Top => to_edges.push((lifts.len(), h, true)),
                            VerticalAlign::Bottom => to_edges.push((lifts.len(), h, false)),
                            _ => {
                                let lh = if matches!(ab.style.vertical_align, VerticalAlign::Raised(l) if l.percent != 0.0) {
                                    FontSpec::of(&ab.style, self.m).line_height
                                } else {
                                    0.0
                                };
                                lift.up += a + self.lift(&ab.style, around, (a, h - a), lh);
                                max_a = max_a.max(lift.up);
                                max_d = max_d.max(h - lift.up);
                            }
                        }
                    }
                    Piece::Break | Piece::Soft { .. } | Piece::Out { .. } => {}
                }
                lifts.push(lift);
            }
            for &(_, h, top) in &to_edges {
                let more = (h - max_a - max_d).max(0.0);
                if top { max_d += more } else { max_a += more }
            }
            for (at, h, top) in to_edges {
                lifts[at].up = if top { max_a } else { h - max_d };
            }
            let line_h = max_a + max_d;
            let baseline = y + max_a;
            if first_baseline.is_none() {
                first_baseline = Some(off.1 + baseline);
            }

            let align = ((avail - w) * line_share(s.text_align)).max(0.0);
            // `justify`: every line but the last (and those ending in a forced break) gets
            // the free space spread over its breakable spaces.
            let justify_extra = if s.text_align == TextAlign::Justify && !forced && i < n && wraps {
                let spaces = line.iter().filter(|(pi, _)| matches!(pieces[*pi], Piece::Space { breakable: true, .. })).count();
                if spaces > 0 { ((avail - w) / spaces as f32).max(0.0) } else { 0.0 }
            } else {
                0.0
            };
            let mut x = lx0 + line_indent + align;

            // Spans continuing from the previous line start at the line's left edge.
            let mut span_starts: Vec<(Arc<ComputedStyle>, f32, Lift, bool)> =
                open_spans.iter().map(|(s, l)| (s.clone(), x, *l, false)).collect();
            // Merge words/spaces of the same style and link into one text item.
            let mut run: Run = None;
            let flush = |run: &mut Run, texts: &mut Vec<Item>, m: &mut dyn TextMeasurer, next: &mut Join| {
                if let Some(Running { text, x: rx, w: rw, style, link, deco, of, jumps, before, lift, .. }) = run.take() {
                    if style.visibility != Visibility::Visible {
                        *next = before.and(Join::Space);
                        return;
                    }
                    let font = FontSpec::of(&style, m);
                    let a = m.baseline(&font);
                    let shown = text.trim_end();
                    *next = if shown.is_empty() { before } else { Join::Nothing };
                    if shown.len() < text.len() {
                        *next = next.and(Join::Space);
                    }
                    let text = shown.to_string();
                    if text.is_empty() {
                        return;
                    }
                    texts.push(Item::Text {
                        x: off.0 + rx + lift.by.0,
                        y: off.1 + baseline - a - lift.up + lift.by.1,
                        width: rw,
                        text,
                        font,
                        color: lift.fade(style.text_color()),
                        baseline: a,
                        deco: Deco { color: lift.fade(deco.color), ..deco },
                        look: TextPaint::of(&style, lift.opacity),
                        link,
                        source: of.map(|(node, at)| Source::new(node, at, jumps)),
                        before,
                    });
                }
            };
            let begin = |x: f32, style: &Arc<ComputedStyle>, link: &Hit, deco: &Deco, of: &Of, before: Join, lift: Lift| Running {
                text: String::new(),
                chars: 0,
                x,
                w: 0.0,
                style: style.clone(),
                link: *link,
                deco: *deco,
                of: *of,
                jumps: Vec::new(),
                before,
                lift,
            };
            let mut begun = false;
            for (&(pi, pw), &lift) in line.iter().zip(&lifts) {
                match &pieces[pi] {
                    Piece::Out { idx } => {
                        let child = atomic_box(items, *idx);
                        // (A block would be below what is there of the line.)
                        let at = match child.style.from_line {
                            true => (x + lift.by.0, y + lift.by.1),
                            false => (0.0, if begun { y + line_h } else { y }),
                        };
                        marked.push(*idx);
                        self.mark(child, (off.0 + at.0, off.1 + at.1), &mut around, frag);
                    }
                    // Justified spaces end the run, so each word is placed on its own.
                    Piece::Space { breakable: true, .. } if justify_extra > 0.0 => {
                        flush(&mut run, &mut texts, self.m, &mut before);
                        before = before.and(Join::Space);
                        x += justify_extra;
                    }
                    p @ (Piece::Word { style, link, deco, of, .. } | Piece::Space { style, link, deco, of, .. }) => {
                        if !run.as_ref().is_some_and(|r| r.goes_on(style, link, of)) {
                            flush(&mut run, &mut texts, self.m, &mut before);
                            run = Some(begin(x, style, link, deco, of, before, lift));
                        }
                        let text = if let Piece::Word { text, .. } = p { text } else { " " };
                        run.as_mut().expect("just made").add(text, pw, *of);
                    }
                    Piece::Atomic { idx, .. } => {
                        flush(&mut run, &mut texts, self.m, &mut before);
                        before = before.and(Join::Object);
                        if let Some((mut f, mg)) = atomics.remove(idx) {
                            f.rect.x = off.0 + x + mg.l + lift.by.0;
                            f.rect.y = off.1 + baseline - lift.up + mg.t + lift.by.1;
                            f.opacity *= lift.opacity;
                            frag.inside().children.push(f);
                        }
                    }
                    Piece::Start { style, .. } => {
                        flush(&mut run, &mut texts, self.m, &mut before);
                        let start = x + margins(style, content_w).l;
                        span_starts.push((style.clone(), start, lift, true));
                        open_spans.push((style.clone(), lift));
                        if has_marks && style.position != Position::Static {
                            let edge = self.span_edge(style, start + style.border_width.left, baseline, lift, off);
                            around.push(Around { style: style.clone(), rect: edge, pending: Vec::new() });
                        }
                    }
                    Piece::End { style, .. } => {
                        flush(&mut run, &mut texts, self.m, &mut before);
                        if let Some(pos) = span_starts.iter().rposition(|(s, ..)| Arc::ptr_eq(s, style)) {
                            let (ss, sx, lift, starts) = span_starts.remove(pos);
                            let end = x + pw - margins(style, content_w).r;
                            self.span_box(&ss, (sx, end), (starts, true), baseline, lift, off, &mut bgs, &mut rings);
                            if let Some(at) = around.iter().rposition(|a| Arc::ptr_eq(&a.style, style)) {
                                let mut a = around.remove(at);
                                let edge = self.span_edge(style, end - style.border_width.right, baseline, lift, off);
                                (a.rect.w, a.rect.h) = ((edge.x - a.rect.x).max(0.0), (edge.bottom() - a.rect.y).max(0.0));
                                self.absolutes(a.pending, a.rect, frag);
                            }
                        }
                        if let Some(pos) = open_spans.iter().rposition(|(s, _)| Arc::ptr_eq(s, style)) {
                            open_spans.remove(pos);
                        }
                    }
                    Piece::Break | Piece::Soft { .. } => {}
                }
                begun |= pw > 0.0;
                x += pw;
            }
            flush(&mut run, &mut texts, self.m, &mut before);
            before = before.and(after);
            // Spans still open at the end of the line paint up to here.
            for (ss, sx, lift, starts) in span_starts {
                self.span_box(&ss, (sx, x), (starts, false), baseline, lift, off, &mut bgs, &mut rings);
            }
            y += line_h;
            if let Some(c) = &mut self.clamp
                && c.left == 0
            {
                c.end = origin.1 + y;
            }
            first_line = false;
        }
        // What is out of flow in lines that aren't shown, or in elements that don't end.
        for p in pieces.iter().filter(|_| has_marks) {
            if let Piece::Out { idx } = p
                && !marked.contains(idx)
            {
                self.defer_absolute(
                    atomic_box(items, *idx),
                    StaticPosition { of: atomic_box(items, *idx).order, rect: Rect::new(off.0, off.1 + y, 0.0, 0.0), align: (0.0, 0.0) },
                    frag,
                );
            }
        }
        for a in around {
            self.absolutes(a.pending, a.rect, frag);
        }
        // Backgrounds of inline elements go under all text.
        frag.inside().items.extend(bgs);
        frag.inside().items.extend(texts);
        frag.inside().items.extend(rings);
        (y, first_baseline)
    }

    // ---- tables ------------------------------------------------------------------------

    fn table_rows(b: &'t LayoutBox) -> (Vec<(&'t LayoutBox, Vec<&'t LayoutBox>)>, Vec<&'t LayoutBox>) {
        let mut rows: Vec<(&LayoutBox, Vec<&LayoutBox>)> = Vec::new();
        let mut captions = Vec::new();
        let mut implicit: Vec<&LayoutBox> = Vec::new();
        fn end_row<'a>(rows: &mut Vec<(&'a LayoutBox, Vec<&'a LayoutBox>)>, cells: &mut Vec<&'a LayoutBox>, table: &'a LayoutBox) {
            if !cells.is_empty() {
                rows.push((table, std::mem::take(cells)));
            }
        }
        fn collect<'a>(
            bx: &'a LayoutBox,
            rows: &mut Vec<(&'a LayoutBox, Vec<&'a LayoutBox>)>,
            captions: &mut Vec<&'a LayoutBox>,
            implicit: &mut Vec<&'a LayoutBox>,
            table: &'a LayoutBox,
        ) {
            for c in &bx.children {
                match (&c.kind, c.style.display) {
                    (BoxKind::TableRow, _) => {
                        end_row(rows, implicit, table);
                        let cells = c.children.iter().filter(|x| matches!(x.kind, BoxKind::TableCell)).collect();
                        rows.push((c, cells));
                    }
                    (BoxKind::TableCell, _) => implicit.push(c),
                    (_, Display::TableCaption) => captions.push(c),
                    (_, Display::TableRowGroup | Display::TableHeaderGroup | Display::TableFooterGroup) => {
                        // Cells on both sides of its edges don't share a row.
                        end_row(rows, implicit, table);
                        collect(c, rows, captions, implicit, table);
                        end_row(rows, implicit, table);
                    }
                    _ => {}
                }
            }
        }
        collect(b, &mut rows, &mut captions, &mut implicit, b);
        end_row(&mut rows, &mut implicit, b);
        (rows, captions)
    }

    /// Places cells on the table grid. Returns the slots and the column count.
    fn table_slots(&self, rows: &[(&'t LayoutBox, Vec<&'t LayoutBox>)]) -> (Vec<Slot<'t>>, usize) {
        let spans: Vec<Vec<_>> = rows.iter().map(|(_, c)| c.iter().map(|c| (c.attrs.colspan, c.attrs.rowspan)).collect()).collect();
        let (places, ncols) = crate::collapse::places(&spans);
        let cells = rows.iter().flat_map(|(_, cells)| cells.iter().copied());
        let slot = |(cell, p): (_, crate::collapse::Place)| Slot { cell, row: p.row, col: p.col, colspan: p.cols, rowspan: p.rows };
        (cells.zip(places).map(slot).collect(), ncols)
    }

    /// Column min/max widths (border-box, without spacing), and what they are told to be.
    fn table_columns(&mut self, slots: &[Slot<'t>], ncols: usize) -> (Vec<f32>, Vec<f32>, Vec<Told>) {
        let mut mins = vec![0.0f32; ncols];
        let mut maxs = vec![0.0f32; ncols];
        let mut told = vec![Told::Nothing; ncols];
        let mut spanning = Vec::new();
        for sl in slots {
            let c = sl.cell;
            let (mut mn, mut mx) = self.intrinsic(c);
            let mut says = Told::Nothing;
            if let Some(w) = c.style.width.lp() {
                says = if w.percent > 0.0 { Told::Share((w.percent / 100.0).min(1.0)) } else { Told::Width };
                if w.percent == 0.0 {
                    // It is never narrower than its longest word, whatever it says.
                    mn = self.content_intrinsic(c).0;
                    mn = self.clamp_intrinsic_width(c, mn);
                    mx = border_box_width(&c.style, w, 0.0).max(mn);
                }
            }
            if sl.colspan == 1 {
                told[sl.col] = told[sl.col].with(says);
                mins[sl.col] = mins[sl.col].max(mn);
                maxs[sl.col] = maxs[sl.col].max(mx);
            } else {
                spanning.push((sl.col, sl.colspan, mn, mx));
            }
        }
        for (col, span, mn, mx) in spanning {
            let end = (col + span).min(ncols);
            let cur_min: f32 = mins[col..end].iter().sum();
            let cur_max: f32 = maxs[col..end].iter().sum();
            let k = (end - col).max(1) as f32;
            if mn > cur_min {
                for m in &mut mins[col..end] {
                    *m += (mn - cur_min) / k;
                }
            }
            if mx > cur_max {
                for m in &mut maxs[col..end] {
                    *m += (mx - cur_max) / k;
                }
            }
        }
        for i in 0..ncols {
            maxs[i] = maxs[i].max(mins[i]);
        }
        // All shares together are no more than everything.
        let mut left = 1.0;
        for t in &mut told {
            if let Told::Share(p) = t {
                *p = p.min(left);
                left -= *p;
            }
        }
        (mins, maxs, told)
    }

    /// How wide columns want to be together: wide enough for each share to hold its column.
    fn columns_wish(maxs: &[f32], told: &[Told]) -> f32 {
        let (mut wish, mut rest, mut shares) = (maxs.iter().sum::<f32>(), 0.0, 0.0);
        for (max, t) in maxs.iter().zip(told) {
            match t {
                Told::Share(p) => {
                    shares += p;
                    wish = wish.max(max / p.max(0.001));
                }
                _ => rest += max,
            }
        }
        if rest > 0.0 && shares > 0.0 { wish.max(rest / (1.0 - shares).max(0.001)) } else { wish }.min(MAX_WISH)
    }

    /// Shares `target` px among columns (CSS Tables 3 §4.5.2): each gets what it needs at
    /// least, then shares get what they say, then those told a width have it, then the others
    /// what they want; what is left goes to those told nothing.
    fn sized_columns(mins: &[f32], maxs: &[f32], told: &[Told], target: f32) -> Vec<f32> {
        let guess = |k: usize| -> Vec<f32> {
            let of = |i: usize| match told[i] {
                Told::Share(p) if k >= 1 => (p * target).max(mins[i]),
                Told::Width if k >= 2 => maxs[i],
                Told::Nothing if k >= 3 => maxs[i],
                _ => mins[i],
            };
            (0..mins.len()).map(of).collect()
        };
        let sum = |v: &[f32]| v.iter().sum::<f32>();
        let mut low = guess(0);
        if sum(&low) >= target {
            return low;
        }
        for k in 1..=3 {
            let high = guess(k);
            let (a, b) = (sum(&low), sum(&high));
            if b >= target {
                let part = (target - a) / (b - a).max(0.001);
                return low.iter().zip(&high).map(|(l, h)| l + (h - l) * part).collect();
            }
            low = high;
        }
        let free = target - sum(&low);
        for kind in [Told::Nothing, Told::Width, Told::Share(0.0)] {
            let takes: Vec<f32> = (0..low.len())
                .map(|i| if std::mem::discriminant(&told[i]) == std::mem::discriminant(&kind) { maxs[i] } else { 0.0 })
                .collect();
            let all = sum(&takes);
            if all > 0.0 {
                return low.iter().zip(&takes).map(|(l, t)| l + free * t / all).collect();
            }
        }
        // Nothing in any of them.
        low.iter().map(|l| l + free / mins.len() as f32).collect()
    }

    /// The widths of `table-layout: fixed` columns in `target` px: from the `<col>`s, then
    /// the cells of the first row; the others share what is left (CSS 2.2 §17.5.2.1).
    fn fixed_columns(&self, b: &'t LayoutBox, slots: &[Slot<'t>], ncols: usize, target: f32) -> Vec<f32> {
        fn cols<'a>(b: &'a LayoutBox, out: &mut Vec<&'a LayoutBox>) {
            for c in &b.children {
                match c.style.display {
                    Display::TableColumn => out.push(c),
                    Display::TableColumnGroup => cols(c, out),
                    _ => {}
                }
            }
        }
        let mut widths: Vec<Option<f32>> = vec![None; ncols];
        let mut columns = Vec::new();
        cols(b, &mut columns);
        let mut at = 0;
        for c in columns {
            let end = (at + c.attrs.span).min(ncols);
            widths[at..end].fill(c.style.width.lp().map(|w| w.resolve(target)));
            at = end;
        }
        for sl in slots.iter().filter(|sl| sl.row == 0) {
            let s = &*sl.cell.style;
            let end = (sl.col + sl.colspan).min(ncols);
            if let Some(w) = s.width.lp().filter(|_| widths[sl.col..end].iter().all(|w| w.is_none())) {
                // A percentage is a share of the table, padding included.
                let w = if w.percent != 0.0 { w.resolve(target) } else { border_box_width(s, w, target) };
                widths[sl.col..end].fill(Some(w / (end - sl.col) as f32));
            }
        }
        let used: f32 = widths.iter().flatten().sum();
        let free = (target - used).max(0.0);
        let autos = widths.iter().filter(|w| w.is_none()).count();
        widths
            .into_iter()
            .map(|w| match w {
                Some(w) if autos == 0 && used > 0.0 => w + free * w / used,
                Some(w) => w,
                None => free / autos as f32,
            })
            .collect()
    }

    /// Table layout. Returns (content width, content height).
    fn table(&mut self, b: &'t LayoutBox, cb_w: f32, avail_w: f32, width_fixed: bool, off: (f32, f32), frag: &mut Fragment) -> (f32, f32) {
        let s = &*b.style;
        let (rows, captions) = Self::table_rows(b);
        // Collapsed borders: no spacing. (Whose they are is known already.)
        let collapse = s.border_collapse;
        let spacing = if collapse { 0.0 } else { s.border_spacing };
        let (slots, ncols) = self.table_slots(&rows);
        let (mins, maxs, told) = self.table_columns(&slots, ncols);
        let spacing_total = spacing * (ncols as f32 + 1.0);
        let bdpd = border(s).h() + padding(s, cb_w).h();
        let avail = if width_fixed { avail_w } else { (cb_w - bdpd - margins(s, cb_w).l - margins(s, cb_w).r).max(0.0) };
        let target = (avail - spacing_total).max(0.0);
        let mut cols: Vec<f32> = if ncols == 0 {
            Vec::new()
        } else if s.table_layout_fixed && s.width.lp().is_some() {
            self.fixed_columns(b, &slots, ncols, target)
        } else {
            let wish = if width_fixed { target } else { target.min(Self::columns_wish(&maxs, &told)) };
            Self::sized_columns(&mins, &maxs, &told, wish)
        };
        let mut table_w = cols.iter().sum::<f32>() + if ncols > 0 { spacing_total } else { 0.0 };
        let caption_w = self.captions_width(&captions) - bdpd;
        if !width_fixed && table_w < caption_w {
            for c in &mut cols {
                *c += (caption_w - table_w) / ncols as f32;
            }
            table_w = caption_w;
        }
        let content_w = if width_fixed { avail_w.max(table_w) } else { table_w };

        let mut y = 0.0f32;
        // Captions are as wide as the table with its border.
        let caption = |me: &mut Self, frag: &mut Fragment, cap: &'t LayoutBox, y: &mut f32| {
            let w = content_w + bdpd;
            let mut f = me.block(cap, w, None, &mut Bfc::default(), (0.0, 0.0), Some(w), false);
            f.rect.x = 0.0;
            f.rect.y = off.1 + *y;
            *y += f.rect.h;
            frag.inside().children.push(f);
        };
        let (below, above): (Vec<&LayoutBox>, Vec<&LayoutBox>) = captions.iter().partition(|c| c.style.caption_bottom);
        for cap in above {
            caption(self, frag, cap, &mut y);
        }
        y += if ncols > 0 { spacing } else { 0.0 };
        let mut col_x = Vec::with_capacity(ncols + 1);
        let mut cx = spacing;
        for c in &cols {
            col_x.push(cx);
            cx += c + spacing;
        }
        col_x.push(cx);

        // Cells at their column widths.
        let mut cell_frags: Vec<Fragment> = Vec::with_capacity(slots.len());
        for sl in &slots {
            let end = (sl.col + sl.colspan).min(ncols);
            let w = cols[sl.col..end].iter().sum::<f32>() + spacing * (end - sl.col).saturating_sub(1) as f32;
            let mut f = self.block(sl.cell, content_w, None, &mut Bfc::default(), (0.0, 0.0), Some(w), false);
            if let Some(h) = definite(sl.cell.style.height, None) {
                f.rect.h = f.rect.h.max(border_box_height(&sl.cell.style, h, content_w));
            }
            cell_frags.push(f);
        }
        // Row heights: single-row cells first, then spanning cells extend their last row.
        let mut row_h: Vec<f32> = rows.iter().map(|(row, _)| definite(row.style.height, None).unwrap_or(0.0)).collect();
        for (sl, f) in slots.iter().zip(&cell_frags) {
            if sl.rowspan == 1 {
                row_h[sl.row] = row_h[sl.row].max(f.rect.h);
            }
        }
        for (sl, f) in slots.iter().zip(&cell_frags) {
            if sl.rowspan > 1 {
                let rows_end = sl.row + sl.rowspan;
                let have: f32 = row_h[sl.row..rows_end].iter().sum::<f32>() + spacing * (sl.rowspan - 1) as f32;
                if f.rect.h > have {
                    row_h[rows_end - 1] += f.rect.h - have;
                }
            }
        }
        let mut row_y = Vec::with_capacity(rows.len());
        // The backgrounds of groups, for their rows.
        let groups = b.children.iter().map(|g| (g, g.style.background())).filter(|g| g.1.a > 0);
        let behind: HashMap<_, _> = groups.flat_map(|(g, bg)| g.children.iter().map(move |r| (std::ptr::from_ref(r), bg))).collect();
        for (r, (row, _)) in rows.iter().enumerate() {
            row_y.push(y);
            // What is behind the cells: that of the group they are in, then that of the row.
            let row = Some(*row).filter(|row| !std::ptr::eq(*row, b));
            let group = row.and_then(|row| behind.get(&std::ptr::from_ref(row)));
            for bg in group.copied().into_iter().chain(row.map(|b| b.style.background())) {
                if bg.a > 0 {
                    frag.inside().items.push(Item::Rect {
                        rect: Rect::new(off.0 + spacing, off.1 + y, content_w - 2.0 * spacing, row_h[r]),
                        color: bg,
                        radius: [0.0; 4],
                    });
                }
            }
            y += row_h[r] + spacing;
        }
        for (sl, mut f) in slots.iter().zip(cell_frags) {
            let h = row_h[sl.row..sl.row + sl.rowspan].iter().sum::<f32>() + spacing * (sl.rowspan - 1) as f32;
            // A cell with a height of its own can have less in it.
            let mut within = f.rect.h;
            if definite(sl.cell.style.height, None).is_some() {
                let ends = f.children().iter().filter(|c| !c.absolute).map(|c| c.rect.bottom());
                within = (ends.fold(0.0, f32::max) + f.border_widths[2] + padding(&sl.cell.style, content_w).b).min(within);
            }
            let extra = h - within;
            let dy = match sl.cell.style.vertical_align {
                VerticalAlign::Top | VerticalAlign::TextTop | VerticalAlign::Baseline => 0.0,
                VerticalAlign::Bottom | VerticalAlign::TextBottom => extra,
                _ => extra / 2.0,
            };
            f.shift_content(dy);
            f.rect.h = h;
            // What the cell hides is what sticks out of all of it.
            let edges = f.border_widths[0] + f.border_widths[2];
            if let Some(clip) = &mut f.clip {
                clip.h = h - edges;
            }
            f.rect.x = off.0 + col_x[sl.col];
            f.rect.y = off.1 + row_y[sl.row];
            if frag.baseline.is_none() {
                frag.baseline = f.baseline.map(|bl| f.rect.y + bl);
            }
            frag.inside().children.push(f);
        }
        for cap in below {
            caption(self, frag, cap, &mut y);
        }
        (content_w, y)
    }

    /// What the captions of a table need at least: it is never narrower.
    fn captions_width(&mut self, captions: &[&'t LayoutBox]) -> f32 {
        captions.iter().map(|c| self.intrinsic(c).0).fold(0.0, f32::max)
    }

    // ---- intrinsic sizes ---------------------------------------------------------------

    /// [`Ctx::intrinsic`] of a box in one of a known height: that decides how wide a
    /// picture with `height: 100%` is.
    fn intrinsic_in(&mut self, b: &'t LayoutBox, tall: Tall) -> (f32, f32) {
        let was = std::mem::replace(&mut self.tall, tall);
        let counts = self.tall_counts;
        let result = self.intrinsic(b);
        (self.tall, self.tall_counts) = (was, counts);
        result
    }

    /// (min-content, max-content) border-box widths.
    fn intrinsic(&mut self, b: &'t LayoutBox) -> (f32, f32) {
        let memo = &self.memos[b.order as usize];
        if let Some(v) = memo.intrinsic
            && memo.intrinsic_at.is_none_or(|at| at == self.tall)
        {
            self.tall_counts |= memo.intrinsic_at.is_some();
            return v;
        }
        let counted = std::mem::take(&mut self.tall_counts);
        let s = &*b.style;
        let percent = |l: LPA| l.lp().is_some_and(|l| l.percent != 0.0);
        let fixed = s.width.lp().filter(|w| w.percent == 0.0).map(|w| border_box_width(s, w, 0.0));
        let fixed = fixed.or_else(|| {
            self.tall_counts |= follows_height(s, false);
            width_by_height(b, 0.0, self.tall.around)
        });
        let result = match fixed {
            // (A picture gives way to a `max-width` in percent.)
            Some(w) if matches!(b.kind, BoxKind::Replaced(_)) && percent(s.max_width) => (0.0, w),
            Some(w) => (w, w),
            None => {
                let (min, max) = self.content_intrinsic(b);
                match s.width {
                    LPA::Content(ContentSize::Min) => (min, min),
                    LPA::Content(ContentSize::Max) => (max, max),
                    _ => (min, max),
                }
            }
        };
        let result = (self.clamp_intrinsic_width(b, result.0), self.clamp_intrinsic_width(b, result.1));
        let memo = &mut self.memos[b.order as usize];
        (memo.intrinsic, memo.intrinsic_at) = (Some(result), self.tall_counts.then_some(self.tall));
        self.tall_counts |= counted;
        result
    }

    /// The min- and max-content widths of a box's contents plus its padding and border,
    /// whatever its own `width` says (a flex item's automatic minimum size needs this).
    fn content_intrinsic(&mut self, b: &'t LayoutBox) -> (f32, f32) {
        let s = &*b.style;
        // How high the containing block of its content is, and whether that comes from around.
        let (tall, counted) = (self.tall, std::mem::take(&mut self.tall_counts));
        let (height, follows) = if b.node.is_none() && s.height.is_auto() && tall.own.is_none() {
            (tall.around, true)
        } else {
            let own = definite(s.height, tall.around).map(|h| clamp_height(s, border_box_height(s, h, 0.0), 0.0, tall.around));
            let edges = border(s).v() + padding(s, 0.0).v();
            (own.or(tall.own).map(|h| (h - edges).max(0.0)), follows_height(s, false) || tall.own.is_some())
        };
        self.tall = Tall { around: height, own: None };
        let result = self.content_intrinsic_at(b, height);
        self.tall = tall;
        self.tall_counts = counted || self.tall_counts && follows;
        result
    }

    /// The same with `height` for the containing block of its content.
    fn content_intrinsic_at(&mut self, b: &'t LayoutBox, height: Option<f32>) -> (f32, f32) {
        let s = &*b.style;
        let edges = border(s).h() + s.padding.left.px + s.padding.right.px;
        if contained(b) != ContainerType::Normal {
            return (edges, edges);
        }
        {
            let (mn, mx) = match &b.kind {
                // A replaced element sized in percent is "compressible" (CSS Sizing 3 §5.2.2):
                // its min-content contribution is 0, so a flex item holding a `width: 100%` icon
                // can shrink to its container (YouTube's 24 px icon boxes in 12 px badges).
                BoxKind::Replaced(Replaced::Image { fills: true, .. }) => (0.0, 0.0),
                BoxKind::Replaced(Replaced::Image { width, .. })
                    if s.width.lp().is_some_and(|w| w.percent != 0.0) || s.max_width.lp().is_some_and(|m| m.percent != 0.0) =>
                {
                    (0.0, *width)
                }
                BoxKind::Replaced(Replaced::Image { width, .. }) => (*width, *width),
                BoxKind::Replaced(Replaced::Gauge(g)) => (controls::gauge_size(g, s).0, controls::gauge_size(g, s).0),
                BoxKind::Replaced(Replaced::Check { .. }) => (13.0, 13.0),
                BoxKind::Replaced(Replaced::Slider { .. }) => (129.0, 129.0),
                BoxKind::Replaced(Replaced::Swatch { .. }) => (44.0, 44.0),
                BoxKind::Replaced(Replaced::Files { many, .. }) => {
                    let (w, _) = self.file_size(*many, s);
                    (w, w)
                }
                BoxKind::Replaced(Replaced::Control { text, width, picker, .. }) => {
                    let font = FontSpec::of(s, self.m);
                    let w = if *width > 0.0 { *width } else { self.m.width(text, &font) + controls::around(*picker) };
                    (w, w)
                }
                BoxKind::Inline(items) => self.inline_intrinsic(b, items),
                BoxKind::Block | BoxKind::TableRow | BoxKind::TableCell => {
                    let mut mn = 0.0f32;
                    let mut mx = 0.0f32;
                    let mut float_row = 0.0f32;
                    for c in &b.children {
                        if c.is_out_of_flow() {
                            continue;
                        }
                        let (cmn, cmx) = self.intrinsic(c);
                        let m = margins(&c.style, 0.0);
                        mn = mn.max(cmn + m.l + m.r);
                        if c.is_float() {
                            float_row += cmx + m.l + m.r;
                            mx = mx.max(float_row);
                        } else {
                            float_row = 0.0;
                            mx = mx.max(cmx + m.l + m.r);
                        }
                    }
                    (mn, mx)
                }
                BoxKind::Flex if grid::is_grid(b) => self.grid_intrinsic(b),
                BoxKind::Flex => {
                    let row = matches!(s.flex_direction, FlexDirection::Row | FlexDirection::RowReverse);
                    let gap = gap(s.column_gap).px;
                    let mut mn = 0.0f32;
                    let mut mx = 0.0f32;
                    let mut n = 0;
                    for c in &b.children {
                        if c.is_out_of_flow() {
                            continue;
                        }
                        let m = margins(&c.style, 0.0);
                        if row {
                            self.tall.own = flex::stretched_to(c, s, &m, 0.0, height);
                        }
                        let (mut cmn, mut cmx) = self.intrinsic(c);
                        // It never gets smaller than what it starts with. (What a share comes
                        // to isn't known here.)
                        let share = |l: LPA| l.lp().is_some_and(|l| l.percent != 0.0);
                        if row && c.style.flex_shrink == 0.0 && !share(c.style.flex_basis) {
                            let basis = self.width_of(c, c.style.flex_basis, 0.0).map(|w| self.clamp_intrinsic_width(c, w));
                            cmn = cmn.max(basis.unwrap_or(cmx));
                            cmx = cmx.max(cmn);
                        }
                        if row {
                            mn = if s.flex_wrap == FlexWrap::Nowrap { mn + cmn + m.l + m.r } else { mn.max(cmn + m.l + m.r) };
                            mx += cmx + m.l + m.r;
                        } else {
                            mn = mn.max(cmn + m.l + m.r);
                            mx = mx.max(cmx + m.l + m.r);
                        }
                        n += 1;
                    }
                    if row && n > 1 {
                        mx += gap * (n - 1) as f32;
                        if s.flex_wrap == FlexWrap::Nowrap {
                            mn += gap * (n - 1) as f32;
                        }
                    }
                    (mn, mx)
                }
                BoxKind::Table => {
                    let (rows, captions) = Self::table_rows(b);
                    let (slots, ncols) = self.table_slots(&rows);
                    let (mins, maxs, told) = self.table_columns(&slots, ncols);
                    let spacing = if s.border_collapse { 0.0 } else { s.border_spacing };
                    let sp = spacing * (mins.len() as f32 + 1.0);
                    let least = self.captions_width(&captions) - edges;
                    ((mins.iter().sum::<f32>() + sp).max(least), (Self::columns_wish(&maxs, &told) + sp).max(least))
                }
            };
            // Fields in percent are compressible, too: search boxes make room for their buttons.
            let gives_way = matches!(b.kind, BoxKind::Replaced(_)) && s.width.lp().is_some_and(|w| w.percent != 0.0);
            let mn = if gives_way { 0.0 } else { mn };
            let (mn, mx) = if columns::has_columns(b) { self.columns_intrinsic(b, (mn, mx)) } else { (mn, mx) };
            (mn + edges, mx + edges)
        }
    }

    fn inline_intrinsic(&mut self, b: &'t LayoutBox, items: &'t [InlineItem]) -> (f32, f32) {
        let pieces = self.pieces(b, items);
        let wraps = !matches!(b.style.white_space, WhiteSpace::Nowrap | WhiteSpace::Pre);
        let mut mn = 0.0f32;
        let mut mx = 0.0f32;
        let mut line = 0.0f32;
        let mut word = 0.0f32; // unbreakable run
        for p in pieces.iter() {
            let (w, breakable) = match p {
                Piece::Word { text, w, style, .. } if style.wrap_anywhere && wraps => {
                    // It may break between any two characters: the longest takes the place of the word.
                    mn = mn.max(word).max(*w / text.chars().count().max(1) as f32);
                    word = 0.0;
                    line += w;
                    continue;
                }
                Piece::Word { w, .. } | Piece::Start { w, .. } | Piece::End { w, .. } => (*w, false),
                Piece::Space { w, breakable, .. } => (*w, *breakable),
                Piece::Soft { .. } => (0.0, wraps),
                Piece::Out { .. } => continue,
                Piece::Atomic { idx, .. } => {
                    let ab = atomic_box(items, *idx);
                    let m = margins(&ab.style, 0.0);
                    let (amn, amx) = self.intrinsic(ab);
                    mn = mn.max(amn + m.l + m.r);
                    if wraps {
                        // Break opportunities before and after the atomic inline.
                        mn = mn.max(word);
                        word = 0.0;
                        line += amx + m.l + m.r;
                        continue;
                    }
                    (amx + m.l + m.r, false)
                }
                Piece::Break => {
                    mx = mx.max(line);
                    mn = mn.max(word);
                    line = 0.0;
                    word = 0.0;
                    continue;
                }
            };
            line += w;
            if breakable {
                mn = mn.max(word);
                word = 0.0;
            } else {
                word += w;
            }
        }
        (mn.max(word), mx.max(line))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::display::PaintItem;
    use crate::text::FixedMeasurer;
    use oxide_css::{StyleContext, compute_styles, parse_stylesheet};

    fn shown(html: &str, css: &str, width: f32) -> (Document, DisplayList) {
        let doc = oxide_html::parse(html);
        let styles = compute_styles(&doc, &[&parse_stylesheet(css)], &StyleContext::default());
        let list = layout_document(&doc, &styles, width, 600.0, &mut FixedMeasurer, &|_| None).0;
        (doc, list)
    }

    /// Where the elements with an `id` are.
    pub(super) fn boxes(html: &str, css: &str, width: f32) -> HashMap<String, Rect> {
        let (doc, list) = shown(html, css, width);
        boxes_by_id(&doc, &list)
    }

    /// The runs of text that are seen, and where they are.
    pub(super) fn runs(html: &str, css: &str, width: f32) -> Vec<(f32, f32, String)> {
        text_lines(&shown(html, css, width).1)
    }

    /// The page's background is that of `<html>`, or of `<body>` if that has none.
    #[test]
    fn markers_inside_are_part_of_the_text() {
        let css = "ul,ol{margin:0;padding:0;list-style-position:inside} li::marker{color:red}";
        let list = lay("<ul><li>a</ul><ol start=3><li><b>b</b></ol><ol><li><p>c</p></ol>", css, 400.0);
        let mut texts =
            list.items.iter().filter_map(|i| if let PaintItem::Text { x, y, text, .. } = i { Some((*x, *y, text.trim())) } else { None });
        let (sign, a) = (texts.next().unwrap(), texts.next().unwrap());
        assert!(sign.2 == "•" && a.2 == "a" && a.0 > sign.0 && a.1 == sign.1, "{sign:?} {a:?}");
        let (sign, b) = (texts.next().unwrap(), texts.next().unwrap());
        assert!(sign.2 == "3." && b.2 == "b" && b.0 > sign.0 && b.1 == sign.1, "{sign:?} {b:?}");
        let (sign, c) = (texts.next().unwrap(), texts.next().unwrap());
        assert!(sign.2 == "1." && c.2 == "c" && c.1 > sign.1, "{sign:?} {c:?}");
    }

    /// The sizes are Edge's.
    #[test]
    fn the_size_of_svgs_is_what_they_say_themselves() {
        let html = "<div class=a><svg viewBox='0 0 24 24' width=24px height=24px></svg></div>
            <div class='a f'><svg viewBox='0 0 24 24' width=24px height=24px></svg></div>
            <div class=a><svg viewBox='0 0 48 24' width=24px></svg></div><div class=a><svg viewBox='0 0 48 24' height=24px></svg></div>
            <div class=a><svg width=24px height=30></svg></div><div class=h><svg viewBox='0 0 48 24' width=100 height=100></svg></div>
            <div class=a style='width:80px'><svg viewBox='0 0 48 24' width=50% height=50%></svg></div>
            <div class='a f'><svg viewBox='0 0 48 24' width=2em height=1em></svg></div>
            <div><svg viewBox='0 0 48 24'></svg></div><div class=f><svg viewBox='0 0 48 24'></svg></div>";
        let css = "body{margin:0;width:800px;font:12px/14px a} .a svg{width:auto;height:auto} .h svg{height:auto} .f{display:flex}";
        let list = lay(html, css, 800.0);
        let sizes: Vec<_> =
            list.items.iter().filter_map(|i| if let PaintItem::Image { rect, .. } = i { Some((rect.w, rect.h)) } else { None }).collect();
        let edge =
            [(24., 24.), (24., 24.), (24., 12.), (48., 24.), (24., 30.), (100., 100.), (80., 40.), (24., 12.), (800., 400.), (800., 400.)];
        assert_eq!(sizes, edge);
    }

    #[test]
    fn the_background_of_the_body_fills_the_page() {
        let of = |html: &str| {
            let doc = oxide_html::parse(html);
            let styles = compute_styles(&doc, &[], &StyleContext::default());
            layout_document(&doc, &styles, 400.0, 600.0, &mut FixedMeasurer, &|_| None).0.background.map(|c| (c.r, c.g, c.b))
        };
        assert_eq!(of("<body style='background:#010203'>x"), Some((1, 2, 3)));
        assert_eq!(of("<html style='background:#040506'><body style='background:#010203'>x"), Some((4, 5, 6)));
        assert_eq!(of("<body>x"), None);
    }

    #[test]
    fn looks_of_text_and_lines_reach_the_display_list() {
        use crate::display::BorderPaint;
        use oxide_css::look::LineStyle::{Dashed, Solid, Wavy};
        let (_, d) = shown(
            "<p id=a>one</p><p id=b>two</p><p id=c>three</p>",
            "p { margin: 0 } #a { border: 2px dashed red; border-left-style: solid; text-shadow: 1px 2px 3px red, 0 0 1px blue }
             #b { background: linear-gradient(red, blue); -webkit-background-clip: text; color: transparent }
             #c { text-decoration: underline wavy green 2px; filter: blur(2px) }",
            400.0,
        );
        let borders: Vec<&BorderPaint> =
            d.items.iter().filter_map(|i| if let PaintItem::Border { paint, .. } = i { Some(paint) } else { None }).collect();
        assert_eq!(borders.iter().map(|b| b.lines).collect::<Vec<_>>(), [[Dashed, Dashed, Dashed, Solid], [Wavy; 4]]);
        let look = |t: &str| {
            d.items.iter().find_map(|i| match i {
                PaintItem::Text { text, look, .. } if text == t => Some(look.clone()),
                _ => None,
            })
        };
        assert_eq!(look("one").unwrap().unwrap().shadows.len(), 2);
        assert!(look("two").unwrap().unwrap().fill.is_some());
        assert!(!d.items.iter().any(|i| matches!(i, PaintItem::BackgroundImage { .. })), "it is only in the text");
        assert_eq!((look("three").unwrap().is_none(), d.filters.len()), (true, 1));
    }

    #[test]
    fn what_shows_its_back_is_not_seen() {
        let back = "transform: rotateY(180deg); backface-visibility: hidden";
        let (_, d) = shown("<div id=a>front</div><div id=b>back</div>", &format!("#b {{ {back} }}"), 400.0);
        let texts: Vec<_> =
            d.items.iter().filter_map(|i| if let PaintItem::Text { text, .. } = i { Some(&**text) } else { None }).collect();
        assert_eq!(texts, ["front"]);
    }

    #[test]
    fn widths_of_the_smaller_or_larger_of_two() {
        let b = boxes(
            "<div id=a>x</div><div id=b>x</div><div id=c>x</div>",
            "#a { width: min(100%, 200px) } #b { width: max(50%, 100px) } #c { width: clamp(100px, 50%, 150px) }",
            400.0,
        );
        assert_eq!(["a", "b", "c"].map(|i| b[i].w), [200.0, 192.0, 150.0]);
    }

    #[test]
    fn transforms_shadows_gradients_and_corner_radii_reach_the_display_list() {
        let doc = oxide_html::parse(
            "<body style='margin:0'><div id=a style='width:100px;height:50px;transform:translate(10px, 20px) scale(2);transform-origin:0 0;\
             box-shadow:0 4px 8px red;background:linear-gradient(to right, red, blue);border-radius:1px 2px 3px 4px'>x</div></body>",
        );
        let styles = compute_styles(&doc, &[], &StyleContext::default());
        let d = layout_document(&doc, &styles, 400.0, 600.0, &mut FixedMeasurer, &|_| None).0;
        let a =
            doc.descendants(oxide_html::Document::ROOT).find(|&n| doc.element(n).is_some_and(|e| e.id.as_deref() == Some("a"))).unwrap();
        // Scaled 2x about the top-left, then moved by (10, 20): the box covers 10..210 x 20..120.
        let hit = d.geometry.hits.iter().find(|r| r.node == a).unwrap().rect;
        assert_eq!((hit.x, hit.y, hit.w, hit.h), (10.0, 20.0, 200.0, 100.0));
        assert_eq!(d.hit_at(150.0, 100.0), Some(a), "hit testing follows the transform");
        let shadow = d.items.iter().find_map(|i| match i {
            PaintItem::Shadow { rect, blur, .. } => Some((*rect, *blur)),
            _ => None,
        });
        assert_eq!(shadow.map(|(r, b)| (r.y, r.h, b)), Some((28.0, 100.0, 16.0)), "offset, size and blur scale too");
        let grad = d.items.iter().find_map(|i| match i {
            PaintItem::BackgroundImage { rect, radius, .. } => Some((*rect, *radius)),
            _ => None,
        });
        assert_eq!(grad.map(|(r, rad)| (r.w, rad)), Some((200.0, [2.0, 4.0, 6.0, 8.0])));
    }

    #[test]
    fn what_is_behind_comes_first_and_what_is_mixed_is_apart() {
        let list = lay(
            r#"<body style="margin:0"><div style="height:20px; background:#010000"></div>
               <div style="position:fixed; top:0; width:100px; height:30px; background:#020000; border-radius:4px; backdrop-filter:blur(8px)"></div>
               <div style="height:20px; background:#030000; mix-blend-mode:multiply"></div>"#,
            "",
            200.0,
        );
        let seen = list.items.iter().filter_map(|i| match i {
            PaintItem::Behind { rect, radius, filter, opacity } => Some(format!("{} {} {} {opacity}", rect.w, radius[0], filter.blur)),
            PaintItem::Rect { color, .. } => Some(format!("#{}", color.r)),
            _ => None,
        });
        assert_eq!(seen.collect::<Vec<_>>(), ["#1", "100 4 8 1", "#2", "#3"]);
        let mixed: Vec<_> = list.filters.values().map(|f| f.blend).collect();
        assert_eq!(mixed, [oxide_css::look::Blend::Multiply]);
    }

    #[test]
    fn negative_z_index_paints_under_the_stacking_contexts_content() {
        // YouTube's masthead: a translucent `z-index: -1` backdrop under the icons.
        let doc = oxide_html::parse(
            "<body style='margin:0'><div style='position:fixed;z-index:5;width:200px;height:40px'>\
             <div id=bg style='position:absolute;z-index:-1;width:200px;height:40px;background:rgb(1,1,1)'></div>\
             <div id=content style='height:40px;background:rgb(2,2,2)'></div>\
             <div id=top style='position:absolute;top:0;width:10px;height:10px;background:rgb(3,3,3)'></div></div></body>",
        );
        let styles = compute_styles(&doc, &[], &StyleContext::default());
        let d = layout_document(&doc, &styles, 400.0, 600.0, &mut FixedMeasurer, &|_| None).0;
        let order: Vec<u8> = d
            .items
            .iter()
            .filter_map(|i| match i {
                PaintItem::Rect { color, .. } if color.r < 4 => Some(color.r),
                _ => None,
            })
            .collect();
        assert_eq!(order, [1, 2, 3], "backdrop, then in-flow content, then positioned content");
        // Hit testing agrees: the content is on top of the backdrop.
        let content = boxes_by_id(&doc, &d)["content"];
        let by_id =
            |id: &str| doc.descendants(oxide_html::Document::ROOT).find(|&n| doc.element(n).is_some_and(|e| e.id.as_deref() == Some(id)));
        assert_eq!(d.hit_at(content.x + 100.0, content.y + 20.0), by_id("content"));
    }

    #[test]
    fn hidden_inline_block_images_fill_their_container_and_have_geometry() {
        // YouTube's search thumbnails: an <img> without a src yet, `inline-block`,
        // `visibility: hidden` until it loads, 100% of a positioned box. It loads when an
        // IntersectionObserver sees it, so it needs its size and a box in the geometry.
        let doc = oxide_html::parse(
            "<body style='margin:0'><div style='position:relative;width:500px;height:280px'>\
             <a style='display:block;position:absolute;top:0;right:0;bottom:0;left:0;height:100%'><span>\
             <img id=i style='display:inline-block;visibility:hidden;width:100%;height:100%;min-width:1px;min-height:1px'>\
             </span></a></div></body>",
        );
        let styles = compute_styles(&doc, &[], &StyleContext::default());
        let d = layout_document(&doc, &styles, 800.0, 600.0, &mut FixedMeasurer, &|_| None).0;
        let img = doc.descendants(oxide_html::Document::ROOT).find(|&n| doc.element(n).is_some_and(|e| e.id.as_deref() == Some("i")));
        let img = img.unwrap();
        assert_eq!(d.hit_at(10.0, 10.0).filter(|&n| n == img), None, "hidden boxes aren't hit");
        let geometry = d.element_boxes().into_iter().find(|(n, _)| *n == img).map(|(_, b)| b);
        assert_eq!(geometry.map(|b| (b[2], b[3])), Some((500.0, 280.0)));
    }

    #[test]
    fn transparent_boxes_have_geometry_and_are_hit_but_not_painted() {
        // YouTube fades its player's controls with `opacity` and sizes the progress bar
        // while they are faded out.
        let doc = oxide_html::parse(
            "<body style='margin:0'><div id=bar style='opacity:0;position:relative;width:300px;height:40px;background:red;outline:1px solid red'>\
             <div id=inner style='position:absolute;left:10px;top:5px;width:100px;height:20px;background:lime'>play</div></div></body>",
        );
        let styles = compute_styles(&doc, &[], &StyleContext::default());
        let d = layout_document(&doc, &styles, 800.0, 600.0, &mut FixedMeasurer, &|_| None).0;
        let by_id =
            |id: &str| doc.descendants(oxide_html::Document::ROOT).find(|&n| doc.element(n).is_some_and(|e| e.id.as_deref() == Some(id)));
        let of = |id: &str| d.element_boxes().into_iter().find(|(n, _)| Some(*n) == by_id(id)).map(|(_, b)| b);
        assert_eq!(of("bar"), Some([0.0, 0.0, 300.0, 40.0]));
        assert_eq!(of("inner"), Some([10.0, 5.0, 100.0, 20.0]));
        assert_eq!(d.hit_at(50.0, 10.0), by_id("inner"));
        assert_eq!(d.hit_at(200.0, 10.0), by_id("bar"));
        assert!(d.items.iter().all(|i| i.y_range().is_none()), "nothing is drawn: {:?}", d.items);
    }

    fn boxes_by_id(doc: &oxide_html::Document, d: &DisplayList) -> HashMap<String, Rect> {
        let mut out = HashMap::new();
        for r in &d.geometry.hits {
            if let Some(id) = doc.element(r.node).and_then(|e| e.id.as_deref()) {
                out.entry(id.to_string()).or_insert(r.rect);
            }
        }
        out
    }

    #[test]
    fn grid_template_areas_and_fr_tracks() {
        let doc = oxide_html::parse(
            "<body style='margin:0'><div style='display:grid; grid-template-columns: 100px 1fr; grid-template-rows: 30px auto 20px;\
             grid-template-areas: \"head head\" \"nav main\" \"foot foot\"; gap: 10px'>\
             <div id=h style='grid-area: head'></div><div id=n style='grid-area: nav'></div>\
             <div id=m style='grid-area: main; height: 50px'></div><div id=f style='grid-area: foot'></div></div></body>",
        );
        let styles = compute_styles(&doc, &[], &StyleContext::default());
        let d = layout_document(&doc, &styles, 410.0, 600.0, &mut FixedMeasurer, &|_| None).0;
        let b = boxes_by_id(&doc, &d);
        let r = |id: &str| (b[id].x, b[id].y, b[id].w, b[id].h);
        assert_eq!(r("h"), (0.0, 0.0, 410.0, 30.0), "head spans both columns");
        assert_eq!(r("n"), (0.0, 40.0, 100.0, 50.0), "nav stretches to the row main sets");
        assert_eq!(r("m"), (110.0, 40.0, 300.0, 50.0), "1fr takes the rest");
        assert_eq!(r("f"), (0.0, 100.0, 410.0, 20.0));
    }

    /// MDN's page for a wrong address: a middle column between margins, all by line names.
    #[test]
    fn grid_items_go_between_named_lines() {
        let doc = oxide_html::parse(
            "<body style='margin:0'><main><h1 id=a style='margin:0'>Page not found</h1><p id=b style='margin:0'>x</p><p id=c style='margin:0;grid-column:full'>x</p></main>\
             <div style='display:grid;grid-template:[top] \"side main\" 20px [mid] \"side main\" 30px / 40px 1fr'>\
             <i id=d style='grid-area:mid / main'></i></div></body>",
        );
        let sheet = parse_stylesheet(
            "main { display:grid; --w:[full-start] 16px [content-start] minmax(0, 300px) [content-end] 1fr [full-end];\
             grid-template-columns:var(--w) } main > * { grid-column: content; height:10px }",
        );
        let styles = compute_styles(&doc, &[&sheet], &StyleContext::default());
        let d = layout_document(&doc, &styles, 500.0, 600.0, &mut FixedMeasurer, &|_| None).0;
        let b = boxes_by_id(&doc, &d);
        let r = |id: &str| (b[id].x, b[id].y, b[id].w, b[id].h);
        assert_eq!(r("a"), (16.0, 0.0, 300.0, 10.0));
        assert_eq!(r("b"), (16.0, 10.0, 300.0, 10.0), "under it, not beside");
        assert_eq!(r("c"), (0.0, 20.0, 500.0, 10.0));
        assert_eq!(r("d"), (40.0, 50.0, 460.0, 30.0));
    }

    /// An `auto` minimum is the content's, except for items that scroll or say otherwise
    /// (LinkedIn's page is a shell of such grids: nothing in it could be scrolled).
    #[test]
    fn grid_tracks_can_be_smaller_than_what_scrolls_in_them() {
        let sizes = |grid: &str, item: &str| {
            let html = format!(
                "<div style='display:grid;width:300px;height:300px;{grid}'><p style='background:rgb(1,0,0);{item}'><i></i></p></div>"
            );
            let r =
                by_red(&lay(&html, &format!("{RESET} p {{ margin: 0 }} i {{ display: block; width: 900px; height: 900px }}"), 1000.0))[&1];
            (r.w, r.h)
        };
        // The sizes Chrome gives.
        let fr = "grid-template: 1fr / 1fr";
        assert_eq!(sizes(fr, ""), (900.0, 900.0));
        assert_eq!(sizes(fr, "overflow:clip"), (900.0, 900.0), "clipping isn't scrolling");
        assert_eq!(sizes(fr, "overflow:hidden"), (300.0, 300.0));
        assert_eq!(sizes(fr, "min-width:0;min-height:0"), (300.0, 300.0));
        assert_eq!(sizes(fr, "min-height:0;height:100%;overflow:clip"), (900.0, 300.0));
        assert_eq!(sizes(fr, "overflow:auto;min-width:400px;height:350px"), (400.0, 350.0));
        assert_eq!(sizes("", "overflow:hidden"), (300.0, 300.0));
        assert_eq!(sizes("grid-template-rows: 10px 1fr", "overflow:hidden;grid-row:1/3"), (300.0, 300.0));
        assert_eq!(sizes("grid-template-rows: minmax(0,min-content) 1fr;grid-template-areas:'x' 'y'", "min-height:0;grid-area:y").1, 300.0);
        // `auto` tracks stretch to fill the grid, unless told to stay together.
        let small = |grid: &str| {
            let html = format!("<div style='display:grid;width:300px;height:100px;{grid}'><p class=a></p><p class=b></p></div>");
            let css = "p { margin: 0; min-width: 1px; min-height: 1px } .a { height: 20px; background: rgb(1,0,0) } .b { background: rgb(2,0,0) }";
            let r = by_red(&lay(&html, &format!("{RESET} {css}"), 1000.0));
            (r[&1].w, r[&2].y, r[&2].h)
        };
        assert_eq!(small(""), (300.0, 59.5, 40.5));
        assert_eq!(small("align-content:start;justify-content:start"), (1.0, 20.0, 1.0));
    }

    /// Where the boxes with an id are, as (x, y, width, height).
    fn places(html: &str, css: &str, w: f32) -> HashMap<String, (f32, f32, f32, f32)> {
        let doc = oxide_html::parse(html);
        let sheet = oxide_css::parse_stylesheet(css);
        let ctx =
            StyleContext { media: oxide_css::media::MediaContext { width: w, height: 600.0, ..Default::default() }, ..Default::default() };
        let styles = compute_styles(&doc, &[&sheet], &ctx);
        let d = layout_document(&doc, &styles, w, 600.0, &mut FixedMeasurer, &|_| None).0;
        boxes_by_id(&doc, &d).into_iter().map(|(k, r)| (k, (r.x, r.y, r.w, r.h))).collect()
    }

    #[test]
    fn grids_can_be_filled_densely() {
        let html = "<!doctype html><body><div class=g><p id=a></p><p id=b></p><p id=c></p></div>";
        let css =
            |flow| format!("body,p{{margin:0}} .g{{display:grid;grid:auto-flow {flow} 10px/repeat(3,100px)}} #a,#b{{grid-column:span 2}}");
        assert_eq!(places(html, &css(""), 300.0)["c"], (200.0, 10.0, 100.0, 10.0));
        assert_eq!(places(html, &css("dense"), 300.0)["c"], (200.0, 0.0, 100.0, 10.0));
    }

    #[test]
    fn grid_items_span_until_a_named_line() {
        let at = |place: &str| {
            let html = format!("<!doctype html><body style='margin:0'><div class=g><p id=a style='grid-column:{place}'></p></div>");
            let r = places(&html, "p{margin:0} .g{display:grid;grid:10px/[x] 50px [y] 50px [x] 50px [y] 50px}", 400.0)["a"];
            (r.0, r.2)
        };
        assert_eq!(at("1 / span y"), (0.0, 50.0));
        assert_eq!(at("1 / span 2 y"), (0.0, 150.0));
        assert_eq!(at("span x / 4"), (100.0, 50.0));
        assert_eq!(at("span 2 x / 4"), (0.0, 150.0));
    }

    #[test]
    fn items_over_several_tracks_make_them_larger() {
        let html = "<!doctype html><body style='margin:0'><div class=g><p id=a style='grid-column:span 2;width:300px;height:80px;grid-row:span 2'></p>\
                    <p id=b>b</p><p id=c style='grid-column:1'>c</p><p id=d>d</p></div>";
        let p = places(html, "p{margin:0;min-width:0} .g{display:grid;grid-template-columns:auto auto 50px;justify-content:start}", 600.0);
        assert_eq!((p["b"].0, p["b"].3.round()), (300.0, 19.0), "the row nothing is in alone gets it all");
        assert_eq!((p["c"].2, p["d"].0), (150.0, 150.0), "and both columns as wide");
    }

    #[test]
    fn a_subgrid_has_the_tracks_around_it() {
        let html = "<!doctype html><body style='margin:0'><div class=g>\
                    <div class=card><p id=a style='width:80px;height:10px'></p><p id=b style='height:30px'></p></div>\
                    <div class=card><p id=c style='height:20px'></p><p id=d style='height:5px'></p></div></div>";
        // Cards beside each other whose parts line up.
        let css = "p{margin:0} .g{display:grid;grid-template-columns:1fr 1fr;gap:10px} .card{display:grid;grid-row:span 2;grid-template-rows:subgrid;padding:3px}";
        let p = places(html, css, 210.0);
        assert_eq!((p["a"].1, p["c"].1), (3.0, 3.0));
        assert_eq!((p["b"].1, p["d"].1), (33.0, 33.0), "the higher of the first two, and the gap");
        // Lists whose columns line up, sized by what is in any of them.
        let css = "p{margin:0} .g{display:grid;grid-template-columns:[l] auto [m] 1fr [r]} .card{display:grid;grid-column:l/r;grid-template-columns:subgrid;gap:4px}\
                   #d{grid-column:m} #c{grid-column:l}";
        let p = places(html, css, 300.0);
        assert_eq!((p["b"].0, p["b"].2), (84.0, 216.0));
        assert_eq!((p["d"].0, p["d"].2, p["c"].2), (84.0, 216.0, 80.0));
    }

    #[test]
    fn rows_can_be_shares_of_a_height_they_make() {
        let html = "<!doctype html><body style='margin:0'><div id=g><p id=a></p><p id=b></p></div>";
        let p = places(html, "p{margin:0;height:50px} #b{height:auto} #g{display:grid;grid-template-rows:60% 20px}", 100.0);
        assert_eq!((p["g"].3, p["b"].1, p["b"].3), (70.0, 42.0, 20.0));
    }

    #[test]
    fn absolute_children_of_a_grid_go_by_its_lines() {
        let html = "<!doctype html><body style='margin:0'><div class=g><p></p><b id=a></b><b id=b></b><b id=c></b></div>";
        let css = ".g{display:grid;position:relative;grid-template-columns:[l] 50px [m] 100px;grid-template-rows:20px 30px;gap:10px;padding:5px;width:200px}
                   p{margin:0} b{position:absolute;inset:0} #a{grid-column:m} #b{grid-area:2/1/auto/-2;left:3px} #c{grid-column:2/9;grid-row:nobody}";
        let p = places(html, css, 400.0);
        assert_eq!(p["a"], (65.0, 0.0, 100.0, 70.0));
        assert_eq!(p["b"], (8.0, 35.0, 47.0, 35.0));
        assert_eq!(p["c"], (65.0, 0.0, 145.0, 70.0), "lines that aren't there are the edge");
    }

    #[test]
    fn min_and_max_widths_can_go_by_the_content() {
        let one = |css: &str| {
            let html = format!(
                "<!doctype html><body style='margin:0'><div style='display:flex;width:50px'><p id=a style='{css}'>aaaaaaaaaa aa</p></div>"
            );
            places(&html, "p{margin:0}", 400.0)["a"].2
        };
        let (min, max) = (one("width:min-content;flex:none"), one("flex:none"));
        assert!(min > 50.0 && max > min, "{min} {max}");
        assert_eq!(one("overflow:hidden"), 50.0);
        assert_eq!(one("overflow:hidden;min-width:min-content"), min);
        assert_eq!(one("min-width:max-content"), max);
        assert_eq!(one("flex:none;width:900px;max-width:max-content"), max);
        assert_eq!(one("flex:0 0 min-content"), min);
    }

    #[test]
    fn a_box_can_ask_for_all_the_room_there_is() {
        let w = |around: &str, css: &str| {
            let html = format!(
                "<!doctype html><body style='margin:0'><div style='width:400px;position:relative;{around}'><p id=a style='{css}'>a</p>b</div>"
            );
            places(&html, "p{margin:0 0 0 10px;width:-webkit-fill-available}", 800.0)["a"].2
        };
        assert_eq!(w("", ""), 390.0);
        assert_eq!(w("", "display:inline-block"), 390.0);
        assert_eq!(w("", "float:left"), 390.0);
        assert_eq!(w("", "position:absolute;left:20px"), 370.0);
        assert_eq!(w("", "width:900px;max-width:stretch"), 390.0);
        // (The other item gives way no further than its text.)
        assert!(w("display:flex", "") > 350.0);
        assert_eq!(w("display:flex;flex-direction:column;align-items:center", ""), 390.0);
        assert_eq!(w("display:grid;justify-items:start", ""), 390.0);
    }

    #[test]
    fn text_goes_into_columns() {
        let html = "<!doctype html><body style='margin:0'><div id=c><p id=a>a</p><p id=b>b</p><h2 id=h>h</h2><p id=d>d</p><p id=e>e</p><p id=f>f</p></div>";
        let css = "p,h2{margin:0;height:20px} #c{columns:2;gap:20px} #h{column-span:all}";
        let p = places(html, css, 220.0);
        assert_eq!((p["a"], p["b"]), ((0.0, 0.0, 100.0, 20.0), (120.0, 0.0, 100.0, 20.0)));
        assert_eq!(p["h"], (0.0, 20.0, 220.0, 20.0));
        assert_eq!((p["d"].1, p["e"].1, p["f"].0, p["f"].1), (40.0, 60.0, 120.0, 40.0));
        assert_eq!(p["c"].3, 80.0);
        // One box in both columns, with a background in each.
        let d = lay(
            "<div class=c><div class=b>a a a a a a a a</div></div>",
            ".c{columns:2;gap:0;width:80px} .b{background:#010000;border:1px solid #020000}",
            400.0,
        );
        let lines = text_lines(&d);
        assert!(lines.iter().any(|l| l.0 >= 40.0) && lines.iter().any(|l| l.0 < 40.0), "{lines:?}");
        assert_eq!(rects(&d).len(), 2, "{:?}", rects(&d));
    }

    #[test]
    fn grid_auto_placement_with_auto_fill_and_spans() {
        let doc = oxide_html::parse(
            "<body style='margin:0'><div style='display:grid; grid-template-columns: repeat(auto-fill, minmax(100px, 1fr)); grid-auto-rows: 40px'>\
             <div id=a></div><div id=b style='grid-column: span 2'></div><div id=c></div><div id=d></div>\
             <div id=e style='grid-column: -2; grid-row: 1'></div></div></body>",
        );
        let styles = compute_styles(&doc, &[], &StyleContext::default());
        let d = layout_document(&doc, &styles, 350.0, 600.0, &mut FixedMeasurer, &|_| None).0;
        let b = boxes_by_id(&doc, &d);
        let at = |id: &str| (b[id].x.round(), b[id].y, b[id].w.round());
        // Three 116.67px columns fit in 350px; `e` takes the last column of row 1 first.
        assert_eq!(at("e"), (233.0, 0.0, 117.0));
        assert_eq!(at("a"), (0.0, 0.0, 117.0));
        assert_eq!(at("b"), (0.0, 40.0, 233.0), "the 2-column item doesn't fit in row 1's gap");
        // Sparse placement never goes back: the hole left in row 1 stays empty.
        assert_eq!(at("c"), (233.0, 40.0, 117.0));
        assert_eq!(at("d"), (0.0, 80.0, 117.0), "an implicit third row");
    }

    #[test]
    fn items_of_a_grid_are_no_wider_than_they_may_be() {
        let css = "body{margin:0}.g{display:grid;grid-template-columns:400px 200px;width:600px}h1{margin:0;max-width:300px}p{margin:0;max-width:25%;min-width:80px}";
        let p = places(
            "<div class=g><h1 id=a>x</h1><p id=b>x</p><p id=c style='justify-self:start;padding-left:300px'>x</p></div>",
            css,
            800.0,
        );
        let w = |id: &str| p[id].2;
        assert_eq!((w("a"), w("b"), w("c")), (300.0, 80.0, 380.0));
    }

    #[test]
    fn grids_fit_their_tracks_to_what_is_in_them() {
        let one = |css: &str, a: &str, b: &str| {
            let html = format!(
                "<!doctype html><body style='margin:0'><div class=g style='{css}'><p id=a style='{a}'></p><p id=b style='{b}'></p></div>"
            );
            let p = places(&html, ".g{display:grid;width:600px} p{margin:0;min-height:20px}", 800.0);
            (p["a"], p["b"])
        };
        let row = |x: f32, w: f32| (x, 0.0, w, 20.0);
        // (As Edge has them.) Tracks of `auto-fit` that nothing is in go away, with their gaps.
        assert_eq!(one("grid-template-columns:repeat(auto-fit,minmax(100px,1fr))", "", ""), (row(0.0, 300.0), row(300.0, 300.0)));
        assert_eq!(
            one("grid-template-columns:repeat(auto-fit,90px);gap:10px;justify-content:center", "", ""),
            (row(205.0, 90.0), row(305.0, 90.0))
        );
        assert_eq!(one("grid-template-columns:repeat(auto-fit,100px)", "", "grid-column:4"), (row(0.0, 100.0), row(100.0, 100.0)));
        assert_eq!(
            one("grid-template-columns:repeat(auto-fill,100px);justify-content:center", "", ""),
            (row(0.0, 100.0), row(100.0, 100.0))
        );
        // As wide as the content, up to a limit.
        let (a, b) = one("grid-template-columns:fit-content(150px) fit-content(150px)", "padding-left:18px", "padding-left:400px");
        assert_eq!((a.2, b.0), (18.0, 18.0));
        let wide = "<!doctype html><body style='margin:0'><div class=g><p id=a>a a a a a a a a a a a a a a a a a a a a a a a a a a a a a a a a</p></div>";
        assert_eq!(places(wide, ".g{display:grid;width:600px;grid-template-columns:fit-content(150px)}", 800.0)["a"].2, 150.0);
        // Before the first line.
        let css = "grid-template-columns:100px 200px;grid-auto-columns:40px 50px";
        assert_eq!(one(css, "grid-column:-5/-4", "grid-column:1"), (row(0.0, 40.0), (90.0, 0.0, 100.0, 20.0)));
        // The auto-placement cursor goes as far as items that say where they are.
        assert_eq!(one(css, "grid-column:3;grid-row:2", "grid-column:span 3").1, row(0.0, 340.0));
    }

    #[test]
    fn what_is_out_of_flow_keeps_its_place_in_the_line() {
        let css =
            format!("{RESET} b, i, u, a {{ font-weight: 400; font-style: normal }} b {{ position: absolute }} a {{ position: relative }}");
        let at = |html: &str| {
            let d = lay(html, &css, 200.0);
            move |s: &str| {
                texts(&d).into_iter().find(|t| t.0 == s).map(|t| (t.1, t.2)).unwrap_or_else(|| panic!("no {s} in {:?}", texts(&d)))
            }
        };
        // After the word before it, without the space there.
        let t = at("<div>word <b>abs</b></div>");
        assert_eq!((t("abs").1, t("abs").0 > t("word").0), (t("word").1, true));
        // Before the text that follows, which it doesn't push away.
        let t = at("<div><b>abs</b>text</div>");
        assert_eq!(t("abs"), t("text"));
        // An inline element with one in it stays in the line (`<sup>2<span class=hidden>`).
        let t = at("<div>one<u>two<b>abs</b></u>three</div>");
        assert_eq!((t("one").1, t("two").1), (t("three").1, t("three").1));
        assert_eq!(t("abs").0, t("three").0);
        // A block would be below the line, or at its top if it comes first.
        let t = at("<div>text<div style='position:absolute'>abs</div></div>");
        assert!(t("abs").0 == t("text").0 && t("abs").1 > t("text").1);
        let t = at("<div><div style='position:absolute'>abs</div>text</div>");
        assert_eq!(t("abs"), t("text"));
        // In the middle, with a line's text or without any.
        let t = at("<div style='text-align:center'><b>abs</b></div><div style='text-align:center'><b>two</b></div>");
        assert_eq!((t("abs").0, t("two")), (100.0, t("abs")));
        // They take no room, not even as the only thing of a line after a break.
        let t = at("<div>text<br><b>abs</b></div><div>next</div>");
        assert_eq!(t("abs").1, t("next").1);
        // What hides lines hides none of them.
        let t = at(
            "<div style='display:-webkit-box;-webkit-box-orient:vertical;-webkit-line-clamp:1;overflow:hidden'>a<br>c<b style='position:fixed'>abs</b></div>",
        );
        t("abs");
    }

    #[test]
    fn inline_elements_hold_what_is_out_of_flow_in_them() {
        let css = format!(
            "{RESET} b, a {{ font-weight: 400 }} b {{ position: absolute; right: 0; top: 0; width: 10px; height: 100% }} a {{ position: relative; padding: 0 5px }}"
        );
        let html = "<div>some <a>words<b id=in></b></a>more</div>";
        let (r, more) = (boxes(html, &css, 400.0)["in"], texts(&lay(html, &css, 400.0)).pop().unwrap());
        assert_eq!((r.w, r.right(), more.0.as_str()), (10.0, more.1, "more"));
        assert!(r.h > 10.0 && r.h < 30.0, "{r:?}");
        // One that is fixed is the window's.
        let r = boxes("<div>some <a>words<b id=in style='position:fixed'></b></a>more</div>", &css, 400.0)["in"];
        assert_eq!((r.right(), r.h), (400.0, 600.0));
    }

    #[test]
    fn items_of_flex_and_grid_containers_have_a_place_in_the_stack() {
        for (display, z, over) in [("grid", "3", true), ("flex", "3", true), ("block", "3", false), ("flex", "auto", false)] {
            let css = format!(
                "{RESET} div {{ display: {display}; position: relative }} b {{ z-index: {z} }} i {{ position: absolute; inset: 0 }}"
            );
            let d = lay("<div><b>item</b><i>cover</i></div>", &css, 200.0);
            let order: Vec<String> = texts(&d).into_iter().map(|t| t.0).collect();
            assert_eq!(order == ["cover", "item"], over, "{display} {z}: {order:?}");
        }
    }

    #[test]
    fn grid_items_line_up_by_their_baselines() {
        let html = "<!doctype html><body style='margin:0'><div class=g><p id=a>x</p><p id=b>x</p><p id=c>x</p><p id=d>x</p></div>";
        let css = ".g{display:grid;grid-template-columns:1fr 1fr;align-items:baseline;font:10px/10px a} p{margin:0} #b{padding-top:30px} #c{align-self:start}";
        let p = places(html, css, 200.0);
        assert_eq!((p["a"].1, p["b"].1, p["b"].3), (30.0, 0.0, 40.0));
        assert_eq!((p["c"].1, p["d"].1), (40.0, 40.0));
    }

    fn text_lines(d: &DisplayList) -> Vec<(f32, f32, String)> {
        d.items
            .iter()
            .filter_map(|i| match i {
                PaintItem::Text { x, y, text, .. } => Some((*x, *y, text.clone())),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn justify_spreads_words_except_on_the_last_line() {
        // 5px per character: "aa bb cc" is 40px and " dd" doesn't fit in the 50px box.
        let doc = oxide_html::parse(
            "<body style='margin:0;font-size:10px;line-height:10px'><p style='margin:0;width:50px;text-align:justify'>aa bb cc dd ee</p></body>",
        );
        let styles = compute_styles(&doc, &[], &StyleContext::default());
        let d = layout_document(&doc, &styles, 400.0, 600.0, &mut FixedMeasurer, &|_| None).0;
        let t = text_lines(&d);
        // Line 1 gets 10px over its two spaces: words at 0, 20, 40.
        assert_eq!(t[0], (0.0, 0.0, "aa".to_string()));
        assert_eq!(t[1], (20.0, 0.0, "bb".to_string()));
        assert_eq!(t[2], (40.0, 0.0, "cc".to_string()));
        // The last line is left-aligned, as one run.
        assert_eq!(t[3], (0.0, 10.0, "dd ee".to_string()));
    }

    #[test]
    fn long_words_break_with_overflow_wrap_and_word_break() {
        let layout = |style: &str| {
            let doc = oxide_html::parse(&format!(
                "<body style='margin:0;font-size:10px;line-height:10px'><div style='{style}'><p style='margin:0;width:30px'>ab abcdefghij</p></div></body>"
            ));
            let styles = compute_styles(&doc, &[], &StyleContext::default());
            text_lines(&layout_document(&doc, &styles, 400.0, 600.0, &mut FixedMeasurer, &|_| None).0)
        };
        let texts = |t: Vec<(f32, f32, String)>| t.into_iter().map(|(_, y, s)| (y, s)).collect::<Vec<_>>();
        // Normal: the long word overflows on its own line.
        assert_eq!(texts(layout("")), vec![(0.0, "ab".into()), (10.0, "abcdefghij".into())]);
        // overflow-wrap: it moves to its own line, then splits where it stops fitting (6 chars).
        assert_eq!(texts(layout("overflow-wrap:break-word")), vec![(0.0, "ab".into()), (10.0, "abcdef".into()), (20.0, "ghij".into())]);
        // word-break: break-all fills each line, breaking anywhere.
        assert_eq!(texts(layout("word-break:break-all")), vec![(0.0, "ab abc".into()), (10.0, "defghi".into()), (20.0, "j".into())]);
    }

    #[test]
    fn rowspan_pushes_later_cells_aside_and_collapse_shares_borders() {
        let doc = oxide_html::parse(
            "<body style='margin:0'><table style='border-spacing:0'>\
             <tr><td id=a rowspan=2 style='padding:0;width:40px;height:50px'></td><td id=b style='padding:0;width:30px;height:10px'></td></tr>\
             <tr><td id=c style='padding:0;width:30px;height:10px'></td></tr></table>\
             <table id=t style='border-collapse:collapse;border-spacing:9px'><tr>\
             <td id=x style='padding:0;width:20px;border:2px solid red'></td><td id=y style='padding:0;width:20px;border:2px solid red'></td></tr></table></body>",
        );
        let styles = compute_styles(&doc, &[], &StyleContext::default());
        let d = layout_document(&doc, &styles, 400.0, 600.0, &mut FixedMeasurer, &|_| None).0;
        let b = boxes_by_id(&doc, &d);
        let r = |id: &str| (b[id].x, b[id].y, b[id].w, b[id].h);
        assert_eq!(r("a"), (0.0, 0.0, 40.0, 50.0));
        assert_eq!(r("b").0, 40.0);
        assert_eq!((r("c").0, r("c").1), (40.0, 10.0), "c skips the column a still covers");
        // b's row stays 10px; the rest of a's height goes to the second row.
        assert_eq!(r("c").3, 40.0);
        // Collapsed: no spacing, and y draws no left border of its own.
        assert_eq!(r("y").0 - r("x").0, r("x").2, "cells touch");
        let y_left_borders = d
            .items
            .iter()
            .filter(|i| matches!(i, PaintItem::Border { rect, paint } if rect.x == b["y"].x && paint.widths[3] > 0.0))
            .count();
        assert_eq!(y_left_borders, 0);
    }

    #[test]
    fn flex_align_content_spreads_wrapped_lines() {
        let doc = oxide_html::parse(
            "<body style='margin:0'><div style='display:flex;flex-wrap:wrap;width:100px;height:100px;align-content:space-between'>\
             <div id=a style='width:60px;height:20px'></div><div id=b style='width:60px;height:20px'></div></div></body>",
        );
        let styles = compute_styles(&doc, &[], &StyleContext::default());
        let d = layout_document(&doc, &styles, 400.0, 600.0, &mut FixedMeasurer, &|_| None).0;
        let b = boxes_by_id(&doc, &d);
        assert_eq!((b["a"].y, b["b"].y), (0.0, 80.0), "the second line moves to the bottom");
    }

    #[test]
    fn scroll_containers_scroll_their_content_and_hits() {
        let doc = oxide_html::parse(
            "<body style='margin:0'><div id=s style='height:100px;overflow:auto'>\
             <div id=a style='height:80px'></div><div id=b style='height:3000px'></div></div></body>",
        );
        let styles = compute_styles(&doc, &[], &StyleContext::default());
        let d = layout_document(&doc, &styles, 400.0, 600.0, &mut FixedMeasurer, &|_| None).0;
        let id = |s: &str| {
            doc.descendants(oxide_html::Document::ROOT).find(|&n| doc.element(n).is_some_and(|e| e.id.as_deref() == Some(s))).unwrap()
        };
        let [sc] = &d.geometry.spaces[..] else { panic!("one scroll container") };
        assert_eq!((sc.scroller(), sc.clip.h, sc.max), (Some(id("s")), 100.0, (0.0, 2980.0)));
        assert_eq!(d.height, 600.0, "hidden content doesn't stretch the page past the viewport");
        assert_eq!(d.hit_at(10.0, 50.0), Some(id("a")));
        // Scrolled by 100px, the point at y=50 shows b (which starts at 80).
        let scrolled = crate::Scrolled { of: &|_| (0.0, 100.0), ..crate::Scrolled::NOT };
        assert_eq!(d.hit_at_scrolled(10.0, 50.0, &scrolled), Some(id("b")));
        // Below the scroller, its content can't be hit.
        assert_ne!(d.hit_at_scrolled(10.0, 150.0, &scrolled), Some(id("b")));
    }

    #[test]
    fn hit_testing_resolves_text_to_its_inline_element() {
        let doc = oxide_html::parse(
            "<body style='margin:0;font-size:10px;line-height:20px'><p style='margin:0'>aa <span id=s>bb</span></p></body>",
        );
        let styles = compute_styles(&doc, &[], &StyleContext::default());
        let d = layout_document(&doc, &styles, 400.0, 600.0, &mut FixedMeasurer, &|_| None).0;
        let span = doc.descendants(oxide_html::Document::ROOT).find(|&n| doc.element(n).is_some_and(|e| &*e.name == "span")).unwrap();
        let p = doc.find_element("p").unwrap();
        // "aa " is 15px wide at 5px per char; "bb" follows.
        assert_eq!(d.hit_at(17.0, 5.0), Some(span));
        assert_eq!(d.hit_at(5.0, 5.0), Some(p));
        assert_eq!(d.hit_at(300.0, 5.0), Some(p), "the block itself is hit outside the text");
    }

    #[test]
    fn typed_values_caret_and_focus_ring() {
        let doc = oxide_html::parse(
            "<body style='margin:0;font-size:10px'><input id=q value=default style='font-size:10px;padding:0;border:0'><input id=p type=password style='font-size:10px'></body>",
        );
        let id = |s: &str| {
            doc.descendants(oxide_html::Document::ROOT).find(|&n| doc.element(n).is_some_and(|e| e.id.as_deref() == Some(s))).unwrap()
        };
        let (q, p) = (id("q"), id("p"));
        let mut form = FormState::default();
        form.values.insert(q, "hello".into());
        form.values.insert(p, "pw".into());
        form.focus = Some(q);
        form.caret = 2;
        let state = oxide_css::ElementState { focus: Some(q), ..Default::default() };
        let styles = compute_styles(&doc, &[], &StyleContext { state, ..Default::default() });
        let d = layout_document_with(&doc, &styles, &form, 400.0, 600.0, &mut FixedMeasurer, &|_| None).0;
        let t = texts(&d);
        assert_eq!(t[0].0, "hello", "the typed value replaces the default");
        assert_eq!(t[1].0, "••", "password values are masked");
        // The caret: a 1px rect two 5px chars after the text start.
        let caret = d.items.iter().find_map(|i| match i {
            PaintItem::Rect { rect, .. } if rect.w == 1.0 => Some(*rect),
            _ => None,
        });
        assert_eq!(caret.map(|r| r.x - t[0].1), Some(10.0));
        // :focus-visible draws the UA focus ring (a text field focused by click counts).
        let ring = d
            .items
            .iter()
            .any(|i| matches!(i, PaintItem::Border { paint, .. } if paint.widths == [2.0; 4] && paint.colors[0] == Rgba::rgb(0xD96B43)));
        assert!(ring, "focus ring drawn");
    }

    fn lay(html: &str, css: &str, w: f32) -> DisplayList {
        let doc = oxide_html::parse(html);
        let sheet = parse_stylesheet(css);
        let styles = compute_styles(&doc, &[&sheet], &StyleContext::default());
        layout_document(&doc, &styles, w, 600.0, &mut FixedMeasurer, &|_| None).0
    }

    fn texts(d: &DisplayList) -> Vec<(String, f32, f32)> {
        d.items
            .iter()
            .filter_map(|i| match i {
                PaintItem::Text { x, y, text, .. } => Some((text.clone(), *x, *y)),
                _ => None,
            })
            .collect()
    }

    fn rects(d: &DisplayList) -> Vec<Rect> {
        d.items
            .iter()
            .filter_map(|i| match i {
                PaintItem::Rect { rect, .. } => Some(*rect),
                _ => None,
            })
            .collect()
    }

    const RESET: &str = "body { margin: 0; font-size: 10px; line-height: 20px }";

    #[test]
    fn lines_wrap_at_spaces() {
        // 10px font → 5px per char. "aaaa bbbb cccc" in 50px: "aaaa bbbb" = 45px fits.
        let d = lay("<p>aaaa bbbb cccc</p>", &format!("{RESET} p {{ margin: 0; width: 50px }}"), 400.0);
        let t = texts(&d);
        assert_eq!(t.len(), 2, "{t:?}");
        assert_eq!(t[0].0, "aaaa bbbb");
        assert_eq!(t[1].0, "cccc");
        assert_eq!(t[1].2 - t[0].2, 20.0);
    }

    #[test]
    fn columns_are_as_wide_as_so_many_letters() {
        struct Wide;
        impl TextMeasurer for Wide {
            fn width(&mut self, text: &str, font: &FontSpec) -> f32 {
                text.chars().count() as f32 * font.size * 0.7
            }
            fn baseline(&mut self, font: &FontSpec) -> f32 {
                font.size
            }
        }
        let html = "<body><p id=a style='max-width:20ch'>x</p><p id=b style='width:calc(100px + 2ch)'>x</p><p id=c style='max-width:9ch;max-width:none'>x</p>";
        let doc = oxide_html::parse(html);
        let sheet = parse_stylesheet("body{margin:0}p{margin:0;font-size:10px}");
        let styles = compute_styles(&doc, &[&sheet], &StyleContext::default());
        let d = layout_document(&doc, &styles, 800.0, 600.0, &mut Wide, &|_| None).0;
        let boxes = boxes_by_id(&doc, &d);
        let w = ["a", "b", "c"].map(|id| boxes[id].w.round());
        assert_eq!(w, [140.0, 114.0, 800.0]);
    }

    #[test]
    fn items_of_a_column_are_no_wider_than_they_may_be() {
        let css = "body,p{margin:0}.f{display:flex;flex-direction:column;width:600px}";
        let html = "<div class=f><p id=a style='max-width:300px;padding-right:40px'>x</p><p id=b style='max-width:50%'>x</p><p id=c>x</p>";
        let p = places(html, css, 800.0);
        assert_eq!(["a", "b", "c"].map(|id| p[id].2), [340.0, 300.0, 600.0]);
    }

    #[test]
    fn margins_of_what_has_nothing_in_it_are_one() {
        let css = "body,p,div{margin:0}.own{display:flow-root}.e{margin:24px 0}b{display:block;height:10px}";
        let of = |html: &str| {
            let p = places(html, css, 100.0);
            let y = |id: &str| p.get(id).map_or(-1.0, |p| p.1);
            (y("x"), p["o"].3)
        };
        assert_eq!(of("<div class=own id=o><div class=e><div></div></div></div>"), (-1.0, 24.0));
        assert_eq!(of("<div class=own id=o><b></b><div class=e></div><p style='margin:30px 0 5px'></p><b id=x></b></div>"), (40.0, 50.0));
        assert_eq!(of("<div class=own id=o><div><p class=e></p><b id=x style='margin-top:9px'></b></div></div>"), (24.0, 34.0));
        assert_eq!(of("<div class=own id=o><b></b><p class=e style='padding-top:1px'></p><b id=x></b></div>"), (59.0, 69.0));
        assert_eq!(of("<div class=own id=o><b></b><p style='margin-bottom:-4px'></p><b id=x></b></div>"), (6.0, 16.0));
    }

    #[test]
    fn margins_collapse_between_siblings_and_through_parents() {
        let d = lay(
            "<div class=a>x</div><div class=b><p>y</p></div>",
            &format!("{RESET} .a {{ margin-bottom: 30px }} .b {{ margin-top: 10px }} p {{ margin: 20px 0 }}"),
            400.0,
        );
        let t = texts(&d);
        // x at 0; .b top margin collapses with p's 20px and .a's 30px → max 30.
        assert_eq!(t[0].2, 0.0);
        assert_eq!(t[1].2, 20.0 + 30.0);
    }

    #[test]
    fn centering_with_auto_margins_and_center_tag() {
        let d = lay(
            "<div class=c>x</div><center><table width=100><tr><td>t</td></tr></table></center>",
            &format!("{RESET} .c {{ width: 100px; margin: 0 auto; background: red }}"),
            400.0,
        );
        let r = rects(&d);
        assert_eq!(r[0].x, 150.0);
        let t = texts(&d);
        let cell = t.iter().find(|t| t.0 == "t").unwrap();
        assert!(cell.1 >= 150.0 && cell.1 < 250.0, "{cell:?}");
    }

    #[test]
    fn floats_shorten_lines() {
        let d = lay(
            "<div class=f></div><p>aaaa bbbb</p>",
            &format!("{RESET} .f {{ float: left; width: 100px; height: 40px }} p {{ margin: 0; width: 150px }}"),
            400.0,
        );
        let t = texts(&d);
        // 150px wide paragraph minus 100px float leaves 50px: one word per line… "aaaa bbbb" is 45px → fits.
        assert_eq!(t[0].1, 100.0);
    }

    #[test]
    fn what_does_not_fit_beside_a_float_goes_below_it() {
        let css = "body{margin:0} div{width:100px} .f{float:left;width:80px;height:30px} .b{display:inline-block;width:50px;height:10px;background:red} .o{overflow:hidden;width:60px;height:10px;background:red}";
        let at = |html: &str| {
            let d = lay(&format!("<div><i class=f></i>{html}</div>"), css, 300.0);
            d.items.iter().find_map(|i| if let PaintItem::Rect { rect, .. } = i { Some((rect.x, rect.y >= 25.0)) } else { None }).unwrap()
        };
        assert_eq!(at("<b class=b></b>"), (0.0, true));
        assert_eq!(at("<span style='margin-left:20px'><b class=b></b></span>"), (20.0, true));
        assert_eq!(at("<span style='margin-left:20px'><b class=b style='width:90px'></b></span>"), (20.0, true));
        assert_eq!(at("<b class=b style='width:20px'></b>"), (80.0, false));
        assert_eq!(at("<b class=b style='width:120px'></b>"), (0.0, true));
        assert_eq!(at("<p class=o style='margin:0'></p>"), (0.0, true));
        assert_eq!(at("<p class=o style='margin:0;width:20px'></p>"), (80.0, false));
        // Text too.
        assert_eq!(at("<b style='background:red'>aaaaaaaa</b>"), (0.0, true));
        assert!(!at("<b style='background:red'>a aaaaaaaa</b>").1);
    }

    #[test]
    fn formatting_context_roots_avoid_floats() {
        let d = lay(
            "<div class=f></div><h2>x</h2>",
            &format!("{RESET} .f {{ float: right; width: 100px; height: 50px }} h2 {{ margin: 0; overflow: hidden; background: red }}"),
            400.0,
        );
        let r = rects(&d);
        assert_eq!(r[0].w, 300.0, "{r:?}");
    }

    #[test]
    fn flex_row_grow_and_center() {
        let d = lay(
            "<div class=f><div class=a>a</div><div class=b>b</div></div>",
            &format!(
                "{RESET} .f {{ display: flex; height: 100px; align-items: center }} .a {{ width: 50px }} .b {{ flex: 1; background: blue }}"
            ),
            400.0,
        );
        let r = rects(&d);
        assert_eq!(r[0].x, 50.0);
        assert_eq!(r[0].w, 350.0);
        assert_eq!(r[0].y, 40.0);
    }

    #[test]
    fn flex_items_with_percentage_max_width_keep_their_content_size() {
        // YouTube's results byline: `#byline-container` and `#metadata-line` are
        // `max-width: 100%` flex items. Their content size was clamped against a 0 px base
        // while measuring, so they were laid out 0 px wide and their text never painted.
        let d = lay(
            "<div class=f><div class=a>abcd</div><div class=b>xy</div></div>",
            &format!(
                "{RESET} .f {{ display: flex; flex-wrap: wrap }} .a {{ max-width: 100%; overflow: hidden; background: red }} \
                 .b {{ max-width: 50%; min-width: 10%; background: blue }}"
            ),
            400.0,
        );
        let r = rects(&d);
        assert_eq!((r[0].x, r[0].w), (0.0, 20.0));
        assert_eq!((r[1].x, r[1].w), (20.0, 40.0), "min-width: 10% of the 400 px container still applies at layout");
    }

    #[test]
    fn flex_items_holding_percent_sized_images_shrink() {
        // YouTube's verified badge: a 24 px icon box in a 12 px flex container, its <svg>
        // `width: 100%`. The image's min-content contribution is 0, so the item shrinks.
        let d = lay(
            "<div class=f><div class=d><img width=24 height=24 style='width: 100%; height: 100%'></div></div>\
             <div class=f><div class=d><img width=24 height=24></div></div>",
            &format!("{RESET} .f {{ display: flex; width: 12px }} .d {{ width: 24px; height: 24px; background: red }}"),
            400.0,
        );
        let r = rects(&d);
        assert_eq!(r[0].w, 12.0);
        assert_eq!(r[1].w, 24.0, "a fixed-size image still holds its item open");
    }

    #[test]
    fn flex_justify_space_between() {
        let d = lay(
            "<div class=f><span>a</span><span>b</span></div>",
            &format!("{RESET} .f {{ display: flex; justify-content: space-between }}"),
            200.0,
        );
        let t = texts(&d);
        assert_eq!(t[0].1, 0.0);
        assert_eq!(t[1].1, 195.0);
    }

    #[test]
    fn cells_hold_what_is_in_them_whatever_they_are_told() {
        let css = format!("{RESET}table{{border-spacing:0}}td{{padding:0}}img{{width:50px;height:30px}}");
        let widths = |table: &str, cells: &str| {
            let r = by_red(&lay(&format!("<!doctype html><table style='{table}'><tr>{cells}</table>"), &css, 400.0));
            let mut keys: Vec<_> = r.keys().copied().collect();
            keys.sort_unstable();
            keys.iter().map(|k| (r[k].w.round(), r[k].h.round())).collect::<Vec<_>>()
        };
        let a = "<td style='width:10px;height:10px;background:#010000'><img>";
        // Microsoft's sign beside its note about cookies.
        let r = widths("", &format!("{a}<td style='background:#020000'>aa"));
        assert_eq!(r.iter().map(|r| r.0).collect::<Vec<_>>(), [50.0, 10.0]);
        assert!(r[0].1 >= 30.0 && r[0].1 == r[1].1, "{r:?}");
        // What is left goes to those that are told nothing.
        assert_eq!(widths("width:100%", &format!("{a}<td style='background:#020000'>aa"))[1].0, 350.0);
        // Shares, and what a table has to be for them.
        let share = |p: u32, n: u8| format!("<td style='width:{p}%;background:#0{n}0000'>aa");
        assert_eq!(
            widths("width:100%", &format!("{}{}", share(25, 1), share(75, 2))).iter().map(|r| r.0).collect::<Vec<_>>(),
            [100.0, 300.0]
        );
        assert_eq!(
            widths("", &format!("<td style='background:#010000'>aa{}", share(80, 2))).iter().map(|r| r.0).collect::<Vec<_>>(),
            [10.0, 40.0]
        );
        assert_eq!(
            widths("", &format!("<td style='background:#010000'>aa{}", share(100, 2))).iter().map(|r| r.0).collect::<Vec<_>>(),
            [10.0, 390.0]
        );
    }

    #[test]
    fn items_of_a_column_start_with_their_basis_whatever_its_height_is() {
        // The products on Amazon's cards.
        let html = "<!doctype html><body style='margin:0'><div class=c><p id=a><b></b></p><p id=b>x</p></div>";
        let css = |a: &str| {
            format!("p{{margin:0}} b{{display:block;height:50px}} .c{{display:flex;flex-direction:column;width:100px}} #a{{{a}}}")
        };
        let b = |a: &str| places(html, &css(a), 400.0)["b"].1;
        assert_eq!(b("flex:1 1 0;min-height:0"), 0.0);
        assert_eq!(b("flex:1 1 0"), 50.0, "at least the contents");
        assert_eq!(b("flex:1;min-height:0"), 50.0, "a share of what isn't known");
        assert_eq!(b("flex:0 0 80px"), 80.0);
    }

    #[test]
    fn objects_without_data_show_what_is_in_them() {
        // The links in Reddit's posts.
        let d = lay("<!doctype html><p>aa <object role=none><a href=x>bb</a></object> cc <object data=x></object>", RESET, 400.0);
        let at = |s: &str| texts(&d).iter().find(|t| t.0.trim() == s).unwrap().1;
        assert_eq!([at("aa"), at("bb"), at("cc")], [0.0, 15.0, 25.0]);
    }

    #[test]
    fn row_groups_have_a_background() {
        let r = by_red(&lay(
            "<!doctype html><table><thead style='background:#010000'><tr><td>aa<tbody><tr style='background:#020000'><td>aa</table>",
            &format!("{RESET}table{{border-spacing:0}}td{{padding:0}}"),
            400.0,
        ));
        assert_eq!([(r[&1].y, r[&1].h), (r[&2].y, r[&2].h)], [(0.0, 20.0), (20.0, 20.0)]);
    }

    #[test]
    fn collapsed_borders_are_shared() {
        let css = format!(
            "{RESET}table{{border-collapse:collapse}}td{{padding:0;width:20px;height:10px;box-sizing:content-box}}i{{display:block;width:20px;height:10px}}"
        );
        let red = |n: u8| format!("<i style='background:#0{n}0000'></i>");
        let page =
            |css2: &str, html: String| by_red(&lay(&format!("<!doctype html><table>{html}</table>"), &format!("{css}{css2}"), 400.0));
        let cells = format!("<tr><td>{}<td>{}<tr class=b><td>{}<td>{}", red(1), red(2), red(3), red(4));
        let at = |css2: &str| {
            let r = page(css2, cells.clone());
            [1, 2, 3, 4].map(|n| (r[&n].x, r[&n].y))
        };
        assert_eq!(at(""), [(0.0, 0.0), (20.0, 0.0), (0.0, 10.0), (20.0, 10.0)]);
        assert_eq!(at("td{border:1px solid}"), [(1.0, 1.0), (22.0, 1.0), (1.0, 12.0), (22.0, 12.0)], "one line between two");
        // Wikipedia's lines between the parts of a table are those of single rows.
        assert_eq!(at(".b td{border-top:3px solid}"), [(0.0, 0.0), (20.0, 0.0), (0.0, 13.0), (20.0, 13.0)]);
        assert_eq!(
            at(".b{border-top:3px solid}td{border-bottom:1px solid}"),
            [(0.0, 0.0), (20.0, 0.0), (0.0, 13.0), (20.0, 13.0)],
            "the wider one"
        );
        assert_eq!(at("table{border:2px solid}td{border:1px solid}"), [(2.0, 2.0), (23.0, 2.0), (2.0, 13.0), (23.0, 13.0)]);
        assert_eq!(at("tbody{border:2px solid}"), [(2.0, 2.0), (22.0, 2.0), (2.0, 12.0), (22.0, 12.0)]);
        assert_eq!(at("table{border:2px solid}td{border-style:hidden}"), [(0.0, 0.0), (20.0, 0.0), (0.0, 10.0), (20.0, 10.0)]);
        // A row without all its cells: the table keeps its line there.
        let r = page("table{border:2px solid}", format!("<tr><td>{}<td>{}<tr><td>{}", red(1), red(2), red(3)));
        assert_eq!([1, 2, 3].map(|n| (r[&n].x, r[&n].y)), [(2.0, 2.0), (22.0, 2.0), (2.0, 12.0)]);
    }

    #[test]
    fn table_columns_from_content() {
        let d = lay(
            "<!doctype html><table cellspacing=0 cellpadding=0><tr><td>aa</td><td>bbbbbb</td></tr><tr><td>cccc</td><td>d</td></tr></table>",
            RESET,
            400.0,
        );
        let t = texts(&d);
        let pos = |s: &str| t.iter().find(|x| x.0 == s).map(|x| (x.1, x.2)).unwrap();
        // Column 1 is as wide as "cccc" (20px); column 2 starts after it.
        assert_eq!(pos("bbbbbb").0, 20.0);
        assert_eq!(pos("d").0, 20.0);
        assert_eq!(pos("cccc").1, 20.0);
    }

    #[test]
    fn a_stretched_cell_cuts_off_only_what_sticks_out_of_it() {
        // Hacker News: the tails of the letters were cut off.
        let d = lay(
            "<!doctype html><table><tr><td style='height:40px'><td style='overflow:hidden;border:1px solid'>x</table>",
            &format!("{RESET}table{{border-spacing:0}}td{{padding:0;vertical-align:middle}}"),
            400.0,
        );
        let clips: Vec<_> = d.geometry.spaces.iter().map(|s| (s.clip.y, s.clip.h)).collect();
        assert_eq!(clips, [(1.0, 38.0)]);
        assert_eq!(texts(&d)[0].2, 10.0, "a line of 20px in the middle");
    }

    #[test]
    fn what_is_no_cell_gets_one() {
        // Wikipedia's pictures: a table of a link and a caption below it.
        let css = "figure{display:table;border:1px solid;margin:0;float:right}figure a{display:block}\
                   figcaption{display:table-caption;caption-side:bottom;background:#030000}\
                   img{width:50px;height:30px;max-width:calc(100% - 6px);margin:3px;background:#010000}";
        let html =
            "<!doctype html><figure><b style='position:absolute'></b> <a><img></a> <figcaption>aa aa aa aa aa aa</figcaption></figure>";
        let r = by_red(&lay(html, &format!("{RESET}{css}"), 400.0));
        assert_eq!((r[&1].x, r[&1].w, r[&1].h), (400.0 - 58.0 + 4.0, 50.0, 30.0));
        assert_eq!((r[&3].x, r[&3].w), (400.0 - 58.0, 58.0), "as wide as the picture's box, not as its own words");
        assert!(r[&3].y >= r[&1].bottom() + 3.0, "below the picture");
        // The same on top; and a long word makes the table wider.
        let r = by_red(&lay(&html.replace("aa aa", "aaaaaaaaaaaaaaaaaaaa"), &format!("{RESET}{css}figcaption{{caption-side:top}}"), 400.0));
        assert!(r[&3].bottom() <= r[&1].y && r[&3].w == 100.0, "{r:?}");
        // Neighbours share a cell, whatever is between two rows makes a row, and a row
        // group and a row do it too. A form or blanks between them are nothing.
        let css = "u{display:table;border-spacing:0}s{display:table-row}q{display:table-cell;width:10px;height:10px}p{display:table-row-group}\
                   i{display:block;width:20px;height:5px}";
        let c = |n: u8| format!("<i style='background:#{n:02x}0000'></i>");
        let html = format!(
            "<!doctype html><u>{}{}<s><q></q> {}</s> {}<p>{}</p></u><table><form></form><tr><td style='background:#090000;padding:0;height:7px'>",
            c(1),
            c(2),
            c(3),
            c(4),
            c(5)
        );
        let r = by_red(&lay(&html, &format!("{RESET}{css}table{{border-spacing:0}}"), 400.0));
        let at = |n: u8| (r[&n].x, r[&n].y);
        assert_eq!([at(1), at(2), at(3), at(4)], [(0.0, 0.0), (0.0, 5.0), (20.0, 10.0), (0.0, 20.0)]);
        assert_eq!(at(5), (0.0, 25.0));
        assert_eq!(at(9).0, 0.0);
    }

    #[test]
    fn fixed_tables_take_their_columns_from_the_first_row() {
        // GitHub's list of files: long commit messages must not widen it.
        let css = "table{table-layout:fixed;width:100%;border-spacing:0}td{padding:0;height:10px}";
        let d = lay(
            "<!doctype html><table><tr><td style='width:40%;background:#010000'><td style='background:#020000'>aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\
             <td style='width:50px;background:#030000'><tr><td colspan=3>aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa</table>",
            &format!("{RESET}{css}"),
            200.0,
        );
        let r = by_red(&d);
        assert_eq!([r[&1].w, r[&2].w, r[&3].w], [80.0, 70.0, 50.0]);
        let d = lay(
            "<!doctype html><table><colgroup><col span=2 style='width:30px'><col></colgroup><tr><td style='background:#010000'>\
             <td style='background:#020000'><td style='background:#030000'></table>",
            &format!("{RESET}{css}"),
            200.0,
        );
        let r = by_red(&d);
        assert_eq!([r[&1].w, r[&2].w, r[&3].w], [30.0, 30.0, 140.0]);
    }

    #[test]
    fn a_grids_natural_width_is_that_of_its_columns() {
        // GitHub's buttons: icon, label and arrow, each as wide as it is.
        let d = lay(
            "<!doctype html><div class=f><div class=g style='grid-template-columns:min-content minmax(0,auto) min-content;background:#010000'>\
             <i style='width:10px'></i><b>aaaaaaaa</b><i style='width:10px'></i></div></div>\
             <div class=f><div class=g style='grid-template-columns:1fr 1fr;background:#020000'><b>aaaa</b><b>aa</b></div></div>\
             <div class=f><div class=g style='grid-template-columns:repeat(4,1fr);gap:0 5px;background:#030000'><b style='grid-column:span 4'>aaaaaaaa</b></div></div>",
            &format!("{RESET}.f{{display:flex}}.g{{display:grid;height:10px}}i,b{{display:block;font-weight:400}}"),
            400.0,
        );
        let r = by_red(&d);
        assert_eq!([r[&1].w, r[&2].w, r[&3].w], [60.0, 40.0, 40.0]);
    }

    #[test]
    fn content_sizes_and_auto_margins_between_offsets() {
        let css = "div{height:10px}.a{position:absolute;inset:0;margin:auto}";
        let d = lay(
            "<div style='background:#010000;width:fit-content'>aaaa</div><div style='background:#020000;width:max-content'>aaaaaaaaaa aaaaaaaaaa aaaaaaaaaa</div>\
             <div style='background:#030000;width:min-content'>aaaaaaaaaa aa</div>\
             <div class=a style='background:#040000;width:40px;height:20px'></div><div class=a style='background:#050000;width:fit-content;height:fit-content'>aaaa</div>\
             <div class=a style='background:#060000;max-width:60px;height:10px;margin:0 auto'></div><div class=a style='background:#070000;width:20px;margin:0 0 0 auto'></div>",
            &format!("{RESET}{css}"),
            100.0,
        );
        let r = by_red(&d);
        assert_eq!([r[&1].w, r[&2].w, r[&3].w], [20.0, 160.0, 50.0]);
        let h = 600.0; // the viewport's height in these tests
        let place = |i: u8| (r[&i].x, r[&i].y + r[&i].h / 2.0, r[&i].w);
        assert_eq!(place(4), (30.0, h / 2.0, 40.0));
        assert_eq!(place(5), (40.0, h / 2.0, 20.0));
        assert_eq!((r[&6].x, r[&6].w), (20.0, 60.0));
        assert_eq!((r[&7].x, r[&7].w), (80.0, 20.0));
    }

    #[test]
    fn what_the_painter_moves_is_wrapped_with_all_that_is_in_it() {
        use oxide_css::animate::{Composited, Target};
        let doc = oxide_html::parse(
            "<body style='margin:0'><div style='transform:scale(2);transform-origin:0 0;width:100px'>\
             <div id=a style='width:50px;height:20px;background:red;transform:translateX(10px)'>\
             <p style='position:absolute;margin:0;left:5px;top:3px;width:4px;height:4px;background:blue'></p></div></div></body>",
        );
        let styles = oxide_css::compute_styles(&doc, &[], &oxide_css::StyleContext::default());
        let a =
            doc.descendants(oxide_html::Document::ROOT).find(|n| doc.element(*n).is_some_and(|e| e.id.as_deref() == Some("a"))).unwrap();
        let list = |composited| {
            let mut styles = styles.clone();
            styles.composite(a, composited);
            layout_document(&doc, &styles, 400.0, 300.0, &mut FixedMeasurer, &|_| None).0
        };
        let rects = |l: &DisplayList| -> Vec<Rect> {
            l.items.iter().filter_map(|i| if let PaintItem::Rect { rect, .. } = i { Some(*rect) } else { None }).collect()
        };
        let plain = list(None);
        let l = list(Some(Composited { target: Target::element(a), moves: true, fades: false, turns: false }));
        let want = [Rect::new(20.0, 0.0, 100.0, 40.0), Rect::new(30.0, 6.0, 8.0, 8.0)];
        assert_eq!((rects(&plain), rects(&l)), (want.to_vec(), want.to_vec()));
        assert!(matches!(l.items.first(), Some(PaintItem::PushEffect(0))) && matches!(l.items.last(), Some(PaintItem::PopEffect)));
        let s = styles.get(a).unwrap();
        // As laid out, nothing moves; 30px instead of 10 is 40 more on the page.
        let mut t = s.whole_transform().unwrap();
        let same = l.effects[0].placed(&t, s.transform_origin).rect(want[1]);
        assert!((same.x - 30.0).abs() < 1e-3 && (same.w - 8.0).abs() < 1e-3);
        t.x.px = 30.0;
        assert!((l.effects[0].placed(&t, s.transform_origin).rect(want[1]).x - 70.0).abs() < 1e-3);
        assert_eq!(l.effects[0].bounds, want[0]);
    }

    #[test]
    fn translate_and_scale_properties_go_around_transform() {
        // Tailwind centres dialogs with `translate`.
        let d = lay(
            "<div style='background:#010000;width:40px;height:10px;position:absolute;left:50%;translate:-50% 5px;transform:translateX(3px)'></div>\
             <div style='background:#020000;width:40px;height:10px;position:absolute;left:0;top:0;scale:0.5'></div>",
            RESET,
            100.0,
        );
        let r = by_red(&d);
        assert_eq!((r[&1].x, r[&1].y), (33.0, 5.0));
        assert_eq!((r[&2].x, r[&2].y, r[&2].w), (10.0, 2.5, 20.0));
    }

    #[test]
    fn modal_dialogs_are_in_front_with_a_backdrop() {
        let doc = oxide_html::parse(
            "<body style='margin:0'><div style='transform:translateX(9px);overflow:hidden;width:50px;height:50px;opacity:0.5;z-index:1;position:relative'>\
             <dialog id=d open style='width:40px;height:20px;padding:0;border:0;background:#010000'></dialog></div>\
             <div id=top style='position:fixed;inset:0;z-index:2147483647;background:#020000'></div><dialog>closed</dialog>",
        );
        let id = |s: &str| doc.descendants(Document::ROOT).find(|&n| doc.element(n).and_then(|e| e.attr("id")) == Some(s)).unwrap();
        let mut ctx = oxide_css::StyleContext::default();
        ctx.state.modals[0] = Some(id("d"));
        let sheet = oxide_css::parse_stylesheet("dialog::backdrop { background: #030000 }");
        let styles = compute_styles(&doc, &[&sheet], &ctx);
        let list = layout_document(&doc, &styles, 200.0, 100.0, &mut FixedMeasurer, &|_| None).0;
        let reds: Vec<(u8, Rect)> = list
            .items
            .iter()
            .filter_map(|i| if let PaintItem::Rect { rect, color, .. } = i { Some((color.r, *rect)) } else { None })
            .collect();
        assert_eq!(
            reds,
            [(2, Rect::new(0.0, 0.0, 200.0, 100.0)), (3, Rect::new(0.0, 0.0, 200.0, 100.0)), (1, Rect::new(80.0, 40.0, 40.0, 20.0))]
        );
        assert_eq!(list.geometry.element_boxes()[&id("d")].rect, Rect::new(80.0, 40.0, 40.0, 20.0), "without its backdrop");
        assert_eq!(list.hit_at(5.0, 5.0), Some(id("d")), "what is behind can't be hit");
    }

    /// Rects by background red value.
    fn by_red(d: &DisplayList) -> HashMap<u8, Rect> {
        d.items.iter().filter_map(|i| if let PaintItem::Rect { rect, color, .. } = i { Some((color.r, *rect)) } else { None }).collect()
    }

    #[test]
    fn boxes_without_offsets_stay_where_they_would_have_been() {
        // YouTube's tooltips and Subscribe animation: the parent of the absolutely
        // positioned box isn't its containing block, which put it in that one's corner.
        let d = lay(
            "<div class=cb><div style='height:20px'></div><div style='padding:3px'><div style='height:7px'></div><i class='a c1'></i></div>\
             <div class=f style='justify-content:center;align-items:center;height:40px'><i class='a c2'></i></div>\
             <div class=f style='flex-direction:column;align-items:flex-end;height:40px'><i class='a c3' style='top:0'></i></div>\
             <div class=cb style='top:5px'><p><i class='a c4' style='position:fixed'></i></p></div></div>",
            &format!(
                "{RESET} p {{ margin: 0 }} .cb {{ position: relative }} .f {{ display: flex }} .a {{ position: absolute; width: 10px; height: 10px }} \
                 .c1 {{ background: rgb(1,0,0) }} .c2 {{ background: rgb(2,0,0) }} .c3 {{ background: rgb(3,0,0) }} .c4 {{ background: rgb(4,0,0) }}"
            ),
            100.0,
        );
        let r = by_red(&d);
        assert_eq!((r[&1].x, r[&1].y), (3.0, 30.0));
        assert_eq!((r[&2].x, r[&2].y), (45.0, 33.0 + 15.0), "aligned as the container's only item");
        assert_eq!((r[&3].x, r[&3].y), (90.0, 0.0), "an axis with offsets ignores the static position");
        assert_eq!((r[&4].x, r[&4].y), (0.0, 118.0), "fixed: seen through a nearer positioned box");
    }

    #[test]
    fn overflowing_items_are_centred_and_buttons_centre_their_contents() {
        // YouTube's round buttons: a 24 px icon in 8 px of content width.
        let d = lay(
            "<div class=f style='width:8px;height:10px;justify-content:center;align-items:center;margin-left:16px'><i class=c1></i></div>\
             <button><i class=c2></i></button>",
            &format!(
                "{RESET} .f {{ display: flex }} i {{ display: inline-block; flex: none; width: 24px; height: 24px; vertical-align: top }} \
                 .c1 {{ background: rgb(1,0,0) }} .c2 {{ background: rgb(2,0,0) }} button {{ display: block; width: 64px; height: 40px; border: 0; padding: 0 }}"
            ),
            100.0,
        );
        let r = by_red(&d);
        assert_eq!((r[&1].x, r[&1].y), (8.0, -7.0));
        assert_eq!((r[&2].x, r[&2].y), (20.0, 18.0), "in the middle of the button");
    }

    #[test]
    fn auto_margins_centre_whatever_leaves_space() {
        // example.com, and most sites' content column.
        let d = lay(
            "<div class=a></div><div class=b></div><button></button>",
            &format!(
                "{RESET} div {{ height: 5px; margin: 0 auto }} .a {{ max-width: 100px; background: rgb(1,0,0) }} .b {{ background: rgb(2,0,0) }} \
                 button {{ display: block; margin: 0 auto; border: 0; padding: 0 5px; background: rgb(3,0,0) }}"
            ),
            500.0,
        );
        let r = by_red(&d);
        assert_eq!((r[&1].x, r[&1].w), (200.0, 100.0));
        assert_eq!((r[&2].x, r[&2].w), (0.0, 500.0));
        assert_eq!((r[&3].x, r[&3].w), (245.0, 10.0), "a button is as wide as its label");
    }

    #[test]
    fn long_text_ends_in_an_ellipsis() {
        // 5 px per character.
        let clamp = "display:-webkit-box;-webkit-box-orient:vertical;-webkit-line-clamp:2;overflow:hidden;width:50px;background:rgb(9,0,0)";
        let line = "overflow:hidden;text-overflow:ellipsis;white-space:nowrap;width:50px";
        let shown = |style: &str, html: &str| {
            let d = lay(&format!("<div style='{style}'>{html}</div>"), RESET, 400.0);
            (texts(&d).into_iter().map(|t| t.0).collect::<Vec<_>>(), rects(&d).first().map(|r| r.h))
        };
        let (t, h) = shown(clamp, "aaaa bbbb <b>cccc dddddd</b> eeee ffff");
        assert_eq!((t.concat(), h), ("aaaa bbbbcccc…".into(), Some(40.0)));
        assert_eq!(shown(clamp, "aaaa bbbb cccc").0.concat(), "aaaa bbbbcccc", "it fits");
        // The shortened posts on Reddit: what follows is in other blocks.
        let (t, h) = shown(clamp, "<p>aaaa<p>bbbb<p>cccc<ul><li>dddd</ul>");
        assert_eq!((t.concat(), h), ("aaaabbbb…".into(), Some(60.0)), "with a margin above each");
        assert_eq!(shown(clamp, "<p>aaaa<p>bbbb<p></p>").0.concat(), "aaaabbbb", "nothing follows");
        let plain = clamp.replace("display:-webkit-box", "display:block");
        assert_eq!(shown(&plain, "aaaa bbbb cccc dddd eeee").0.concat(), "aaaa bbbbcccc ddddeeee", "only in the old flexbox");
        assert_eq!(shown(line, "aaaa <b>bbbb</b> cccc").0.concat(), "aaaabbbb…");
        assert_eq!(shown(line, "aaaa<p>bbbb bbbb bbbb</p>").0.concat(), "aaaabbbb bbbb bbbb", "not inherited");
        assert_eq!(shown(&line.replace("overflow:hidden", ""), "aaaa bbbb cccc").0.concat(), "aaaa bbbb cccc");
    }

    #[test]
    fn white_space_makes_no_flex_item() {
        // YouTube's view count: `white-space: pre` on a flex container of hidden elements.
        let d = lay(
            "<div class=f>\n   <i></i>\n  </div>",
            &format!("{RESET} .f {{ display: inline-flex; white-space: pre; background: red }}"),
            400.0,
        );
        assert_eq!(rects(&d).first().map_or(0.0, |r| r.w), 0.0);
    }

    #[test]
    fn inline_elements_reach_around_what_is_in_them() {
        let doc = oxide_html::parse("<!doctype html><body><div><span id=s><a>one</a> <a>two</a></span></div>");
        let styles = compute_styles(&doc, &[&parse_stylesheet(RESET)], &StyleContext::default());
        let d = layout_document(&doc, &styles, 400.0, 600.0, &mut FixedMeasurer, &|_| None).0;
        let span = doc.find_element("span").unwrap();
        let b = d.element_boxes().into_iter().find(|(n, _)| *n == span).unwrap().1;
        assert_eq!((b[0], b[2]), (0.0, 35.0));
    }

    #[test]
    fn boxes_out_of_flow_do_not_break_lines() {
        let d = lay(
            "<div>one <i style='position:absolute;width:1px;height:1px'></i>two</div><div>one <b style='float:right'>f</b>two</div>",
            RESET,
            400.0,
        );
        let t = texts(&d);
        let ys: Vec<f32> = t.iter().map(|t| t.2).collect();
        // (What comes after a box of its own is in a text node of its own.)
        assert_eq!(ys, [0.0, 0.0, ys[2], ys[2], ys[2]], "{t:?}");
    }

    #[test]
    fn absolute_and_hidden_overflow() {
        let d = lay(
            "<div class=r><span class=a>abs</span>x</div><div class=sr>secret text</div>",
            &format!(
                "{RESET} .r {{ position: relative; height: 50px }} .a {{ position: absolute; right: 0; top: 10px }} .sr {{ width: 1px; height: 1px; overflow: hidden }}"
            ),
            300.0,
        );
        let t = texts(&d);
        let abs = t.iter().find(|x| x.0 == "abs").unwrap();
        assert_eq!((abs.1, abs.2), (285.0, 10.0));
        assert!(d.geometry.spaces.iter().any(|s| s.clips() && s.clip.w == 1.0));
    }

    #[test]
    fn video_absolutely_positioned_inside_a_hidden_overflow_player() {
        // YouTube hides an ended video with `top: -height` inside its `overflow: hidden`
        // player; the video must be clipped by the player.
        let d = lay(
            "<div class=pad></div><div class=player><div class=c><video class=v></video></div></div>",
            &format!(
                "{RESET} .pad {{ height: 100px }} .player {{ position: relative; overflow: hidden; width: 200px; height: 100px }} .c {{ position: relative }} .v {{ position: absolute; left: 0; top: -150px; width: 200px; height: 150px }}"
            ),
            400.0,
        );
        let mut clip: Vec<Rect> = Vec::new();
        let mut seen = None;
        for i in &d.items {
            match i {
                PaintItem::PushSpace { space, .. } => clip.push(d.geometry.spaces[*space].clip),
                PaintItem::PopSpace => {
                    clip.pop();
                }
                PaintItem::Image { rect, .. } => seen = Some((*rect, clip.clone())),
                _ => {}
            }
        }
        let (rect, clips) = seen.expect("the video is painted");
        assert_eq!((rect.y, rect.h), (-50.0, 150.0));
        assert!(clips.iter().any(|c| c.y == 100.0 && c.h == 100.0), "clipped by the player: {clips:?}");
    }

    #[test]
    fn pointer_events_none_boxes_are_not_hit() {
        // YouTube's player overlays (gradients, caption windows) lie over the video with
        // `pointer-events: none`; clicks must reach the video under them.
        let html = "<div class=player><div class=under>video</div><div class=over>caption</div></div>";
        let css = format!(
            "{RESET} .player {{ position: relative; width: 200px; height: 100px }} .under {{ width: 200px; height: 100px }} .over {{ position: absolute; left: 0; top: 0; width: 200px; height: 100px; background: blue }}"
        );
        let doc = oxide_html::parse(html);
        let class = |c: &str| {
            doc.descendants(oxide_html::Document::ROOT).find(|&n| doc.element(n).is_some_and(|e| e.attr("class") == Some(c))).unwrap()
        };
        let top = |css: &str| {
            let sheet = parse_stylesheet(css);
            let styles = compute_styles(&doc, &[&sheet], &StyleContext::default());
            layout_document(&doc, &styles, 400.0, 600.0, &mut FixedMeasurer, &|_| None).0.hit_at(150.0, 50.0)
        };
        let over = class("over");
        assert!(matches!(top(&css), Some(n) if n == over || doc.node(n).parent == Some(over)));
        let none = format!("{css} .over {{ pointer-events: none }}");
        assert_eq!(top(&none), Some(class("under")));
    }
    #[test]
    fn adjacent_inline_blocks_wrap() {
        let d = lay(
            "<p><span>aaaa</span><span>bbbb</span><span>cccc</span></p>",
            &format!("{RESET} p {{ margin: 0; width: 50px }} span {{ display: inline-block }}"),
            400.0,
        );
        let ys: Vec<f32> = texts(&d).iter().map(|t| t.2).collect();
        assert_eq!(ys.len(), 3);
        assert!(ys[0] < ys[2], "inline-blocks should wrap: {ys:?}");
    }

    #[test]
    fn pictures_keep_to_their_least_and_greatest_heights() {
        let css = "body{margin:0}div{width:100px}img{display:block;object-fit:cover}";
        let html = "<div><img id=a style='width:100%;min-height:80px'></div><div><img id=b style='width:100%;max-height:20px'></div>\
             <div style='height:30px'><img id=c style='max-width:100%;max-height:100%'></div>\
             <div style='height:300px'><img id=d style='max-width:100%;max-height:100%'></div>";
        let doc = oxide_html::parse(html);
        let styles = compute_styles(&doc, &[&parse_stylesheet(css)], &StyleContext::default());
        let list = layout_document(&doc, &styles, 400.0, 600.0, &mut FixedMeasurer, &|_| Some((200.0, 100.0))).0;
        let b = boxes_by_id(&doc, &list);
        let sizes = ["a", "b", "c", "d"].map(|n| (b[n].w, b[n].h));
        assert_eq!(sizes, [(100.0, 80.0), (100.0, 20.0), (60.0, 30.0), (100.0, 50.0)]);
        let drawn = list.items.iter().filter_map(|i| if let PaintItem::Image { rect, .. } = i { Some((rect.w, rect.h)) } else { None });
        assert_eq!(drawn.collect::<Vec<_>>(), sizes);
    }

    #[test]
    fn images_use_intrinsic_size_and_keep_aspect_ratio() {
        let doc =
            oxide_html::parse("<body style='margin:0'><img src=a.png><img src=b.png style='max-width:100px'><div class=m></div></body>");
        let sheet = parse_stylesheet(".m { width: 16px; height: 16px; background-color: red; mask-image: url(i.svg) }");
        let styles = compute_styles(&doc, &[&sheet], &StyleContext::default());
        let sizes = |_: boxes::Pictured<'_>| Some((200.0, 100.0));
        let d = layout_document(&doc, &styles, 800.0, 600.0, &mut FixedMeasurer, &sizes).0;
        let imgs: Vec<Rect> = d
            .items
            .iter()
            .filter_map(|i| match i {
                PaintItem::Image { rect, .. } => Some(*rect),
                _ => None,
            })
            .collect();
        assert_eq!((imgs[0].w, imgs[0].h), (200.0, 100.0));
        assert_eq!((imgs[1].w, imgs[1].h), (100.0, 50.0));
        let mask = d
            .items
            .iter()
            .find_map(|i| match i {
                PaintItem::BackgroundImage { layer, .. } => Some(layer.clone()),
                _ => None,
            })
            .unwrap();
        assert_eq!(mask.mask, Some(Rgba::rgb(0xff0000)));
        assert!(
            !d.items.iter().any(|i| matches!(i, PaintItem::Rect { rect, .. } if rect.w == 16.0)),
            "masked colour is not painted directly"
        );
    }

    #[test]
    fn an_aspect_ratio_makes_one_size_from_the_other() {
        let box_of = |html: &str| {
            let css = format!("{RESET} .b {{ background: rgb(1,0,0) }}");
            let r = by_red(&lay(html, &css, 400.0))[&1];
            (r.w, r.h)
        };
        assert_eq!(box_of("<div class=b style='aspect-ratio:2'></div>"), (400.0, 200.0));
        assert_eq!(box_of("<div class=b style='aspect-ratio:2;height:50px'></div>"), (100.0, 50.0));
        assert_eq!(box_of("<div class=b style='aspect-ratio:2;width:80px;height:50px'></div>"), (80.0, 50.0));
        // `box-sizing`: the ratio is the border box's or the content's.
        let padded = "width:100px;padding:10px;aspect-ratio:1";
        assert_eq!(box_of(&format!("<div class=b style='{padded}'></div>")), (120.0, 120.0));
        assert_eq!(box_of("<div class=b style='width:100px;padding:10px 20px;aspect-ratio:1'></div>"), (140.0, 120.0));
        assert_eq!(
            box_of("<div class=b style='width:100px;padding:10px 20px;aspect-ratio:1;box-sizing:border-box'></div>"),
            (100.0, 100.0)
        );
        // More in it than fits: it grows, unless told not to.
        let tall = "<div style='height:90px'></div></div>";
        assert_eq!(box_of(&format!("<div class=b style='width:100px;aspect-ratio:2'>{tall}")), (100.0, 90.0));
        assert_eq!(box_of(&format!("<div class=b style='width:100px;aspect-ratio:2;min-height:0'>{tall}")), (100.0, 50.0));
        assert_eq!(box_of(&format!("<div class=b style='width:100px;aspect-ratio:2;overflow:hidden'>{tall}")), (100.0, 50.0));
        assert_eq!(box_of(&format!("<div class=b style='display:flex;width:100px;aspect-ratio:2'>{tall}")), (100.0, 90.0));
        assert_eq!(box_of("<div class=b style='width:200px;aspect-ratio:1;max-height:60px'></div>"), (200.0, 60.0));
        // Inline blocks, floats and absolutely positioned boxes.
        assert_eq!(box_of("<div class=b style='display:inline-block;height:40px;aspect-ratio:3/2'></div>"), (60.0, 40.0));
        assert_eq!(box_of("<div class=b style='float:left;height:40px;aspect-ratio:3/2'></div>"), (60.0, 40.0));
        assert_eq!(box_of("<div class=b style='position:absolute;left:0;height:40px;aspect-ratio:3/2'></div>"), (60.0, 40.0));
        let inside = |s: &str| {
            box_of(&format!(
                "<div style='position:relative;width:100px;height:50px'><div class=b style='position:absolute;{s}'></div></div>"
            ))
        };
        assert_eq!(inside("top:0;bottom:0;left:0;aspect-ratio:1"), (50.0, 50.0));
        assert_eq!(inside("inset:0;aspect-ratio:1"), (100.0, 100.0));
        // What is in it can take a share of its height.
        assert_eq!(box_of("<div style='width:100px;aspect-ratio:1/2'><div class=b style='height:50%'></div></div>"), (100.0, 100.0));
        // Ratios that say nothing, and absurd ones.
        for r in ["0/0", "0", "1/0", "auto", "nonsense"] {
            assert_eq!(box_of(&format!("<div class=b style='aspect-ratio:{r}'>x</div>")), (400.0, 20.0), "{r}");
        }
        for r in ["1e30", "1/1e30", "1e-30", "1e30/1e-30"] {
            let (w, h) = box_of(&format!("<div class=b style='width:100px;aspect-ratio:{r}'>x</div>"));
            assert!(w.is_finite() && h.is_finite() && h >= 20.0, "{r}: {w} x {h}");
            let (w, h) = box_of(&format!("<div class=b style='height:100px;float:left;aspect-ratio:{r}'>x</div>"));
            assert!(w.is_finite() && h.is_finite(), "{r}: {w} x {h}");
        }
    }

    #[test]
    fn an_aspect_ratio_holds_in_flex_and_grid() {
        let boxes = |html: &str| {
            let css = format!("{RESET} .b {{ background: rgb(1,0,0) }} .c {{ background: rgb(2,0,0) }}");
            let r = by_red(&lay(html, &css, 400.0));
            r.get(&1).map(|r| (r.w, r.h))
        };
        let b = |s: &str| format!("<div class=b style='{s}'></div>");
        let flex = |of: &str, s: &str| boxes(&format!("<div style='display:flex;{of}'>{}</div>", b(s)));
        assert_eq!(flex("height:50px", "aspect-ratio:2"), Some((100.0, 50.0)), "stretched, then as wide as that says");
        assert_eq!(flex("", "aspect-ratio:2;flex:1"), Some((400.0, 200.0)));
        assert_eq!(flex("align-items:flex-start", "aspect-ratio:2;height:30px"), Some((60.0, 30.0)));
        assert_eq!(flex("flex-direction:column", "aspect-ratio:2"), Some((400.0, 200.0)));
        assert_eq!(flex("flex-direction:column;align-items:center", "aspect-ratio:2;height:30px"), Some((60.0, 30.0)));
        let grid = |of: &str, s: &str| boxes(&format!("<div style='display:grid;{of}'>{}<p></p><p></p></div>", b(s)));
        assert_eq!(grid("grid-template-columns:100px", "aspect-ratio:4;height:50px"), Some((200.0, 50.0)), "wider than its column");
        assert_eq!(grid("grid-template-columns:300px", "aspect-ratio:2;height:50px;justify-self:stretch"), Some((300.0, 50.0)));
        // A container grows with what is in it, stretched or not.
        for of in ["display:flex", "display:flex;align-items:flex-end", "display:grid"] {
            let html = format!("<div class=b style='{of};width:200px;aspect-ratio:2'><div><div style='height:180px'></div></div></div>");
            assert_eq!(boxes(&html), Some((200.0, 180.0)), "{of}");
            assert_eq!(boxes(&html.replace("180px", "20px")), Some((200.0, 100.0)), "{of}");
        }
        assert_eq!(grid("grid-template-columns:repeat(4,1fr)", "aspect-ratio:1"), Some((100.0, 100.0)));
        assert_eq!(grid("grid-template-columns:repeat(4,1fr)", "aspect-ratio:1;height:20px"), Some((20.0, 20.0)));
    }

    #[test]
    fn pictures_keep_their_shape_or_take_the_one_they_are_told() {
        let at = |img: &str, own: Option<(f32, f32)>| {
            let doc = oxide_html::parse(&format!("<body style='margin:0;line-height:0'>{img}</body>"));
            let styles = compute_styles(&doc, &[], &StyleContext::default());
            let d = layout_document(&doc, &styles, 400.0, 600.0, &mut FixedMeasurer, &|_| own).0;
            d.items
                .iter()
                .find_map(|i| match i {
                    PaintItem::Image { rect, fit, .. } => Some(((rect.w, rect.h), *fit)),
                    _ => None,
                })
                .unwrap()
        };
        let own = Some((200.0, 100.0));
        assert_eq!(at("<img src=a style='width:50px'>", own).0, (50.0, 25.0));
        assert_eq!(at("<img src=a style='height:50px'>", own).0, (100.0, 50.0));
        assert_eq!(at("<img src=a style='width:50px;aspect-ratio:1'>", own).0, (50.0, 50.0));
        assert_eq!(at("<img src=a style='width:50px;aspect-ratio:auto 1'>", own).0, (50.0, 25.0));
        assert_eq!(at("<img src=a style='width:50px;aspect-ratio:auto 1'>", None).0, (50.0, 50.0));
        // The attributes keep its place until it is there.
        assert_eq!(at("<img src=a width=300 height=100 style='max-width:150px;height:auto'>", None).0, (150.0, 50.0));
        assert_eq!(at("<canvas width=60 height=20></canvas>", None).0, (60.0, 20.0));
        assert_eq!(at("<canvas width=60 height=20 style='width:120px'></canvas>", None).0, (120.0, 40.0));
        let (size, fit) =
            at("<img src=a style='width:50px;height:50px;object-fit:cover;object-position:right 3px;border-radius:9px'>", own);
        assert_eq!((size, fit.fit, fit.radius), ((50.0, 50.0), oxide_css::style::ObjectFit::Cover, [9.0; 4]));
        assert_eq!((fit.position.0.percent, fit.position.1.px), (100.0, 3.0));
        for r in ["0/0", "1e30", "1/1e30"] {
            let ((w, h), _) = at(&format!("<img src=a style='width:50px;aspect-ratio:{r}'>"), own);
            assert!(w.is_finite() && h.is_finite());
        }
    }

    #[test]
    fn pictures_keep_their_shape_whatever_holds_them() {
        let at = |html: &str| {
            let doc = oxide_html::parse(&format!("<body style='margin:0;line-height:0'>{html}</body>"));
            let styles = compute_styles(&doc, &[], &StyleContext::default());
            let d = layout_document(&doc, &styles, 400.0, 600.0, &mut FixedMeasurer, &|_| Some((200.0, 100.0))).0;
            let rect = d.items.iter().find_map(|i| match i {
                PaintItem::Image { rect, .. } => Some((rect.w, rect.h)),
                _ => None,
            });
            rect.unwrap()
        };
        // A share of a height that is known says how wide it is.
        for img in ["", "display:block;", "float:left;", "display:inline-block;", "position:absolute;"] {
            let html = format!("<div style='height:200px;position:relative'><img src=a style='{img}height:25%'></div>");
            assert_eq!(at(&html), (100.0, 50.0), "{img}");
            let html = html.replace("25%", "50%;max-width:80px");
            assert_eq!(at(&html), (80.0, 100.0), "{img}");
        }
        for of in ["display:flex", "display:flex;align-items:center", "display:flex;flex-direction:column;align-items:flex-start"] {
            assert_eq!(at(&format!("<div style='{of};height:200px'><img src=a style='height:25%'></div>")), (100.0, 50.0), "{of}");
        }
        // Of one that isn't, it says nothing.
        assert_eq!(at("<div><img src=a style='height:25%'></div>"), (200.0, 100.0));
        // A grid's cells don't pull at it unless told to.
        let grid = |of: &str, img: &str| {
            at(&format!("<div style='display:grid;grid-template:200px / 300px;{of}'><img src=a style='{img}'></div>"))
        };
        assert_eq!(grid("", ""), (200.0, 100.0));
        assert_eq!(grid("", "width:100px"), (100.0, 50.0));
        assert_eq!(grid("", "width:100%"), (300.0, 150.0));
        assert_eq!(grid("", "max-width:100px"), (100.0, 50.0));
        assert_eq!(grid("", "height:25%"), (100.0, 50.0));
        assert_eq!(grid("align-items:stretch;justify-items:stretch", ""), (300.0, 200.0));
        assert_eq!(grid("", "width:100%;height:100%"), (300.0, 200.0));
    }

    /// The backgrounds and shadows painted, in order.
    fn painted(d: &DisplayList) -> Vec<String> {
        let show = |r: &Rect| format!("{},{} {}x{}", r.x, r.y, r.w, r.h);
        let name = |i: &PaintItem| match i {
            PaintItem::Rect { rect, .. } => Some(format!("colour {}", show(rect))),
            PaintItem::BackgroundImage { rect, area, layer, .. } => {
                let url = layer.image.url().map_or("gradient".into(), |u| format!("{u:?}").replace('"', ""));
                Some(format!("{url} {} in {}", show(rect), show(area)))
            }
            PaintItem::Shadow { rect, .. } => Some(format!("shadow {}", show(rect))),
            PaintItem::Inset { rect, around, .. } => Some(format!("inset {} in {}", show(rect), show(&around.0))),
            PaintItem::Border { .. } => Some("border".into()),
            _ => None,
        };
        d.items.iter().filter_map(name).collect()
    }

    #[test]
    fn backgrounds_and_shadows_are_painted_in_layers() {
        let d = lay(
            "<div style='width:100px;height:50px;padding:5px;border:2px solid blue;box-shadow:0 0 0 3px red, inset 1px 2px 4px 6px red;\
             background:url(a),url(b) content-box,padding-box linear-gradient(red,blue) red'></div>",
            RESET,
            400.0,
        );
        assert_eq!(
            painted(&d),
            [
                "shadow -3,-3 120x70",
                "colour 2,2 110x60",
                "gradient 2,2 110x60 in 2,2 110x60",
                "b 7,7 100x50 in 7,7 100x50",
                "a 0,0 114x64 in 2,2 110x60",
                "inset 9,10 98x48 in 2,2 110x60",
                "border",
            ]
        );
    }

    #[test]
    fn the_canvas_takes_the_images_of_the_root_or_the_body() {
        let d = lay("<body><div style='height:700px'></div></body>", "body { margin: 10px; background: url(a), url(b) red }", 400.0);
        assert_eq!(painted(&d), ["b 0,0 400x710 in 0,0 400x710", "a 0,0 400x710 in 0,0 400x710"]);
        assert_eq!(d.background, Some(Rgba::rgb(0xff0000)));
        // The root's come first; then the body keeps its own.
        let css = "html { background: url(r) } body { margin: 10px; height: 30px; background: url(a) }";
        assert_eq!(painted(&lay("<body></body>", css, 400.0)), ["r 0,0 400x600 in 0,0 400x40", "a 10,10 380x30 in 10,10 380x30"]);
        // The body's colour stays with it then, and is painted once if not.
        let d = lay("<body></body>", "html { background: url(r) } body { height: 30px; background: red }", 400.0);
        assert_eq!((d.background, rects(&d).len()), (None, 1));
        let d = lay("<body></body>", "body { margin: 10px; height: 30px; background: rgb(0 0 255 / .5) }", 400.0);
        assert_eq!((d.background.is_some(), rects(&d).len()), (true, 0));
        // Places in the box are the root's.
        let css = "html { padding: 5px } body { border: 20px solid; padding: 30px; background: url(a) content-box }";
        assert!(painted(&lay("<body></body>", css, 400.0))[0].contains("in 5,5 "), "{:?}", painted(&lay("<body></body>", css, 400.0)));
    }

    #[test]
    fn many_shadows_on_many_boxes_end() {
        let shadows = vec!["0 0 1px red"; 4000].join(",");
        let html = "<i></i>".repeat(4000);
        let t = Instant::now();
        let d = lay(&html, &format!("i {{ display: block; height: 1px; box-shadow: {shadows} }}"), 400.0);
        assert!(d.items.len() < 5_000_000 && t.elapsed().as_secs() < 20, "{} in {:?}", d.items.len(), t.elapsed());
    }

    #[test]
    fn a_dark_page_says_so() {
        let dark = |css: &str, dark: bool| {
            let doc = oxide_html::parse("<body>x</body>");
            let sheet = parse_stylesheet(css);
            let mut cx = StyleContext::default();
            cx.media.dark = dark;
            layout_document(&doc, &compute_styles(&doc, &[&sheet], &cx), 400.0, 600.0, &mut FixedMeasurer, &|_| None).0.dark
        };
        assert!(dark(":root { color-scheme: light dark }", true));
        assert!(!dark(":root { color-scheme: light dark }", false) && !dark("", true));
    }

    #[test]
    fn lone_cells_and_rows_get_a_table() {
        let css = format!("{RESET} b {{ display: table-cell; font-weight: 400 }} .r {{ display: table-row }}");
        // Side by side, as wide as their text, whatever white space is between them.
        let d = lay("<div>one<b>aa</b> <b>bb</b>\n<b>cc</b>two</div>", &css, 300.0);
        let t: Vec<(String, f32)> = texts(&d).into_iter().map(|t| (t.0, t.2)).collect();
        let y: Vec<f32> = t.iter().map(|t| t.1).collect();
        assert_eq!((t.len(), y[0] < y[1], y[1] == y[2], y[2] == y[3], y[3] < y[4]), (5, true, true, true, true), "{t:?}");
        // Rows share columns.
        let d = lay("<div><div class=r><b>a</b><b>b</b></div><div class=r><b>long</b><b>c</b></div></div>", &css, 300.0);
        let x: Vec<f32> = texts(&d).iter().map(|t| t.1).collect();
        assert_eq!((x[0], x[1]), (x[2], x[3]));
        // The old way to centre something.
        let d = lay("<div style='display:table-cell;height:100px;vertical-align:middle'>mid</div>", &css, 300.0);
        assert_eq!(texts(&d)[0].2, 40.0);
        // A float ends a table; what is out of flow doesn't, and stays behind it.
        let d = lay("<b>a</b><i style='float:left'>f</i><b>b</b>", &css, 300.0);
        let t = texts(&d);
        assert!(t[0].0 == "a" && t[1].2 > t[0].2 && t[2].2 > t[0].2, "{t:?}");
        let d = lay("<b>a</b><i style='position:absolute'>p</i><b>b</b>", &css, 300.0);
        let y = |s: &str| texts(&d).into_iter().find(|t| t.0 == s).unwrap().2;
        assert!(y("a") == y("b") && y("p") > y("a"));
        // A real table's parts stay in it.
        let d = lay("<table><tr><td>a<td>b</table>", &css, 300.0);
        assert_eq!(texts(&d)[0].2, texts(&d)[1].2);
    }

    #[test]
    fn list_markers_and_links() {
        let d = lay("<ol><li>one</li><li><a href=/x>two</a></li></ol>", RESET, 300.0);
        let t: Vec<String> = texts(&d).into_iter().map(|t| t.0).collect();
        assert!(t.contains(&"1.".to_string()) && t.contains(&"2.".to_string()), "{t:?}");
        assert_eq!(d.links.len(), 1);
        let r = d.links[0].rect;
        assert!(d.link_at(r.x + 1.0, r.y + 1.0).is_some());
    }

    #[test]
    fn whitespace_collapses_and_pre_preserves() {
        let d = lay("<p>  a \n  b  </p><pre>x  y\nz</pre>", &format!("{RESET} p, pre {{ margin: 0 }}"), 300.0);
        let t: Vec<String> = texts(&d).into_iter().map(|t| t.0).collect();
        assert_eq!(t, ["a b", "x  y", "z"]);
    }

    #[test]
    fn shadow_hosts_render_their_flat_tree() {
        let mut doc = oxide_html::parse("<div id=host><span slot=b>light-b</span> <span>light-a</span><span slot=gone>hidden</span></div>");
        let host =
            doc.descendants(oxide_html::Document::ROOT).find(|&n| doc.element(n).is_some_and(|e| e.id.as_deref() == Some("host"))).unwrap();
        let root = doc.attach_shadow(host);
        doc.set_inner_html(root, "<p>head</p><p><slot>fallback</slot></p><p><slot name=b></slot></p><p><slot name=c>fallback-c</slot></p>");
        let styles = compute_styles(&doc, &[], &StyleContext::default());
        let d = layout_document(&doc, &styles, 400.0, 600.0, &mut FixedMeasurer, &|_| None).0;
        let words: Vec<String> = texts(&d).into_iter().map(|t| t.0).filter(|t| !t.trim().is_empty()).collect();
        assert_eq!(words, ["head", "light-a", "light-b", "fallback-c"]);
    }

    #[test]
    fn textareas_wrap_scroll_to_the_caret_and_record_their_geometry() {
        let doc = oxide_html::parse(
            "<body style='margin:0;font-size:10px'><textarea id=t rows=2 style='font-size:10px;line-height:10px;padding:0;border:0;width:40px'></textarea></body>",
        );
        let t =
            doc.descendants(oxide_html::Document::ROOT).find(|&n| doc.element(n).is_some_and(|e| e.id.as_deref() == Some("t"))).unwrap();
        let mut form = FormState::default();
        // 5px characters: 8 fit on a 40px line.
        form.values.insert(t, "one two three\nfour".into());
        form.focus = Some(t);
        form.caret = 18;
        let styles = compute_styles(&doc, &[], &StyleContext::default());
        let d = layout_document_with(&doc, &styles, &form, 400.0, 600.0, &mut FixedMeasurer, &|_| None).0;
        let field = d.field(t).expect("text fields record their geometry");
        let starts: Vec<usize> = field.lines.iter().map(|l| l.start).collect();
        assert_eq!(starts, [0, 8, 14], "wrapped at a space, then at the line break");
        assert_eq!(field.rect.h, 20.0, "two rows tall");
        // The caret is on the third line, so the field scrolled one line down.
        assert_eq!(field.lines[2].y, field.rect.y + 10.0);
        let shown: Vec<String> = texts(&d).into_iter().map(|t| t.0).collect();
        assert_eq!(shown, ["three", "four"], "lines scrolled out of view aren't painted");
        // Clicks map to character boundaries.
        assert_eq!(d.caret_at(t, field.rect.x + 11.0, field.rect.y + 15.0, &crate::Scrolled::NOT), Some(16));
        assert_eq!(
            d.caret_at(t, field.rect.x + 100.0, field.rect.y - 50.0, &crate::Scrolled::NOT),
            Some(8),
            "above the field: the first line; past its text: the line end"
        );
    }

    #[test]
    fn the_focused_fields_selection_is_highlighted() {
        let doc = oxide_html::parse("<body style='margin:0'><input id=q style='font-size:10px;padding:0;border:0'></body>");
        let q =
            doc.descendants(oxide_html::Document::ROOT).find(|&n| doc.element(n).is_some_and(|e| e.id.as_deref() == Some("q"))).unwrap();
        let mut form = FormState::default();
        form.values.insert(q, "hello".into());
        form.focus = Some(q);
        form.anchor = Some(1);
        form.caret = 3;
        let styles = compute_styles(&doc, &[], &StyleContext::default());
        let d = layout_document_with(&doc, &styles, &form, 400.0, 600.0, &mut FixedMeasurer, &|_| None).0;
        let text_x = texts(&d)[0].1;
        let sel = d.items.iter().find_map(|i| match i {
            PaintItem::Rect { rect, color, .. } if color.a == 0x55 => Some(*rect),
            _ => None,
        });
        // 5px characters: "el" from 5px to 15px.
        assert_eq!(sel.map(|r| (r.x - text_x, r.w)), Some((5.0, 10.0)));
    }

    #[test]
    fn focused_inline_elements_get_a_ring_on_each_line() {
        let doc = oxide_html::parse("<body style='margin:0;font-size:10px;width:60px'>go <a id=l href=#>to the next page</a></body>");
        let l =
            doc.descendants(oxide_html::Document::ROOT).find(|&n| doc.element(n).is_some_and(|e| e.id.as_deref() == Some("l"))).unwrap();
        let state = oxide_css::ElementState { focus: Some(l), focus_visible: true, ..Default::default() };
        let styles = compute_styles(&doc, &[], &StyleContext { state, ..Default::default() });
        let d = layout_document(&doc, &styles, 400.0, 600.0, &mut FixedMeasurer, &|_| None).0;
        let ring = |i: &PaintItem| matches!(i, PaintItem::Border { paint, .. } if paint.colors[0] == Rgba::rgb(0xD96B43));
        let rings: Vec<usize> = d.items.iter().enumerate().filter(|(_, i)| ring(i)).map(|(k, _)| k).collect();
        assert_eq!(rings.len(), 2, "the link wraps onto two lines");
        let last_text = d.items.iter().rposition(|i| matches!(i, PaintItem::Text { .. })).unwrap();
        assert!(rings.iter().all(|&k| k > last_text), "rings paint over the text");
    }

    #[test]
    fn ime_compositions_show_underlined_at_the_caret() {
        let doc = oxide_html::parse("<body style='margin:0'><input id=q style='font-size:10px;padding:0;border:0'></body>");
        let q =
            doc.descendants(oxide_html::Document::ROOT).find(|&n| doc.element(n).is_some_and(|e| e.id.as_deref() == Some("q"))).unwrap();
        let mut form = FormState::default();
        form.values.insert(q, "ab".into());
        form.focus = Some(q);
        form.caret = 1;
        form.preedit = Some("xyz".into());
        let styles = compute_styles(&doc, &[], &StyleContext::default());
        let d = layout_document_with(&doc, &styles, &form, 400.0, 600.0, &mut FixedMeasurer, &|_| None).0;
        let t = texts(&d);
        assert_eq!(t[0].0, "axyzb", "the composition shows at the caret");
        let rects: Vec<Rect> = d
            .items
            .iter()
            .filter_map(|i| match i {
                PaintItem::Rect { rect, .. } => Some(*rect),
                _ => None,
            })
            .collect();
        let underline = rects.iter().find(|r| r.h == 1.0 && r.w > 1.0).expect("an underline");
        assert_eq!((underline.x - t[0].1, underline.w), (5.0, 15.0), "under the three composed characters");
        let caret = rects.iter().find(|r| r.w == 1.0 && r.h > 1.0).expect("a caret");
        assert_eq!(caret.x - t[0].1, 20.0, "the caret follows the composition");
    }

    /// The heights (and tops) of the elements with these ids.
    fn heights(html: &str, ids: &[&str]) -> Vec<(f32, f32)> {
        let doc = oxide_html::parse(&format!("<!doctype html><body style='margin:0'>{html}</body>"));
        let styles = compute_styles(&doc, &[], &StyleContext::default());
        let d = layout_document(&doc, &styles, 400.0, 600.0, &mut FixedMeasurer, &|_| None).0;
        let boxes = d.element_boxes();
        let of = |id: &&str| {
            let n = doc.descendants(Document::ROOT).find(|&n| doc.element(n).is_some_and(|e| e.id.as_deref() == Some(*id))).unwrap();
            boxes.iter().find(|(b, _)| *b == n).map(|(_, r)| (r[3], r[1])).unwrap_or_else(|| panic!("{id} has no box"))
        };
        ids.iter().map(of).collect()
    }

    #[test]
    fn percentage_heights_resolve_in_boxes_sized_by_their_insets() {
        // YouTube's player: `inset: 0` inside a ratio box, then `height: 100%` all the way.
        let h = heights(
            "<div style='position:relative'><div style='padding-top:50%'></div>\
             <div id=a style='position:absolute;top:0;right:0;bottom:0;left:0'>\
             <div id=b style='height:100%'><div id=c style='height:50%'>x</div></div></div></div>",
            &["a", "b", "c"],
        );
        assert_eq!(h, [(200.0, 0.0), (200.0, 0.0), (100.0, 0.0)]);
    }

    #[test]
    fn stretched_flex_and_grid_items_have_a_height_for_their_contents() {
        // A definite container, one sized by its tallest item, and grid rows.
        let h = heights(
            "<div style='display:flex;height:100px'><div style='width:20px'><div id=a style='height:100%'>x</div></div></div>\
             <div style='display:flex'><div style='height:80px;width:9px'>x</div><div style='width:20px'><div id=b style='height:50%'>x</div></div></div>\
             <div style='display:grid;height:60px;grid-template-rows:1fr'><div><div id=c style='height:50%'>x</div></div></div>\
             <div style='display:flex;height:90px'><div style='display:flex;align-items:center'><div id=d style='height:30px'>x</div></div></div>",
            &["a", "b", "c", "d"],
        );
        assert_eq!(h, [(100.0, 0.0), (40.0, 100.0), (30.0, 180.0), (30.0, 270.0)]);
    }

    #[test]
    fn items_keep_their_floats_and_share_the_height_these_give() {
        // DuckDuckGo's squares: a float as high as the item is wide, before a picture
        // that takes all of the item's height.
        let square = |id: &str| {
            format!(
                "<div id={id} style='width:100px'><div style='float:left;padding-top:100%'></div><div id={id}i style='height:100%'></div></div>"
            )
        };
        let h = heights(
            &format!(
                "<div style='display:flex;flex-wrap:wrap'>{}</div><div style='display:grid;grid-template-columns:100px'>{}</div>\
                 <div style='display:flex;align-items:flex-start'>{}</div>",
                square("a"),
                square("b"),
                square("c")
            ),
            &["a", "ai", "b", "bi", "c", "ci"],
        );
        // An item that isn't stretched has no height to share.
        assert_eq!(h, [(100.0, 0.0), (100.0, 0.0), (100.0, 100.0), (100.0, 100.0), (100.0, 200.0), (0.0, 200.0)]);
        // Nor do an item's margins collapse with those inside it.
        let h = heights("<div style='display:flex'><div id=a><p id=b style='margin:10px 0;height:5px'></p></div></div>", &["a", "b"]);
        assert_eq!(h, [(25.0, 0.0), (5.0, 10.0)]);
    }

    #[test]
    fn column_flexboxes_share_grow_and_shrink_their_height() {
        // An app shell: a header, and a pane that scrolls instead of growing the page.
        let h = heights(
            "<div style='display:flex;flex-direction:column;height:300px'><div id=a style='height:50px'>x</div>\
             <div id=b style='flex:1;overflow:auto'><div style='height:900px'>x</div></div></div>\
             <div style='display:flex;flex-direction:column;height:100px'><div id=c style='flex:1'>x<br>x</div>\
             <div id=d style='flex:1'><div id=e style='height:100%'>x</div></div></div>",
            &["a", "b", "c", "d", "e"],
        );
        assert_eq!(h, [(50.0, 0.0), (250.0, 50.0), (50.0, 300.0), (50.0, 350.0), (50.0, 350.0)]);
        // `min-height` leaves space to grow into as well: the sticky footer.
        let h = heights(
            "<div style='display:flex;flex-direction:column;min-height:600px'><div id=a style='flex-grow:1'>x</div><div id=b style='height:40px'>x</div></div>",
            &["a", "b"],
        );
        assert_eq!(h, [(560.0, 0.0), (40.0, 560.0)]);
    }

    #[test]
    fn a_second_pass_keeps_one_of_each_positioned_box() {
        let doc = oxide_html::parse(
            "<body style='margin:0;position:relative'><div style='display:flex'><div style='height:80px;width:9px'></div>\
             <div style='overflow:hidden;width:50px'><div style='position:absolute;left:0;bottom:0;width:7px;height:7px;background:rgb(1,2,3)'></div></div></div></body>",
        );
        let styles = compute_styles(&doc, &[], &StyleContext::default());
        let d = layout_document(&doc, &styles, 400.0, 600.0, &mut FixedMeasurer, &|_| None).0;
        let painted = d.items.iter().filter(|i| matches!(i, PaintItem::Rect { color, .. } if color.b == 3)).count();
        assert_eq!(painted, 1);
    }

    #[test]
    fn deeply_nested_stretching_stays_affordable() {
        let (mut open, mut close) = (String::new(), String::new());
        for i in 0..40 {
            let dir = if i % 2 == 0 { "row" } else { "column" };
            open += &format!(
                "<div style='display:flex;flex-direction:{dir}'><div style='height:{}px'></div><div style='overflow:hidden'>",
                2000 - i * 9
            );
            close += "</div></div>";
        }
        let t = Instant::now();
        heights(&format!("{open}<p id=a>x</p>{close}"), &[]);
        assert!(t.elapsed() < Duration::from_secs(2), "{:?}", t.elapsed());
    }
}
