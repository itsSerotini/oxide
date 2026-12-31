//! Value parsing straight to computed values: lengths (with `calc()`, `min()`, `max()`,
//! `clamp()`), colours, numbers.

use serde::{Deserialize, Serialize};

use crate::parser::ComponentValue as CV;
use crate::tokenizer::Token;

/// 8-bit sRGB with alpha.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash, Serialize, Deserialize)]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Rgba {
    pub const TRANSPARENT: Rgba = Rgba { r: 0, g: 0, b: 0, a: 0 };
    pub const BLACK: Rgba = Rgba { r: 0, g: 0, b: 0, a: 255 };
    pub const WHITE: Rgba = Rgba { r: 255, g: 255, b: 255, a: 255 };

    pub const fn rgb(hex: u32) -> Self {
        Rgba { r: (hex >> 16) as u8, g: (hex >> 8) as u8, b: hex as u8, a: 255 }
    }

    pub fn to_hex(self) -> String {
        if self.a == 255 {
            format!("#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
        } else {
            format!("rgba({}, {}, {}, {:.2})", self.r, self.g, self.b, self.a as f32 / 255.0)
        }
    }
}

/// A computed `<length-percentage>`: `px + percent% of the reference`, resolved in layout.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct LengthPercentage {
    pub px: f32,
    pub percent: f32,
}

/// The longest length there is, in px (as in Chrome): sums and products of lengths in
/// layout stay finite.
pub const MAX_LENGTH: f32 = 33_554_428.0;

/// `v` as a length that layout can count with.
#[inline]
pub fn clamp_length(v: f32) -> f32 {
    if v.is_nan() { 0.0 } else { v.clamp(-MAX_LENGTH, MAX_LENGTH) }
}

/// The largest number a style can have: a few of them multiply without overflow.
const MAX_NUMBER: f32 = 1e12;

pub(crate) fn clamp_number(v: f32) -> f32 {
    if v.is_nan() { 0.0 } else { v.clamp(-MAX_NUMBER, MAX_NUMBER) }
}

impl LengthPercentage {
    pub const ZERO: Self = Self { px: 0.0, percent: 0.0 };

    pub const fn px(px: f32) -> Self {
        Self { px, percent: 0.0 }
    }

    #[inline]
    pub fn resolve(self, reference: f32) -> f32 {
        clamp_length(self.px + self.percent * reference / 100.0)
    }

    pub fn is_zero(self) -> bool {
        self.px == 0.0 && self.percent == 0.0
    }
}

impl std::fmt::Display for LengthPercentage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match (self.px != 0.0, self.percent != 0.0) {
            (_, false) => write!(f, "{}px", self.px),
            (false, true) => write!(f, "{}%", self.percent),
            (true, true) => write!(f, "calc({}% + {}px)", self.percent, self.px),
        }
    }
}

/// `min-content`, `max-content` and `fit-content`: a size found from what is in the box. And
/// `stretch`, which many pages write `-webkit-fill-available`: all the room there is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ContentSize {
    Min,
    Max,
    Fit,
    Fill,
}

/// `auto | <length-percentage>`, and for `width` and `height` the content sizes.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub enum LengthPercentageAuto {
    #[default]
    Auto,
    Lp(LengthPercentage),
    Content(ContentSize),
}

impl LengthPercentageAuto {
    pub const ZERO: Self = Self::Lp(LengthPercentage::ZERO);

    #[inline]
    pub fn is_auto(self) -> bool {
        matches!(self, Self::Auto)
    }

    #[inline]
    pub fn lp(self) -> Option<LengthPercentage> {
        match self {
            Self::Auto | Self::Content(_) => None,
            Self::Lp(l) => Some(l),
        }
    }
}

impl std::fmt::Display for LengthPercentageAuto {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Content(ContentSize::Min) => f.write_str("min-content"),
            Self::Content(ContentSize::Max) => f.write_str("max-content"),
            Self::Content(ContentSize::Fit) => f.write_str("fit-content"),
            Self::Content(ContentSize::Fill) => f.write_str("stretch"),
            Self::Auto => f.write_str("auto"),
            Self::Lp(l) => l.fmt(f),
        }
    }
}

/// What relative units resolve against.
#[derive(Debug, Clone, Copy)]
pub struct LengthContext {
    pub font_size: f32,
    pub root_font_size: f32,
    pub viewport_width: f32,
    pub viewport_height: f32,
    /// Of the nearest containers that have one, for `cqw` and `cqh`.
    pub container_width: f32,
    pub container_height: f32,
    /// `zoom`: how much longer all but `em` is. (The font size has it already.)
    pub zoom: f32,
    /// How wide a "0" is, of an `em`. Layout, which knows the fonts, does widths over.
    pub ch: f32,
}

impl LengthContext {
    /// Outside of any container.
    pub fn new(font_size: f32, root_font_size: f32, viewport: (f32, f32)) -> Self {
        LengthContext {
            font_size,
            root_font_size,
            viewport_width: viewport.0,
            viewport_height: viewport.1,
            container_width: viewport.0,
            container_height: viewport.1,
            zoom: 1.0,
            ch: 0.5,
        }
    }
}

/// Significant component values (whitespace stripped).
pub fn significant(v: &[CV]) -> impl Iterator<Item = &CV> {
    v.iter().filter(|c| !c.is_ws())
}

pub fn single(v: &[CV]) -> Option<&CV> {
    let mut it = significant(v);
    let first = it.next()?;
    it.next().is_none().then_some(first)
}

pub fn keyword(v: &[CV]) -> Option<String> {
    single(v)?.ident().map(str::to_ascii_lowercase)
}

pub fn number(v: &[CV]) -> Option<f32> {
    match single(v)? {
        CV::Token(Token::Number(n)) => Some(*n),
        CV::Function { name, args } => math_number(name, args, None),
        _ => None,
    }
}

fn unit_to_px(n: f32, unit: &str, ctx: Option<&LengthContext>) -> Option<f32> {
    let n = match ctx {
        Some(c) if c.zoom != 1.0 && !matches!(unit, "em" | "ex" | "ch" | "cap" | "lh") => n * c.zoom,
        _ => n,
    };
    Some(clamp_length(match unit {
        "px" => n,
        "pt" => n * 96.0 / 72.0,
        "pc" => n * 16.0,
        "in" => n * 96.0,
        "cm" => n * 96.0 / 2.54,
        "mm" => n * 96.0 / 25.4,
        "q" => n * 96.0 / 101.6,
        _ => {
            let c = ctx?;
            match unit {
                "em" => n * c.font_size,
                "rem" => n * c.root_font_size,
                "ex" => n * c.font_size * 0.5,
                "ch" => n * c.font_size * c.ch,
                "cap" => n * c.font_size * 0.7,
                "lh" => n * c.font_size * 1.2,
                "cqw" | "cqi" => n * c.container_width / 100.0,
                "cqh" | "cqb" => n * c.container_height / 100.0,
                "cqmin" => n * c.container_width.min(c.container_height) / 100.0,
                "cqmax" => n * c.container_width.max(c.container_height) / 100.0,
                "vw" | "svw" | "lvw" | "dvw" | "vi" | "svi" | "lvi" | "dvi" => n * c.viewport_width / 100.0,
                "vh" | "svh" | "lvh" | "dvh" | "vb" | "svb" | "lvb" | "dvb" => n * c.viewport_height / 100.0,
                "vmin" | "svmin" | "lvmin" | "dvmin" => n * c.viewport_width.min(c.viewport_height) / 100.0,
                "vmax" | "svmax" | "lvmax" | "dvmax" => n * c.viewport_width.max(c.viewport_height) / 100.0,
                _ => return None,
            }
        }
    }))
}

/// A linear combination produced by `calc()` and friends.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Calc {
    px: f32,
    percent: f32,
    number: f32,
    has_length: bool,
    /// It is an angle: `px` is in degrees.
    angle: bool,
}

/// How many degrees one of `unit` is.
fn degrees(unit: &str) -> Option<f32> {
    Some(match unit.to_ascii_lowercase().as_str() {
        "deg" => 1.0,
        "rad" => 1f32.to_degrees(),
        "turn" => 360.0,
        "grad" => 0.9,
        _ => return None,
    })
}

/// `<angle>`, or 0, in degrees.
pub fn angle(c: &CV) -> Option<f32> {
    match c {
        CV::Token(Token::Dimension(n, u)) => Some(n * degrees(u)?),
        CV::Token(Token::Number(n)) if *n == 0.0 => Some(0.0),
        CV::Function { name, args } => math_fn(&name.to_ascii_lowercase(), args, None).filter(|c| c.angle).map(|c| c.px),
        _ => None,
    }
}

/// What `calc()` and the like come to, if that is a number.
pub fn math_number(name: &str, args: &[CV], ctx: Option<&LengthContext>) -> Option<f32> {
    math_fn(&name.to_ascii_lowercase(), args, ctx).filter(|c| c.is_number()).map(|c| c.number)
}

impl Calc {
    fn num(n: f32) -> Self {
        Calc { number: n, ..Default::default() }
    }

    /// How long, how far turned or how much.
    fn value(self) -> f32 {
        if self.has_length { self.px } else { self.number }
    }

    /// `v` of the same kind.
    fn with(self, v: f32) -> Self {
        if self.has_length { Calc { px: v, has_length: true, angle: self.angle, ..Default::default() } } else { Calc::num(v) }
    }

    fn is_number(self) -> bool {
        !self.has_length && self.px == 0.0 && self.percent == 0.0
    }

    fn add(self, o: Calc, sign: f32) -> Calc {
        Calc {
            px: clamp_length(self.px + sign * o.px),
            percent: clamp_number(self.percent + sign * o.percent),
            number: clamp_number(self.number + sign * o.number),
            has_length: self.has_length || o.has_length,
            angle: self.angle || o.angle,
        }
    }

    fn scale(self, k: f32) -> Calc {
        Calc {
            px: clamp_length(self.px * k),
            percent: clamp_number(self.percent * k),
            number: clamp_number(self.number * k),
            has_length: self.has_length,
            angle: self.angle,
        }
    }
}

fn calc_term(v: &CV, ctx: Option<&LengthContext>) -> Option<Calc> {
    Some(match v {
        CV::Token(Token::Number(n)) => Calc::num(*n),
        CV::Token(Token::Percentage(p)) => Calc { percent: *p, has_length: true, ..Default::default() },
        CV::Token(Token::Dimension(n, u)) => match degrees(u) {
            Some(d) => Calc { px: n * d, has_length: true, angle: true, ..Default::default() },
            None => Calc { px: unit_to_px(*n, u, ctx)?, has_length: true, ..Default::default() },
        },
        CV::Block { open: '(', contents } => calc(contents, ctx)?,
        CV::Function { name, args } => math_fn(name, args, ctx)?,
        CV::Token(Token::Ident(i)) => match i.to_ascii_lowercase().as_str() {
            "pi" => Calc::num(std::f32::consts::PI),
            "e" => Calc::num(std::f32::consts::E),
            _ => return None,
        },
        _ => return None,
    })
}

/// Something whose value is known before layout.
fn one(c: Calc) -> Option<Calc> {
    (c.percent == 0.0).then_some(c)
}

fn math_fn(name: &str, args: &[CV], ctx: Option<&LengthContext>) -> Option<Calc> {
    let parts = || args.split(|c| matches!(c, CV::Token(Token::Comma))).map(|p| calc(p, ctx));
    match name {
        "calc" | "-webkit-calc" => calc(args, ctx),
        "min" | "max" => {
            let vals: Option<Vec<Calc>> = parts().collect();
            let vals = vals?;
            // Percentages can't be compared before layout; take the first argument then.
            if vals.iter().any(|v| v.percent != 0.0) {
                return vals.first().copied();
            }
            let key = |c: &Calc| if c.has_length { c.px } else { c.number };

            if name == "min" {
                vals.iter().copied().min_by(|a, b| key(a).total_cmp(&key(b)))
            } else {
                vals.iter().copied().max_by(|a, b| key(a).total_cmp(&key(b)))
            }
        }
        "clamp" => {
            let vals: Option<Vec<Calc>> = parts().collect();
            let [lo, val, hi] = <[Calc; 3]>::try_from(vals?).ok()?;
            if [lo, val, hi].iter().any(|v| v.percent != 0.0) {
                return Some(val);
            }
            let key = |c: Calc| if c.has_length { c.px } else { c.number };
            let v = key(val).min(key(hi)).max(key(lo));
            Some(val.with(v))
        }
        "abs" | "sign" | "sqrt" | "exp" | "sin" | "cos" | "tan" | "asin" | "acos" | "atan" => {
            let c = one(calc(args, ctx)?)?;
            let (x, angle) = (c.value(), Calc { has_length: true, angle: true, ..Default::default() });
            // Angles are kept in degrees; a number is one in radians.
            let turn = if c.angle { x.to_radians() } else { x };
            Some(match name {
                "abs" => c.with(x.abs()),
                "sign" => Calc::num(if x == 0.0 { 0.0 } else { x.signum() }),
                _ if c.has_length && !c.angle => return None,
                "sin" => Calc::num(turn.sin()),
                "cos" => Calc::num(turn.cos()),
                "tan" => Calc::num(turn.tan()),
                _ if c.angle => return None,
                "sqrt" => Calc::num(x.sqrt()),
                "exp" => Calc::num(x.exp()),
                "asin" => angle.with(x.asin().to_degrees()),
                "acos" => angle.with(x.acos().to_degrees()),
                _ => angle.with(x.atan().to_degrees()),
            })
            .filter(|c| c.value().is_finite())
        }
        "pow" | "atan2" | "mod" | "rem" | "hypot" | "log" => {
            let vals = parts().map(|c| c.and_then(one)).collect::<Option<Vec<Calc>>>()?;
            let first = *vals.first()?;
            if vals.iter().any(|v| (v.has_length, v.angle) != (first.has_length, first.angle)) {
                return None;
            }
            let v: Vec<f32> = vals.iter().map(|v| v.value()).collect();
            Some(match (name, &v[..]) {
                ("pow", [a, b]) if !first.has_length => Calc::num(a.powf(*b)),
                ("log", [a]) if !first.has_length => Calc::num(a.ln()),
                ("log", [a, b]) if !first.has_length => Calc::num(a.log(*b)),
                ("atan2", [a, b]) => Calc { px: a.atan2(*b).to_degrees(), has_length: true, angle: true, ..Default::default() },
                ("mod", [a, b]) => first.with(a - b * (a / b).floor()),
                ("rem", [a, b]) => first.with(a % b),
                ("hypot", v) => first.with(v.iter().map(|x| x * x).sum::<f32>().sqrt()),
                _ => return None,
            })
            .filter(|c| c.value().is_finite())
        }
        "round" => {
            let mut args = args;
            let way = args.iter().position(|c| matches!(c, CV::Token(Token::Comma))).and_then(|i| {
                let way = keyword(&args[..i]).filter(|w| matches!(&**w, "nearest" | "up" | "down" | "to-zero"))?;
                args = &args[i + 1..];
                Some(way)
            });
            let vals =
                args.split(|c| matches!(c, CV::Token(Token::Comma))).map(|p| calc(p, ctx).and_then(one)).collect::<Option<Vec<Calc>>>()?;
            let (a, step) = match vals[..] {
                [a] if a.is_number() => (a, 1.0),
                [a, b] if (a.has_length, a.angle) == (b.has_length, b.angle) => (a, b.value()),
                _ => return None,
            };
            let n = a.value() / step;
            let n = match way.as_deref() {
                Some("up") => n.ceil(),
                Some("down") => n.floor(),
                Some("to-zero") => n.trunc(),
                _ => (n + 0.5).floor(),
            };
            Some(a.with(n * step)).filter(|c| c.value().is_finite())
        }
        _ => None,
    }
}

/// Evaluates a `calc()` sum: terms joined by `+ - * /` with normal precedence.
fn calc(v: &[CV], ctx: Option<&LengthContext>) -> Option<Calc> {
    let items: Vec<&CV> = v.iter().collect();
    // Split into additive terms on whitespace-surrounded + and -.
    let mut sum = Calc::default();
    let mut sign = 1.0;
    let mut product: Option<Calc> = None;
    let mut pending_op: Option<char> = None;
    let mut i = 0;
    while i < items.len() {
        let it = items[i];
        match it {
            CV::Token(Token::Whitespace) => {}
            CV::Token(Token::Delim(c @ ('+' | '-'))) => {
                sum = sum.add(product.take()?, sign);
                sign = if *c == '-' { -1.0 } else { 1.0 };
            }
            CV::Token(Token::Delim(c @ ('*' | '/'))) => pending_op = Some(*c),
            _ => {
                let mut term = calc_term(it, ctx)?;
                // A signed number like `-5px` right after a term (no spaces) is invalid
                // in calc, but tokens like `+5px` with a space before are handled above.
                product = Some(match (product, pending_op.take()) {
                    (None, _) => term,
                    (Some(p), Some('*')) => {
                        if p.is_number() {
                            term.scale(p.number)
                        } else if term.is_number() {
                            p.scale(term.number)
                        } else {
                            return None;
                        }
                    }
                    (Some(p), Some('/')) => {
                        if !term.is_number() || term.number == 0.0 {
                            return None;
                        }
                        term = p.scale(1.0 / term.number);
                        term
                    }
                    (Some(_), _) => return None,
                });
            }
        }
        i += 1;
    }
    Some(sum.add(product?, sign))
}

/// What `calc()` and the like come to, in px or as a number (no percentages).
pub fn math(name: &str, args: &[CV], ctx: &LengthContext) -> Option<f32> {
    let c = math_fn(name, args, Some(ctx)).filter(|c| c.percent == 0.0 && !c.angle)?;
    Some(if c.is_number() { c.number } else { c.px })
}

/// `<length-percentage>`, including unitless 0 and math functions.
pub fn length_percentage(v: &[CV], ctx: &LengthContext) -> Option<LengthPercentage> {
    lp_from(single(v)?, ctx)
}

pub fn lp_from(c: &CV, ctx: &LengthContext) -> Option<LengthPercentage> {
    match c {
        CV::Token(Token::Number(n)) if *n == 0.0 => Some(LengthPercentage::ZERO),
        CV::Token(Token::Percentage(p)) => Some(LengthPercentage { px: 0.0, percent: *p }),
        CV::Token(Token::Dimension(n, u)) => Some(LengthPercentage::px(unit_to_px(*n, u, Some(ctx))?)),
        CV::Function { name, args } => {
            let c = math_fn(name, args, Some(ctx))?;
            if c.angle || c.is_number() && c.number != 0.0 {
                return None;
            }
            Some(LengthPercentage { px: c.px, percent: c.percent })
        }
        _ => None,
    }
}

pub fn length_percentage_auto(v: &[CV], ctx: &LengthContext) -> Option<LengthPercentageAuto> {
    if keyword(v).as_deref() == Some("auto") {
        return Some(LengthPercentageAuto::Auto);
    }
    length_percentage(v, ctx).map(LengthPercentageAuto::Lp)
}

pub fn lpa_from(c: &CV, ctx: &LengthContext) -> Option<LengthPercentageAuto> {
    if c.ident().is_some_and(|i| i.eq_ignore_ascii_case("auto")) {
        return Some(LengthPercentageAuto::Auto);
    }
    lp_from(c, ctx).map(LengthPercentageAuto::Lp)
}

/// An absolute length in px (percentages rejected).
pub fn length_px(c: &CV, ctx: &LengthContext) -> Option<f32> {
    let lp = lp_from(c, ctx)?;
    (lp.percent == 0.0).then_some(lp.px)
}

// ---------------------------------------------------------------------------------------
// Colours

/// A parsed colour, before `currentcolor` is resolved.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum ColorValue {
    Rgba(Rgba),
    CurrentColor,
}

pub fn color(v: &[CV]) -> Option<ColorValue> {
    color_from(single(v)?)
}

pub fn color_from(c: &CV) -> Option<ColorValue> {
    match c {
        CV::Token(Token::Hash(h, _)) => hex(h).map(ColorValue::Rgba),
        CV::Token(Token::Ident(name)) => {
            let n = name.to_ascii_lowercase();
            match n.as_str() {
                "currentcolor" => Some(ColorValue::CurrentColor),
                "transparent" => Some(ColorValue::Rgba(Rgba::TRANSPARENT)),
                // System colours, light-scheme values.
                "canvas" | "field" => Some(ColorValue::Rgba(Rgba::WHITE)),
                "canvastext" | "fieldtext" | "buttontext" | "marktext" | "selecteditemtext" => Some(ColorValue::Rgba(Rgba::BLACK)),
                "linktext" => Some(ColorValue::Rgba(Rgba::rgb(0x0000ee))),
                "visitedtext" => Some(ColorValue::Rgba(Rgba::rgb(0x551a8b))),
                "graytext" => Some(ColorValue::Rgba(Rgba::rgb(0x808080))),
                "buttonface" => Some(ColorValue::Rgba(Rgba::rgb(0xefefef))),
                "buttonborder" => Some(ColorValue::Rgba(Rgba::rgb(0x767676))),
                "mark" => Some(ColorValue::Rgba(Rgba::rgb(0xffff00))),
                "highlighttext" => Some(ColorValue::Rgba(Rgba::WHITE)),
                "activetext" => Some(ColorValue::Rgba(Rgba::rgb(0xff0000))),
                "-webkit-link" => Some(ColorValue::Rgba(Rgba::rgb(0x0000ee))),
                "-webkit-focus-ring-color" | "accentcolor" | "selecteditem" => Some(ColorValue::Rgba(Rgba::rgb(0xd96b43))),
                "highlight" => Some(ColorValue::Rgba(Rgba::rgb(0x3390ff))),
                _ => named(&n).map(|h| ColorValue::Rgba(Rgba::rgb(h))),
            }
        }
        CV::Function { name, args } => match name.as_str() {
            "rgb" | "rgba" => rgb_fn(args).map(ColorValue::Rgba),
            "hsl" | "hsla" => hsl_fn(args).map(ColorValue::Rgba),
            "hwb" => hwb_fn(args).map(ColorValue::Rgba),
            // Which side it is depends on the element: the cascade puts that one in
            // (`crate::color::settle`), and this is for what isn't one's.
            "light-dark" => {
                let mut sides = args.split(|c| matches!(c, CV::Token(Token::Comma)));
                let (first, second) = (color(sides.next()?)?, color(sides.next()?));
                (second.is_some() && sides.next().is_none()).then_some(first)
            }
            _ => crate::color::function(c).map(ColorValue::Rgba),
        },
        _ => None,
    }
}

fn hex(h: &str) -> Option<Rgba> {
    let d = |i: usize| u8::from_str_radix(&h[i..i + 1], 16).ok().map(|v| v * 17);
    let dd = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).ok();
    if !h.is_ascii() {
        return None;
    }
    Some(match h.len() {
        3 => Rgba { r: d(0)?, g: d(1)?, b: d(2)?, a: 255 },
        4 => Rgba { r: d(0)?, g: d(1)?, b: d(2)?, a: d(3)? },
        6 => Rgba { r: dd(0)?, g: dd(2)?, b: dd(4)?, a: 255 },
        8 => Rgba { r: dd(0)?, g: dd(2)?, b: dd(4)?, a: dd(6)? },
        _ => return None,
    })
}

/// Splits colour-function arguments: either comma-separated (legacy) or space-separated
/// with an optional `/ alpha`.
fn color_args(args: &[CV]) -> Option<(Vec<&CV>, Option<&CV>)> {
    let sig: Vec<&CV> = significant(args).collect();
    if sig.iter().any(|c| matches!(c, CV::Token(Token::Comma))) {
        let vals: Vec<&CV> = sig.iter().copied().filter(|c| !matches!(c, CV::Token(Token::Comma))).collect();
        return match vals.len() {
            3 => Some((vals, None)),
            4 => Some((vals[..3].to_vec(), Some(vals[3]))),
            _ => None,
        };
    }
    match sig.iter().position(|c| matches!(c, CV::Token(Token::Delim('/')))) {
        Some(p) if sig.len() == p + 2 && p == 3 => Some((sig[..3].to_vec(), Some(sig[p + 1]))),
        None if sig.len() == 3 => Some((sig, None)),
        _ => None,
    }
}

fn alpha(c: Option<&CV>) -> Option<u8> {
    let a = match c {
        None => 1.0,
        Some(CV::Token(Token::Number(n))) => *n,
        Some(CV::Token(Token::Percentage(p))) => p / 100.0,
        Some(CV::Token(Token::Ident(i))) if i.eq_ignore_ascii_case("none") => 0.0,
        _ => return None,
    };
    Some((a.clamp(0.0, 1.0) * 255.0).round() as u8)
}

fn channel(c: &CV) -> Option<u8> {
    let v = match c {
        CV::Token(Token::Number(n)) => *n,
        CV::Token(Token::Percentage(p)) => p * 2.55,
        CV::Token(Token::Ident(i)) if i.eq_ignore_ascii_case("none") => 0.0,
        _ => return None,
    };
    Some(v.clamp(0.0, 255.0).round() as u8)
}

fn rgb_fn(args: &[CV]) -> Option<Rgba> {
    let (v, a) = color_args(args)?;
    Some(Rgba { r: channel(v[0])?, g: channel(v[1])?, b: channel(v[2])?, a: alpha(a)? })
}

pub(crate) fn hue(c: &CV) -> Option<f32> {
    Some(match c {
        CV::Token(Token::Number(n)) => *n,
        CV::Token(Token::Dimension(n, u)) => match u.as_str() {
            "deg" => *n,
            "rad" => n.to_degrees(),
            "grad" => n * 0.9,
            "turn" => n * 360.0,
            _ => return None,
        },
        CV::Token(Token::Ident(i)) if i.eq_ignore_ascii_case("none") => 0.0,
        _ => return None,
    })
}

fn pct(c: &CV) -> Option<f32> {
    match c {
        CV::Token(Token::Percentage(p)) => Some(p / 100.0),
        CV::Token(Token::Number(n)) => Some(n / 100.0),
        CV::Token(Token::Ident(i)) if i.eq_ignore_ascii_case("none") => Some(0.0),
        _ => None,
    }
}

fn hsl_to_rgb(h: f32, s: f32, l: f32) -> (f32, f32, f32) {
    let h = h.rem_euclid(360.0) / 360.0;
    let (s, l) = (s.clamp(0.0, 1.0), l.clamp(0.0, 1.0));
    let q = if l < 0.5 { l * (1.0 + s) } else { l + s - l * s };
    let p = 2.0 * l - q;
    let f = |mut t: f32| {
        t = t.rem_euclid(1.0);
        if t < 1.0 / 6.0 {
            p + (q - p) * 6.0 * t
        } else if t < 0.5 {
            q
        } else if t < 2.0 / 3.0 {
            p + (q - p) * (2.0 / 3.0 - t) * 6.0
        } else {
            p
        }
    };
    (f(h + 1.0 / 3.0), f(h), f(h - 1.0 / 3.0))
}

fn to8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

fn hsl_fn(args: &[CV]) -> Option<Rgba> {
    let (v, a) = color_args(args)?;
    let (r, g, b) = hsl_to_rgb(hue(v[0])?, pct(v[1])?, pct(v[2])?);
    Some(Rgba { r: to8(r), g: to8(g), b: to8(b), a: alpha(a)? })
}

fn hwb_fn(args: &[CV]) -> Option<Rgba> {
    let (v, a) = color_args(args)?;
    let (w, bl) = (pct(v[1])?, pct(v[2])?);
    let (w, bl) = if w + bl > 1.0 { (w / (w + bl), bl / (w + bl)) } else { (w, bl) };
    let (r, g, b) = hsl_to_rgb(hue(v[0])?, 1.0, 0.5);
    let f = |c: f32| c * (1.0 - w - bl) + w;
    Some(Rgba { r: to8(f(r)), g: to8(f(g)), b: to8(f(b)), a: alpha(a)? })
}

/// The 148 CSS named colours.
fn named(name: &str) -> Option<u32> {
    static NAMES: &[(&str, u32)] = &[
        ("aliceblue", 0xf0f8ff),
        ("antiquewhite", 0xfaebd7),
        ("aqua", 0x00ffff),
        ("aquamarine", 0x7fffd4),
        ("azure", 0xf0ffff),
        ("beige", 0xf5f5dc),
        ("bisque", 0xffe4c4),
        ("black", 0x000000),
        ("blanchedalmond", 0xffebcd),
        ("blue", 0x0000ff),
        ("blueviolet", 0x8a2be2),
        ("brown", 0xa52a2a),
        ("burlywood", 0xdeb887),
        ("cadetblue", 0x5f9ea0),
        ("chartreuse", 0x7fff00),
        ("chocolate", 0xd2691e),
        ("coral", 0xff7f50),
        ("cornflowerblue", 0x6495ed),
        ("cornsilk", 0xfff8dc),
        ("crimson", 0xdc143c),
        ("cyan", 0x00ffff),
        ("darkblue", 0x00008b),
        ("darkcyan", 0x008b8b),
        ("darkgoldenrod", 0xb8860b),
        ("darkgray", 0xa9a9a9),
        ("darkgreen", 0x006400),
        ("darkgrey", 0xa9a9a9),
        ("darkkhaki", 0xbdb76b),
        ("darkmagenta", 0x8b008b),
        ("darkolivegreen", 0x556b2f),
        ("darkorange", 0xff8c00),
        ("darkorchid", 0x9932cc),
        ("darkred", 0x8b0000),
        ("darksalmon", 0xe9967a),
        ("darkseagreen", 0x8fbc8f),
        ("darkslateblue", 0x483d8b),
        ("darkslategray", 0x2f4f4f),
        ("darkslategrey", 0x2f4f4f),
        ("darkturquoise", 0x00ced1),
        ("darkviolet", 0x9400d3),
        ("deeppink", 0xff1493),
        ("deepskyblue", 0x00bfff),
        ("dimgray", 0x696969),
        ("dimgrey", 0x696969),
        ("dodgerblue", 0x1e90ff),
        ("firebrick", 0xb22222),
        ("floralwhite", 0xfffaf0),
        ("forestgreen", 0x228b22),
        ("fuchsia", 0xff00ff),
        ("gainsboro", 0xdcdcdc),
        ("ghostwhite", 0xf8f8ff),
        ("gold", 0xffd700),
        ("goldenrod", 0xdaa520),
        ("gray", 0x808080),
        ("green", 0x008000),
        ("greenyellow", 0xadff2f),
        ("grey", 0x808080),
        ("honeydew", 0xf0fff0),
        ("hotpink", 0xff69b4),
        ("indianred", 0xcd5c5c),
        ("indigo", 0x4b0082),
        ("ivory", 0xfffff0),
        ("khaki", 0xf0e68c),
        ("lavender", 0xe6e6fa),
        ("lavenderblush", 0xfff0f5),
        ("lawngreen", 0x7cfc00),
        ("lemonchiffon", 0xfffacd),
        ("lightblue", 0xadd8e6),
        ("lightcoral", 0xf08080),
        ("lightcyan", 0xe0ffff),
        ("lightgoldenrodyellow", 0xfafad2),
        ("lightgray", 0xd3d3d3),
        ("lightgreen", 0x90ee90),
        ("lightgrey", 0xd3d3d3),
        ("lightpink", 0xffb6c1),
        ("lightsalmon", 0xffa07a),
        ("lightseagreen", 0x20b2aa),
        ("lightskyblue", 0x87cefa),
        ("lightslategray", 0x778899),
        ("lightslategrey", 0x778899),
        ("lightsteelblue", 0xb0c4de),
        ("lightyellow", 0xffffe0),
        ("lime", 0x00ff00),
        ("limegreen", 0x32cd32),
        ("linen", 0xfaf0e6),
        ("magenta", 0xff00ff),
        ("maroon", 0x800000),
        ("mediumaquamarine", 0x66cdaa),
        ("mediumblue", 0x0000cd),
        ("mediumorchid", 0xba55d3),
        ("mediumpurple", 0x9370db),
        ("mediumseagreen", 0x3cb371),
        ("mediumslateblue", 0x7b68ee),
        ("mediumspringgreen", 0x00fa9a),
        ("mediumturquoise", 0x48d1cc),
        ("mediumvioletred", 0xc71585),
        ("midnightblue", 0x191970),
        ("mintcream", 0xf5fffa),
        ("mistyrose", 0xffe4e1),
        ("moccasin", 0xffe4b5),
        ("navajowhite", 0xffdead),
        ("navy", 0x000080),
        ("oldlace", 0xfdf5e6),
        ("olive", 0x808000),
        ("olivedrab", 0x6b8e23),
        ("orange", 0xffa500),
        ("orangered", 0xff4500),
        ("orchid", 0xda70d6),
        ("palegoldenrod", 0xeee8aa),
        ("palegreen", 0x98fb98),
        ("paleturquoise", 0xafeeee),
        ("palevioletred", 0xdb7093),
        ("papayawhip", 0xffefd5),
        ("peachpuff", 0xffdab9),
        ("peru", 0xcd853f),
        ("pink", 0xffc0cb),
        ("plum", 0xdda0dd),
        ("powderblue", 0xb0e0e6),
        ("purple", 0x800080),
        ("rebeccapurple", 0x663399),
        ("red", 0xff0000),
        ("rosybrown", 0xbc8f8f),
        ("royalblue", 0x4169e1),
        ("saddlebrown", 0x8b4513),
        ("salmon", 0xfa8072),
        ("sandybrown", 0xf4a460),
        ("seagreen", 0x2e8b57),
        ("seashell", 0xfff5ee),
        ("sienna", 0xa0522d),
        ("silver", 0xc0c0c0),
        ("skyblue", 0x87ceeb),
        ("slateblue", 0x6a5acd),
        ("slategray", 0x708090),
        ("slategrey", 0x708090),
        ("snow", 0xfffafa),
        ("springgreen", 0x00ff7f),
        ("steelblue", 0x4682b4),
        ("tan", 0xd2b48c),
        ("teal", 0x008080),
        ("thistle", 0xd8bfd8),
        ("tomato", 0xff6347),
        ("turquoise", 0x40e0d0),
        ("violet", 0xee82ee),
        ("wheat", 0xf5deb3),
        ("white", 0xffffff),
        ("whitesmoke", 0xf5f5f5),
        ("yellow", 0xffff00),
        ("yellowgreen", 0x9acd32),
    ];
    NAMES.binary_search_by(|(n, _)| (*n).cmp(name)).ok().map(|i| NAMES[i].1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_values;

    const CTX: LengthContext = LengthContext {
        font_size: 20.0,
        root_font_size: 16.0,
        viewport_width: 1000.0,
        viewport_height: 500.0,
        container_width: 1000.0,
        container_height: 500.0,
        zoom: 1.0,
        ch: 0.5,
    };

    fn c(s: &str) -> Option<Rgba> {
        match color(&parse_values(s))? {
            ColorValue::Rgba(c) => Some(c),
            ColorValue::CurrentColor => None,
        }
    }

    fn lp(s: &str) -> Option<LengthPercentage> {
        length_percentage(&parse_values(s), &CTX)
    }

    #[test]
    fn colors() {
        assert_eq!(c("#D96B43"), Some(Rgba::rgb(0xd96b43)));
        assert_eq!(c("#fff"), Some(Rgba::WHITE));
        assert_eq!(c("rebeccapurple"), Some(Rgba::rgb(0x663399)));
        assert_eq!(c("rgb(255 0 0 / 50%)"), Some(Rgba { r: 255, g: 0, b: 0, a: 128 }));
        assert_eq!(c("rgba(0, 0, 255, .5)"), Some(Rgba { r: 0, g: 0, b: 255, a: 128 }));
        assert_eq!(c("hsl(120deg 100% 25%)"), Some(Rgba::rgb(0x008000)));
        assert_eq!(c("hsl(0, 100%, 50%)"), Some(Rgba::rgb(0xff0000)));
        assert_eq!(c("#12345"), None);
        assert_eq!(c("frobnicate(0.5 0.1 20)"), None);
        assert_eq!(c("light-dark(#eee, #222)"), Some(Rgba::rgb(0xeeeeee)));
    }

    #[test]
    fn named_table_is_sorted() {
        // binary_search relies on this
        assert_eq!(named("aliceblue"), Some(0xf0f8ff));
        assert_eq!(named("yellowgreen"), Some(0x9acd32));
        assert_eq!(named("lightgoldenrodyellow"), Some(0xfafad2));
    }

    #[test]
    fn lengths_and_calc() {
        assert_eq!(lp("10px"), Some(LengthPercentage::px(10.0)));
        assert_eq!(lp("2em"), Some(LengthPercentage::px(40.0)));
        assert_eq!(lp("1.5rem"), Some(LengthPercentage::px(24.0)));
        assert_eq!(lp("10vw"), Some(LengthPercentage::px(100.0)));
        assert_eq!(lp("0"), Some(LengthPercentage::ZERO));
        assert_eq!(lp("5"), None);
        assert_eq!(lp("calc(100% - 2 * 10px)"), Some(LengthPercentage { px: -20.0, percent: 100.0 }));
        assert_eq!(lp("calc((1em + 4px) / 2)"), Some(LengthPercentage::px(12.0)));
        assert_eq!(lp("min(10px, 2em)"), Some(LengthPercentage::px(10.0)));
        assert_eq!(lp("max(10px, 2em)"), Some(LengthPercentage::px(40.0)));
        assert_eq!(lp("clamp(1rem, 5vw, 2rem)"), Some(LengthPercentage::px(32.0)));
        assert_eq!(lp("12pt"), Some(LengthPercentage::px(16.0)));
    }
}
