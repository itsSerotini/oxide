//! What inline layout needs besides putting pieces on lines: where a word may be divided,
//! how high something stands on its line, how wide balanced lines are, and the boxes of
//! inline elements.

use std::sync::Arc;

use oxide_css::ComputedStyle;
use oxide_css::style::{Position, VerticalAlign, WhiteSpace};
use oxide_css::values::Rgba;

use super::{Ctx, Piece, box_paint, definite};
use crate::Rect;
use crate::display::{Fragment, Item};
use crate::text::FontSpec;

/// The parts of a word between which a line may end: each with the character it starts at,
/// and for all but the first whether a line that ends before it shows a hyphen.
pub(super) fn divide(word: &str, at: u32, wraps: bool) -> Vec<(&str, u32, Option<bool>)> {
    if word.bytes().all(|b| b.is_ascii() && b != b'-' && b != b'?') || !wraps && !word.contains(['\u{ad}', '\u{200b}']) {
        return vec![(word, at, None)];
    }
    let mut out = Vec::new();
    let (mut start, mut at, mut soft) = (0, at, None);
    let mut part = |to: usize, soft: Option<bool>, start: usize, at: &mut u32| {
        let text = &word[start..to];
        // Neither is seen, but both are characters of the page's text.
        let shown = text.trim_end_matches(['\u{ad}', '\u{200b}']);
        if !shown.is_empty() || out.is_empty() {
            out.push((shown, *at, soft));
        }
        *at += text.chars().count() as u32;
    };
    if word.is_ascii() {
        let b = word.as_bytes();
        for i in 1..b.len() {
            // After a hyphen inside of a word, not after the minus of a number.
            let hyphen = b[i - 1] == b'-' && b[i] != b'-' && i > 1 && b[i - 2].is_ascii_alphanumeric();
            if hyphen && b[i].is_ascii_alphanumeric() || b[i - 1] == b'?' && b[i].is_ascii_alphanumeric() {
                part(i, soft, start, &mut at);
                (start, soft) = (i, Some(false));
            }
        }
    } else {
        for (i, _) in unicode_linebreak::linebreaks(word).filter(|(i, _)| *i < word.len()) {
            // As for ASCII: a line doesn't end after "/" or before a number's sign.
            if word[..i].ends_with(['/', '|']) {
                continue;
            }
            part(i, soft, start, &mut at);
            (start, soft) = (i, Some(word[..i].ends_with('\u{ad}')));
        }
    }
    part(word.len(), soft, start, &mut at);
    out
}

/// Where something inside a line is put, apart from the line's own baseline.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Lift {
    /// How far its baseline is above that of the line; for an atomic inline, its top.
    pub up: f32,
    /// How far the inline elements around it are moved (`position: relative`).
    pub by: (f32, f32),
    pub opacity: f32,
}

impl Lift {
    pub const NONE: Self = Self { up: 0.0, by: (0.0, 0.0), opacity: 1.0 };

    /// The same inside of an inline element of this style, but for its `vertical-align`.
    pub fn of_span(self, s: &ComputedStyle, cb_w: f32, cb_h: Option<f32>) -> Self {
        let mut by = self.by;
        if s.position == Position::Relative {
            by.0 += match (s.inset.left.lp(), s.inset.right.lp()) {
                (Some(l), _) => l.resolve(cb_w),
                (None, Some(r)) => -r.resolve(cb_w),
                _ => 0.0,
            };
            by.1 += match (definite(s.inset.top, cb_h), definite(s.inset.bottom, cb_h)) {
                (Some(t), _) => t,
                (None, Some(b)) => -b,
                _ => 0.0,
            };
        }
        Self { up: self.up, by, opacity: self.opacity * s.opacity }
    }

    pub fn fade(self, c: Rgba) -> Rgba {
        if self.opacity >= 1.0 { c } else { Rgba { a: (f32::from(c.a) * self.opacity.max(0.0)).round() as u8, ..c } }
    }
}

/// The width at which lines of `text-wrap: balance` break: the smallest that needs no more
/// lines than `avail` does. (Only for a few lines of text alone, as in other browsers.)
pub(super) fn balanced(pieces: &[Piece], avail: f32) -> Option<f32> {
    if pieces.len() > 400 || pieces.iter().any(|p| matches!(p, Piece::Atomic { .. } | Piece::Break)) {
        return None;
    }
    let lines = |limit: f32| {
        let (mut lines, mut line, mut word, mut space) = (1, 0.0f32, 0.0f32, 0.0f32);
        for p in pieces.iter().chain([&Piece::Soft { hyphen: false }]) {
            let gap = match p {
                Piece::Word { w, .. } | Piece::Start { w, .. } | Piece::End { w, .. } | Piece::Space { w, breakable: false, .. } => {
                    word += w;
                    continue;
                }
                Piece::Space { w, .. } => *w,
                Piece::Out { .. } => continue,
                _ => 0.0,
            };
            if line > 0.0 && line + space + word > limit + 0.01 {
                lines += 1;
                line = word;
            } else {
                line += space + word;
            }
            (word, space) = (0.0, gap);
        }
        lines
    };
    let needed = lines(avail);
    if !(2..=6).contains(&needed) {
        return None;
    }
    let (mut low, mut high) = (avail / needed as f32 / 2.0, avail);
    while high - low > 0.5 {
        let mid = (low + high) / 2.0;
        if lines(mid) > needed { low = mid } else { high = mid }
    }
    Some(high)
}

/// Whether spaces of this style stay at the ends of lines.
pub(super) fn keeps_spaces(s: &ComputedStyle) -> bool {
    matches!(s.white_space, WhiteSpace::Pre | WhiteSpace::PreWrap | WhiteSpace::BreakSpaces)
}

impl Ctx<'_, '_> {
    /// How far `vertical-align` puts something `(above, below)` its baseline over that of what
    /// is `around` it. (`top` and `bottom` are a matter of the whole line.)
    pub(super) fn lift(&mut self, s: &ComputedStyle, around: &ComputedStyle, (above, below): (f32, f32), line_height: f32) -> f32 {
        let size = around.font_size;
        match s.vertical_align {
            VerticalAlign::Baseline | VerticalAlign::Top | VerticalAlign::Bottom => 0.0,
            VerticalAlign::Super => size / 3.0 + 1.0,
            VerticalAlign::Sub => -(size / 5.0 + 1.0),
            // The middle of a small letter.
            VerticalAlign::Middle => size * 0.25 - (above - below) / 2.0,
            VerticalAlign::TextTop => self.m.extent(&FontSpec::from_style(around)).0 - above,
            VerticalAlign::TextBottom => below - self.m.extent(&FontSpec::from_style(around)).1,
            VerticalAlign::Raised(by) => by.resolve(line_height),
        }
    }

    /// The box of an inline element on one line, from `x.0` to `x.1`: its background, border
    /// and pictures go to `under`, its outline (the focus ring of a link, say) to `over`.
    /// `ends`: whether it starts and ends here.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn span_box(
        &mut self,
        s: &Arc<ComputedStyle>,
        x: (f32, f32),
        ends: (bool, bool),
        baseline: f32,
        lift: Lift,
        off: (f32, f32),
        under: &mut Vec<Item>,
        over: &mut Vec<Item>,
    ) {
        // Most of them have nothing to show but their text.
        let lined = |st: oxide_css::style::BorderStyle, w: f32| {
            !matches!(st, oxide_css::style::BorderStyle::None | oxide_css::style::BorderStyle::Hidden) && w > 0.0
        };
        let b = super::border(s);
        if s.background().a == 0
            && b.h() == 0.0
            && b.v() == 0.0
            && !lined(s.outline_style, s.outline_width)
            && s.mask_image.is_none()
            && s.background_image.iter().all(Option::is_none)
        {
            return;
        }
        let mut f = Fragment::new();
        let width = (x.1 - x.0).max(0.0);
        let pad = [s.padding.top.px, s.padding.right.px, s.padding.bottom.px, s.padding.left.px];
        box_paint(&mut f, s, width, pad);
        if !f.visible || f.background.is_none() && f.border.is_none() && f.layers.is_empty() && f.outline.is_none() && f.text_fill.is_none()
        {
            return;
        }
        let (above, below) = self.m.extent(&FontSpec::from_style(s));
        let top = baseline - lift.up - above - pad[0] - s.border_width.top;
        let height = above + below + pad[0] + pad[2] + s.border_width.top + s.border_width.bottom;
        let r = Rect::new(off.0 + x.0 + lift.by.0, off.1 + top + lift.by.1, width, height);
        if let Some(bg) = &f.background {
            let i = bg.inset;
            let rect = Rect::new(r.x + i[3], r.y + i[0], (r.w - i[1] - i[3]).max(0.0), (r.h - i[0] - i[2]).max(0.0));
            under.push(Item::Rect { rect, color: lift.fade(bg.color), radius: bg.radius });
        }
        if let Some(layer) = f.text_fill.clone() {
            under.push(Item::Fill { rect: r, layer });
        }
        for layer in f.layers.iter().rev() {
            under.push(Item::Layer { rect: r, radius: f.radius, layer: layer.clone(), opacity: lift.opacity });
        }
        if let Some(mut paint) = f.border.clone() {
            paint.colors = paint.colors.map(|c| lift.fade(c));
            if !ends.0 {
                paint.widths[3] = 0.0;
            }
            if !ends.1 {
                paint.widths[1] = 0.0;
            }
            under.push(Item::Border { rect: r, paint });
        }
        if let Some((mut paint, offset)) = f.outline.as_deref().cloned()
            && r.w > 0.0
        {
            let d = offset + paint.widths[0];
            paint.colors = paint.colors.map(|c| lift.fade(c));
            paint.radius = paint.radius.map(|x| if x > 0.0 { x + d.max(0.0) } else { x });
            over.push(Item::Border { rect: Rect::new(r.x - d, r.y - d, r.w + 2.0 * d, r.h + 2.0 * d), paint });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::tests::{boxes, runs};

    const CSS: &str = "body { margin: 0; font-size: 10px; line-height: 10px }";

    #[test]
    fn raised_text_carries_what_is_in_it() {
        // As in a footnote: the link inside of the <sup> goes up with it.
        let t = runs("a<sup style='font-size:10px'><a href=x><span>1</span></a></sup>", CSS, 200.0);
        assert!((t[0].1 - t[1].1 - (10.0 / 3.0 + 1.0)).abs() < 0.01, "{t:?}");
        let t = runs("a<span style='vertical-align:-3px'>b</span><span style='vertical-align:20%'>c</span>", CSS, 200.0);
        assert_eq!((t[1].1 - t[0].1, t[2].1 - t[0].1), (3.0, -2.0));
    }

    #[test]
    fn inline_blocks_can_go_to_the_edges_of_the_line() {
        let css = format!("{CSS} i {{ display: inline-block; width: 5px }}");
        let html = "x<i id=a style='height:40px;vertical-align:top'></i><i id=b style='height:10px;vertical-align:bottom'></i>\
                    <i id=c style='height:20px;vertical-align:text-top'></i>";
        let b = boxes(html, &css, 200.0);
        assert_eq!((b["a"].y, b["b"].bottom()), (0.0, 40.0));
        assert!(b["c"].y < 10.0);
    }

    #[test]
    fn inline_elements_move_and_fade() {
        let t = runs("<p style='margin:0'>a<span style='position:relative;top:2px;left:3px'>b</span></p>", CSS, 200.0);
        assert_eq!((t[1].0 - t[0].0, t[1].1 - t[0].1), (8.0, 2.0));
        let half = Lift { opacity: 0.5, ..Lift::NONE };
        assert_eq!(half.fade(Rgba::rgb(0)).a, 128);
    }

    #[test]
    fn a_line_ends_after_a_hyphen() {
        let lines = |html: &str, w| runs(html, CSS, w).into_iter().map(|t| t.2).collect::<Vec<_>>();
        assert_eq!(lines("well-known", 30.0), ["well-", "known"]);
        assert_eq!(lines("co\u{ad}operate", 40.0), ["co", "-", "operate"]);
        assert_eq!(lines("co\u{ad}operate", 100.0), ["cooperate"]);
    }

    #[test]
    fn balanced_lines_are_about_as_long() {
        let lines = |css: &str| {
            let html = format!("<p style='margin:0;{css}'>aaa bbb ccc ddd eee fff</p>");
            runs(&html, CSS, 90.0).into_iter().map(|t| t.2).collect::<Vec<_>>()
        };
        assert_eq!(lines(""), ["aaa bbb ccc ddd", "eee fff"]);
        assert_eq!(lines("text-wrap:balance"), ["aaa bbb ccc", "ddd eee fff"]);
    }

    #[test]
    fn words_divide_where_other_browsers_divide_them() {
        let parts =
            |w| divide(w, 0, true).into_iter().map(|(t, at, soft)| format!("{t}@{at}{}", if soft == Some(true) { "-" } else { "" }));
        let all = |w| parts(w).collect::<Vec<_>>().join(" ");
        assert_eq!(all("plain"), "plain@0");
        assert_eq!(all("well-known"), "well-@0 known@5");
        assert_eq!(all("-5"), "-5@0");
        assert_eq!(all("a--b"), "a--b@0");
        assert_eq!(all("https://a.b/c?d=e"), "https://a.b/c?@0 d=e@14");
        assert_eq!(all("co\u{ad}operate"), "co@0 operate@3-");
        assert_eq!(all("日本語"), "日@0 本@1 語@2");
        assert_eq!(all("日本。"), "日@0 本。@1", "no line starts with a full stop");
        assert_eq!(divide("well-known", 0, false).len(), 1);
    }
}
