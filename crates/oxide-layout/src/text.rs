use std::sync::Arc;

use oxide_css::ComputedStyle;
use oxide_css::features::Feature;
use oxide_css::style::{FontStyle, LineHeight};
use serde::{Deserialize, Serialize};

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
    /// What the font is asked for beyond the usual (`font-variant`, `font-feature-settings`).
    pub features: Option<Arc<Vec<Feature>>>,
}

impl FontSpec {
    /// The font of text with this style; `line-height: normal` is what the font itself says.
    #[inline]
    pub fn of(s: &ComputedStyle, m: &mut dyn TextMeasurer) -> Self {
        let mut font = Self::from_style(s);
        if s.line_height == LineHeight::Normal {
            font.line_height = m.normal_line(&font);
        }
        font
    }

    #[inline]
    pub fn from_style(s: &ComputedStyle) -> Self {
        Self {
            family: s.font_family.clone(),
            size: s.font_size,
            line_height: s.line_height_px(),
            weight: s.font_weight,
            italic: s.font_style != FontStyle::Normal,
            letter_spacing: s.letter_spacing,
            features: s.letters.features(),
        }
    }
}

/// Shaping-backed measurement, provided by the embedder.
pub trait TextMeasurer {
    /// Advance width of `text` on one line.
    fn width(&mut self, text: &str, font: &FontSpec) -> f32;
    /// Distance from the top of a `font.line_height` line box to the baseline.
    fn baseline(&mut self, font: &FontSpec) -> f32;
    /// How far the letters of `font` reach above and below the baseline.
    fn extent(&mut self, font: &FontSpec) -> (f32, f32) {
        (font.size * 0.92, font.size * 0.26)
    }
    /// `line-height: normal` for `font`.
    fn normal_line(&mut self, font: &FontSpec) -> f32 {
        LineHeight::Normal.resolve(font.size)
    }
}

/// How wide the letters of a font are, as the browser's shaper has them: what a page's process
/// measures with, which has no fonts. (Pairs of letters that move together aren't in it.)
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FontWidths {
    pub family: Arc<Vec<String>>,
    pub weight: u16,
    pub italic: bool,
    /// How far the baseline is below the middle of the line, in em.
    pub baseline: f32,
    /// How far its lines reach above and below the baseline, and the gap between them, in em
    /// (`None`: the font doesn't say).
    pub lines: Option<[f32; 3]>,
    /// In thousandths of an em, for each of [`FontWidths::letters`].
    pub widths: Vec<u16>,
}

impl FontWidths {
    /// Those there are widths of: ASCII, and Latin letters with marks.
    pub fn letters() -> impl Iterator<Item = char> {
        (' '..='\u{7e}').chain('\u{a0}'..='\u{ff}')
    }

    /// The width of `c` in em.
    pub fn width(&self, c: char) -> Option<f32> {
        let i = match c {
            ' '..='\u{7e}' => c as usize - ' ' as usize,
            '\u{a0}'..='\u{ff}' => c as usize - 0xa0 + 95,
            _ => return None,
        };
        self.widths.get(i).map(|w| f32::from(*w) / 1000.0)
    }

    /// How far its letters reach above and below the baseline at `size`, in whole pixels like
    /// everywhere.
    pub fn extent(&self, size: f32) -> Option<(f32, f32)> {
        self.lines.map(|[above, below, _]| ((above * size).round(), (below * size).round()))
    }

    pub fn normal_line(&self, size: f32) -> Option<f32> {
        self.lines.map(|l| l.iter().map(|v| (v * size).round()).sum())
    }

    pub fn is_of(&self, font: &FontSpec) -> bool {
        self.weight == font.weight && self.italic == font.italic && self.family == font.family
    }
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
