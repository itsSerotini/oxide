//! CSS Grid layout (a practical subset of CSS Grid Level 1).
//!
//! 1. Expand the explicit track lists (`repeat()`, including `auto-fill` / `auto-fit`).
//! 2. Place items: explicit lines, spans and named areas first, then auto-placement
//!    (sparse, row- or column-major) into an occupancy grid. Implicit tracks follow
//!    `grid-auto-rows` / `-columns`.
//! 3. Size columns: each track starts at its minimum (fixed, or the min-content of the
//!    items in it), grows towards its limit with the free space, and `fr` tracks share
//!    what is left.
//! 4. Lay items out at their area widths; size rows from their heights (spanning items
//!    put their excess on the last row they cross), with `fr` rows sharing a definite
//!    container height.
//! 5. Align items in their areas (stretch by default) and the tracks in the container.
//!
//! Not covered: spans up to a named line, `subgrid`, `dense` packing, baseline alignment,
//! and spanning items' contributions to column sizes.

use oxide_css::grid::{Breadth, GridLine, Repeat, Track, TrackEntry};
use oxide_css::style::{Alignment, Display, Overflow};
use oxide_css::values::{LengthPercentage as LP, LengthPercentageAuto as LPA};

use super::{Bfc, Ctx, border, border_box_height, border_box_width, margins, padding, scrolls};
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
    rows: std::ops::Range<usize>,
    cols: std::ops::Range<usize>,
}

/// The lines that have a name, by it, from the first on.
#[derive(Debug, Default)]
struct Names<'a>(std::collections::HashMap<std::borrow::Cow<'a, str>, Vec<usize>>);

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
    /// implicit line has every name (CSS Grid §8.3).
    fn line(&self, name: &str, nth: i32, last: usize) -> usize {
        let lines = self.0.get(name).map_or(&[][..], Vec::as_slice);
        let i = nth.unsigned_abs() as usize;
        match (nth > 0, i <= lines.len()) {
            (true, true) => lines[i - 1],
            (true, false) => last.saturating_add(i - lines.len()),
            (false, true) => lines[lines.len() - i],
            (false, false) => 0,
        }
    }

    /// The first line called `name-start` or `name-end`.
    fn side(&self, name: &str, is_end: bool) -> Option<usize> {
        if self.0.is_empty() {
            return None;
        }
        self.0.get(format!("{name}{}", if is_end { "-end" } else { "-start" }).as_str()).map(|l| l[0])
    }
}

/// Expands a track list for `available` px (for `auto-fill` / `auto-fit` counts).
fn expand<'a>(list: &'a [TrackEntry], available: Option<f32>, gap: f32) -> (Vec<Track>, Names<'a>) {
    let fixed_size = |t: &Track, avail: f32| match (t.min, t.max) {
        (_, Breadth::Fixed(l)) => Some(l.resolve(avail)),
        (Breadth::Fixed(l), _) => Some(l.resolve(avail)),
        _ => None,
    };
    let (mut out, mut names) = (Vec::new(), Names::default());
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
            TrackEntry::Repeat(Repeat::Count(n), ts, of) => repeat(&mut out, &mut names, *n as usize, ts, of),
            TrackEntry::Repeat(_, ts, of) => {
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
                repeat(&mut out, &mut names, n.min(1000), ts, of);
            }
        }
        if out.len() >= MAX_TRACKS {
            out.truncate(MAX_TRACKS);
            break;
        }
    }
    (out, names)
}

/// Resolves one axis of an item's placement against the explicit grid. Returns the
/// start (if definite) and the span.
fn resolve_axis(start: &GridLine, end: &GridLine, explicit: usize, names: &Names<'_>) -> (Option<usize>, usize) {
    let lines = explicit as i32 + 1;
    let line = |l: &GridLine, is_end: bool| -> Option<usize> {
        match l {
            GridLine::Line(n) if *n > 0 => Some((*n - 1) as usize),
            GridLine::Line(n) => Some(lines.saturating_add(*n).max(0) as usize),
            GridLine::Name(name) => Some(names.side(name, is_end).unwrap_or_else(|| names.line(name, 1, explicit))),
            GridLine::Nth(n, name) => Some(names.line(name, *n, explicit)),
            _ => None,
        }
    };
    let (s, e) = (line(start, false), line(end, true));
    let (s, e) = (s.map(|s| s.min(MAX_TRACKS - 1)), e.map(|e| e.min(MAX_TRACKS)));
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
            (Some(a), b - a)
        }
        (Some(s), None) => (Some(s), if let GridLine::Span(n) = end { spans(n) } else { 1 }),
        (None, Some(e)) => {
            let span = if let GridLine::Span(n) = start { spans(n) } else { 1 };
            (Some(e.saturating_sub(span)), span.min(e.max(1)))
        }
        (None, None) => {
            let span = match (start, end) {
                (GridLine::Span(n), _) | (_, GridLine::Span(n)) => spans(n),
                _ => 1,
            };
            (None, span.max(1))
        }
    };
    (start, span.min(MAX_TRACKS - start.unwrap_or(0)))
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

/// The size of track `i`: explicit, or implicit (cycling the auto tracks).
fn track_at(explicit: &[Track], auto: &[Track], i: usize) -> Track {
    explicit.get(i).copied().unwrap_or_else(|| if auto.is_empty() { Track::AUTO } else { auto[(i - explicit.len()) % auto.len()] })
}

/// What the items that sit in one track alone ask of it.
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
            Breadth::Auto | Breadth::Fr(_) => least,
        };
        limit[i] = match t.max {
            Breadth::Fixed(l) => l.resolve(basis),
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
        // Indefinite space: grow to limits (flexible tracks to their max-content).
        return (0..n)
            .map(|i| if flex[i] > 0.0 { base[i].max(contrib[i].max) } else { limit[i].min(base[i].max(contrib[i].max)) })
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
                Breadth::Auto | Breadth::Fr(_) => c.least,
            };
            let max = match t.max {
                Breadth::Fixed(l) => l.px,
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

/// A grid's items, their areas and its tracks.
struct Placed<'t> {
    items: Vec<&'t LayoutBox>,
    areas: Vec<Area>,
    cols: Vec<Track>,
    rows: Vec<Track>,
}

/// Places a grid's items (steps 1 and 2), in `content_w` px if that is known.
fn place<'t>(b: &'t LayoutBox, content_w: Option<f32>, spec_h: Option<f32>) -> Placed<'t> {
    let s = &*b.style;
    let mut items: Vec<&'t LayoutBox> = Vec::new();
    for c in &b.children {
        if c.is_out_of_flow() {
            continue;
        }
        items.push(c);
    }
    items.sort_by_key(|c| c.style.order);
    let col_gap = s.column_gap.resolve(content_w.unwrap_or(0.0));
    let row_gap = s.row_gap.resolve(spec_h.unwrap_or(0.0));
    let areas = s.grid_template_areas.clone();

    // 1. Explicit tracks (template areas can widen the explicit grid).
    let (mut cols, mut col_names) = expand(&s.grid_template_columns, content_w, col_gap);
    let (mut rows, mut row_names) = expand(&s.grid_template_rows, spec_h, row_gap);
    if let Some(a) = &areas {
        // An area names the lines around it.
        for (name, r, c) in &a.areas {
            for (names, side) in [(&mut row_names, r), (&mut col_names, c)] {
                names.add(side.start, [format!("{name}-start")]);
                names.add(side.end, [format!("{name}-end")]);
            }
        }
        for lines in col_names.0.values_mut().chain(row_names.0.values_mut()) {
            lines.sort_unstable();
            lines.dedup();
        }
        while cols.len() < a.cols {
            cols.push(track_at(&[], &s.grid_auto_columns, cols.len()));
        }
        while rows.len() < a.rows {
            rows.push(track_at(&[], &s.grid_auto_rows, rows.len()));
        }
    }
    let (explicit_cols, explicit_rows) = (cols.len(), rows.len());

    // 2. Placement.

    let mut occ = Occupancy::default();
    let mut placed: Vec<Option<Area>> = vec![None; items.len()];
    let mut partial: Vec<Partial> = Vec::new();
    for (k, it) in items.iter().enumerate() {
        let st = &it.style;
        let (rs, rspan) = resolve_axis(&st.grid_row_start, &st.grid_row_end, explicit_rows, &row_names);
        let (cs, cspan) = resolve_axis(&st.grid_column_start, &st.grid_column_end, explicit_cols, &col_names);
        if let (Some(r), Some(c)) = (rs, cs) {
            let a = Area { rows: r..r + rspan, cols: c..c + cspan };
            occ.take(&a);
            placed[k] = Some(a);
        } else {
            partial.push((k, rs, rspan, cs, cspan));
        }
    }
    let column_flow = s.grid_auto_flow_column;
    // The auto-placement cursor walks the minor axis within the explicit extent.
    let minor = if column_flow { explicit_rows.max(1) } else { explicit_cols.max(1) };
    let (mut cur_major, mut cur_minor) = (0usize, 0usize);
    for (k, rs, rspan, cs, cspan) in partial {
        let (fixed_major, major_span, fixed_minor, minor_span) = if column_flow { (cs, cspan, rs, rspan) } else { (rs, rspan, cs, cspan) };
        let minor_len = minor.max(minor_span);
        let mk = |major: usize, m: usize| {
            if column_flow {
                Area { rows: m..m + minor_span, cols: major..major + major_span }
            } else {
                Area { rows: major..major + major_span, cols: m..m + minor_span }
            }
        };
        let area = match (fixed_major, fixed_minor) {
            // Fixed on the major axis: first free slot along it.
            (Some(major), _) => (0..).map(|m| mk(major, m)).find(|a| occ.free(a)),
            // Fixed on the minor axis: first free line at or after the cursor.
            (None, Some(m)) => {
                let start = if m < cur_minor { cur_major + 1 } else { cur_major };
                (start..).map(|major| mk(major, m)).find(|a| occ.free(a))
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
                    let (maj, min_end) = if column_flow { (a.cols.start, a.rows.end) } else { (a.rows.start, a.cols.end) };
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
    let placed: Vec<Area> = placed.into_iter().map(|a| a.unwrap_or(Area { rows: 0..1, cols: 0..1 })).collect();
    let n_cols = placed.iter().map(|a| a.cols.end).max().unwrap_or(0).max(explicit_cols).max(1);
    let n_rows = placed.iter().map(|a| a.rows.end).max().unwrap_or(0).max(explicit_rows);
    cols = (0..n_cols).map(|i| track_at(&cols[..explicit_cols], &s.grid_auto_columns, i)).collect();
    rows = (0..n_rows).map(|i| track_at(&rows[..explicit_rows], &s.grid_auto_rows, i)).collect();
    Placed { items, areas: placed, cols, rows }
}

impl<'t> Ctx<'t, '_> {
    /// The least and the most a column's item asks for, without a container width.
    fn column_contribution(&mut self, it: &'t LayoutBox, content_w: f32) -> Contribution {
        let (mn, mx) = self.intrinsic(it);
        let m = margins(&it.style, content_w);
        let st = &it.style;
        let edges = border(st).h() + padding(st, content_w).h();
        let least = least(st.width, st.min_width, st.overflow_x, mn, edges, |w| border_box_width(st, w, content_w));
        let m = m.l + m.r;
        Contribution { least: least + m, min: mn + m, max: mx + m }
    }

    /// The min- and max-content widths of a grid's contents.
    pub(super) fn grid_intrinsic(&mut self, b: &'t LayoutBox) -> (f32, f32) {
        let Placed { items, areas, cols, .. } = place(b, None, None);
        let gap = b.style.column_gap.px;
        let mut contrib = vec![Contribution::default(); cols.len()];
        let mut spanning = Vec::new();
        for (it, a) in items.iter().zip(&areas) {
            let c = self.column_contribution(it, 0.0);
            if a.cols.len() == 1 {
                contrib[a.cols.start].grow(c.least, c.min, c.max);
            } else {
                spanning.push((a.cols.clone(), c));
            }
        }
        let (mut min, mut max) = natural_sizes(&cols, &contrib);
        // What spanning items need beyond that goes to the flexible columns they cross, or
        // to those sized by content.
        for (range, c) in spanning {
            let is_fr = |i: &usize| matches!(cols[*i].max, Breadth::Fr(_));
            let mut takers: Vec<usize> = range.clone().filter(is_fr).collect();
            if takers.is_empty() {
                takers = range.clone().filter(|&i| !matches!(cols[i].max, Breadth::Fixed(_))).collect();
            }
            let gaps = gap * (range.len() - 1) as f32;
            for (sizes, want) in [(&mut min, c.least), (&mut max, c.max)] {
                let more = want - gaps - sizes[range.clone()].iter().sum::<f32>();
                if more > 0.0 {
                    for &i in &takers {
                        sizes[i] += more / takers.len() as f32;
                    }
                }
            }
        }
        let gaps = gap * cols.len().saturating_sub(1) as f32;
        let min = min.iter().sum::<f32>() + gaps;
        (min, (max.iter().sum::<f32>() + gaps).max(min))
    }

    /// Lays out a grid container's items; returns the content height.
    pub(super) fn grid(&mut self, b: &'t LayoutBox, content_w: f32, spec_h: Option<f32>, off: (f32, f32), frag: &mut Fragment) -> f32 {
        let s = &*b.style;
        let col_gap = s.column_gap.resolve(content_w);
        let row_gap = s.row_gap.resolve(spec_h.unwrap_or(0.0));
        let Placed { items, areas: placed, cols, rows } = place(b, Some(content_w), spec_h);
        let (n_cols, n_rows) = (cols.len(), rows.len());

        // 3. Columns.
        let mut contrib = vec![Contribution::default(); n_cols];
        for (it, a) in items.iter().zip(&placed) {
            if a.cols.len() == 1 {
                let c = self.column_contribution(it, content_w);
                contrib[a.cols.start].grow(c.least, c.min, c.max);
            }
        }
        let col_space = content_w - col_gap * (n_cols.saturating_sub(1)) as f32;
        let col_sizes = size_tracks(&cols, &contrib, Some(col_space.max(0.0)), content_w, stretches(s.justify_content));
        let col_x = track_offsets(&col_sizes, col_gap, Some(content_w), s.justify_content);
        let span_w = |a: &Area| col_sizes[a.cols.clone()].iter().sum::<f32>() + col_gap * (a.cols.len().saturating_sub(1)) as f32;

        // 4. Items at their widths, then rows from their heights.
        let mut frags: Vec<(Fragment, f32)> = Vec::with_capacity(items.len());
        for (it, a) in items.iter().zip(&placed) {
            let st = &it.style;
            let m = margins(st, content_w);
            let area_w = span_w(a);
            let justify = match st.justify_self {
                Alignment::Auto => s.justify_items,
                j => j,
            };
            let by_height = super::width_by_height(it, area_w, None).map(|w| super::clamp_width(st, w, area_w));
            // What has a size of its own keeps it, unless told otherwise (§6.2).
            let own = is_picture(it) && justify == Alignment::Normal;
            let stretch = matches!(justify, Alignment::Normal | Alignment::Stretch)
                && st.width.is_auto()
                && !m.auto_l
                && !m.auto_r
                && (by_height.is_none() || justify == Alignment::Stretch);
            let forced = if own {
                None
            } else if stretch {
                Some((area_w - m.l - m.r).max(0.0))
            } else if by_height.is_some() {
                by_height
            } else if st.width.is_auto() {
                let (_, mx) = self.intrinsic(it);
                Some(mx.min((area_w - m.l - m.r).max(0.0)))
            } else {
                None
            };
            let f = self.block(it, area_w, None, &mut Bfc::default(), (0.0, 0.0), forced, false);
            let h = f.rect.h + m.t + m.b;
            frags.push((f, h));
        }
        let mut row_contrib = vec![Contribution::default(); n_rows];
        for ((it, (f, h)), a) in items.iter().zip(&frags).zip(&placed) {
            if a.rows.len() == 1 {
                let st = &it.style;
                let edges = border(st).v() + padding(st, content_w).v();
                let least = least(st.height, st.min_height, st.overflow_y, f.rect.h, edges, |l| border_box_height(st, l.px, content_w));
                row_contrib[a.rows.start].grow(least + h - f.rect.h, *h, *h);
            }
        }
        let row_space = spec_h.map(|h| (h - row_gap * (n_rows.saturating_sub(1)) as f32).max(0.0));
        let mut row_sizes = size_tracks(&rows, &row_contrib, row_space, spec_h.unwrap_or(0.0), stretches(s.align_content));
        // Spanning items put what doesn't fit on the last row they cross.
        for ((_, h), a) in frags.iter().zip(&placed) {
            // Flexible ones have shared the space already, whatever is in them (§6.6).
            let flexible = row_space.is_some() && rows[a.rows.clone()].iter().any(|t| matches!(t.max, Breadth::Fr(_)));
            if a.rows.len() > 1 && !flexible {
                let have: f32 = row_sizes[a.rows.clone()].iter().sum::<f32>() + row_gap * (a.rows.len() - 1) as f32;
                if *h > have {
                    row_sizes[a.rows.end - 1] += h - have;
                }
            }
        }
        let row_y = track_offsets(&row_sizes, row_gap, spec_h, s.align_content);

        // 5. Place and align.
        for ((mut f, mut h), (&it, a)) in frags.into_iter().zip(items.iter().zip(&placed)) {
            let st = &it.style;
            let m = margins(st, content_w);
            let area_w = span_w(a);
            let area_h = row_sizes[a.rows.clone()].iter().sum::<f32>() + row_gap * (a.rows.len().saturating_sub(1)) as f32;
            // A percentage height is a share of the area, which is only known now.
            if let Some(v) = st.height.lp().filter(|l| l.percent != 0.0) {
                let want = super::border_box_height(st, v.resolve(area_h), area_w);
                let want = super::clamp_height(st, want, area_w, Some(area_h));
                // (The width of a picture goes by it.)
                let by_height = super::width_by_height(it, area_w, Some(area_h)).map(|w| super::clamp_width(st, w, area_w));
                self.fill(it, (area_w, area_h), by_height.unwrap_or(f.rect.w), &mut f, want);
                h = f.rect.h + m.t + m.b;
            }
            let align = match st.align_self {
                Alignment::Auto => s.align_items,
                x => x,
            };
            let justify = match st.justify_self {
                Alignment::Auto => s.justify_items,
                j => j,
            };
            let dy = match align {
                Alignment::Center => (area_h - h) / 2.0,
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
            if frag.baseline.is_none() {
                frag.baseline = f.baseline.map(|bl| f.rect.y + bl);
            }
            frag.inside().children.push(f);
        }
        let used = row_sizes.iter().sum::<f32>() + row_gap * (n_rows.saturating_sub(1)) as f32;
        let end = row_y.last().zip(row_sizes.last()).map_or(0.0, |(y, h)| y + h);
        used.max(end)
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
    fn repeated_names_have_an_end() {
        let one = Track { min: Breadth::Auto, max: Breadth::Auto };
        let many: Vec<String> = (0..5000).map(|i| format!("n{i}")).collect();
        let list = vec![TrackEntry::Repeat(Repeat::Count(1000), vec![one], vec![many, Vec::new()]); 50];
        let (tracks, names) = expand(&list, None, 0.0);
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
        let (tracks, names) = expand(&list, Some(350.0), 10.0);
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
        assert_eq!(at(nth(-9, "a"), GridLine::Auto), (Some(0), 1));
        assert_eq!(at(nth(i32::MIN, "a"), nth(i32::MAX, "a")).0, Some(0));
    }

    #[test]
    fn negative_lines_and_spans_resolve() {
        let none = Names::default();
        assert_eq!(resolve_axis(&GridLine::Line(1), &GridLine::Line(-1), 3, &none), (Some(0), 3));
        assert_eq!(resolve_axis(&GridLine::Line(2), &GridLine::Span(2), 3, &none), (Some(1), 2));
        assert_eq!(resolve_axis(&GridLine::Span(2), &GridLine::Line(3), 3, &none), (Some(0), 2));
        assert_eq!(resolve_axis(&GridLine::Auto, &GridLine::Span(3), 3, &none), (None, 3));
    }
}
