//! Media Queries Level 4: types, `and`/`or`/`not`, plain and range features.

use crate::parser::ComponentValue as CV;
use crate::tokenizer::Token;
use crate::values::{LengthContext, math};

/// What media queries are evaluated against.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct MediaContext {
    /// Viewport size in CSS px.
    pub width: f32,
    pub height: f32,
    pub dark: bool,
    pub device_pixel_ratio: f32,
    pub reduced_motion: bool,
    /// The size of text where a page doesn't say (`medium`), and the smallest it may have.
    pub font_size: f32,
    pub min_font_size: f32,
}

impl MediaContext {
    /// What isn't about the size of the viewport is the same.
    pub fn same_wants(&self, o: &Self) -> bool {
        *self == MediaContext { width: self.width, height: self.height, ..*o }
    }
}

impl Default for MediaContext {
    fn default() -> Self {
        Self {
            width: 1280.0,
            height: 800.0,
            dark: false,
            device_pixel_ratio: 1.0,
            reduced_motion: false,
            font_size: 16.0,
            min_font_size: 0.0,
        }
    }
}

/// A comma-separated media query list, kept as component values and evaluated on demand.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MediaList {
    queries: Vec<Vec<CV>>,
}

impl MediaList {
    /// No queries: matches everything (an `@import` without a media list).
    pub fn is_empty(&self) -> bool {
        self.queries.is_empty()
    }

    pub fn parse(prelude: &[CV]) -> Self {
        let queries = prelude
            .split(|c| matches!(c, CV::Token(Token::Comma)))
            .map(|q| q.iter().filter(|c| !c.is_ws()).cloned().collect::<Vec<_>>())
            .filter(|q| !q.is_empty())
            .collect();
        Self { queries }
    }

    /// The list as CSS text.
    pub fn to_css(&self) -> String {
        let query = |q: &Vec<CV>| q.iter().map(|c| crate::parser::to_css(std::slice::from_ref(c))).collect::<Vec<_>>().join(" ");
        self.queries.iter().map(query).collect::<Vec<_>>().join(", ")
    }

    /// An empty list matches everything.
    pub fn matches(&self, ctx: &MediaContext) -> bool {
        self.queries.is_empty() || self.queries.iter().any(|q| query(q, ctx))
    }
}

fn ident_is(c: &CV, s: &str) -> bool {
    c.ident().is_some_and(|i| i.eq_ignore_ascii_case(s))
}

fn query(q: &[CV], ctx: &MediaContext) -> bool {
    let mut i = 0;
    let mut negate = false;
    if q.first().is_some_and(|c| ident_is(c, "not")) && q.get(1).is_some_and(|c| c.ident().is_some()) {
        negate = true;
        i = 1;
    } else if q.first().is_some_and(|c| ident_is(c, "only")) {
        i = 1;
    }
    // Optional media type.
    let mut result = true;
    if let Some(t) = q.get(i).and_then(CV::ident)
        && !t.eq_ignore_ascii_case("not")
    {
        result = matches!(t.to_ascii_lowercase().as_str(), "all" | "screen");
        i += 1;
        if q.get(i).is_some_and(|c| ident_is(c, "and")) {
            i += 1;
        } else if i < q.len() {
            return false; // garbage after the type
        }
    }
    if i < q.len() {
        result = result && condition(&q[i..], ctx).unwrap_or(false);
    }
    result != negate
}

/// `<media-condition>`: `not X`, `X and Y and …`, `X or Y or …`.
pub(crate) fn condition(c: &[CV], ctx: &MediaContext) -> Option<bool> {
    if c.first().is_some_and(|x| ident_is(x, "not")) {
        return Some(!in_parens(c.get(1)?, ctx)?);
    }
    let mut acc = in_parens(c.first()?, ctx)?;
    let mut i = 1;
    let mut mode: Option<&str> = None;
    while i < c.len() {
        let op = c[i].ident()?.to_ascii_lowercase();
        let op = match op.as_str() {
            "and" => "and",
            "or" => "or",
            _ => return None,
        };
        if mode.is_some_and(|m| m != op) {
            return None; // mixing and/or without parens is invalid
        }
        mode = Some(op);
        let v = in_parens(c.get(i + 1)?, ctx)?;
        acc = if op == "and" { acc && v } else { acc || v };
        i += 2;
    }
    Some(acc)
}

fn in_parens(c: &CV, ctx: &MediaContext) -> Option<bool> {
    let CV::Block { open: '(', contents } = c else { return None };
    let inner: Vec<CV> = contents.iter().filter(|c| !c.is_ws()).cloned().collect();
    if matches!(inner.first(), Some(CV::Block { .. })) || inner.first().is_some_and(|x| ident_is(x, "not")) {
        return condition(&inner, ctx);
    }
    Some(feature(&inner, ctx))
}

/// A feature value in canonical units (px for lengths, dppx for resolutions).
fn value(c: &CV, em: f32) -> Option<f32> {
    match c {
        CV::Token(Token::Number(n)) => Some(*n),
        CV::Token(Token::Dimension(n, u)) => Some(match u.as_str() {
            "px" => *n,
            "em" | "rem" => n * em,
            "pt" => n * 96.0 / 72.0,
            "pc" => n * 16.0,
            "in" => n * 96.0,
            "cm" => n * 96.0 / 2.54,
            "mm" => n * 96.0 / 25.4,
            "dppx" | "x" => *n,
            "dpi" => n / 96.0,
            "dpcm" => n * 2.54 / 96.0,
            _ => return None,
        }),
        CV::Function { name, args } => {
            // `em` is the initial font size here, whatever the page sets.
            let ctx = LengthContext::new(em, em, (0.0, 0.0));
            math(name, args, &ctx)
        }
        _ => None,
    }
}

fn feature_value(name: &str, ctx: &MediaContext) -> Option<f32> {
    Some(match name {
        "width" | "device-width" => ctx.width,
        "height" | "device-height" => ctx.height,
        "resolution" | "-webkit-device-pixel-ratio" | "device-pixel-ratio" => ctx.device_pixel_ratio,
        "aspect-ratio" | "device-aspect-ratio" => ctx.width / ctx.height.max(1.0),
        "color" => 8.0,
        "monochrome" | "grid" => 0.0,
        _ => return None,
    })
}

pub(crate) fn compare(actual: f32, op: &str, v: f32) -> bool {
    match op {
        "<" => actual < v,
        "<=" => actual <= v,
        ">" => actual > v,
        ">=" => actual >= v,
        _ => (actual - v).abs() < 0.01,
    }
}

/// Parses `a/b` ratios and plain values.
fn parse_value(v: &[CV], em: f32) -> Option<f32> {
    match v {
        [x] => value(x, em),
        [a, CV::Token(Token::Delim('/')), b] => Some(value(a, em)? / value(b, em)?.max(f32::EPSILON)),
        _ => None,
    }
}

fn feature(f: &[CV], ctx: &MediaContext) -> bool {
    // Boolean form: `(hover)`, `(color)`.
    if let [CV::Token(Token::Ident(name))] = f {
        let name = name.to_ascii_lowercase();
        return match name.as_str() {
            "hover" | "any-hover" | "pointer" | "any-pointer" | "color" | "width" | "height" | "scripting" | "update" => true,
            "prefers-color-scheme" | "orientation" | "display-mode" | "overflow-block" | "overflow-inline" => true,
            "prefers-reduced-motion" => ctx.reduced_motion,
            _ => feature_value(&name, ctx).is_some_and(|v| v != 0.0),
        };
    }
    // `name: value`.
    if let [CV::Token(Token::Ident(name)), CV::Token(Token::Colon), rest @ ..] = f {
        let name = name.to_ascii_lowercase();
        if let [CV::Token(Token::Ident(kw))] = rest {
            let kw = kw.to_ascii_lowercase();
            // Of two words one is true; others never are.
            let either = |(yes, no): (&str, &str), is: bool| kw == if is { yes } else { no };
            return match name.as_str() {
                "prefers-color-scheme" => either(("dark", "light"), ctx.dark),
                "prefers-reduced-motion" => either(("reduce", "no-preference"), ctx.reduced_motion),
                "orientation" => either(("landscape", "portrait"), ctx.width >= ctx.height),
                "hover" | "any-hover" => kw == "hover",
                "pointer" | "any-pointer" => kw == "fine",
                "scripting" => kw == "enabled",
                "forced-colors" | "inverted-colors" => kw == "none",
                "prefers-contrast" | "prefers-reduced-transparency" | "prefers-reduced-data" => kw == "no-preference",
                "display-mode" => kw == "browser",
                "update" => kw == "fast",
                "overflow-block" | "overflow-inline" => kw == "scroll",
                _ => false,
            };
        }
        let Some(v) = parse_value(rest, ctx.font_size) else { return false };
        let (base, op) = if let Some(b) = name.strip_prefix("min-") {
            (b, ">=")
        } else if let Some(b) = name.strip_prefix("max-") {
            (b, "<=")
        } else if let Some(b) = name.strip_prefix("-webkit-min-") {
            (b, ">=")
        } else if let Some(b) = name.strip_prefix("-webkit-max-") {
            (b, "<=")
        } else {
            (name.as_str(), "=")
        };
        return feature_value(base, ctx).is_some_and(|a| compare(a, op, v));
    }
    // Range syntax: `width >= 600px`, `400px <= width < 800px`.
    let parts = split_range(f, &|c| value(c, ctx.font_size));
    match parts.as_slice() {
        [Part::Name(n), Part::Op(op), Part::Value(v)] => feature_value(n, ctx).is_some_and(|a| compare(a, op, *v)),
        [Part::Value(v), Part::Op(op), Part::Name(n)] => feature_value(n, ctx).is_some_and(|a| compare(*v, op, a)),
        [Part::Value(lo), Part::Op(op1), Part::Name(n), Part::Op(op2), Part::Value(hi)] => {
            feature_value(n, ctx).is_some_and(|a| compare(*lo, op1, a) && compare(a, op2, *hi))
        }
        _ => false,
    }
}

pub(crate) enum Part {
    Name(String),
    Op(&'static str),
    Value(f32),
}

/// The parts of a feature in range syntax (or only a value), given what a value comes to.
pub(crate) fn split_range(f: &[CV], value: &dyn Fn(&CV) -> Option<f32>) -> Vec<Part> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < f.len() {
        match &f[i] {
            CV::Token(Token::Ident(n)) => out.push(Part::Name(n.to_ascii_lowercase())),
            CV::Token(Token::Delim(c @ ('<' | '>' | '='))) => {
                let eq = matches!(f.get(i + 1), Some(CV::Token(Token::Delim('='))));
                let op = match (c, eq) {
                    ('<', true) => "<=",
                    ('<', false) => "<",
                    ('>', true) => ">=",
                    ('>', false) => ">",
                    _ => "=",
                };
                if eq && *c != '=' {
                    i += 1;
                }
                out.push(Part::Op(op));
            }
            other => {
                // Ratio values: `16/9`.
                if let (Some(CV::Token(Token::Delim('/'))), Some(b)) = (f.get(i + 1), f.get(i + 2))
                    && let (Some(a), Some(b)) = (value(other), value(b))
                {
                    out.push(Part::Value(a / b.max(f32::EPSILON)));
                    i += 3;
                    continue;
                }
                match value(other) {
                    Some(v) => out.push(Part::Value(v)),
                    None => return Vec::new(),
                }
            }
        }
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_that_are_neither_never_match() {
        // Pages switch a picture off with `(prefers-color-scheme: none)`.
        let is = |s: &str| m(s, &MediaContext::default());
        assert!(!is("(prefers-color-scheme: none)") && !is("(orientation: x)") && is("(prefers-color-scheme: light)"));
        assert!(is("(scripting) and (prefers-color-scheme)") && !is("(prefers-contrast)"));
    }
    use crate::parser::parse_values;

    fn m(s: &str, ctx: &MediaContext) -> bool {
        MediaList::parse(&parse_values(s)).matches(ctx)
    }

    #[test]
    fn evaluates_queries() {
        let ctx = MediaContext { width: 1000.0, height: 700.0, dark: true, ..Default::default() };
        assert!(m("", &ctx));
        assert!(m("screen", &ctx));
        assert!(!m("print", &ctx));
        assert!(m("print, (min-width: 800px)", &ctx));
        assert!(!m("(max-width: 600px)", &ctx));
        assert!(m("screen and (min-width: 40em) and (max-width: 1200px)", &ctx));
        assert!(m("not print", &ctx));
        // Wikipedia: one pixel less than where the wide layout starts.
        assert!(m("screen and (max-width: calc(1001px - 1px))", &ctx));
        assert!(!m("(max-width: calc(1000px - 1px))", &ctx));
        assert!(m("(calc(2 * 20em) <= width) and (min-aspect-ratio: calc(2 / 2))", &ctx));
        assert!(m("(prefers-color-scheme: dark)", &ctx));
        assert!(m("(width >= 900px)", &ctx));
        assert!(m("(600px < width <= 1000px)", &ctx));
        assert!(m("(orientation: landscape)", &ctx));
        assert!(m("not (max-width: 600px)", &ctx));
        assert!(m("(max-width: 600px) or (min-resolution: 1dppx)", &ctx));
        assert!(!m("(unknown-feature: 1)", &ctx));
        assert!(m("(min-aspect-ratio: 4/3)", &ctx));
    }
}
