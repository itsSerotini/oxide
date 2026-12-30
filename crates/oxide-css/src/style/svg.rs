//! What style sheets say of SVG elements. Oxide has a library draw them, which takes
//! attributes: so an element keeps what is declared on it alone, as text, and the drawing
//! inherits by itself (`oxide-core/src/svg.rs`).

use std::sync::Arc;

use crate::parser::{ComponentValue as CV, to_css};
use crate::values::{self, ColorValue, LengthContext};

/// The properties that come to something, and whether elements inside have them too.
const PROPERTIES: [(&str, bool); 17] = [
    ("clip-rule", true),
    ("fill", true),
    ("fill-opacity", true),
    ("fill-rule", true),
    ("paint-order", true),
    ("shape-rendering", true),
    ("stop-color", false),
    ("stop-opacity", false),
    ("stroke", true),
    ("stroke-dasharray", true),
    ("stroke-dashoffset", true),
    ("stroke-linecap", true),
    ("stroke-linejoin", true),
    ("stroke-miterlimit", true),
    ("stroke-opacity", true),
    ("stroke-width", true),
    ("text-anchor", true),
];

/// Longest value kept.
const MAX_VALUE: usize = 1000;

/// What is declared on an element. `None`: what is around it says.
pub type Declared = Option<Arc<Vec<(&'static str, Option<Arc<str>>)>>>;

fn named(name: &str) -> Option<&'static str> {
    PROPERTIES.iter().find(|p| p.0 == name).map(|p| p.0)
}

pub fn is_property(name: &str) -> bool {
    named(name).is_some()
}

pub fn is_inherited(name: &str) -> bool {
    PROPERTIES.iter().any(|p| *p == (name, true))
}

/// Takes a declaration. False: it isn't valid.
pub(super) fn declare(to: &mut Declared, name: &str, v: &[CV], ctx: &LengthContext) -> bool {
    let Some(name) = named(name) else { return false };
    let Some(value) = value(name, v, ctx) else { return false };
    put(to, name, Some(value.into()));
    true
}

/// `inherit`, `initial` and the like: `other` has what it comes to.
pub(super) fn copy(to: &mut Declared, name: &str, other: &Declared) -> bool {
    let Some(name) = named(name) else { return false };
    let value = other.iter().flat_map(|d| d.iter()).find(|d| d.0 == name).map(|d| d.1.clone());
    if to.is_some() || value.is_some() {
        put(to, name, value.flatten());
    }
    true
}

fn put(to: &mut Declared, name: &'static str, value: Option<Arc<str>>) {
    let list = Arc::make_mut(to.get_or_insert_default());
    match list.iter_mut().find(|d| d.0 == name) {
        Some(d) => d.1 = value,
        None => list.push((name, value)),
    }
}

/// A value as the attribute of that name has it.
fn value(name: &str, v: &[CV], ctx: &LengthContext) -> Option<String> {
    let word = values::keyword(v);
    let number = || values::number(v).map(|n| n.to_string());
    Some(match name {
        "fill" | "stroke" | "stop-color" => match values::color(v) {
            Some(ColorValue::CurrentColor) => "currentColor".into(),
            Some(ColorValue::Rgba(c)) => format!("rgba({},{},{},{})", c.r, c.g, c.b, f32::from(c.a) / 255.0),
            None if word.as_deref() == Some("none") => "none".into(),
            // Of a pattern or gradient, with what to take without it.
            None if name != "stop-color"
                && matches!(values::significant(v).next(), Some(CV::Token(crate::tokenizer::Token::Url(u))) if u.starts_with('#')) =>
            {
                to_css(v).trim().to_string()
            }
            None => return None,
        },
        "stroke-width" | "stroke-dashoffset" => match number() {
            Some(n) => n,
            None => {
                let l = values::length_percentage(v, ctx)?;
                if l.percent != 0.0 { format!("{}%", l.percent) } else { l.px.to_string() }
            }
        },
        "fill-opacity" | "stroke-opacity" | "stop-opacity" => match values::single(v) {
            Some(CV::Token(crate::tokenizer::Token::Percentage(p))) => (p / 100.0).to_string(),
            _ => number()?,
        },
        "stroke-miterlimit" => number()?,
        _ => {
            let text = to_css(v).trim().to_string();
            let sound = !text.is_empty() && text.chars().all(|c| c.is_ascii_alphanumeric() || " .,-+%".contains(c));
            sound.then_some(text)?
        }
    })
    .filter(|t| t.len() <= MAX_VALUE)
}
