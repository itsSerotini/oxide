//! CSS: syntax, selectors, media queries, values and the cascade.
//!
//! - [`tokenizer`] / [`parser`]: CSS Syntax Level 3 into rules with raw component values
//!   (so `var()` can be substituted before a declaration is interpreted).
//! - [`selector`]: compound/complex selectors, specificity, right-to-left matching.
//! - [`media`]: media query evaluation against the viewport.
//! - [`supports`]: `@supports`; [`container`]: `@container`, which goes back and forth with
//!   layout.
//! - [`values`]: lengths, colours, keywords.
//! - [`style`]: the cascade — rule bucketing, parallel selector matching (rayon),
//!   origin/importance ordering, inheritance, custom properties, computed values.

pub mod animate;
pub mod color;
pub mod container;
pub mod counters;
pub mod cssom;
pub mod dependence;
pub mod easing;
pub mod features;
pub mod grid;
pub mod look;
pub mod media;
pub mod motion;
pub mod paint;
pub mod parser;
pub mod scope;
pub mod selector;
pub mod serialize;
pub mod sheets;
pub mod srcset;
pub mod style;
pub mod supports;
pub mod tokenizer;
pub mod transform;
pub mod usual;
pub mod values;

pub use parser::{Declaration, Rule, Stylesheet, parse_stylesheet};
pub use selector::ElementState;
pub use style::{ComputedStyle, Origin, StyleContext, Styles, compute_styles, restyle::Restyler, supports};
