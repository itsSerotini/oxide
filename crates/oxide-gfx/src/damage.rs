//! What of the last frame's picture can stay.
//!
//! A pixel depends only on the things drawn over it, in order. So a frame's scene is kept
//! as a list of [`Item`]s, and where the next one has the same items in the same order,
//! the picture stays as it is; only [`Damage::areas`] are painted again. While something
//! scrolls ([`Scroller`]), its part of the picture is moved first, and compared with the
//! last scene moved just as far. Several parts can move at once, each its own way.
//!
//! Nothing here is told what changed: sticky headers, videos, animations and overlays all
//! show up as items that differ.

use std::collections::HashMap;

use crate::{Color, Quad, Rect, Scene, TextSystem};

/// Coordinates are compared in parts of a screen pixel, so that the way a position was
/// computed (what was scrolled off it) makes no difference.
const PX: i32 = 256;
/// The most areas painted again apart from each other.
const AREAS: usize = 4;
/// The most parts moved at once. (Each compares what is in it once more.)
const MOVING: usize = 8;
/// Painting again more than this share of the window is no better than all of it.
const MOST: f64 = 0.7;
const NONE: i32 = i32::MAX;

/// Left, top, right, bottom, in parts of a pixel.
type Box4 = [i32; 4];

fn units(v: f32, scale: f32) -> i32 {
    // Far away is far enough: `NONE` stays out of reach.
    (v as f64 * scale as f64 * PX as f64).round().clamp(-1e9, 1e9) as i32
}

fn box_of(r: Rect, scale: f32) -> Box4 {
    [units(r.x, scale), units(r.y, scale), units(r.right(), scale), units(r.bottom(), scale)]
}

fn cut(a: Box4, b: Box4) -> Box4 {
    [a[0].max(b[0]), a[1].max(b[1]), a[2].min(b[2]), a[3].min(b[3])]
}

fn empty(b: Box4) -> bool {
    b[0] >= b[2] || b[1] >= b[3]
}

fn moved(b: Box4, (dx, dy): (i32, i32)) -> Box4 {
    [b[0].saturating_add(dx), b[1].saturating_add(dy), b[2].saturating_add(dx), b[3].saturating_add(dy)]
}

/// A part of the window whose content scrolls: a page, or something in one.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Scroller {
    /// The same from frame to frame.
    pub id: u64,
    pub area: Rect,
    /// How far it is scrolled.
    pub at: (f32, f32),
}

/// Whole pixels of the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Area {
    pub x0: u32,
    pub y0: u32,
    pub x1: u32,
    pub y1: u32,
}

impl Area {
    pub fn all((w, h): (u32, u32)) -> Self {
        Area { x0: 0, y0: 0, x1: w, y1: h }
    }

    /// The pixels `b` touches in a window of `size`.
    fn around(b: Box4, (w, h): (u32, u32)) -> Option<Self> {
        let low = |v: i32, most: u32| v.div_euclid(PX).clamp(0, most as i32) as u32;
        let high = |v: i32, most: u32| (v.div_euclid(PX) + (v.rem_euclid(PX) > 0) as i32).clamp(0, most as i32) as u32;
        let a = Area { x0: low(b[0], w), y0: low(b[1], h), x1: high(b[2], w), y1: high(b[3], h) };
        (a.x0 < a.x1 && a.y0 < a.y1).then_some(a)
    }

    /// What of it is within `o`.
    pub fn within(&self, o: &Area) -> Option<Area> {
        let a = Area { x0: self.x0.max(o.x0), y0: self.y0.max(o.y0), x1: self.x1.min(o.x1), y1: self.y1.min(o.y1) };
        (a.x0 < a.x1 && a.y0 < a.y1).then_some(a)
    }

    /// A pixel more on each side of it, in a picture of `size`.
    pub fn grown(&self, (w, h): (u32, u32)) -> Area {
        Area { x0: self.x0.saturating_sub(1), y0: self.y0.saturating_sub(1), x1: (self.x1 + 1).min(w), y1: (self.y1 + 1).min(h) }
    }

    pub fn pixels(&self) -> u64 {
        (self.x1 - self.x0) as u64 * (self.y1 - self.y0) as u64
    }

    fn with(&self, o: &Area) -> Area {
        Area { x0: self.x0.min(o.x0), y0: self.y0.min(o.y0), x1: self.x1.max(o.x1), y1: self.y1.max(o.y1) }
    }

    /// What of it isn't in `hole`.
    fn without(&self, hole: &Area) -> Vec<Area> {
        self.without_split(hole, false)
    }

    /// Cuts `hole` out of `self` into up to four disjoint rectangles; with `vertical`, the
    /// left and right strips span the full height (better when scrolling vertically).
    fn without_split(&self, hole: &Area, vertical: bool) -> Vec<Area> {
        if self.within(hole).is_none() {
            return vec![*self];
        }
        let (x0, x1) = (hole.x0.clamp(self.x0, self.x1), hole.x1.clamp(self.x0, self.x1));
        let (y0, y1) = (hole.y0.clamp(self.y0, self.y1), hole.y1.clamp(self.y0, self.y1));
        let around = if vertical {
            [Area { x1: x0, ..*self }, Area { x0: x1, ..*self }, Area { x0, y0: self.y0, x1, y1: y0 }, Area { x0, y0: y1, x1, y1: self.y1 }]
        } else {
            [Area { y1: y0, ..*self }, Area { y0: y1, ..*self }, Area { x0: self.x0, y0, x1: x0, y1 }, Area { x0: x1, y0, x1: self.x1, y1 }]
        };
        around.into_iter().filter(|a| a.x0 < a.x1 && a.y0 < a.y1).collect()
    }

    fn units(&self) -> Box4 {
        [self.x0 as i32 * PX, self.y0 as i32 * PX, self.x1 as i32 * PX, self.y1 as i32 * PX]
    }
}

/// Something in a scene.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Item {
    /// Its box. For text, where it starts.
    edges: Box4,
    clip: Box4,
    /// What else has a place: a stroke's ends, or what a shadow leaves out.
    more: Box4,
    /// Everything about it that isn't a place, mixed.
    rest: u64,
    /// The most it can paint, inside its clip.
    ink: Box4,
    /// One colour from edge to edge: only where the edges are makes a difference.
    plain: bool,
}

/// Mixes numbers into one (as wyhash does).
#[derive(Clone, Copy)]
struct Mix(u64);

impl Mix {
    fn add(&mut self, v: u64) {
        let m = (self.0 ^ v ^ 0x9e37_79b9_7f4a_7c15) as u128 * 0xe703_7ed1_a0b4_28db;
        self.0 = (m as u64) ^ ((m >> 64) as u64) ^ v.rotate_left(29);
    }

    fn floats(&mut self, v: &[f32]) {
        for p in v.chunks(2) {
            self.add((p[0] + 0.0).to_bits() as u64 | ((p.get(1).copied().unwrap_or(0.0) + 0.0).to_bits() as u64) << 32);
        }
    }

    fn boxed(&mut self, b: &Box4) {
        self.add(b[0] as u32 as u64 | (b[1] as u32 as u64) << 32);
        self.add(b[2] as u32 as u64 | (b[3] as u32 as u64) << 32);
    }
}

impl Item {
    fn quad(q: &Quad, scale: f32, seed: u64) -> Item {
        let parts = q.parts();
        let mut rest = Mix(seed);
        rest.floats(&parts.style);
        rest.floats(&q.numbers());
        if let Some(cut) = q.cut_from() {
            rest.floats(&cut);
        }
        let clip = cut(parts.clip.map(|v| units(v, scale)), [-NONE, -NONE, NONE, NONE]);
        let edges = box_of(parts.rect, scale);
        let pad = if parts.plain { 0 } else { units(parts.reach, scale) + PX };
        // Edges are drawn on whole pixels.
        let grown = [edges[0] - pad - PX / 2, edges[1] - pad - PX / 2, edges[2] + pad + PX / 2, edges[3] + pad + PX / 2];
        let ink = if parts.plain { edges.map(|v| (v + PX / 2).div_euclid(PX) * PX) } else { grown };
        let more = parts.more.map(|v| units(v, scale));
        Item { edges, clip, more, rest: rest.0, ink: cut(ink, clip), plain: parts.plain }
    }

    /// How it compares with others: the same for two items that paint the same pixels of
    /// `kept`, after moving `by`. Edges and clips from there on make no difference.
    fn key(&self, by: (i32, i32), kept: Option<Box4>) -> u64 {
        let mut clip = moved(self.clip, by);
        let mut edges = moved(self.edges, by);
        let past = |side: usize, v: i32, than: i32| if side < 2 { v <= than } else { v >= than };
        for side in 0..4 {
            // A clip has no part in it if the item ends well before.
            let out = if side < 2 { -PX } else { PX };
            let free = self.plain && past(side, clip[side], edges[side].saturating_add(out));
            // One colour cut off well before its edge could end anywhere.
            if self.plain && past(side, edges[side], clip[side].saturating_add(out)) {
                edges[side] = NONE;
            }
            if free {
                clip[side] = NONE;
            }
            if let Some(kept) = kept {
                if clip[side] != NONE && past(side, clip[side], kept[side]) {
                    clip[side] = NONE;
                }
                if self.plain && edges[side] != NONE && past(side, edges[side], kept[side]) {
                    edges[side] = NONE;
                }
            }
        }
        let mut m = Mix(self.rest);
        m.boxed(&edges);
        m.boxed(&clip);
        if !self.plain {
            m.boxed(&moved(self.more, by));
        }
        m.0
    }

    /// Whether it may paint some of `areas`.
    pub fn in_any(&self, areas: &[Area]) -> bool {
        areas.iter().any(|a| !empty(cut(self.ink, a.units())))
    }
}

/// The scene's items, in the order they are painted (each layer's quads and images, then
/// its text, then what is over it).
/// `groups`: a number for what is in the picture of each group.
pub(crate) fn items(scene: &Scene, text: &mut TextSystem, scale: f32, seed: u64, groups: &HashMap<u64, u64>, out: &mut Vec<Item>) {
    out.clear();
    for layer in scene.layers() {
        let mut images = layer.images.iter().peekable();
        for i in 0..=layer.under.len() {
            while let Some((_, d)) = images.next_if(|(mark, _)| *mark <= i) {
                let mut rest = Mix(seed ^ 1);
                rest.add(d.id);
                rest.add(d.version);
                rest.add(u64::from(d.width) << 32 | u64::from(d.height));
                rest.floats(&d.uv);
                rest.floats(&d.radii);
                if !d.cut.is_none() {
                    let r = d.cut.rect;
                    rest.floats(&[r.x - d.rect.x, r.y - d.rect.y, r.w, r.h]);
                    rest.floats(&d.cut.radii);
                }
                rest.floats(&[d.opacity]);
                match d.behind {
                    None => {}
                    Some(crate::Behind::Seen) => rest.add(1 << 32),
                    Some(crate::Behind::Mixed(b)) => rest.add(1 << 33 | b as u64),
                }
                rest.floats(&d.mask.map_or([-1.0; 4], Color::to_array));
                if let Some(f) = &d.filter {
                    f.matrix.iter().for_each(|r| rest.floats(r));
                    rest.floats(&[f.blur]);
                    if let Some(m) = &f.fade {
                        rest.floats(&m.line);
                        m.stops.iter().for_each(|(at, seen)| rest.floats(&[*at, *seen]));
                    }
                }
                if let Some(t) = &d.turn {
                    rest.add(groups.get(&d.id).copied().unwrap_or(0));
                    rest.floats(&t.m);
                    rest.floats(&[t.by, d.rect.w, d.rect.h]);
                }
                let (edges, clip) = (box_of(d.bounds(), scale), box_of(d.clip, scale));
                let ink = cut([edges[0] - PX, edges[1] - PX, edges[2] + PX, edges[3] + PX], clip);
                let more = if d.radii == [0.0; 4] { edges } else { box_of(d.round, scale) };
                out.push(Item { edges, clip, more, rest: rest.0, ink, plain: false });
            }
            if let Some(q) = layer.under.get(i) {
                out.push(Item::quad(q, scale, seed));
            }
        }
        // Marks past the last quad.
        debug_assert!(images.next().is_none());
        for t in &layer.text {
            let mut rest = Mix(seed ^ 2);
            rest.add(t.key.0);
            rest.floats(&t.color.to_array());
            let clip = box_of(t.clip, scale);
            let ink = text.ink(t.key);
            let drawn = crate::text::has_lines(&ink, t.y, &t.clip, scale);
            // Raised glyphs are put on whole pixels towards the top of the window, which is
            // down for those above it: that makes them another shape there.
            rest.add(match ink.raised {
                (0.0, 0.0) => 0,
                (high, _) if t.y + high > 1.0 => 0,
                (_, low) if t.y + low < -1.0 => 1,
                _ => 2 + t.y.to_bits() as u64,
            });
            let ink = box_of(ink.rect.translate(t.x, t.y), scale);
            let ink = cut([ink[0] - PX, ink[1] - PX, ink[2] + PX, ink[3] + PX], if drawn { clip } else { [0; 4] });
            let (x, y) = (units(t.x, scale), units(t.y, scale));
            let edges = [x, y, x, y];
            out.push(Item { edges, clip, more: edges, rest: rest.0, ink, plain: false });
        }
        out.extend(layer.over.iter().map(|q| Item::quad(q, scale, seed)));
    }
}

/// A number for a picture of `items`, `size` pixels large.
pub(crate) fn number(items: &[Item], size: (u32, u32), scale: f32, seed: u64) -> u64 {
    let mut m = Mix(seed);
    m.add(u64::from(size.0) << 32 | u64::from(size.1));
    m.floats(&[scale]);
    items.iter().for_each(|i| m.add(i.key((0, 0), None)));
    m.0
}

/// Part of the picture that moves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Moved {
    /// What is moved: where it is now, all of it inside what scrolls.
    pub to: Area,
    /// How far, in pixels.
    pub by: (i32, i32),
}

/// What makes the last picture into the next one.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Damage {
    /// No two of them share a pixel.
    pub moved: Vec<Moved>,
    /// What to paint again, after moving.
    pub areas: Vec<Area>,
}

impl Damage {
    pub fn all(size: (u32, u32)) -> Self {
        Damage { moved: Vec::new(), areas: vec![Area::all(size)] }
    }

    /// What stays where it is while the others move: with them it is the whole picture, each
    /// pixel once.
    pub fn stays(&self, size: (u32, u32)) -> Vec<Area> {
        let mut out = vec![Area::all(size)];
        for m in &self.moved {
            out = out.iter().flat_map(|a| a.without(&m.to)).collect();
        }
        out
    }

    fn add(&mut self, b: Box4, size: (u32, u32)) {
        let Some(a) = Area::around(b, size) else { return };
        self.areas.push(a);
        if self.areas.len() <= AREAS {
            return;
        }
        // Too many: the two that waste the least together become one.
        let mut best = (0, 1, i64::MAX);
        for i in 0..self.areas.len() {
            for j in i + 1..self.areas.len() {
                let (a, b) = (&self.areas[i], &self.areas[j]);
                let waste = a.with(b).pixels() as i64 - (a.pixels() + b.pixels()) as i64;
                if waste < best.2 {
                    best = (i, j, waste);
                }
            }
        }
        let b = self.areas.swap_remove(best.1);
        self.areas[best.0] = self.areas[best.0].with(&b);
    }

    /// What is seen through something is painted again whole where part of it is: a blur
    /// needs all that is behind it. `through`: where such things are.
    pub fn with_whole(&mut self, through: &[Area], size: (u32, u32)) {
        // (Moved, it may be cut off elsewhere, and its edges are part of a blur.)
        let moved: Vec<Area> = self.moved.iter().map(|m| m.to).collect();
        through.iter().filter(|t| moved.iter().any(|m| t.within(m).is_some())).for_each(|t| self.add(t.units(), size));
        for _ in 0..16 {
            let mut grown = false;
            for a in &mut self.areas {
                for t in through {
                    if t.within(a).is_some_and(|part| part != *t) {
                        (*a, grown) = (a.with(t), true);
                    }
                }
            }
            if !grown {
                return;
            }
            self.join();
        }
        *self = Damage::all(size);
    }

    fn pixels(&self) -> u64 {
        self.areas.iter().map(Area::pixels).sum()
    }

    /// Joins areas that are better painted as one.
    fn join(&mut self) {
        let mut i = 0;
        while i < self.areas.len() {
            let a = self.areas[i];
            let other = (i + 1..self.areas.len()).find(|&j| {
                let b = &self.areas[j];
                a.with(b).pixels() <= a.pixels() + b.pixels()
            });
            match other {
                Some(j) => {
                    self.areas[i] = a.with(&self.areas.swap_remove(j));
                    i = 0;
                }
                None => i += 1,
            }
        }
    }
}

/// The pixels of `area` that stay in it after moving `by`.
fn moved_of(area: Area, by: (i32, i32), size: (u32, u32)) -> Option<Moved> {
    let b = area.units();
    let kept = cut(b, moved(b, (by.0 * PX, by.1 * PX)));
    (!empty(kept)).then(|| Area::around(kept, size)).flatten().map(|to| Moved { to, by })
}

/// Cuts any scroller that lies wholly inside another out of it, returning the pieces that
/// still have pixels to move (at most [`MOVING`] in all).
fn cut_scrolled(chosen: &[(Area, (i32, i32))], size: (u32, u32)) -> Option<Vec<(Box4, Moved)>> {
    // Cut larger holes out first so nested holes don't split pieces that are already gone.
    let mut by_size: Vec<usize> = (0..chosen.len()).collect();
    by_size.sort_by_key(|&i| std::cmp::Reverse(chosen[i].0.pixels()));
    let mut out = Vec::with_capacity(MOVING);
    for (i, &(area, by)) in chosen.iter().enumerate() {
        let start = out.len();
        let mut parts = vec![area];
        let vertical = by.1.abs() > by.0.abs();
        for &j in &by_size {
            let other = chosen[j].0;
            if i != j && other.within(&area) == Some(other) {
                parts = parts.into_iter().flat_map(|p| p.without_split(&other, vertical)).collect();
            }
        }
        for p in parts {
            if let Some(m) = moved_of(p, by, size) {
                if out.len() == MOVING {
                    return None;
                }
                out.push((p.units(), m));
            }
        }
        if i + 1 == chosen.len() && out.len() == start {
            return None;
        }
    }
    Some(out)
}

/// Whether every point of `b` lies in some area of `areas`.
fn covered(b: Box4, areas: &[(Box4, Moved)]) -> bool {
    if empty(b) {
        return true;
    }
    let Some((a, _)) = areas.iter().find(|(a, _)| a[0] <= b[0] && b[0] < a[2] && a[1] <= b[1] && b[1] < a[3]) else {
        return false;
    };
    let (x, y) = (b[2].min(a[2]), b[3].min(a[3]));
    covered([x, b[1], b[2], y], areas) && covered([b[0], y, b[2], b[3]], areas)
}

/// The parts of the window that scrolled since the last frame by whole pixels, and how far:
/// up to [`MOVING`] disjoint pieces, cutting inner scrollers out of outer ones that contain
/// them wholly.
fn scrolled(before: &[Scroller], now: &[Scroller], size: (u32, u32), scale: f32) -> Vec<(Box4, Moved)> {
    let mut all: Vec<(Area, Moved)> = Vec::new();
    // Mostly they are the same ones in the same order; else they are looked up. (A page has
    // as many as it likes.)
    let mut places: Option<HashMap<u64, &Scroller>> = None;
    for (i, n) in now.iter().enumerate() {
        let b = match before.get(i) {
            Some(b) if b.id == n.id => b,
            _ => match places.get_or_insert_with(|| before.iter().map(|b| (b.id, b)).collect()).get(&n.id) {
                Some(b) => b,
                None => continue,
            },
        };
        if b.area != n.area {
            continue;
        }
        let by = ((b.at.0 - n.at.0) as f64 * scale as f64, (b.at.1 - n.at.1) as f64 * scale as f64);
        let whole = (by.0.round(), by.1.round());
        if whole == (0.0, 0.0) || (by.0 - whole.0).abs() > 1e-3 || (by.1 - whole.1).abs() > 1e-3 {
            continue;
        }
        if whole.0.abs() > size.0 as f64 || whole.1.abs() > size.1 as f64 {
            continue;
        }
        let by = (whole.0 as i32, whole.1 as i32);
        // The pixels that are all inside it, and those of them that stay so.
        let area = box_of(n.area, scale);
        let up = |v: i32| -(-v).div_euclid(PX) * PX;
        let down = |v: i32| v.div_euclid(PX) * PX;
        let area = [up(area[0]).max(0), up(area[1]).max(0), down(area[2]).min(size.0 as i32 * PX), down(area[3]).min(size.1 as i32 * PX)];
        let Some(area) = (!empty(area)).then(|| Area::around(area, size)).flatten() else { continue };
        let Some(m) = moved_of(area, by, size) else { continue };
        all.push((area, m));
    }
    all.sort_by_key(|(_, m)| std::cmp::Reverse(m.to.pixels()));
    let mut chosen: Vec<(Area, (i32, i32))> = Vec::new();
    let mut best: Vec<(Box4, Moved)> = Vec::new();
    // (A page says how many there are, and how they lie: looked at are only the largest. Else
    // hundreds, one inside another, would be cut out of each other again for each one more.)
    for (area, m) in all.into_iter().take(4 * MOVING) {
        if chosen.len() == MOVING {
            break;
        }
        let ok = chosen.iter().all(|(other, _)| other.within(&area).is_none_or(|part| *other != area && (part == *other || part == area)));
        if !ok {
            continue;
        }
        chosen.push((area, m.by));
        match cut_scrolled(&chosen, size) {
            Some(pieces) => {
                best = pieces;
                if best.len() == MOVING {
                    break;
                }
            }
            None => {
                chosen.pop();
            }
        }
    }
    best
}

/// Adds what differs between two lists of (key, ink).
fn differences(before: &[(u64, Box4)], now: &[(u64, Box4)], mut found: impl FnMut(Box4)) {
    let same = |(a, b): &(&(u64, Box4), &(u64, Box4))| a.0 == b.0;
    let start = before.iter().zip(now).take_while(same).count();
    let (before, now) = (&before[start..], &now[start..]);
    let end = before.iter().rev().zip(now.iter().rev()).take_while(same).count();
    let (before, now) = (&before[..before.len() - end], &now[..now.len() - end]);
    // The nth of each kind goes with the other's nth.
    let mut places: HashMap<u64, Vec<usize>> = HashMap::with_capacity(before.len());
    for (i, (key, _)) in before.iter().enumerate().rev() {
        places.entry(*key).or_default().push(i);
    }
    let pairs: Vec<Option<usize>> = now.iter().map(|(key, _)| places.get_mut(key).and_then(Vec::pop)).collect();
    // Those that are in the same order in both: the longest rising row of places.
    let mut ends: Vec<usize> = Vec::new();
    let mut previous = vec![usize::MAX; now.len()];
    for (i, p) in pairs.iter().enumerate() {
        let Some(p) = p else { continue };
        let at = ends.partition_point(|&e| pairs[e] < Some(*p));
        if at > 0 {
            previous[i] = ends[at - 1];
        }
        if at == ends.len() {
            ends.push(i);
        } else {
            ends[at] = i;
        }
    }
    let (mut stays, mut stay_before) = (vec![false; now.len()], vec![false; before.len()]);
    let mut at = ends.last().copied().unwrap_or(usize::MAX);
    while let Some(Some(p)) = pairs.get(at) {
        (stays[at], stay_before[*p]) = (true, true);
        at = previous[at];
    }
    now.iter().zip(&stays).filter(|(_, s)| !**s).for_each(|((_, ink), _)| found(*ink));
    before.iter().zip(&stay_before).filter(|(_, s)| !**s).for_each(|((_, ink), _)| found(*ink));
}

/// What to do to the last picture, of `before`, to get the one of `now`.
pub(crate) fn compare(
    (before, scrolled_before): (&[Item], &[Scroller]),
    (now, scrolled_now): (&[Item], &[Scroller]),
    size: (u32, u32),
    scale: f32,
) -> Damage {
    let mut damage = Damage::default();
    let whole = Area::all(size).units();
    let scrolled = scrolled(scrolled_before, scrolled_now, size, scale);
    let list = |items: &[Item], by: (i32, i32), kept: Option<Box4>, areas: &[(Box4, Moved)]| -> Vec<(u64, Box4)> {
        items
            .iter()
            .filter_map(|i| {
                let ink = cut(moved(i.ink, by), kept.unwrap_or(whole));
                // Around what scrolls, only what reaches out of it counts.
                (!empty(ink) && !covered(ink, areas)).then(|| (i.key(by, kept), ink))
            })
            .collect()
    };
    let still = (0, 0);
    differences(&list(before, still, None, &scrolled), &list(now, still, None, &scrolled), |ink| damage.add(ink, size));
    for (area, m) in scrolled {
        let kept = Some(m.to.units());
        let by = (m.by.0 * PX, m.by.1 * PX);
        differences(&list(before, by, kept, &[]), &list(now, still, kept, &[]), |ink| damage.add(ink, size));
        // What came into view.
        let k = m.to.units();
        damage.add([area[0], area[1], area[2], k[1]], size);
        damage.add([area[0], k[3], area[2], area[3]], size);
        damage.add([area[0], k[1], k[0], k[3]], size);
        damage.add([k[2], k[1], area[2], k[3]], size);
        damage.moved.push(m);
    }
    damage.join();
    if damage.pixels() as f64 > Area::all(size).pixels() as f64 * MOST {
        return Damage::all(size);
    }
    damage
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZE: (u32, u32) = (200, 100);

    fn list(quads: &[Quad]) -> Vec<Item> {
        quads.iter().map(|q| Item::quad(q, 1.0, 7)).collect()
    }

    fn quad(x: f32, y: f32, w: f32, h: f32) -> Quad {
        Quad::rect(Rect::new(x, y, w, h), Color::BLACK).radius(3.0)
    }

    fn area(x0: u32, y0: u32, x1: u32, y1: u32) -> Area {
        Area { x0, y0, x1, y1 }
    }

    #[test]
    fn only_what_differs_is_painted_again() {
        let (a, b, c) = (quad(10.0, 10.0, 20.0, 20.0), quad(100.0, 10.0, 20.0, 20.0), quad(100.0, 60.0, 20.0, 20.0));
        let of = |x: &[Quad], y: &[Quad]| compare((&list(x), &[]), (&list(y), &[]), SIZE, 1.0);
        assert_eq!(of(&[a, b], &[a, b]), Damage::default());
        assert_eq!(of(&[a, b], &[a]).areas, [area(98, 8, 122, 32)]);
        assert_eq!(of(&[a, b], &[a, c]).areas, [area(98, 58, 122, 82), area(98, 8, 122, 32)]);
        // The order counts, whatever stays on top.
        assert_eq!(of(&[a, b], &[b, a]).areas.len(), 1);
        assert_eq!(of(&[a, a], &[a]).areas, [area(8, 8, 32, 32)]);
    }

    #[test]
    fn what_scrolls_moves_and_what_stays_is_painted_again() {
        let frame = Rect::new(0.0, 0.0, 200.0, 100.0);
        let scene = |y: f32| {
            let back = Quad::rect(frame, Color::WHITE).clip(frame);
            let header = Quad::rect(Rect::new(0.0, 0.0, 200.0, 10.0), Color::BLACK).clip(frame);
            let cards = (0..20).map(|i| quad(10.0, i as f32 * 30.0 - y, 50.0, 20.0).clip(frame));
            let seen = cards.filter(|q| q.covers().is_some_and(|r| r.h > 0.0));
            std::iter::once(back).chain(seen).chain([header]).collect::<Vec<_>>()
        };
        let at = |y: f32| [Scroller { id: 1, area: frame, at: (0.0, y) }];
        let d = compare((&list(&scene(100.0)), &at(100.0)), (&list(&scene(120.0)), &at(120.0)), SIZE, 1.0);
        assert_eq!(d.moved, [Moved { to: area(0, 0, 200, 80), by: (0, -20) }]);
        assert_eq!(d.areas, [area(0, 0, 200, 10), area(0, 80, 200, 100)]);
        // Not by whole pixels, or somewhere else altogether: nothing to move.
        let half = compare((&list(&scene(100.0)), &at(100.0)), (&list(&scene(120.5)), &at(120.5)), SIZE, 1.0);
        assert_eq!(half, Damage { moved: Vec::new(), areas: vec![area(8, 0, 62, 100)] });
        let far = compare((&list(&scene(0.0)), &at(0.0)), (&list(&scene(400.0)), &at(400.0)), SIZE, 1.0);
        assert_eq!((far.moved.len(), far.areas.len()), (0, 1));
    }

    #[test]
    fn many_parts_inside_one_another_cost_no_more_than_a_few() {
        let at = |y: f32| {
            (0..500).map(|i| Scroller { id: i, area: Rect::new(0.0, 0.0, 200.0, 600.0 - i as f32), at: (0.0, y) }).collect::<Vec<_>>()
        };
        let start = std::time::Instant::now();
        let pieces = scrolled(&at(0.0), &at(5.0), (200, 600), 1.0);
        assert!(pieces.len() <= MOVING);
        assert!(start.elapsed() < std::time::Duration::from_secs(2), "{:?}", start.elapsed());
    }

    #[test]
    fn parts_that_move_at_once_each_keep_their_picture() {
        let (left, right) = (Rect::new(0.0, 0.0, 90.0, 100.0), Rect::new(100.0, 0.0, 100.0, 60.0));
        let scene = |a: f32, b: f32| {
            let rows = |frame: Rect, y: f32| (0..20).map(move |i| quad(frame.x + 10.0, i as f32 * 30.0 - y, 50.0, 20.0).clip(frame));
            let seen = rows(left, a).chain(rows(right, b)).filter(|q| q.covers().is_some_and(|r| r.h > 0.0));
            seen.collect::<Vec<_>>()
        };
        let at = |a: f32, b: f32| [(1, left, a), (2, right, b)].map(|(id, area, y)| Scroller { id, area, at: (0.0, y) });
        let d = compare((&list(&scene(100.0, 90.0)), &at(100.0, 90.0)), (&list(&scene(110.0, 80.0)), &at(110.0, 80.0)), SIZE, 1.0);
        let moved = [Moved { to: area(0, 0, 90, 90), by: (0, -10) }, Moved { to: area(100, 10, 200, 60), by: (0, 10) }];
        assert_eq!(d.moved, moved);
        // What came into view, and little more.
        assert!((1900..2200).contains(&d.pixels()), "{:?}", d.areas);
        // With what stays that is every pixel once.
        let mut times = vec![0; (SIZE.0 * SIZE.1) as usize];
        for a in d.stays(SIZE).iter().chain(moved.iter().map(|m| &m.to)) {
            (a.y0..a.y1).for_each(|y| (a.x0..a.x1).for_each(|x| times[(y * SIZE.0 + x) as usize] += 1));
        }
        assert!(times.iter().all(|t| *t == 1));
        // Of two that partially overlap the larger one moves.
        let over = |y: f32| {
            [Scroller { id: 1, area: left, at: (0.0, y) }, Scroller { id: 2, area: Rect::new(50.0, 0.0, 60.0, 50.0), at: (0.0, y) }]
        };
        let found = scrolled(&over(0.0), &over(5.0), SIZE, 1.0);
        assert_eq!(found.iter().map(|(_, m)| m.to).collect::<Vec<_>>(), [area(0, 0, 90, 95)]);
        // One wholly inside the other is cut out of it, so both move their own way.
        let (outer, inner) = (Rect::new(0.0, 0.0, 200.0, 100.0), Rect::new(40.0, 20.0, 120.0, 60.0));
        let nested_scene = |a: f32, b: f32| {
            let outer_back = std::iter::once(Quad::rect(outer, Color::WHITE).clip(outer));
            let outer_left = (0..20).map(|i| quad(5.0, i as f32 * 30.0 - a, 25.0, 20.0).clip(outer));
            let outer_right = (0..20).map(|i| quad(170.0, i as f32 * 30.0 - a, 25.0, 20.0).clip(outer));
            let inner_back = std::iter::once(Quad::rect(inner, Color::WHITE).clip(inner));
            let inner_rows = (0..20).map(|i| quad(50.0, 20.0 + i as f32 * 25.0 - b, 80.0, 15.0).clip(inner));
            outer_back
                .chain(outer_left)
                .chain(outer_right)
                .chain(inner_back)
                .chain(inner_rows)
                .filter(|q| q.covers().is_some_and(|r| r.h > 0.0))
                .collect::<Vec<_>>()
        };
        let nested_at = |a: f32, b: f32| [(1, outer, a), (2, inner, b)].map(|(id, area, y)| Scroller { id, area, at: (0.0, y) });
        let nd = compare(
            (&list(&nested_scene(100.0, 90.0)), &nested_at(100.0, 90.0)),
            (&list(&nested_scene(110.0, 80.0)), &nested_at(110.0, 80.0)),
            SIZE,
            1.0,
        );
        assert_eq!(
            nd.moved,
            [
                Moved { to: area(0, 0, 40, 90), by: (0, -10) },
                Moved { to: area(160, 0, 200, 90), by: (0, -10) },
                Moved { to: area(40, 0, 160, 10), by: (0, -10) },
                Moved { to: area(40, 80, 160, 90), by: (0, -10) },
                Moved { to: area(40, 30, 160, 80), by: (0, 10) },
            ]
        );
        // Every pixel of the window is moved or stays, once.
        let mut times = vec![0; (SIZE.0 * SIZE.1) as usize];
        for a in nd.stays(SIZE).iter().chain(nd.moved.iter().map(|m| &m.to)) {
            (a.y0..a.y1).for_each(|y| (a.x0..a.x1).for_each(|x| times[(y * SIZE.0 + x) as usize] += 1));
        }
        assert!(times.iter().all(|t| *t == 1));
        // Only the newly scrolled-in strips and the edge between outer and inner are painted again.
        assert!((4400..5000).contains(&nd.pixels()), "{:?} ({})", nd.areas, nd.pixels());
        assert!(nd.areas.iter().any(|a| a.within(&area(40, 10, 160, 20)) == Some(area(40, 10, 160, 20))), "{:?}", nd.areas);
        // Works even when the inner keeps more pixels than the outer.
        let big_inner = scrolled(&nested_at(100.0, 90.0), &nested_at(170.0, 95.0), SIZE, 1.0);
        assert_eq!(
            big_inner.iter().map(|(_, m)| *m).collect::<Vec<_>>(),
            [
                Moved { to: area(40, 20, 160, 75), by: (0, -5) },
                Moved { to: area(0, 0, 40, 30), by: (0, -70) },
                Moved { to: area(160, 0, 200, 30), by: (0, -70) },
            ]
        );
        // Identical areas still pick only the better one.
        let same = |a: f32, b: f32| [(1, outer, a), (2, outer, b)].map(|(id, area, y)| Scroller { id, area, at: (0.0, y) });
        assert_eq!(scrolled(&same(0.0, 0.0), &same(20.0, 5.0), SIZE, 1.0).len(), 1);
        // And no more than so many.
        let many = |y: f32| {
            (0..20).map(|i| Scroller { id: i, area: Rect::new(i as f32 * 10.0, 0.0, 10.0, 50.0), at: (0.0, y) }).collect::<Vec<_>>()
        };
        assert_eq!(scrolled(&many(0.0), &many(5.0), SIZE, 1.0).len(), MOVING);
    }

    #[test]
    fn many_scrollers_are_found_in_any_order() {
        const N: u64 = 50_000;
        let at = |id: u64, y: f32| Scroller { id, area: Rect::new(0.0, 0.0, 100.0, 50.0), at: (0.0, if id == N / 2 { y } else { 0.0 }) };
        let (before, now): (Vec<_>, Vec<_>) = (0..N).map(|id| (at(id, 0.0), at(id, 3.0))).unzip();
        let first = |a: &[Scroller], b: &[Scroller]| scrolled(a, b, SIZE, 1.0).first().map(|(_, m)| *m);
        let moved = first(&before, &now);
        assert_eq!(moved, Some(Moved { to: area(0, 0, 100, 47), by: (0, -3) }));
        // One is new in front, others changed places, one has another size.
        let mut other = now.clone();
        other.reverse();
        other.insert(0, at(N, 3.0));
        let start = std::time::Instant::now();
        for _ in 0..50 {
            assert_eq!(first(&before, &other), moved);
            assert_eq!(first(&other, &before).map(|m| m.by), Some((0, 3)));
        }
        // Looking through all of them for each takes 30 s.
        assert!(start.elapsed().as_secs() < 10, "{:?}", start.elapsed());
        let i = N as usize / 2;
        other = now;
        other[i].area.w = 90.0;
        assert_eq!(first(&before, &other), None);
    }

    #[test]
    fn many_changes_become_a_few_areas() {
        let all: Vec<Quad> = (0..60).map(|i| quad((i % 20) as f32 * 10.0, (i / 20) as f32 * 40.0, 4.0, 4.0)).collect();
        let some: Vec<Quad> = all.iter().enumerate().filter(|(i, _)| i % 20 == 3 || i % 20 == 4).map(|(_, q)| *q).collect();
        let d = compare((&list(&all), &[]), (&list(&some), &[]), SIZE, 1.0);
        assert!(!d.areas.is_empty() && d.areas.len() <= AREAS, "{d:?}");
        // Hostile numbers are only numbers.
        let odd = [f32::NAN, f32::INFINITY, -1e30, 0.0].map(|v| quad(v, v, v, v));
        compare((&list(&odd), &[]), (&list(&all), &[]), SIZE, 1.0);
    }
}
