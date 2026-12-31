//! Values that change over time: CSS transitions, `@keyframes` animations and
//! `element.animate()`.
//!
//! The browser process keeps each page's [`Timeline`]. After every restyle it finds what
//! starts and what is over, and hands out the [`Animations`] that run, which come with
//! each snapshot of the page. Whoever needs a style as it is now takes the computed one
//! and asks for it at that moment ([`Animations::style`]): the painter for `transform`
//! and `opacity` (each frame, without a new layout), the layout for everything else, and
//! the page's own process, which gets a copy, for `getComputedStyle`.
//!
//! Times are in seconds on this process's [`clock`].

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::mem::size_of;
use std::sync::{Arc, LazyLock};
use std::time::Instant;

use oxide_html::{Document, NodeId};
use serde::{Deserialize, Serialize};

use crate::easing::Easing;
use crate::motion::{Direction, Fill};
use crate::paint::Shadow;
use crate::parser::Declaration;
use crate::style::{ComputedStyle, Display, Styles, StylesOrigin, Visibility};
use crate::transform::{Functions, Transform};
use crate::usual::Usual;
use crate::values::{ColorValue, LengthPercentage as LP, LengthPercentageAuto as LPA, MAX_LENGTH, Rgba, clamp_length};

/// Seconds since this process first asked.
pub fn clock() -> f64 {
    static START: LazyLock<Instant> = LazyLock::new(Instant::now);
    START.elapsed().as_secs_f64()
}

/// A property's value, as far as it can be mixed with another.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Val {
    Number(f32),
    Color(ColorValue),
    Length(LP),
    Size(LPA),
    Most(Option<LP>),
    Position((LP, LP)),
    Transform(Option<Functions>),
    Rotate(Option<f32>),
    Translate(Option<(LP, LP)>),
    Scale(Option<(f32, f32)>),
    Shadows(Arc<[Shadow]>),
    Visibility(Visibility),
}

/// The most shadows a box has that a page says it has seen.
const MAX_SHADOWS: usize = crate::paint::MAX_PARTS;

impl Val {
    /// What it takes besides its own size, in bytes.
    pub fn size(&self) -> usize {
        match self {
            Val::Shadows(s) => std::mem::size_of_val(&**s),
            Val::Transform(Some(t)) => t.size(),
            _ => 0,
        }
    }

    /// Whether a style could have it (another process may say anything).
    pub fn is_sound(&self) -> bool {
        let n = |v: f32| v.abs() <= 1e12;
        let l = |v: LP| v.px.abs() <= MAX_LENGTH && v.percent.abs() <= MAX_LENGTH;
        match self {
            Val::Number(v) => n(*v),
            Val::Color(_) | Val::Visibility(_) => true,
            Val::Length(v) => l(*v),
            Val::Size(v) => v.lp().is_none_or(l),
            Val::Most(v) => v.is_none_or(l),
            Val::Position((x, y)) => l(*x) && l(*y),
            Val::Transform(t) => t.as_ref().is_none_or(Functions::is_sound),
            Val::Rotate(a) => a.is_none_or(n),
            Val::Translate(t) => t.is_none_or(|(x, y)| l(x) && l(y)),
            Val::Scale(s) => s.is_none_or(|(x, y)| n(x) && n(y)),
            Val::Shadows(s) => {
                s.len() <= MAX_SHADOWS && s.iter().all(|s| [s.x, s.y, s.blur, s.spread].into_iter().all(|v| v.abs() <= MAX_LENGTH))
            }
        }
    }
}

/// A field of a style that has a [`Val`].
trait Field: Sized {
    fn val(&self) -> Val;
    fn of(v: Val) -> Option<Self>;
}

macro_rules! fields {
    ($($t:ty => $v:ident),* $(,)?) => {
        $(impl Field for $t {
            fn val(&self) -> Val {
                Val::$v(self.clone())
            }
            fn of(v: Val) -> Option<Self> {
                if let Val::$v(v) = v { Some(v) } else { None }
            }
        })*
    };
}

fields!(
    f32 => Number, ColorValue => Color, LP => Length, LPA => Size, Option<LP> => Most, (LP, LP) => Position,
    Option<Functions> => Transform, Option<f32> => Rotate, Option<(LP, LP)> => Translate, Option<(f32, f32)> => Scale, Visibility => Visibility,

);

impl Field for Usual<[Shadow]> {
    fn val(&self) -> Val {
        Val::Shadows(self.shared())
    }

    fn of(v: Val) -> Option<Self> {
        if let Val::Shadows(s) = v { Some(Usual::new(s)) } else { None }
    }
}

impl Field for Rgba {
    fn val(&self) -> Val {
        Val::Color(ColorValue::Rgba(*self))
    }

    fn of(v: Val) -> Option<Self> {
        if let Val::Color(ColorValue::Rgba(c)) = v { Some(c) } else { None }
    }
}

macro_rules! props {
    ($($p:ident $name:literal $($f:ident $([$i:literal])?).+;)*) => {
        /// The properties that animate.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
        pub enum Prop {
            $($p),*
        }

        impl Prop {
            pub const ALL: &'static [Prop] = &[$(Prop::$p),*];

            pub fn name(self) -> &'static str {
                match self {
                    $(Prop::$p => $name),*
                }
            }

            pub fn get(self, s: &ComputedStyle) -> Val {
                match self {
                    $(Prop::$p => s.$($f $([$i])?).+.val()),*
                }
            }

            pub fn put(self, s: &mut ComputedStyle, v: Val) {
                match self {
                    $(Prop::$p => if let Some(v) = Field::of(v) { s.$($f $([$i])?).+ = v; }),*
                }
            }
        }
    };
}

props! {
    Opacity "opacity" opacity;
    Transform "transform" transform;
    Translate "translate" translate;
    Rotate "rotate" rotate;
    Scale "scale" scale;
    TransformOrigin "transform-origin" transform_origin;
    Color "color" color;
    BackgroundColor "background-color" background_color;
    BackgroundPosition "background-position" background_position.first;
    Width "width" width;
    Height "height" height;
    MinWidth "min-width" min_width;
    MinHeight "min-height" min_height;
    MaxWidth "max-width" max_width;
    MaxHeight "max-height" max_height;
    Top "top" inset.top;
    Right "right" inset.right;
    Bottom "bottom" inset.bottom;
    Left "left" inset.left;
    MarginTop "margin-top" margin.top;
    MarginRight "margin-right" margin.right;
    MarginBottom "margin-bottom" margin.bottom;
    MarginLeft "margin-left" margin.left;
    PaddingTop "padding-top" padding.top;
    PaddingRight "padding-right" padding.right;
    PaddingBottom "padding-bottom" padding.bottom;
    PaddingLeft "padding-left" padding.left;
    BorderTopColor "border-top-color" border_color.top;
    BorderRightColor "border-right-color" border_color.right;
    BorderBottomColor "border-bottom-color" border_color.bottom;
    BorderLeftColor "border-left-color" border_color.left;
    BorderTopWidth "border-top-width" border_width.top;
    BorderRightWidth "border-right-width" border_width.right;
    BorderBottomWidth "border-bottom-width" border_width.bottom;
    BorderLeftWidth "border-left-width" border_width.left;
    BorderTopLeftRadius "border-top-left-radius" border_radius[0];
    BorderTopRightRadius "border-top-right-radius" border_radius[1];
    BorderBottomRightRadius "border-bottom-right-radius" border_radius[2];
    BorderBottomLeftRadius "border-bottom-left-radius" border_radius[3];
    OutlineColor "outline-color" outline_color;
    OutlineWidth "outline-width" outline_width;
    OutlineOffset "outline-offset" outline_offset;
    TextDecorationColor "text-decoration-color" text_decoration_color;
    Visibility "visibility" visibility;
    FontSize "font-size" font_size;
    LetterSpacing "letter-spacing" letter_spacing;
    WordSpacing "word-spacing" word_spacing;
    TextIndent "text-indent" text_indent;
    BoxShadow "box-shadow" box_shadow;
    FlexGrow "flex-grow" flex_grow;
    FlexShrink "flex-shrink" flex_shrink;
    FlexBasis "flex-basis" flex_basis;
    RowGap "row-gap" row_gap;
    ColumnGap "column-gap" column_gap;
}

impl Prop {
    pub fn from_name(name: &str) -> Option<Prop> {
        static NAMES: LazyLock<HashMap<&str, Prop>> = LazyLock::new(|| Prop::ALL.iter().map(|p| (p.name(), *p)).collect());
        NAMES.get(name).copied()
    }

    /// Painted at each frame's value, without a new layout.
    pub fn is_composited(self) -> bool {
        matches!(self, Prop::Opacity | Prop::Transform | Prop::Translate | Prop::Rotate | Prop::Scale)
    }

    fn is_inherited(self) -> bool {
        matches!(self, Prop::Color | Prop::Visibility | Prop::FontSize | Prop::LetterSpacing | Prop::WordSpacing | Prop::TextIndent)
    }

    /// Changes only what a box looks like, not where anything is.
    fn only_paints(self) -> bool {
        use Prop::*;
        matches!(
            self,
            Color
                | BackgroundColor
                | BackgroundPosition
                | BorderTopColor
                | BorderRightColor
                | BorderBottomColor
                | BorderLeftColor
                | BorderTopLeftRadius
                | BorderTopRightRadius
                | BorderBottomRightRadius
                | BorderBottomLeftRadius
                | OutlineColor
                | OutlineWidth
                | OutlineOffset
                | TextDecorationColor
                | Visibility
                | BoxShadow
        ) || self.is_composited()
    }

    /// Easing may overshoot: what it makes of values that have a limit.
    fn within_limits(self, v: Val) -> Val {
        use Prop::*;
        let positive = matches!(
            self,
            Width
                | Height
                | MinWidth
                | MinHeight
                | MaxWidth
                | MaxHeight
                | PaddingTop
                | PaddingRight
                | PaddingBottom
                | PaddingLeft
                | BorderTopWidth
                | BorderRightWidth
                | BorderBottomWidth
                | BorderLeftWidth
                | BorderTopLeftRadius
                | BorderTopRightRadius
                | BorderBottomRightRadius
                | BorderBottomLeftRadius
                | OutlineWidth
                | FontSize
                | FlexGrow
                | FlexShrink
                | FlexBasis
                | RowGap
                | ColumnGap
        );
        let up = |l: LP| if l.percent == 0.0 { LP::px(l.px.max(0.0)) } else { l };
        match v {
            Val::Number(n) if self == Opacity => Val::Number(n.clamp(0.0, 1.0)),
            Val::Number(n) if self == FontSize => Val::Number(n.clamp(0.0, 10_000.0)),
            Val::Number(n) if positive => Val::Number(n.max(0.0)),
            Val::Length(l) if positive => Val::Length(up(l)),
            Val::Size(LPA::Lp(l)) if positive => Val::Size(LPA::Lp(up(l))),
            Val::Most(Some(l)) if positive => Val::Most(Some(up(l))),
            v => v,
        }
    }
}

fn mix_number(a: f32, b: f32, t: f64) -> f32 {
    let v = (a as f64 + (b as f64 - a as f64) * t) as f32;
    if v.is_finite() { v } else { b }
}

fn mix_length(a: LP, b: LP, t: f64) -> LP {
    LP { px: clamp_length(mix_number(a.px, b.px, t)), percent: clamp_length(mix_number(a.percent, b.percent, t)) }
}

/// Mixes colours with their alpha multiplied in, as CSS does.
fn mix_color(a: Rgba, b: Rgba, t: f64) -> Rgba {
    let (aa, ba) = (a.a as f64 / 255.0, b.a as f64 / 255.0);
    let alpha = (aa + (ba - aa) * t).clamp(0.0, 1.0);
    if alpha <= 0.0 {
        return Rgba::TRANSPARENT;
    }
    let channel = |a: u8, b: u8| {
        let (a, b) = (a as f64 * aa, b as f64 * ba);
        ((a + (b - a) * t) / alpha).round().clamp(0.0, 255.0) as u8
    };
    Rgba { r: channel(a.r, b.r), g: channel(a.g, b.g), b: channel(a.b, b.b), a: (alpha * 255.0).round() as u8 }
}

/// The value `t` of the way from `a` to `b` (`None`: there is nothing between them).
/// `current` is what `currentcolor` is.
pub fn mix(a: &Val, b: &Val, t: f64, current: Rgba) -> Option<Val> {
    let color = |c: ColorValue| if let ColorValue::Rgba(c) = c { c } else { current };
    let pair = |a: (LP, LP), b: (LP, LP)| (mix_length(a.0, b.0, t), mix_length(a.1, b.1, t));
    Some(match (a, b) {
        (a, b) if a == b => a.clone(),
        (Val::Number(a), Val::Number(b)) => Val::Number(mix_number(*a, *b, t)),
        (Val::Color(a), Val::Color(b)) => Val::Color(ColorValue::Rgba(mix_color(color(*a), color(*b), t))),
        (Val::Length(a), Val::Length(b)) => Val::Length(mix_length(*a, *b, t)),
        (Val::Size(LPA::Lp(a)), Val::Size(LPA::Lp(b))) => Val::Size(LPA::Lp(mix_length(*a, *b, t))),
        (Val::Most(Some(a)), Val::Most(Some(b))) => Val::Most(Some(mix_length(*a, *b, t))),
        (Val::Position(a), Val::Position(b)) => Val::Position(pair(*a, *b)),
        (Val::Transform(a), Val::Transform(b)) => Val::Transform(Some(Functions::mix(a.as_ref(), b.as_ref(), t))),
        (Val::Rotate(a), Val::Rotate(b)) => Val::Rotate(Some(mix_number(a.unwrap_or(0.0), b.unwrap_or(0.0), t))),
        (Val::Translate(a), Val::Translate(b)) => {
            let none = (LP::ZERO, LP::ZERO);
            Val::Translate(Some(pair(a.unwrap_or(none), b.unwrap_or(none))))
        }
        (Val::Scale(a), Val::Scale(b)) => {
            let (a, b) = (a.unwrap_or((1.0, 1.0)), b.unwrap_or((1.0, 1.0)));
            Val::Scale(Some((mix_number(a.0, b.0, t), mix_number(a.1, b.1, t))))
        }
        (Val::Shadows(a), Val::Shadows(b)) => {
            let blank =
                |of: &Shadow| Shadow { x: 0.0, y: 0.0, blur: 0.0, spread: 0.0, color: ColorValue::Rgba(Rgba::TRANSPARENT), ..of.clone() };
            let mut out = Vec::new();
            for i in 0..a.len().max(b.len()) {
                // A list that is shorter goes on with shadows that can't be seen.
                let (x, y) = match (a.get(i), b.get(i)) {
                    (Some(x), Some(y)) => (x.clone(), y.clone()),
                    (Some(x), None) => (x.clone(), blank(x)),
                    (None, Some(y)) => (blank(y), y.clone()),
                    (None, None) => break,
                };
                if x.inset != y.inset {
                    return None;
                }
                out.push(Shadow {
                    x: mix_number(x.x, y.x, t),
                    y: mix_number(x.y, y.y, t),
                    blur: mix_number(x.blur, y.blur, t).max(0.0),
                    spread: mix_number(x.spread, y.spread, t),
                    color: ColorValue::Rgba(mix_color(color(x.color), color(y.color), t)),
                    inset: x.inset,
                });
            }
            Val::Shadows(out.into())
        }
        // Seen all the way, except at the very end that isn't.
        (Val::Visibility(a), Val::Visibility(b)) if *a == Visibility::Visible || *b == Visibility::Visible => {
            let visible = (t > 0.0 || *a == Visibility::Visible) && (t < 1.0 || *b == Visibility::Visible);
            Val::Visibility(if visible {
                Visibility::Visible
            } else if t >= 1.0 {
                *b
            } else {
                *a
            })
        }
        _ => return None,
    })
}

/// What animates: an element, or its generated content.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Target {
    pub node: NodeId,
    pub part: Part,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Part {
    Element,
    Before,
    After,
}

impl Styles {
    pub fn of(&self, target: Target) -> Option<&Arc<ComputedStyle>> {
        target.style(self)
    }
}

impl Default for Timing {
    fn default() -> Self {
        let (direction, fill) = (Direction::Normal, Fill::None);
        Timing { delay: 0.0, duration: 0.0, iterations: 1.0, iteration_start: 0.0, direction, fill, easing: Easing::Linear }
    }
}

impl Target {
    pub fn element(node: NodeId) -> Self {
        Target { node, part: Part::Element }
    }

    fn style(self, styles: &Styles) -> Option<&Arc<ComputedStyle>> {
        match self.part {
            Part::Element => styles.get_arc(self.node),
            Part::Before => styles.before(self.node),
            Part::After => styles.after(self.node),
        }
    }
}

/// Put into the styles for a layout ([`Animations::laid_out`]): the painter moves and
/// fades this box by itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Composited {
    pub target: Target,
    pub moves: bool,
    pub fades: bool,
    /// It isn't always upright and the right way round.
    pub turns: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Timing {
    /// Seconds.
    pub delay: f64,
    pub duration: f64,
    pub iterations: f64,
    pub iteration_start: f64,
    pub direction: Direction,
    pub fill: Fill,
    /// Over each whole iteration.
    pub easing: Easing,
}

/// The next moment after `now` on a clock that ticks every `step` seconds: the same for all that
/// keep to it, so that ten dots take no more frames than one.
pub fn calmly(now: f64, step: f64) -> f64 {
    let next = ((now / step).floor() + 1.0) * step;
    if next > now { next } else { now + step }
}

/// Longer than any page is open: times stay in range.
const LONGEST: f64 = 1e9;

impl Timing {
    fn active(&self) -> f64 {
        if self.duration <= 0.0 || self.iterations <= 0.0 { 0.0 } else { self.duration * self.iterations }
    }

    fn end(&self) -> f64 {
        self.delay + self.active()
    }

    fn phase(&self, t: f64) -> Phase {
        if t < self.delay {
            Phase::Before
        } else if t >= self.end() {
            Phase::After
        } else {
            Phase::Active
        }
    }

    /// How far it is at local time `t`, 0 to 1 before easing overshoots (`None`: it has no
    /// effect then).
    fn progress(&self, t: f64) -> Option<f64> {
        let (phase, active) = (self.phase(t), self.active());
        let time = match phase {
            Phase::Before if matches!(self.fill, Fill::Backwards | Fill::Both) => 0.0,
            Phase::Active => t - self.delay,
            Phase::After if matches!(self.fill, Fill::Forwards | Fill::Both) => active,
            _ => return None,
        };
        let overall = if self.duration > 0.0 {
            time / self.duration
        } else if phase == Phase::Before {
            0.0
        } else {
            self.iterations
        } + self.iteration_start;
        // The end of an iteration is that, not the start of the next.
        let last = phase == Phase::After && self.iterations > 0.0;
        let (mut within, mut round) = if overall.is_finite() { (overall.fract(), overall.floor()) } else { (0.0, 0.0) };
        if last && within == 0.0 && overall > 0.0 {
            (within, round) = (1.0, round - 1.0);
        }
        let back = match self.direction {
            Direction::Normal => false,
            Direction::Reverse => true,
            Direction::Alternate => round % 2.0 == 1.0,
            Direction::AlternateReverse => round % 2.0 == 0.0,
        };
        Some(self.easing.at(if back { 1.0 - within } else { within }))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
enum Phase {
    #[default]
    Before,
    Active,
    After,
}

/// Where a value has to be (`None`: what it is without the animation) and how it goes on.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Stop {
    at: f64,
    value: Option<Val>,
    easing: Easing,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Track {
    prop: Prop,
    stops: Vec<Stop>,
}

impl Track {
    fn value(&self, progress: f64, base: &Val, current: Rgba) -> Option<Val> {
        let next = self.stops.partition_point(|s| s.at <= progress).clamp(1, self.stops.len().checked_sub(1)?);
        let (a, b) = (&self.stops[next - 1], &self.stops[next]);
        let t = if b.at > a.at { (progress - a.at) / (b.at - a.at) } else { 1.0 };
        let t = a.easing.at(t);
        let (from, to) = (a.value.as_ref().unwrap_or(base), b.value.as_ref().unwrap_or(base));
        let v = mix(from, to, t, current).unwrap_or_else(|| if t < 0.5 { from.clone() } else { to.clone() });
        Some(self.prop.within_limits(v))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
enum Kind {
    /// To what the style says. `turned` is where one that was turned around came from,
    /// and `share` how much of a whole transition it is.
    Transition {
        turned: Val,
        share: f64,
    },
    Keyframes {
        name: String,
    },
    /// `element.animate()`; the page's number for it.
    Script {
        id: u32,
    },
}

/// One animation of one element.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Effect {
    kind: Kind,
    timing: Timing,
    /// When its local time was 0.
    start: f64,
    /// Its local time, if it is paused.
    held: Option<f64>,
    rate: f64,
    tracks: Vec<Track>,
    /// As far as events were sent.
    phase: Phase,
    /// A script plays it now, not the style.
    by_script: bool,
    /// A script cancelled it: it does nothing until its style no longer names it.
    gone: bool,
}

impl Effect {
    /// The memory it takes, about. (What copies share here is counted for each: in the
    /// page's process they don't.)
    fn size(&self) -> usize {
        let name = match &self.kind {
            Kind::Keyframes { name } => name.len(),
            Kind::Transition { turned, .. } => turned.size(),
            Kind::Script { .. } => 0,
        };
        let stop = |s: &Stop| size_of::<Stop>() + s.value.as_ref().map_or(0, Val::size) + s.easing.size();
        let track = |t: &Track| size_of::<Track>() + t.stops.iter().map(stop).sum::<usize>();
        size_of::<Self>() + name + self.timing.easing.size() + self.tracks.iter().map(track).sum::<usize>()
    }

    fn local(&self, now: f64) -> f64 {
        self.held.unwrap_or((now - self.start) * self.rate)
    }

    fn progress(&self, now: f64) -> Option<f64> {
        if self.gone {
            return None;
        }

        self.timing.progress(self.local(now))
    }

    /// The next time it starts or ends; now, while it runs. `None`: it stays as it is.
    fn next_change(&self, now: f64) -> Option<f64> {
        if self.held.is_some() || self.rate == 0.0 || self.gone {
            return None;
        }
        let when = |local: f64| self.start + local / self.rate;
        match (self.timing.phase(self.local(now)), self.rate > 0.0) {
            (Phase::Active, _) => Some(now),
            (Phase::Before, true) => Some(when(self.timing.delay)),
            (Phase::After, false) => Some(when(self.timing.end())),
            _ => None,
        }
    }

    fn is_endless(&self) -> bool {
        self.timing.iterations.is_infinite()
    }

    /// Whether it changes anything between two moments.
    fn changes(&self, from: f64, to: f64) -> bool {
        self.progress(from) != self.progress(to)
    }

    fn has(&self, which: impl Fn(Prop) -> bool) -> bool {
        self.tracks.iter().any(|t| which(t.prop))
    }

    /// Changes `s` to what it is now.
    fn apply(&self, now: f64, s: &mut ComputedStyle, which: &impl Fn(Prop) -> bool) {
        let Some(p) = self.progress(now) else { return };
        for t in self.tracks.iter().filter(|t| which(t.prop)) {
            if let Some(v) = t.value(p, &t.prop.get(s), s.color) {
                t.prop.put(s, v);
            }
        }
    }
}

/// `element.animate()`, as a page's process describes it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScriptEffect {
    pub id: u32,
    pub node: NodeId,
    pub part: Part,
    pub timing: Timing,
    /// Its current local time, and whether that stands still.
    pub time: f64,
    pub paused: bool,
    pub rate: f64,
    /// Offsets (in order), declarations and easing.
    pub frames: Vec<(f64, String, Easing)>,
}

/// The most animations one page has, and the bytes they take. The rest jump to their end.
pub const MAX_EFFECTS: usize = 10_000;
const MAX_SIZE: usize = 64 << 20;
/// The most that is done for them when the styles change, in component values read (some
/// 20 to 50 ns each). A page chooses how many elements have how many animations of how many
/// frames, and how long a value its `var()`s make: this is for all of that together.
const MAX_WORK: usize = 16 << 20;
/// What a frame costs before anything is read.
const FRAME_WORK: usize = 32;
const MAX_FRAMES: usize = 1000;
/// The text of the events nobody has taken yet.
const MAX_EVENT_TEXT: usize = 4 << 20;

/// What is left of these limits.
struct Room {
    work: usize,
    size: usize,
    effects: usize,
}

impl Room {
    /// Takes `effects` in, if they fit.
    fn hold<'e>(&mut self, effects: impl Iterator<Item = &'e Effect> + Clone) -> bool {
        let count = effects.clone().count();
        if self.work == 0 || count > self.effects {
            return false;
        }
        let size = effects.map(Effect::size).sum();
        let Some(left) = self.size.checked_sub(size) else { return false };
        self.size = left;
        self.effects -= count;
        true
    }

    fn spend(&mut self, work: usize) {
        self.work = self.work.saturating_sub(work);
    }
}

impl ScriptEffect {
    /// The memory its description takes, about.
    pub fn size(&self) -> usize {
        let frame = |(_, css, easing): &(f64, String, Easing)| 64 + css.len() + easing.size();
        size_of::<Self>() + self.timing.easing.size() + self.frames.iter().map(frame).sum::<usize>()
    }

    /// Lets so many seconds pass, as far as [`Self::is_valid`] allows.
    pub fn pass(&mut self, seconds: f64) {
        if !self.paused {
            self.time = (self.time + seconds * self.rate).clamp(-LONGEST, LONGEST);
        }
    }

    /// Whether the numbers are any a page could mean.
    pub fn is_valid(&self) -> bool {
        let t = &self.timing;
        let easings = self.frames.iter().map(|f| &f.2).chain([&t.easing]);
        let sound = |e: &Easing| match e {
            Easing::Linear => true,
            Easing::Bezier(p) => p.iter().all(|v| v.is_finite()) && (0.0..=1.0).contains(&p[0]) && (0.0..=1.0).contains(&p[2]),
            Easing::Steps(n, ..) => *n > 0,
            Easing::Points(p) => p.len() >= 2 && p.iter().all(|(x, y)| x.is_finite() && y.is_finite()),
        };
        let small = |v: f64| v.abs() <= LONGEST;
        [t.delay, t.duration, t.iteration_start, self.time, self.rate].into_iter().all(small)
            && t.duration >= 0.0
            && t.iterations >= 0.0
            && t.iteration_start >= 0.0
            && self.frames.len() <= MAX_FRAMES
            && self.frames.iter().all(|f| (0.0..=1.0).contains(&f.0))
            && self.frames.windows(2).all(|w| w[0].0 <= w[1].0)
            && easings.into_iter().all(sound)
    }
}

/// The most that what one page's scripts animate takes ([`ScriptEffect::size`]).
pub const MAX_SCRIPT_SIZE: usize = 16 << 20;

/// Values elements had when a script last looked, for the transitions from there.
pub type Seen = Vec<(NodeId, Vec<(Prop, Val)>)>;

/// The animations of a page, by what they animate.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Animations {
    by_target: HashMap<Target, Vec<Effect>>,
}

/// How the painter shows a [`Composited`] box now.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Shown {
    pub transform: Transform,
    pub origin: (LP, LP),
    pub opacity: f32,
}

impl Animations {
    pub fn is_empty(&self) -> bool {
        self.by_target.is_empty()
    }

    /// The style of `target` now, if anything changes `base`.
    pub fn style(&self, target: Target, base: &ComputedStyle, now: f64) -> Option<ComputedStyle> {
        let effects = self.by_target.get(&target)?;
        let mut s = base.clone();
        effects.iter().for_each(|e| e.apply(now, &mut s, &|_| true));
        Some(s)
    }

    /// Everything's style now. `for_layout`: `transform` and `opacity` keep their base
    /// values, marked for the painter ([`Composited`]).
    fn sampled(&self, doc: &Document, styles: &Arc<Styles>, now: f64, for_layout: bool) -> Arc<Styles> {
        if self.is_empty() {
            return styles.clone();
        }
        let mut out = (**styles).clone();
        // Outer elements first: what they pass on is there when inner ones start from it.
        let mut targets: Vec<(u16, Target)> = self.by_target.keys().filter_map(|t| Some((t.style(styles)?.depth, *t))).collect();
        targets.sort_unstable();
        for (_, target) in targets {
            let (Some(base), Some(style)) = (target.style(styles), target.style(&out)) else { continue };
            let effects = &self.by_target[&target];
            let mut s = (**style).clone();
            effects.iter().for_each(|e| e.apply(now, &mut s, &|p| !for_layout || !p.is_composited()));
            if for_layout {
                // Not those that are over and left nothing.
                let live = |e: &&Effect| e.progress(now).is_some() || e.next_change(now).is_some();
                let any = |which: fn(Prop) -> bool| effects.iter().filter(live).any(|e| e.has(which));
                let (fades, moves) = (any(|p| p == Prop::Opacity), any(|p| p.is_composited() && p != Prop::Opacity));
                let stops = effects.iter().flat_map(|e| &e.tracks).flat_map(|t| &t.stops).filter_map(|s| s.value.as_ref());
                let turns = moves
                    && (s.whole_transform().is_some_and(|t| !t.is_upright())
                        || stops.into_iter().any(|v| match v {
                            Val::Transform(Some(t)) => t.turns(),
                            Val::Rotate(a) => a.is_some_and(|a| a != 0.0),
                            Val::Scale(Some((x, y))) => *x < 0.0 || *y < 0.0,
                            _ => false,
                        }));
                s.composited = (moves || fades).then_some(Composited { target, moves, fades, turns });
            }
            let passed_on: Vec<(Prop, Val, Val)> = Prop::ALL
                .iter()
                .filter(|p| p.is_inherited() && effects.iter().any(|e| e.has(|q| q == **p)))
                .map(|p| (*p, p.get(base), p.get(&s)))
                .filter(|(_, from, to)| from != to)
                .collect();
            out.put(target, Arc::new(s));
            if !passed_on.is_empty() && target.part == Part::Element {
                pass_on(doc, &mut out, target.node, &passed_on);
            }
        }
        Arc::new(out)
    }

    /// Styles for a layout that is painted with [`Self::shown`].
    pub fn laid_out(&self, doc: &Document, styles: &Arc<Styles>, now: f64) -> Arc<Styles> {
        self.sampled(doc, styles, now, true)
    }

    /// Styles as they are now, all of them.
    pub fn current(&self, doc: &Document, styles: &Arc<Styles>, now: f64) -> Arc<Styles> {
        self.sampled(doc, styles, now, false)
    }

    /// Whether a layout made at `then` is out of date. `seen` says whether an element is
    /// in view: elsewhere, what only changes looks can wait.
    pub fn moved_on(&self, then: f64, now: f64, seen: impl Fn(NodeId) -> bool) -> bool {
        self.by_target.iter().any(|(t, effects)| {
            effects.iter().any(|e| {
                e.has(|p| !p.is_composited())
                    && e.changes(then, now)
                    && (e.has(|p| !p.only_paints()) || e.phase_differs(then, now) || seen(t.node))
            })
        })
    }

    /// When the layout is next out of date: now, while something runs that needs one. `seen`
    /// says how often an element is worth painting anew for something that never ends and only
    /// changes looks ([`calmly`]'s step, 0 for as often as can be); `None`: it is out of view.
    pub fn next_layout(&self, now: f64, seen: impl Fn(NodeId) -> Option<f64>) -> Option<f64> {
        let mut next: Option<f64> = None;
        for (t, effects) in &self.by_target {
            for e in effects.iter().filter(|e| e.has(|p| !p.is_composited())) {
                let Some(mut at) = e.next_change(now) else { continue };
                if at <= now && !e.has(|p| !p.only_paints()) {
                    match seen(t.node) {
                        // Out of sight: only its end counts.
                        None => at = e.start + e.timing.end() / e.rate,
                        Some(step) if step > 0.0 && e.is_endless() => at = calmly(now, step),
                        Some(_) => {}
                    }
                }
                if at.is_finite() && next.is_none_or(|n| at < n) {
                    next = Some(at);
                }
            }
        }
        next
    }

    /// The style of `target` without its animations.
    pub fn base<'s>(&self, target: Target, styles: &'s Styles) -> Option<&'s ComputedStyle> {
        target.style(styles).map(|s| &**s)
    }

    /// What the painter does with a [`Composited`] box whose style is `base`.
    pub fn shown(&self, target: Target, base: &ComputedStyle, now: f64) -> Shown {
        let mut s;
        let s = match self.by_target.get(&target) {
            Some(effects) => {
                s = base.clone();
                effects.iter().for_each(|e| e.apply(now, &mut s, &|p| p.is_composited()));
                &s
            }
            None => base,
        };
        let transform = s.whole_transform().unwrap_or(Transform::IDENTITY);
        Shown { transform, origin: s.transform_origin, opacity: s.opacity }
    }

    /// The transforms a box goes between, to tell whether it can come into view.
    pub fn places(&self, target: Target, base: &ComputedStyle) -> Vec<Transform> {
        let mut out = vec![base.whole_transform().unwrap_or(Transform::IDENTITY)];
        for e in self.by_target.get(&target).into_iter().flatten() {
            for t in e.tracks.iter().filter(|t| t.prop.is_composited() && t.prop != Prop::Opacity).take(4) {
                for v in t.stops.iter().filter_map(|s| s.value.clone()).take(64) {
                    let mut s = base.clone();
                    t.prop.put(&mut s, v);
                    out.extend(s.whole_transform());
                }
            }
        }
        out
    }

    /// When a [`Composited`] box looks different next: now, while it moves.
    pub fn next_frame(&self, target: Target, now: f64) -> Option<f64> {
        let effects = self.by_target.get(&target)?;
        let times = effects.iter().filter(|e| e.has(Prop::is_composited)).filter_map(|e| e.next_change(now));
        times.min_by(f64::total_cmp).filter(|t| t.is_finite())
    }

    /// Whether all that moves a [`Composited`] box now goes on for ever.
    pub fn is_endless(&self, target: Target, now: f64) -> bool {
        let running = |e: &&Effect| e.has(Prop::is_composited) && e.next_change(now).is_some_and(|at| at <= now);
        self.by_target.get(&target).is_some_and(|all| all.iter().filter(running).all(Effect::is_endless))
    }

    /// For the page's process, whose clock isn't this one: times are how long ago. (What
    /// its scripts animate it knows.)
    pub fn to_send(&self, now: f64) -> Vec<(Target, Vec<Effect>)> {
        let own = |e: &&Effect| !matches!(e.kind, Kind::Script { .. });
        let all = self.by_target.iter().map(|(t, e)| (*t, e.iter().filter(own).cloned().collect::<Vec<_>>()));
        let mut all: Vec<_> = all.filter(|(_, e)| !e.is_empty()).collect();
        all.iter_mut().flat_map(|(_, e)| e).for_each(|e| e.start -= now);
        all.sort_by_key(|(t, _)| *t);
        all
    }

    pub fn received(sent: Vec<(Target, Vec<Effect>)>, now: f64) -> Self {
        let mut by_target: HashMap<Target, Vec<Effect>> = sent.into_iter().collect();
        by_target.values_mut().flatten().for_each(|e| e.start += now);
        Self { by_target }
    }

    /// Puts what scripts animate in place of what they did. `fresh`: they say how
    /// things are at `now`; else those that are known go on. `last` are the styles of the
    /// last time, under the same rules.
    #[allow(clippy::too_many_arguments)]
    fn set_scripts(
        &mut self,
        scripts: &[ScriptEffect],
        fresh: bool,
        doc: &Document,
        styles: &Styles,
        last: Option<&Styles>,
        now: f64,
        room: &mut Room,
    ) {
        let mut before: HashMap<u32, Effect> = HashMap::new();
        self.by_target.retain(|_, effects| {
            effects.retain(|e| match e.kind {
                Kind::Script { id } => {
                    before.insert(id, e.clone());
                    false
                }
                _ => true,
            });
            !effects.is_empty()
        });
        for s in scripts {
            let target = Target { node: s.node, part: s.part };
            let Some(base) = target.style(styles).filter(|_| rendered(doc, styles, target)) else { continue };
            let old = before.remove(&s.id).filter(|_| !fresh);
            let same = last.and_then(|k| target.style(k)).is_some_and(|k| Arc::ptr_eq(k, base));
            let e = match old {
                Some(e) if same => e,
                old => {
                    let start = old.map_or(if s.rate == 0.0 { now } else { now - s.time / s.rate }, |o| o.start);
                    let held = (s.paused || s.rate == 0.0).then_some(s.time);
                    let mut frames = Vec::new();
                    for (at, css, easing) in &s.frames {
                        if room.work == 0 {
                            break;
                        }
                        room.spend(css.len());
                        frames.push((*at, Cow::Owned(crate::parser::parse_style_attribute(css)), easing.clone()));
                    }
                    let tracks = tracks(frames, base, styles, doc, target, room);
                    let kind = Kind::Script { id: s.id };
                    let (timing, phase) = (s.timing.clone(), Phase::default());
                    Effect { kind, timing, start, held, rate: s.rate, tracks, phase, by_script: true, gone: false }
                }
            };
            if !room.hold(std::iter::once(&e)) {
                break;
            }
            self.by_target.entry(target).or_default().push(e);
        }
    }

    /// The targets whose animations aren't the same in `other`.
    pub fn differing(&self, other: &Self) -> Vec<Target> {
        let mine = self.by_target.iter().filter(|(t, e)| other.by_target.get(t) != Some(e));
        mine.map(|(t, _)| *t).chain(other.targets().filter(|t| !self.by_target.contains_key(t))).collect()
    }

    /// Whether `target`, or something around it that it may inherit from, animates.
    pub fn reach(&self, doc: &Document, node: NodeId) -> bool {
        let on = |n: NodeId| {
            [Part::Element, Part::Before, Part::After].iter().any(|p| self.by_target.contains_key(&Target { node: n, part: *p }))
        };
        !self.is_empty() && std::iter::successors(Some(node), |n| crate::style::style_parent(doc, *n)).any(on)
    }

    pub fn targets(&self) -> impl Iterator<Item = Target> + '_ {
        self.by_target.keys().copied()
    }

    fn effects(&self) -> impl Iterator<Item = &Effect> {
        self.by_target.values().flatten()
    }
}

impl Effect {
    fn phase_differs(&self, a: f64, b: f64) -> bool {
        self.timing.phase(self.local(a)) != self.timing.phase(self.local(b))
    }
}

/// Gives the elements in `node` that inherited the first of two values the second.
fn pass_on(doc: &Document, styles: &mut Styles, node: NodeId, values: &[(Prop, Val, Val)]) {
    let change = |s: &ComputedStyle, values: &[(Prop, Val, Val)]| {
        let mut s = s.clone();
        for (p, from, to) in values {
            if p.get(&s) == *from {
                p.put(&mut s, to.clone());
            }
        }
        Arc::new(s)
    };
    let generated = |styles: &mut Styles, node: NodeId, values: &[(Prop, Val, Val)]| {
        for part in [Part::Before, Part::After] {
            let t = Target { node, part };
            if let Some(s) = t.style(styles).map(|s| change(s, values)) {
                styles.put(t, s);
            }
        }
    };
    generated(styles, node, values);
    let mut stack = vec![(node, values.to_vec())];
    while let Some((n, values)) = stack.pop() {
        crate::style::style_children(doc, n, |c| {
            let Some(style) = styles.get_arc(c) else { return };
            // One that has another value set its own.
            let mine: Vec<_> = values.iter().filter(|(p, from, _)| p.get(style) == *from).cloned().collect();
            if mine.is_empty() {
                return;
            }
            let new = change(style, &mine);
            generated(styles, c, &mine);
            styles.put(Target::element(c), new);
            stack.push((c, mine));
        });
    }
}

/// The most elements one update says scripts have looked at.
pub const MAX_SEEN: usize = 5000;
/// And what the lists among their values take.
pub const MAX_SEEN_SIZE: usize = 16 << 20;

/// A script looks at a page whose styles went from `old` to `new` since the last look, or
/// since the browser was told. Notes the values it can see now: the browser starts
/// transitions from them, unless one that `running` has started gets there.
pub fn note_seen(seen: &mut HashMap<NodeId, Vec<(Prop, Val)>>, running: &Animations, doc: &Document, old: &Styles, new: &Styles) {
    let initial = ComputedStyle::initial();
    // (Lists are few: what is known of them is only added up if there are more.)
    let mut room: Option<usize> = None;
    for n in (0..doc.len() as u32).map(NodeId) {
        let Some(now) = new.get_arc(n) else { continue };
        let was = old.get_arc(n);
        if was.is_some_and(|w| Arc::ptr_eq(w, now)) || now.display == Display::None {
            continue;
        }
        if seen.len() >= MAX_SEEN && !seen.contains_key(&n) {
            return;
        }
        let shown = was.is_none_or(|w| w.display == Display::None);
        let before = was.map_or(&initial, |w| &**w);
        let effects = running.by_target.get(&Target::element(n));
        let starts = |p: Prop| effects.is_some_and(|e| e.iter().any(|e| matches!(e.kind, Kind::Transition { .. }) && e.has(|q| q == p)));
        let changed = Prop::ALL.iter().filter(|p| !starts(**p)).map(|p| (*p, p.get(now))).filter(|(p, v)| p.get(before) != *v);
        // (What the browser wouldn't take ends the page.)
        let mut changed: Vec<_> = changed.filter(|(_, v)| v.is_sound()).collect();
        changed.retain(|(_, v)| {
            let size = v.size();
            if size == 0 {
                return true;
            }
            let known = || seen.values().flatten().map(|(_, v)| v.size()).sum();
            let left = room.get_or_insert_with(|| MAX_SEEN_SIZE.saturating_sub(known())).checked_sub(size);
            room = left.or(room);
            left.is_some()
        });
        if changed.is_empty() && !shown {
            continue;
        }
        let known = seen.entry(n).or_default();
        for (p, v) in changed {
            match known.iter_mut().find(|k| k.0 == p) {
                Some(k) => k.1 = v,
                None => known.push((p, v)),
            }
        }
    }
}

/// Something a page hears of.
#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    pub target: Target,
    pub kind: &'static str,
    /// The property, or the name of the `@keyframes`.
    pub name: String,
    pub elapsed: f64,
}

type Named = HashMap<String, Arc<[crate::parser::Keyframe]>>;

/// The `@keyframes` of a page, and those of each shadow tree (by its root).
#[derive(Debug, Default)]
pub(crate) struct Keyframes {
    pub page: Named,
    pub shadow: HashMap<NodeId, Named>,
}

impl Keyframes {
    /// Those an element means by a name: of the shadow tree it has (`:host` rules are
    /// there), then of the one it is in, and so on outwards.
    fn get(&self, doc: &Document, node: NodeId, name: &str) -> Option<&Arc<[crate::parser::Keyframe]>> {
        if self.shadow.is_empty() {
            return self.page.get(name);
        }
        let of = |root: NodeId| self.shadow.get(&root)?.get(name);
        if let Some(k) = doc.shadow_root(node).and_then(of) {
            return Some(k);
        }
        let mut root = doc.tree_root(node);
        while let Some(host) = doc.shadow_host(root) {
            if let Some(k) = of(root) {
                return Some(k);
            }
            root = doc.tree_root(host);
        }
        self.page.get(name)
    }
}

/// What a script does to one of the page's transitions or animations.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Control {
    pub target: Target,
    /// A transition of the property `name`, or the `@keyframes` of that name.
    pub transition: bool,
    pub name: String,
    /// Its local time from now on, in seconds (`None`: it is gone).
    pub time: Option<f64>,
    pub paused: bool,
    pub rate: f64,
}

impl Control {
    /// Whether the numbers are any a page could mean.
    pub fn is_valid(&self) -> bool {
        self.rate.abs() <= LONGEST && self.time.is_none_or(|t| t.abs() <= LONGEST)
    }

    fn is_for(&self, e: &Effect) -> bool {
        match &e.kind {
            Kind::Transition { .. } => self.transition && e.tracks[0].prop.name() == self.name,
            Kind::Keyframes { name } => !self.transition && *name == self.name,
            Kind::Script { .. } => false,
        }
    }
}

/// A transition or animation of the page, as scripts see it.
#[derive(Debug, Clone, PartialEq)]
pub struct Running {
    pub target: Target,
    pub transition: bool,
    pub name: String,
    pub timing: Timing,
    /// Local time, in seconds.
    pub time: f64,
    pub paused: bool,
    pub rate: f64,
}

/// A page's animations, as its styles change.
#[derive(Default)]
pub struct Timeline {
    animations: Arc<Animations>,
    scripts: Vec<ScriptEffect>,
    keyframes: Option<(StylesOrigin, Keyframes)>,
    events: Vec<Event>,
    /// What had no room, and isn't tried again until its style changes.
    refused: HashSet<Target>,
}

/// What [`Timeline::restyled`] needs to know.
pub struct Restyled<'a> {
    /// `None`: the page as loaded. Nothing transitions then.
    pub old: Option<&'a Styles>,
    pub new: &'a Styles,
    pub doc: &'a Document,
    pub seen: &'a [(NodeId, Vec<(Prop, Val)>)],
    /// All that scripts animate, if that changed, and how long ago they said so.
    pub scripts: Option<Vec<ScriptEffect>>,
}

impl Timeline {
    pub fn animations(&self) -> &Arc<Animations> {
        &self.animations
    }

    /// Starts and stops what a restyle does. True if anything did.
    pub fn restyled(&mut self, now: f64, r: Restyled<'_>) -> bool {
        let key = r.new.origin();
        let same_rules = self.keyframes.as_ref().is_some_and(|(k, _)| *k == key);
        if !same_rules {
            self.keyframes = Some((key, r.new.keyframes()));
            self.refused.clear();
        }
        let new_scripts = r.scripts.is_some();
        if let Some(s) = r.scripts {
            self.scripts = s;
        }
        let mut all = (*self.animations).clone();
        let mut events = std::mem::take(&mut self.events);
        let keyframes = self.keyframes.as_ref().map(|(_, k)| k);
        let seen_all: HashMap<NodeId, &Vec<(Prop, Val)>> = r.seen.iter().map(|(n, v)| (*n, v)).collect();
        // What scripts animate comes at the end.
        let mine = |e: &&Effect| !matches!(e.kind, Kind::Script { .. });
        let mut room = Room {
            work: MAX_WORK,
            size: MAX_SIZE.saturating_sub(all.effects().filter(mine).map(Effect::size).sum()),
            effects: MAX_EFFECTS.saturating_sub(all.effects().filter(mine).count()),
        };
        let mut event_text: usize = events.iter().map(|e| e.name.len()).sum();
        let nodes = (0..r.doc.len() as u32).map(|n| Target::element(NodeId(n)));
        let parts = r.new.generated().chain(r.old.into_iter().flat_map(|o| o.generated()));
        for target in nodes.chain(parts) {
            let new = target.style(r.new);
            let old = r.old.and_then(|o| target.style(o));
            let running = all.by_target.contains_key(&target);
            let same = match (old, new) {
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                (None, None) => true,
                _ => false,
            };
            let seen = seen_all.get(&target.node).filter(|_| target.part == Part::Element);
            let named = new.is_some_and(|s| !s.motion.animation_name.is_empty());
            if same && seen.is_none() && (same_rules || !named) {
                // It may still have gone from the page, or into something that isn't shown,
                // or come back.
                let shown = (running || named) && new.is_some() && rendered(r.doc, r.new, target);
                if shown == running || !running && (!named || self.refused.contains(&target)) {
                    continue;
                }
            }
            self.refused.remove(&target);
            if !running && new.is_none_or(|s| s.motion.is_static()) {
                continue;
            }
            let mut effects = all.by_target.remove(&target).unwrap_or_default();
            room.effects += effects.iter().filter(mine).count();
            room.size += effects.iter().filter(mine).map(Effect::size).sum::<usize>();
            let mut tell = |kind: &'static str, name: &str, elapsed: f64| {
                if events.len() < 4 * MAX_EFFECTS && event_text < MAX_EVENT_TEXT {
                    event_text += name.len();
                    events.push(Event { target, kind, name: name.to_string(), elapsed });
                }
            };
            let Some(new) = new.filter(|_| rendered(r.doc, r.new, target)) else {
                effects.iter().for_each(|e| e.cancelled(now, &mut tell));
                continue;
            };
            // Enough: these are at their end at once. (What scripts animate comes later.)
            let mut refuse = |mut effects: Vec<Effect>, all: &mut Animations| {
                effects.retain(|e| !mine(&e));
                if !effects.is_empty() {
                    all.by_target.insert(target, effects);
                }
                self.refused.insert(target);
            };
            if room.work == 0 {
                effects.iter().for_each(|e| e.cancelled(now, &mut tell));
                refuse(effects, &mut all);
                continue;
            }
            // What a script has looked at was there, new or not.
            let initial;
            let old = match old {
                None if seen.is_some() => {
                    initial = ComputedStyle::initial();
                    Some(&initial)
                }
                o => o.map(|o| &**o),
            };
            let was_shown =
                |n: NodeId| seen_all.contains_key(&n) || r.old.and_then(|o| o.get(n)).is_some_and(|s| s.display != Display::None);
            let shown = || std::iter::successors(Some(target.node), |n| crate::style::style_parent(r.doc, *n)).all(was_shown);
            if let Some(old) = old.filter(|_| !(effects.is_empty() && new.motion.transitions_nothing()) && shown()) {
                transitions(&mut effects, old, new, seen.map_or(&[], |v| v), now, &mut room, &mut tell);
            }
            if let Some(k) = keyframes {
                start_keyframes(&mut effects, new, k, r.new, r.doc, target, now, &mut room, &mut tell);
            }
            if !room.hold(effects.iter().filter(mine)) {
                refuse(effects, &mut all);
                continue;
            }
            if !effects.is_empty() {
                all.by_target.insert(target, effects);
            }
        }
        all.set_scripts(&self.scripts, new_scripts, r.doc, r.new, r.old.filter(|_| same_rules), now, &mut room);
        self.events = events;
        let changed = all != *self.animations;
        if changed {
            self.animations = Arc::new(all);
        }
        changed
    }

    /// Takes over what the browser says runs, except for the targets to `keep`: it hasn't
    /// heard yet what they do.
    pub fn receive(&mut self, sent: Vec<(Target, Vec<Effect>)>, keep: impl Fn(Target) -> bool, now: f64) {
        let mut all = Animations::received(sent, now);
        for (t, effects) in &self.animations.by_target {
            if keep(*t) {
                all.by_target.insert(*t, effects.clone());
                continue;
            }
            // (The browser doesn't say what scripts animate.)
            let own = effects.iter().filter(|e| matches!(e.kind, Kind::Script { .. })).cloned();
            all.by_target.entry(*t).or_default().extend(own);
        }
        all.by_target.retain(|_, e| !e.is_empty());
        self.animations = Arc::new(all);
    }

    /// A script plays something in another way from now on. True if there is any of it.
    pub fn control(&mut self, c: &Control, now: f64) -> bool {
        let known = self.animations.by_target.get(&c.target).is_some_and(|e| e.iter().any(|e| c.is_for(e) && !e.gone));
        if !known {
            return false;
        }
        let events = &mut self.events;
        let mut tell = |kind: &'static str, name: &str, elapsed: f64| {
            if events.len() < 4 * MAX_EFFECTS {
                events.push(Event { target: c.target, kind, name: name.to_string(), elapsed });
            }
        };
        let all = Arc::make_mut(&mut self.animations);
        let Some(effects) = all.by_target.get_mut(&c.target) else { return false };
        for e in effects.iter_mut().filter(|e| c.is_for(e)) {
            let Some(time) = c.time else {
                e.cancelled(now, &mut tell);
                e.gone = true;
                continue;
            };
            e.by_script = true;
            e.rate = c.rate;
            e.held = (c.paused || c.rate == 0.0).then_some(time);
            e.start = if c.rate == 0.0 { now } else { now - time / c.rate };
        }
        // (A transition isn't started again by a style that stays.)
        effects.retain(|e| !(e.gone && c.transition && c.is_for(e)));
        if effects.is_empty() {
            all.by_target.remove(&c.target);
        }
        true
    }

    /// The page's transitions and animations that haven't been taken away, in the order they
    /// are applied, of the elements `of` wants.
    pub fn running(&self, now: f64, of: impl Fn(NodeId) -> bool) -> Vec<Running> {
        let mut all: Vec<_> = self.animations.by_target.iter().filter(|(t, _)| of(t.node)).collect();
        all.sort_unstable_by_key(|(t, _)| **t);
        let mut out = Vec::new();
        for transitions in [true, false] {
            for (target, effects) in &all {
                for e in effects.iter().filter(|e| !e.gone) {
                    let (transition, name) = match &e.kind {
                        Kind::Transition { .. } => (true, e.tracks[0].prop.name().to_string()),
                        Kind::Keyframes { name } => (false, name.clone()),
                        Kind::Script { .. } => continue,
                    };
                    if transition == transitions {
                        let (timing, time) = (e.timing.clone(), e.local(now));
                        out.push(Running { target: **target, transition, name, timing, time, paused: e.held.is_some(), rate: e.rate });
                    }
                }
            }
        }
        out
    }

    /// The keyframes of one of [`Self::running`]: where, how it goes on, and the values
    /// (`None`: as it is without the animation).
    #[allow(clippy::type_complexity)]
    pub fn frames(&self, target: Target, transition: bool, name: &str) -> Vec<(f64, Easing, Vec<(Prop, Option<Val>)>)> {
        let c = Control { target, transition, name: name.to_string(), time: None, paused: false, rate: 1.0 };
        let effect = self.animations.by_target.get(&target).and_then(|e| e.iter().find(|e| c.is_for(e)));
        let mut out: Vec<(f64, Easing, Vec<(Prop, Option<Val>)>)> = Vec::new();
        for t in effect.iter().flat_map(|e| &e.tracks) {
            for s in &t.stops {
                let i = match out.binary_search_by(|f| f.0.total_cmp(&s.at)) {
                    Ok(i) => i,
                    Err(i) => {
                        out.insert(i, (s.at, s.easing.clone(), Vec::new()));
                        i
                    }
                };
                out[i].2.push((t.prop, s.value.clone()));
            }
        }
        out
    }

    /// Nobody hears the events here.
    pub fn drop_events(&mut self) {
        self.events.clear();
    }

    /// What has happened by `now`, in order. True if animations ended (the page looks the
    /// same without them).
    pub fn events(&mut self, now: f64) -> (Vec<Event>, bool) {
        let mut out: Vec<(f64, Event)> = self.events.drain(..).map(|e| (f64::MIN, e)).collect();
        let due = |e: &Effect| !matches!(e.kind, Kind::Script { .. }) && !e.gone && e.timing.phase(e.local(now)) != e.phase;
        if !self.animations.effects().any(due) {
            return (out.into_iter().map(|(_, e)| e).collect(), false);
        }
        let mut over = false;
        let all = Arc::make_mut(&mut self.animations);
        all.by_target.retain(|target, effects| {
            for e in effects.iter_mut().filter(|e| due(e)) {
                let phase = e.timing.phase(e.local(now));
                let (name, start, end) = match &e.kind {
                    Kind::Transition { .. } => (e.tracks[0].prop.name().to_string(), "transitionstart", "transitionend"),
                    Kind::Keyframes { name } => (name.clone(), "animationstart", "animationend"),
                    Kind::Script { .. } => continue,
                };
                let t = &e.timing;
                let at = |local: f64| if e.rate == 0.0 || e.held.is_some() { now } else { e.start + local / e.rate };
                // Backwards it starts at its end, and ends where it started.
                if e.phase == Phase::Before {
                    let elapsed = (-t.delay).clamp(0.0, t.active()) + 0.0;
                    out.push((at(t.delay), Event { target: *target, kind: start, name: name.clone(), elapsed }));
                } else if e.phase == Phase::After {
                    out.push((at(t.end()), Event { target: *target, kind: start, name: name.clone(), elapsed: t.active() }));
                }
                if phase == Phase::After {
                    over = true;
                    out.push((at(t.end()), Event { target: *target, kind: end, name, elapsed: t.active() }));
                } else if phase == Phase::Before {
                    over = true;
                    out.push((at(t.delay), Event { target: *target, kind: end, name, elapsed: 0.0 }));
                }
                e.phase = phase;
            }
            effects.retain(|e| !(matches!(e.kind, Kind::Transition { .. }) && e.phase == Phase::After));
            !effects.is_empty()
        });
        // Those of one moment keep their order; elements go by their place in the page.
        out.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.target.cmp(&b.1.target)));
        (out.into_iter().map(|(_, e)| e).collect(), over)
    }

    /// When [`Self::events`] next has something.
    pub fn next_event(&self) -> Option<f64> {
        if !self.events.is_empty() {
            return Some(0.0);
        }
        let next = |e: &Effect| {
            if matches!(e.kind, Kind::Script { .. }) || e.gone {
                return None;
            }
            if e.held.is_some() || e.rate == 0.0 {
                // (A script may have moved it.)
                return (e.by_script && e.timing.phase(e.local(0.0)) != e.phase).then_some(0.0);
            }
            let local = match (e.phase, e.rate > 0.0) {
                (Phase::Before, true) | (Phase::Active, false) => e.timing.delay,
                (Phase::Active, true) | (Phase::After, false) => e.timing.end(),
                _ => return None,
            };
            Some(e.start + local / e.rate).filter(|at| at.is_finite())
        };
        self.animations.effects().filter_map(next).min_by(f64::total_cmp)
    }
}

impl Effect {
    fn cancelled(&self, now: f64, tell: &mut impl FnMut(&'static str, &str, f64)) {
        let elapsed = (self.local(now) - self.timing.delay).clamp(0.0, self.timing.active());
        match &self.kind {
            Kind::Transition { .. } => tell("transitioncancel", self.tracks[0].prop.name(), elapsed),
            Kind::Keyframes { name } if self.phase != Phase::After => tell("animationcancel", name, elapsed),
            _ => {}
        }
    }
}

/// Whether anything shows `target`.
fn rendered(doc: &Document, styles: &Styles, target: Target) -> bool {
    if !doc.is_connected(target.node) {
        return false;
    }
    let mut at = Some(target.node);
    while let Some(n) = at {
        if styles.get(n).is_none_or(|s| s.display == Display::None) {
            return false;
        }
        at = crate::style::style_parent(doc, n);
    }
    true
}

/// CSS Transitions §3: starts, turns around and cancels transitions for a style that went
/// from `old` to `new`.
fn transitions(
    effects: &mut Vec<Effect>,
    old: &ComputedStyle,
    new: &ComputedStyle,
    seen: &[(Prop, Val)],
    now: f64,
    room: &mut Room,
    tell: &mut impl FnMut(&'static str, &str, f64),
) {
    let of = |e: &Effect, p: Prop| matches!(e.kind, Kind::Transition { .. }) && e.tracks[0].prop == p;
    if effects.iter().all(|e| !matches!(e.kind, Kind::Transition { .. })) && new.motion.transitions_nothing() {
        return;
    }
    let listed = new.motion.transitioned();
    room.spend(new.motion.transition_property.len().min(crate::motion::MAX_LISTED) + listed.len());
    // Lowest first, as they are applied.
    let mut added = Vec::new();
    for &prop in Prop::ALL {
        let at = effects.iter().position(|e| of(e, prop));
        let timing = listed.iter().rev().find(|t| t.prop == prop);
        let Some(t) = timing else {
            if let Some(i) = at {
                effects.remove(i).cancelled(now, tell);
            }
            continue;
        };
        let to = prop.get(new);
        room.spend((to.size() + prop.get(old).size()) / 8);
        let (mut duration, mut delay, mut share) = (t.duration, t.delay, 1.0);
        let (from, turned);
        if let Some(i) = at {
            let e = &effects[i];
            if e.tracks[0].stops.last().is_some_and(|s| s.value.as_ref() == Some(&to)) {
                continue;
            }
            let e = effects.remove(i);
            let progress = e.progress(now).unwrap_or(0.0);
            let current = e.tracks[0].value(progress, &prop.get(old), old.color).unwrap_or_else(|| prop.get(old));
            e.cancelled(now, tell);
            let Kind::Transition { turned: came, share: part } = e.kind else { continue };
            if came == to {
                // Back to where it came from: only as long as it took so far.
                share = (progress * part + 1.0 - part).abs().clamp(0.0, 1.0);
                duration *= share;
                delay = if delay < 0.0 { delay * share } else { delay };
                turned = e.tracks[0].stops.last().and_then(|s| s.value.clone()).unwrap_or_else(|| current.clone());
            } else {
                turned = current.clone();
            }
            from = current;
        } else {
            from = seen.iter().find(|(p, _)| *p == prop).map_or_else(|| prop.get(old), |(_, v)| v.clone());
            turned = from.clone();
        }
        if from == to || duration.max(0.0) + delay <= 0.0 || mix(&from, &to, 0.5, new.color).is_none() {
            continue;
        }
        let stop = |at: f64, value: Val| Stop { at, value: Some(value), easing: if at == 0.0 { t.easing.clone() } else { Easing::Linear } };
        let timing = Timing {
            delay,
            duration,
            iterations: 1.0,
            iteration_start: 0.0,
            direction: Direction::Normal,
            // Until it starts, everything looks as before.
            fill: Fill::Backwards,
            easing: Easing::Linear,
        };
        let tracks = vec![Track { prop, stops: vec![stop(0.0, from), stop(1.0, to)] }];
        let kind = Kind::Transition { turned, share };
        tell("transitionrun", prop.name(), 0.0);
        let phase = Phase::Before;
        added.push(Effect { kind, timing, start: now, held: None, rate: 1.0, tracks, phase, by_script: false, gone: false });
    }
    effects.splice(0..0, added);
}

/// Starts, updates and cancels the `@keyframes` animations a style names.
#[allow(clippy::too_many_arguments)]
fn start_keyframes(
    effects: &mut Vec<Effect>,
    style: &ComputedStyle,
    keyframes: &Keyframes,
    styles: &Styles,
    doc: &Document,
    target: Target,
    now: f64,
    room: &mut Room,
    tell: &mut impl FnMut(&'static str, &str, f64),
) {
    let mut before: Vec<Effect> = Vec::new();
    let mut i = 0;
    while i < effects.len() {
        if matches!(effects[i].kind, Kind::Keyframes { .. }) { before.push(effects.remove(i)) } else { i += 1 }
    }
    let scripts = effects.iter().position(|e| matches!(e.kind, Kind::Script { .. })).unwrap_or(effects.len());
    let mut made = Vec::new();
    for a in style.motion.animations() {
        room.spend(1 + a.name.len() / 8);
        if room.work == 0 {
            break;
        }
        let Some(frames) = keyframes.get(doc, target.node, &a.name) else { continue };
        let old = before.iter().position(|e| matches!(&e.kind, Kind::Keyframes { name } if *name == a.name)).map(|i| before.remove(i));
        let mut all = Vec::new();
        for k in frames.iter().filter(|k| !k.offsets.is_empty()) {
            if room.work == 0 || all.len() >= MAX_FRAMES {
                break;
            }
            let block = k.block.declarations();
            room.spend(block.len());
            let easing =
                block.iter().rev().find(|d| d.name == "animation-timing-function" || d.name == "-webkit-animation-timing-function");
            let easing = easing.and_then(|d| {
                room.spend(crate::style::weight(&d.value));
                Easing::parse(crate::values::single(&d.value)?)
            });
            let easing = easing.unwrap_or_else(|| a.easing.clone());
            let left = MAX_FRAMES - all.len();
            all.extend(k.offsets.iter().take(left).map(|at| (*at as f64, Cow::Borrowed(block), easing.clone())));
        }
        let tracks = tracks(all, style, styles, doc, target, room);
        let kind = Kind::Keyframes { name: a.name.clone() };
        let timing = Timing {
            delay: a.delay,
            duration: a.duration,
            iterations: a.iterations,
            iteration_start: 0.0,
            direction: a.direction,
            fill: a.fill,
            easing: Easing::Linear,
        };
        let mut e = old.unwrap_or(Effect {
            kind,
            timing: timing.clone(),
            start: now,
            held: None,
            rate: 1.0,
            tracks: Vec::new(),
            phase: Phase::Before,
            by_script: false,
            gone: false,
        });
        (e.timing, e.tracks) = (timing, tracks);
        // (What a script did counts for more.)
        match (e.held, a.paused) {
            _ if e.by_script => {}
            (None, true) => e.held = Some(now - e.start),
            (Some(t), false) => (e.start, e.held) = (now - t, None),
            _ => {}
        }
        made.push(e);
    }
    before.iter().for_each(|e| e.cancelled(now, tell));
    effects.splice(scripts..scripts, made);
}

/// Works out keyframes for an element: for each property, the values it goes through.
fn tracks(
    mut frames: Vec<(f64, Cow<[Declaration]>, Easing)>,
    base: &ComputedStyle,
    styles: &Styles,
    doc: &Document,
    target: Target,
    room: &mut Room,
) -> Vec<Track> {
    frames.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut out: Vec<Track> = Vec::new();
    for (at, declarations, easing) in &frames {
        room.spend(FRAME_WORK);
        if room.work == 0 {
            break;
        }
        let (style, props) = styles.with_declarations(doc, target, base, declarations, &mut room.work);
        for prop in props {
            let i = out.iter().position(|t| t.prop == prop).unwrap_or_else(|| {
                out.push(Track { prop, stops: Vec::new() });
                out.len() - 1
            });
            let stops = &mut out[i].stops;
            // Of two frames in one place, the later has the last word.
            stops.pop_if(|s| s.at == *at);
            stops.push(Stop { at: *at, value: Some(prop.get(&style)), easing: easing.clone() });
        }
    }
    let easing_at = |at: f64| frames.iter().rev().find(|f| f.0 == at).map(|f| f.2.clone()).or_else(|| frames.first().map(|f| f.2.clone()));
    for t in &mut out {
        if t.stops[0].at > 0.0 {
            t.stops.insert(0, Stop { at: 0.0, value: None, easing: easing_at(0.0).unwrap_or_default() });
        }
        if t.stops.last().is_some_and(|s| s.at < 1.0) {
            t.stops.push(Stop { at: 1.0, value: None, easing: Easing::Linear });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::style::{StyleContext, compute_styles};
    use crate::{Restyler, parse_stylesheet};

    /// A page whose `class` changes as time goes by.
    struct Page {
        sheet: crate::Stylesheet,
        doc: Document,
        styles: Arc<Styles>,
        restyler: Restyler,
        timeline: Timeline,
    }

    impl Page {
        fn new(html: &str, css: &str) -> Self {
            let (doc, sheet) = (oxide_html::parse(html), parse_stylesheet(css));
            let styles = Arc::new(compute_styles(&doc, &[&sheet], &StyleContext::default()));
            let mut p = Page { sheet, doc, styles, restyler: Restyler::default(), timeline: Timeline::default() };
            p.timeline.restyled(0.0, Restyled { old: None, new: &p.styles, doc: &p.doc, seen: &[], scripts: None });
            p
        }

        fn node(&self, id: &str) -> NodeId {
            (0..self.doc.len() as u32).map(NodeId).find(|n| self.doc.element(*n).is_some_and(|e| e.id.as_deref() == Some(id))).unwrap()
        }

        fn set(&mut self, now: f64, id: &str, attr: &str, value: &str) {
            self.set_after(now, id, attr, value, &[], None);
        }

        fn set_after(&mut self, now: f64, id: &str, attr: &str, value: &str, seen: Seen2<'_>, scripts: Option<Vec<ScriptEffect>>) {
            let old = self.doc.clone();
            let n = self.node(id);
            self.doc.set_attr(n, attr, value);
            let new = self.restyler.restyle(&old, &self.styles, &self.doc, &[&self.sheet], &StyleContext::default());
            let new = Arc::new(new);
            self.timeline.restyled(now, Restyled { old: Some(&self.styles), new: &new, doc: &self.doc, seen, scripts });
            self.styles = new;
        }

        fn at(&self, now: f64, id: &str) -> ComputedStyle {
            self.timeline.animations().current(&self.doc, &self.styles, now).get(self.node(id)).unwrap().clone()
        }

        fn events(&mut self, now: f64) -> String {
            let (events, _) = self.timeline.events(now);
            events.iter().map(|e| format!("{} {} {:.2}", e.kind, e.name, e.elapsed)).collect::<Vec<_>>().join(", ")
        }
    }

    type Seen2<'a> = &'a [(NodeId, Vec<(Prop, Val)>)];

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-3
    }

    #[test]
    fn a_transition_runs_and_tells() {
        let mut p = Page::new("<div id=a class=t></div>", ".t { transition: opacity 1s linear 0.5s; opacity: 1 } .t.on { opacity: 0 }");
        assert_eq!((p.events(0.0).as_str(), p.timeline.next_event()), ("", None));
        p.set(10.0, "a", "class", "t on");
        let opacity = |p: &Page, t| p.at(t, "a").opacity;
        assert_eq!([10.0, 10.5, 10.75, 11.5, 20.0].map(|t| opacity(&p, t)), [1.0, 1.0, 0.75, 0.0, 0.0]);
        assert_eq!(p.events(10.0), "transitionrun opacity 0.00");
        assert_eq!(p.timeline.next_event(), Some(10.5));
        assert_eq!(p.events(10.5), "transitionstart opacity 0.00");
        assert_eq!(p.events(11.6), "transitionend opacity 1.00");
        assert!(p.timeline.animations().is_empty() && p.timeline.next_event().is_none());
        // Nothing changed: nothing starts.
        p.set(12.0, "a", "title", "x");
        assert_eq!(p.events(12.0), "");
    }

    #[test]
    fn turning_around_takes_only_as_long_as_it_had_run() {
        let css = ".t { transition: opacity 1s linear } .on { opacity: 0 } .half { opacity: 0.5 } .none { transition: none }";
        let mut p = Page::new("<div id=a class=t></div>", css);
        p.set(0.0, "a", "class", "t on");
        p.set(0.25, "a", "class", "t");
        assert_eq!([0.25, 0.375, 0.5].map(|t| p.at(t, "a").opacity), [0.75, 0.875, 1.0]);
        assert_eq!(
            p.events(0.5),
            "transitionrun opacity 0.00, transitioncancel opacity 0.25, transitionrun opacity 0.00, transitionstart opacity 0.00, transitionend opacity 0.25"
        );
        // To somewhere else: from where it is, the whole time.
        p.set(1.0, "a", "class", "t on");
        p.set(1.2, "a", "class", "t half");
        assert!(close(p.at(1.2, "a").opacity, 0.8) && close(p.at(1.7, "a").opacity, 0.65));
        // No longer to transition, or not shown: over at once.
        p.set(1.7, "a", "class", "none half");
        assert_eq!(p.at(1.7, "a").opacity, 0.5);
        assert!(p.timeline.animations().is_empty());
        p.set(2.0, "a", "class", "t on");
        p.set(2.1, "a", "style", "display: none");
        assert!(p.timeline.animations().is_empty() && p.events(2.1).ends_with("transitioncancel opacity 0.10"));
        p.set(2.2, "a", "class", "t half");
        p.set(2.2, "a", "style", "");
        assert!(p.timeline.animations().is_empty(), "nothing transitions from `display: none`");
    }

    #[test]
    fn a_script_that_looked_sets_where_it_starts() {
        let mut p = Page::new("<div id=a style='transition: opacity 1s linear'></div>", "");
        let seen = [(p.node("a"), vec![(Prop::Opacity, Val::Number(0.0))])];
        p.set_after(0.0, "a", "title", "x", &seen, None);
        assert_eq!([0.0, 0.5, 1.0].map(|t| p.at(t, "a").opacity), [0.0, 0.5, 1.0]);
    }

    #[test]
    fn keyframes_go_through_their_stops() {
        let css = "@keyframes go { 50% { width: 100px; animation-timing-function: linear } to { width: 0; opacity: 0 } }
                   #a { width: 20px; opacity: 0.8; animation: go 2s linear 1s 2 alternate both }
                   #b { animation: go 1s infinite }";
        let mut p = Page::new("<div id=a></div><div id=b style='display: none'></div>", css);
        let width = |t: f64| p.at(t, "a").width.lp().unwrap().px;
        assert_eq!(
            [0.0, 1.0, 1.5, 2.0, 2.5, 3.0, 3.5, 4.0, 5.0, 99.0].map(width),
            [20.0, 20.0, 60.0, 100.0, 50.0, 0.0, 50.0, 100.0, 20.0, 20.0]
        );
        assert!(close(p.at(2.0, "a").opacity, 0.4));
        // It goes on however the rest changes, with new values.
        p.set(1.5, "a", "style", "width: 40px");
        assert_eq!(p.at(1.5, "a").width.lp().unwrap().px, 70.0);
        p.set(2.0, "b", "style", "");
        assert_eq!(p.events(2.0), "animationstart go 0.00, animationstart go 0.00");
        assert_eq!(p.timeline.next_event(), Some(5.0));
        p.set(3.0, "b", "style", "animation-play-state: paused");
        assert_eq!(p.at(3.0, "b").opacity, p.at(50.0, "b").opacity);
        p.set(5.0, "b", "style", "animation: none");
        assert_eq!(p.events(5.0), "animationcancel go 1.00, animationend go 4.00");
        assert_eq!(p.timeline.next_event(), None);
    }

    #[test]
    fn what_inherits_follows() {
        let css = "#a { transition: color 1s linear; color: rgb(0, 0, 0) } #a.on { color: rgb(200, 0, 0) } #c { color: blue }";
        let mut p = Page::new("<div id=a><p id=b><i id=c>x</i></p></div>", css);
        p.set(0.0, "a", "class", "on");
        let red = |id: &str| p.at(0.5, id).color;
        assert_eq!((red("a"), red("b"), red("c")), (Rgba::rgb(0x640000), Rgba::rgb(0x640000), Rgba::rgb(0x0000ff)));
    }

    #[test]
    fn what_never_ends_is_painted_less_often() {
        let css = "@keyframes glow { to { color: red } } @keyframes fade { to { opacity: 0 } }
                   #a { animation: glow 1s infinite, fade 1s infinite } #b { animation: glow 2s, fade 2s }
                   #c { animation: glow 1s infinite; transition: opacity 1s } .on { opacity: 0 }";
        let mut p = Page::new("<i id=a>a</i><i id=b>b</i><i id=c>c</i>", css);
        p.set(0.0, "c", "class", "on");
        let a = p.timeline.animations().clone();
        let t = |id: &str| Target::element(p.node(id));
        assert!(a.is_endless(t("a"), 0.51) && !a.is_endless(t("b"), 0.51) && !a.is_endless(t("c"), 0.51));
        let only = |id: &'static str, step| a.next_layout(0.51, |n| (n == p.node(id)).then_some(step));
        assert_eq!((only("a", 0.0), only("a", 0.25)), (Some(0.51), Some(0.75)));
        assert_eq!(only("b", 0.25), Some(0.51), "one that ends is seen whole");
        for now in [0.0, 0.25, 0.7, 1e8, 1e300] {
            assert!(calmly(now, 0.25) > now || now > 1e15);
        }
    }

    #[test]
    fn the_painter_gets_what_it_can_do_alone() {
        let css = ".t { transition: transform 1s linear, opacity 1s, width 2s } .on { transform: translateX(100px); width: 5px }";
        let mut p = Page::new("<div id=a class=t style='width: 1px'></div>", css);
        p.set(0.0, "a", "class", "t on");
        let a = p.timeline.animations().clone();
        let laid = a.laid_out(&p.doc, &p.styles, 0.5);
        let s = laid.get(p.node("a")).unwrap();
        let t = Target::element(p.node("a"));
        assert_eq!(s.composited, Some(Composited { target: t, moves: true, fades: false, turns: false }));
        assert_eq!(s.transform.as_ref().unwrap().whole().x.px, 100.0);
        assert_eq!(a.shown(t, s, 0.5).transform.x.px, 50.0);
        assert_eq!((a.next_frame(t, 0.5), a.next_frame(t, 1.5)), (Some(0.5), None));
        assert_eq!(a.next_layout(0.5, |_| Some(0.0)), None, "no width changes: the attribute wins");
        assert!(!a.moved_on(0.1, 0.5, |_| true));
    }

    #[test]
    fn scripts_animate() {
        let mut p = Page::new("<div id=a></div>", "");
        let timing = Timing {
            delay: 0.0,
            duration: 1.0,
            iterations: 1.0,
            iteration_start: 0.0,
            direction: Direction::Normal,
            fill: Fill::Forwards,
            easing: Easing::Linear,
        };
        let frames = vec![(0.0, "margin-left: 0px".to_string(), Easing::Linear), (1.0, "margin-left: 10px".into(), Easing::Linear)];
        let node = p.node("a");
        let mut e = ScriptEffect { id: 1, node, part: Part::Element, timing, time: 0.25, paused: false, rate: 2.0, frames };
        assert!(e.is_valid());
        p.set_after(3.0, "a", "title", "", &[], Some(vec![e.clone()]));
        let left = |p: &Page, t| p.at(t, "a").margin.left.lp().unwrap().px;
        assert_eq!([3.0, 3.25, 9.0].map(|t| left(&p, t)), [2.5, 7.5, 10.0]);
        p.set(3.25, "a", "style", "color: red");
        assert_eq!(left(&p, 3.25), 7.5);
        assert_eq!(p.timeline.animations().to_send(0.0), []);
        e.timing.duration = f64::NAN;
        assert!(!e.is_valid());
        p.set_after(4.0, "a", "title", "", &[], Some(vec![]));
        assert!(p.timeline.animations().is_empty());
    }

    fn percents(n: usize) -> String {
        (0..n).map(|i| format!("{}%", i as f64 * 100.0 / n as f64)).collect::<Vec<_>>().join(",")
    }

    impl Page {
        fn size(&self) -> usize {
            self.timeline.animations.effects().map(Effect::size).sum()
        }
    }

    /// Custom properties that make `--c`, thousands of shadows, out of little text.
    const SHADOWS: &str = "--a: 0 0, 0 0, 0 0, 0 0, 0 0, 0 0, 0 0, 0 0; --b: var(--a), var(--a), var(--a), var(--a), var(--a), var(--a), var(--a), var(--a);
        --c: var(--b), var(--b), var(--b), var(--b), var(--b), var(--b), var(--b), var(--b), var(--b), var(--b), var(--b), var(--b), var(--b), var(--b);";

    #[test]
    fn past_the_limits_elements_cost_next_to_nothing() {
        let names = vec!["k 9s"; 100].join(",");
        // The first gives stops, the second only work.
        for frame in ["width: 1px", "color-scheme: dark; foo: bar"] {
            let css = format!("@keyframes k {{ {} {{ {frame} }} }} .a {{ animation: {names} }}", percents(1000));
            let start = Instant::now();
            let mut p = Page::new(&format!("<p id=x></p>{}<div class=a id=y></div>", "<div class=a></div>".repeat(10_000)), &css);
            // Without a limit it's some 1000 s.
            assert!(start.elapsed().as_secs() < 20, "{:?}", start.elapsed());
            let count = p.timeline.animations.effects().count();
            assert!((100..=MAX_EFFECTS).contains(&count), "{count}");
            assert!(p.timeline.animations.by_target.keys().all(|t| t.node != p.node("y")));
            // Those without room aren't tried again and again.
            let refused = p.timeline.refused.len();
            assert!(refused > 9000);
            p.set(1.0, "x", "title", "x");
            assert_eq!((p.timeline.animations.effects().count(), p.timeline.refused.len()), (count, refused));
        }
    }

    #[test]
    fn long_values_count_by_their_size() {
        let p = Page::new("<div id=a></div>", &format!("#a {{ {SHADOWS} box-shadow: var(--c) }}"));
        assert!(p.at(0.0, "a").box_shadow.len() > 800);
        let divs = "<div class=a></div>".repeat(3000);
        let points = (0..5000).map(|i| format!("{}", i % 2)).collect::<Vec<_>>().join(",");
        for css in [
            format!("@keyframes k {{ {} {{ box-shadow: var(--c) }} }} .a {{ {SHADOWS} animation: k 9s }}", percents(500)),
            format!("@keyframes k {{ {} {{ width: 1px }} }} .a {{ animation: k 9s linear({points}) }}", percents(500)),
            format!("@keyframes {0} {{ to {{ width: 1px }} }} .a {{ animation: {0} 9s }}", "k".repeat(100_000)),
        ] {
            let p = Page::new(&divs, &css);
            assert!((MAX_SIZE / 2..=MAX_SIZE).contains(&p.size()), "{} for {:.60}", p.size(), css);
        }
        // Transitions.
        let css = format!("html {{ {SHADOWS} }} .a {{ transition: box-shadow 9s }} .on .a {{ box-shadow: var(--c) }}");
        let mut p = Page::new(&format!("<main id=m>{divs}</main>"), &css);
        p.set(0.0, "m", "class", "on");
        assert!((MAX_SIZE / 2..=MAX_SIZE).contains(&p.size()), "{}", p.size());
        // What scripts animate, together with the rest.
        let effect = |id: u32, node: NodeId, css: &str, n: usize| ScriptEffect {
            id,
            node,
            part: Part::Element,
            timing: Timing { duration: 100.0, ..Default::default() },
            time: 0.0,
            paused: false,
            rate: 1.0,
            frames: (0..n).map(|i| (i as f64 / (n - 1) as f64, css.replace('#', &i.to_string()), Easing::Linear)).collect(),
        };
        let css = format!("html {{ {SHADOWS} }} @keyframes k {{ {} {{ box-shadow: var(--c) }} }} .a {{ animation: k 9s }}", percents(500));
        let mut p = Page::new("<div class=a></div><div id=y></div>", &css);
        let (before, y) = (p.size(), p.node("y"));
        let many = (0..3000).map(|i| effect(i, y, "box-shadow: var(--c)", 500)).collect();
        p.set_after(0.0, "y", "title", "x", &[], Some(many));
        assert!((2 * before..=MAX_SIZE).contains(&p.size()), "{before} {}", p.size());
    }

    #[test]
    fn what_was_seen_is_what_the_browser_takes() {
        let (divs, css) = ("<div class=a></div>".repeat(3000), format!("html {{ {SHADOWS} }} .on .a {{ box-shadow: var(--c) }}"));
        let mut p = Page::new(&format!("<main id=m>{divs}</main><p id=x></p>"), &css);
        let old = p.styles.clone();
        p.set(0.0, "m", "class", "on");
        p.set(0.0, "x", "style", &format!("width: 5px; box-shadow: {}", vec!["0 0"; MAX_SHADOWS + 1].join(",")));
        let mut seen = HashMap::new();
        note_seen(&mut seen, &Animations::default(), &p.doc, &old, &p.styles);
        assert!(seen.values().flatten().all(|(_, v)| v.is_sound()));
        assert_eq!(seen[&p.node("x")].iter().map(|v| v.0).collect::<Vec<_>>(), [Prop::Width]);
        let size: usize = seen.values().flatten().map(|(_, v)| v.size()).sum();
        assert!((MAX_SEEN_SIZE / 2..=MAX_SEEN_SIZE).contains(&size), "{size}");
    }

    #[test]
    fn script_times_stay_within_what_is_valid() {
        let frames = vec![];
        let timing = Timing { duration: 1.0, ..Default::default() };
        let mut e =
            ScriptEffect { id: 0, node: NodeId(1), part: Part::Element, timing, time: LONGEST, paused: false, rate: LONGEST, frames };
        e.pass(0.016);
        assert!(e.is_valid() && e.time == LONGEST);
        (e.rate, e.time) = (-LONGEST, -LONGEST);
        e.pass(1e6);
        assert!(e.is_valid() && e.time == -LONGEST);
        (e.rate, e.time) = (2.0, 1.0);
        e.pass(0.5);
        assert_eq!(e.time, 2.0);
    }
}
