//! Layout: DOM + computed styles → box tree → fragments → a flat display list.
//!
//! - [`boxes`]: box generation (anonymous blocks, blockified inlines, atomic inlines,
//!   replaced elements, list items).
//! - [`layout`]: block flow with margin collapsing and floats, inline formatting with
//!   greedy line breaking and baseline alignment, flexbox, automatic table layout,
//!   relative/absolute/fixed positioning and intrinsic (min/max-content) sizing.
//! - [`geometry`]: where elements are, how scrolling moves them, and hit testing.
//! - [`display`]: fragment flattening into paint items with clips, stacking order and
//!   link hit-regions.
//!
//! Text is measured through [`TextMeasurer`], so layout stays independent of the GPU
//! text stack (the UI implements it with the same shaper it paints with).

pub mod boxes;
mod collapse;
mod counters;
pub mod display;
pub mod geometry;
pub mod layout;
mod text;
pub mod texts;

use std::sync::Arc;

pub use display::{DisplayList, Join, PaintItem, Source};
pub use geometry::{Geometry, Scrolled};
pub use layout::{LayoutStats, Layouter, layout_document, layout_document_with};
use oxide_css::{Restyler, Styles};
use oxide_html::Document;
pub use text::{FixedMeasurer, FontSpec, FontWidths, TextMeasurer};

/// How often the page is laid out for one answer at most, for containers in containers.
const MAX_ROUNDS: usize = 16;

/// Lays a page out until its styles go by the size its containers have
/// ([`oxide_css::container`]): once, unless a condition or a unit asks for one that isn't
/// the size the styles were worked out with. Containers don't depend on what is in them, so
/// each round settles those one level deeper. Returns the styles too if they are others.
pub fn settled(
    restyler: &mut Restyler,
    doc: &Document,
    styles: &Arc<Styles>,
    lay_out: &mut dyn FnMut(&Arc<Styles>) -> DisplayList,
) -> (DisplayList, Option<Arc<Styles>>) {
    let mut list = lay_out(styles);
    if list.containers.is_empty() {
        return (list, None);
    }
    let mut new: Option<Arc<Styles>> = None;
    for _ in 1..MAX_ROUNDS {
        let Some(s) = restyler.settle(doc, new.as_ref().unwrap_or(styles), &list.containers) else { break };
        let s = Arc::new(s);
        list = lay_out(&s);
        new = Some(s);
    }
    let sizes = &new.as_ref().unwrap_or(styles).sizes;
    let mut sizes: Vec<_> = sizes.iter().map(|(n, s)| (*n, *s)).collect();
    sizes.sort_by_key(|s| s.0);
    Arc::make_mut(&mut list.geometry).containers = sizes;
    (list, new)
}

/// An axis-aligned rectangle in CSS px.
#[derive(Debug, Clone, Copy, PartialEq, Default, serde::Serialize, serde::Deserialize)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    pub fn right(&self) -> f32 {
        self.x + self.w
    }

    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }

    pub fn translate(&self, dx: f32, dy: f32) -> Rect {
        Rect::new(self.x + dx, self.y + dy, self.w, self.h)
    }

    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.right() && y >= self.y && y < self.bottom()
    }

    pub fn union(&self, o: &Rect) -> Rect {
        let (x, y) = (self.x.min(o.x), self.y.min(o.y));
        Rect::new(x, y, self.right().max(o.right()) - x, self.bottom().max(o.bottom()) - y)
    }

    pub fn intersects(&self, o: &Rect) -> bool {
        self.x < o.right() && o.x < self.right() && self.y < o.bottom() && o.y < self.bottom()
    }

    pub fn intersect(&self, o: &Rect) -> Rect {
        let x = self.x.max(o.x);
        let y = self.y.max(o.y);
        Rect::new(x, y, (self.right().min(o.right()) - x).max(0.0), (self.bottom().min(o.bottom()) - y).max(0.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oxide_css::{StyleContext, parse_stylesheet};
    use oxide_html::{FormState, NodeId};

    /// Lays `html` out, and says how often that took and how high `#x` is.
    fn laid(html: &str, css: &str) -> (usize, Option<f32>) {
        let doc = oxide_html::parse(html);
        let (sheet, ctx) = (parse_stylesheet(css), StyleContext::default());
        let mut restyler = Restyler::default();
        let styles = Arc::new(restyler.style(&doc, &[&sheet], &ctx));
        let (mut layouter, mut times) = (Layouter::default(), 0);
        let (list, _) = settled(&mut restyler, &doc, &styles, &mut |styles| {
            times += 1;
            layouter.layout(&doc, styles, &FormState::default(), 800.0, 600.0, &mut FixedMeasurer, &|_| None).0
        });
        let x = doc.descendants(Document::ROOT).find(|&n| doc.element(n).is_some_and(|e| e.id.as_deref() == Some("x")));
        let height = |n: NodeId| list.geometry.element_boxes().get(&n).map(|b| b.rect.h);
        (times, x.and_then(height))
    }

    #[test]
    fn a_page_is_laid_out_as_often_as_its_containers_nest() {
        let html = "<div id=a><div id=b><p id=x>some text</p></div></div>";
        assert_eq!(laid(html, "#x { height: 9px }"), (1, Some(9.0)), "without containers once");
        let quiet = "#a { container-type: inline-size } #x { height: 9px }";
        assert_eq!(laid(html, quiet), (1, Some(9.0)), "nobody asks");
        let css = "#a { container-type: inline-size; width: 400px } #x { height: 9px }
                   @container (width >= 300px) { #x { height: 20px } }";
        assert_eq!(laid(html, css), (2, Some(20.0)));
        // The inner one gets its width from what the outer one's says.
        let css = "#a, #b { container-type: inline-size } #a { width: 400px } #x { height: 9px }
                   @container (width: 400px) { #b { width: 200px } } @container (width: 200px) { #x { height: 30px } }";
        assert_eq!(laid(html, css), (3, Some(30.0)));
        let css = "#a { container-type: size; height: 80px; width: 300px } #x { height: 50cqh; width: 10cqw }";
        assert_eq!(laid(html, css), (2, Some(40.0)));
    }

    #[test]
    fn what_is_in_a_container_does_not_change_its_size() {
        let html = "<div id=f><div id=x><p>some text that is wide</p></div></div>";
        assert_eq!(laid(html, "#f { display: flex } #x { container-type: size } #x p { height: 90px }").1, Some(0.0));
        let float = "#x { float: left; container-type: inline-size; height: 5px } @container (width >= 0px) { p { width: 500px } }";
        assert_eq!(laid(html, float), (2, Some(5.0)));
    }
}
