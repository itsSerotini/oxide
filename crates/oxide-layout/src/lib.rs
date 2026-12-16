//! Layout: DOM + computed styles → box tree → fragments → a flat display list.
//!
//! - [`boxes`]: box generation (anonymous blocks, blockified inlines, atomic inlines,
//!   replaced elements, list items).
//! - [`layout`]: block flow with margin collapsing and floats, inline formatting with
//!   greedy line breaking and baseline alignment, flexbox, automatic table layout,
//!   relative/absolute/fixed positioning and intrinsic (min/max-content) sizing.
//! - [`display`]: fragment flattening into paint items with clips, stacking order and
//!   link hit-regions.
//!
//! Text is measured through [`TextMeasurer`], so layout stays independent of the GPU
//! text stack (the UI implements it with the same shaper it paints with).

pub mod boxes;
pub mod display;
pub mod layout;
mod text;

pub use display::{DisplayList, PaintItem};
pub use layout::{LayoutStats, layout_document, layout_document_with};
pub use text::{FixedMeasurer, FontSpec, TextMeasurer};

/// An axis-aligned rectangle in CSS px.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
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

    pub fn intersects(&self, o: &Rect) -> bool {
        self.x < o.right() && o.x < self.right() && self.y < o.bottom() && o.y < self.bottom()
    }

    pub fn intersect(&self, o: &Rect) -> Rect {
        let x = self.x.max(o.x);
        let y = self.y.max(o.y);
        Rect::new(x, y, (self.right().min(o.right()) - x).max(0.0), (self.bottom().min(o.bottom()) - y).max(0.0))
    }
}
