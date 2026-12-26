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
pub mod display;
pub mod geometry;
pub mod layout;
mod text;
pub mod texts;

pub use display::{DisplayList, Join, PaintItem, Source};
pub use geometry::{Geometry, Scrolled};
pub use layout::{LayoutStats, Layouter, layout_document, layout_document_with};
pub use text::{FixedMeasurer, FontSpec, TextMeasurer};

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
