//! Paint values beyond plain colours: gradients, box shadows and 2D transforms.

use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::parser::ComponentValue as CV;
use crate::tokenizer::Token;
use crate::values::{self, ColorValue, LengthContext, LengthPercentage as LP, significant};

/// What a `background-image` (or `mask-image`) layer shows.
#[derive(Debug, Clone, PartialEq)]
pub enum ImageSource {
    /// An absolute URL (resolved when the sheet loads).
    Url(Arc<str>),
    Gradient(Arc<Gradient>),
}

impl ImageSource {
    pub fn url(&self) -> Option<&Arc<str>> {
        match self {
            ImageSource::Url(u) => Some(u),
            ImageSource::Gradient(_) => None,
        }
    }
}

/// How many layers of backgrounds a box has at most: the ones on top. (There are thousands
/// of boxes to paint them on.)
pub const MAX_LAYERS: usize = 64;

/// A property with a value for each layer. Mostly there is one.
#[derive(Debug, Clone, PartialEq)]
pub struct Layers<T> {
    pub first: T,
    rest: Option<Arc<[T]>>,
}

impl<T> Layers<T> {
    pub const fn one(first: T) -> Self {
        Self { first, rest: None }
    }

    /// `None` without any.
    pub fn of(values: Vec<T>) -> Option<Self> {
        let mut values = values.into_iter().take(MAX_LAYERS);
        let first = values.next()?;
        let rest: Arc<[T]> = values.collect();
        Some(Self { first, rest: (!rest.is_empty()).then_some(rest) })
    }

    pub fn iter(&self) -> impl Iterator<Item = &T> {
        std::iter::once(&self.first).chain(self.rest.iter().flat_map(|r| r.iter()))
    }

    /// The value for layer `i`: they repeat when there are too few.
    pub fn get(&self, i: usize) -> &T {
        let rest = self.rest.as_deref().unwrap_or_default();
        match i % (rest.len() + 1) {
            0 => &self.first,
            i => &rest[i - 1],
        }
    }

    /// Reads a comma-separated list.
    pub(crate) fn parse(v: &[CV], one: impl Fn(&[CV]) -> Option<T>) -> Option<Self> {
        Self::of(v.split(|c| matches!(c, CV::Token(Token::Comma))).take(MAX_LAYERS).map(one).collect::<Option<_>>()?)
    }
}

/// How far a radial gradient reaches.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum RadialSize {
    ClosestSide,
    FarthestSide,
    ClosestCorner,
    #[default]
    FarthestCorner,
    /// Its radii, across and down (the same for a circle).
    Radii(LP, LP),
}

#[derive(Debug, Clone, PartialEq)]
pub enum GradientShape {
    /// The gradient line's direction in degrees, clockwise from "to top".
    Linear { angle: f32 },
    /// Centre (percentages of the box) and whether it's a circle (else an ellipse).
    Radial { circle: bool, size: RadialSize, center: (LP, LP) },
}

#[derive(Debug, Clone, PartialEq)]
pub struct ColorStop {
    pub color: ColorValue,
    /// Position along the gradient line (`None`: spread evenly).
    pub position: Option<LP>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Gradient {
    pub shape: GradientShape,
    pub stops: Vec<ColorStop>,
    pub repeating: bool,
}

/// `<angle>` in degrees.
fn angle(c: &CV) -> Option<f32> {
    match c {
        CV::Token(Token::Dimension(n, u)) => match u.to_ascii_lowercase().as_str() {
            "deg" => Some(*n),
            "rad" => Some(n.to_degrees()),
            "turn" => Some(n * 360.0),
            "grad" => Some(n * 0.9),
            _ => None,
        },
        CV::Token(Token::Number(n)) if *n == 0.0 => Some(0.0),
        _ => None,
    }
}

/// Stops of a gradient and shadows of a box, which every element has for itself: what
/// comes after so many isn't drawn.
pub(crate) const MAX_PARTS: usize = 1000;

fn split_commas(args: &[CV]) -> Vec<Vec<&CV>> {
    let mut out = vec![Vec::new()];
    for c in significant(args) {
        if matches!(c, CV::Token(Token::Comma)) {
            if out.len() == MAX_PARTS {
                break;
            }
            out.push(Vec::new());
        } else if let Some(last) = out.last_mut() {
            last.push(c);
        }
    }
    out
}

fn color_stops(groups: &[Vec<&CV>], ctx: &LengthContext) -> Option<Vec<ColorStop>> {
    let mut stops = Vec::new();
    for g in groups {
        let (mut color, mut positions) = (None, Vec::new());
        for c in g {
            if let Some(col) = values::color_from(c) {
                color = Some(col);
            } else {
                positions.push(values::lp_from(c, ctx)?);
            }
        }
        // A colour hint (a lone position) isn't supported: skip it.
        let Some(color) = color else { continue };
        if positions.is_empty() {
            stops.push(ColorStop { color, position: None });
        }
        // `red 10% 20%` is two stops.
        for p in positions.into_iter().take(2) {
            stops.push(ColorStop { color, position: Some(p) });
        }
    }
    (stops.len() >= 2).then_some(stops)
}

fn side_angle(words: &[&str]) -> Option<f32> {
    let (mut x, mut y) = (0.0f32, 0.0f32);
    for w in words {
        match *w {
            "top" => y = -1.0,
            "bottom" => y = 1.0,
            "left" => x = -1.0,
            "right" => x = 1.0,
            _ => return None,
        }
    }
    // Corner directions use 45° multiples (exact for squares, close otherwise).
    Some(match (x as i32, y as i32) {
        (0, -1) => 0.0,
        (1, -1) => 45.0,
        (1, 0) => 90.0,
        (1, 1) => 135.0,
        (0, 1) => 180.0,
        (-1, 1) => 225.0,
        (-1, 0) => 270.0,
        (-1, -1) => 315.0,
        _ => return None,
    })
}

fn position_keyword(w: &str) -> Option<LP> {
    Some(LP {
        px: 0.0,
        percent: match w {
            "left" | "top" => 0.0,
            "center" => 50.0,
            "right" | "bottom" => 100.0,
            _ => return None,
        },
    })
}

/// `<position>`: keywords, lengths and edge offsets (`right 10px top`).
pub(crate) fn position(parts: &[&CV], ctx: &LengthContext) -> Option<(LP, LP)> {
    let pct = |p: f32| LP { px: 0.0, percent: p };
    let kw = |c: &CV| c.ident().map(str::to_ascii_lowercase);
    let horizontal = |k: &str| matches!(k, "left" | "right");
    let vertical = |k: &str| matches!(k, "top" | "bottom");
    let val = |c: &CV| match kw(c) {
        Some(k) => position_keyword(&k),
        None => values::lp_from(c, ctx),
    };
    match parts {
        [] => None,
        [a] => {
            let k = kw(a);
            match k.as_deref() {
                Some(k) if vertical(k) => Some((pct(50.0), position_keyword(k)?)),
                _ => Some((val(a)?, pct(50.0))),
            }
        }
        [a, b] => {
            let (ka, kb) = (kw(a), kw(b));
            if ka.as_deref().is_some_and(vertical) || kb.as_deref().is_some_and(horizontal) {
                Some((val(b)?, val(a)?))
            } else {
                Some((val(a)?, val(b)?))
            }
        }
        // Edge offsets: `right 10px bottom 20px`, `right 10px top`, `left top 5px`.
        _ if parts.len() <= 4 => {
            let (mut x, mut y) = (pct(50.0), pct(50.0));
            let mut i = 0;
            while i < parts.len() {
                let k = kw(parts[i])?;
                let edge = horizontal(&k) || vertical(&k);
                let off = parts.get(i + 1).filter(|c| edge && kw(c).is_none()).and_then(|c| values::lp_from(c, ctx));
                let from_end = matches!(k.as_str(), "right" | "bottom");
                let pos = match off {
                    Some(o) if from_end => LP { px: -o.px, percent: 100.0 - o.percent },
                    Some(o) => o,
                    None => position_keyword(&k)?,
                };
                // (`center` is where both start, whichever it is for: `top 10px center`.)
                if horizontal(&k) {
                    x = pos;
                } else if edge {
                    y = pos;
                }
                i += if off.is_some() { 2 } else { 1 };
            }
            Some((x, y))
        }
        _ => None,
    }
}

/// `linear-gradient()`, `radial-gradient()` and their `repeating-` forms.
pub fn gradient(c: &CV, ctx: &LengthContext) -> Option<Gradient> {
    let CV::Function { name, args } = c else { return None };
    let name = name.to_ascii_lowercase();
    let (repeating, base) = match name.strip_prefix("repeating-") {
        Some(b) => (true, b),
        None => (false, name.as_str()),
    };
    let mut groups = split_commas(args);
    // `in <space>`: where its colours are mixed. That is sRGB here, whatever it says.
    if let Some(i) = groups.first()?.iter().position(|c| c.ident().is_some_and(|i| i.eq_ignore_ascii_case("in"))) {
        let hue = groups[0].get(i + 3).is_some_and(|c| c.ident().is_some_and(|i| i.eq_ignore_ascii_case("hue")));
        let end = (i + if hue { 4 } else { 2 }).min(groups[0].len());
        groups[0].drain(i..end);
        if groups[0].is_empty() {
            groups.remove(0);
        }
    }
    let first = groups.first()?;
    match base {
        "linear-gradient" => {
            let words: Vec<String> = first.iter().filter_map(|c| c.ident()).map(str::to_ascii_lowercase).collect();
            let (angle, rest) = if let [single] = first.as_slice()
                && let Some(a) = angle(single)
            {
                (a, &groups[1..])
            } else if words.first().map(String::as_str) == Some("to") && words.len() == first.len() {
                let sides: Vec<&str> = words[1..].iter().map(String::as_str).collect();
                (side_angle(&sides)?, &groups[1..])
            } else {
                (180.0, &groups[..])
            };
            Some(Gradient { shape: GradientShape::Linear { angle }, stops: color_stops(rest, ctx)?, repeating })
        }
        "radial-gradient" => {
            // An optional first group: a shape, a size and `at <position>`.
            let is_stop = first.iter().any(|c| values::color_from(c).is_some());
            let half = LP { px: 0.0, percent: 50.0 };
            let (mut circle, mut size, mut center) = (None, None, (half, half));
            let rest = if is_stop {
                &groups[..]
            } else {
                let at = first.iter().position(|c| c.ident().is_some_and(|i| i.eq_ignore_ascii_case("at")));
                if let Some(at) = at {
                    center = position(&first[at + 1..], ctx)?;
                }
                let mut radii = Vec::new();
                for c in &first[..at.unwrap_or(first.len())] {
                    let named = match c.ident().map(str::to_ascii_lowercase).as_deref() {
                        Some(shape @ ("circle" | "ellipse")) if circle.is_none() => {
                            circle = Some(shape == "circle");
                            continue;
                        }
                        Some("closest-side") => RadialSize::ClosestSide,
                        Some("farthest-side") => RadialSize::FarthestSide,
                        Some("closest-corner") => RadialSize::ClosestCorner,
                        Some("farthest-corner") => RadialSize::FarthestCorner,
                        Some(_) => return None,
                        None => {
                            radii.push(values::lp_from(c, ctx).filter(|l| l.px >= 0.0 && l.percent >= 0.0)?);
                            continue;
                        }
                    };
                    if size.replace(named).is_some() {
                        return None;
                    }
                }
                match (radii.as_slice(), size, circle) {
                    ([], ..) => {}
                    // One length is a circle's, two are an ellipse's.
                    ([r], None, None | Some(true)) if r.percent == 0.0 => (circle, size) = (Some(true), Some(RadialSize::Radii(*r, *r))),
                    ([x, y], None, None | Some(false)) => size = Some(RadialSize::Radii(*x, *y)),
                    _ => return None,
                }
                &groups[1..]
            };
            let (circle, size) = (circle.unwrap_or(false), size.unwrap_or_default());
            Some(Gradient { shape: GradientShape::Radial { circle, size, center }, stops: color_stops(rest, ctx)?, repeating })
        }
        _ => None,
    }
}

/// `background-image`: an image for each layer.
pub fn image_sources(v: &[CV], ctx: &LengthContext) -> Option<Layers<Option<ImageSource>>> {
    Layers::parse(v, |v| image_source(v, ctx))
}

/// The first layer of a `background-image` / `mask-image` value: `Some(None)` for
/// `none` or an image Oxide can't show (`image-set()`), `None` if invalid.
pub fn image_source(v: &[CV], ctx: &LengthContext) -> Option<Option<ImageSource>> {
    let first = v.split(|c| matches!(c, CV::Token(Token::Comma))).next()?;
    match values::single(first) {
        Some(CV::Token(Token::Url(u))) => Some(Some(ImageSource::Url(Arc::from(u.as_str())))),
        Some(CV::Function { name, args }) if name == "url" => match significant(args).next() {
            Some(CV::Token(Token::String(u))) => Some(Some(ImageSource::Url(Arc::from(u.as_str())))),
            _ => None,
        },
        Some(c) if c.ident().is_some_and(|i| i.eq_ignore_ascii_case("none")) => Some(None),
        Some(c @ CV::Function { name, .. }) if name.to_ascii_lowercase().ends_with("gradient") => {
            Some(gradient(c, ctx).map(|g| ImageSource::Gradient(Arc::new(g))))
        }
        Some(CV::Function { .. }) => Some(None),
        _ => None,
    }
}

/// One `box-shadow` layer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Shadow {
    pub x: f32,
    pub y: f32,
    pub blur: f32,
    pub spread: f32,
    pub color: ColorValue,
    pub inset: bool,
}

/// `box-shadow`: `none` or a comma-separated list.
pub fn box_shadow(v: &[CV], ctx: &LengthContext) -> Option<Arc<[Shadow]>> {
    if values::keyword(v).as_deref() == Some("none") {
        return Some(Arc::from([]));
    }
    let mut out = Vec::new();
    for g in split_commas(v) {
        let (mut lengths, mut color, mut inset) = (Vec::new(), None, false);
        for c in g {
            if c.ident().is_some_and(|i| i.eq_ignore_ascii_case("inset")) {
                inset = true;
            } else if let Some(col) = values::color_from(c) {
                color = Some(col);
            } else {
                lengths.push(values::length_px(c, ctx)?);
            }
        }
        if !(2..=4).contains(&lengths.len()) {
            return None;
        }
        let at = |i: usize| lengths.get(i).copied().unwrap_or(0.0);
        out.push(Shadow {
            x: at(0),
            y: at(1),
            blur: at(2).max(0.0),
            spread: at(3),
            color: color.unwrap_or(ColorValue::CurrentColor),
            inset,
        });
    }
    Some(Arc::from(out))
}

/// A 2D transform reduced to scale and translation (applied about the origin).
/// Rotation and skew aren't rendered: such transforms are kept as identity.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Transform {
    pub sx: f32,
    pub sy: f32,
    pub tx: LP,
    pub ty: LP,
}

impl Transform {
    pub const IDENTITY: Transform = Transform { sx: 1.0, sy: 1.0, tx: LP::ZERO, ty: LP::ZERO };

    /// This transform of what `inner` transformed first: `inner`'s translation is scaled.
    pub fn then_inside(self, inner: Transform) -> Transform {
        let along = |outer: LP, by: LP, scale: f32| LP { px: outer.px + by.px * scale, percent: outer.percent + by.percent * scale };
        Transform {
            sx: self.sx * inner.sx,
            sy: self.sy * inner.sy,
            tx: along(self.tx, inner.tx, self.sx),
            ty: along(self.ty, inner.ty, self.sy),
        }
    }
}

fn args_of(args: &[CV]) -> Vec<&CV> {
    significant(args).filter(|c| !matches!(c, CV::Token(Token::Comma))).collect()
}

fn number_of(c: &CV) -> Option<f32> {
    match c {
        CV::Token(Token::Number(n)) => Some(*n),
        CV::Token(Token::Percentage(p)) => Some(p / 100.0),
        _ => None,
    }
}

/// `transform`: `none` or a list of functions. `Some(None)` for `none`.
pub fn transform(v: &[CV], ctx: &LengthContext) -> Option<Option<Transform>> {
    if values::keyword(v).as_deref() == Some("none") {
        return Some(None);
    }
    let mut t = Transform::IDENTITY;
    let mut any = false;
    for c in significant(v) {
        let CV::Function { name, args } = c else { return None };
        let a = args_of(args);
        let lp = |i: usize| a.get(i).and_then(|c| values::lp_from(c, ctx));
        let num = |i: usize| a.get(i).and_then(|c| number_of(c));
        // Later functions apply first: translate after a scale is scaled.
        let (sx, sy, tx, ty) = match name.to_ascii_lowercase().as_str() {
            "translate" => (1.0, 1.0, lp(0)?, lp(1).unwrap_or(LP::ZERO)),
            "translatex" => (1.0, 1.0, lp(0)?, LP::ZERO),
            "translatey" => (1.0, 1.0, LP::ZERO, lp(0)?),
            "translate3d" => (1.0, 1.0, lp(0)?, lp(1)?),
            "scale" => {
                let x = num(0)?;
                (x, num(1).unwrap_or(x), LP::ZERO, LP::ZERO)
            }
            "scalex" => (num(0)?, 1.0, LP::ZERO, LP::ZERO),
            "scaley" => (1.0, num(0)?, LP::ZERO, LP::ZERO),
            "scale3d" => (num(0)?, num(1)?, LP::ZERO, LP::ZERO),
            "matrix" => {
                let m: Vec<f32> = a.iter().filter_map(|c| number_of(c)).collect();
                let [ma, mb, mc, md, me, mf] = m.as_slice() else { return None };
                if mb.abs() > 1e-4 || mc.abs() > 1e-4 {
                    // Rotation or skew: not rendered.
                    (1.0, 1.0, LP::ZERO, LP::ZERO)
                } else {
                    (*ma, *md, LP::px(*me), LP::px(*mf))
                }
            }
            "rotate" | "rotatez" | "skew" | "skewx" | "skewy" | "rotate3d" | "rotatex" | "rotatey" | "perspective" | "translatez" => {
                (1.0, 1.0, LP::ZERO, LP::ZERO)
            }
            _ => return None,
        };
        any = true;
        t = t.then_inside(Transform { sx, sy, tx, ty });
    }
    any.then_some(Some(t))
}

/// The `translate` property: `none`, or up to three lengths (the third isn't rendered).
pub fn translate(v: &[CV], ctx: &LengthContext) -> Option<Option<(LP, LP)>> {
    if values::keyword(v).as_deref() == Some("none") {
        return Some(None);
    }
    let parts = significant(v).map(|c| values::lp_from(c, ctx)).collect::<Option<Vec<LP>>>()?;
    match parts.as_slice() {
        [x] => Some(Some((*x, LP::ZERO))),
        [x, y] | [x, y, _] => Some(Some((*x, *y))),
        _ => None,
    }
}

/// The `scale` property: `none`, or up to three numbers (the third isn't rendered).
pub fn scale(v: &[CV]) -> Option<Option<(f32, f32)>> {
    if values::keyword(v).as_deref() == Some("none") {
        return Some(None);
    }
    let parts = significant(v).map(number_of).collect::<Option<Vec<f32>>>()?;
    match parts.as_slice() {
        [x] => Some(Some((*x, *x))),
        [x, y] | [x, y, _] => Some(Some((*x, *y))),
        _ => None,
    }
}

/// `transform-origin`: up to two positions (default `50% 50%`).
pub fn transform_origin(v: &[CV], ctx: &LengthContext) -> Option<(LP, LP)> {
    let parts: Vec<&CV> = significant(v).collect();
    let pos = |c: &CV| c.ident().map_or_else(|| values::lp_from(c, ctx), |w| position_keyword(&w.to_ascii_lowercase()));
    let half = LP { px: 0.0, percent: 50.0 };
    match parts.as_slice() {
        [x] => {
            // A lone vertical keyword sets y.
            if matches!(x.ident().map(str::to_ascii_lowercase).as_deref(), Some("top" | "bottom")) {
                Some((half, pos(x)?))
            } else {
                Some((pos(x)?, half))
            }
        }
        [x, y] | [x, y, _] => {
            let (x, y) = if matches!(x.ident().map(str::to_ascii_lowercase).as_deref(), Some("top" | "bottom")) { (y, x) } else { (x, y) };
            Some((pos(x)?, pos(y)?))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_values;
    use crate::values::Rgba;

    fn ctx() -> LengthContext {
        LengthContext { font_size: 16.0, root_font_size: 16.0, viewport_width: 1000.0, viewport_height: 800.0 }
    }

    fn grad(src: &str) -> Gradient {
        match image_source(&parse_values(src), &ctx()) {
            Some(Some(ImageSource::Gradient(g))) => (*g).clone(),
            other => panic!("{src}: {other:?}"),
        }
    }

    #[test]
    fn a_position_may_have_an_offset_on_one_side_only() {
        let at = |v: &str| {
            let html = oxide_html::parse(&format!("<p style='object-position: {v}'>"));
            let styles = crate::style::compute_styles(&html, &[], &Default::default());
            let (x, y) = styles.get(html.find_element("p").unwrap()).unwrap().object_position;
            ((x.percent, x.px), (y.percent, y.px))
        };
        assert_eq!(at("top 10px center"), ((50.0, 0.0), (0.0, 10.0)));
        assert_eq!(at("center bottom 10px"), ((50.0, 0.0), (100.0, -10.0)));
        assert_eq!(at("right 10px center"), ((100.0, -10.0), (50.0, 0.0)));
        assert_eq!(at("center left 10px"), ((0.0, 10.0), (50.0, 0.0)));
    }

    #[test]
    fn radial_gradients_have_sizes() {
        let size = |s: &str| match grad(&format!("radial-gradient({s}, red, blue)")).shape {
            GradientShape::Radial { circle, size, center } => (circle, size, center),
            s => panic!("{s:?}"),
        };
        let half = LP { px: 0.0, percent: 50.0 };
        assert_eq!(size("closest-side"), (false, RadialSize::ClosestSide, (half, half)));
        assert_eq!(size("circle farthest-side at 10px 20px"), (true, RadialSize::FarthestSide, (LP::px(10.0), LP::px(20.0))));
        assert_eq!(size("20px"), (true, RadialSize::Radii(LP::px(20.0), LP::px(20.0)), (half, half)));
        assert_eq!(
            size("20px 50% at right 5px top"),
            (false, RadialSize::Radii(LP::px(20.0), half), (LP { px: -5.0, percent: 100.0 }, LP::ZERO))
        );
        assert!(!size("ellipse in oklch longer hue").0);
        for bad in ["circle 10%", "circle 1px 2px", "ellipse 3px", "-1px", "circle circle", "1px 2px 3px", "closest-side 4px"] {
            assert_eq!(image_source(&parse_values(&format!("radial-gradient({bad}, red, blue)")), &ctx()), Some(None), "{bad}");
        }
    }

    #[test]
    fn layers_have_an_end_and_repeat() {
        let l = Layers::parse(&parse_values("1, 2, 3"), values::number).unwrap();
        assert_eq!((0..5).map(|i| *l.get(i)).collect::<Vec<_>>(), [1.0, 2.0, 3.0, 1.0, 2.0]);
        assert_eq!(Layers::parse(&parse_values("1, x"), values::number), None);
        let many = parse_values(&vec!["1"; 100_000].join(","));
        assert_eq!(Layers::parse(&many, values::number).unwrap().iter().count(), MAX_LAYERS);
    }

    #[test]
    fn gradients_parse() {
        let g = grad("linear-gradient(red, blue)");
        assert_eq!(g.shape, GradientShape::Linear { angle: 180.0 });
        assert_eq!(g.stops.len(), 2);
        assert_eq!(g.stops[0].color, ColorValue::Rgba(Rgba::rgb(0xff0000)));
        assert_eq!(grad("linear-gradient(to right, red, blue)").shape, GradientShape::Linear { angle: 90.0 });
        assert_eq!(grad("linear-gradient(to top left, red, blue)").shape, GradientShape::Linear { angle: 315.0 });
        assert_eq!(grad("linear-gradient(0.25turn, red, blue)").shape, GradientShape::Linear { angle: 90.0 });
        let g = grad("repeating-linear-gradient(45deg, #000 0 10px, #fff 10px 20px)");
        assert!(g.repeating);
        assert_eq!(g.stops.len(), 4, "two-position stops expand");
        assert_eq!(g.stops[1].position, Some(LP::px(10.0)));
        let r = grad("radial-gradient(circle at top right, red 10%, transparent)");
        assert_eq!(
            r.shape,
            GradientShape::Radial { circle: true, size: RadialSize::FarthestCorner, center: (LP { px: 0.0, percent: 100.0 }, LP::ZERO) }
        );
        assert_eq!(r.stops[0].position, Some(LP { px: 0.0, percent: 10.0 }));
        assert!(image_source(&parse_values("linear-gradient(red)"), &ctx()) == Some(None), "one stop is invalid");
        assert_eq!(
            image_source(&parse_values("url(a.png), linear-gradient(red, blue)"), &ctx()),
            Some(Some(ImageSource::Url("a.png".into())))
        );
    }

    #[test]
    fn shadows_parse() {
        let s = box_shadow(&parse_values("0 2px 8px rgba(0,0,0,.5), inset 1px 1px red"), &ctx()).unwrap();
        assert_eq!(s.len(), 2);
        assert_eq!((s[0].x, s[0].y, s[0].blur, s[0].spread, s[0].inset), (0.0, 2.0, 8.0, 0.0, false));
        assert!(s[1].inset);
        assert_eq!(s[1].color, ColorValue::Rgba(Rgba::rgb(0xff0000)));
        assert!(box_shadow(&parse_values("none"), &ctx()).unwrap().is_empty());
        assert!(box_shadow(&parse_values("1px"), &ctx()).is_none(), "needs two lengths");
    }

    #[test]
    fn transforms_reduce_to_scale_and_translate() {
        let t = |s: &str| transform(&parse_values(s), &ctx()).unwrap();
        assert_eq!(t("none"), None);
        let c = t("translate(-50%, -50%)").unwrap();
        assert_eq!((c.tx.percent, c.ty.percent, c.sx), (-50.0, -50.0, 1.0));
        let s = t("scale(2) translateX(10px)").unwrap();
        assert_eq!((s.sx, s.tx.px), (2.0, 20.0), "the translation is scaled");
        assert_eq!(t("rotate(45deg)"), Some(Transform::IDENTITY), "rotation isn't rendered");
        assert_eq!(t("matrix(1.5, 0, 0, 1.5, 4, 8)"), Some(Transform { sx: 1.5, sy: 1.5, tx: LP::px(4.0), ty: LP::px(8.0) }));
        assert_eq!(translate(&parse_values("-50%"), &ctx()), Some(Some((LP { px: 0.0, percent: -50.0 }, LP::ZERO))));
        assert_eq!(translate(&parse_values("1px 2px 3px"), &ctx()), Some(Some((LP::px(1.0), LP::px(2.0)))));
        assert_eq!(translate(&parse_values("red"), &ctx()), None);
        assert_eq!((scale(&parse_values("50%")), scale(&parse_values("none"))), (Some(Some((0.5, 0.5))), Some(None)));
        assert_eq!(transform_origin(&parse_values("left top"), &ctx()), Some((LP::ZERO, LP::ZERO)));
        assert_eq!(transform_origin(&parse_values("bottom"), &ctx()).unwrap().1.percent, 100.0);
    }

    #[test]
    fn lists_have_an_end() {
        let ctx = ctx();
        let many = |one: &str| crate::parser::parse_values(&vec![one; 50_000].join(","));
        assert_eq!(box_shadow(&many("0 0 1px red"), &ctx).unwrap().len(), MAX_PARTS);
        let position = |s: &str| {
            let v = crate::parser::parse_values(s);
            position(&significant(&v).collect::<Vec<_>>(), &ctx)
        };
        assert!(position("right 10px top").is_some());
        assert!(position("bogus 10px top").is_none() && position("center 10px bottom").is_none());
    }
}
