//! CSS Grid layout (a practical subset of CSS Grid Level 2).
//!
//! 1. Expand the explicit track lists (`repeat()`, including `auto-fill` / `auto-fit`).
//! 2. Place items: explicit lines, spans and named areas first, then auto-placement
//!    (sparse or `dense`, row- or column-major) into an occupancy grid. Implicit tracks
//!    follow `grid-auto-rows` / `-columns`, on both sides of the explicit ones. Tracks of
//!    `auto-fit` nothing is in are taken out again, with their gaps.
//! 3. Size columns: each track starts at its minimum (fixed, or what the items in it ask
//!    for, those over several tracks after the others), grows towards its limit with the
//!    free space, and `fr` tracks share what is left.
//! 4. Lay items out at their area widths; size rows from their heights in the same way,
//!    with `fr` rows sharing a definite container height.
//! 5. Align items in their areas (stretch by default) and the tracks in the container.
//!
//! A `subgrid` takes the tracks it spans in the grid around it: what is in it asks for room
//! there (steps 3 and 4), and it is laid out with what came of that ([`Around`]).
//!
//! Not covered: baselines of items in subgrids, and last baselines.

use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use oxide_css::grid::{Breadth, GridLine, Repeat, Track, TrackEntry, Tracks};
use oxide_css::style::{Alignment, Display, Overflow, Position};
use oxide_css::values::{ContentSize, LengthPercentage as LP, LengthPercentageAuto as LPA};

use super::{Bfc, Ctx, border, border_box_height, border_box_width, gap, margins, padding, scrolls};
use crate::boxes::{BoxKind, LayoutBox, Replaced};
use crate::display::Fragment;

/// Tracks a grid can have on each axis. Lines and spans past them are the last (as in
/// other browsers, with limits of their own).
const MAX_TRACKS: usize = 10_000;

/// Cells looked at to place a grid's items; past that, items may overlap.
const MAX_CELLS: usize = 5_000_000;

/// Names a grid's lines can have on each axis, as a short rule can repeat many; the rest
/// have none.
const MAX_NAMES: usize = 100_000;

/// An item's placement: half-open ranges of track indices.
#[derive(Debug, Clone)]
struct Area {
    rows: Range<usize>,
    cols: Range<usize>,
}

/// The lines that have a name, by it, from the first on.
#[derive(Debug, Clone, Default)]
struct Names<'a>(HashMap<std::borrow::Cow<'a, str>, Vec<usize>>);

impl<'a> Names<'a> {
    fn add(&mut self, line: usize, names: impl IntoIterator<Item = impl Into<std::borrow::Cow<'a, str>>>) {
        for n in names {
            let lines = self.0.entry(n.into()).or_default();
            if lines.last() != Some(&line) {
                lines.push(line);
            }
        }
    }

    /// The line a placement names, of a grid whose last explicit line is `last`. Every
    /// implicit line has every name (CSS Grid §8.3); those before the first are negative.
    fn line(&self, name: &str, nth: i32, last: usize) -> isize {
        let lines = self.0.get(name).map_or(&[][..], Vec::as_slice);
        let i = nth.unsigned_abs() as usize;
        match (nth > 0, i <= lines.len()) {
            (true, true) => lines[i - 1] as isize,
            (true, false) => (last + i - lines.len()) as isize,
            (false, true) => lines[lines.len() - i] as isize,
            (false, false) => lines.len() as isize - i as isize,
        }
    }

    /// The `n`th line called `name` past (`on`) or before `from`. Every implicit line has
    /// every name.
    fn from(&self, from: isize, n: usize, name: &str, last: usize, on: bool) -> isize {
        let lines = self.0.get(name).map_or(&[][..], Vec::as_slice);
        if on {
            let ahead = &lines[lines.partition_point(|l| *l as isize <= from)..];
            // (Implicit lines before the first one have the name too.)
            let before = (-1 - from).max(0) as usize;
            if n <= before {
                return from + n as isize;
            }
            let n = n - before;
            ahead.get(n - 1).map_or_else(|| from.max(last as isize) + (n - ahead.len()) as isize, |l| *l as isize)
        } else {
            let behind = &lines[..lines.partition_point(|l| (*l as isize) < from)];
            behind.len().checked_sub(n).map_or_else(|| from.min(0) - (n - behind.len()) as isize, |i| behind[i] as isize)
        }
    }

    /// Gives every line another place, in the same order.
    fn move_to(&mut self, to: impl Fn(usize) -> usize) {
        for lines in self.0.values_mut() {
            lines.iter_mut().for_each(|l| *l = to(*l));
            lines.dedup();
        }
    }

    /// The names of the lines around the tracks `r`, for a subgrid in them. An area that
    /// is only partly there begins or ends with it.
    fn within(&self, r: &Range<usize>) -> Names<'static> {
        let mut out = HashMap::new();
        for (name, lines) in &self.0 {
            let mut here: Vec<usize> = lines.iter().filter(|l| (r.start..=r.end).contains(l)).map(|l| l - r.start).collect();
            if here.is_empty() {
                let other = |from: &str, to: &str| {
                    let base = name.strip_suffix(from)?;
                    self.0.get(format!("{base}{to}").as_str())?.first().copied()
                };
                if lines[0] < r.start && other("-start", "-end").is_some_and(|e| e > r.start) {
                    here.push(0);
                } else if lines[0] > r.end && other("-end", "-start").is_some_and(|s| s < r.end) {
                    here.push(r.len());
                }
            }
            if !here.is_empty() {
                out.insert(std::borrow::Cow::Owned(name.to_string()), here);
            }
        }
        Names(out)
    }

    /// The first line called `name-start` or `name-end`.
    fn side(&self, name: &str, is_end: bool) -> Option<usize> {
        if self.0.is_empty() {
            return None;
        }
        self.0.get(format!("{name}{}", if is_end { "-end" } else { "-start" }).as_str()).map(|l| l[0])
    }
}

/// Expands a track list for `available` px (for `auto-fill` / `auto-fit` counts). Also says
/// which tracks go away if they stay empty.
fn expand<'a>(list: &'a [TrackEntry], available: Option<f32>, gap: f32) -> (Vec<Track>, Names<'a>, Range<usize>) {
    let fixed_size = |t: &Track, avail: f32| match (t.min, t.max) {
        (_, Breadth::Fixed(l)) => Some(l.resolve(avail)),
        (Breadth::Fixed(l), _) => Some(l.resolve(avail)),
        _ => None,
    };
    let (mut out, mut names, mut fit) = (Vec::new(), Names::default(), 0..0);
    if matches!(list.first(), Some(TrackEntry::Subgrid)) {
        // (There is no grid around this one.)
        return (out, names, fit);
    }
    let mut left = MAX_NAMES;
    let mut repeat = |out: &mut Vec<Track>, names: &mut Names<'a>, n: usize, ts: &[Track], of: &'a [Vec<String>]| {
        for _ in 0..n.min(MAX_TRACKS / ts.len().max(1) + 1) {
            for (i, of) in of.iter().enumerate() {
                let of = &of[..of.len().min(left)];
                left -= of.len();
                names.add(out.len() + i, of);
            }
            out.extend(ts.iter().copied());
        }
    };
    for e in list {
        match e {
            TrackEntry::Track(t) => out.push(*t),
            TrackEntry::Names(of) => names.add(out.len(), of),
            TrackEntry::Subgrid => {}
            TrackEntry::Repeat(Repeat::Count(n), ts, of) => repeat(&mut out, &mut names, *n as usize, ts, of),
            TrackEntry::Repeat(kind, ts, of) => {
                // As many repetitions as fit (at least one).
                let others: f32 = list
                    .iter()
                    .filter_map(|o| match o {
                        TrackEntry::Track(t) => fixed_size(t, available.unwrap_or(0.0)).map(|v| v + gap),
                        _ => None,
                    })
                    .sum();
                let one: f32 = ts.iter().map(|t| fixed_size(t, available.unwrap_or(0.0)).unwrap_or(0.0) + gap).sum();
                let n = match available {
                    Some(a) if one > 0.0 => (((a - others + gap) / one).floor() as usize).max(1),
                    _ => 1,
                };
                let first = out.len();
                repeat(&mut out, &mut names, n.min(1000), ts, of);
                if *kind == Repeat::AutoFit {
                    fit = first..out.len().min(MAX_TRACKS);
                }
            }
        }
        if out.len() >= MAX_TRACKS {
            out.truncate(MAX_TRACKS);
            break;
        }
    }
    (out, names, fit)
}

/// The lines around an absolutely positioned child on one axis, of a grid with so many
/// `tracks`, `explicit` of them said. `None`: the edge of the grid (§9.1).
fn lines_around(start: &GridLine, end: &GridLine, axis: &Axis, tracks: usize, names: &Names<'_>) -> (Option<usize>, Option<usize>) {
    let line = |l: &GridLine, is_end: bool| {
        let said = |i: isize| axis.line_of(i + axis.before as isize);
        let named = |i: isize| usize::try_from(i).ok();
        let last = axis.line_of((axis.before + axis.explicit) as isize)?;
        let at = match l {
            GridLine::Line(n) if *n > 0 => said(*n as isize - 1)?,
            GridLine::Line(n) => said(axis.explicit as isize + 1 + *n as isize)?,
            GridLine::Name(name) => names.side(name, is_end).or_else(|| named(names.line(name, 1, last)))?,
            GridLine::Nth(n, name) => named(names.line(name, *n, last))?,
            _ => return None,
        };
        // Lines that aren't there don't count.
        (at <= tracks).then_some(at)
    };
    let spans = |l: &GridLine| if let GridLine::Span(n) = l { Some(*n as usize) } else { None };
    match (line(start, false), line(end, true)) {
        (Some(s), Some(e)) if s > e => (Some(e), Some(s)),
        (Some(s), Some(e)) if s == e => (Some(s), (s < tracks).then_some(s + 1)),
        (Some(s), None) => (Some(s), spans(end).and_then(|n| s.checked_add(n)).filter(|e| *e <= tracks)),
        (None, Some(e)) => (spans(start).and_then(|n| e.checked_sub(n)), Some(e)),
        lines => lines,
    }
}

/// Resolves one axis of an item's placement against the explicit grid. Returns the
/// start (if definite; negative: before the first line) and the span.
fn resolve_axis(start: &GridLine, end: &GridLine, explicit: usize, names: &Names<'_>) -> (Option<isize>, usize) {
    const MOST: isize = MAX_TRACKS as isize;
    let line = |l: &GridLine, is_end: bool| -> Option<isize> {
        match l {
            GridLine::Line(n) if *n > 0 => Some(*n as isize - 1),
            GridLine::Line(n) => Some(explicit as isize + 1 + *n as isize),
            GridLine::Name(name) => Some(names.side(name, is_end).map_or_else(|| names.line(name, 1, explicit), |l| l as isize)),
            GridLine::Nth(n, name) => Some(names.line(name, *n, explicit)),
            _ => None,
        }
    };
    let (s, e) = (line(start, false), line(end, true));
    let (s, e) = (s.map(|s| s.clamp(-MOST, MOST - 1)), e.map(|e| e.clamp(1 - MOST, MOST)));
    let spans = |n: &u32| (*n as usize).min(MAX_TRACKS);
    let (start, span) = match (s, e) {
        (Some(s), Some(e)) => {
            let (a, b) = if e > s {
                (s, e)
            } else if e < s {
                (e, s)
            } else {
                (s, s + 1)
            };
            (Some(a), (b - a) as usize)
        }
        (Some(s), None) => {
            let span = match end {
                GridLine::Span(n) => spans(n),
                GridLine::SpanTo(n, name) => (names.from(s, spans(n), name, explicit, true) - s) as usize,
                _ => 1,
            };
            (Some(s), span)
        }
        (None, Some(e)) => {
            let span = match start {
                GridLine::Span(n) => spans(n),
                GridLine::SpanTo(n, name) => (e - names.from(e, spans(n), name, explicit, false)) as usize,
                _ => 1,
            };
            let start = (e - span as isize).max(-MOST);
            (Some(start), (e - start) as usize)
        }
        (None, None) => {
            let span = match (start, end) {
                (GridLine::Span(n), _) | (_, GridLine::Span(n)) => spans(n),
                _ => 1,
            };
            (None, span.max(1))
        }
    };
    (start, span.min((MOST - start.unwrap_or(0)) as usize).max(1))
}

/// An item placed on at most one axis: (item, row start, row span, column start,
/// column span).
type Partial = (usize, Option<usize>, usize, Option<usize>, usize);

#[derive(Default)]
struct Occupancy {
    cells: std::collections::HashSet<(usize, usize)>,
    /// Cells looked at so far ([`MAX_CELLS`]).
    work: std::cell::Cell<usize>,
}

impl Occupancy {
    fn free(&self, a: &Area) -> bool {
        a.rows.clone().all(|r| {
            a.cols.clone().all(|c| {
                self.work.set(self.work.get() + 1);
                self.work.get() > MAX_CELLS || !self.cells.contains(&(r, c))
            })
        })
    }

    fn take(&mut self, a: &Area) {
        for r in a.rows.clone() {
            for c in a.cols.clone() {
                self.work.set(self.work.get() + 1);
                if self.work.get() > MAX_CELLS {
                    return;
                }
                self.cells.insert((r, c));
            }
        }
    }
}

/// The size of track `i`: explicit, or implicit (cycling the auto tracks, away from the
/// explicit ones on both sides), with so many `before` the first explicit one.
fn track_at(explicit: &[Track], auto: &[Track], before: usize, i: usize) -> Track {
    let implicit = |n: usize| auto.get(n % auto.len().max(1)).copied().unwrap_or(Track::AUTO);
    match i.checked_sub(before) {
        None => implicit(auto.len().saturating_sub(1 + (before - 1 - i) % auto.len().max(1))),
        Some(i) => explicit.get(i).copied().unwrap_or_else(|| implicit(i - explicit.len())),
    }
}

/// What the items in a track ask of it.
#[derive(Debug, Clone, Copy, Default)]
struct Contribution {
    /// The least an `auto` track may be: less than the content for items that scroll or
    /// have a `min-width` / `min-height` (CSS Grid §6.6).
    least: f32,
    min: f32,
    max: f32,
}

impl Contribution {
    fn grow(&mut self, least: f32, min: f32, max: f32) {
        *self = Self { least: self.least.max(least), min: self.min.max(min), max: self.max.max(max) };
    }
}

/// The least an item's track may be on one axis, without margins: `content` unless its
/// size or its minimum says otherwise, or it scrolls. `edges` are its border and padding.
fn least(size: LPA, min: LPA, overflow: Overflow, content: f32, edges: f32, outer: impl Fn(LP) -> f32) -> f32 {
    let fixed = |l: LPA| l.lp().filter(|l| l.percent == 0.0);
    if fixed(size).is_some() {
        return content;
    }
    match min {
        LPA::Content(_) => content,
        LPA::Auto if scrolls(overflow) => edges,
        LPA::Auto => content,
        // A share of a track that has no size yet.
        _ => fixed(min).map_or(edges, outer).max(edges),
    }
}

/// Sizes tracks from what the items in them ask for. `available` is the space for tracks
/// (without gaps), if definite; `stretch` lets `auto` tracks take what is left of it.
fn size_tracks(tracks: &[Track], contrib: &[Contribution], available: Option<f32>, basis: f32, stretch: bool) -> Vec<f32> {
    let n = tracks.len();
    let mut base = vec![0.0f32; n];
    let mut limit = vec![f32::INFINITY; n];
    let mut flex = vec![0.0f32; n];
    for (i, t) in tracks.iter().enumerate() {
        let Contribution { least, min: cmin, max: cmax } = contrib[i];
        base[i] = match t.min {
            Breadth::Fixed(l) => l.resolve(basis),
            Breadth::MaxContent => cmax,
            Breadth::MinContent => cmin,
            Breadth::Auto | Breadth::Fr(_) | Breadth::FitContent(_) => least,
        };
        limit[i] = match t.max {
            Breadth::Fixed(l) => l.resolve(basis),
            Breadth::FitContent(l) => cmax.min(l.resolve(basis)),
            Breadth::MinContent => cmin,
            Breadth::Auto | Breadth::MaxContent => cmax,
            Breadth::Fr(f) => {
                flex[i] = f;
                f32::INFINITY
            }
        }
        .max(base[i]);
    }
    let Some(avail) = available else {
        // Indefinite space: grow to limits, and flexible tracks as large per `fr` as the one
        // that needs the most.
        let unit = (0..n).filter(|&i| flex[i] > 0.0).map(|i| base[i].max(contrib[i].max) / flex[i].max(1.0)).fold(0.0, f32::max);
        return (0..n)
            .map(|i| if flex[i] > 0.0 { base[i].max(unit * flex[i]) } else { limit[i].min(base[i].max(contrib[i].max)) })
            .collect();
    };
    // Grow non-flexible tracks towards their limits, evenly.
    let mut free = avail - base.iter().sum::<f32>();
    let mut sizes = base.clone();
    for _ in 0..n {
        if free <= 0.01 {
            break;
        }
        let growable: Vec<usize> = (0..n).filter(|&i| flex[i] == 0.0 && sizes[i] < limit[i]).collect();
        if growable.is_empty() {
            break;
        }
        let share = free / growable.len() as f32;
        for i in growable {
            let add = share.min(limit[i] - sizes[i]);
            sizes[i] += add;
            free -= add;
        }
    }
    // `auto` tracks stretch (CSS Grid §12.8), unless flexible ones take the rest.
    let autos: Vec<usize> = (0..n).filter(|&i| tracks[i].max == Breadth::Auto).collect();
    if stretch && free > 0.01 && !autos.is_empty() && flex.iter().all(|f| *f == 0.0) {
        for &i in &autos {
            sizes[i] += free / autos.len() as f32;
        }
    }
    // Flexible tracks share what's left; a track whose share is below its base keeps its
    // base and drops out (CSS Grid §12.7.1).
    let mut flexible: Vec<usize> = (0..n).filter(|&i| flex[i] > 0.0).collect();
    let mut shares: Vec<bool> = flex.iter().map(|f| *f > 0.0).collect();
    loop {
        if flexible.is_empty() {
            break;
        }
        let fixed_part: f32 = (0..n).filter(|&i| !shares[i]).map(|i| sizes[i]).sum();
        let total_fr: f32 = flexible.iter().map(|&i| flex[i]).sum::<f32>().max(1.0);
        let unit = ((avail - fixed_part) / total_fr).max(0.0);
        let too_small: Vec<usize> = flexible.iter().copied().filter(|&i| unit * flex[i] < base[i]).collect();
        if too_small.is_empty() {
            for &i in &flexible {
                sizes[i] = unit * flex[i];
            }
            break;
        }
        for i in too_small {
            sizes[i] = base[i];
            shares[i] = false;
        }
        flexible.retain(|&i| shares[i]);
    }
    sizes
}

/// The least and the most room tracks take in a container that is as wide as they are.
fn natural_sizes(tracks: &[Track], contrib: &[Contribution]) -> (Vec<f32>, Vec<f32>) {
    // Every flexible track is as large, per `fr`, as the one that needs the most.
    let unit = tracks.iter().zip(contrib).filter_map(|(t, c)| if let Breadth::Fr(f) = t.max { Some(c.max / f.max(1.0)) } else { None });
    let unit = unit.fold(0.0, f32::max);
    tracks
        .iter()
        .zip(contrib)
        .map(|(t, c)| {
            let min = match t.min {
                Breadth::Fixed(l) => l.px,
                Breadth::MaxContent => c.max,
                Breadth::MinContent => c.min,
                Breadth::Auto | Breadth::Fr(_) | Breadth::FitContent(_) => c.least,
            };
            let max = match t.max {
                Breadth::Fixed(l) => l.px,
                Breadth::FitContent(l) if l.percent == 0.0 => c.max.min(l.px),
                Breadth::FitContent(_) => c.max,
                Breadth::MinContent => c.min,
                Breadth::Auto | Breadth::MaxContent => c.max,
                Breadth::Fr(f) => unit * f,
            };
            (min, max.max(min))
        })
        .unzip()
}

fn stretches(align: Alignment) -> bool {
    matches!(align, Alignment::Normal | Alignment::Stretch)
}

/// Offsets of track starts after `align`ing them in `space` (start, center, end, space-*).
fn track_offsets(sizes: &[f32], gap: f32, space: Option<f32>, align: Alignment) -> Vec<f32> {
    let used: f32 = sizes.iter().sum::<f32>() + gap * sizes.len().saturating_sub(1) as f32;
    let free = space.map_or(0.0, |s| (s - used).max(0.0));
    let k = sizes.len() as f32;
    let (mut at, between) = match align {
        Alignment::Center => (free / 2.0, 0.0),
        Alignment::End | Alignment::FlexEnd | Alignment::Right => (free, 0.0),
        Alignment::SpaceBetween if k > 1.0 => (0.0, free / (k - 1.0)),
        Alignment::SpaceAround if k > 0.0 => (free / (2.0 * k), free / k),
        Alignment::SpaceEvenly => (free / (k + 1.0), free / (k + 1.0)),
        _ => (0.0, 0.0),
    };
    let mut out = Vec::with_capacity(sizes.len());
    for s in sizes {
        out.push(at);
        at += s + gap + between;
    }
    out
}

/// What a subgrid gets from the grid around it on one axis: that many tracks, the names of
/// the lines around them, and (once known) how large they are in its content box, with the
/// `gap` it has itself.
#[derive(Debug, Clone, Default)]
struct Shared {
    tracks: usize,
    names: Names<'static>,
    sizes: Vec<f32>,
    gap: f32,
}

/// What a subgrid gets on each axis; `None`: that one is its own.
#[derive(Debug, Clone, Default)]
pub(super) struct Around {
    cols: Option<Shared>,
    rows: Option<Shared>,
}

impl Around {
    /// A number that tells this from others, for [`Given`](super::memo::Given).
    pub(super) fn key(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::hash::DefaultHasher::new();
        for s in [&self.cols, &self.rows] {
            let Some(s) = s else {
                0u8.hash(&mut h);
                continue;
            };
            let mut names = 0u64;
            for n in &s.names.0 {
                let mut one = std::hash::DefaultHasher::new();
                n.hash(&mut one);
                names ^= one.finish();
            }
            (s.tracks, names, s.gap.to_bits()).hash(&mut h);
            s.sizes.iter().for_each(|v| v.to_bits().hash(&mut h));
        }
        h.finish() | 1
    }
}

/// A grid's items, their areas and its tracks.
struct Placed<'t> {
    items: Vec<&'t LayoutBox>,
    areas: Vec<Area>,
    cols: Vec<Track>,
    rows: Vec<Track>,
    col_names: Names<'t>,
    row_names: Names<'t>,
    /// Its columns and rows as its lists have them.
    axes: [Axis; 2],
}

/// How the tracks on one axis go with those of the lists.
#[derive(Default)]
struct Axis {
    /// How many the list makes.
    listed: usize,
    /// The same, with those of named areas.
    explicit: usize,
    /// How many are before them.
    before: usize,
    /// Those that were taken out, by where they were.
    gone: Vec<usize>,
}

impl Axis {
    /// Where the line that was `i`th is now, if there can be such a line.
    fn line_of(&self, i: isize) -> Option<usize> {
        let i = usize::try_from(i).ok()?;
        Some(i - self.gone.partition_point(|g| *g < i))
    }

    /// The sizes of all tracks, with those that were taken out.
    fn all(&self, sizes: &[f32]) -> Vec<f32> {
        let mut out = sizes.to_vec();
        self.gone.iter().for_each(|g| out.insert((*g).min(out.len()), 0.0));
        out
    }

    /// Takes the tracks among `fit` out that no item is in.
    fn take_out<'a>(
        &mut self,
        fit: Range<usize>,
        tracks: &mut Vec<Track>,
        names: &mut Names<'_>,
        areas: impl Iterator<Item = &'a mut Range<usize>>,
    ) {
        let mut areas: Vec<_> = areas.collect();
        let mut used = vec![false; tracks.len()];
        areas.iter().for_each(|a| used[(*a).clone()].fill(true));
        self.gone = (fit.start + self.before..fit.end + self.before).filter(|i| !used[*i]).collect();
        if self.gone.is_empty() {
            return;
        }
        let to = |l: usize| l - self.gone.partition_point(|g| *g < l);
        areas.iter_mut().for_each(|a| **a = to(a.start)..to(a.end));
        names.move_to(to);
        let mut i = 0;
        tracks.retain(|_| {
            i += 1;
            self.gone.binary_search(&(i - 1)).is_err()
        });
    }
}

impl Placed<'_> {
    /// What item `k`, if it is a subgrid, gets from this grid to place its own items.
    fn around(&self, k: usize) -> Around {
        let (it, a) = (self.items[k], &self.areas[k]);
        let share = |subgrid: bool, names: &Names<'_>, r: &Range<usize>| {
            subgrid.then(|| Shared { tracks: r.len(), names: names.within(r), ..Default::default() })
        };
        let (cols, rows) = subgrid(it);
        Around { cols: share(cols, &self.col_names, &a.cols), rows: share(rows, &self.row_names, &a.rows) }
    }
}

/// On which axes a box takes the tracks of the grid around it: its columns, its rows.
fn subgrid(b: &LayoutBox) -> (bool, bool) {
    let is = |l: &[TrackEntry]| matches!(l.first(), Some(TrackEntry::Subgrid)) && is_grid(b);
    (is(&b.style.grid_template_columns), is(&b.style.grid_template_rows))
}

/// Places a grid's items (steps 1 and 2), in `content_w` px if that is known.
fn place<'t>(b: &'t LayoutBox, content_w: Option<f32>, spec_h: Option<f32>, around: Option<&Around>) -> Placed<'t> {
    let s = &*b.style;
    let mut items: Vec<&'t LayoutBox> = Vec::new();
    for c in &b.children {
        if c.is_out_of_flow() {
            continue;
        }
        items.push(c);
    }
    items.sort_by_key(|c| c.style.order);
    let areas = s.grid_template_areas.clone();

    // 1. Explicit tracks (template areas can widen the explicit grid).
    let shared = |of: Option<&Shared>, list: &'t [TrackEntry]| {
        of.map(|of| {
            let mut names = Names(of.names.0.iter().map(|(n, l)| (n.clone(), l.clone())).collect());
            let own = list.iter().filter_map(|e| if let TrackEntry::Names(n) = e { Some(n) } else { None });
            own.take(of.tracks + 1).enumerate().for_each(|(i, n)| names.add(i, n));
            (vec![Track::AUTO; of.tracks], names, 0..0)
        })
    };
    let (shared_cols, shared_rows) = (around.and_then(|a| a.cols.as_ref()), around.and_then(|a| a.rows.as_ref()));
    let col_gap = gap(s.column_gap).resolve(content_w.unwrap_or(0.0));
    let row_gap = gap(s.row_gap).resolve(spec_h.unwrap_or(0.0));
    let (mut cols, mut col_names, fit_cols) =
        shared(shared_cols, &s.grid_template_columns).unwrap_or_else(|| expand(&s.grid_template_columns, content_w, col_gap));
    let (mut rows, mut row_names, fit_rows) =
        shared(shared_rows, &s.grid_template_rows).unwrap_or_else(|| expand(&s.grid_template_rows, spec_h, row_gap));
    let listed = [cols.len(), rows.len()];
    if let Some(a) = &areas {
        // An area names the lines around it.
        for (name, r, c) in &a.areas {
            for (names, side) in [(&mut row_names, r), (&mut col_names, c)] {
                names.add(side.start, [format!("{name}-start")]);
                names.add(side.end, [format!("{name}-end")]);
            }
        }
        while cols.len() < a.cols && shared_cols.is_none() {
            cols.push(track_at(&[], &s.grid_auto_columns, 0, cols.len()));
        }
        while rows.len() < a.rows && shared_rows.is_none() {
            rows.push(track_at(&[], &s.grid_auto_rows, 0, rows.len()));
        }
    }
    if areas.is_some() || around.is_some() {
        for lines in col_names.0.values_mut().chain(row_names.0.values_mut()) {
            lines.sort_unstable();
            lines.dedup();
        }
    }
    let (explicit_cols, explicit_rows) = (cols.len(), rows.len());

    // 2. Placement.
    let mut occ = Occupancy::default();
    let mut placed: Vec<Option<Area>> = vec![None; items.len()];
    let mut partial: Vec<Partial> = Vec::new();
    let said: Vec<_> = items
        .iter()
        .map(|it| {
            let st = &it.style;
            let rows = resolve_axis(&st.grid_row_start, &st.grid_row_end, explicit_rows, &row_names);
            (rows, resolve_axis(&st.grid_column_start, &st.grid_column_end, explicit_cols, &col_names))
        })
        .collect();
    // Items may be before the first line: everything moves on by so much.
    let first = |starts: &mut dyn Iterator<Item = Option<isize>>| starts.flatten().min().map_or(0, |s| (-s).max(0) as usize);
    let rows_before = if shared_rows.is_some() { 0 } else { first(&mut said.iter().map(|(r, _)| r.0)) };
    let cols_before = if shared_cols.is_some() { 0 } else { first(&mut said.iter().map(|(_, c)| c.0)) };
    for (names, by) in [(&mut row_names, rows_before), (&mut col_names, cols_before)] {
        if by > 0 {
            names.move_to(|l| l + by);
        }
    }
    let on = |s: Option<isize>, by: usize| s.map(|s| (s + by as isize).max(0) as usize);
    for (k, ((rs, rspan), (cs, cspan))) in said.into_iter().enumerate() {
        let (rs, cs) = (on(rs, rows_before), on(cs, cols_before));
        if let (Some(r), Some(c)) = (rs, cs) {
            let a = Area { rows: r..r + rspan, cols: c..c + cspan };
            occ.take(&a);
            placed[k] = Some(a);
        } else {
            partial.push((k, rs, rspan, cs, cspan));
        }
    }
    let flow = s.grid_auto_flow;
    // Those that say their row (in a flow of rows) come before the rest.
    partial.sort_by_key(|p| if flow.column { p.3 } else { p.1 }.is_none());
    // The auto-placement cursor walks the minor axis as far as anything reaches that says
    // where it is, and as is needed for the largest span.
    let known = placed.iter().flatten().map(|a| if flow.column { a.rows.end } else { a.cols.end });
    let part = partial.iter().map(|p| if flow.column { p.1.unwrap_or(0) + p.2 } else { p.3.unwrap_or(0) + p.4 });
    let minor = match if flow.column { shared_rows } else { shared_cols } {
        Some(s) => s.tracks.max(1),
        None => {
            let listed = if flow.column { rows_before + explicit_rows } else { cols_before + explicit_cols };
            known.chain(part).max().unwrap_or(0).max(listed).max(1)
        }
    };
    let (mut cur_major, mut cur_minor) = (0usize, 0usize);
    // Where the last such item ended in each row.
    let mut ends: HashMap<usize, usize> = HashMap::new();
    for (k, rs, rspan, cs, cspan) in partial {
        let (fixed_major, major_span, fixed_minor, minor_span) = if flow.column { (cs, cspan, rs, rspan) } else { (rs, rspan, cs, cspan) };
        let minor_len = minor.max(minor_span);
        if flow.dense {
            (cur_major, cur_minor) = (0, 0);
        }
        let mk = |major: usize, m: usize| {
            if flow.column {
                Area { rows: m..m + minor_span, cols: major..major + major_span }
            } else {
                Area { rows: major..major + major_span, cols: m..m + minor_span }
            }
        };
        let area = match (fixed_major, fixed_minor) {
            // Fixed on the major axis: first free slot along it.
            (Some(major), _) => {
                let end = ends.entry(major).or_default();
                let found = (if flow.dense { 0 } else { *end }..).map(|m| mk(major, m)).find(|a| occ.free(a));
                if let Some(a) = &found {
                    *end = if flow.column { a.rows.end } else { a.cols.end };
                }
                found
            }
            // Fixed on the minor axis: first free line at or after the cursor.
            (None, Some(m)) => {
                let start = if m < cur_minor { cur_major + 1 } else { cur_major };
                let found = (start..).map(|major| mk(major, m)).find(|a| occ.free(a));
                if let Some(a) = &found {
                    (cur_major, cur_minor) = (if flow.column { a.cols.start } else { a.rows.start }, m);
                }
                found
            }
            (None, None) => {
                let mut found = None;
                let (mut major, mut m) = (cur_major, cur_minor);
                while found.is_none() {
                    if m + minor_span > minor_len {
                        major += 1;
                        m = 0;
                        continue;
                    }
                    let a = mk(major, m);
                    if occ.free(&a) {
                        found = Some(a);
                    } else {
                        m += 1;
                    }
                }
                if let Some(a) = &found {
                    let (maj, min_end) = if flow.column { (a.cols.start, a.rows.end) } else { (a.rows.start, a.cols.end) };
                    cur_major = maj;
                    cur_minor = min_end;
                }
                found
            }
        };
        if let Some(a) = area {
            occ.take(&a);
            placed[k] = Some(a);
        }
    }
    let mut placed: Vec<Area> = placed.into_iter().map(|a| a.unwrap_or(Area { rows: 0..1, cols: 0..1 })).collect();
    // A subgrid has no tracks but those it was given.
    let within = |r: &mut Range<usize>, n: usize| {
        let start = r.start.min(n.saturating_sub(1));
        *r = start..r.end.clamp(start + 1, n.max(1));
    };
    for a in &mut placed {
        if let Some(c) = shared_cols {
            within(&mut a.cols, c.tracks);
        }
        if let Some(r) = shared_rows {
            within(&mut a.rows, r.tracks);
        }
    }
    let n_cols = placed.iter().map(|a| a.cols.end).max().unwrap_or(0).max(cols_before + explicit_cols).max(1);
    let n_rows = placed.iter().map(|a| a.rows.end).max().unwrap_or(0).max(rows_before + explicit_rows);
    cols = (0..n_cols).map(|i| track_at(&cols[..explicit_cols], &s.grid_auto_columns, cols_before, i)).collect();
    rows = (0..n_rows).map(|i| track_at(&rows[..explicit_rows], &s.grid_auto_rows, rows_before, i)).collect();
    let mut axes = [
        Axis { listed: listed[0], explicit: explicit_cols, before: cols_before, gone: Vec::new() },
        Axis { listed: listed[1], explicit: explicit_rows, before: rows_before, gone: Vec::new() },
    ];
    axes[0].take_out(fit_cols, &mut cols, &mut col_names, placed.iter_mut().map(|a| &mut a.cols));
    axes[1].take_out(fit_rows, &mut rows, &mut row_names, placed.iter_mut().map(|a| &mut a.rows));
    Placed { items, areas: placed, cols, rows, col_names, row_names, axes }
}

/// What items ask of tracks: those in one alone, and those over several.
struct Asked {
    single: Vec<Contribution>,
    /// Tracks that no item is in alone: they have no limit of their own yet, and so get what
    /// those over several need before others do.
    open: Vec<bool>,
    spanning: Vec<(Range<usize>, Contribution)>,
}

impl Asked {
    fn new(tracks: usize) -> Self {
        Self { single: vec![Contribution::default(); tracks], open: vec![true; tracks], spanning: Vec::new() }
    }

    fn add(&mut self, r: Range<usize>, c: Contribution) {
        if r.len() == 1 {
            self.single[r.start].grow(c.least, c.min, c.max);
            self.open[r.start] = false;
        } else if let Some((_, had)) = self.spanning.last_mut().filter(|(at, _)| *at == r) {
            had.grow(c.least, c.min, c.max);
        } else {
            self.spanning.push((r, c));
        }
    }

    /// Shares what those over several tracks need beyond what these have among them (CSS
    /// Grid §11.5): to flexible tracks if there are any, or to those sized by content.
    fn spread(mut self, tracks: &[Track], gap: f32, basis: f32) -> Vec<Contribution> {
        let is_fr = |i: &usize| matches!(tracks[*i].max, Breadth::Fr(_));
        let fixed = |b: Breadth| if let Breadth::Fixed(l) = b { Some(l.resolve(basis)) } else { None };
        let mut out = self.single;
        // (Those over fewer tracks first, and over flexible ones last.)
        let kind = |r: &Range<usize>| (r.clone().any(|i| is_fr(&i)), r.len());
        self.spanning.sort_by_cached_key(|(r, _)| kind(r));
        let weight = |i: usize| match tracks[i].max {
            Breadth::Fr(f) => f,
            _ => 1.0,
        };
        // Those over as many tracks don't see what the others get: a track gets the most that
        // any of them asks for.
        for group in self.spanning.chunk_by(|a, b| kind(&a.0) == kind(&b.0)) {
            let flexible = kind(&group[0].0).0;
            let gaps = gap * (group[0].0.len() - 1) as f32;
            // Tracks take part unless what is asked for has a size of its own there.
            let mut raise = |of: fn(&mut Contribution) -> &mut f32, own: &dyn Fn(&Track) -> Option<f32>| {
                let mut adds: Vec<(usize, f32)> = Vec::new();
                for (r, c) in group {
                    let have: f32 = r.clone().map(|i| own(&tracks[i]).unwrap_or(*of(&mut out[i]))).sum();
                    let more = *of(&mut c.clone()) - gaps - have;
                    if more <= 0.0 {
                        continue;
                    }
                    let takers: Vec<usize> = r.clone().filter(|i| own(&tracks[*i]).is_none() && (!flexible || is_fr(i))).collect();
                    let limit = |&i: &usize| match flexible || self.open[i] {
                        true => f32::INFINITY,
                        false => (out[i].max - *of(&mut out[i].clone())).max(0.0),
                    };
                    let limits: Vec<f32> = takers.iter().map(limit).collect();
                    let weights: Vec<f32> = takers.iter().map(|&i| weight(i)).collect();
                    adds.extend(takers.into_iter().zip(shares(more, &weights, &limits)));
                }
                adds.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.total_cmp(&a.1)));
                adds.dedup_by_key(|a| a.0);
                for (i, add) in adds {
                    *of(&mut out[i]) += add;
                }
            };
            raise(|c| &mut c.least, &|t| fixed(t.min));
            raise(|c| &mut c.min, &|t| fixed(t.max).or(fixed(t.min).filter(|_| t.max != Breadth::MinContent)));
            raise(|c| &mut c.max, &|t| fixed(t.max));
            for i in group.iter().flat_map(|(r, _)| r.clone()) {
                let o = &mut out[i];
                o.min = o.min.max(o.least);
                o.max = o.max.max(o.min);
                self.open[i] = false;
            }
        }
        out
    }
}

/// Shares `more` by `weights`, no one getting more than its limit unless all have that.
fn shares(more: f32, weights: &[f32], limits: &[f32]) -> Vec<f32> {
    let mut out = vec![0.0f32; weights.len()];
    let total: f32 = weights.iter().sum();
    let weight = |i: usize| if total > 0.0 { weights[i] } else { 1.0 };
    let mut left = more;
    // Who has the least room for its share is done first.
    let mut order: Vec<usize> = (0..weights.len()).collect();
    let room = |i: usize| limits[i] / weight(i).max(1e-6);
    order.sort_by(|a, b| room(*a).total_cmp(&room(*b)));
    let mut of: f32 = order.iter().map(|&i| weight(i)).sum();
    for &i in &order {
        if left <= 0.0 || of <= 0.0 {
            break;
        }
        out[i] = (left * weight(i) / of).min(limits[i]);
        left -= out[i];
        of -= weight(i);
    }
    if left > 0.01 {
        let of: f32 = (0..weights.len()).map(weight).sum();
        for (i, o) in out.iter_mut().enumerate() {
            *o += left * weight(i) / of;
        }
    }
    out
}

/// Space around a subgrid's contents on one axis, that its first and last tracks have to
/// have room for, and what its `gap` has more than the one of the grid around.
#[derive(Debug, Clone, Copy, Default)]
struct Rim {
    start: f32,
    end: f32,
    gap: f32,
}

impl Rim {
    /// What to add to what an item over `r` of `n` tracks asks for.
    fn add(&self, r: &Range<usize>, n: usize) -> f32 {
        let side = |outer: bool, edge: f32| if outer { edge } else { self.gap / 2.0 };
        side(r.start == 0, self.start) + side(r.end >= n, self.end)
    }

    /// Of one in another one.
    fn within(self, outer: Rim, r: &Range<usize>, n: usize) -> Rim {
        let side = |at_edge: bool, edge: f32| if at_edge { edge } else { outer.gap / 2.0 };
        Rim { start: self.start + side(r.start == 0, outer.start), end: self.end + side(r.end >= n, outer.end), gap: self.gap + outer.gap }
    }
}

/// The columns of a grid as they came out.
struct Columns<'t> {
    placed: Placed<'t>,
    sizes: Vec<f32>,
    /// Where each starts in the content box.
    x: Vec<f32>,
}

/// How far some tracks reach, from the first to the last.
fn extent(starts: &[f32], sizes: &[f32], r: &Range<usize>) -> f32 {
    let at = |i: usize| starts.get(i).copied().unwrap_or(0.0);
    (at(r.end - 1) + sizes.get(r.end - 1).copied().unwrap_or(0.0) - at(r.start)).max(0.0)
}

/// The tracks `r` as a subgrid in them has them: without the space around its contents, and
/// `gap` apart.
fn shared_sizes(starts: &[f32], sizes: &[f32], r: &Range<usize>, (before, after): (f32, f32), gap: f32) -> Vec<f32> {
    r.clone()
        .map(|i| {
            let from = if i == r.start { starts[i] + before } else { (starts[i - 1] + sizes[i - 1] + starts[i] + gap) / 2.0 };
            let to = if i + 1 == r.end { starts[i] + sizes[i] - after } else { (starts[i] + sizes[i] + starts[i + 1] - gap) / 2.0 };
            (to - from).max(0.0)
        })
        .collect()
}

impl<'t> Ctx<'t, '_> {
    /// The least and the most a column's item asks for, without a container width.
    /// `automatic`: its content counts for the least.
    fn column_contribution(&mut self, it: &'t LayoutBox, content_w: f32, automatic: bool) -> Contribution {
        let (mn, mx) = self.intrinsic(it);
        let m = margins(&it.style, content_w);
        let st = &it.style;
        let edges = border(st).h() + padding(st, content_w).h();
        let content = match st.min_width {
            LPA::Content(ContentSize::Max) => mx,
            LPA::Auto if !automatic && !st.width.lp().is_some_and(|w| w.percent == 0.0) => edges,
            _ => mn,
        };
        let least = least(st.width, st.min_width, st.overflow_x, content, edges, |w| border_box_width(st, w, content_w));
        let m = m.l + m.r;
        Contribution { least: least + m, min: mn + m, max: mx + m }
    }

    /// Collects what the items of a grid ask of its columns, or (`rim`, `shift`) of those of
    /// the grid around it. `natural`: for the grid's own natural width.
    fn ask_columns(&mut self, p: &Placed<'t>, own_gap: f32, content_w: f32, natural: bool, (rim, shift): (Rim, usize), out: &mut Asked) {
        let n = p.cols.len();
        for (k, (&it, a)) in p.items.iter().zip(&p.areas).enumerate() {
            let at = a.cols.start + shift..a.cols.end + shift;
            if subgrid(it).0 {
                let st = &it.style;
                let (m, bd, pd) = (margins(st, content_w), border(st), padding(st, content_w));
                let gap = st.column_gap.map_or(own_gap, |g| g.resolve(content_w));
                let inner = Rim { start: m.l + bd.l + pd.l, end: m.r + bd.r + pd.r, gap: gap - own_gap }.within(rim, &a.cols, n);
                let empty = inner.start + inner.end;
                out.add(at.clone(), Contribution { least: empty, min: empty, max: empty });
                let sub = place(it, None, None, Some(&p.around(k)));
                if !self.is_late() {
                    self.ask_columns(&sub, gap, content_w, natural, (inner, at.start), out);
                }
                continue;
            }
            let automatic = natural || at.len() == 1 || !p.cols[a.cols.clone()].iter().any(|t| matches!(t.max, Breadth::Fr(_)));
            let (c, more) = (self.column_contribution(it, content_w, automatic), rim.add(&a.cols, n));
            out.add(at, Contribution { least: c.least + more, min: c.min + more, max: c.max + more });
        }
    }

    /// The min- and max-content widths of a grid's contents.
    pub(super) fn grid_intrinsic(&mut self, b: &'t LayoutBox) -> (f32, f32) {
        let p = place(b, None, None, None);
        let gap = gap(b.style.column_gap).px;
        let mut asked = Asked::new(p.cols.len());
        self.ask_columns(&p, gap, 0.0, true, Default::default(), &mut asked);
        let contrib = asked.spread(&p.cols, gap, 0.0);
        let (min, max) = natural_sizes(&p.cols, &contrib);
        let gaps = gap * p.cols.len().saturating_sub(1) as f32;
        let min = min.iter().sum::<f32>() + gaps;
        (min, (max.iter().sum::<f32>() + gaps).max(min))
    }

    /// Places a grid's items and sizes its columns (steps 1 to 3).
    fn grid_columns(&mut self, b: &'t LayoutBox, content_w: f32, spec_h: Option<f32>, around: Option<&Around>) -> Columns<'t> {
        let s = &*b.style;
        let placed = place(b, Some(content_w), spec_h, around);
        if let Some(shared) = around.and_then(|a| a.cols.as_ref()).filter(|s| !s.sizes.is_empty()) {
            let x = track_offsets(&shared.sizes, shared.gap, None, Alignment::Normal);
            return Columns { placed, sizes: shared.sizes.clone(), x };
        }
        let col_gap = gap(s.column_gap).resolve(content_w);
        let mut asked = Asked::new(placed.cols.len());
        self.ask_columns(&placed, col_gap, content_w, false, Default::default(), &mut asked);
        let contrib = asked.spread(&placed.cols, col_gap, content_w);
        let space = content_w - col_gap * placed.cols.len().saturating_sub(1) as f32;
        let sizes = size_tracks(&placed.cols, &contrib, Some(space.max(0.0)), content_w, stretches(s.justify_content));
        let x = track_offsets(&sizes, col_gap, Some(content_w), s.justify_content);
        Columns { placed, sizes, x }
    }

    /// The columns a grid's item `k` shares with it, sized, if it is a subgrid.
    fn share_columns(&self, c: &Columns<'t>, k: usize, own_gap: f32, content_w: f32) -> Around {
        let (it, a) = (c.placed.items[k], &c.placed.areas[k]);
        let mut around = c.placed.around(k);
        if let Some(cols) = &mut around.cols {
            let st = &it.style;
            let (m, bd, pd) = (margins(st, content_w), border(st), padding(st, content_w));
            cols.gap = st.column_gap.map_or(own_gap, |g| g.resolve(content_w));
            cols.sizes = shared_sizes(&c.x, &c.sizes, &a.cols, (m.l + bd.l + pd.l, m.r + bd.r + pd.r), cols.gap);
        }
        around
    }

    /// Lays out an item at the width of its area; its height with margins comes along.
    fn grid_item(&mut self, s: &oxide_css::ComputedStyle, it: &'t LayoutBox, area_w: f32, content_w: f32) -> (Fragment, f32) {
        let st = &it.style;
        let m = margins(st, content_w);
        let justify = match st.justify_self {
            Alignment::Auto => s.justify_items,
            j => j,
        };
        let by_height = super::width_by_height(it, area_w, None).map(|w| self.clamp_width(it, w, area_w));
        // What has a size of its own keeps it, unless told otherwise (§6.2).
        let own = is_picture(it) && justify == Alignment::Normal;
        let stretch = matches!(justify, Alignment::Normal | Alignment::Stretch)
            && st.width.is_auto()
            && !m.auto_l
            && !m.auto_r
            && (by_height.is_none() || justify == Alignment::Stretch);
        let room = (area_w - m.l - m.r).max(0.0);
        let forced = if subgrid(it).0 {
            Some(room)
        } else if own {
            None
        } else if stretch {
            Some(self.clamp_width(it, room, area_w))
        } else if by_height.is_some() {
            by_height
        } else if st.width.is_auto() {
            let w = if super::fills(it) { room } else { self.intrinsic(it).1.min(room) };
            Some(self.clamp_width(it, w, area_w))
        } else {
            None
        };
        let f = self.block(it, area_w, None, &mut Bfc::default(), (0.0, 0.0), forced, false);
        let h = f.rect.h + m.t + m.b;
        (f, h)
    }

    /// Lays a grid's items out in its columns and collects what they ask of its rows, or
    /// (`rim`, `shift`) of those of the grid around it. A subgrid of its rows is `None`: it is
    /// laid out when they are known.
    #[allow(clippy::too_many_arguments)]
    fn ask_rows(
        &mut self,
        b: &'t LayoutBox,
        c: &Columns<'t>,
        (col_gap, row_gap): (f32, f32),
        content_w: f32,
        (rim, shift): (Rim, usize),
        out: &mut Asked,
    ) -> Vec<Option<(Fragment, f32)>> {
        let p = &c.placed;
        let n = p.rows.len();
        let mut frags: Vec<Option<(Fragment, f32)>> = Vec::with_capacity(p.items.len());
        // Those whose baselines line up: what they ask for goes by how far they move down.
        let mut lined: Vec<(usize, f32, Contribution)> = Vec::new();
        for (k, (&it, a)) in p.items.iter().zip(&p.areas).enumerate() {
            let at = a.rows.start + shift..a.rows.end + shift;
            let area_w = extent(&c.x, &c.sizes, &a.cols);
            let st = &it.style;
            let (cols, rows) = subgrid(it);
            if cols || rows {
                let around = self.share_columns(c, k, col_gap, content_w);
                if rows {
                    let (m, bd, pd) = (margins(st, content_w), border(st), padding(st, content_w));
                    let gap = st.row_gap.map_or(row_gap, |g| g.px);
                    let inner = Rim { start: m.t + bd.t + pd.t, end: m.b + bd.b + pd.b, gap: gap - row_gap }.within(rim, &a.rows, n);
                    let empty = inner.start + inner.end;
                    out.add(at.clone(), Contribution { least: empty, min: empty, max: empty });
                    let w = (area_w - m.l - m.r - bd.h() - pd.h()).max(0.0);
                    if !self.is_late() {
                        let sub = self.grid_columns(it, w, None, Some(&around));
                        let gaps = (st.column_gap.map_or(col_gap, |g| g.resolve(w)), gap);
                        self.measure(|c| c.ask_rows(it, &sub, gaps, w, (inner, at.start), out));
                    }
                    frags.push(None);
                    continue;
                }
                self.subgrids.insert(it.order, Rc::new(around));
            }
            let (f, h) = self.grid_item(&b.style, it, area_w, content_w);
            let edges = border(st).v() + padding(st, content_w).v();
            let automatic = at.len() == 1 || !p.rows[a.rows.clone()].iter().any(|t| matches!(t.max, Breadth::Fr(_)));
            let content = if automatic || !st.min_height.is_auto() || !st.height.is_auto() { f.rect.h } else { edges };
            let least = least(st.height, st.min_height, st.overflow_y, content, edges, |l| border_box_height(st, l.px, content_w));
            let more = rim.add(&a.rows, n);
            let asks = Contribution { least: least + h - f.rect.h + more, min: h + more, max: h + more };
            match rise(&b.style, it, &f, content_w) {
                Some(above) => lined.push((k, above, asks)),
                None => out.add(at, asks),
            }
            frags.push(Some((f, h)));
        }
        for &(k, above, c) in &lined {
            let r = &p.areas[k].rows;
            let most = lined.iter().filter(|l| p.areas[l.0].rows.start == r.start).map(|l| l.1).fold(0.0, f32::max);
            let down = most - above;
            out.add(r.start + shift..r.end + shift, Contribution { least: c.least + down, min: c.min + down, max: c.max + down });
        }
        frags
    }

    /// Lays something out only to see how large it is.
    fn measure<R>(&mut self, layout: impl FnOnce(&mut Self) -> R) -> R {
        let before: Vec<usize> = self.abs.iter().map(|f| f.pending.len()).collect();
        let r = layout(self);
        self.abs.iter_mut().zip(before).for_each(|(f, n)| f.pending.truncate(n));
        r
    }

    /// Lays out a grid container's items; returns the content height.
    pub(super) fn grid(&mut self, b: &'t LayoutBox, content_w: f32, spec_h: Option<f32>, off: (f32, f32), frag: &mut Fragment) -> f32 {
        let s = &*b.style;
        let around = if self.subgrids.is_empty() { None } else { self.subgrids.get(&b.order).cloned() };
        let shared = |of: fn(&Around) -> &Option<Shared>| around.as_ref().and_then(|a| of(a).as_ref()).filter(|s| !s.sizes.is_empty());
        let (shared_cols, shared_rows) = (shared(|a| &a.cols), shared(|a| &a.rows));
        let col_gap = shared_cols.map_or_else(|| gap(s.column_gap).resolve(content_w), |c| c.gap);
        let row_gap = shared_rows.map_or_else(|| gap(s.row_gap).resolve(spec_h.unwrap_or(0.0)), |r| r.gap);

        // 3. Columns.
        let columns = self.grid_columns(b, content_w, spec_h, around.as_deref());
        let n_rows = columns.placed.rows.len();

        // 4. Items at their widths, then rows from their heights.
        let mut asked = Asked::new(n_rows);
        let frags = self.ask_rows(b, &columns, (col_gap, row_gap), content_w, Default::default(), &mut asked);
        let Columns { placed: Placed { items, areas, rows, .. }, sizes: col_sizes, x: col_x } = &columns;
        let mut own_height = None;
        let row_sizes = match shared_rows {
            Some(r) => r.sizes.clone(),
            None => {
                let basis = spec_h.unwrap_or(0.0);
                let gaps = row_gap * (n_rows.saturating_sub(1)) as f32;
                let shares = |b: Breadth| matches!(b, Breadth::Fixed(l) if l.percent != 0.0);
                if spec_h.is_none() && rows.iter().any(|t| shares(t.min) || shares(t.max)) {
                    // Shares of a height that goes by the rows: they are `auto` to find it,
                    // and then a share of that.
                    let auto = |b: Breadth| if shares(b) { Breadth::Auto } else { b };
                    let first: Vec<Track> = rows.iter().map(|t| Track { min: auto(t.min), max: auto(t.max) }).collect();
                    let contrib = asked.spread(&first, row_gap, 0.0);
                    let total: f32 = size_tracks(&first, &contrib, None, 0.0, false).iter().sum();
                    own_height = Some(total + gaps);
                    size_tracks(rows, &contrib, Some(total), total + gaps, false)
                } else {
                    let contrib = asked.spread(rows, row_gap, basis);
                    size_tracks(rows, &contrib, spec_h.map(|h| (h - gaps).max(0.0)), basis, stretches(s.align_content))
                }
            }
        };
        let row_y = track_offsets(&row_sizes, row_gap, spec_h.filter(|_| shared_rows.is_none()), s.align_content);

        // 5. Place and align.
        let mut lines: HashMap<usize, f32> = HashMap::new();
        for ((f, it), a) in frags.iter().zip(items).zip(areas) {
            if let Some(above) = f.as_ref().and_then(|(f, _)| rise(s, it, f, content_w)) {
                let most = lines.entry(a.rows.start).or_default();
                *most = most.max(above);
            }
        }
        for (k, (f, (&it, a))) in frags.into_iter().zip(items.iter().zip(areas)).enumerate() {
            let st = &it.style;
            let m = margins(st, content_w);
            let area_w = extent(col_x, col_sizes, &a.cols);
            let area_h = extent(&row_y, &row_sizes, &a.rows);
            let done = f.is_none();
            let (mut f, mut h) = f.unwrap_or_else(|| {
                // A subgrid of the rows fills its area.
                let mut around = self.share_columns(&columns, k, col_gap, content_w);
                if let Some(r) = &mut around.rows {
                    let (bd, pd) = (border(st), padding(st, content_w));
                    r.gap = st.row_gap.map_or(row_gap, |g| g.px);
                    r.sizes = shared_sizes(&row_y, &row_sizes, &a.rows, (m.t + bd.t + pd.t, m.b + bd.b + pd.b), r.gap);
                }
                self.subgrids.insert(it.order, Rc::new(around));
                let w = (subgrid(it).0 || st.width.is_auto()).then(|| (area_w - m.l - m.r).max(0.0));
                let f = self.block_at_height(it, (area_w, Some(area_h)), w, area_h - m.t - m.b);
                (f, area_h)
            });
            // A percentage height is a share of the area, which is only known now.
            if let Some(v) = st.height.lp().filter(|l| l.percent != 0.0 && !done) {
                let want = super::border_box_height(st, v.resolve(area_h), area_w);
                let want = super::clamp_height(st, want, area_w, Some(area_h));
                // (The width of a picture goes by it.)
                let by_height = super::width_by_height(it, area_w, Some(area_h)).map(|w| self.clamp_width(it, w, area_w));
                self.fill(it, (area_w, area_h), by_height.unwrap_or(f.rect.w), &mut f, want);
                h = f.rect.h + m.t + m.b;
            }
            let align = match st.align_self {
                _ if done => Alignment::Start,
                Alignment::Auto => s.align_items,
                x => x,
            };
            let justify = match st.justify_self {
                Alignment::Auto => s.justify_items,
                j => j,
            };
            let dy = match align {
                Alignment::Center => (area_h - h) / 2.0,
                Alignment::Baseline => rise(s, it, &f, content_w).zip(lines.get(&a.rows.start)).map_or(0.0, |(above, most)| most - above),
                Alignment::End | Alignment::FlexEnd | Alignment::SelfEnd => area_h - h,
                // (Its width says how high something with a ratio is.)
                Alignment::Normal if is_picture(it) => 0.0,
                Alignment::Normal if st.height.is_auto() && super::ratio(it, area_w).is_some() => 0.0,
                Alignment::Normal | Alignment::Stretch if st.height.is_auto() && !m.auto_t && !m.auto_b => {
                    let h = super::clamp_height(st, area_h - m.t - m.b, area_w, Some(area_h));
                    let w = f.rect.w;
                    self.fill(it, (area_w, area_h), w, &mut f, h);
                    0.0
                }
                _ => 0.0,
            };
            let outer_w = f.rect.w + m.l + m.r;
            let dx = match justify {
                Alignment::Center => (area_w - outer_w) / 2.0,
                Alignment::End | Alignment::FlexEnd | Alignment::Right | Alignment::SelfEnd => area_w - outer_w,
                _ if m.auto_l && m.auto_r => (area_w - outer_w) / 2.0,
                _ => 0.0,
            };
            f.rect.x = off.0 + col_x[a.cols.start] + m.l + dx.max(0.0);
            f.rect.y = off.1 + row_y.get(a.rows.start).copied().unwrap_or(0.0) + m.t + dy.max(0.0);
            Self::stack_item(it, &mut f);
            if frag.baseline.is_none() {
                frag.baseline = Some(f.rect.y + f.baseline.unwrap_or(f.rect.h));
            }
            frag.inside().children.push(f);
        }
        if frag.contains_absolute {
            // Its lines are where such children count from, if they name any.
            let p = &columns.placed;
            let side = |l: Option<usize>, is_end: bool, at: &[f32], sizes: &[f32], from: f32| {
                let l = l.filter(|_| !sizes.is_empty())?;
                let last = sizes.len() - 1;
                Some(from + if is_end && l > 0 || l > last { at[l.max(1) - 1] + sizes[l.max(1) - 1] } else { at[l] })
            };
            for c in b.children.iter().filter(|c| c.style.position == Position::Absolute) {
                let st = &c.style;
                let (x0, x1) = lines_around(&st.grid_column_start, &st.grid_column_end, &p.axes[0], p.cols.len(), &p.col_names);
                let (y0, y1) = lines_around(&st.grid_row_start, &st.grid_row_end, &p.axes[1], n_rows, &p.row_names);
                if [x0, x1, y0, y1].iter().any(Option::is_some) {
                    let x = |l, end| side(l, end, col_x, col_sizes, off.0);
                    let y = |l, end| side(l, end, &row_y, &row_sizes, off.1);
                    self.grid_areas.insert(c.order, [y(y0, false), x(x1, true), y(y1, true), x(x0, false)]);
                }
            }
        }
        let axes = &columns.placed.axes;
        frag.grid = Some(Arc::new(Tracks {
            columns: axes[0].all(col_sizes),
            rows: axes[1].all(&row_sizes),
            listed: [axes[0].listed, axes[1].listed],
            before: [axes[0].before, axes[1].before],
        }));
        let used = row_sizes.iter().sum::<f32>() + row_gap * (n_rows.saturating_sub(1)) as f32;
        let end = row_y.last().zip(row_sizes.last()).map_or(0.0, |(y, h)| y + h);
        own_height.unwrap_or(used.max(end))
    }

    /// Makes an item `w` by `h`, in an area this large.
    fn fill(&mut self, it: &'t LayoutBox, (area_w, area_h): (f32, f32), w: f32, f: &mut Fragment, h: f32) {
        if is_picture(it) {
            *f = self.redo(|c| c.block_at_height(it, (area_w, Some(area_h)), Some(w), h));
        } else {
            self.set_height(it, (area_w, Some(area_h)), Some(w), f, h);
        }
    }
}

/// How far the baseline of an item is below the top of its margins, if it is to line up with
/// those of others in its row.
fn rise(s: &oxide_css::ComputedStyle, it: &LayoutBox, f: &Fragment, content_w: f32) -> Option<f32> {
    let align = if it.style.align_self == Alignment::Auto { s.align_items } else { it.style.align_self };
    let m = margins(&it.style, content_w);
    (align == Alignment::Baseline && !m.auto_t && !m.auto_b).then(|| m.t + f.baseline.unwrap_or(f.rect.h))
}

/// Whether a box is a picture, or something else with a size of its own.
fn is_picture(b: &LayoutBox) -> bool {
    matches!(b.kind, BoxKind::Replaced(Replaced::Image { .. }))
}

/// Whether a box is laid out as a grid (grid boxes share the flex box kind).
pub(super) fn is_grid(b: &LayoutBox) -> bool {
    matches!(b.style.display, Display::Grid | Display::InlineGrid)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixed(px: f32) -> Track {
        Track { min: Breadth::Fixed(LP::px(px)), max: Breadth::Fixed(LP::px(px)) }
    }

    fn fr(f: f32) -> Track {
        Track { min: Breadth::Auto, max: Breadth::Fr(f) }
    }

    fn size_tracks(tracks: &[Track], contrib: &[(f32, f32)], available: Option<f32>, basis: f32) -> Vec<f32> {
        let contrib: Vec<_> = contrib.iter().map(|&(min, max)| Contribution { least: min, min, max }).collect();
        super::size_tracks(tracks, &contrib, available, basis, true)
    }

    /// A short rule can ask for millions of names, and for tracks past the last.
    #[test]
    fn what_spans_goes_to_tracks_that_nothing_is_in_alone() {
        // The boxes on IKEA's front page.
        let auto = Track { min: Breadth::Auto, max: Breadth::Auto };
        let sizes = |items: &[(Range<usize>, f32)]| {
            let mut a = Asked::new(3);
            items.iter().for_each(|(r, h)| a.add(r.clone(), Contribution { least: *h, min: *h, max: *h }));
            a.spread(&[auto; 3], 10.0, 0.0).iter().map(|c| c.max).collect::<Vec<_>>()
        };
        assert_eq!(sizes(&[(0..1, 100.0), (0..2, 140.0), (1..3, 140.0), (2..3, 100.0)]), [100.0, 30.0, 100.0]);
        assert_eq!(sizes(&[(0..2, 50.0), (1..3, 90.0)]), [20.0, 40.0, 40.0], "the most that is asked for");
        assert_eq!(sizes(&[(0..1, 10.0), (1..2, 20.0), (0..2, 60.0)]), [20.0, 30.0, 0.0]);
    }

    #[test]
    fn repeated_names_have_an_end() {
        let one = Track { min: Breadth::Auto, max: Breadth::Auto };
        let many: Vec<String> = (0..5000).map(|i| format!("n{i}")).collect();
        let list = vec![TrackEntry::Repeat(Repeat::Count(1000), vec![one], vec![many, Vec::new()]); 50];
        let (tracks, names, _) = expand(&list, None, 0.0);
        assert_eq!(tracks.len(), MAX_TRACKS);
        assert_eq!(names.0.values().map(Vec::len).sum::<usize>(), MAX_NAMES);
        assert_eq!(names.line("n0", 2, MAX_TRACKS), 1);
    }

    #[test]
    fn tracks_size_fixed_then_flexible() {
        let sizes = size_tracks(&[fixed(100.0), fr(1.0), fr(2.0)], &[(0.0, 0.0); 3], Some(400.0), 400.0);
        assert_eq!(sizes, vec![100.0, 100.0, 200.0]);
        // An fr track whose share is below its content keeps the content size.
        let sizes = size_tracks(&[fr(1.0), fr(1.0)], &[(300.0, 300.0), (0.0, 0.0)], Some(400.0), 400.0);
        assert_eq!(sizes, vec![300.0, 100.0]);
        // auto tracks grow to their max-content, evenly.
        let sizes = size_tracks(&[Track::AUTO, Track::AUTO], &[(10.0, 50.0), (10.0, 500.0)], Some(200.0), 200.0);
        assert_eq!(sizes, vec![50.0, 150.0]);
    }

    #[test]
    fn auto_fill_counts_what_fits() {
        let track = Track { min: Breadth::Fixed(LP::px(100.0)), max: Breadth::Fr(1.0) };
        let list = [TrackEntry::Repeat(Repeat::AutoFill, vec![track], vec![vec!["a".into()], vec!["b".into()]])];
        let (tracks, names, _) = expand(&list, Some(350.0), 10.0);
        assert_eq!(tracks.len(), 3, "3 x 100 + 2 x 10 fits in 350");
        assert_eq!((&names.0["a"][..], &names.0["b"][..]), (&[0, 1, 2][..], &[1, 2, 3][..]));
        assert_eq!(expand(&list, Some(50.0), 10.0).0.len(), 1, "at least one");
    }

    #[test]
    fn lines_go_by_their_names() {
        let mut n = Names::default();
        n.add(0, ["a", "main-start"]);
        n.add(2, ["a", "main-end"]);
        n.add(3, ["a"]);
        let name = |s: &str| GridLine::Name(s.into());
        let nth = |i, s: &str| GridLine::Nth(i, s.into());
        let at = |s, e| resolve_axis(&s, &e, 3, &n);
        assert_eq!(at(name("main"), name("main")), (Some(0), 2), "from its start to its end");
        assert_eq!(at(name("main-end"), GridLine::Auto), (Some(2), 1));
        assert_eq!(at(nth(2, "a"), nth(-1, "a")), (Some(2), 1));
        assert_eq!(at(name("nobody"), name("nobody")), (Some(4), 1), "the first line past the grid has every name");
        assert_eq!(at(nth(-9, "a"), GridLine::Auto), (Some(-6), 1), "so do those before it");
        assert_eq!(at(nth(i32::MIN, "a"), nth(i32::MAX, "a")).0, Some(-(MAX_TRACKS as isize)));
    }

    #[test]
    fn negative_lines_and_spans_resolve() {
        let none = Names::default();
        assert_eq!(resolve_axis(&GridLine::Line(1), &GridLine::Line(-1), 3, &none), (Some(0), 3));
        assert_eq!(resolve_axis(&GridLine::Line(2), &GridLine::Span(2), 3, &none), (Some(1), 2));
        assert_eq!(resolve_axis(&GridLine::Span(2), &GridLine::Line(3), 3, &none), (Some(0), 2));
        assert_eq!(resolve_axis(&GridLine::Auto, &GridLine::Span(3), 3, &none), (None, 3));
        assert_eq!(resolve_axis(&GridLine::Line(-5), &GridLine::Line(-4), 2, &none), (Some(-2), 1));
        assert_eq!(resolve_axis(&GridLine::Span(4), &GridLine::Line(3), 3, &none), (Some(-2), 4));
    }
}
