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

use std::collections::HashMap;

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
}

/// Something that moves what is in it, or cuts it off (see the module's documentation).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Space {
    pub node: Option<NodeId>,
    pub kind: SpaceKind,
    /// The padding box, before any scrolling. Only [`Space::clips`] kinds cut at it.
    pub clip: Rect,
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
        self.clip = xf.rect(self.clip);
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

/// Where scrolling has put the contents of a space: how far they moved on the page, and
/// the part of the page they can be seen in.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Placed {
    pub shift: (f32, f32),
    pub seen: Rect,
}

const EVERYWHERE: Rect = Rect::new(-1e9, -1e9, 2e9, 2e9);

impl Placed {
    const UNMOVED: Placed = Placed { shift: (0.0, 0.0), seen: EVERYWHERE };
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
}

/// The nodes of `regions` under page point (x, y), topmost first. One can come up twice.
pub(crate) fn topmost<'r>(regions: &'r [Region], placed: &'r [Placed], x: f32, y: f32) -> impl Iterator<Item = NodeId> + 'r {
    regions.iter().rev().filter_map(move |r| {
        let p = r.space.map_or(Placed::UNMOVED, |s| placed[s as usize]);
        (r.rect.contains(x - p.shift.0, y - p.shift.1) && p.seen.contains(x, y)).then_some(r.node)
    })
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
            let (dx, dy) = match sp.kind {
                SpaceKind::Scroll { .. } => {
                    let (x, y) = sp.offset(s);
                    (-x * sp.scale.0, -y * sp.scale.1)
                }
                SpaceKind::Clip => (0.0, 0.0),
                SpaceKind::Fixed => s.page,
                SpaceKind::Sticky { rect, within, inset } => self.stuck(sp, rect, within, inset, s),
            };
            let seen = if sp.clips() { sp.clip.translate(p.shift.0, p.shift.1).intersect(&p.seen) } else { p.seen };
            out.push(Placed { shift: (p.shift.0 + dx, p.shift.1 + dy), seen });
        }
        out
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
                SpaceKind::Fixed => return (0.0, 0.0),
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

    /// How far the contents of `space` have moved on the page.
    pub fn shift(&self, space: Option<usize>, s: &Scrolled<'_>) -> (f32, f32) {
        space.map_or((0.0, 0.0), |i| self.place(s)[i].shift)
    }

    /// Where scrolling has put `node`'s box on the page (the union of its regions).
    pub fn box_of(&self, node: NodeId, s: &Scrolled<'_>) -> Option<Rect> {
        let mut regions = self.hits.iter().chain(&self.boxes).filter(|r| r.node == node);
        let first = regions.next()?;
        let r = regions.fold(first.rect, |a, r| a.union(&r.rect));
        let (dx, dy) = self.shift(first.space.map(|s| s as usize), s);
        Some(r.translate(dx, dy))
    }

    /// The topmost element under page point (x, y); text counts as its element.
    pub fn hit_at_scrolled(&self, x: f32, y: f32, s: &Scrolled<'_>) -> Option<NodeId> {
        topmost(&self.hits, &self.place(s), x, y).next()
    }

    /// Every element under page point (x, y), topmost first.
    pub fn all_at(&self, x: f32, y: f32, s: &Scrolled<'_>) -> Vec<NodeId> {
        let mut out = Vec::new();
        for n in topmost(&self.hits, &self.place(s), x, y) {
            if !out.contains(&n) {
                out.push(n);
            }
        }
        out
    }

    /// The scroll containers around whatever is topmost under page point (x, y),
    /// innermost first: what the wheel scrolls there.
    pub fn scrollers_at(&self, x: f32, y: f32, s: &Scrolled<'_>) -> Vec<&Space> {
        let placed = self.place(s);
        let hit = self.hits.iter().rev().find(|r| {
            let p = r.space.map_or(Placed::UNMOVED, |s| placed[s as usize]);
            r.rect.contains(x - p.shift.0, y - p.shift.1) && p.seen.contains(x, y)
        });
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
    fn sticky_boxes_stick_to_a_scroll_container() {
        let p = page(
            "<div id=s style='overflow:auto;height:100px'><div id=k style='position:sticky;top:0;height:20px'></div>\
             <div style='height:900px'></div></div>",
        );
        assert_eq!(p.at(5.0, 5.0, 0.0, &[("s", 300.0)])[0], "k");
        assert_eq!(p.at(5.0, 5.0, 60.0, &[("s", 300.0)])[0], "k", "the page's own position doesn't matter to it");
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
