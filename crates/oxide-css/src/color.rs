//! Colours past sRGB's own functions: `lab()`, `lch()`, `oklab()`, `oklch()`, `color()` and
//! `color-mix()`; and what depends on the element: `light-dark()`, the system colours of a
//! dark page, and `currentcolor` inside a mix.
//!
//! Everything ends up as 8-bit sRGB: what a screen of that kind can't show is cut off at
//! its nearest value in each channel.

use crate::parser::ComponentValue as CV;
use crate::tokenizer::Token;
use crate::values::{self, ColorValue, Rgba, significant};

/// A colour as linear sRGB, which may be past 0 and 1, and its alpha.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Wide([f64; 3], f64);

type M3 = [[f64; 3]; 3];

fn mul(m: &M3, v: [f64; 3]) -> [f64; 3] {
    m.map(|r| r[0] * v[0] + r[1] * v[1] + r[2] * v[2])
}

// (From CSS Color 4. XYZ is with a D65 white unless it says D50.)
const RGB_TO_XYZ: M3 = [
    [0.41239079926595934, 0.357584339383878, 0.1804807884018343],
    [0.21263900587151027, 0.715168678767756, 0.07219231536073371],
    [0.01933081871559182, 0.11919477979462598, 0.9505321522496607],
];
const XYZ_TO_RGB: M3 = [
    [3.2409699419045226, -1.537383177570094, -0.4986107602930034],
    [-0.9692436362808796, 1.8759675015077202, 0.04155505740717559],
    [0.05563007969699366, -0.20397695888897652, 1.0569715142428786],
];
const P3_TO_XYZ: M3 = [
    [0.4865709486482162, 0.26566769316909306, 0.1982172852343625],
    [0.2289745640697488, 0.6917385218365064, 0.079286914093745],
    [0.0, 0.04511338185890264, 1.043944368900976],
];
const D65_TO_D50: M3 = [
    [1.0479297925449969, 0.022946870601609652, -0.05019226628920524],
    [0.02962780877005599, 0.9904344267538799, -0.017073799063418826],
    [-0.009243040646204504, 0.015055191490298152, 0.7518742814281371],
];
const D50_TO_D65: M3 = [
    [0.955473421488075, -0.02309845494876471, 0.06325924320057072],
    [-0.0283697093338637, 1.0099953980813041, 0.021041441191917323],
    [0.012314014864481998, -0.020507649298898964, 1.330365926242124],
];
const RGB_TO_LMS: M3 = [
    [0.412221469470763, 0.5363325372617349, 0.0514459932675022],
    [0.2119034958178251, 0.6806995506452344, 0.1073969535369406],
    [0.0883024591900564, 0.2817188391361215, 0.6299787016738222],
];
const LMS_TO_RGB: M3 = [
    [4.076741636075957, -3.307711539258062, 0.2309699031821041],
    [-1.2684379732850315, 2.6093413138936, -0.341319394103402],
    [-0.0041960761386754, -0.7034186179359362, 1.7076146940746113],
];
const LMS_TO_OKLAB: M3 = [
    [0.210454268309314, 0.7936177747023054, -0.0040720430116193],
    [1.9779985324311684, -2.42859224204858, 0.450593709617411],
    [0.0259040424655478, 0.7827717124575296, -0.8086757549230774],
];
const OKLAB_TO_LMS: M3 = [
    [1.0, 0.3963377773761749, 0.2158037573099136],
    [1.0, -0.1055613458156586, -0.0638541728258133],
    [1.0, -0.0894841775298119, -1.2914855480194092],
];
const D50: [f64; 3] = [0.9642956764295677, 1.0, 0.8251046025104602];

fn to_linear(c: f64) -> f64 {
    let a = c.abs();
    if a <= 0.04045 { c / 12.92 } else { c.signum() * ((a + 0.055) / 1.055).powf(2.4) }
}

fn to_gamma(c: f64) -> f64 {
    let a = c.abs();
    if a <= 0.0031308 { c * 12.92 } else { c.signum() * (1.055 * a.powf(1.0 / 2.4) - 0.055) }
}

fn hue_of(a: f64, b: f64) -> f64 {
    b.atan2(a).to_degrees().rem_euclid(360.0)
}

/// Where colours are mixed, or numbers mean one.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Space {
    Srgb,
    Linear,
    P3,
    Xyz,
    XyzD50,
    Lab,
    Oklab,
    Lch,
    Oklch,
    Hsl,
    Hwb,
}

impl Space {
    fn parse(name: &str) -> Option<Self> {
        Some(match name.to_ascii_lowercase().as_str() {
            "srgb" => Space::Srgb,
            "srgb-linear" => Space::Linear,
            "display-p3" => Space::P3,
            "xyz" | "xyz-d65" => Space::Xyz,
            "xyz-d50" => Space::XyzD50,
            "lab" => Space::Lab,
            "oklab" => Space::Oklab,
            "lch" => Space::Lch,
            "oklch" => Space::Oklch,
            "hsl" => Space::Hsl,
            "hwb" => Space::Hwb,
            _ => return None,
        })
    }

    /// Which of its three numbers is an angle.
    fn hue(self) -> Option<usize> {
        match self {
            Space::Lch | Space::Oklch => Some(2),
            Space::Hsl | Space::Hwb => Some(0),
            _ => None,
        }
    }

    fn of_rgb(self, c: [f64; 3]) -> [f64; 3] {
        let gamma = || c.map(|v| to_gamma(v).clamp(0.0, 1.0));
        match self {
            Space::Srgb => c.map(to_gamma),
            Space::Linear => c,
            // (Nothing is written in it here: mixing in it is mixing in sRGB.)
            Space::P3 => c.map(to_gamma),
            Space::Xyz => mul(&RGB_TO_XYZ, c),
            Space::XyzD50 => mul(&D65_TO_D50, mul(&RGB_TO_XYZ, c)),
            Space::Lab => {
                let xyz = Space::XyzD50.of_rgb(c);
                let f = [0, 1, 2].map(|i| {
                    let v = xyz[i] / D50[i];
                    if v > 216.0 / 24389.0 { v.cbrt() } else { (24389.0 / 27.0 * v + 16.0) / 116.0 }
                });
                [116.0 * f[1] - 16.0, 500.0 * (f[0] - f[1]), 200.0 * (f[1] - f[2])]
            }
            Space::Oklab => mul(&LMS_TO_OKLAB, mul(&RGB_TO_LMS, c).map(f64::cbrt)),
            Space::Lch | Space::Oklch => {
                let [l, a, b] = if self == Space::Lch { Space::Lab } else { Space::Oklab }.of_rgb(c);
                [l, a.hypot(b), hue_of(a, b)]
            }
            Space::Hsl | Space::Hwb => {
                let [r, g, b] = gamma();
                let (max, min) = (r.max(g).max(b), r.min(g).min(b));
                let d = max - min;
                let h = if d <= 1e-9 {
                    0.0
                } else if max == r {
                    ((g - b) / d).rem_euclid(6.0)
                } else if max == g {
                    (b - r) / d + 2.0
                } else {
                    (r - g) / d + 4.0
                } * 60.0;
                if self == Space::Hwb {
                    return [h, min, 1.0 - max];
                }
                let l = (max + min) / 2.0;
                let s = if d <= 1e-9 { 0.0 } else { d / (1.0 - (2.0 * l - 1.0).abs()).max(1e-9) };
                [h, s, l]
            }
        }
    }

    fn to_rgb(self, c: [f64; 3]) -> [f64; 3] {
        let polar = |c: [f64; 3]| [c[0], c[1] * c[2].to_radians().cos(), c[1] * c[2].to_radians().sin()];
        match self {
            Space::Srgb => c.map(to_linear),
            Space::Linear => c,
            Space::P3 => c.map(to_linear),
            Space::Xyz => mul(&XYZ_TO_RGB, c),
            Space::XyzD50 => mul(&XYZ_TO_RGB, mul(&D50_TO_D65, c)),
            Space::Lab => {
                let y = (c[0] + 16.0) / 116.0;
                let f = [y + c[1] / 500.0, y, y - c[2] / 200.0];
                let v = f.map(|f| if f.powi(3) > 216.0 / 24389.0 { f.powi(3) } else { (116.0 * f - 16.0) * 27.0 / 24389.0 });
                Space::XyzD50.to_rgb([v[0] * D50[0], v[1] * D50[1], v[2] * D50[2]])
            }
            Space::Oklab => mul(&LMS_TO_RGB, mul(&OKLAB_TO_LMS, c).map(|v| v.powi(3))),
            Space::Lch => Space::Lab.to_rgb(polar(c)),
            Space::Oklch => Space::Oklab.to_rgb(polar(c)),
            Space::Hsl => {
                let (h, s, l) = (c[0], c[1].clamp(0.0, 1.0), c[2].clamp(0.0, 1.0));
                let a = s * l.min(1.0 - l);
                [0.0, 8.0, 4.0].map(|n| {
                    let k = (n + h / 30.0).rem_euclid(12.0);
                    to_linear(l - a * (k - 3.0).min(9.0 - k).clamp(-1.0, 1.0))
                })
            }
            Space::Hwb => {
                let (w, b) = (c[1].clamp(0.0, 1.0), c[2].clamp(0.0, 1.0));
                if w + b >= 1.0 {
                    return [to_linear(w / (w + b)); 3];
                }
                Space::Hsl.to_rgb([c[0], 1.0, 0.5]).map(|v| to_linear(to_gamma(v) * (1.0 - w - b) + w))
            }
        }
    }
}

impl Wide {
    fn of(c: Rgba) -> Self {
        Self([c.r, c.g, c.b].map(|v| to_linear(v as f64 / 255.0)), c.a as f64 / 255.0)
    }

    fn rgba(self) -> Rgba {
        // (`as` makes nothing of NaN.)
        let byte = |v: f64| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        let [r, g, b] = self.0.map(|v| byte(to_gamma(v)));
        Rgba { r, g, b, a: byte(self.1) }
    }
}

/// A number, or a percentage of `whole`.
fn part(c: &CV, whole: f64) -> Option<f64> {
    let v = match c {
        CV::Token(Token::Number(n)) => *n as f64,
        CV::Token(Token::Percentage(p)) => *p as f64 / 100.0 * whole,
        CV::Token(Token::Ident(i)) if i.eq_ignore_ascii_case("none") => 0.0,
        // `calc()` of plain numbers.
        CV::Function { .. } => values::number(std::slice::from_ref(c))? as f64,
        _ => return None,
    };
    v.is_finite().then_some(v.clamp(-1e6, 1e6))
}

/// Three numbers and an alpha (`/ a`).
fn numbers<'a>(args: &[&'a CV]) -> Option<([&'a CV; 3], f64)> {
    let alpha = |c: &CV| Some(part(c, 1.0)?.clamp(0.0, 1.0));
    match args {
        [a, b, c] => Some(([a, b, c], 1.0)),
        [a, b, c, CV::Token(Token::Delim('/')), d] => Some(([a, b, c], alpha(d)?)),
        _ => None,
    }
}

fn hue(c: &CV) -> Option<f64> {
    values::hue(c).map(|h| (h as f64).rem_euclid(360.0)).filter(|h| h.is_finite())
}

fn is_own(name: &str) -> bool {
    matches!(name, "color-mix" | "color" | "lab" | "lch" | "oklab" | "oklch")
}

fn wide(c: &CV) -> Option<Wide> {
    if let CV::Function { name, args } = c {
        let args: Vec<&CV> = significant(args).collect();
        let space = match name.as_str() {
            "color-mix" => return mix(&args),
            "color" => {
                let space = Space::parse(args.first()?.ident()?)?;
                if !matches!(space, Space::Srgb | Space::Linear | Space::P3 | Space::Xyz | Space::XyzD50) {
                    return None;
                }
                let (v, a) = numbers(&args[1..])?;
                let v = [part(v[0], 1.0)?, part(v[1], 1.0)?, part(v[2], 1.0)?];
                let rgb = match space {
                    Space::P3 => mul(&XYZ_TO_RGB, mul(&P3_TO_XYZ, v.map(to_linear))),
                    s => s.to_rgb(v),
                };
                return Some(Wide(rgb, a));
            }
            "lab" => Space::Lab,
            "lch" => Space::Lch,
            "oklab" => Space::Oklab,
            "oklch" => Space::Oklch,
            _ => return None,
        };
        let (v, a) = numbers(&args)?;
        // How bright white is, and what 100% of the other two is.
        let (light, most) = match space {
            Space::Lab => (100.0, 125.0),
            Space::Lch => (100.0, 150.0),
            _ => (1.0, 0.4),
        };
        let l = part(v[0], light)?.clamp(0.0, light);
        let v = match space.hue() {
            Some(_) => [l, part(v[1], most)?.max(0.0), hue(v[2])?],
            None => [l, part(v[1], most)?, part(v[2], most)?],
        };
        return Some(Wide(space.to_rgb(v), a));
    }
    None
}

/// `color-mix(in <space> [<how> hue], <colour> [<percentage>], <colour> [<percentage>])`.
fn mix(args: &[&CV]) -> Option<Wide> {
    let mut groups = args.split(|c| matches!(c, CV::Token(Token::Comma)));
    let (first, a, b) = (groups.next()?, groups.next()?, groups.next()?);
    if groups.next().is_some() || !first.first()?.ident()?.eq_ignore_ascii_case("in") {
        return None;
    }
    let space = Space::parse(first.get(1)?.ident()?)?;
    let way = match &first[2..] {
        [] => "shorter".to_owned(),
        [way, h] if space.hue().is_some() && h.ident()?.eq_ignore_ascii_case("hue") => way.ident()?.to_ascii_lowercase(),
        _ => return None,
    };
    let one = |g: &[&CV]| -> Option<(Wide, Option<f64>)> {
        let share = |c: &CV| match c {
            CV::Token(Token::Percentage(p)) if (0.0..=100.0).contains(p) => Some(*p as f64 / 100.0),
            _ => None,
        };
        let colour = |c: &CV| match c {
            // (Asked once: twice at each level would double all the way down.)
            CV::Function { name, .. } if is_own(name) => wide(c),
            _ => Some(match values::color_from(c)? {
                ColorValue::Rgba(c) => Wide::of(c),
                // (The cascade has put the real one there: see `settle`.)
                ColorValue::CurrentColor => Wide::of(Rgba::BLACK),
            }),
        };
        match g {
            [c] => Some((colour(c)?, None)),
            [p, c] | [c, p] if share(p).is_some() && share(c).is_none() => Some((colour(c)?, share(p))),
            _ => None,
        }
    };
    let ((a, pa), (b, pb)) = (one(a)?, one(b)?);
    let (pa, pb) = match (pa, pb) {
        (None, None) => (0.5, 0.5),
        (Some(p), None) => (p, 1.0 - p),
        (None, Some(p)) => (1.0 - p, p),
        (Some(p), Some(q)) => (p, q),
    };
    let sum = pa + pb;
    if sum <= 0.0 {
        return None;
    }
    let (t, less) = (pb / sum, sum.min(1.0));
    let mixed = between(a, b, t, space, &way)?;
    Some(Wide(mixed.0, mixed.1 * less))
}

/// The colour `t` of the way from one to another in a gradient (red, green, blue and alpha,
/// from 0 to 1).
pub fn mixed(a: [f32; 4], b: [f32; 4], t: f32, how: crate::paint::MixIn) -> [f32; 4] {
    use crate::paint::MixIn;
    let way = |long| if long { "longer" } else { "shorter" };
    let (space, way) = match how {
        MixIn::Srgb => (Space::Srgb, ""),
        MixIn::Linear => (Space::Linear, ""),
        MixIn::Oklab => (Space::Oklab, ""),
        MixIn::Oklch { long } => (Space::Oklch, way(long)),
        MixIn::Hsl { long } => (Space::Hsl, way(long)),
    };
    let wide = |[r, g, b, a]: [f32; 4]| Wide([r, g, b].map(|v| to_linear(f64::from(v))), f64::from(a));
    let Some(Wide(rgb, alpha)) = between(wide(a), wide(b), f64::from(t), space, way) else { return a };
    let [r, g, b] = rgb.map(|v| to_gamma(v).clamp(0.0, 1.0) as f32);
    [r, g, b, alpha.clamp(0.0, 1.0) as f32]
}

/// The colour `t` of the way from `a` to `b` in `space`, around its hues `way`.
fn between(a: Wide, b: Wide, t: f64, space: Space, way: &str) -> Option<Wide> {
    let (mut ca, mut cb) = (space.of_rgb(a.0), space.of_rgb(b.0));
    // A colour without a hue takes the other's.
    if let Some(h) = space.hue() {
        let grey = |c: &[f64; 3]| match space {
            Space::Hwb => c[1] + c[2] >= 0.9999,
            Space::Lch => c[1] < 0.02,
            Space::Oklch => c[1] < 4e-4,
            _ => c[1] < 1e-4,
        };
        match (grey(&ca) || a.1 == 0.0, grey(&cb) || b.1 == 0.0) {
            (true, false) => ca[h] = cb[h],
            (false, true) => cb[h] = ca[h],
            _ => {}
        }
        let d = cb[h] - ca[h];
        cb[h] += match way {
            "shorter" if d > 180.0 => -360.0,
            "shorter" if d < -180.0 => 360.0,
            "longer" if (0.0..180.0).contains(&d) => -360.0,
            "longer" if (-180.0..=0.0).contains(&d) => 360.0,
            "increasing" if d < 0.0 => 360.0,
            "decreasing" if d > 0.0 => -360.0,
            "shorter" | "longer" | "increasing" | "decreasing" => 0.0,
            _ => return None,
        };
    }
    // Alpha is multiplied in, except into angles.
    let alpha = a.1 + (b.1 - a.1) * t;
    let mixed: [f64; 3] = std::array::from_fn(|i| {
        if Some(i) == space.hue() {
            return ca[i] + (cb[i] - ca[i]) * t;
        }
        if alpha <= 0.0 { 0.0 } else { (ca[i] * a.1 * (1.0 - t) + cb[i] * b.1 * t) / alpha }
    });
    Some(Wide(space.to_rgb(mixed), alpha))
}

/// A colour function of this module.
pub(crate) fn function(c: &CV) -> Option<Rgba> {
    wide(c).map(Wide::rgba)
}

/// What the system colours are on a dark page.
fn dark(name: &str) -> Option<Rgba> {
    Some(Rgba::rgb(match name.to_ascii_lowercase().as_str() {
        "canvas" => DARK_CANVAS,
        "field" => 0x3b3b3b,
        "canvastext" | "fieldtext" | "buttontext" => 0xffffff,
        "buttonface" => 0x6b6b6b,
        "buttonborder" => 0x858585,
        "linktext" => 0x9e9eff,
        "visitedtext" => 0xd0adf0,
        "graytext" => 0x9a9a9a,
        "highlight" => 0x1c5fb0,
        _ => return None,
    }))
}

/// What is behind a dark page that has no background.
pub const DARK_CANVAS: u32 = 0x121212;

/// Whether [`settle`] would change `v`.
pub(crate) fn unsettled(v: &[CV], is_dark: bool) -> bool {
    v.iter().any(|c| match c {
        CV::Function { name, args } => matches!(name.as_str(), "light-dark" | "color-mix") || unsettled(args, is_dark),
        CV::Block { contents, .. } => unsettled(contents, is_dark),
        CV::Token(Token::Ident(i)) => is_dark && dark(i).is_some(),
        _ => false,
    })
}

/// Puts in what colours are for one element: the side of `light-dark()` it is on, the
/// system colours of a dark page, and `current` for `currentcolor` in a mix.
pub(crate) fn settle(v: &[CV], is_dark: bool, current: Rgba) -> Vec<CV> {
    fn run(v: &[CV], is_dark: bool, current: Rgba, in_mix: bool, out: &mut Vec<CV>) {
        let hash = |c: Rgba| CV::Token(Token::Hash(format!("{:02x}{:02x}{:02x}{:02x}", c.r, c.g, c.b, c.a), false));
        for c in v {
            match c {
                CV::Function { name, args } if name == "light-dark" => {
                    let mut sides = args.split(|c| matches!(c, CV::Token(Token::Comma)));
                    let (light, dark) = (sides.next(), sides.next());
                    match (light, dark, sides.next()) {
                        (Some(l), Some(d), None) => run(if is_dark { d } else { l }, is_dark, current, in_mix, out),
                        _ => out.push(c.clone()),
                    }
                }
                CV::Function { name, args } => {
                    let mut inner = Vec::with_capacity(args.len());
                    run(args, is_dark, current, in_mix || name == "color-mix", &mut inner);
                    out.push(CV::Function { name: name.clone(), args: inner });
                }
                CV::Token(Token::Ident(i)) if in_mix && i.eq_ignore_ascii_case("currentcolor") => out.push(hash(current)),
                CV::Token(Token::Ident(i)) if is_dark && dark(i).is_some() => out.extend(dark(i).map(hash)),
                c => out.push(c.clone()),
            }
        }
    }
    let mut out = Vec::with_capacity(v.len());
    run(v, is_dark, current, false, &mut out);
    out
}

/// `color-scheme`: which of the two a page (or a part of one) is made for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ColorScheme {
    pub light: bool,
    pub dark: bool,
    pub only: bool,
}

impl ColorScheme {
    /// Whether it is dark for someone who wants that, or doesn't.
    pub fn is_dark(self, wanted: bool) -> bool {
        self.dark && (wanted || !self.light)
    }

    /// `normal`, or names of schemes, of which others than the two mean nothing.
    pub fn parse(v: &[CV]) -> Option<Self> {
        let mut out = Self::default();
        let mut normal = false;
        let mut any = false;
        for c in significant(v) {
            match c.ident()?.to_ascii_lowercase().as_str() {
                "normal" => normal = true,
                "light" => out.light = true,
                "dark" => out.dark = true,
                "only" => out.only = true,
                _ => {}
            }
            any = true;
        }
        (any && (!normal || (out == Self::default() && significant(v).count() == 1))).then_some(out)
    }

    pub fn to_css(self) -> String {
        let words = [(self.light, "light"), (self.dark, "dark"), (self.only, "only")];
        let s = words.iter().filter(|w| w.0).map(|w| w.1).collect::<Vec<_>>().join(" ");
        if s.is_empty() { "normal".into() } else { s }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_values;

    fn c(s: &str) -> Option<(u8, u8, u8, u8)> {
        match values::color(&parse_values(s))? {
            ColorValue::Rgba(c) => Some((c.r, c.g, c.b, c.a)),
            ColorValue::CurrentColor => None,
        }
    }

    fn near(s: &str, want: (u8, u8, u8, u8)) {
        let got = c(s).unwrap_or_else(|| panic!("{s} isn't a colour"));
        let d = |a: u8, b: u8| a.abs_diff(b) <= 1;
        assert!(d(got.0, want.0) && d(got.1, want.1) && d(got.2, want.2) && d(got.3, want.3), "{s}: {got:?}, not {want:?}");
    }

    #[test]
    fn colours_are_the_ones_the_specification_gives() {
        // (Examples of CSS Color 4 and its web platform tests.)
        near("oklch(0.627966 0.257704 29.2346)", (255, 0, 0, 255));
        near("oklab(0.519752 -0.140302 0.107676)", (0, 128, 0, 255));
        near("oklch(51.975% 0.17686 142.495)", (0, 128, 0, 255));
        near("lab(46.2775% -47.5621 48.5837)", (0, 128, 0, 255));
        near("lch(46.2775% 67.9892 134.3912)", (0, 128, 0, 255));
        near("lab(100% 0 0 / 50%)", (255, 255, 255, 128));
        near("color(srgb 1 0.5 0)", (255, 128, 0, 255));
        near("color(srgb-linear 0 0.21586 0)", (0, 128, 0, 255));
        near("color(display-p3 0.21604 0.49418 0.13151)", (0, 128, 0, 255));
        near("color(xyz 0.07719 0.15438 0.02573)", (0, 128, 0, 255));
        near("oklch(none none none)", (0, 0, 0, 255));
        near("oklch(0.5 0.1 0.5turn / .25)", (0, 118, 101, 64));
        for bad in ["oklch(1 2)", "oklch(red 0 0)", "lab(1, 2, 3)", "color(srgb 1 1)", "color(nowhere 1 1 1)", "oklab(1 1 1 / red)"] {
            assert_eq!(c(bad), None, "{bad}");
        }
    }

    #[test]
    fn colours_mix() {
        near("color-mix(in srgb, red, blue)", (128, 0, 128, 255));
        near("color-mix(in srgb, white 25%, black)", (64, 64, 64, 255));
        near("color-mix(in srgb, white, black 25%)", (191, 191, 191, 255));
        near("color-mix(in srgb, red 50%, transparent)", (255, 0, 0, 128));
        near("color-mix(in srgb, red 20%, blue 20%)", (128, 0, 128, 102));
        near("color-mix(in oklab, white, black)", (99, 99, 99, 255));
        near("color-mix(in hsl, hsl(120deg 10% 20%), hsl(30deg 30% 40%))", (84, 92, 61, 255));
        near("color-mix(in hsl longer hue, hsl(40deg 50% 50%), hsl(330deg 50% 50%))", (64, 181, 191, 255));
        near("color-mix(in lch, white, blue 0%)", (255, 255, 255, 255));
        for bad in
            ["color-mix(red, blue)", "color-mix(in srgb, red)", "color-mix(in srgb, red 0%, blue 0%)", "color-mix(in srgb, red -5%, blue)"]
        {
            assert_eq!(c(bad), None, "{bad}");
        }
    }

    #[test]
    fn absurd_colours_end() {
        for s in [
            "oklch(1e38 1e38 1e38)",
            "lab(-1e38 1e38 -1e38)",
            "color(xyz 1e38 -1e38 1e38)",
            "color-mix(in lch, oklch(1 1e30 7), lab(1 -1e30 9))",
        ] {
            assert!(c(s).is_some(), "{s}");
        }
        let (mut deep, mut wide) = ("red".to_owned(), "red".to_owned());
        for i in 0..100 {
            deep = format!("color-mix(in oklch, {deep}, blue)");
            if i < 14 {
                wide = format!("color-mix(in oklab, {wide}, {wide})");
            }
        }
        let t = std::time::Instant::now();
        assert!(c(&deep).is_some());
        assert!(c(&wide).is_some());
        let v = parse_values(&format!("light-dark({deep}, {deep})"));
        assert!(unsettled(&v, false));
        settle(&v, true, Rgba::BLACK);
        assert!(t.elapsed().as_secs() < 5, "{:?}", t.elapsed());
        // Deeper than anything may be.
        c(&format!("{}red{}", "color-mix(in srgb, blue, ".repeat(5000), ")".repeat(5000)));
    }

    #[test]
    fn an_element_settles_its_colours() {
        let s = |v: &str, dark| crate::parser::to_css(&settle(&parse_values(v), dark, Rgba::rgb(0x112233))).trim().to_owned();
        assert_eq!(s("light-dark(red, light-dark(blue, green))", true), "green");
        assert_eq!(s("light-dark(red, light-dark(blue, green))", false), "red");
        assert_eq!(s("color-mix(in srgb, currentcolor, red)", false), "color-mix(in srgb, #112233ff, red)");
        assert_eq!(s("currentcolor", false), "currentcolor");
        assert_eq!(s("Canvas", true), "#121212ff");
        assert!(!unsettled(&parse_values("canvas"), false));
        let p = |v: &str| ColorScheme::parse(&parse_values(v)).map(|c| (c.is_dark(true), c.is_dark(false)));
        assert_eq!(p("normal"), Some((false, false)));
        assert_eq!(p("light dark"), Some((true, false)));
        assert_eq!(p("dark light sepia"), Some((true, false)));
        assert_eq!(p("only dark"), Some((true, true)));
        assert_eq!(p("normal dark"), None);
        assert_eq!(p("1"), None);
    }
}
