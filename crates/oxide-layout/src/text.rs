use std::sync::Arc;

use oxide_css::ComputedStyle;
use oxide_css::style::FontStyle;

/// The font properties that affect measurement and painting of a text run.
#[derive(Debug, Clone, PartialEq)]
pub struct FontSpec {
    pub family: Arc<Vec<String>>,
    pub size: f32,
    /// The computed `line-height` in px.
    pub line_height: f32,
    pub weight: u16,
    pub italic: bool,
    pub letter_spacing: f32,
}

impl FontSpec {
    pub fn from_style(s: &ComputedStyle) -> Self {
        Self {
            family: s.font_family.clone(),
            size: s.font_size,
            line_height: s.line_height_px(),
            weight: s.font_weight,
            italic: s.font_style != FontStyle::Normal,
            letter_spacing: s.letter_spacing,
        }
    }
}

/// Shaping-backed measurement, provided by the embedder.
pub trait TextMeasurer {
    /// Advance width of `text` on one line.
    fn width(&mut self, text: &str, font: &FontSpec) -> f32;
    /// Distance from the top of a `font.line_height` line box to the baseline.
    fn baseline(&mut self, font: &FontSpec) -> f32;
}

/// Deterministic metrics for tests: every char is half an em wide.
#[derive(Debug, Default)]
pub struct FixedMeasurer;

impl TextMeasurer for FixedMeasurer {
    fn width(&mut self, text: &str, font: &FontSpec) -> f32 {
        text.chars().count() as f32 * font.size * 0.5
    }

    fn baseline(&mut self, font: &FontSpec) -> f32 {
        (font.line_height - font.size) / 2.0 + font.size * 0.8
    }
}
