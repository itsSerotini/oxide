//! The page's transitions and animations, on this side.
//!
//! The browser runs them ([`oxide_css::animate::Timeline`]) and says which there are. But a
//! script that asks for a value wants it at once, and what it sees counts: an element
//! transitions from the style a script last looked at, even if the browser never had that
//! one. So when a script looks, the page is styled here as the browser was told it is, then
//! as it is now; that starts what it starts, and the next update says what was seen.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use oxide_css::animate::{Control, Effect, Part, Prop, ScriptEffect, Target, Timeline, Timing, Val, clock, note_seen};
use oxide_css::animate::{Restyled, Seen};
use oxide_css::easing::Easing;
use oxide_css::motion::{Direction, Fill};
use oxide_css::{ElementState, Styles};
use oxide_html::{Document, NodeId};

use crate::engine::{Call, Native, Result, Value};
use crate::natives::{State, with};

/// What styles depend on: the counts of changes, the interaction and the viewport.
type Moment = (u64, u64, ElementState, (f32, f32), usize);

#[derive(Default)]
pub(crate) struct Motion {
    timeline: Timeline,
    /// The page as the browser was last told it is, until a script looks.
    told: Option<(Arc<Document>, ElementState, u64)>,
    /// The styles a script last saw, without animations, and when that was.
    looked: Option<(Moment, Arc<Styles>)>,
    /// How many updates the browser got.
    updates: u64,
    /// What was started here, with the number of the update that tells the browser.
    own: HashMap<Target, u64>,
    seen: HashMap<NodeId, Vec<(Prop, Val)>>,
    /// Everything `element.animate()` runs, and when that was so.
    scripts: Vec<ScriptEffect>,
    scripts_at: f64,
    /// Whether that is news here, and to the browser.
    news: (bool, bool),
    /// The list scripts are making.
    making: Vec<ScriptEffect>,
    /// Whether the sheets, and any element, name transitions or animations.
    in_sheets: Option<(u64, bool)>,
    in_elements: bool,
    elements_read: usize,
    /// The styles with animations, and the time they are for.
    current: Option<(f64, Arc<Styles>, Arc<Styles>)>,
    /// The time of animations, on their clock and as `performance.now()`: it stands still
    /// while a script runs, and for as long as a frame.
    time: Option<(Instant, f64, f64)>,
    /// What scripts did to the page's own animations, for the next update.
    controls: Vec<Control>,
    /// How many iterations of each animation the page has heard of.
    rounds: HashMap<(Target, String), f64>,
}

/// How long a frame's time holds: a little less than `requestAnimationFrame` takes.
const FRAME: Duration = Duration::from_millis(15);

impl Motion {
    fn scripts_now(&self, now: f64) -> Vec<ScriptEffect> {
        let mut all = self.scripts.clone();
        all.iter_mut().for_each(|s| s.pass(now - self.scripts_at));
        all
    }

    /// An attribute changes to `value`.
    pub fn note_attribute(&mut self, attr: &str, value: Option<&str>) {
        self.in_elements |= attr == "style" && value.is_some_and(names_motion);
    }
}

fn names_motion(css: &str) -> bool {
    css.contains("transition") || css.contains("animation")
}

impl State {
    /// The browser gets the page as it is now (`document`: if that changed). What there is
    /// to tell about its animations.
    pub fn motion_update(&mut self, document: Option<Arc<Document>>) -> MotionNews {
        let sheets = self.sheet_generation;
        let styled = self.styled_document();
        let m = &mut self.motion;
        m.updates += 1;
        let document = document.or_else(|| m.told.take().map(|t| t.0)).or(styled);
        m.told = document.map(|d| (d, self.estate, sheets));
        let scripts = std::mem::take(&mut m.news.1).then(|| m.scripts_now(clock()));
        MotionNews { seen: std::mem::take(&mut m.seen).into_iter().collect(), scripts, controls: std::mem::take(&mut m.controls) }
    }

    /// Now, for animations: on their clock, and as scripts count (in milliseconds).
    fn frame_time(&mut self) -> (f64, f64) {
        let (now, script) = (clock(), self.start.elapsed().as_secs_f64() * 1000.0);
        let (_, now, script) = *self.motion.time.get_or_insert((Instant::now(), now, script));
        (now, script)
    }

    fn motion_now(&mut self) -> f64 {
        self.frame_time().0
    }

    /// Another task begins: the time goes on, if a frame has gone by.
    pub fn time_goes_on(&mut self) {
        self.motion.time.take_if(|t| t.0.elapsed() >= FRAME);
    }

    /// All that the page's styles depend on.
    fn moment(&self) -> Moment {
        (self.generation, self.sheet_generation, self.estate, self.viewport, self.sizes_known())
    }

    /// A layout found `styles` to be those of now: nothing starts from the ones before.
    pub fn looked_at(&mut self, styles: &Arc<Styles>) {
        if self.motion.looked.is_some() {
            self.motion.looked = Some((self.moment(), styles.clone()));
        }
    }

    pub fn forget_look(&mut self) {
        self.motion.looked = None;
    }

    pub fn shown_as(&mut self, document: Arc<Document>) {
        self.motion.told = Some((document, self.estate, self.sheet_generation));
    }

    /// The browser says what runs, after so many updates.
    pub fn motion_came(&mut self, after: u64, effects: Vec<(Target, Vec<Effect>)>) {
        let m = &mut self.motion;
        m.own.retain(|_, n| *n > after);
        m.timeline.receive(effects, |t| m.own.contains_key(&t), clock());
        // What the browser says is of now.
        (m.current, m.time) = (None, None);
    }

    /// Whether anything in the page is said to animate.
    fn names_motion(&mut self) -> bool {
        let generation = self.sheet_generation;
        if self.motion.in_sheets.is_none_or(|(g, _)| g != generation) {
            self.motion.in_sheets = Some((generation, oxide_css::dependence::names_motion(self.sheets_now())));
        }
        let m = &mut self.motion;
        if !m.in_elements {
            let new = (m.elements_read..self.doc.len()).filter_map(|i| self.doc.element(NodeId(i as u32))?.attr("style"));
            m.in_elements = new.into_iter().any(names_motion);
            m.elements_read = self.doc.len();
        }
        m.in_elements || m.in_sheets.is_some_and(|(_, any)| any) || !m.timeline.animations().is_empty()
    }

    /// A script looks at the page: its styles without animations, which start and stop as
    /// they do. `None`: the page has used up its time for that.
    pub fn look(&mut self) -> Option<Arc<Styles>> {
        let moment = self.moment();
        if let Some((m, styles)) = &self.motion.looked
            && *m == moment
            && !self.motion.news.0
            && self.motion.told.is_none()
        {
            return Some(styles.clone());
        }
        // (Pages without any animation may still be about to have one.)
        let share = if self.names_motion() || self.motion.news.0 { 0.5 } else { 0.1 };
        if !self.measuring.has_time(share) {
            return None;
        }
        let t = Instant::now();
        if let Some((doc, state, sheets)) = self.motion.told.take() {
            let styles = self.styles_of(doc, state, sheets);
            self.motion.looked = Some((moment, styles));
        }
        let new = self.all_styles();
        let old = self.motion.looked.take().map_or_else(|| new.clone(), |l| l.1);
        let now = self.motion_now();
        let m = &mut self.motion;
        let scripts = std::mem::take(&mut m.news.0).then(|| m.scripts_now(now));
        let before = m.timeline.animations().clone();
        let moved = m.timeline.restyled(now, Restyled { old: Some(&old), new: &new, doc: &self.doc, seen: &[], scripts });
        m.timeline.drop_events();
        if moved {
            m.current = None;
            for target in m.timeline.animations().differing(&before) {
                m.own.insert(target, m.updates + 1);
            }
        }
        note_seen(&mut m.seen, m.timeline.animations(), &self.doc, &old, &new);
        m.looked = Some((moment, new.clone()));
        self.measuring.spend(t.elapsed());
        Some(new)
    }

    /// `styles` as the animations have them now.
    pub fn animated(&mut self, styles: &Arc<Styles>) -> Arc<Styles> {
        if self.motion.timeline.animations().is_empty() {
            return styles.clone();
        }
        let now = self.motion_now();
        let m = &mut self.motion;
        if let Some((at, of, current)) = &m.current
            && *at == now
            && Arc::ptr_eq(of, styles)
        {
            return current.clone();
        }
        let current = m.timeline.animations().current(&self.doc, styles, now);
        m.current = Some((now, styles.clone(), current.clone()));
        current
    }

    /// The style of `target` now, if an animation has a part in it. `base`: without them.
    pub fn moving_style(
        &mut self,
        looked: Option<&Arc<Styles>>,
        target: Target,
        base: &oxide_css::style::ComputedStyle,
    ) -> Option<Arc<oxide_css::style::ComputedStyle>> {
        if !self.motion.timeline.animations().reach(&self.doc, target.node) {
            return None;
        }
        match looked {
            Some(styles) => self.animated(styles).of(target).cloned(),
            None => {
                let now = self.motion_now();
                self.motion.timeline.animations().style(target, base, now).map(Arc::new)
            }
        }
    }
}

/// What an update of the page tells the browser about its animations.
#[derive(Debug, Default)]
pub struct MotionNews {
    pub seen: Seen,
    pub scripts: Option<Vec<ScriptEffect>>,
    pub controls: Vec<Control>,
}

fn part(name: &str) -> Part {
    match name {
        "before" => Part::Before,
        "after" => Part::After,
        _ => Part::Element,
    }
}

fn part_name(p: Part) -> &'static str {
    match p {
        Part::Element => "",
        Part::Before => "before",
        Part::After => "after",
    }
}

/// `frameTime()`: the time of animations, in milliseconds.
fn frame_time(_: &mut Call) -> Result<Value> {
    Ok(with(|st| st.frame_time().1).into())
}

/// `running(node | null, subtree)`: the CSS transitions and animations of an element (of
/// all): `[[node, pseudo, transition, name, [delay, duration, iterations, direction, fill,
/// time, paused, rate]], …]`.
fn running(c: &mut Call) -> Result<Value> {
    let (node, subtree) = (c.num(0).map(|n| NodeId(n as u32)), c.truthy(1));
    let all = with(|st| {
        st.look();
        let now = st.motion_now();
        let (m, doc) = (&st.motion, &st.doc);
        let wanted = |n: NodeId| match node {
            None => true,
            Some(of) => n == of || subtree && doc.is_inclusive_ancestor(of, n),
        };
        m.timeline.running(now, wanted)
    });
    Ok(Value::list(all.into_iter().map(|r| {
        let t = &r.timing;
        let direction = [Direction::Normal, Direction::Reverse, Direction::Alternate, Direction::AlternateReverse];
        let fill = [Fill::None, Fill::Forwards, Fill::Backwards, Fill::Both];
        let numbers = [
            t.delay * 1e3,
            t.duration * 1e3,
            t.iterations,
            direction.iter().position(|d| *d == t.direction).unwrap_or(0) as f64,
            fill.iter().position(|f| *f == t.fill).unwrap_or(0) as f64,
            r.time * 1e3,
            r.paused as u8 as f64,
            r.rate,
        ];
        Value::list([
            Value::from(r.target.node.0),
            Value::from(part_name(r.target.part)),
            Value::from(r.transition),
            Value::from(r.name),
            Value::list(numbers.into_iter().map(Value::from)),
        ])
    })))
}

/// `runningFrames(node, pseudo, transition, name)`: `[[offset, easing, [property, value, …]], …]`.
fn running_frames(c: &mut Call) -> Result<Value> {
    let Some(node) = c.num(0) else { return Ok(Value::Null) };
    let target = Target { node: NodeId(node as u32), part: part(&c.str(1)?) };
    let (transition, name) = (c.truthy(2), c.str(3)?);
    let frames = with(|st| {
        let looked = st.look();
        let base = looked.as_ref().and_then(|s| s.of(target).cloned());
        let frames = st.motion.timeline.frames(target, transition, &name);
        frames
            .into_iter()
            .map(|(at, easing, values)| {
                let base = base.as_deref();
                let text = |(p, v): (Prop, Option<Val>)| {
                    let mut s = base?.clone();
                    if let Some(v) = v {
                        p.put(&mut s, v);
                    }
                    Some([p.name().to_string(), oxide_css::serialize::property(&s, p.name(), &Default::default())?])
                };
                (at, easing.to_css(), values.into_iter().filter_map(text).flatten().collect::<Vec<_>>())
            })
            .collect::<Vec<_>>()
    });
    let frame = |(at, easing, values): (f64, String, Vec<String>)| {
        Value::list([Value::from(at), Value::from(easing), Value::list(values.into_iter().map(Value::from))])
    };
    Ok(Value::list(frames.into_iter().map(frame)))
}

/// `controlMotion(node, pseudo, transition, name, time | null, paused, rate)`: a script plays
/// one of the page's transitions or animations (milliseconds; `null`: cancels it).
fn control_motion(c: &mut Call) -> Result<Value> {
    let (Some(node), rate) = (c.num(0), c.num(6).unwrap_or(1.0)) else { return Ok(Value::Undefined) };
    let target = Target { node: NodeId(node as u32), part: part(&c.str(1)?) };
    let time = if c.is_nullish(4) { None } else { c.num(4).map(|t| t / 1e3) };
    let control = Control { target, transition: c.truthy(2), name: c.str(3)?.to_string(), time, paused: c.truthy(5), rate };
    with(|st| {
        let now = st.motion_now();
        let m = &mut st.motion;
        // (What the browser wouldn't take ends the page.)
        let room = m.controls.len() < oxide_css::animate::MAX_EFFECTS;
        if room && control.is_valid() && m.timeline.control(&control, now) {
            m.timeline.drop_events();
            m.own.insert(target, m.updates + 1);
            m.current = None;
            m.controls.push(control);
            st.interaction_dirty = true;
        }
    });
    Ok(Value::Undefined)
}

/// `iterations()`: the animations that have begun another iteration since the last time,
/// `[node, pseudo, name, elapsed, …]`, and first the milliseconds until the next (-1: none).
fn iterations(_: &mut Call) -> Result<Value> {
    let (next, all) = with(|st| {
        let now = clock();
        let m = &mut st.motion;
        let (mut next, mut all, mut rounds) = (f64::INFINITY, Vec::new(), HashMap::new());
        for r in m.timeline.running(now, |_| true) {
            let t = &r.timing;
            let (at, end) = (r.time - t.delay, t.duration * t.iterations);
            if r.transition || r.paused || r.rate <= 0.0 || t.duration <= 0.0 || at >= end {
                continue;
            }
            let round = (at / t.duration).floor().max(0.0);
            let key = (r.target, r.name);
            if m.rounds.get(&key).is_some_and(|told| *told < round) {
                all.push((r.target, key.1.clone(), round * t.duration));
            }
            let due = if at < 0.0 { t.duration - at } else { (round + 1.0) * t.duration - at };
            if at + due < end {
                next = next.min(due / r.rate);
            }
            rounds.insert(key, round);
        }
        m.rounds = rounds;
        (next, all)
    });
    let next = if next.is_finite() { (next * 1e3).ceil() } else { -1.0 };
    let each = |(t, name, elapsed): (Target, String, f64)| {
        [Value::from(t.node.0), Value::from(part_name(t.part)), Value::from(name), Value::from(elapsed)]
    };
    Ok(Value::list([Value::from(next)].into_iter().chain(all.into_iter().flat_map(each))))
}

/// `easing(text)`: an easing function as CSS writes it (`null`: none).
/// `matrixOf(css)`: what a `transform` comes to, as the six numbers of `matrix()`. Nothing if
/// it isn't one, or if it depends on how large a box is.
fn matrix_of(c: &mut Call) -> Result<Value> {
    let v = oxide_css::parser::parse_values(&c.str(0)?);
    let whole = match oxide_css::transform::transform(&v, &oxide_css::values::LengthContext::new(16.0, 16.0, (0.0, 0.0))) {
        Some(None) => Some(oxide_css::transform::Transform::IDENTITY),
        Some(Some(f)) => Some(f.whole()),
        None => None,
    };
    let sized = whole.filter(|t| t.resolve((0.0, 0.0)) == t.resolve((1.0, 1.0)));
    Ok(sized.map_or(Value::Null, |t| {
        let m = t.resolve((0.0, 0.0));
        Value::list([m.a, m.b, m.c, m.d, m.e, m.f].map(f64::from))
    }))
}

fn easing(c: &mut Call) -> Result<Value> {
    Ok(parse_easing(&c.str(0)?).map(|e| e.to_css()).into())
}

fn parse_easing(css: &str) -> Option<Easing> {
    Easing::parse(oxide_css::values::single(&oxide_css::parser::parse_values(css))?)
}

/// `effect(id, node, pseudo, easing, [delay, duration, iterations, iterationStart, direction,
/// fill, time, paused, rate], [offset, …], [declarations, easing, …])` adds to the list of
/// what `element.animate()` runs (times in milliseconds).
fn effect(c: &mut Call) -> Result<Value> {
    let (Some(id), Some(node)) = (c.num(0), c.num(1)) else { return Ok(Value::Undefined) };
    let part = part(&c.str(2)?);
    let easing = parse_easing(&c.str(3)?).unwrap_or_default();
    let n = c.nums(4)?;
    let (offsets, texts) = (c.nums(5)?, c.strs(6)?);
    let &[delay, duration, iterations, iteration_start, direction, fill, time, paused, rate] = &n[..] else {
        return Ok(Value::Undefined);
    };
    let direction = [Direction::Normal, Direction::Reverse, Direction::Alternate, Direction::AlternateReverse][direction as usize & 3];
    let fill = [Fill::None, Fill::Forwards, Fill::Backwards, Fill::Both][fill as usize & 3];
    let timing = Timing { delay: delay / 1e3, duration: duration / 1e3, iterations, iteration_start, direction, fill, easing };
    let frames = offsets
        .iter()
        .zip(texts.as_chunks().0)
        .map(|(at, [css, easing])| (*at, css.clone(), parse_easing(easing).unwrap_or_default()))
        .collect();
    let node = NodeId(node as u32);
    let e = ScriptEffect { id: id as u32, node, part, timing, time: time / 1e3, paused: paused != 0.0, rate, frames };
    with(|st| {
        // (What the browser wouldn't take ends the page.)
        let room = st.motion.making.len() < oxide_css::animate::MAX_EFFECTS;
        if room && node.index() < st.doc.len() && e.is_valid() {
            st.motion.making.push(e);
        }
    });
    Ok(Value::Undefined)
}

/// `effects()`: the list is complete.
fn effects(_: &mut Call) -> Result<Value> {
    with(|st| {
        let at = st.motion_now();
        let m = &mut st.motion;
        m.scripts = std::mem::take(&mut m.making);
        // More than the browser takes.
        let mut size = 0;
        m.scripts.retain(|s| {
            size += s.size();
            size <= oxide_css::animate::MAX_SCRIPT_SIZE
        });
        m.scripts_at = at;
        m.news = (true, true);
        st.interaction_dirty = true;
    });
    Ok(Value::Undefined)
}

pub(crate) const NATIVES: &[(&str, Native, usize)] = &[
    ("easing", easing, 1),
    ("matrixOf", matrix_of, 1),
    ("effect", effect, 7),
    ("effects", effects, 0),
    ("frameTime", frame_time, 0),
    ("running", running, 2),
    ("runningFrames", running_frames, 4),
    ("controlMotion", control_motion, 7),
    ("iterations", iterations, 0),
];
