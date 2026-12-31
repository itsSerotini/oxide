//! Where a laid-out page's elements are, and how scrolling moves them.
//!
//! [`Geometry`] is the part of a layout that isn't paint. The browser hits it with the
//! pointer, and page processes get a copy to answer scripts from (`elementFromPoint`,
//! `getBoundingClientRect`, `scrollHeight`).
//!
//! Rectangles are in page coordinates, as if nothing were scrolled. What moves them is a
//! tree of [`Space`]s: scroll containers, plain clips, and `position: fixed` and `sticky`
//! boxes. [`Geometry::place`] works out, for given scroll positions ([`Scrolled`]), how
//! far each space has moved and what of it can be seen.
//!
//! What is in a box that is turned, skewed or mirrored has its places as if it weren't:
//! such a box makes a space too ([`SpaceKind::Turned`]), which says where they end up.
//! (Boxes that are only moved or scaled are upright: what is in them is just put there.)

use std::collections::HashMap;

pub use oxide_css::transform::Affine;
use oxide_html::NodeId;
use serde::{Deserialize, Serialize};

use crate::Rect;
use crate::display::Xf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RegionKind {
    /// The element's own box.
    Box,
    /// A run of its text.
    Text,
    /// Something inside an inline element, which reaches around it.
    Inline,
    /// A modal dialog's `::backdrop`: hit like the dialog, but not its box.
    Backdrop,
}

/// Part of an element, in page coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Region {
    pub rect: Rect,
    pub node: NodeId,
    /// The innermost [`Space`] it is in.
    pub space: Option<u32>,
    pub kind: RegionKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum SpaceKind {
    /// `overflow: auto | scroll | hidden`: cuts its content off and scrolls it. `user`:
    /// whether the user may, horizontally and vertically (scripts always may).
    Scroll { user: (bool, bool) },
    /// Only cuts off.
    Clip,
    /// Stays in place when the page scrolls.
    Fixed,
    /// Stays at least `inset` (top, right, bottom, left) inside what scrolls it, as far as
    /// its container `within` reaches.
    Sticky { rect: Rect, within: Rect, inset: [Option<f32>; 4] },
    /// Where it puts what is in it. Its `clip` is about how far that reaches. (Something with
    /// a `filter` is one too: it is painted apart, and [`crate::DisplayList::filters`] says how.)
    Turned { to: Affine },
}

/// The rectangle around what `m` makes of `r`.
pub fn bounds(m: &Affine, r: Rect) -> Rect {
    let [x0, y0, x1, y1] = m.bounds([r.x, r.y, r.right(), r.bottom()]);
    Rect::new(x0, y0, x1 - x0, y1 - y0)
}

/// Something that moves what is in it, or cuts it off (see the module's documentation).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Space {
    pub node: Option<NodeId>,
    pub kind: SpaceKind,
    /// The padding box, before any scrolling. Only [`Space::clips`] kinds cut at it.
    pub clip: Rect,
    /// Its corners: top left, top right, bottom right, bottom left.
    pub round: [f32; 4],
    /// How far it can scroll, in its own px.
    pub max: (f32, f32),
    /// How large one of its px is on the page (transforms).
    pub scale: (f32, f32),
    /// The space around it. Always an earlier one.
    pub parent: Option<usize>,
}

impl Space {
    pub fn clips(&self) -> bool {
        matches!(self.kind, SpaceKind::Scroll { .. } | SpaceKind::Clip)
    }

    /// The element whose content it scrolls.
    pub fn scroller(&self) -> Option<NodeId> {
        self.node.filter(|_| matches!(self.kind, SpaceKind::Scroll { .. }))
    }

    /// Whether the wheel may scroll it, horizontally and vertically.
    pub fn user_scrolls(&self) -> (bool, bool) {
        if let SpaceKind::Scroll { user } = self.kind { user } else { (false, false) }
    }

    /// Its scroll position, within its limits.
    pub fn offset(&self, s: &Scrolled<'_>) -> (f32, f32) {
        let (x, y) = self.scroller().map_or((0.0, 0.0), s.of);
        (x.clamp(0.0, self.max.0), y.clamp(0.0, self.max.1))
    }

    pub(crate) fn transform(&mut self, xf: &Xf) {
        if let SpaceKind::Turned { to } = &mut self.kind {
            *to = xf.affine().after(to);
            return;
        }
        self.clip = xf.rect(self.clip);
        self.round = self.round.map(|r| r * xf.sx.min(xf.sy));
        self.scale = (self.scale.0 * xf.sx, self.scale.1 * xf.sy);
        if let SpaceKind::Sticky { rect, within, .. } = &mut self.kind {
            (*rect, *within) = (xf.rect(*rect), xf.rect(*within));
        }
    }
}

/// What scripts ask about a box beside where it is. Boxes without borders, overflow or
/// positioning have none recorded.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Metrics {
    /// Border widths: top, right, bottom, left.
    pub border: [f32; 4],
    /// The size its padding box could scroll to (`scrollWidth`, `scrollHeight`).
    pub content: (f32, f32),
    /// Positioned: an `offsetParent`.
    pub positioned: bool,
    pub fixed: bool,
    /// CSS `zoom`, which scripts aren't told of in sizes (0: none).
    pub zoom: f32,
}

/// An element's border box, and the space it is in.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ElementBox {
    pub rect: Rect,
    pub space: Option<u32>,
    /// It has a box of its own (inline elements only surround their content).
    pub own: bool,
}

/// Scroll positions: the page's, its viewport, and each scroll container's.
#[derive(Clone, Copy)]
pub struct Scrolled<'a> {
    pub page: (f32, f32),
    pub viewport: (f32, f32),
    pub of: &'a dyn Fn(NodeId) -> (f32, f32),
}

impl Scrolled<'_> {
    /// Nothing is scrolled.
    pub const NOT: Scrolled<'static> = Scrolled { page: (0.0, 0.0), viewport: (f32::MAX, f32::MAX), of: &|_| (0.0, 0.0) };
}

/// Where scrolling has put the contents of a space: how far they moved, and the part of
/// the page they can be seen in. In a turned box, both are among the places in there, and
/// `turn` says where those are on the page.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Placed {
    pub shift: (f32, f32),
    pub seen: Rect,
    pub turn: Option<Affine>,
}

const EVERYWHERE: Rect = Rect::new(-1e9, -1e9, 2e9, 2e9);

impl Placed {
    pub const UNMOVED: Placed = Placed { shift: (0.0, 0.0), seen: EVERYWHERE, turn: None };

    /// Where a box of the unscrolled page is now: the rectangle around it, if it is turned.
    pub fn bounds(&self, r: Rect) -> Rect {
        let r = r.translate(self.shift.0, self.shift.1);
        self.turn.map_or(r, |t| bounds(&t, r))
    }

    /// Where it puts places in it, on the page.
    pub fn affine(&self) -> Affine {
        let shift = Affine::shift(self.shift.0, self.shift.1);
        self.turn.map_or(shift, |t| t.after(&shift))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Geometry {
    /// What the pointer can hit, in paint order (later ones are on top).
    pub hits: Vec<Region>,
    /// Element boxes it can't hit (`visibility: hidden`, `pointer-events: none`, or empty)
    /// but that still have geometry: pages measure and observe them.
    pub boxes: Vec<Region>,
    /// What inline elements reach around: the boxes and text of the elements in them.
    pub inlines: Vec<Region>,
    pub spaces: Vec<Space>,
    pub metrics: Vec<(NodeId, Metrics)>,
    /// The user can't scroll the page (`overflow: hidden` on the root or the body).
    pub locked: bool,
    /// The same, sideways.
    pub locked_x: bool,
    /// How large containers are, as far as the styles laid out go by it
    /// ([`oxide_css::container`]), by their node.
    pub containers: Vec<(NodeId, (f32, f32))>,
    /// The tracks of grids, for `getComputedStyle`.
    pub grids: Vec<(NodeId, std::sync::Arc<oxide_css::grid::Tracks>)>,
    /// The fonts the page has text in.
    pub fonts: std::sync::Arc<Vec<crate::text::FontWidths>>,
    /// More of its own fonts were on their way.
    pub fonts_coming: bool,
}

/// A point of the page, as each space has it: which place of the unscrolled page is there
/// now (`None`: something cuts the space off there).
pub(crate) struct Under {
    page: (f32, f32),
    spaces: Vec<Option<(f32, f32)>>,
}

impl Under {
    /// The point among the places of `space`.
    pub fn in_space(&self, space: Option<u32>) -> Option<(f32, f32)> {
        space.map_or(Some(self.page), |s| self.spaces[s as usize])
    }

    fn hits(&self, r: &Region) -> bool {
        self.in_space(r.space).is_some_and(|(x, y)| r.rect.contains(x, y))
    }

    /// The nodes of `regions` there, topmost first. One can come up twice.
    pub fn topmost<'r>(&'r self, regions: &'r [Region]) -> impl Iterator<Item = NodeId> + 'r {
        regions.iter().rev().filter(|r| self.hits(r)).map(|r| r.node)
    }
}

impl Geometry {
    /// `space` and the ones around it, innermost first.
    pub fn around(&self, space: Option<usize>) -> impl Iterator<Item = usize> + '_ {
        std::iter::successors(space, |&s| self.spaces[s].parent)
    }

    /// Where every space's contents are now.
    pub fn place(&self, s: &Scrolled<'_>) -> Vec<Placed> {
        let mut out: Vec<Placed> = Vec::with_capacity(self.spaces.len());
        for sp in &self.spaces {
            let p = sp.parent.map_or(Placed::UNMOVED, |i| out[i]);
            if let SpaceKind::Turned { to } = &sp.kind {
                out.push(Placed { turn: Some(p.affine().after(to)), ..Placed::UNMOVED });
                continue;
            }
            let (dx, dy) = self.moved(sp, s);
            if sp.kind == SpaceKind::Fixed {
                // What only cuts it off doesn't take it along.
                out.push(Placed { shift: (dx, dy), ..p });
                continue;
            }
            let seen = if sp.clips() { sp.clip.translate(p.shift.0, p.shift.1).intersect(&p.seen) } else { p.seen };
            out.push(Placed { shift: (p.shift.0 + dx, p.shift.1 + dy), seen, turn: p.turn });
        }
        out
    }

    /// How far scrolling moves what is in `sp`, beside what moves `sp`.
    pub fn moved(&self, sp: &Space, s: &Scrolled<'_>) -> (f32, f32) {
        match sp.kind {
            SpaceKind::Scroll { .. } => {
                let (x, y) = sp.offset(s);
                (-x * sp.scale.0, -y * sp.scale.1)
            }
            SpaceKind::Clip | SpaceKind::Turned { .. } => (0.0, 0.0),
            SpaceKind::Fixed => s.page,
            SpaceKind::Sticky { rect, within, inset } => self.stuck(sp, rect, within, inset, s),
        }
    }

    /// What is under page point (x, y).
    pub(crate) fn under(&self, x: f32, y: f32, s: &Scrolled<'_>) -> Under {
        let mut spaces: Vec<Option<(f32, f32)>> = Vec::with_capacity(self.spaces.len());
        for sp in &self.spaces {
            let at = sp.parent.map_or(Some((x, y)), |i| spaces[i]);
            // Fixed boxes don't move with what only cuts them off.
            let still = || match self.around(sp.parent).find(|&i| matches!(self.spaces[i].kind, SpaceKind::Turned { .. })) {
                Some(i) => spaces[i],
                None => Some((x, y)),
            };
            let at = if sp.kind == SpaceKind::Fixed && at.is_some() { still() } else { at };
            spaces.push(at.filter(|p| !sp.clips() || sp.clip.contains(p.0, p.1)).and_then(|p| match &sp.kind {
                SpaceKind::Turned { to } => to.undone().map(|m| m.point(p)),
                _ => {
                    let (dx, dy) = self.moved(sp, s);
                    Some((p.0 - dx, p.1 - dy))
                }
            }));
        }
        Under { page: (x, y), spaces }
    }

    /// Page point (x, y) among the places in `space`, whether that is cut off there or not.
    pub fn in_space(&self, space: Option<usize>, x: f32, y: f32, s: &Scrolled<'_>) -> Option<(f32, f32)> {
        let Some(space) = space else { return Some((x, y)) };
        self.place(s)[space].affine().undone().map(|m| m.point((x, y)))
    }

    /// How far a sticky box has moved to stay in view.
    fn stuck(&self, sp: &Space, rect: Rect, within: Rect, inset: [Option<f32>; 4], s: &Scrolled<'_>) -> (f32, f32) {
        // What of the contents of its nearest scroll container can be seen, or of the page.
        let mut view = Rect::new(s.page.0, s.page.1, s.viewport.0, s.viewport.1);
        for i in self.around(sp.parent) {
            let c = &self.spaces[i];
            match c.kind {
                SpaceKind::Scroll { .. } => {
                    let (x, y) = c.offset(s);
                    view = c.clip.translate(x * c.scale.0, y * c.scale.1);
                    break;
                }
                SpaceKind::Fixed | SpaceKind::Turned { .. } => return (0.0, 0.0),
                _ => {}
            }
        }
        let axis = |start: Option<f32>, end: Option<f32>, (b0, b1): (f32, f32), (v0, v1): (f32, f32), (w0, w1): (f32, f32)| {
            let mut d = 0.0f32;
            if let Some(e) = end {
                d = d.min(v1 - e - b1).max((w0 - b0).min(0.0));
            }
            if let Some(st) = start {
                d = d.max(v0 + st - b0).min((w1 - b1).max(0.0));
            }
            d
        };
        let [t, r, b, l] = inset;
        (
            axis(l, r, (rect.x, rect.right()), (view.x, view.right()), (within.x, within.right())),
            axis(t, b, (rect.y, rect.bottom()), (view.y, view.bottom()), (within.y, within.bottom())),
        )
    }

    /// Where the contents of `space` are.
    pub fn placed(&self, space: Option<usize>, s: &Scrolled<'_>) -> Placed {
        space.map_or(Placed::UNMOVED, |i| self.place(s)[i])
    }

    /// Where scrolling has put `node`'s box on the page (the union of its regions).
    pub fn box_of(&self, node: NodeId, s: &Scrolled<'_>) -> Option<Rect> {
        let mut regions = self.hits.iter().chain(&self.boxes).filter(|r| r.node == node);
        let first = regions.next()?;
        let r = regions.fold(first.rect, |a, r| a.union(&r.rect));
        Some(self.placed(first.space.map(|s| s as usize), s).bounds(r))
    }

    /// The topmost element under page point (x, y); text counts as its element.
    pub fn hit_at_scrolled(&self, x: f32, y: f32, s: &Scrolled<'_>) -> Option<NodeId> {
        self.under(x, y, s).topmost(&self.hits).next()
    }

    /// Every element under page point (x, y), topmost first.
    pub fn all_at(&self, x: f32, y: f32, s: &Scrolled<'_>) -> Vec<NodeId> {
        let mut out = Vec::new();
        for n in self.under(x, y, s).topmost(&self.hits) {
            if !out.contains(&n) {
                out.push(n);
            }
        }
        out
    }

    /// The scroll containers around whatever is topmost under page point (x, y),
    /// innermost first: what the wheel scrolls there.
    pub fn scrollers_at(&self, x: f32, y: f32, s: &Scrolled<'_>) -> Vec<&Space> {
        let under = self.under(x, y, s);
        let hit = self.hits.iter().rev().find(|r| under.hits(r));
        let Some(hit) = hit else { return Vec::new() };
        // A scroll container's own box isn't in the space it makes.
        let own = self.spaces.iter().position(|s| s.scroller() == Some(hit.node));
        self.around(own.or(hit.space.map(|s| s as usize))).map(|i| &self.spaces[i]).filter(|s| s.scroller().is_some()).collect()
    }

    /// Each element's border box: its own box, or for an inline element the union of its
    /// text and of what is in it. What scripts see as an element's geometry.
    pub fn element_boxes(&self) -> HashMap<NodeId, ElementBox> {
        let mut boxes: HashMap<NodeId, ElementBox> = HashMap::with_capacity(self.hits.len());
        for r in self.boxes.iter().chain(&self.hits).chain(&self.inlines).filter(|r| r.kind != RegionKind::Backdrop) {
            let new = ElementBox { rect: r.rect, space: r.space, own: r.kind == RegionKind::Box };
            let b = boxes.entry(r.node).or_insert(new);
            if new.own && !b.own {
                *b = new;
            } else if new.own == b.own {
                b.rect = b.rect.union(&r.rect);
            }
        }
        boxes
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FixedMeasurer, PaintItem, layout_document};
    use oxide_css::{StyleContext, compute_styles};
    use oxide_html::Document;

    struct Page {
        doc: Document,
        list: crate::DisplayList,
    }

    /// Lays `body` out in a 400 x 300 viewport.
    fn page(body: &str) -> Page {
        let doc = oxide_html::parse(&format!("<body style='margin:0'>{body}</body>"));
        let styles = compute_styles(&doc, &[], &StyleContext::default());
        let list = layout_document(&doc, &styles, 400.0, 300.0, &mut FixedMeasurer, &|_| None).0;
        Page { doc, list }
    }

    impl Page {
        fn id(&self, id: &str) -> NodeId {
            self.doc.descendants(Document::ROOT).find(|&n| self.doc.element(n).is_some_and(|e| e.id.as_deref() == Some(id))).unwrap()
        }

        fn name(&self, n: NodeId) -> String {
            self.doc.element(n).map_or_else(String::new, |e| e.id.as_deref().unwrap_or(&e.name).to_string())
        }

        /// Everything at a page point, topmost first, with the page and elements scrolled.
        fn at(&self, x: f32, y: f32, page: f32, scrolled: &[(&str, f32)]) -> Vec<String> {
            let of: Vec<(NodeId, f32)> = scrolled.iter().map(|&(id, y)| (self.id(id), y)).collect();
            let of = |n| (0.0, of.iter().find(|(m, _)| *m == n).map_or(0.0, |(_, y)| *y));
            let s = Scrolled { page: (0.0, page), viewport: (400.0, 300.0), of: &of };
            self.list.geometry.all_at(x, y, &s).into_iter().map(|n| self.name(n)).collect()
        }

        fn metrics(&self, id: &str) -> Metrics {
            let id = self.id(id);
            self.list.geometry.metrics.iter().find(|(n, _)| *n == id).unwrap().1
        }
    }

    #[test]
    fn overlapping_boxes_are_hit_in_paint_order() {
        let p = page(
            "<div id=under style='height:100px'></div>\
             <div id=over style='position:absolute;top:0;left:0;width:50px;height:50px;z-index:2'></div>\
             <div id=ghost style='position:absolute;top:0;left:0;width:60px;height:60px;z-index:3;pointer-events:none'>\
             <div id=solid style='pointer-events:auto;width:10px;height:10px'></div></div>",
        );
        assert_eq!(p.at(5.0, 5.0, 0.0, &[])[..3], ["solid", "over", "under"], "what ignores the pointer is seen through");
        assert_eq!(p.at(30.0, 30.0, 0.0, &[])[..2], ["over", "under"]);
        assert_eq!(p.at(55.0, 55.0, 0.0, &[])[0], "under");
        // Without a `z-index` the later one is on top, whatever they are positioned by.
        let p = page(
            "<div id=a style='position:absolute;width:50px;height:50px'></div><div id=b style='position:relative;height:50px'></div>\
             <div style='position:relative'><div id=c style='position:fixed;top:0;width:20px;height:20px'></div></div>",
        );
        assert_eq!(p.at(5.0, 5.0, 0.0, &[])[..3], ["c", "b", "a"]);
        // A menu in a positioned header stacks with the page, unless the header has a
        // `z-index` itself.
        for (z, top) in [("auto", "menu"), ("0", "main")] {
            let p = page(&format!(
                "<div style='position:relative;z-index:{z};height:10px'>\
                 <div id=menu style='position:absolute;top:10px;width:50px;height:50px;z-index:5'></div></div>\
                 <div id=main style='position:relative;z-index:1;height:80px'></div>",
            ));
            assert_eq!(p.at(5.0, 30.0, 0.0, &[])[0], top, "{z}");
        }
        // Boxes below the content keep their order, whoever they are in.
        let p = page(
            "<div style='position:relative'><div id=low style='position:absolute;width:50px;height:50px;z-index:-1'></div></div>\
             <div id=lower style='position:absolute;top:0;width:50px;height:50px;z-index:-2'></div><div id=text style='height:20px'></div>",
        );
        assert_eq!(p.at(5.0, 5.0, 0.0, &[])[..4], ["text", "body", "low", "lower"]);
    }

    #[test]
    fn what_a_clip_cuts_off_is_not_hit() {
        for overflow in ["hidden", "clip"] {
            let p = page(&format!(
                "<div id=box style='overflow:{overflow};width:100px;height:50px'><div id=tall style='height:200px'></div></div>\
                 <div id=below style='height:100px'></div>"
            ));
            assert_eq!(p.at(10.0, 40.0, 0.0, &[])[0], "tall");
            assert_eq!(p.at(10.0, 60.0, 0.0, &[])[0], "below", "{overflow}");
        }
    }

    #[test]
    fn nested_scrollers_move_and_clip_what_is_in_them() {
        let p = page(
            "<div id=outer style='overflow:auto;height:100px'><div style='height:50px'></div>\
             <div id=inner style='overflow:auto;height:100px'><div id=a style='height:100px'></div><div id=b style='height:100px'></div></div>\
             <div style='height:500px'></div></div>",
        );
        assert_eq!(p.at(5.0, 60.0, 0.0, &[])[0], "a");
        assert_eq!(p.at(5.0, 60.0, 0.0, &[("inner", 100.0)])[0], "b");
        assert_eq!(p.at(5.0, 10.0, 0.0, &[("outer", 50.0), ("inner", 95.0)])[0], "b");
        assert!(!p.at(5.0, 110.0, 0.0, &[]).contains(&"a".to_string()), "past the outer one's edge");
        // The wheel scrolls the inner one first.
        let s = Scrolled { viewport: (400.0, 300.0), ..Scrolled::NOT };
        let names: Vec<String> = p.list.geometry.scrollers_at(5.0, 60.0, &s).iter().map(|s| p.name(s.node.unwrap())).collect();
        assert_eq!(names, ["inner", "outer"]);
    }

    #[test]
    fn positioned_boxes_scroll_with_their_containing_block_only() {
        let p = page(
            "<div id=s style='overflow:auto;height:100px;position:relative'>\
             <div id=in style='position:absolute;top:150px;width:20px;height:20px'></div></div>\
             <div id=t style='overflow:auto;height:100px'>\
             <div id=out style='position:absolute;left:200px;width:20px;height:150px'></div><div style='height:400px'></div></div>",
        );
        assert!(!p.at(5.0, 155.0, 0.0, &[]).contains(&"in".to_string()), "cut off by its containing block");
        assert_eq!(p.at(5.0, 85.0, 0.0, &[("s", 70.0)])[0], "in");
        assert_eq!(p.metrics("s").content.1, 170.0);
        // This one's containing block is the page: neither moved nor cut off.
        assert_eq!(p.at(205.0, 240.0, 0.0, &[("t", 50.0)])[0], "out");
    }

    #[test]
    fn fixed_boxes_stay_and_sticky_ones_stick() {
        let p = page(
            "<div id=f style='position:fixed;top:0;left:300px;width:50px;height:50px'></div><div style='height:100px'></div>\
             <div style='height:500px'><div id=k style='position:sticky;top:10px;height:20px;width:100px'></div></div>\
             <div style='height:1000px'></div>",
        );
        assert_eq!(p.at(310.0, 10.0, 0.0, &[])[0], "f");
        assert_eq!(p.at(310.0, 410.0, 400.0, &[])[0], "f", "it moved with the viewport");
        assert_ne!(p.at(310.0, 10.0, 400.0, &[])[0], "f");
        assert_eq!(p.at(5.0, 105.0, 0.0, &[])[0], "k", "in its place");
        assert_eq!(p.at(5.0, 215.0, 200.0, &[])[0], "k", "10px below the viewport's top");
        assert_eq!(p.at(5.0, 595.0, 700.0, &[])[0], "k", "no further than its container");
        assert_eq!(p.list.height, 1600.0);
    }

    #[test]
    fn a_clip_path_cuts_off_fixed_boxes_but_leaves_them_in_place() {
        let p = page(
            "<div style='height:100px'></div><div id=c style='height:100px;clip-path:inset(0)'>\
             <div id=f style='position:fixed;top:0;left:0;width:300px;height:400px'></div></div><div style='height:3000px'></div>",
        );
        assert_eq!(p.at(50.0, 150.0, 0.0, &[])[0], "f");
        assert_ne!(p.at(50.0, 50.0, 0.0, &[])[0], "f", "above what cuts it off");
        assert_ne!(p.at(50.0, 250.0, 0.0, &[])[0], "f", "and below");
        assert_eq!(p.at(50.0, 190.0, 90.0, &[])[0], "f", "the hole moves with the page");
        assert_ne!(p.at(50.0, 650.0, 600.0, &[]).first().map(String::as_str), Some("f"), "it is gone with it");
        assert_eq!(
            p.list.geometry.box_of(p.id("f"), &Scrolled { page: (0.0, 90.0), ..Scrolled::NOT }),
            Some(Rect::new(0.0, 90.0, 300.0, 400.0))
        );
    }

    #[test]
    fn fixed_boxes_are_stacked_in_the_element_they_are_in() {
        let fixed = |id: &str, z: i32, inside: &str| {
            format!("<div id={id} style='position:fixed;top:0;left:0;width:100px;height:100px;z-index:{z}'>{inside}</div>")
        };
        // Both in one layer above the page's own; a box of the page that is higher than either.
        let layer = format!("<div style='position:relative;z-index:100'>{}{}</div>", fixed("shade", 1, ""), fixed("dialog", 2, ""));
        let p = page(&format!("{layer}{}<div style='height:900px'></div>", fixed("page", 50, "")));
        assert_eq!(p.at(50.0, 50.0, 0.0, &[])[..3], ["dialog", "shade", "page"]);
        // A layer under the page keeps what is in it there.
        let layer = format!("<div style='position:relative;z-index:1'>{}</div>", fixed("low", 999, ""));
        let p = page(&format!("{layer}{}", fixed("page", 2, "")));
        assert_eq!(p.at(50.0, 50.0, 0.0, &[])[..2], ["page", "low"]);
        // One in another, and an inline element, which has no box of its own.
        let p = page(&format!(
            "{}<span style='position:relative;z-index:3'>{}</span>",
            fixed("out", 5, &fixed("in", 1, "")),
            fixed("i", 9, "")
        ));
        let at = p.at(50.0, 50.0, 0.0, &[]);
        assert!(at.iter().any(|n| n == "i"), "{at:?}");
        assert!(at.iter().position(|n| n == "in") < at.iter().position(|n| n == "out"), "{at:?}");
    }

    #[test]
    fn inline_elements_do_not_hold_sticky_boxes_back() {
        let p = page(
            "<div><span><div id=k style='position:sticky;top:0;height:20px;width:100px'></div></span><div style='height:900px'></div></div>\
             <div style='height:2000px'></div>",
        );
        assert_eq!(p.at(5.0, 305.0, 300.0, &[])[0], "k");
        assert_ne!(p.at(5.0, 1005.0, 1000.0, &[]).first().map(String::as_str), Some("k"), "no further than the block around it");
    }

    #[test]
    fn sticky_boxes_stick_to_a_scroll_container() {
        let p = page(
            "<div id=s style='overflow:auto;height:100px'><div id=k style='position:sticky;top:0;height:20px'></div>\
             <div style='height:900px'></div></div>",
        );
        assert_eq!(p.at(5.0, 5.0, 0.0, &[("s", 300.0)])[0], "k");
        assert_eq!(p.at(5.0, 5.0, 60.0, &[("s", 300.0)])[0], "k", "the page's own position doesn't matter to it");
    }

    #[test]
    fn turned_boxes_are_hit_where_they_are() {
        // 100 by 20, a quarter turn around its corner: 20 wide and 100 high, left of it.
        let p = page(
            "<div style='height:300px;width:400px' id=under><div id=t style='position:absolute;left:200px;top:50px;width:100px;height:20px;\
             transform-origin:0 0;transform:rotate(90deg)'><div id=in style='position:absolute;left:80px;width:20px;height:20px'></div></div></div>",
        );
        let not = Scrolled::NOT;
        assert_eq!((p.at(190.0, 60.0, 0.0, &[])[0].as_str(), p.at(190.0, 140.0, 0.0, &[])[0].as_str()), ("t", "in"));
        assert_eq!(p.at(210.0, 60.0, 0.0, &[])[0], "under", "where it would be if it weren't turned");
        assert_eq!(p.list.geometry.box_of(p.id("t"), &not), Some(Rect::new(180.0, 50.0, 20.0, 100.0)));
        assert_eq!(p.list.geometry.box_of(p.id("in"), &not), Some(Rect::new(180.0, 130.0, 20.0, 20.0)));
        // One in the other; and what is around them moves and scales them.
        let p = page(
            "<div style='transform:translate(50px, 0) scale(2);transform-origin:0 0;width:100px'>\
             <div id=a style='width:40px;height:40px;transform-origin:0 0;transform:rotate(-90deg)'>\
             <div id=b style='width:10px;height:20px;transform-origin:0 0;rotate:90deg;translate:10px 20px'></div></div></div>",
        );
        assert_eq!(p.list.geometry.box_of(p.id("a"), &not), Some(Rect::new(50.0, -80.0, 80.0, 80.0)));
        assert_eq!(p.list.geometry.box_of(p.id("b"), &not), Some(Rect::new(90.0, -20.0, 20.0, 40.0)), "upright again");
        assert_eq!(p.at(95.0, -5.0, 0.0, &[])[0], "b");
    }

    #[test]
    fn what_is_in_turned_boxes_scrolls_and_is_cut_off_there() {
        let p = page(
            "<div style='height:50px'></div><div id=s style='overflow:auto;width:100px;height:100px;transform:rotate(180deg)'>\
             <div id=a style='height:100px'></div><div id=b style='height:300px'></div></div><div style='height:900px'></div>",
        );
        // Upside down: its top is at the bottom, and scrolling moves things down.
        assert_eq!(p.at(50.0, 145.0, 0.0, &[])[0], "a");
        assert_eq!(p.at(50.0, 145.0, 0.0, &[("s", 50.0)])[0], "a");
        assert_eq!(p.at(50.0, 60.0, 0.0, &[("s", 50.0)])[0], "b");
        assert!(!p.at(50.0, 45.0, 0.0, &[]).contains(&"b".into()), "cut off");
        // `position: fixed` in it goes with it.
        let p = page(
            "<div style='width:100px;height:100px;transform:rotate(180deg)'><b id=f style='position:fixed;top:0;left:0;width:10px;height:10px'></b></div>\
             <div style='width:100px;height:100px;transform:scale(1);'><i id=g style='position:fixed;bottom:0;right:0;width:10px;height:10px'></i></div>\
             <div style='height:900px'></div>",
        );
        let s = Scrolled { page: (0.0, 40.0), viewport: (400.0, 300.0), ..Scrolled::NOT };
        assert_eq!(p.list.geometry.box_of(p.id("f"), &s), Some(Rect::new(90.0, 90.0, 10.0, 10.0)));
        assert_eq!(p.list.geometry.box_of(p.id("g"), &s), Some(Rect::new(90.0, 190.0, 10.0, 10.0)));
    }

    #[test]
    fn a_scroller_in_a_transform_scrolls_in_its_own_pixels() {
        let p = page(
            "<div style='transform:scale(2);transform-origin:0 0;width:100px'><div id=s style='overflow:auto;height:50px'>\
             <div id=a style='height:40px'></div><div id=b style='height:100px'></div></div></div>",
        );
        assert_eq!(p.at(5.0, 70.0, 0.0, &[])[0], "a", "twice as large");
        assert_eq!(p.at(5.0, 90.0, 0.0, &[])[0], "b");
        assert_eq!(p.at(5.0, 70.0, 0.0, &[("s", 10.0)])[0], "b", "10 of its pixels are 20 on the page");
        assert_eq!(p.metrics("s").content.1, 140.0);
    }

    #[test]
    fn scroll_sizes_cover_overflow_and_padding() {
        let p = page(
            "<div id=s style='overflow:auto;width:100px;height:50px;padding:10px;border:3px solid'><div style='width:300px;height:200px'></div></div>\
             <div id=v style='width:100px;height:50px'><div style='height:80px'></div></div>\
             <div id=h style='overflow:hidden;height:50px'><div style='height:80px'></div></div>",
        );
        let m = p.metrics("s");
        assert_eq!((m.content, m.border), ((320.0, 220.0), [3.0; 4]));
        assert_eq!(p.metrics("v").content, (100.0, 80.0), "boxes that don't scroll have a scroll size too");
        let hidden = p.list.geometry.spaces.iter().find(|s| s.scroller() == Some(p.id("h"))).unwrap();
        assert_eq!((hidden.max.1, hidden.user_scrolls()), (30.0, (false, false)), "only scripts scroll it");
    }

    #[test]
    fn scrollbars_are_as_opaque_as_their_box() {
        // Wikipedia's closed menus are transparent boxes with something to scroll.
        let html = "<div style='opacity:0.5'><div style='height:20px;overflow:auto'><p>a<p>b</div></div><div style='opacity:0;height:20px;overflow:auto'><p>c<p>d</div>";
        let doc = oxide_html::parse(html);
        let styles = compute_styles(&doc, &[], &StyleContext::default());
        let list = layout_document(&doc, &styles, 400.0, 300.0, &mut FixedMeasurer, &|_| None).0;
        let bars = |i: &PaintItem| if let PaintItem::PushSpace { own, .. } = i { *own } else { None };
        assert_eq!(list.items.iter().filter_map(bars).collect::<Vec<_>>(), [0.5, 0.0]);
    }

    #[test]
    fn the_body_hands_its_overflow_to_the_viewport() {
        let doc = oxide_html::parse("<body style='margin:0;overflow:hidden;height:100px'><div style='height:900px'></div></body>");
        let styles = compute_styles(&doc, &[], &StyleContext::default());
        let list = layout_document(&doc, &styles, 400.0, 300.0, &mut FixedMeasurer, &|_| None).0;
        assert!(list.geometry.locked && list.geometry.spaces.is_empty());
        assert!(!list.items.iter().any(|i| matches!(i, PaintItem::PushSpace { .. })));
        assert_eq!(list.height, 900.0);
    }
}
