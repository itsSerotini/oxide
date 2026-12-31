//! Scrolling of elements inside pages, and the wheel.
//!
//! The browser owns every scroll position: the wheel moves them here, scripts ask for
//! changes ([`PointerAsk::ScrollElement`]), and the page is told what became of them.
//! A page whose `wheel` listeners may cancel scrolling (maps, zoomable pictures) is asked
//! before the wheel scrolls over them, but not waited for long.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use oxide_core::TabId;
use oxide_core::script::PointerAsk;
use oxide_gfx::{Point, Rect};
use oxide_html::NodeId;
use oxide_layout::{Geometry, Scrolled};

use crate::shell::Shell;

/// How long the wheel waits for a page's listeners before it scrolls anyway.
const PATIENCE: Duration = Duration::from_millis(200);
/// Scrolled elements remembered per page (what a page asks for is untrusted).
const MAX_ELEMENTS: usize = 10_000;
/// How long a smooth scroll takes, in seconds.
pub const GLIDE: f32 = 0.35;

/// An element on its way to where a script wants it, smoothly.
#[derive(Debug, Clone, Copy)]
struct Glide {
    from: (f32, f32),
    to: (f32, f32),
    since: Instant,
    /// The document revision it is meant for: it starts once that is laid out, which says how
    /// far it can go (`None`: it has started).
    revision: Option<u64>,
}

/// One page's scrolled elements.
#[derive(Debug, Default)]
struct Positions {
    nav: u64,
    at: HashMap<NodeId, (f32, f32)>,
    /// Positions scripts asked for, with the document revision they are meant for: they
    /// keep until the layout of that one says how far it can scroll.
    asked: HashMap<NodeId, u64>,
    glides: HashMap<NodeId, Glide>,
    /// Nodes whose `wheel` listeners may cancel scrolling.
    listeners: HashSet<NodeId>,
}

/// A wheel turn the page has been asked about.
#[derive(Debug)]
struct Waiting {
    id: u32,
    /// The tab it was over, or the frame in it, and where.
    tab: TabId,
    page: TabId,
    mouse: Point,
    delta: (f32, f32),
    since: Instant,
}

/// The wheel over a page, for the page's own listeners.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WheelEvent {
    pub page: TabId,
    pub node: Option<NodeId>,
    pub delta: (f32, f32),
    /// The browser waits for the answer with this id.
    pub id: Option<u32>,
}

#[derive(Debug, Default)]
pub struct Scrolling {
    pages: HashMap<TabId, Positions>,
    /// Nothing moves smoothly.
    pub still: bool,
    waiting: Vec<Waiting>,
    next_id: u32,
    /// Elements the browser scrolled, for the page to hear.
    changed: Vec<(TabId, NodeId, (f32, f32))>,
    wheels: Vec<WheelEvent>,
}

impl Scrolling {
    /// The scrolled elements of a page.
    pub fn positions(&self, page: TabId, nav: u64) -> HashMap<NodeId, (f32, f32)> {
        self.pages.get(&page).filter(|p| p.nav == nav).map(|p| p.at.clone()).unwrap_or_default()
    }

    fn page(&mut self, page: TabId, nav: u64) -> &mut Positions {
        let p = self.pages.entry(page).or_default();
        if p.nav != nav {
            *p = Positions { nav, ..Default::default() };
        }
        p
    }

    /// What the page `nav` shown in `page` says. Returns whether anything may look different.
    pub fn ask(&mut self, page: TabId, nav: u64, ask: PointerAsk) -> bool {
        match ask {
            PointerAsk::ScrollElement { node, x, y, revision, smooth } => {
                let smooth = smooth && !self.still;
                let p = self.page(page, nav);
                if p.at.len().max(p.glides.len()) >= MAX_ELEMENTS && !p.at.contains_key(&node) {
                    return false;
                }
                p.glides.remove(&node);
                if smooth {
                    let from = p.at.get(&node).copied().unwrap_or_default();
                    p.glides.insert(node, Glide { from, to: (x, y), since: Instant::now(), revision: Some(revision) });
                    return true;
                }
                p.at.insert(node, (x, y));
                p.asked.insert(node, revision);
                true
            }
            PointerAsk::WheelListeners(nodes) => {
                self.page(page, nav).listeners = nodes.into_iter().collect();
                false
            }
            PointerAsk::WheelDone { id, scroll } => {
                let Some(w) = self.waiting.iter_mut().find(|w| w.id == id && w.page == page) else { return false };
                if scroll {
                    // Due now.
                    w.since = w.since.checked_sub(PATIENCE).unwrap_or(w.since);
                } else {
                    self.waiting.retain(|w| w.id != id);
                }
                scroll
            }
            // The window's.
            PointerAsk::PressTaken | PointerAsk::Select(_) => false,
        }
    }

    /// Keeps a page's positions to what its layout of `revision` can scroll to.
    pub fn limit(&mut self, page: TabId, nav: u64, revision: u64, geometry: &Geometry) {
        let p = self.page(page, nav);
        if p.at.is_empty() && p.glides.is_empty() {
            return;
        }
        let max: HashMap<NodeId, (f32, f32)> = geometry.spaces.iter().filter_map(|s| Some((s.scroller()?, s.max))).collect();
        p.glides.retain(|node, g| {
            if g.revision.is_some_and(|r| r > revision) {
                return true;
            }
            let Some(max) = max.get(node) else { return false };
            g.to = (g.to.0.min(max.0), g.to.1.min(max.1));
            if g.revision.take().is_some() {
                g.since = Instant::now();
            }
            true
        });
        let mut changed = Vec::new();
        let asked = &mut p.asked;
        p.at.retain(|node, at| {
            if asked.get(node).is_some_and(|&r| r > revision) {
                return true;
            }
            let was_asked = asked.remove(node).is_some();
            let Some(max) = max.get(node) else { return false };
            let new = (at.0.min(max.0), at.1.min(max.1));
            if new != *at || was_asked {
                *at = new;
                changed.push((page, *node, new));
            }
            true
        });
        self.changed.append(&mut changed);
    }

    /// The browser scrolls an element.
    pub fn put(&mut self, page: TabId, nav: u64, node: NodeId, to: (f32, f32)) {
        let p = self.page(page, nav);
        p.glides.remove(&node);
        p.at.insert(node, to);
        self.changed.push((page, node, to));
    }

    /// Moves what is on its way.
    fn glide(&mut self, now: Instant) {
        for (page, p) in &mut self.pages {
            let at = &mut p.at;
            let changed = &mut self.changed;
            p.glides.retain(|node, g| {
                if g.revision.is_some() {
                    return true;
                }
                let t = (now.saturating_duration_since(g.since).as_secs_f32() / GLIDE).min(1.0);
                let eased = 1.0 - (1.0 - t).powi(3);
                let on = |a: f32, b: f32| if t >= 1.0 { b } else { (a + (b - a) * eased).round() };
                let to = (on(g.from.0, g.to.0), on(g.from.1, g.to.1));
                if at.insert(*node, to) != Some(to) {
                    changed.push((*page, *node, to));
                }
                t < 1.0
            });
        }
    }

    pub fn gliding(&self) -> bool {
        self.pages.values().any(|p| p.glides.values().any(|g| g.revision.is_none()))
    }

    /// Forgets pages that are gone.
    pub fn retain(&mut self, live: impl Fn(TabId) -> bool) {
        self.pages.retain(|t, _| live(*t));
        self.waiting.retain(|w| live(w.page));
    }

    pub fn take_changed(&mut self) -> Vec<(TabId, NodeId, (f32, f32))> {
        std::mem::take(&mut self.changed)
    }

    pub fn take_wheels(&mut self) -> Vec<WheelEvent> {
        std::mem::take(&mut self.wheels)
    }

    /// Whether a wheel turn waits for a page.
    pub fn waiting(&self) -> bool {
        !self.waiting.is_empty()
    }
}

/// Elements and the positions they come to.
type Targets = Vec<(NodeId, (f32, f32))>;

/// How far `scroller`s under page point (x, y) should scroll: on each axis the innermost
/// one that can still move that way takes it. Returns what they come to and what is left.
pub fn wheel_targets(g: &Geometry, x: f32, y: f32, delta: (f32, f32), s: &Scrolled<'_>) -> (Targets, (f32, f32)) {
    let (mut out, mut left): (Targets, _) = (Vec::new(), delta);
    for sp in g.scrollers_at(x, y, s) {
        let Some(node) = sp.scroller() else { continue };
        let (user, at) = (sp.user_scrolls(), sp.offset(s));
        let axis = |on: bool, at: f32, max: f32, d: &mut f32| {
            let to = (at + *d).clamp(0.0, max);
            if !on || *d == 0.0 || (to - at).abs() <= 0.01 {
                return at;
            }
            *d = 0.0;
            to
        };
        let to = (axis(user.0, at.0, sp.max.0, &mut left.0), axis(user.1, at.1, sp.max.1, &mut left.1));
        if to != at {
            out.push((node, to));
        }
        if left == (0.0, 0.0) {
            break;
        }
    }
    (out, left)
}

/// The pages under the pointer, innermost first: frames as drawn last frame, then the tab.
fn pages_at(shell: &Shell, tab: TabId, m: Point) -> Vec<(TabId, Rect)> {
    let frames = shell.frame_rects.get(&tab).into_iter().flatten().rev().filter(|(_, r)| r.contains(m)).copied();
    let own = shell.drawn.get(&tab).map(|(r, _)| (tab, *r));
    frames.chain(own).collect()
}

/// The page at `m`, and the element there: for files that are dropped on it. (Between two
/// frames: `views` is what is on screen.)
pub fn page_at(shell: &Shell, m: Point) -> Option<(TabId, Option<NodeId>, (f32, f32))> {
    let ws = shell.browser.workspace();
    // Where pages are is in their own px, which the user may have made larger.
    let (tab, m) = [ws.active, ws.split].into_iter().flatten().find_map(|t| {
        let z = shell.zoom_of(t);
        let m = Point::new(m.x / z, m.y / z);
        shell.views.get(&t).is_some_and(|(r, _)| r.contains(m)).then_some((t, m))
    })?;
    let frame = shell.frame_rects.get(&tab).into_iter().flatten().rev().find(|(_, r)| r.contains(m));
    let page = frame.map_or(tab, |f| f.0);
    let (view, _) = *shell.views.get(&page)?;
    let m = shell.in_view(page, m);
    let at = (m.x - view.x, m.y - view.y);
    let node = shell.with_scrolled(page, |l, s| l.hit_at_scrolled(at.0 + s.page.0, at.1 + s.page.1, s)).flatten();
    Some((page, node, at))
}

/// The wheel turned over `tab` at `m`. Pages hear about it, and what is under the pointer
/// scrolls: now, or once a page that may want the wheel for itself has said it doesn't.
pub fn wheel(shell: &mut Shell, tab: TabId, m: Point, delta: (f32, f32)) {
    let pages = pages_at(shell, tab, m);
    // Only the innermost page's own elements can have it.
    let Some(&(page, _)) = pages.first() else { return };
    let mut id = None;
    if let (Some((nav, doc)), Some(layout), Some(&(view, scroll))) = (shell.page_of(page), shell.layouts.get(&page), shell.drawn.get(&page))
    {
        let at = shell.scrolling.positions(page, nav);
        let of = |n: NodeId| at.get(&n).copied().unwrap_or_default();
        let s = Scrolled { page: scroll, viewport: (view.w, view.h), of: &of };
        let m = shell.in_view(page, m);
        let node = layout.list.geometry.hit_at_scrolled(m.x - view.x + scroll.0, m.y - view.y + scroll.1, &s);
        let listeners = &shell.scrolling.page(page, nav).listeners;
        let document = &doc.document;
        let up = |n: &NodeId| (n.index() < document.len()).then(|| document.node(*n).parent.or_else(|| document.shadow_host(*n))).flatten();
        let listened = listeners.contains(&oxide_html::Document::ROOT) || std::iter::successors(node, up).any(|n| listeners.contains(&n));
        if listened {
            shell.scrolling.next_id = shell.scrolling.next_id.wrapping_add(1);
            id = Some(shell.scrolling.next_id);
        }
        shell.scrolling.wheels.push(WheelEvent { page, node, delta, id });
    }
    match id {
        Some(id) => shell.scrolling.waiting.push(Waiting { id, tab, page, mouse: m, delta, since: Instant::now() }),
        None => scroll_at(shell, tab, m, delta),
    }
}

/// Scrolls for the wheel turns that needn't wait any longer.
pub fn settle(shell: &mut Shell) {
    shell.scrolling.still = shell.reduced_motion;
    shell.scrolling.glide(Instant::now());
    if shell.scrolling.waiting.is_empty() {
        return;
    }
    let (due, waiting) = std::mem::take(&mut shell.scrolling.waiting).into_iter().partition(|w: &Waiting| w.since.elapsed() >= PATIENCE);
    shell.scrolling.waiting = waiting;
    for w in due {
        // (In split view it is not always the side that is drawn first.)
        scroll_at(shell, w.tab, w.mouse, w.delta);
    }
}

/// Scrolls what is under the pointer, from the inside out.
fn scroll_at(shell: &mut Shell, tab: TabId, m: Point, mut delta: (f32, f32)) {
    for (page, _) in pages_at(shell, tab, m) {
        let Some(&(view, scroll)) = shell.drawn.get(&page) else { continue };
        let Some((nav, _)) = shell.page_of(page) else { continue };
        let Some(list) = shell.layouts.get(&page).map(|l| l.list.clone()) else { continue };
        let at = shell.scrolling.positions(page, nav);
        let of = |n: NodeId| at.get(&n).copied().unwrap_or_default();
        let s = Scrolled { page: scroll, viewport: (view.w, view.h), of: &of };
        let m = shell.in_view(page, m);
        let (x, y) = (m.x - view.x + scroll.0, m.y - view.y + scroll.1);
        // What moves by itself stops where it is once the user turns the wheel over it.
        for space in list.geometry.scrollers_at(x, y, &s) {
            if let Some(node) = space.scroller().filter(|_| space.user_scrolls() != (false, false)) {
                shell.scrolling.page(page, nav).glides.remove(&node);
            }
        }
        let g = &list.geometry;
        if (delta.0 != 0.0 && !g.locked_x || delta.1 != 0.0 && !g.locked) && shell.scroll_glides.remove(&page) {
            shell.page_scroll_x.insert(page, scroll.0);
            shell.page_scroll.insert(page, scroll.1);
        }
        let (targets, left) = wheel_targets(&list.geometry, x, y, delta, &s);
        for (node, to) in targets {
            let p = shell.scrolling.page(page, nav);
            p.at.insert(node, to);
            p.asked.remove(&node);
            p.glides.remove(&node);
            shell.scrolling.changed.push((page, node, to));
        }
        delta = left;
        if !list.geometry.locked {
            let max = (shell.page_height.get(&page).copied().unwrap_or(0.0) - view.h).max(0.0);
            let cur = shell.page_scroll.get(&page).copied().unwrap_or(0.0).clamp(0.0, max);
            let next = (cur + delta.1).clamp(0.0, max);
            if (next - cur).abs() > 0.01 {
                shell.page_scroll.insert(page, next);
                delta.1 = 0.0;
            }
        }
        if !list.geometry.locked_x {
            let max = (shell.page_width.get(&page).copied().unwrap_or(0.0) - view.w).max(0.0);
            let cur = shell.page_scroll_x.get(&page).copied().unwrap_or(0.0).clamp(0.0, max);
            let next = (cur + delta.0).clamp(0.0, max);
            if (next - cur).abs() > 0.01 {
                shell.page_scroll_x.insert(page, next);
                delta.0 = 0.0;
            }
        }
        if delta == (0.0, 0.0) {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oxide_layout::Rect as R;
    use oxide_layout::geometry::{Region, RegionKind, Space, SpaceKind};

    fn space(node: u32, y: f32, h: f32, max: (f32, f32), parent: Option<usize>, user: bool) -> Space {
        let kind = SpaceKind::Scroll { user: (user, user) };
        Space { node: Some(NodeId(node)), kind, clip: R::new(0.0, y, 100.0, h), round: [0.0; 4], max, scale: (1.0, 1.0), parent }
    }

    fn two(user: bool) -> Geometry {
        let hit = |node, y, h, space| Region { rect: R::new(0.0, y, 100.0, h), node: NodeId(node), space, kind: RegionKind::Box };
        Geometry {
            spaces: vec![space(1, 0.0, 300.0, (0.0, 300.0), None, true), space(2, 50.0, 100.0, (40.0, 100.0), Some(0), user)],
            hits: vec![hit(1, 0.0, 300.0, None), hit(2, 50.0, 100.0, Some(0)), hit(3, 50.0, 200.0, Some(1))],
            ..Default::default()
        }
    }

    #[test]
    fn the_wheel_goes_to_the_innermost_scroller_that_can_move() {
        let (g, zero) = (two(true), (0.0, 0.0));
        let inner = |y: f32| move |n: NodeId| if n == NodeId(2) { (0.0, y) } else { (0.0, 0.0) };
        let at = |of: &dyn Fn(NodeId) -> (f32, f32), y, d| wheel_targets(&g, 10.0, y, d, &Scrolled { of, ..Scrolled::NOT });
        assert_eq!(at(&inner(0.0), 60.0, (0.0, 40.0)), (vec![(NodeId(2), (0.0, 40.0))], zero), "inner first");
        assert_eq!(at(&inner(100.0), 60.0, (0.0, 40.0)), (vec![(NodeId(1), (0.0, 40.0))], zero), "inner at its end: the outer one");
        assert_eq!(at(&inner(0.0), 200.0, (0.0, -40.0)), (vec![], (0.0, -40.0)), "the outer is already at the top");
        assert_eq!(at(&inner(0.0), 400.0, (0.0, 40.0)), (vec![], (0.0, 40.0)), "outside every scroller");
        // Each axis goes to who can move along it.
        assert_eq!(at(&inner(100.0), 60.0, (10.0, 5.0)), (vec![(NodeId(2), (10.0, 100.0)), (NodeId(1), (0.0, 5.0))], zero));
        // `overflow: hidden` is for scripts only.
        assert_eq!(wheel_targets(&two(false), 10.0, 60.0, (0.0, 40.0), &Scrolled::NOT).0, vec![(NodeId(1), (0.0, 40.0))]);
    }

    #[test]
    fn positions_scripts_ask_for_wait_for_their_layout() {
        let mut s = Scrolling::default();
        let (tab, node) = (TabId(1), NodeId(1));
        s.ask(tab, 7, PointerAsk::ScrollElement { node, x: 0.0, y: 1e8, revision: 5, smooth: false });
        s.limit(tab, 7, 4, &two(true));
        assert_eq!(s.positions(tab, 7)[&node], (0.0, 1e8), "that layout is of an older document");
        assert!(s.take_changed().is_empty());
        s.limit(tab, 7, 5, &two(true));
        assert_eq!(s.positions(tab, 7)[&node], (0.0, 300.0));
        assert_eq!(s.take_changed(), [(tab, node, (0.0, 300.0))]);
        assert!(s.positions(tab, 8).is_empty(), "another page's elements are others");
    }
}
