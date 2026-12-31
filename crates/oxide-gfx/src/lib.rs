//! GPU compositor and 2D renderer.
//!
//! Phase 1 scope: a retained [`Gfx`] context that draws a layered [`Scene`] of
//! SDF primitives (rounded rects with hairline borders and gradients, soft shadows,
//! capsule strokes for vector icons) and shaped text, all in logical pixels.
//! Phase 3 adds display lists from layout, layer trees and damage tracking.

mod color;
mod damage;
mod faces;
mod geom;
mod image;
mod quad;
mod renderer;
mod scene;
mod text;

pub use color::Color;
pub use damage::Scroller;
pub use faces::WebFace;
pub use geom::{Cut, Point, Rect};
pub use image::{Behind, Blend, Fade, Filter, ImageDraw, Turn};
pub use renderer::{FrameStats, Gfx, Offscreen};
pub use scene::{Group, Layer, Quad, Scene, TextItem};
pub use text::{FontRole, PageFonts, TextKey, TextMetrics, TextStyle, TextSystem};
