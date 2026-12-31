//! How things are painted beyond boxes and colours: `filter`, `clip-path`, shadows and lines
//! of text, scrollbars. Most elements have none of it, so they share the usual values.

use std::sync::{Arc, LazyLock};

use crate::paint::{self, Gradient, GradientShape, Shadow};
use crate::parser::ComponentValue as CV;
use crate::style::keyword_enum;
use crate::tokenizer::Token;
use crate::values::{self, ColorValue, LengthContext, LengthPercentage as LP, Rgba, significant};

keyword_enum!(LineStyle { Solid = "solid", Double = "double", Dotted = "dotted", Dashed = "dashed", Wavy = "wavy" } default Solid);
keyword_enum!(Scrollbar { Auto = "auto", Thin = "thin", None = "none" } default Auto);

keyword_enum!(Blend {
    Normal = "normal", Multiply = "multiply", Screen = "screen", Overlay = "overlay", Darken = "darken",
    Lighten = "lighten", ColorDodge = "color-dodge", ColorBurn = "color-burn", HardLight = "hard-light",
    SoftLight = "soft-light", Difference = "difference", Exclusion = "exclusion", Hue = "hue",
    Saturation = "saturation", Color = "color", Luminosity = "luminosity", PlusLighter = "plus-lighter",
} default Normal);

/// What isn't inherited.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Look {
    pub line_style: LineStyle,
    /// `text-decoration-thickness`; `None`: as the font wants it.
    pub line_width: Option<LP>,
    pub clip_path: Option<Arc<Shape>>,
    /// `clip: rect()`, for absolutely positioned boxes: top, right, bottom, left.
    pub clip: Option<[Option<f32>; 4]>,
    pub filter: Option<Arc<[Filter]>>,
    /// What is behind it is seen through these.
    pub backdrop_filter: Option<Arc<[Filter]>>,
    /// How its colours are mixed with those behind it.
    pub blend: Blend,
    /// `isolation: isolate`.
    pub isolated: bool,
    pub scrollbar: Scrollbar,
    /// What `::placeholder` says of a field's hint: its colour, and all of its style if its
    /// letters are others than the field's.
    pub placeholder: Option<(Rgba, Option<Arc<crate::ComputedStyle>>)>,
    /// What `::marker` says of a list item's sign: its colour, or that there is none.
    pub marker: Option<ColorValue>,
    pub no_marker: bool,
    pub backface_hidden: bool,
    /// `transform-style: preserve-3d`.
    pub keeps_space: bool,
    /// How it and what is around it in the same space are turned.
    pub turned: Option<[f32; 9]>,
}

/// What is inherited.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TextLook {
    pub shadows: Arc<[Shadow]>,
    /// `-webkit-text-fill-color`.
    pub fill: Option<ColorValue>,
    pub underline_offset: Option<LP>,
    pub accent: Option<ColorValue>,
    pub caret: Option<ColorValue>,
}

pub fn usual() -> Arc<Look> {
    static USUAL: LazyLock<Arc<Look>> = LazyLock::new(Default::default);
    USUAL.clone()
}

pub fn usual_text() -> Arc<TextLook> {
    static USUAL: LazyLock<Arc<TextLook>> = LazyLock::new(Default::default);
    USUAL.clone()
}

/// One function of `filter`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Filter {
    Brightness(f32),
    Contrast(f32),
    Grayscale(f32),
    /// In degrees.
    HueRotate(f32),
    Invert(f32),
    Opacity(f32),
    Saturate(f32),
    Sepia(f32),
    /// In px.
    Blur(f32),
    Shadow {
        x: f32,
        y: f32,
        blur: f32,
        color: ColorValue,
    },
}

/// Most functions of one `filter`.
const MAX_FILTERS: usize = 32;

/// What the functions of a `filter` come to.
#[derive(Debug, Clone, PartialEq)]
pub struct Filtered {
    /// What red, green and blue become: of each of them, and always.
    pub matrix: [[f32; 4]; 3],
    pub opacity: f32,
    pub blur: f32,
    /// Behind it: how far, how blurred, and which colour.
    pub shadow: Option<(f32, f32, f32, Rgba)>,
    /// A mask over it.
    pub fade: Option<Fade>,
    pub blend: Blend,
}

/// A mask that is a gradient along a line: how much is seen of what is under it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fade {
    /// How far along (x, y) is: x times the first, y times the second, and the third.
    pub line: [f32; 3],
    /// Up to four places on it, and how much is seen at each.
    pub stops: [(f32, f32); 4],
}

impl Fade {
    /// What `g` does as the mask of the box at (x, y), `w` by `h` large. (Only for a line, and
    /// with the first and the last places if there are too many.)
    pub fn of(g: &Gradient, current: Rgba, (x, y): (f32, f32), (w, h): (f32, f32)) -> Option<Fade> {
        let GradientShape::Linear { angle } = g.shape else { return None };
        if g.repeating || g.stops.is_empty() {
            return None;
        }
        let (s, c) = angle.to_radians().sin_cos();
        let length = (w * s).abs() + (h * c).abs();
        if length.is_nan() || length <= 0.01 {
            return None;
        }
        let line = [s / length, -c / length, 0.5 - ((x + w / 2.0) * s - (y + h / 2.0) * c) / length];
        // Those without a place are spread between their neighbours, and none is before one
        // that comes earlier.
        let last = g.stops.len() - 1;
        let mut at: Vec<Option<f32>> = g.stops.iter().map(|s| s.position.map(|p| p.resolve(length) / length)).collect();
        at[0].get_or_insert(0.0);
        at[last].get_or_insert(1.0);
        let mut stops: Vec<(f32, f32)> = Vec::with_capacity(at.len());
        let mut before = f32::MIN;
        for (i, s) in g.stops.iter().enumerate() {
            let place = at[i].unwrap_or_else(|| {
                let next = (i..=last).find(|j| at[*j].is_some()).unwrap_or(last);
                before + (at[next].unwrap_or(1.0).max(before) - before) / (next - i + 1) as f32
            });
            before = place.max(before);
            let color = if let ColorValue::Rgba(c) = s.color { c } else { current };
            stops.push((before, f32::from(color.a) / 255.0));
        }
        // (What is between two that are the same says nothing.)
        let mut i = 1;
        while i + 1 < stops.len() {
            if stops[i - 1].1 == stops[i].1 && stops[i].1 == stops[i + 1].1 {
                stops.remove(i);
            } else {
                i += 1;
            }
        }
        if stops.len() > 4 {
            stops.drain(2..stops.len() - 2);
        }
        let end = *stops.last()?;
        stops.resize(4, end);
        Some(Fade { line, stops: stops.try_into().ok()? })
    }
}

impl Filtered {
    pub const NOTHING: Filtered = Filtered { matrix: PLAIN, opacity: 1.0, blur: 0.0, shadow: None, fade: None, blend: Blend::Normal };

    /// All of `list`; `current`: the element's colour.
    pub fn of(list: &[Filter], current: Rgba) -> Filtered {
        let mut all = Filtered::NOTHING;
        for f in list {
            if let Some(m) = f.matrix() {
                all.matrix = after(&m, &all.matrix);
            }
            match *f {
                Filter::Opacity(o) => all.opacity *= o,
                Filter::Blur(b) => all.blur = all.blur.hypot(b),
                Filter::Shadow { x, y, blur, color } => {
                    let color = if let ColorValue::Rgba(c) = color { c } else { current };
                    all.shadow = all.shadow.or(Some((x, y, blur, color)));
                }
                _ => {}
            }
        }
        all
    }

    /// How far it paints around what is filtered.
    pub fn reach(&self) -> f32 {
        let shadow = self.shadow.map_or(0.0, |(x, y, blur, _)| x.abs().max(y.abs()) + 2.0 * blur);
        self.blur * 2.0 + shadow
    }
}

const PLAIN: [[f32; 4]; 3] = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0]];

/// Does `b` first, then `a`.
fn after(a: &[[f32; 4]; 3], b: &[[f32; 4]; 3]) -> [[f32; 4]; 3] {
    std::array::from_fn(|r| std::array::from_fn(|c| (0..3).map(|k| a[r][k] * b[k][c]).sum::<f32>() + if c == 3 { a[r][3] } else { 0.0 }))
}

impl Filter {
    fn matrix(&self) -> Option<[[f32; 4]; 3]> {
        let each = |k: f32, by: f32| {
            std::array::from_fn(|r| {
                std::array::from_fn(|c| {
                    if r == c {
                        k
                    } else if c == 3 {
                        by
                    } else {
                        0.0
                    }
                })
            })
        };
        // How much of each colour makes the brightness.
        const L: [f32; 3] = [0.2126, 0.7152, 0.0722];
        let saturate = |s: f32| {
            std::array::from_fn(|r| std::array::from_fn(|c| if c == 3 { 0.0 } else { L[c] * (1.0 - s) + if r == c { s } else { 0.0 } }))
        };
        Some(match *self {
            Filter::Brightness(k) => each(k, 0.0),
            Filter::Contrast(k) => each(k, 0.5 - 0.5 * k),
            Filter::Invert(k) => each(1.0 - 2.0 * k, k),
            Filter::Grayscale(k) => saturate(1.0 - k),
            Filter::Saturate(k) => saturate(k),
            Filter::Sepia(k) => {
                const S: [[f32; 3]; 3] = [[0.393, 0.769, 0.189], [0.349, 0.686, 0.168], [0.272, 0.534, 0.131]];
                std::array::from_fn(|r| {
                    std::array::from_fn(|c| if c == 3 { 0.0 } else { S[r][c] * k + if r == c { 1.0 - k } else { 0.0 } })
                })
            }
            Filter::HueRotate(a) => {
                let (sin, cos) = a.to_radians().sin_cos();
                const C: [[f32; 3]; 3] = [[0.787, -0.715, -0.072], [-0.213, 0.285, -0.072], [-0.213, -0.715, 0.928]];
                const S: [[f32; 3]; 3] = [[-0.213, -0.715, 0.928], [0.143, 0.140, -0.283], [-0.787, 0.715, 0.072]];
                std::array::from_fn(|r| std::array::from_fn(|c| if c == 3 { 0.0 } else { L[c] + C[r][c] * cos + S[r][c] * sin }))
            }
            Filter::Opacity(_) | Filter::Blur(_) | Filter::Shadow { .. } => return None,
        })
    }

    fn to_css(self, color: &dyn Fn(ColorValue) -> String) -> String {
        use crate::serialize::num;
        match self {
            Filter::Brightness(k) => format!("brightness({})", num(k)),
            Filter::Contrast(k) => format!("contrast({})", num(k)),
            Filter::Grayscale(k) => format!("grayscale({})", num(k)),
            Filter::HueRotate(a) => format!("hue-rotate({}deg)", num(a)),
            Filter::Invert(k) => format!("invert({})", num(k)),
            Filter::Opacity(k) => format!("opacity({})", num(k)),
            Filter::Saturate(k) => format!("saturate({})", num(k)),
            Filter::Sepia(k) => format!("sepia({})", num(k)),
            Filter::Blur(b) => format!("blur({}px)", num(b)),
            Filter::Shadow { x, y, blur, color: c } => {
                format!("drop-shadow({} {}px {}px {}px)", color(c), num(x), num(y), num(blur))
            }
        }
    }
}

pub(crate) fn filter_text(list: Option<&[Filter]>, color: &dyn Fn(ColorValue) -> String) -> String {
    list.map_or("none".into(), |l| l.iter().map(|f| f.to_css(color)).collect::<Vec<_>>().join(" "))
}

/// `filter`: `Some(None)` for `none`.
pub(crate) fn filter(v: &[CV], ctx: &LengthContext) -> Option<Option<Arc<[Filter]>>> {
    if values::keyword(v).as_deref() == Some("none") {
        return Some(None);
    }
    let mut out = Vec::new();
    for c in significant(v) {
        let CV::Function { name, args } = c else { return None };
        // (Those over 1 count as 1 where more makes no sense; without any it is 1.)
        let amount = |most: f32| {
            match values::single(args) {
                None if args.iter().all(CV::is_ws) => Some(1.0),
                Some(CV::Token(Token::Percentage(p))) => Some(p / 100.0),
                _ => values::number(args),
            }
            .filter(|n| *n >= 0.0)
            .map(|n| n.min(most))
        };
        out.push(match name.to_ascii_lowercase().as_str() {
            "brightness" => Filter::Brightness(amount(1e4)?),
            "contrast" => Filter::Contrast(amount(1e4)?),
            "saturate" => Filter::Saturate(amount(1e4)?),
            "grayscale" => Filter::Grayscale(amount(1.0)?),
            "invert" => Filter::Invert(amount(1.0)?),
            "opacity" => Filter::Opacity(amount(1.0)?),
            "sepia" => Filter::Sepia(amount(1.0)?),
            "hue-rotate" => Filter::HueRotate(values::angle(values::single(args)?)?),
            "blur" if args.iter().all(CV::is_ws) => Filter::Blur(0.0),
            "blur" => Filter::Blur(values::length_px(values::single(args)?, ctx).filter(|b| *b >= 0.0)?.min(1000.0)),
            "drop-shadow" => {
                let list = paint::box_shadow(args, ctx)?;
                let [s] = &*list else { return None };
                (!s.inset && s.spread == 0.0).then_some(Filter::Shadow { x: s.x, y: s.y, blur: s.blur, color: s.color })?
            }
            _ => return None,
        });
    }
    out.truncate(MAX_FILTERS);
    (!out.is_empty()).then(|| Some(out.into()))
}

/// How far a circle or ellipse reaches on an axis.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Radius {
    Closest,
    Farthest,
    Of(LP),
}

/// What a `clip-path` leaves.
#[derive(Debug, Clone, PartialEq)]
pub enum Shape {
    /// From each side (top, right, bottom, left), and how round.
    Inset([LP; 4], [LP; 4]),
    Circle(Radius, (LP, LP)),
    Ellipse(Radius, Radius, (LP, LP)),
    /// Its corners. Only the box around them is cut out.
    Polygon(Vec<(LP, LP)>),
}

/// Most corners of a polygon that are read.
const MAX_CORNERS: usize = 1000;

impl Shape {
    /// What is left of a box of this size: x, y, width and height, and the corners.
    pub fn cut(&self, (w, h): (f32, f32)) -> ([f32; 4], [f32; 4]) {
        let radius = |r: Radius, at: f32, side: f32| match r {
            Radius::Closest => at.abs().min((side - at).abs()),
            Radius::Farthest => at.abs().max((side - at).abs()),
            Radius::Of(l) => l.resolve(side).max(0.0),
        };
        let round = |x: f32, y: f32, rx: f32, ry: f32| ([x - rx, y - ry, 2.0 * rx, 2.0 * ry], [rx.min(ry); 4]);
        match self {
            Shape::Inset([t, r, b, l], corners) => {
                let (t, r, b, l) = (t.resolve(h), r.resolve(w), b.resolve(h), l.resolve(w));
                ([l, t, (w - l - r).max(0.0), (h - t - b).max(0.0)], corners.map(|c| c.resolve(w).max(0.0)))
            }
            Shape::Circle(r, at) => {
                let (x, y) = (at.0.resolve(w), at.1.resolve(h));
                let r = match *r {
                    // (Percentages are of the diagonal, more or less.)
                    Radius::Of(l) => l.resolve(((w * w + h * h) / 2.0).sqrt()).max(0.0),
                    Radius::Closest => radius(*r, x, w).min(radius(*r, y, h)),
                    Radius::Farthest => radius(*r, x, w).max(radius(*r, y, h)),
                };
                round(x, y, r, r)
            }
            Shape::Ellipse(rx, ry, at) => {
                let (x, y) = (at.0.resolve(w), at.1.resolve(h));
                round(x, y, radius(*rx, x, w), radius(*ry, y, h))
            }
            Shape::Polygon(corners) => {
                let all = corners.iter().map(|c| (c.0.resolve(w), c.1.resolve(h)));
                let start = [f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY];
                let [x0, y0, x1, y1] = all.fold(start, |b, (x, y)| [b[0].min(x), b[1].min(y), b[2].max(x), b[3].max(y)]);
                ([x0, y0, x1 - x0, y1 - y0], [0.0; 4])
            }
        }
    }

    pub(crate) fn to_css(&self) -> String {
        use crate::serialize::lp;
        let four = |v: &[LP; 4]| {
            let all = v.map(lp);
            if all.iter().all(|x| *x == all[0]) { all[0].clone() } else { all.join(" ") }
        };
        let radius = |r: &Radius| match r {
            Radius::Closest => "closest-side".into(),
            Radius::Farthest => "farthest-side".into(),
            Radius::Of(l) => lp(*l),
        };
        match self {
            Shape::Inset(sides, corners) if corners.iter().all(|c| c.is_zero()) => format!("inset({})", four(sides)),
            Shape::Inset(sides, corners) => format!("inset({} round {})", four(sides), four(corners)),
            Shape::Circle(r, at) => format!("circle({} at {} {})", radius(r), lp(at.0), lp(at.1)),
            Shape::Ellipse(x, y, at) => format!("ellipse({} {} at {} {})", radius(x), radius(y), lp(at.0), lp(at.1)),
            Shape::Polygon(c) => {
                format!("polygon({})", c.iter().map(|c| format!("{} {}", lp(c.0), lp(c.1))).collect::<Vec<_>>().join(", "))
            }
        }
    }
}

fn four<T: Copy>(v: &[T]) -> Option<[T; 4]> {
    Some(match *v {
        [a] => [a; 4],
        [a, b] => [a, b, a, b],
        [a, b, c] => [a, b, c, b],
        [a, b, c, d] => [a, b, c, d],
        _ => return None,
    })
}

/// `clip-path`: `Some(None)` for `none`.
pub(crate) fn clip_path(v: &[CV], ctx: &LengthContext) -> Option<Option<Arc<Shape>>> {
    let word = |c: &CV, w: &str| c.ident().is_some_and(|i| i.eq_ignore_ascii_case(w));
    if values::keyword(v).as_deref() == Some("none") {
        return Some(None);
    }
    // (Which of its boxes it is measured by makes little difference.)
    let is_box = |c: &&CV| c.ident().is_some_and(|i| i.to_ascii_lowercase().ends_with("-box"));
    let parts: Vec<&CV> = significant(v).filter(|c| !is_box(c)).collect();
    let [CV::Function { name, args }] = parts[..] else { return None };
    let half = LP { px: 0.0, percent: 50.0 };
    let args: Vec<&CV> = significant(args).collect();
    let radius = |c: &CV| match c {
        c if word(c, "closest-side") => Some(Radius::Closest),
        c if word(c, "farthest-side") => Some(Radius::Farthest),
        c => values::lp_from(c, ctx).filter(|l| l.px >= 0.0 && l.percent >= 0.0).map(Radius::Of),
    };
    let at = args.iter().position(|c| word(c, "at"));
    let (sizes, at) = match at {
        Some(i) => (&args[..i], paint::position(&args[i + 1..], ctx)?),
        None => (&args[..], (half, half)),
    };
    let lengths = |v: &[&CV]| v.iter().map(|c| values::lp_from(c, ctx)).collect::<Option<Vec<LP>>>();
    let rounded = |v: &[&CV]| -> Option<[LP; 4]> {
        let across = v.split(|c| matches!(c, CV::Token(Token::Delim('/')))).next()?;
        four(&lengths(across)?)
    };
    let round = args.iter().position(|c| word(c, "round"));
    let (sides, corners) = match round {
        Some(i) => (&args[..i], rounded(&args[i + 1..])?),
        None => (&args[..], [LP::ZERO; 4]),
    };
    Some(Some(Arc::new(match name.to_ascii_lowercase().as_str() {
        "inset" => Shape::Inset(four(&lengths(sides)?)?, corners),
        "circle" => Shape::Circle(
            match sizes {
                [] => Radius::Closest,
                [r] => radius(r)?,
                _ => return None,
            },
            at,
        ),
        "ellipse" => match sizes {
            [] => Shape::Ellipse(Radius::Closest, Radius::Closest, at),
            [x, y] => Shape::Ellipse(radius(x)?, radius(y)?, at),
            _ => return None,
        },
        "polygon" => {
            let mut corners = Vec::new();
            for (i, p) in args.split(|c| matches!(c, CV::Token(Token::Comma))).enumerate().take(MAX_CORNERS) {
                match p {
                    [w] if i == 0 && (word(w, "nonzero") || word(w, "evenodd")) => {}
                    [x, y] => corners.push((values::lp_from(x, ctx)?, values::lp_from(y, ctx)?)),
                    _ => return None,
                }
            }
            (!corners.is_empty()).then_some(Shape::Polygon(corners))?
        }
        _ => return None,
    })))
}

/// `clip`: `Some(None)` for `auto`.
pub(crate) fn clip(v: &[CV], ctx: &LengthContext) -> Option<Option<[Option<f32>; 4]>> {
    match values::single(v)? {
        CV::Token(Token::Ident(i)) if i.eq_ignore_ascii_case("auto") => Some(None),
        CV::Function { name, args } if name.eq_ignore_ascii_case("rect") => {
            let sides = significant(args).filter(|c| !matches!(c, CV::Token(Token::Comma)));
            let sides = sides.map(|c| match c.ident() {
                Some(i) => i.eq_ignore_ascii_case("auto").then_some(None),
                None => values::length_px(c, ctx).map(Some),
            });
            Some(Some(sides.collect::<Option<Vec<_>>>()?.try_into().ok()?))
        }
        _ => None,
    }
}

/// `text-shadow`.
pub(crate) fn text_shadow(v: &[CV], ctx: &LengthContext) -> Option<Arc<[Shadow]>> {
    paint::box_shadow(v, ctx).filter(|l| l.iter().all(|s| !s.inset && s.spread == 0.0))
}

impl Look {
    /// It is turned away, and says that it isn't seen then.
    pub fn is_hidden(&self) -> bool {
        self.backface_hidden && self.turned.is_some_and(|m| crate::transform::shows_back(&m))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_values;

    fn ctx() -> LengthContext {
        LengthContext::new(16.0, 16.0, (1000.0, 800.0))
    }

    fn turned(list: &str, c: [f32; 3]) -> [i32; 3] {
        let f = filter(&parse_values(list), &ctx()).unwrap().unwrap();
        let f = Filtered::of(&f, Rgba::BLACK);
        f.matrix.map(|r| ((r[0] * c[0] + r[1] * c[1] + r[2] * c[2] + r[3]) * 100.0).round() as i32)
    }

    #[test]
    fn a_mask_fades_along_its_line() {
        let fade = |v: &str, at, size| {
            let Some(Some(paint::ImageSource::Gradient(g))) = paint::image_source(&parse_values(v), &ctx()) else { panic!("{v}") };
            Fade::of(&g, Rgba::BLACK, at, size)
        };
        let f = fade("linear-gradient(to right, transparent, #000 20px, red, #000 80%, transparent)", (50.0, 10.0), (200.0, 40.0)).unwrap();
        assert_eq!(f.stops, [(0.0, 0.0), (0.1, 1.0), (0.8, 1.0), (1.0, 0.0)]);
        let along = |x: f32, y: f32| ((x * f.line[0] + y * f.line[1] + f.line[2]) * 100.0).round();
        assert_eq!((along(50.0, 10.0), along(150.0, 99.0), along(250.0, 10.0)), (0.0, 50.0, 100.0));
        assert_eq!(fade("linear-gradient(#000, #0000 50%, #000)", (0.0, 0.0), (9.0, 9.0)).unwrap().stops[1], (0.5, 0.0));
        assert_eq!(fade("linear-gradient(#000, red)", (0.0, 0.0), (9.0, 0.0)), None, "there is no line");
        assert_eq!(fade("radial-gradient(#000, red)", (0.0, 0.0), (9.0, 9.0)), None);
    }

    #[test]
    fn filters_change_colours() {
        assert_eq!(turned("brightness(0) invert(1)", [0.3, 0.5, 0.9]), [100; 3], "whatever it was, it is white");
        assert_eq!(turned("grayscale(100%)", [1.0, 1.0, 1.0]), [100; 3]);
        assert_eq!(turned("grayscale()", [0.0, 1.0, 0.0]), [72; 3]);
        assert_eq!(turned("hue-rotate(0deg) saturate(1) contrast(1)", [0.2, 0.4, 0.6]), [20, 40, 60]);
        assert_eq!(filter(&parse_values("none"), &ctx()), Some(None));
        for bad in ["blur(-1px)", "brightness(-1)", "bogus(1)", "blur(1)", ""] {
            assert_eq!(filter(&parse_values(bad), &ctx()), None, "{bad}");
        }
        let shadow = filter(&parse_values("drop-shadow(0 2px 4px red) opacity(.5)"), &ctx()).unwrap().unwrap();
        let f = Filtered::of(&shadow, Rgba::BLACK);
        assert_eq!((f.shadow, f.opacity), (Some((0.0, 2.0, 4.0, Rgba::rgb(0xff0000))), 0.5));
    }

    #[test]
    fn shapes_cut_boxes() {
        let cut = |s: &str| clip_path(&parse_values(s), &ctx()).unwrap().unwrap().cut((200.0, 100.0));
        assert_eq!(cut("inset(10px 20% round 5px)"), ([40.0, 10.0, 120.0, 80.0], [5.0; 4]));
        assert_eq!(cut("circle()"), ([50.0, 0.0, 100.0, 100.0], [50.0; 4]));
        assert_eq!(cut("circle(0 at left top)").0[2..], [0.0, 0.0]);
        assert_eq!(cut("ellipse(50% 50%)").0, [0.0, 0.0, 200.0, 100.0]);
        assert_eq!(cut("polygon(0 0, 50% 0, 0 100%) border-box").0, [0.0, 0.0, 100.0, 100.0]);
        assert_eq!(clip_path(&parse_values("url(#a)"), &ctx()), None);
        assert_eq!(clip(&parse_values("rect(1px, auto, 3px, 0)"), &ctx()), Some(Some([Some(1.0), None, Some(3.0), Some(0.0)])));
        assert_eq!(clip(&parse_values("rect(0 0 0 0)"), &ctx()), Some(Some([Some(0.0); 4])));
    }
}
