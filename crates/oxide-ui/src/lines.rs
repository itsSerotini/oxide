//! Borders and lines of text that aren't plain: dotted, dashed, double and wavy ones.

use oxide_css::look::LineStyle;
use oxide_gfx::{Color, Point, Quad, Rect};
use oxide_layout::display::BorderPaint;

use crate::ui::Ui;
use crate::webview::color;

/// Most pieces of a side.
const MAX_PIECES: usize = 2000;

pub fn border(ui: &mut Ui, r: Rect, b: &BorderPaint) {
    let same = b.widths.iter().all(|w| *w == b.widths[0])
        && b.colors.iter().all(|c| *c == b.colors[0])
        && b.lines.iter().all(|l| *l == b.lines[0]);
    let w = b.widths[0];
    if same && b.lines[0] == LineStyle::Double && w > 0.0 {
        if b.colors[0].a > 0 {
            let line = (w / 3.0).round().max(1.0);
            let d = w - line;
            for (rect, radii) in [(r, b.radius), (r.inset(d), b.radius.map(|v| (v - d).max(0.0)))] {
                ui.quad(Quad::rect(rect, Color::TRANSPARENT).radii(radii).border(line, color(b.colors[0])));
            }
        }
        return;
    }
    if same && w > 0.0 && b.radius.iter().any(|v| *v > 0.0) && matches!(b.lines[0], LineStyle::Dotted | LineStyle::Dashed) {
        if b.colors[0].a > 0 {
            around(ui, r, b.radius, w, b.lines[0], color(b.colors[0]));
        }
        return;
    }
    let [t, rt, bt, l] = b.widths;
    let edges = [
        (Rect::new(r.x, r.y, r.w, t), true),
        (Rect::new(r.right() - rt, r.y, rt, r.h), false),
        (Rect::new(r.x, r.bottom() - bt, r.w, bt), true),
        (Rect::new(r.x, r.y, l, r.h), false),
    ];
    for (i, (e, across)) in edges.into_iter().enumerate() {
        if e.w > 0.0 && e.h > 0.0 && b.colors[i].a > 0 {
            side(ui, e, across, b.lines[i], color(b.colors[i]));
        }
    }
}

/// How long a piece is and how far the next one is, for a line `all` long and `w` wide:
/// it begins and ends with a piece.
fn steps(style: LineStyle, all: f32, w: f32) -> (f32, f32) {
    let (piece, gap) = match style {
        LineStyle::Dotted => (w, w),
        _ if w >= 3.0 => (2.0 * w, w),
        _ => (3.0 * w, 2.0 * w),
    };
    let n = ((all - piece) / (piece + gap)).round().max(1.0);
    (piece, ((all - piece) / n).max(piece))
}

/// One straight side.
fn side(ui: &mut Ui, e: Rect, across: bool, style: LineStyle, c: Color) {
    let (all, w) = if across { (e.w, e.h) } else { (e.h, e.w) };
    // A piece of it, from `at` on, `off` from its outer edge.
    let piece = |at: f32, len: f32, off: f32, thick: f32| {
        if across { Rect::new(e.x + at, e.y + off, len, thick) } else { Rect::new(e.x + off, e.y + at, thick, len) }
    };
    match style {
        LineStyle::Solid => ui.fill(e, c, 0.0),
        LineStyle::Double => {
            let line = (w / 3.0).round().max(1.0);
            ui.fill(piece(0.0, all, 0.0, line), c, 0.0);
            ui.fill(piece(0.0, all, w - line, line), c, 0.0);
        }
        LineStyle::Dotted | LineStyle::Dashed => {
            let (len, step) = steps(style, all, w);
            // Only what can be seen: a side can be very long.
            let clip = ui.clip();
            let (from, to) = if across { (clip.x - e.x, clip.right() - e.x) } else { (clip.y - e.y, clip.bottom() - e.y) };
            let first = ((from - len) / step).floor().max(0.0);
            for i in 0..MAX_PIECES {
                let at = (first + i as f32) * step;
                if at > to || at > all - len * 0.5 {
                    break;
                }
                let round = if style == LineStyle::Dotted && w >= 2.0 { w / 2.0 } else { 0.0 };
                ui.fill(piece(at, len.min(all - at), 0.0, w), c, round);
            }
        }
        LineStyle::Wavy => {
            let clip = ui.clip();
            let half = (w * 2.0).max(3.0);
            let first = ((clip.x - e.x) / half).floor().max(0.0);
            let point =
                |i: f32| Point::new(e.x + (i * half).min(all), e.y + w / 2.0 + if i % 2.0 == 0.0 { half * 0.5 } else { -half * 0.5 });
            for i in (0..MAX_PIECES).map(|i| first + i as f32) {
                if i * half >= all || e.x + i * half > clip.right() {
                    break;
                }
                ui.quad(Quad::segment(point(i), point(i + 1.0), w, c));
            }
        }
    }
}

/// All sides of a box with round corners.
fn around(ui: &mut Ui, r: Rect, radii: [f32; 4], w: f32, style: LineStyle, c: Color) {
    // The middle of the line.
    let m = r.inset(w / 2.0);
    let most = m.w.min(m.h) / 2.0;
    let k = radii.map(|v| (v - w / 2.0).clamp(0.0, most.max(0.0)));
    let quarter = std::f32::consts::FRAC_PI_2;
    // From the end of the top left corner on, clockwise: a straight part, then a corner.
    let sides = [m.w - k[0] - k[1], m.h - k[1] - k[2], m.w - k[2] - k[3], m.h - k[3] - k[0]];
    let bends = [k[1], k[2], k[3], k[0]];
    let whole: f32 = sides.iter().sum::<f32>() + bends.iter().sum::<f32>() * quarter;
    if !(whole > 0.0 && whole.is_finite()) {
        return;
    }
    let at = |mut s: f32| {
        s = s.rem_euclid(whole);
        for i in 0..4 {
            // Where the corner turns about, and the way there.
            let (cx, cy, a) = match i {
                0 => (m.right() - k[1], m.y + k[1], -quarter),
                1 => (m.right() - k[2], m.bottom() - k[2], 0.0),
                2 => (m.x + k[3], m.bottom() - k[3], quarter),
                _ => (m.x + k[0], m.y + k[0], 2.0 * quarter),
            };
            let (dx, dy) = [(1.0, 0.0), (0.0, 1.0), (-1.0, 0.0), (0.0, -1.0)][i];
            if s <= sides[i] {
                let left = sides[i] - s;
                return Point::new(cx + bends[i] * a.cos() - dx * left, cy + bends[i] * a.sin() - dy * left);
            }
            s -= sides[i];
            let bend = bends[i] * quarter;
            if s <= bend {
                let a = a + s / bends[i].max(1e-3);
                return Point::new(cx + bends[i] * a.cos(), cy + bends[i] * a.sin());
            }
            s -= bend;
        }
        Point::new(m.x + k[0], m.y)
    };
    let (len, step) = steps(style, whole, w);
    let n = (whole / step).round().max(1.0);
    let step = whole / n;
    for i in 0..(n as usize).min(MAX_PIECES) {
        let from = i as f32 * step;
        if style == LineStyle::Dotted {
            let p = at(from);
            ui.fill(Rect::new(p.x - w / 2.0, p.y - w / 2.0, w, w), c, w / 2.0);
            continue;
        }
        // (Its ends are round, and reach a little further.)
        let (from, to) = (from + w * 0.3, from + len - w * 0.3);
        let parts = ((to - from) / 6.0).ceil().clamp(1.0, 16.0);
        for j in 0..parts as usize {
            let on = |j: f32| at(from + (to - from) * j / parts);
            ui.quad(Quad::segment(on(j as f32), on(j as f32 + 1.0), w, c));
        }
    }
}
