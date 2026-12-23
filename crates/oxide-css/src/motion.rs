//! CSS transitions and animations, as far as Oxide implements them: their timing, so the
//! browser can fire `transitionrun`/`transitionstart`/`transitionend` and
//! `animationstart`/`animationend` when a restyle changes something. Values don't
//! animate yet (they jump to the end state at once); pages that wait for the end events
//! (YouTube's guide, menus, dialogs) carry on instead of waiting forever.

use std::collections::HashSet;
use std::sync::Arc;

use crate::parser::{ComponentValue as CV, Rule, Stylesheet};
use crate::style::ComputedStyle;
use crate::tokenizer::Token;

/// The `transition-*` and `animation-*` longhands of an element (lists, matched by
/// index and repeated as the CSS spec says).
#[derive(Debug, Clone, PartialEq)]
pub struct Motion {
    pub transition_property: Arc<[String]>,
    /// Seconds.
    pub transition_duration: Arc<[f32]>,
    pub transition_delay: Arc<[f32]>,
    /// Empty: `animation-name: none`.
    pub animation_name: Arc<[String]>,
    pub animation_duration: Arc<[f32]>,
    pub animation_delay: Arc<[f32]>,
    /// `f32::INFINITY` for `infinite`.
    pub animation_iteration_count: Arc<[f32]>,
}

impl Default for Motion {
    fn default() -> Self {
        Motion {
            transition_property: Arc::from(vec!["all".to_string()]),
            transition_duration: Arc::from(vec![0.0]),
            transition_delay: Arc::from(vec![0.0]),
            animation_name: Arc::from(Vec::new()),
            animation_duration: Arc::from(vec![0.0]),
            animation_delay: Arc::from(vec![0.0]),
            animation_iteration_count: Arc::from(vec![1.0]),
        }
    }
}

impl Motion {
    /// Nothing can transition or animate (the common case: callers skip the diff).
    pub fn is_static(&self) -> bool {
        self.animation_name.is_empty()
            && self.transition_duration.iter().zip(cycle(&self.transition_delay)).all(|(d, l)| d + l.max(0.0) <= 0.0)
    }
}

fn cycle<T: Copy>(list: &[T]) -> impl Iterator<Item = T> + '_ {
    list.iter().copied().cycle()
}

fn comma_lists(v: &[CV]) -> Vec<Vec<&CV>> {
    let mut out = vec![Vec::new()];
    for c in v {
        match c {
            CV::Token(Token::Comma) => out.push(Vec::new()),
            c if c.is_ws() => {}
            c => out.last_mut().expect("starts non-empty").push(c),
        }
    }
    out
}

fn time(c: &CV) -> Option<f32> {
    match c {
        CV::Token(Token::Dimension(n, u)) if u == "s" => Some(*n),
        CV::Token(Token::Dimension(n, u)) if u == "ms" => Some(*n / 1000.0),
        // Unitless zero is accepted by browsers for compatibility.
        CV::Token(Token::Number(n)) if *n == 0.0 => Some(0.0),
        _ => None,
    }
}

fn times(v: &[CV]) -> Option<Arc<[f32]>> {
    let list: Option<Vec<f32>> = comma_lists(v)
        .iter()
        .map(|item| match item[..] {
            [c] => time(c),
            _ => None,
        })
        .collect();
    list.filter(|l| !l.is_empty()).map(Arc::from)
}

fn idents(v: &[CV]) -> Option<Arc<[String]>> {
    let list: Option<Vec<String>> = comma_lists(v)
        .iter()
        .map(|item| match item[..] {
            [c] => c.ident().map(str::to_ascii_lowercase),
            _ => None,
        })
        .collect();
    list.filter(|l| !l.is_empty()).map(Arc::from)
}

fn iteration_counts(v: &[CV]) -> Option<Arc<[f32]>> {
    let list: Option<Vec<f32>> = comma_lists(v)
        .iter()
        .map(|item| match item[..] {
            [CV::Token(Token::Number(n))] if *n >= 0.0 => Some(*n),
            [c] if c.ident().is_some_and(|i| i.eq_ignore_ascii_case("infinite")) => Some(f32::INFINITY),
            _ => None,
        })
        .collect();
    list.filter(|l| !l.is_empty()).map(Arc::from)
}

fn is_timing_function(c: &CV) -> bool {
    match c {
        CV::Function { name, .. } => matches!(name.to_ascii_lowercase().as_str(), "cubic-bezier" | "steps" | "linear"),
        c => c.ident().is_some_and(|i| {
            matches!(
                i.to_ascii_lowercase().as_str(),
                "ease" | "linear" | "ease-in" | "ease-out" | "ease-in-out" | "step-start" | "step-end"
            )
        }),
    }
}

/// Applies one `transition*` or `animation*` declaration. False if the name isn't one or
/// the value doesn't parse (the declaration is then ignored, as CSS says).
pub fn apply(name: &str, v: &[CV], m: &mut Motion) -> bool {
    match name {
        "transition-property" => {
            let Some(list) = idents(v) else { return false };
            m.transition_property = if list.len() == 1 && list[0] == "none" { Arc::from(Vec::new()) } else { list };
        }
        "transition-duration" => match times(v) {
            Some(t) if t.iter().all(|d| *d >= 0.0) => m.transition_duration = t,
            _ => return false,
        },
        "transition-delay" => match times(v) {
            Some(t) => m.transition_delay = t,
            None => return false,
        },
        "transition-timing-function"
        | "transition-behavior"
        | "animation-timing-function"
        | "animation-direction"
        | "animation-fill-mode"
        | "animation-play-state"
        | "animation-composition"
        | "animation-timeline" => {}
        "animation-name" => {
            let Some(list) = idents(v) else { return false };
            m.animation_name = if list.iter().all(|n| n == "none") { Arc::from(Vec::new()) } else { list };
        }
        "animation-duration" => match times(v) {
            Some(t) if t.iter().all(|d| *d >= 0.0) => m.animation_duration = t,
            _ => return false,
        },
        "animation-delay" => match times(v) {
            Some(t) => m.animation_delay = t,
            None => return false,
        },
        "animation-iteration-count" => match iteration_counts(v) {
            Some(c) => m.animation_iteration_count = c,
            None => return false,
        },
        "transition" => return transition_shorthand(v, m),
        "animation" => return animation_shorthand(v, m),
        _ => return false,
    }
    true
}

/// `transition: [property] [duration] [timing] [delay], …` (the first time is the
/// duration, the second the delay).
fn transition_shorthand(v: &[CV], m: &mut Motion) -> bool {
    let (mut props, mut durs, mut delays) = (Vec::new(), Vec::new(), Vec::new());
    for item in comma_lists(v) {
        let (mut prop, mut times) = (None, Vec::new());
        for c in item {
            if let Some(t) = time(c) {
                times.push(t);
            } else if is_timing_function(c) {
            } else if let Some(i) = c.ident() {
                if prop.is_some() {
                    return false;
                }
                prop = Some(i.to_ascii_lowercase());
            } else {
                return false;
            }
        }
        if times.len() > 2 {
            return false;
        }
        props.push(prop.unwrap_or_else(|| "all".to_string()));
        durs.push(times.first().copied().unwrap_or(0.0).max(0.0));
        delays.push(times.get(1).copied().unwrap_or(0.0));
    }
    m.transition_property = if props.len() == 1 && props[0] == "none" { Arc::from(Vec::new()) } else { Arc::from(props) };
    m.transition_duration = Arc::from(durs);
    m.transition_delay = Arc::from(delays);
    true
}

/// `animation: [duration] [timing] [delay] [count] [direction] [fill] [state] [name], …`.
fn animation_shorthand(v: &[CV], m: &mut Motion) -> bool {
    const KEYWORDS: &[&str] =
        &["normal", "reverse", "alternate", "alternate-reverse", "forwards", "backwards", "both", "running", "paused", "infinite"];
    let (mut names, mut durs, mut delays, mut counts) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for item in comma_lists(v) {
        let (mut name, mut times, mut count) = (None, Vec::new(), None);
        for c in item {
            if let Some(t) = time(c) {
                times.push(t);
            } else if is_timing_function(c) {
            } else if let CV::Token(Token::Number(n)) = c {
                count = Some(*n);
            } else if let Some(i) = c.ident() {
                let i = i.to_ascii_lowercase();
                if i == "infinite" {
                    count = Some(f32::INFINITY);
                } else if KEYWORDS.contains(&i.as_str()) && name.is_none() {
                    // A keyword (a name can't be one of these in the shorthand).
                } else {
                    name = Some(i);
                }
            } else if let CV::Token(Token::String(s)) = c {
                name = Some(s.clone());
            } else {
                return false;
            }
        }
        names.push(name.unwrap_or_else(|| "none".to_string()));
        durs.push(times.first().copied().unwrap_or(0.0).max(0.0));
        delays.push(times.get(1).copied().unwrap_or(0.0));
        counts.push(count.unwrap_or(1.0));
    }
    m.animation_name = if names.iter().all(|n| n == "none") { Arc::from(Vec::new()) } else { Arc::from(names) };
    m.animation_duration = Arc::from(durs);
    m.animation_delay = Arc::from(delays);
    m.animation_iteration_count = Arc::from(counts);
    true
}

/// A transition a restyle starts: `property` went from the old to the new value.
#[derive(Debug, Clone, PartialEq)]
pub struct Transition {
    pub property: String,
    pub duration: f32,
    pub delay: f32,
}

/// The properties Oxide detects changes of (the animatable ones its cascade computes).
const WATCHED: &[&str] = &[
    "opacity",
    "transform",
    "translate",
    "scale",
    "color",
    "background-color",
    "width",
    "height",
    "min-width",
    "min-height",
    "max-width",
    "max-height",
    "top",
    "right",
    "bottom",
    "left",
    "margin-top",
    "margin-right",
    "margin-bottom",
    "margin-left",
    "padding-top",
    "padding-right",
    "padding-bottom",
    "padding-left",
    "border-top-color",
    "border-right-color",
    "border-bottom-color",
    "border-left-color",
    "border-top-width",
    "border-right-width",
    "border-bottom-width",
    "border-left-width",
    "visibility",
    "font-size",
    "letter-spacing",
    "box-shadow",
    "flex-grow",
    "flex-shrink",
    "flex-basis",
];

fn changed(name: &str, a: &ComputedStyle, b: &ComputedStyle) -> bool {
    match name {
        "opacity" => a.opacity != b.opacity,
        "transform" => a.transform != b.transform,
        "translate" => a.translate != b.translate,
        "scale" => a.scale != b.scale,
        "color" => a.color != b.color,
        "background-color" => a.background_color != b.background_color,
        "width" => a.width != b.width,
        "height" => a.height != b.height,
        "min-width" => a.min_width != b.min_width,
        "min-height" => a.min_height != b.min_height,
        "max-width" => a.max_width != b.max_width,
        "max-height" => a.max_height != b.max_height,
        "top" => a.inset.top != b.inset.top,
        "right" => a.inset.right != b.inset.right,
        "bottom" => a.inset.bottom != b.inset.bottom,
        "left" => a.inset.left != b.inset.left,
        "margin-top" => a.margin.top != b.margin.top,
        "margin-right" => a.margin.right != b.margin.right,
        "margin-bottom" => a.margin.bottom != b.margin.bottom,
        "margin-left" => a.margin.left != b.margin.left,
        "padding-top" => a.padding.top != b.padding.top,
        "padding-right" => a.padding.right != b.padding.right,
        "padding-bottom" => a.padding.bottom != b.padding.bottom,
        "padding-left" => a.padding.left != b.padding.left,
        "border-top-color" => a.border_color.top != b.border_color.top,
        "border-right-color" => a.border_color.right != b.border_color.right,
        "border-bottom-color" => a.border_color.bottom != b.border_color.bottom,
        "border-left-color" => a.border_color.left != b.border_color.left,
        "border-top-width" => a.border_width.top != b.border_width.top,
        "border-right-width" => a.border_width.right != b.border_width.right,
        "border-bottom-width" => a.border_width.bottom != b.border_width.bottom,
        "border-left-width" => a.border_width.left != b.border_width.left,
        "visibility" => a.visibility != b.visibility,
        "font-size" => a.font_size != b.font_size,
        "letter-spacing" => a.letter_spacing != b.letter_spacing,
        "box-shadow" => a.box_shadow != b.box_shadow,
        "flex-grow" => a.flex_grow != b.flex_grow,
        "flex-shrink" => a.flex_shrink != b.flex_shrink,
        "flex-basis" => a.flex_basis != b.flex_basis,
        _ => false,
    }
}

/// Shorthands a page may name in `transition-property`, and the longhands they cover.
fn longhands(name: &str) -> Option<&'static [&'static str]> {
    Some(match name {
        "margin" => &["margin-top", "margin-right", "margin-bottom", "margin-left"],
        "padding" => &["padding-top", "padding-right", "padding-bottom", "padding-left"],
        "inset" => &["top", "right", "bottom", "left"],
        "border-color" => &["border-top-color", "border-right-color", "border-bottom-color", "border-left-color"],
        "border-width" => &["border-top-width", "border-right-width", "border-bottom-width", "border-left-width"],
        "background" => &["background-color"],
        "flex" => &["flex-grow", "flex-shrink", "flex-basis"],
        _ => return None,
    })
}

/// The transitions that start when an element's style goes from `old` to `new`, one per
/// changed property with a positive duration (CSS Transitions §3: the new style's
/// `transition-*` values apply).
pub fn transitions(old: &ComputedStyle, new: &ComputedStyle) -> Vec<Transition> {
    let m = &new.motion;
    let mut out: Vec<Transition> = Vec::new();
    let durations = cycle(&m.transition_duration);
    let delays = cycle(&m.transition_delay);
    for ((prop, duration), delay) in m.transition_property.iter().zip(durations).zip(delays) {
        if duration <= 0.0 {
            continue;
        }
        let names: Vec<&str> = if prop == "all" {
            WATCHED.to_vec()
        } else if let Some(list) = longhands(prop) {
            list.to_vec()
        } else {
            vec![prop.as_str()]
        };
        for name in names {
            if changed(name, old, new) {
                // A later list entry for the same property wins.
                out.retain(|t| t.property != name);
                out.push(Transition { property: name.to_string(), duration, delay });
            }
        }
    }
    out
}

/// An animation that starts when an element's `animation-name` list gains it.
#[derive(Debug, Clone, PartialEq)]
pub struct Animation {
    pub name: String,
    pub duration: f32,
    pub delay: f32,
    pub iterations: f32,
}

/// The animations `new` runs that `old` didn't (by name), for `@keyframes` that exist.
pub fn started_animations(old: Option<&ComputedStyle>, new: &ComputedStyle, keyframes: &HashSet<String>) -> Vec<Animation> {
    let m = &new.motion;
    let before: &[String] = old.map_or(&[], |o| &o.motion.animation_name);
    let mut out = Vec::new();
    let params = cycle(&m.animation_duration).zip(cycle(&m.animation_delay)).zip(cycle(&m.animation_iteration_count));
    for (name, ((duration, delay), iterations)) in m.animation_name.iter().zip(params) {
        if name == "none" || before.contains(name) || !keyframes.contains(name) {
            continue;
        }
        out.push(Animation { name: name.clone(), duration, delay, iterations });
    }
    out
}

/// The names of the `@keyframes` rules in `sheets` (including inside `@media`).
pub fn keyframe_names(sheets: &[&Stylesheet]) -> HashSet<String> {
    fn walk(rules: &[Rule], out: &mut HashSet<String>) {
        for r in rules {
            match r {
                Rule::Keyframes(name) => {
                    out.insert(name.clone());
                }
                Rule::Media { rules, .. } => walk(rules, out),
                _ => {}
            }
        }
    }
    let mut out = HashSet::new();
    for s in sheets {
        walk(&s.rules, &mut out);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse_stylesheet;
    use crate::style::{StyleContext, compute_styles};

    fn style(css: &str, class: &str) -> (ComputedStyle, HashSet<String>) {
        let doc = oxide_html::parse(&format!("<div class='{class}'></div>"));
        let sheet = parse_stylesheet(css);
        let styles = compute_styles(&doc, &[&sheet], &StyleContext::default());
        let div = doc.find_element("div").unwrap();
        (styles.get(div).unwrap().clone(), keyframe_names(&[&sheet]))
    }

    #[test]
    fn shorthands_and_longhands_parse() {
        let (s, _) = style(".a { transition: opacity 200ms ease-in 0.1s, transform 1s }", "a");
        assert_eq!(&*s.motion.transition_property, ["opacity", "transform"]);
        assert_eq!(&*s.motion.transition_duration, [0.2, 1.0]);
        assert_eq!(&*s.motion.transition_delay, [0.1, 0.0]);
        let (s, _) = style(".a { animation: spin 2s linear infinite; }", "a");
        assert_eq!(&*s.motion.animation_name, ["spin"]);
        assert_eq!((s.motion.animation_duration[0], s.motion.animation_iteration_count[0]), (2.0, f32::INFINITY));
        let (s, _) = style(".a { transition-duration: 300ms; transition-property: none }", "a");
        assert!(s.motion.transition_property.is_empty());
        assert!(Motion::default().is_static());
    }

    #[test]
    fn transitions_start_for_changed_properties_only() {
        let css = ".a { transition: opacity .25s, margin 1s 0.5s } .b { opacity: 0.5; margin-left: 4px; color: red }";
        let (old, _) = style(css, "a");
        let (new, _) = style(css, "a b");
        let t = transitions(&old, &new);
        assert_eq!(
            t,
            vec![
                Transition { property: "opacity".into(), duration: 0.25, delay: 0.0 },
                Transition { property: "margin-left".into(), duration: 1.0, delay: 0.5 },
            ]
        );
        assert!(transitions(&old, &old).is_empty());
        // `all`, and zero durations start nothing.
        let (all_old, _) = style(".a { transition: all 1s } .b { color: red }", "a");
        let (all_new, _) = style(".a { transition: all 1s } .b { color: red }", "a b");
        assert_eq!(transitions(&all_old, &all_new).len(), 1);
        let (z_old, _) = style(".a { opacity: 1 } .b { opacity: 0 }", "a");
        let (z_new, _) = style(".a { opacity: 1 } .b { opacity: 0 }", "a b");
        assert!(transitions(&z_old, &z_new).is_empty());
    }

    #[test]
    fn animations_start_when_named_keyframes_exist() {
        let css = "@keyframes spin { to { opacity: 0 } } .a { animation: spin 1s 2 } .b { animation: missing 1s }";
        let (s, kf) = style(css, "a");
        assert_eq!(started_animations(None, &s, &kf), vec![Animation { name: "spin".into(), duration: 1.0, delay: 0.0, iterations: 2.0 }]);
        assert!(started_animations(Some(&s), &s, &kf).is_empty(), "already running");
        let (missing, kf) = style(css, "b");
        assert!(started_animations(None, &missing, &kf).is_empty());
    }
}
