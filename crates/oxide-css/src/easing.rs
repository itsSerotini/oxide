//! Easing functions: how far along a value is, for how much of the time has passed.

use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::parser::ComponentValue as CV;
use crate::tokenizer::Token;

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub enum Easing {
    #[default]
    Linear,
    /// `cubic-bezier(x1, y1, x2, y2)`, its x within 0 and 1.
    Bezier([f32; 4]),
    /// So many steps, and whether it jumps at the start and at the end.
    Steps(u32, bool, bool),
    /// `linear()`: outputs at inputs, in order.
    Points(Arc<[(f32, f32)]>),
}

impl Easing {
    /// What it takes besides its own size, in bytes.
    pub fn size(&self) -> usize {
        if let Easing::Points(p) = self { std::mem::size_of_val(&**p) } else { 0 }
    }

    pub const EASE: Easing = Easing::Bezier([0.25, 0.1, 0.25, 1.0]);

    pub fn parse(c: &CV) -> Option<Easing> {
        if let Some(name) = c.ident() {
            return Some(match name.to_ascii_lowercase().as_str() {
                "linear" => Easing::Linear,
                "ease" => Easing::EASE,
                "ease-in" => Easing::Bezier([0.42, 0.0, 1.0, 1.0]),
                "ease-out" => Easing::Bezier([0.0, 0.0, 0.58, 1.0]),
                "ease-in-out" => Easing::Bezier([0.42, 0.0, 0.58, 1.0]),
                "step-start" => Easing::Steps(1, true, false),
                "step-end" => Easing::Steps(1, false, true),
                _ => return None,
            });
        }
        let CV::Function { name, args } = c else { return None };
        let args: Vec<&[CV]> = args.split(|c| matches!(c, CV::Token(Token::Comma))).collect();
        let number = |a: &[CV]| crate::values::number(a).filter(|n| n.is_finite());
        match name.to_ascii_lowercase().as_str() {
            "cubic-bezier" => {
                let p = args.iter().map(|a| number(a)).collect::<Option<Vec<f32>>>()?;
                let p: [f32; 4] = p.try_into().ok()?;
                let within = |x: f32| (0.0..=1.0).contains(&x);
                // Far outside, y would only make values that are cut off anyway.
                (within(p[0]) && within(p[2])).then(|| Easing::Bezier([p[0], p[1].clamp(-1e4, 1e4), p[2], p[3].clamp(-1e4, 1e4)]))
            }
            "steps" => {
                let n = number(args.first()?)?;
                let (start, end) = match args.get(1) {
                    None => (false, true),
                    Some(a) => match crate::values::keyword(a)?.as_str() {
                        "start" | "jump-start" => (true, false),
                        "end" | "jump-end" => (false, true),
                        "jump-none" => (false, false),
                        "jump-both" => (true, true),
                        _ => return None,
                    },
                };
                let least = if start || end { 1.0 } else { 2.0 };
                (args.len() <= 2 && n >= least && n.fract() == 0.0).then_some(Easing::Steps(n.min(1e6) as u32, start, end))
            }
            "linear" => points(&args),
            _ => None,
        }
    }

    pub fn to_css(&self) -> String {
        match self {
            Easing::Linear => "linear".into(),
            e if *e == Easing::EASE => "ease".into(),
            Easing::Bezier([0.42, 0.0, 1.0, 1.0]) => "ease-in".into(),
            Easing::Bezier([0.0, 0.0, 0.58, 1.0]) => "ease-out".into(),
            Easing::Bezier([0.42, 0.0, 0.58, 1.0]) => "ease-in-out".into(),
            Easing::Bezier([a, b, c, d]) => format!("cubic-bezier({a}, {b}, {c}, {d})"),
            Easing::Steps(n, start, end) => {
                let jump = match (start, end) {
                    (true, false) => ", start",
                    (false, true) => "",
                    (false, false) => ", jump-none",
                    (true, true) => ", jump-both",
                };
                format!("steps({n}{jump})")
            }
            Easing::Points(p) => {
                let one = |(x, y): &(f32, f32)| format!("{y} {}%", x * 100.0);
                format!("linear({})", p.iter().map(one).collect::<Vec<_>>().join(", "))
            }
        }
    }

    pub fn at(&self, x: f64) -> f64 {
        match self {
            Easing::Linear => x,
            Easing::Bezier([x1, y1, x2, y2]) => bezier([*x1 as f64, *y1 as f64, *x2 as f64, *y2 as f64], x),
            Easing::Steps(n, start, end) => {
                let jumps = (*n as f64 + *start as u8 as f64 + *end as u8 as f64 - 1.0).max(1.0);
                let step = (x * *n as f64).floor() + *start as u8 as f64;
                let step = if x >= 0.0 { step.max(0.0) } else { step };
                (if x <= 1.0 { step.min(jumps) } else { step }) / jumps
            }
            Easing::Points(p) => {
                let i = p.partition_point(|(at, _)| (*at as f64) <= x).clamp(1, p.len() - 1);
                let ((x0, y0), (x1, y1)) = (p[i - 1], p[i]);
                let (x0, y0, x1, y1) = (x0 as f64, y0 as f64, x1 as f64, y1 as f64);
                if x1 <= x0 { y1 } else { y0 + (y1 - y0) * (x - x0) / (x1 - x0) }
            }
        }
    }
}

/// `linear(<number> <percentage>{0,2}, …)`: points without a place are spread evenly.
fn points(args: &[&[CV]]) -> Option<Easing> {
    let mut out: Vec<(Option<f32>, f32)> = Vec::new();
    for a in args.iter().take(10_000) {
        let (mut y, mut at) = (None, Vec::new());
        for c in a.iter().filter(|c| !c.is_ws()) {
            match c {
                CV::Token(Token::Number(n)) if y.is_none() => y = Some(n.clamp(-1e4, 1e4)),
                CV::Token(Token::Percentage(p)) if at.len() < 2 => at.push(p / 100.0),
                _ => return None,
            }
        }
        let y = y?;
        if at.is_empty() {
            out.push((None, y));
        }
        out.extend(at.into_iter().map(|x| (Some(x), y)));
    }
    if out.len() < 2 {
        return None;
    }
    let last = out.len() - 1;
    out[0].0.get_or_insert(0.0);
    out[last].0.get_or_insert(1.0);
    // They never go back.
    let mut most = f32::MIN;
    for (x, _) in &mut out {
        if let Some(x) = x {
            most = most.max(*x);
            *x = most;
        }
    }
    let mut i = 0;
    while i < last {
        let next = (i + 1..=last).find(|&j| out[j].0.is_some())?;
        let (a, b) = (out[i].0?, out[next].0?);
        for (k, p) in out[i + 1..next].iter_mut().enumerate() {
            p.0 = Some(a + (b - a) * (k + 1) as f32 / (next - i) as f32);
        }
        i = next;
    }
    Some(Easing::Points(out.into_iter().map(|(x, y)| (x.unwrap_or(0.0), y)).collect()))
}

/// The y of a Bézier curve from (0, 0) to (1, 1) where it passes `x`.
fn bezier([x1, y1, x2, y2]: [f64; 4], x: f64) -> f64 {
    // Outside it goes on straight, as it starts and ends.
    if x <= 0.0 {
        let slope = if x1 > 0.0 {
            y1 / x1
        } else if y1 == 0.0 && x2 > 0.0 {
            y2 / x2
        } else {
            0.0
        };
        return slope * x;
    }
    if x >= 1.0 {
        let slope = if x2 < 1.0 {
            (y2 - 1.0) / (x2 - 1.0)
        } else if y2 == 1.0 && x1 < 1.0 {
            (y1 - 1.0) / (x1 - 1.0)
        } else {
            0.0
        };
        return 1.0 + slope * (x - 1.0);
    }
    let curve = |a: f64, b: f64, t: f64| ((1.0 - 3.0 * b + 3.0 * a) * t + (3.0 * b - 6.0 * a)) * t * t + 3.0 * a * t;
    // Its x only grows: halving always finds the place.
    let (mut low, mut high) = (0.0, 1.0);
    for _ in 0..40 {
        let t = (low + high) * 0.5;
        if curve(x1, x2, t) < x { low = t } else { high = t }
    }
    curve(y1, y2, (low + high) * 0.5)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_values;

    fn ease(css: &str) -> Option<Easing> {
        Easing::parse(crate::values::single(&parse_values(css))?)
    }

    #[test]
    fn easings_parse_and_run() {
        let at = |css: &str, x: f64| (ease(css).unwrap().at(x) * 1000.0).round() / 1000.0;
        assert_eq!(at("linear", 0.3), 0.3);
        // As browsers compute them.
        assert_eq!((at("ease", 0.5), at("ease-in", 0.5), at("ease-out", 0.5), at("ease-in-out", 0.25)), (0.802, 0.315, 0.685, 0.129));
        assert_eq!((at("ease", 0.0), at("ease", 1.0)), (0.0, 1.0));
        assert_eq!(at("cubic-bezier(0.5, -1, 0.5, 2)", 0.1), -0.156);
        assert_eq!([0.0, 0.24, 0.25, 0.99, 1.0].map(|x| at("steps(4)", x)), [0.0, 0.0, 0.25, 0.75, 1.0]);
        assert_eq!([0.0, 0.5, 1.0].map(|x| at("steps(2, start)", x)), [0.5, 1.0, 1.0]);
        assert_eq!([0.0, 0.5, 1.0].map(|x| at("steps(3, jump-none)", x)), [0.0, 0.5, 1.0]);
        assert_eq!([0.0, 0.5, 1.0].map(|x| at("steps(1, jump-both)", x)), [0.5, 0.5, 1.0]);
        assert_eq!([0.0, 0.25, 0.75, 1.0].map(|x| at("linear(0, 1 50%, 0.5)", x)), [0.0, 0.5, 0.75, 0.5]);
        for bad in
            ["cubic-bezier(2, 0, 0, 0)", "cubic-bezier(0, 0, 0)", "steps(0)", "steps(1, jump-none)", "steps(1.5)", "linear(1)", "eas"]
        {
            assert_eq!(ease(bad), None, "{bad}");
        }
    }
}
