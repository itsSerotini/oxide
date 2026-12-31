//! 2D transforms: `transform`, `translate`, `rotate` and `scale`, and what is between two
//! of them.
//!
//! What is turned in space (`rotateX()`, …) is shown as from far away: nothing gets smaller
//! further back, so `perspective()` does nothing.

use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::parser::ComponentValue as CV;
use crate::tokenizer::Token;
use crate::values::{self, LengthContext, LengthPercentage as LP, MAX_LENGTH, clamp_length, significant};

/// Most functions of one `transform`: every element has them for itself.
const MAX_FUNCTIONS: usize = 1000;

/// How far something moves on one axis: px, and percentages of its width and height (once
/// it is turned, both count on each axis).
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct Along {
    pub px: f32,
    pub width: f32,
    pub height: f32,
}

impl Along {
    fn each(self, o: Along, f: impl Fn(f32, f32) -> f32) -> Along {
        Along {
            px: clamp_length(f(self.px, o.px)),
            width: clamp_length(f(self.width, o.width)),
            height: clamp_length(f(self.height, o.height)),
        }
    }

    pub fn resolve(self, (w, h): (f32, f32)) -> f32 {
        clamp_length(self.px + (self.width * w + self.height * h) / 100.0)
    }
}

/// What a point becomes: (x, y) goes to (a·x + c·y + e, b·x + d·y + f).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Affine {
    pub a: f32,
    pub b: f32,
    pub c: f32,
    pub d: f32,
    pub e: f32,
    pub f: f32,
}

impl Affine {
    pub const IDENTITY: Affine = Affine { a: 1.0, b: 0.0, c: 0.0, d: 1.0, e: 0.0, f: 0.0 };

    pub const fn shift(e: f32, f: f32) -> Affine {
        Affine { e, f, ..Affine::IDENTITY }
    }

    pub const fn scale(a: f32, d: f32) -> Affine {
        Affine { a, d, ..Affine::IDENTITY }
    }

    /// Does `inner` first, then this.
    pub fn after(&self, inner: &Affine) -> Affine {
        let (o, i) = (self, inner);
        Affine {
            a: o.a * i.a + o.c * i.b,
            b: o.b * i.a + o.d * i.b,
            c: o.a * i.c + o.c * i.d,
            d: o.b * i.c + o.d * i.d,
            e: o.a * i.e + o.c * i.f + o.e,
            f: o.b * i.e + o.d * i.f + o.f,
        }
    }

    /// What undoes it (`None`: it makes everything too small to tell apart).
    pub fn undone(&self) -> Option<Affine> {
        let det = self.a * self.d - self.b * self.c;
        if det.abs() < 1e-7 || !det.is_finite() {
            return None;
        }
        let (a, b, c, d) = (self.d / det, -self.b / det, -self.c / det, self.a / det);
        Some(Affine { a, b, c, d, e: -(a * self.e + c * self.f), f: -(b * self.e + d * self.f) })
    }

    pub fn point(&self, (x, y): (f32, f32)) -> (f32, f32) {
        (self.a * x + self.c * y + self.e, self.b * x + self.d * y + self.f)
    }

    /// The rectangle around what `(left, top, right, bottom)` becomes, as another of those.
    pub fn bounds(&self, [x0, y0, x1, y1]: [f32; 4]) -> [f32; 4] {
        let corners = [(x0, y0), (x1, y0), (x1, y1), (x0, y1)].map(|p| self.point(p));
        let start = [f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY];
        corners.iter().fold(start, |r, p| [r[0].min(p.0), r[1].min(p.1), r[2].max(p.0), r[3].max(p.1)])
    }

    /// How large it makes things, at most.
    pub fn largest(&self) -> f32 {
        let (a, b, c, d) = (self.a as f64, self.b as f64, self.c as f64, self.d as f64);
        let (sum, det) = (a * a + b * b + c * c + d * d, a * d - b * c);
        (((sum + (sum * sum - 4.0 * det * det).max(0.0).sqrt()) / 2.0).sqrt()) as f32
    }

    /// Whether boxes stay upright, and the right way round.
    pub fn is_upright(&self) -> bool {
        self.b.abs() < 1e-5 && self.c.abs() < 1e-5 && self.a >= 0.0 && self.d >= 0.0
    }
}

/// All that a box's `translate`, `rotate`, `scale` and `transform` do, as one: like an
/// [`Affine`], but it doesn't know the size of the box yet.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Transform {
    /// `a`, `b`, `c` and `d` of the [`Affine`].
    pub m: [f32; 4],
    pub x: Along,
    pub y: Along,
}

impl Transform {
    pub const IDENTITY: Transform =
        Transform { m: [1.0, 0.0, 0.0, 1.0], x: Along { px: 0.0, width: 0.0, height: 0.0 }, y: Along { px: 0.0, width: 0.0, height: 0.0 } };

    fn of(m: [f32; 4]) -> Transform {
        Transform { m, ..Self::IDENTITY }
    }

    pub fn translate(x: LP, y: LP) -> Transform {
        let x = Along { px: x.px, width: x.percent, height: 0.0 };
        Transform { x, y: Along { px: y.px, width: 0.0, height: y.percent }, ..Self::IDENTITY }
    }

    pub fn rotate(degrees: f32) -> Transform {
        let (mut sin, mut cos) = degrees.rem_euclid(360.0).to_radians().sin_cos();
        // A quarter turn is exactly that.
        if degrees.rem_euclid(90.0) == 0.0 {
            (sin, cos) = (sin.round(), cos.round());
        }
        Self::of([cos, sin, -sin, cos])
    }

    pub fn scale(x: f32, y: f32) -> Transform {
        Self::of([x, 0.0, 0.0, y])
    }

    fn skew(x: f32, y: f32) -> Transform {
        let tan = |d: f32| d.to_radians().tan().clamp(-1e6, 1e6);
        Self::of([1.0, tan(y), tan(x), 1.0])
    }

    /// This transform of what `inner` transformed first: `inner`'s translation is turned
    /// and scaled with the rest.
    pub fn then_inside(self, inner: Transform) -> Transform {
        let ([a, b, c, d], i) = (self.m, inner.m);
        let along = |o: Along, x: f32, y: f32| inner.x.each(inner.y, |p, q| p * x + q * y).each(o, |p, q| p + q);
        let small = |v: f32| if v.is_nan() { 0.0 } else { v.clamp(-1e12, 1e12) };
        Transform {
            m: [a * i[0] + c * i[1], b * i[0] + d * i[1], a * i[2] + c * i[3], b * i[2] + d * i[3]].map(small),
            x: along(self.x, a, c),
            y: along(self.y, b, d),
        }
    }

    /// For a box of this size, about the top left corner.
    pub fn resolve(&self, size: (f32, f32)) -> Affine {
        let [a, b, c, d] = self.m;
        Affine { a, b, c, d, e: self.x.resolve(size), f: self.y.resolve(size) }
    }

    /// For a box at (x, y) of this size, about its `origin`.
    pub fn about(&self, origin: (LP, LP), (x, y): (f32, f32), (w, h): (f32, f32)) -> Affine {
        let (px, py) = (x + origin.0.resolve(w), y + origin.1.resolve(h));
        // (So that what only shifts stays exact.)
        let m = self.resolve((w, h));
        Affine { e: m.e + (px * (1.0 - m.a) - m.c * py), f: m.f + (py * (1.0 - m.d) - m.b * px), ..m }
    }

    /// Whether boxes stay upright, and the right way round.
    pub fn is_upright(&self) -> bool {
        self.resolve((0.0, 0.0)).is_upright()
    }

    fn is_sound(&self) -> bool {
        let along = |a: &Along| [a.px, a.width, a.height].into_iter().all(|v| v.abs() <= MAX_LENGTH);
        self.m.iter().all(|v| v.abs() <= 1e12) && along(&self.x) && along(&self.y)
    }

    /// Between the two (CSS Transforms §12: each is taken apart into a move, a scale, a
    /// turn and what is left over).
    fn mix(self, to: Transform, t: f64) -> Transform {
        let mix = |a: f32, b: f32| lerp(a, b, t);
        let (x, y) = (self.x.each(to.x, mix), self.y.each(to.y, mix));
        let (Some(mut a), Some(mut b)) = (Parts::of(self.m), Parts::of(to.m)) else {
            // Something flat can't be: it changes half-way.
            return Transform { x, y, ..if t < 0.5 { self } else { to } };
        };
        // Mirrored on one side is as good as on the other and half a turn.
        if (a.scale.0 < 0.0 && b.scale.1 < 0.0) || (a.scale.1 < 0.0 && b.scale.0 < 0.0) {
            a.scale = (-a.scale.0, -a.scale.1);
            a.angle += if a.angle < 0.0 { 180.0 } else { -180.0 };
        }
        // Not the long way round.
        a.angle = if a.angle == 0.0 { 360.0 } else { a.angle };
        b.angle = if b.angle == 0.0 { 360.0 } else { b.angle };
        if (a.angle - b.angle).abs() > 180.0 {
            if a.angle > b.angle { a.angle -= 360.0 } else { b.angle -= 360.0 }
        }
        let mut rest = [0.0; 4];
        (0..4).for_each(|i| rest[i] = mix(a.rest[i], b.rest[i]));
        let turned = Transform::of(rest).then_inside(Transform::rotate(mix(a.angle, b.angle)));
        let m = turned.then_inside(Transform::scale(mix(a.scale.0, b.scale.0), mix(a.scale.1, b.scale.1))).m;
        Transform { m, x, y }
    }
}

fn lerp(a: f32, b: f32, t: f64) -> f32 {
    let v = (a as f64 + (b as f64 - a as f64) * t) as f32;
    if v.is_finite() { v } else { b }
}

/// A matrix taken apart.
struct Parts {
    scale: (f32, f32),
    /// In degrees.
    angle: f32,
    rest: [f32; 4],
}

impl Parts {
    fn of([a, b, c, d]: [f32; 4]) -> Option<Parts> {
        let det = a * d - b * c;
        if det.abs() < 1e-9 || !det.is_finite() {
            return None;
        }
        let mut scale = (a.hypot(b), c.hypot(d));
        if det < 0.0 {
            // One of them is mirrored.
            if a < d { scale.0 = -scale.0 } else { scale.1 = -scale.1 }
        }
        if scale.0 == 0.0 || scale.1 == 0.0 {
            return None;
        }
        let m = [a / scale.0, b / scale.0, c / scale.1, d / scale.1];
        let angle = m[1].atan2(m[0]).to_degrees();
        let back = Transform::rotate(-angle);
        // What the turn doesn't explain: `m` is `rest` of what was turned.
        let rest = Transform::of(m).then_inside(back).m;
        Some(Parts { scale, angle, rest })
    }
}

/// One function of a `transform`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum Function {
    Translate(LP, LP),
    Scale(f32, f32),
    /// In degrees, as `Skew`.
    Rotate(f32),
    Skew(f32, f32),
    Matrix(Transform),
    /// About an axis in space, in degrees.
    Turn([f32; 3], f32),
    /// Its first two columns and how far it moves, and the whole of what it turns.
    Space(Transform, [f32; 9]),
    /// Something in space, which isn't shown.
    Flat,
}

impl Function {
    fn whole(self) -> Transform {
        match self {
            Function::Translate(x, y) => Transform::translate(x, y),
            Function::Scale(x, y) => Transform::scale(x, y),
            Function::Rotate(a) => Transform::rotate(a),
            Function::Skew(x, y) => Transform::skew(x, y),
            Function::Matrix(t) | Function::Space(t, _) => t,
            Function::Turn(..) => {
                let m = self.in_space();
                Transform::of([m[0], m[1], m[3], m[4]])
            }
            Function::Flat => Transform::IDENTITY,
        }
    }

    /// How it turns things in space: what each axis becomes.
    fn in_space(self) -> [f32; 9] {
        match self {
            Function::Turn([x, y, z], angle) => {
                let (mut sin, mut cos) = angle.rem_euclid(360.0).to_radians().sin_cos();
                if angle.rem_euclid(90.0) == 0.0 {
                    (sin, cos) = (sin.round(), cos.round());
                }
                let k = 1.0 - cos;
                [
                    cos + x * x * k,
                    y * x * k + z * sin,
                    z * x * k - y * sin,
                    x * y * k - z * sin,
                    cos + y * y * k,
                    z * y * k + x * sin,
                    x * z * k + y * sin,
                    y * z * k - x * sin,
                    cos + z * z * k,
                ]
            }
            Function::Space(_, m) => m,
            f => {
                let m = f.whole().m;
                [m[0], m[1], 0.0, m[2], m[3], 0.0, 0.0, 0.0, 1.0]
            }
        }
    }

    fn is_in_space(&self) -> bool {
        matches!(self, Function::Turn(..) | Function::Space(..))
    }

    /// The same function, doing nothing.
    fn nothing(self) -> Function {
        match self {
            Function::Translate(..) => Function::Translate(LP::ZERO, LP::ZERO),
            Function::Scale(..) => Function::Scale(1.0, 1.0),
            Function::Rotate(_) => Function::Rotate(0.0),
            Function::Skew(..) => Function::Skew(0.0, 0.0),
            Function::Matrix(_) => Function::Matrix(Transform::IDENTITY),
            Function::Turn(axis, _) => Function::Turn(axis, 0.0),
            Function::Space(..) => Function::Matrix(Transform::IDENTITY),
            Function::Flat => Function::Flat,
        }
    }

    /// Between two of the same kind.
    fn mix(self, to: Function, t: f64) -> Option<Function> {
        use Function::*;
        let mix = |a: f32, b: f32| lerp(a, b, t);
        let length = |a: LP, b: LP| LP { px: clamp_length(mix(a.px, b.px)), percent: clamp_length(mix(a.percent, b.percent)) };
        Some(match (self, to) {
            (Translate(a, b), Translate(c, d)) => Translate(length(a, c), length(b, d)),
            (Scale(a, b), Scale(c, d)) => Scale(mix(a, c), mix(b, d)),
            (Rotate(a), Rotate(b)) => Rotate(mix(a, b)),
            (Skew(a, b), Skew(c, d)) => Skew(mix(a, c), mix(b, d)),
            (Matrix(a), Matrix(b)) => Matrix(a.mix(b, t)),
            (Turn(..) | Rotate(_), Turn(..) | Rotate(_)) => {
                let turn = |f| match f {
                    Turn(axis, a) => (axis, a),
                    Rotate(a) => ([0.0, 0.0, 1.0], a),
                    _ => ([0.0; 3], 0.0),
                };
                let ((x, a), (y, b)) = (turn(self), turn(to));
                // (One that doesn't turn does so about any axis.)
                if x == y || b == 0.0 {
                    Turn(x, mix(a, b))
                } else if a == 0.0 {
                    Turn(y, mix(a, b))
                } else {
                    turn_between((x, a), (y, b), t)
                }
            }
            (Flat, Flat) => Flat,
            _ => return None,
        })
    }

    fn is_sound(&self) -> bool {
        let l = |v: &LP| v.px.abs() <= MAX_LENGTH && v.percent.abs() <= MAX_LENGTH;
        let n = |v: &f32| v.abs() <= 1e12;
        match self {
            Function::Translate(x, y) => l(x) && l(y),
            Function::Scale(x, y) | Function::Skew(x, y) => n(x) && n(y),
            Function::Rotate(a) => n(a),
            Function::Matrix(t) => t.is_sound(),
            Function::Turn(x, a) => x.iter().all(n) && n(a),
            Function::Space(t, m) => t.is_sound() && m.iter().all(n),
            Function::Flat => true,
        }
    }
}

/// The value of `transform`: its functions, which it is animated by.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Functions(Arc<[Function]>);

impl Functions {
    /// All of them, as one.
    pub fn whole(&self) -> Transform {
        whole(&self.0)
    }

    /// How it turns things in space (see [`turn_after`]).
    pub fn in_space(&self) -> [f32; 9] {
        self.0.iter().map(|f| f.in_space()).reduce(|a, b| turn_after(&a, &b)).unwrap_or(UNTURNED)
    }

    /// Whether it, or something on the way to it, can turn or mirror a box.
    pub fn turns(&self) -> bool {
        self.0.iter().any(|f| {
            !matches!(f, Function::Rotate(a) if *a == 0.0)
                && (matches!(f, Function::Rotate(_) | Function::Turn(..)) || !f.whole().is_upright())
        })
    }

    pub fn is_sound(&self) -> bool {
        self.0.len() <= MAX_FUNCTIONS && self.0.iter().all(Function::is_sound)
    }

    /// What it takes besides its own size, in bytes.
    pub fn size(&self) -> usize {
        std::mem::size_of_val(&*self.0)
    }

    /// `t` of the way from `a` to `b` (`None` is `none`).
    pub fn mix(a: Option<&Functions>, b: Option<&Functions>, t: f64) -> Functions {
        let (a, b) = (a.map_or(&[][..], |f| &f.0), b.map_or(&[][..], |f| &f.0));
        let mut out = Vec::with_capacity(a.len().max(b.len()));
        for i in 0..a.len().max(b.len()) {
            // A list that is shorter goes on with functions that do nothing.
            let pair = match (a.get(i), b.get(i)) {
                (Some(x), Some(y)) => (*x, *y),
                (Some(x), None) => (*x, x.nothing()),
                (None, Some(y)) => (y.nothing(), *y),
                (None, None) => break,
            };
            match pair.0.mix(pair.1, t) {
                Some(f) => out.push(f),
                // From where they differ, they are mixed as matrices.
                None => {
                    let rest = |list: &[Function]| whole(list.get(i..).unwrap_or(&[]));
                    out.push(Function::Matrix(rest(a).mix(rest(b), t)));
                    break;
                }
            }
        }
        Functions(out.into())
    }
}

const UNTURNED: [f32; 9] = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];

/// The shortest way between turns about two axes (CSS Transforms 2 §12, with quaternions).
fn turn_between((x, a): ([f32; 3], f32), (y, b): ([f32; 3], f32), t: f64) -> Function {
    let of = |axis: [f32; 3], angle: f32| {
        let (sin, cos) = (f64::from(angle).to_radians() / 2.0).sin_cos();
        [f64::from(axis[0]) * sin, f64::from(axis[1]) * sin, f64::from(axis[2]) * sin, cos]
    };
    let (p, mut q) = (of(x, a), of(y, b));
    let mut dot: f64 = p.iter().zip(&q).map(|(a, b)| a * b).sum();
    if dot < 0.0 {
        q = q.map(|v| -v);
        dot = -dot;
    }
    let angle = dot.min(1.0).acos();
    let (m, n) = if angle < 1e-6 { (1.0 - t, t) } else { (((1.0 - t) * angle).sin() / angle.sin(), (t * angle).sin() / angle.sin()) };
    let r: [f64; 4] = std::array::from_fn(|i| p[i] * m + q[i] * n);
    let sin = (r[0] * r[0] + r[1] * r[1] + r[2] * r[2]).sqrt();
    if sin < 1e-9 {
        return Function::Turn(x, 0.0);
    }
    Function::Turn([r[0] / sin, r[1] / sin, r[2] / sin].map(|v| v as f32), (2.0 * sin.atan2(r[3])).to_degrees() as f32)
}

/// Turns with `b` first, then with `a`.
pub fn turn_after(a: &[f32; 9], b: &[f32; 9]) -> [f32; 9] {
    std::array::from_fn(|i| {
        let v: f32 = (0..3).map(|k| a[k * 3 + i % 3] * b[i / 3 * 3 + k]).sum();
        if v.is_finite() { v.clamp(-1e6, 1e6) } else { 0.0 }
    })
}

/// Whether something turned like this shows the user its back.
pub fn shows_back(m: &[f32; 9]) -> bool {
    let across = m[0] * m[4] - m[1] * m[3];
    let all = m[6] * (m[1] * m[5] - m[2] * m[4]) - m[7] * (m[0] * m[5] - m[2] * m[3]) + m[8] * across;
    across * all < 0.0
}

fn whole(list: &[Function]) -> Transform {
    if list.iter().any(Function::is_in_space) {
        // Turned back by the next one, it is as before: what is between them can't be flat.
        let mut turned = UNTURNED;
        let mut at = Transform::IDENTITY;
        for f in list {
            let t = f.whole();
            let place = Transform { m: [turned[0], turned[1], turned[3], turned[4]], ..at };
            at = place.then_inside(Transform { x: t.x, y: t.y, ..Transform::IDENTITY });
            turned = turn_after(&turned, &f.in_space());
        }
        return Transform { m: [turned[0], turned[1], turned[3], turned[4]], ..at };
    }
    list.iter().map(|f| f.whole()).reduce(Transform::then_inside).unwrap_or(Transform::IDENTITY)
}

fn number_of(c: &CV, ctx: Option<&LengthContext>) -> Option<f32> {
    match c {
        CV::Token(Token::Number(n)) => Some(*n),
        CV::Token(Token::Percentage(p)) => Some(p / 100.0),
        CV::Function { name, args } => values::math_number(name, args, ctx),
        _ => None,
    }
}

fn is_none(v: &[CV]) -> bool {
    values::keyword(v).as_deref() == Some("none")
}

/// `transform`: `none` or a list of functions. `Some(None)` for `none`.
pub fn transform(v: &[CV], ctx: &LengthContext) -> Option<Option<Functions>> {
    if is_none(v) {
        return Some(None);
    }
    let list = significant(v).map(|c| function(c, ctx)).collect::<Option<Vec<_>>>()?;
    let mut list = list;
    list.truncate(MAX_FUNCTIONS);
    (!list.is_empty()).then(|| Some(Functions(list.into())))
}

fn function(c: &CV, ctx: &LengthContext) -> Option<Function> {
    let CV::Function { name, args } = c else { return None };
    let name = name.to_ascii_lowercase();
    let mut parts = Vec::new();
    for (i, c) in significant(args).enumerate() {
        // Every second one is a comma.
        if (i % 2 == 1) != matches!(c, CV::Token(Token::Comma)) {
            return None;
        }
        if i % 2 == 0 {
            parts.push(c);
        }
    }
    let n = parts.len();
    let count = |range: std::ops::RangeInclusive<usize>| range.contains(&n).then_some(());
    let lp = |i: usize| parts.get(i).and_then(|c| values::lp_from(c, ctx));
    let num = |i: usize| parts.get(i).and_then(|c| number_of(c, Some(ctx)));
    let angle = |i: usize| parts.get(i).and_then(|c| values::angle(c));
    // The second of two can be left out, but not be wrong.
    let or = |i: usize, v: Option<f32>, other: f32| if i < n { v } else { Some(other) };
    Some(match name.as_str() {
        "translate" => {
            count(1..=2)?;
            Function::Translate(lp(0)?, if n > 1 { lp(1)? } else { LP::ZERO })
        }
        "translatex" => count(1..=1).and(Some(Function::Translate(lp(0)?, LP::ZERO)))?,
        "translatey" => count(1..=1).and(Some(Function::Translate(LP::ZERO, lp(0)?)))?,
        "translate3d" => {
            lp(2).filter(|z| z.percent == 0.0)?;
            count(3..=3).and(Some(Function::Translate(lp(0)?, lp(1)?)))?
        }
        "scale" => {
            count(1..=2)?;
            let x = num(0)?;
            Function::Scale(x, or(1, num(1), x)?)
        }
        "scalex" => count(1..=1).and(Some(Function::Scale(num(0)?, 1.0)))?,
        "scaley" => count(1..=1).and(Some(Function::Scale(1.0, num(0)?)))?,
        "scale3d" => {
            num(2)?;
            count(3..=3).and(Some(Function::Scale(num(0)?, num(1)?)))?
        }
        "rotate" | "rotatez" => count(1..=1).and(Some(Function::Rotate(angle(0)?)))?,
        "skew" => {
            count(1..=2)?;
            Function::Skew(angle(0)?, or(1, angle(1), 0.0)?)
        }
        "skewx" => count(1..=1).and(Some(Function::Skew(angle(0)?, 0.0)))?,
        "skewy" => count(1..=1).and(Some(Function::Skew(0.0, angle(0)?)))?,
        "matrix" => {
            count(6..=6)?;
            let m = (0..6).map(num).collect::<Option<Vec<f32>>>()?;
            Function::Matrix(matrix([m[0], m[1], m[2], m[3]], m[4], m[5]))
        }
        "matrix3d" => {
            count(16..=16)?;
            let m = (0..16).map(num).collect::<Option<Vec<f32>>>()?;
            let flat = [2, 3, 6, 7, 8, 9, 11].iter().all(|&i| m[i] == 0.0) && m[10] == 1.0 && m[15] == 1.0;
            let own = matrix([m[0], m[1], m[4], m[5]], m[12], m[13]);
            let turned = [m[0], m[1], m[2], m[4], m[5], m[6], m[8], m[9], m[10]].map(|v| v.clamp(-1e6, 1e6));
            if flat { Function::Matrix(own) } else { Function::Space(own, turned) }
        }
        "rotate3d" => {
            count(4..=4)?;
            match ((num(0)?, num(1)?, num(2)?), angle(3)?) {
                ((0.0, 0.0, z), a) if z != 0.0 => Function::Rotate(a * z.signum()),
                ((0.0, 0.0, 0.0), _) => Function::Flat,
                ((x, y, z), a) => {
                    let long = (x * x + y * y + z * z).sqrt();
                    if !long.is_finite() {
                        return None;
                    }
                    Function::Turn([x / long, y / long, z / long], a)
                }
            }
        }
        "rotatex" => count(1..=1).and(angle(0)).map(|a| Function::Turn([1.0, 0.0, 0.0], a))?,
        "rotatey" => count(1..=1).and(angle(0)).map(|a| Function::Turn([0.0, 1.0, 0.0], a))?,
        "perspective" => {
            count(1..=1)?;
            if parts[0].ident().is_none_or(|i| !i.eq_ignore_ascii_case("none")) {
                lp(0).filter(|p| p.percent == 0.0 && p.px >= 0.0)?;
            }
            Function::Flat
        }
        "translatez" => count(1..=1).and(lp(0).filter(|z| z.percent == 0.0)).map(|_| Function::Flat)?,
        "scalez" => count(1..=1).and(num(0)).map(|_| Function::Flat)?,
        _ => return None,
    })
}

fn matrix(m: [f32; 4], x: f32, y: f32) -> Transform {
    Transform { m: m.map(|v| v.clamp(-1e12, 1e12)), ..Transform::translate(LP::px(clamp_length(x)), LP::px(clamp_length(y))) }
}

/// The `translate` property: `none`, or up to three lengths (the third isn't rendered).
pub fn translate(v: &[CV], ctx: &LengthContext) -> Option<Option<(LP, LP)>> {
    if is_none(v) {
        return Some(None);
    }
    let parts = significant(v).map(|c| values::lp_from(c, ctx)).collect::<Option<Vec<LP>>>()?;
    match parts.as_slice() {
        [x] => Some(Some((*x, LP::ZERO))),
        [x, y] => Some(Some((*x, *y))),
        [x, y, z] if z.percent == 0.0 => Some(Some((*x, *y))),
        _ => None,
    }
}

/// The `scale` property: `none`, or up to three numbers (the third isn't rendered).
pub fn scale(v: &[CV], ctx: &LengthContext) -> Option<Option<(f32, f32)>> {
    if is_none(v) {
        return Some(None);
    }
    let parts = significant(v).map(|c| number_of(c, Some(ctx))).collect::<Option<Vec<f32>>>()?;
    match parts.as_slice() {
        [x] => Some(Some((*x, *x))),
        [x, y] | [x, y, _] => Some(Some((*x, *y))),
        _ => None,
    }
}

/// The `rotate` property, in degrees: `none`, or an angle, maybe with an axis. (Only turns
/// about the axis that points at the user are rendered: others are 0.)
pub fn rotate(v: &[CV], ctx: &LengthContext) -> Option<Option<f32>> {
    if is_none(v) {
        return Some(None);
    }
    let parts: Vec<&CV> = significant(v).collect();
    let i = parts.iter().position(|c| values::angle(c).is_some() && number_of(c, None).is_none())?;
    let angle = values::angle(parts[i])?;
    // The axis comes before the angle or after it.
    let axis = match i {
        0 => &parts[1..],
        i if i + 1 == parts.len() => &parts[..i],
        _ => return None,
    };
    let turn = match axis {
        [] => angle,
        [name] => match name.ident()?.to_ascii_lowercase().as_str() {
            "z" => angle,
            "x" | "y" => 0.0,
            _ => return None,
        },
        [x, y, z] => match (number_of(x, Some(ctx))?, number_of(y, Some(ctx))?, number_of(z, Some(ctx))?) {
            (0.0, 0.0, z) if z != 0.0 => angle * z.signum(),
            _ => 0.0,
        },
        _ => return None,
    };
    Some(Some(turn))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_values;

    fn ctx() -> LengthContext {
        LengthContext::new(16.0, 16.0, (1000.0, 800.0))
    }

    fn list(s: &str) -> Option<Option<Functions>> {
        transform(&parse_values(s), &ctx())
    }

    /// The matrix for a box of 200 by 100, rounded.
    fn matrix(s: &str) -> [f32; 6] {
        let m = list(s).unwrap().unwrap().whole().resolve((200.0, 100.0));
        [m.a, m.b, m.c, m.d, m.e, m.f].map(|v| (v * 1000.0).round() / 1000.0 + 0.0)
    }

    #[test]
    fn things_are_turned_in_space() {
        assert_eq!(matrix("rotateY(180deg)"), [-1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
        assert_eq!(matrix("rotateX(60deg)"), [1.0, 0.0, 0.0, 0.5, 0.0, 0.0]);
        assert_eq!(matrix("rotateY(90deg) rotateY(-90deg) translate(10px)"), [1.0, 0.0, 0.0, 1.0, 10.0, 0.0]);
        assert_eq!(matrix("translateX(10px) rotateY(180deg) translateX(3px)"), [-1.0, 0.0, 0.0, 1.0, 7.0, 0.0]);
        assert_eq!(matrix("rotate3d(0, 2, 0, 180deg)"), matrix("rotateY(180deg)"));
        let back = |s: &str| shows_back(&list(s).unwrap().unwrap().in_space());
        assert!(back("rotateY(180deg)") && back("rotateX(120deg)") && back("rotate3d(1, 1, 0, 180deg)"));
        assert!(!back("scaleX(-1)") && !back("rotate(180deg)") && !back("rotateY(60deg)") && !back("rotateY(180deg) rotateY(180deg)"));
        let half = Functions::mix(None, list("rotateY(180deg)").unwrap().as_ref(), 1.0 / 3.0);
        assert!((half.whole().m[0] - 0.5).abs() < 1e-5);
    }

    #[test]
    fn what_turns_in_space_does_so_on_the_way_too() {
        let between = |a: &str, b: &str, t: f64| {
            let (a, b) = (list(a).unwrap(), list(b).unwrap());
            Functions::mix(a.as_ref(), b.as_ref(), t).whole().m.map(|v| (v * 100.0).round() / 100.0)
        };
        assert_eq!(between("rotateX(90deg)", "rotate(0deg)", 0.5), [1.0, 0.0, 0.0, 0.71]);
        assert_eq!(between("rotateX(0deg)", "rotateY(180deg)", 0.25), [0.71, 0.0, 0.0, 1.0]);
        assert_eq!(between("none", "rotateY(180deg)", 0.25), [0.71, 0.0, 0.0, 1.0]);
        assert_eq!(between("rotateX(90deg)", "rotateY(90deg)", 0.5), [0.67, 0.33, 0.33, 0.67]);
        assert_eq!(between("rotate3d(1, 1, 0, 90deg)", "rotate3d(0, 1, 1, 180deg)", 0.5), [-0.45, 0.82, 0.08, 0.45]);
    }

    #[test]
    fn functions_apply_from_the_last_to_the_first() {
        assert_eq!(list("none"), Some(None));
        assert_eq!(matrix("translate(-50%, -50%)"), [1.0, 0.0, 0.0, 1.0, -100.0, -50.0]);
        assert_eq!(matrix("scale(2) translateX(10px)"), [2.0, 0.0, 0.0, 2.0, 20.0, 0.0], "the translation is scaled");
        assert_eq!(matrix("rotate(90deg)"), [0.0, 1.0, -1.0, 0.0, 0.0, 0.0]);
        assert_eq!(matrix("rotate(90deg) translate(50%, 10px)"), [0.0, 1.0, -1.0, 0.0, -10.0, 100.0], "and turned");
        assert_eq!(matrix("skewX(45deg)"), [1.0, 0.0, 1.0, 1.0, 0.0, 0.0]);
        assert_eq!(matrix("skew(0, 45deg)"), [1.0, 1.0, 0.0, 1.0, 0.0, 0.0]);
        assert_eq!(matrix("matrix(1, 2, 3, 4, 5, 6) scale(2, 1)"), [2.0, 4.0, 3.0, 4.0, 5.0, 6.0]);
        assert_eq!(matrix("rotate(calc(1turn / 4))"), matrix("rotate3d(0, 0, 1, 100grad)"));
        assert_eq!(matrix("perspective(5px) rotateX(60deg) translateZ(3px) scale(calc(1 + 1))"), [2.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
        for wrong in [
            "rotate(5px)",
            "rotate(5)",
            "scale(1px)",
            "translate(1px 2px)",
            "translate()",
            "skew(1deg, 2deg, 3deg)",
            "matrix(1)",
            "x(1)",
            "",
        ] {
            assert_eq!(list(wrong), None, "{wrong}");
        }
    }

    #[test]
    fn single_properties() {
        let ctx = ctx();
        assert_eq!(translate(&parse_values("-50%"), &ctx), Some(Some((LP { px: 0.0, percent: -50.0 }, LP::ZERO))));
        assert_eq!(translate(&parse_values("1px 2px 3px"), &ctx), Some(Some((LP::px(1.0), LP::px(2.0)))));
        assert_eq!(translate(&parse_values("red"), &ctx), None);
        assert_eq!((scale(&parse_values("50%"), &ctx), scale(&parse_values("none"), &ctx)), (Some(Some((0.5, 0.5))), Some(None)));
        let r = |s: &str| rotate(&parse_values(s), &ctx);
        assert_eq!(
            (r("0.5turn"), r("none"), r("z 90deg"), r("90deg 0 0 -1")),
            (Some(Some(180.0)), Some(None), Some(Some(90.0)), Some(Some(-90.0)))
        );
        assert_eq!((r("x 90deg"), r("90"), r("1 90deg"), r("")), (Some(Some(0.0)), None, None, None));
    }

    fn between(a: &str, b: &str, t: f64) -> [f32; 6] {
        let (a, b) = (list(a).unwrap(), list(b).unwrap());
        let m = Functions::mix(a.as_ref(), b.as_ref(), t).whole().resolve((200.0, 100.0));
        [m.a, m.b, m.c, m.d, m.e, m.f].map(|v| (v * 1000.0).round() / 1000.0 + 0.0)
    }

    #[test]
    fn mixes_function_by_function_and_else_as_matrices() {
        assert_eq!(between("rotate(0deg)", "rotate(360deg)", 0.25), matrix("rotate(90deg)"), "all the way round");
        assert_eq!(between("none", "translate(100px) rotate(180deg)", 0.5), matrix("translate(50px) rotate(90deg)"));
        assert_eq!(between("scale(1)", "scale(3) skewX(20deg)", 0.5), matrix("scale(2) skewX(10deg)"));
        // The same up to where they differ, then as matrices: the short way round.
        assert_eq!(between("translate(0)", "rotate(90deg)", 0.5), matrix("rotate(45deg)"));
        let same = between("rotate(20deg) scale(2)", "matrix(1, 0, 0, 1, 0, 0)", 0.0);
        assert_eq!(same, matrix("rotate(20deg) scale(2)"));
        for s in ["matrix(1, 2, 3, 4, 5, 6)", "matrix(-1, 0, 0, 1, 0, 0)", "matrix(1, 0.5, -0.2, -2, 0, 0)", "skew(10deg, 30deg)"] {
            for (t, a, b) in [(0.0, s, "translate(0) rotate(0)"), (1.0, "translate(0) rotate(0)", s)] {
                let (got, want) = (between(a, b, t), matrix(s));
                assert!(got.iter().zip(want).all(|(a, b)| (a - b).abs() < 0.005), "{s} at {t}: {got:?}, not {want:?}");
            }
        }
        // What is flat can't be mixed.
        assert_eq!(between("matrix(0, 0, 0, 0, 0, 0)", "matrix(1, 0, 0, 1, 10, 0)", 0.4), [0.0, 0.0, 0.0, 0.0, 4.0, 0.0]);
    }

    #[test]
    fn affine_transforms_can_be_undone() {
        let m =
            Transform::rotate(30.0).then_inside(Transform::scale(2.0, 3.0)).about((LP::px(5.0), LP::px(6.0)), (10.0, 20.0), (50.0, 60.0));
        assert_eq!(m.point((15.0, 26.0)).0.round(), 15.0, "its origin stays");
        let p = m.undone().unwrap().point(m.point((7.0, 9.0)));
        assert!((p.0 - 7.0).abs() < 1e-3 && (p.1 - 9.0).abs() < 1e-3);
        assert!((m.largest() - 3.0).abs() < 1e-5);
        assert_eq!(Affine::scale(0.0, 1.0).undone(), None);
        assert_eq!(Affine { a: 0.0, b: 1.0, c: -1.0, d: 0.0, e: 0.0, f: 0.0 }.bounds([0.0, 0.0, 10.0, 5.0]), [-5.0, 0.0, 0.0, 10.0]);
    }
}
