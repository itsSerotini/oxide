//! The `transition-*` and `animation-*` properties: what an element says about how its
//! values change. [`crate::animate`] does what they say.

use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::animate::Prop;
use crate::easing::Easing;
use crate::parser::ComponentValue as CV;
use crate::tokenizer::Token;

/// The `transition-*` and `animation-*` longhands of an element (lists, matched by
/// index and repeated as the CSS spec says; none but the names' are ever empty).
#[derive(Debug, Clone, PartialEq)]
pub struct Motion {
    pub transition_property: Arc<[String]>,
    /// Seconds.
    pub transition_duration: Arc<[f32]>,
    pub transition_delay: Arc<[f32]>,
    pub transition_easing: Arc<[Easing]>,
    /// Empty: `animation-name: none`.
    pub animation_name: Arc<[String]>,
    pub animation_duration: Arc<[f32]>,
    pub animation_delay: Arc<[f32]>,
    /// `f32::INFINITY` for `infinite`.
    pub animation_iteration_count: Arc<[f32]>,
    pub animation_easing: Arc<[Easing]>,
    pub animation_direction: Arc<[Direction]>,
    pub animation_fill: Arc<[Fill]>,
    pub animation_play: Arc<[Play]>,
}

/// `animation-direction`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Direction {
    #[default]
    Normal,
    Reverse,
    Alternate,
    AlternateReverse,
}

/// `animation-fill-mode`: whether it also shows before and after it runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Fill {
    #[default]
    None,
    Forwards,
    Backwards,
    Both,
}

/// `animation-play-state`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Play {
    #[default]
    Running,
    Paused,
}

macro_rules! keywords {
    ($t:ident $($v:ident $k:literal),*) => {
        impl $t {
            pub fn parse(k: &str) -> Option<Self> {
                match k { $($k => Some($t::$v),)* _ => None }
            }

            pub fn as_str(self) -> &'static str {
                match self { $($t::$v => $k),* }
            }
        }
    };
}

keywords!(Direction Normal "normal", Reverse "reverse", Alternate "alternate", AlternateReverse "alternate-reverse");
keywords!(Fill None "none", Forwards "forwards", Backwards "backwards", Both "both");
keywords!(Play Running "running", Paused "paused");

/// Nobody means more properties than this in `transition-property`.
pub(crate) const MAX_LISTED: usize = 1000;

impl Default for Motion {
    fn default() -> Self {
        Motion {
            transition_property: Arc::from(vec!["all".to_string()]),
            transition_duration: Arc::from(vec![0.0]),
            transition_delay: Arc::from(vec![0.0]),
            transition_easing: Arc::from(vec![Easing::EASE]),
            animation_name: Arc::from(Vec::new()),
            animation_duration: Arc::from(vec![0.0]),
            animation_delay: Arc::from(vec![0.0]),
            animation_iteration_count: Arc::from(vec![1.0]),
            animation_easing: Arc::from(vec![Easing::EASE]),
            animation_direction: Arc::from(vec![Direction::Normal]),
            animation_fill: Arc::from(vec![Fill::None]),
            animation_play: Arc::from(vec![Play::Running]),
        }
    }
}

impl Motion {
    /// Nothing can transition or animate (the common case: callers skip the diff).
    pub fn is_static(&self) -> bool {
        self.animation_name.is_empty() && self.transitions_nothing()
    }

    pub fn transitions_nothing(&self) -> bool {
        self.transition_property.is_empty()
            || self.transition_duration.iter().all(|d| *d <= 0.0) && self.transition_delay.iter().all(|d| *d <= 0.0)
    }

    /// How each property transitions, if it does. Of two for the same, the later counts.
    pub fn transitioned(&self) -> Vec<Transitioned> {
        let mut out = Vec::new();
        for (i, name) in self.transition_property.iter().enumerate().take(MAX_LISTED) {
            let one = |prop| Transitioned {
                prop,
                duration: at(&self.transition_duration, i) as f64,
                delay: at(&self.transition_delay, i) as f64,
                easing: at(&self.transition_easing, i),
            };
            match name.as_str() {
                _ if out.len() > MAX_LISTED => break,
                "all" => out.extend(Prop::ALL.iter().map(|p| one(*p))),
                name => match longhands(name) {
                    Some(list) => out.extend(list.iter().filter_map(|n| Prop::from_name(n)).map(one)),
                    None => out.extend(Prop::from_name(name).map(one)),
                },
            }
        }
        out
    }

    /// The animations it names, `none` left out.
    pub fn animations(&self) -> impl Iterator<Item = Animation> + '_ {
        // (Nobody means more than this.)
        self.animation_name.iter().enumerate().take(100).filter(|(_, n)| *n != "none").map(|(i, name)| Animation {
            name: name.clone(),
            duration: at(&self.animation_duration, i) as f64,
            delay: at(&self.animation_delay, i) as f64,
            iterations: at(&self.animation_iteration_count, i) as f64,
            direction: at(&self.animation_direction, i),
            fill: at(&self.animation_fill, i),
            easing: at(&self.animation_easing, i),
            paused: at(&self.animation_play, i) == Play::Paused,
        })
    }
}

/// How a property gets to a new value (times in seconds).
#[derive(Debug, Clone, PartialEq)]
pub struct Transitioned {
    pub prop: Prop,
    pub duration: f64,
    pub delay: f64,
    pub easing: Easing,
}

/// One entry of `animation-name`, with what the other properties say about it.
#[derive(Debug, Clone, PartialEq)]
pub struct Animation {
    pub name: String,
    pub duration: f64,
    pub delay: f64,
    pub iterations: f64,
    pub direction: Direction,
    pub fill: Fill,
    pub easing: Easing,
    pub paused: bool,
}

/// The `i`th of a list that starts over at its end.
fn at<T: Clone>(list: &[T], i: usize) -> T {
    list[i % list.len()].clone()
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

/// A comma-separated list of what `one` reads.
fn list<T>(v: &[CV], one: impl Fn(&CV) -> Option<T>) -> Option<Arc<[T]>> {
    let items = comma_lists(v).into_iter().map(|item| if let [c] = item[..] { one(c) } else { None });
    items.collect::<Option<Vec<T>>>().map(Arc::from)
}

fn keyword<T>(parse: impl Fn(&str) -> Option<T>) -> impl Fn(&CV) -> Option<T> {
    move |c| parse(&c.ident()?.to_ascii_lowercase())
}

/// Longer than any page is open: sums of times stay in range.
const LONGEST: f32 = 1e9;

fn time(c: &CV) -> Option<f32> {
    let seconds = match c {
        CV::Token(Token::Dimension(n, u)) if u.eq_ignore_ascii_case("s") => *n,
        CV::Token(Token::Dimension(n, u)) if u.eq_ignore_ascii_case("ms") => *n / 1000.0,
        // Unitless zero is accepted by browsers for compatibility.
        CV::Token(Token::Number(n)) if *n == 0.0 => 0.0,
        _ => return None,
    };
    (!seconds.is_nan()).then(|| seconds.clamp(-LONGEST, LONGEST))
}

fn duration(c: &CV) -> Option<f32> {
    time(c).filter(|t| *t >= 0.0)
}

/// The name of `@keyframes`: its case counts.
fn animation_name(c: &CV) -> Option<String> {
    match c {
        CV::Token(Token::String(s)) => Some(s.clone()),
        c => c.ident().map(|i| if i.eq_ignore_ascii_case("none") { "none".to_string() } else { i.to_string() }),
    }
}

fn iterations(c: &CV) -> Option<f32> {
    match c {
        CV::Token(Token::Number(n)) if *n >= 0.0 => Some(*n),
        c => c.ident().filter(|i| i.eq_ignore_ascii_case("infinite")).map(|_| f32::INFINITY),
    }
}

/// Sets a field if the value parses.
fn set<T>(field: &mut T, value: Option<T>) -> bool {
    let parsed = value.is_some();
    if let Some(v) = value {
        *field = v;
    }
    parsed
}

/// Applies one `transition*` or `animation*` declaration. False if the name isn't one or
/// the value doesn't parse (the declaration is then ignored, as CSS says).
pub fn apply(name: &str, v: &[CV], m: &mut Motion) -> bool {
    match name {
        "transition-property" => {
            let list = list(v, |c| c.ident().map(str::to_ascii_lowercase));
            set(&mut m.transition_property, list.map(|l| if l.len() == 1 && l[0] == "none" { Arc::from(Vec::new()) } else { l }))
        }
        "transition-duration" => set(&mut m.transition_duration, list(v, duration)),
        "transition-delay" => set(&mut m.transition_delay, list(v, time)),
        "transition-timing-function" => set(&mut m.transition_easing, list(v, Easing::parse)),
        "animation-name" => set(&mut m.animation_name, list(v, animation_name).map(names)),
        "animation-duration" => set(&mut m.animation_duration, list(v, duration)),
        "animation-delay" => set(&mut m.animation_delay, list(v, time)),
        "animation-iteration-count" => set(&mut m.animation_iteration_count, list(v, iterations)),
        "animation-timing-function" => set(&mut m.animation_easing, list(v, Easing::parse)),
        "animation-direction" => set(&mut m.animation_direction, list(v, keyword(Direction::parse))),
        "animation-fill-mode" => set(&mut m.animation_fill, list(v, keyword(Fill::parse))),
        "animation-play-state" => set(&mut m.animation_play, list(v, keyword(Play::parse))),
        "transition-behavior" | "animation-composition" | "animation-timeline" => true,
        "transition" => transition_shorthand(v, m),
        "animation" => animation_shorthand(v, m),
        _ => false,
    }
}

fn names(list: Arc<[String]>) -> Arc<[String]> {
    if list.iter().all(|n| n == "none") { Arc::from(Vec::new()) } else { list }
}

/// `transition: [property] [duration] [timing] [delay], …` (the first time is the
/// duration, the second the delay).
fn transition_shorthand(v: &[CV], m: &mut Motion) -> bool {
    let (mut props, mut durations, mut delays, mut easings) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for item in comma_lists(v) {
        let (mut prop, mut times, mut easing) = (None, Vec::new(), None);
        for c in item {
            if let Some(t) = time(c) {
                times.push(t);
            } else if let Some(e) = Easing::parse(c).filter(|_| easing.is_none()) {
                easing = Some(e);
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
        durations.push(times.first().copied().unwrap_or(0.0).max(0.0));
        delays.push(times.get(1).copied().unwrap_or(0.0));
        easings.push(easing.unwrap_or(Easing::EASE));
    }
    m.transition_property = if props.len() == 1 && props[0] == "none" { Arc::from(Vec::new()) } else { Arc::from(props) };
    m.transition_duration = Arc::from(durations);
    m.transition_delay = Arc::from(delays);
    m.transition_easing = Arc::from(easings);
    true
}

/// `animation: [duration] [timing] [delay] [count] [direction] [fill] [state] [name], …`.
fn animation_shorthand(v: &[CV], m: &mut Motion) -> bool {
    let (mut all, mut durations, mut delays, mut counts) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let (mut easings, mut directions, mut fills, mut plays) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for item in comma_lists(v) {
        let (mut name, mut times, mut count) = (None, Vec::new(), None);
        let (mut easing, mut direction, mut fill, mut play) = (None, None, None, None);
        for c in item {
            // What isn't a keyword, or is one of a kind that was there, is the name.
            let k = c.ident().map(str::to_ascii_lowercase).unwrap_or_default();
            if let Some(t) = time(c) {
                times.push(t);
            } else if let Some(e) = Easing::parse(c).filter(|_| easing.is_none()) {
                easing = Some(e);
            } else if let Some(n) = iterations(c).filter(|_| count.is_none()) {
                count = Some(n);
            } else if let Some(d) = Direction::parse(&k).filter(|_| direction.is_none()) {
                direction = Some(d);
            } else if let Some(f) = Fill::parse(&k).filter(|_| fill.is_none()) {
                fill = Some(f);
            } else if let Some(p) = Play::parse(&k).filter(|_| play.is_none()) {
                play = Some(p);
            } else if let Some(n) = animation_name(c).filter(|_| name.is_none()) {
                name = Some(n);
            } else {
                return false;
            }
        }
        if times.len() > 2 {
            return false;
        }
        all.push(name.unwrap_or_else(|| "none".to_string()));
        durations.push(times.first().copied().unwrap_or(0.0).max(0.0));
        delays.push(times.get(1).copied().unwrap_or(0.0));
        counts.push(count.unwrap_or(1.0));
        easings.push(easing.unwrap_or(Easing::EASE));
        directions.push(direction.unwrap_or_default());
        fills.push(fill.unwrap_or_default());
        plays.push(play.unwrap_or_default());
    }
    m.animation_name = names(Arc::from(all));
    m.animation_duration = Arc::from(durations);
    m.animation_delay = Arc::from(delays);
    m.animation_iteration_count = Arc::from(counts);
    m.animation_easing = Arc::from(easings);
    m.animation_direction = Arc::from(directions);
    m.animation_fill = Arc::from(fills);
    m.animation_play = Arc::from(plays);
    true
}

/// Shorthands a page may name in `transition-property`, and the longhands they cover.
fn longhands(name: &str) -> Option<&'static [&'static str]> {
    Some(match name {
        "margin" => &["margin-top", "margin-right", "margin-bottom", "margin-left"],
        "padding" => &["padding-top", "padding-right", "padding-bottom", "padding-left"],
        "inset" => &["top", "right", "bottom", "left"],
        "border-color" => &["border-top-color", "border-right-color", "border-bottom-color", "border-left-color"],
        "border-width" => &["border-top-width", "border-right-width", "border-bottom-width", "border-left-width"],
        "border" => &[
            "border-top-color",
            "border-right-color",
            "border-bottom-color",
            "border-left-color",
            "border-top-width",
            "border-right-width",
            "border-bottom-width",
            "border-left-width",
        ],
        "border-radius" => {
            &["border-top-left-radius", "border-top-right-radius", "border-bottom-right-radius", "border-bottom-left-radius"]
        }
        "outline" => &["outline-color", "outline-width"],
        "background" => &["background-color", "background-position"],
        "flex" => &["flex-grow", "flex-shrink", "flex-basis"],
        "gap" => &["row-gap", "column-gap"],
        "font" => &["font-size"],
        "text-decoration" => &["text-decoration-color"],
        "-webkit-transform" => &["transform"],
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse_stylesheet;
    use crate::style::{StyleContext, compute_styles};

    fn motion(css: &str) -> Arc<Motion> {
        let doc = oxide_html::parse("<div></div>");
        let styles = compute_styles(&doc, &[&parse_stylesheet(&format!("div {{ {css} }}"))], &StyleContext::default());
        styles.get(doc.find_element("div").unwrap()).unwrap().motion.clone().into_arc()
    }

    #[test]
    fn shorthands_and_longhands_parse() {
        let m = motion("transition: opacity 200ms ease-in 0.1s, transform 1s");
        assert_eq!(&*m.transition_property, ["opacity", "transform"]);
        assert_eq!((&*m.transition_duration, &*m.transition_delay), (&[0.2, 1.0][..], &[0.1, 0.0][..]));
        assert_eq!(&*m.transition_easing, [Easing::Bezier([0.42, 0.0, 1.0, 1.0]), Easing::EASE]);
        let m = motion("animation: 2s linear 1s infinite alternate both paused fadeIn, 1s steps(2) none");
        let all: Vec<Animation> = m.animations().collect();
        let want = Animation {
            name: "fadeIn".into(),
            duration: 2.0,
            delay: 1.0,
            iterations: f64::INFINITY,
            direction: Direction::Alternate,
            fill: Fill::Both,
            easing: Easing::Linear,
            paused: true,
        };
        assert_eq!(all, [want]);
        let m = motion("transition-duration: 300ms; transition-property: none");
        assert!(m.transition_property.is_empty() && m.is_static());
        assert!(Motion::default().is_static());
    }

    #[test]
    fn lists_start_over_and_later_entries_win() {
        let m = motion("transition-property: all, margin, width; transition-duration: 1s, 2s");
        let t = m.transitioned();
        let last = |p: Prop| t.iter().rev().find(|t| t.prop == p).unwrap().duration;
        assert_eq!((last(Prop::Opacity), last(Prop::MarginLeft), last(Prop::Width)), (1.0, 2.0, 1.0));
    }
}
