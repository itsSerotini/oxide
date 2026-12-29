//! Finding text in pages (Ctrl+F): the bar, the search and the way to each hit.
//!
//! All of it happens in the browser, on the pages' display lists: a page and the frames in
//! it, whichever process those run in. Pages aren't told anything: nothing changes in their
//! documents, no event is fired, and what is selected stays as it is. (They do hear that they
//! were scrolled, as with the wheel.)
//!
//! Searching has a thread of its own ([`Searcher`]), so that a huge page never holds the
//! window up. Hits are known by text node ([`oxide_layout::texts`]), so they are still
//! marked in the right places when the page is laid out again; it is searched again only
//! once its document has changed.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use oxide_core::TabId;
use oxide_core::page::Page;
use oxide_gfx::{Quad, Rect};
use oxide_html::NodeId;
use oxide_layout::geometry::SpaceKind;
use oxide_layout::texts::{Found, MAX_HITS, Order, Point, Query};
use oxide_layout::{DisplayList, PaintItem};

use crate::icons::Icon;
use crate::shell::Shell;
use crate::text_field::{Options, text_field};
use crate::ui::{Align, Id, Ui, id};
use crate::webview::Hits;

/// A page that goes on changing is searched again this often at most.
const PACE: Duration = Duration::from_millis(250);

/// Which document a page was searched as, and roughly which layout of it.
type Key = (u64, u64, usize);

fn key(nav: u64, list: &DisplayList) -> Key {
    (nav, list.revision, list.items.len())
}

struct Job {
    /// The tab, and the page in it.
    root: TabId,
    view: TabId,
    key: Key,
    list: Arc<DisplayList>,
    page: Arc<Page>,
    query: Arc<Query>,
    /// The search it is for, and the newest one.
    search: u64,
    newest: Arc<AtomicU64>,
}

struct Done {
    root: TabId,
    view: TabId,
    key: Key,
    search: u64,
    found: Option<(Found, Order)>,
}

impl Job {
    fn run(self) -> Done {
        let stop = || self.newest.load(Ordering::Relaxed) != self.search;
        let search = || {
            let order = Order::new(&self.page.document);
            oxide_layout::texts::find(&self.list, &order, &self.query, &stop).map(|f| (f, order))
        };
        // (What a page is like is up to the page.)
        let found = std::panic::catch_unwind(std::panic::AssertUnwindSafe(search)).unwrap_or_default();
        Done { root: self.root, view: self.view, key: self.key, search: self.search, found }
    }
}

/// The thread that looks through pages.
pub struct Searcher {
    jobs: std::sync::mpsc::Sender<Job>,
    done: std::sync::mpsc::Receiver<Done>,
}

impl Searcher {
    pub fn spawn(wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        let (jobs, todo) = std::sync::mpsc::channel::<Job>();
        let (tell, done) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("oxide-find".into())
            .spawn(move || {
                while let Ok(job) = todo.recv() {
                    if tell.send(job.run()).is_err() {
                        return;
                    }
                    wake();
                }
            })
            .expect("spawning the search thread");
        Self { jobs, done }
    }
}

/// What was found in one page (a tab's, or a frame's).
struct View {
    key: Key,
    found: Found,
    order: Order,
}

/// The hits of one page that come together: between them can be those of a frame in it.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Stretch {
    view: TabId,
    from: u32,
    to: u32,
}

/// The bar of one tab.
#[derive(Default)]
struct Bar {
    text: String,
    case: bool,
    query: Option<Arc<Query>>,
    search: u64,
    newest: Arc<AtomicU64>,
    views: HashMap<TabId, View>,
    /// Pages that are being searched, and when each was last.
    pending: HashSet<TabId>,
    last: HashMap<TabId, Instant>,
    /// Something was searched again since the hits were put in order.
    fresh: bool,
    /// All hits in order.
    all: Vec<Stretch>,
    /// The one the user is at, and where that is: the next search goes on from there.
    current: Option<(TabId, u32)>,
    at: Option<(TabId, u64, Point)>,
    /// It is to be brought into view.
    reveal: bool,
    /// Steps the user has taken since the search began, which has no hits yet.
    steps: i32,
}

/// What the user looks for, tab by tab.
#[derive(Default)]
pub struct Find {
    bars: HashMap<TabId, Bar>,
    /// `None` in tests: they are searched at once.
    pub searcher: Option<Searcher>,
    /// What was looked for last.
    last: String,
    /// The bar to get the keyboard with the next frame.
    focus: Option<TabId>,
}

impl Bar {
    fn begin(&mut self, text: String, case: bool) {
        if (&self.text, self.case) == (&text, case) && self.query.is_some() {
            return;
        }
        self.query = Query::new(&text, case).map(Arc::new);
        (self.text, self.case) = (text, case);
        self.search += 1;
        self.newest.store(self.search, Ordering::Relaxed);
        self.views.clear();
        self.pending.clear();
        self.last.clear();
        self.all.clear();
        (self.current, self.reveal, self.steps) = (None, true, 0);
    }

    fn count(&self) -> usize {
        self.all.iter().map(|s| (s.to - s.from) as usize).sum()
    }

    /// Whether there are more hits than are counted.
    fn more(&self) -> bool {
        self.views.values().any(|v| v.found.more) || self.views.values().map(|v| v.found.len()).sum::<usize>() > self.count()
    }

    /// Which one of all hits one is.
    fn number(&self, (view, hit): (TabId, u32)) -> Option<usize> {
        let mut before = 0;
        for s in &self.all {
            if s.view == view && (s.from..s.to).contains(&hit) {
                return Some(before + (hit - s.from) as usize);
            }
            before += (s.to - s.from) as usize;
        }
        None
    }

    fn nth(&self, mut n: usize) -> Option<(TabId, u32)> {
        for s in &self.all {
            let len = (s.to - s.from) as usize;
            if n < len {
                return Some((s.view, s.from + n as u32));
            }
            n -= len;
        }
        None
    }

    fn go_to(&mut self, hit: Option<(TabId, u32)>) {
        self.current = hit;
        if let Some((view, n)) = hit
            && let Some(v) = self.views.get(&view)
            && let Some(p) = v.found.hit(n as usize).first()
        {
            self.at = Some((view, v.key.0, Point { node: p.node, at: p.from }));
        }
    }

    fn step(&mut self, by: i32) {
        let n = self.count();
        let Some(now) = self.current.and_then(|c| self.number(c)) else {
            self.steps = self.steps.saturating_add(by);
            return;
        };
        let to = (now as i64 + i64::from(by)).rem_euclid(n.max(1) as i64);
        self.go_to(self.nth(to as usize));
        self.reveal = true;
    }

    /// Puts the hits of `view` and of the frames in it in order.
    fn arrange(&mut self, view: TabId, inside: &HashMap<TabId, Vec<(NodeId, TabId)>>, left: &mut u32) {
        let Some(v) = self.views.get(&view) else { return };
        let len = v.found.len() as u32;
        let mut frames: Vec<(u32, TabId)> = inside.get(&view).into_iter().flatten().map(|&(n, f)| (v.order.of(n), f)).collect();
        frames.sort_unstable();
        // (Hits are in the order of the document, too.)
        let before = |place: u32| {
            let (mut lo, mut hi) = (0, len);
            while lo < hi {
                let mid = (lo + hi) / 2;
                let first = v.found.hit(mid as usize).first();
                if first.is_some_and(|p| v.order.of(p.node) < place) { lo = mid + 1 } else { hi = mid }
            }
            lo
        };
        let places: Vec<(u32, TabId)> = frames.into_iter().map(|(place, f)| (before(place), f)).collect();
        let mut from = 0;
        for (to, frame) in places {
            self.add(Stretch { view, from, to }, left);
            from = to;
            self.arrange(frame, inside, left);
        }
        self.add(Stretch { view, from, to: len }, left);
    }

    fn add(&mut self, mut s: Stretch, left: &mut u32) {
        s.to = s.to.min(s.from + *left);
        *left -= s.to - s.from;
        if s.to > s.from {
            self.all.push(s);
        }
    }

    /// The first hit at or after the place the user is at, or else after `seen`.
    fn first_from_view(&self, seen: impl Fn(&View) -> Option<u32>, root: TabId) -> Option<(TabId, u32)> {
        let here = self.at.and_then(|(view, nav, p)| {
            // In another document that place means nothing.
            let v = self.views.get(&view).filter(|v| v.key.0 == nav)?;
            let place = |n: u32| v.found.hit(n as usize).first().map(|h| Point { node: h.node, at: h.from });
            let (mut lo, mut hi) = (0, v.found.len() as u32);
            while lo < hi {
                let mid = (lo + hi) / 2;
                if place(mid).is_some_and(|h| v.order.cmp(h, p).is_lt()) { lo = mid + 1 } else { hi = mid }
            }
            // Past the last one of its page: the first that comes after that.
            let (n, past) = if lo < v.found.len() as u32 { (lo, false) } else { (lo.checked_sub(1)?, true) };
            let i = self.number((view, n))? + usize::from(past);
            self.nth(i)
        });
        let first = || self.views.get(&root).and_then(seen).map(|n| (root, n)).filter(|h| self.number(*h).is_some());
        here.or_else(first).or_else(|| self.nth(0))
    }
}

impl Find {
    /// What to mark in a page.
    pub fn hits(&self, view: TabId, nav: u64) -> Option<Hits<'_>> {
        let (bar, v) = self.bars.values().find_map(|b| Some((b, b.views.get(&view).filter(|v| v.key.0 == nav)?)))?;
        let current = bar.current.filter(|c| c.0 == view).map(|c| c.1);
        Some(Hits { found: &v.found, current })
    }

    /// Whether a tab has its bar open.
    pub fn is_open(&self, tab: TabId) -> bool {
        self.bars.contains_key(&tab)
    }

    /// Takes what was found, also for tabs that are out of sight. Returns whether anything was.
    pub fn hear(&mut self) -> bool {
        let done: Vec<Done> = self.searcher.iter().flat_map(|s| s.done.try_iter()).collect();
        let any = !done.is_empty();
        done.into_iter().for_each(|d| self.take(d));
        any
    }

    /// Whether what is typed is for the bar, though it doesn't show yet.
    pub fn takes_keys(&self) -> bool {
        self.focus.is_some()
    }

    /// Opens the bar of a tab, or goes back to it. `with`: what is selected.
    pub fn open(&mut self, tab: TabId, with: Option<String>, case: bool) {
        let last = self.last.clone();
        let bar = self.bars.entry(tab).or_insert_with(|| {
            let mut b = Bar::default();
            b.begin(last, case);
            b
        });
        if let Some(text) = with {
            bar.begin(text, case);
        }
        self.focus = Some(tab);
    }

    pub fn close(&mut self, tab: TabId) {
        if let Some(b) = self.bars.remove(&tab) {
            b.newest.store(u64::MAX, Ordering::Relaxed);
        }
        self.focus.take_if(|t| *t == tab);
    }

    /// Goes to the next hit (1) or the one before (-1).
    pub fn step(&mut self, tab: TabId, by: i32, case: bool) {
        if !self.is_open(tab) {
            self.open(tab, None, case);
            // (With nothing to look for yet, the user is about to say what.)
            if !self.last.is_empty() {
                self.focus = None;
            }
        }
        if let Some(b) = self.bars.get_mut(&tab) {
            b.step(by);
        }
    }

    pub fn retain(&mut self, live: impl Fn(TabId) -> bool) {
        self.bars.retain(|t, b| {
            let live = live(*t);
            if !live {
                b.newest.store(u64::MAX, Ordering::Relaxed);
            }
            live
        });
        self.focus.take_if(|t| !live(*t));
    }

    fn take(&mut self, d: Done) {
        let Some(bar) = self.bars.get_mut(&d.root).filter(|b| b.search == d.search) else { return };
        bar.pending.remove(&d.view);
        bar.last.insert(d.view, Instant::now());
        let (found, order) = d.found.unwrap_or_default();
        bar.views.insert(d.view, View { key: d.key, found, order });
        bar.fresh = true;
    }

    /// The number of hits of a tab, which one the user is at, and whether there are more.
    pub fn tally(&self, tab: TabId) -> Option<(usize, usize, bool)> {
        let b = self.bars.get(&tab)?;
        Some((b.current.and_then(|c| b.number(c)).map_or(0, |n| n + 1), b.count(), b.more()))
    }
}

/// The boxes of the frames in a page, before any scrolling, with the space each is in.
fn frames_in(list: &DisplayList, wanted: impl Fn(NodeId) -> bool) -> Vec<(NodeId, Rect, Option<usize>)> {
    let mut out = Vec::new();
    walk(list, |item, space| {
        if let PaintItem::Image { rect, node, .. } = item
            && wanted(*node)
        {
            out.push((*node, Rect::new(rect.x, rect.y, rect.w, rect.h), space));
        }
        false
    });
    out
}

/// Goes through what a page shows, with the space each thing is in, until `f` has enough.
fn walk(list: &DisplayList, mut f: impl FnMut(&PaintItem, Option<usize>) -> bool) {
    let mut spaces: Vec<usize> = Vec::new();
    for item in &list.items {
        match item {
            PaintItem::PushSpace { space, .. } => spaces.push(*space),
            PaintItem::PopSpace => drop(spaces.pop()),
            _ if f(item, spaces.last().copied()) => return,
            _ => {}
        }
    }
}

/// Searches what has to be searched, and takes what was found.
fn update(ui: &mut Ui, shell: &mut Shell, root: TabId) {
    shell.find.hear();
    let case = shell.settings.bool("find.case");
    let Some(bar) = shell.find.bars.get_mut(&root) else { return };
    if bar.case != case {
        let text = std::mem::take(&mut bar.text);
        bar.begin(text, case);
    }
    // The pages of the tab that are to be seen somewhere in it, and where their frames are.
    let mut views: Vec<(TabId, u64, Arc<Page>, Arc<DisplayList>)> = Vec::new();
    let mut inside: HashMap<TabId, Vec<(NodeId, TabId)>> = HashMap::new();
    if bar.query.is_some() {
        let mut todo: Vec<(TabId, Option<(f32, f32)>)> = vec![(root, None)];
        while let Some((id, size)) = todo.pop() {
            let Some((nav, page)) = shell.page_of(id) else { continue };
            // (A frame that is out of view has not been laid out for painting.)
            if let Some((w, h)) = size
                && !shell.views.contains_key(&id)
            {
                crate::webview::register_fonts(ui.text, &page);
                crate::webview::layout_for(&mut shell.layouts, shell.layout_worker.as_mut(), id, nav, &page, w, h, ui.text, ui.clock);
            }
            // (What was laid out is the document's text, not what came since.)
            let Some((page, list)) = shell.layouts.get(&id).and_then(|l| l.of(nav)) else { continue };
            let children: HashMap<NodeId, TabId> =
                shell.frames.all().filter(|f| f.parent == id && f.parent_nav == nav).map(|f| (f.node, f.id)).collect();
            if !children.is_empty() {
                for (node, rect, _) in frames_in(&list, |n| children.contains_key(&n)) {
                    inside.entry(id).or_default().push((node, children[&node]));
                    todo.push((children[&node], Some((rect.w, rect.h))));
                }
            }
            views.push((id, nav, page, list));
        }
    }
    let Find { bars, searcher, .. } = &mut shell.find;
    let Some(bar) = bars.get_mut(&root) else { return };
    let mut changed = false;
    let last = &mut bar.last;
    bar.views.retain(|v, of| {
        // (What was found in the page before says nothing of this one, which is searched at once.)
        let there = views.iter().any(|w| (w.0, w.1) == (*v, of.key.0));
        if !there {
            last.remove(v);
        }
        changed |= !there;
        there
    });
    bar.last.retain(|v, _| views.iter().any(|w| w.0 == *v));
    let mut now = Vec::new();
    if let Some(query) = &bar.query {
        for (view, nav, page, list) in &views {
            let key = key(*nav, list);
            if bar.pending.contains(view) || bar.views.get(view).is_some_and(|v| v.key == key) {
                continue;
            }
            if let Some(wait) = bar.last.get(view).and_then(|t| PACE.checked_sub(t.elapsed())).filter(|_| searcher.is_some()) {
                ui.animate_at(Some(ui.clock + wait.as_secs_f64().max(0.01)));
                continue;
            }
            let job = Job {
                root,
                view: *view,
                key,
                list: list.clone(),
                page: page.clone(),
                query: query.clone(),
                search: bar.search,
                newest: bar.newest.clone(),
            };
            bar.pending.insert(*view);
            match searcher {
                Some(s) => drop(s.jobs.send(job)),
                None => now.push(job.run()),
            }
        }
    }
    now.into_iter().for_each(|d| shell.find.take(d));
    let Some(bar) = shell.find.bars.get_mut(&root) else { return };
    let mut before = std::mem::take(&mut bar.all);
    let mut left = MAX_HITS as u32;
    bar.arrange(root, &inside, &mut left);
    // (As many as before can still be others.)
    changed |= std::mem::take(&mut bar.fresh) || before != bar.all;
    before.clear();
    let lost = bar.current.is_none_or(|c| bar.number(c).is_none());
    // (Until all are searched the first hit may still come.)
    if (changed || lost) && !bar.all.is_empty() && (bar.current.is_some() || bar.pending.is_empty()) {
        let top = shell.page_scroll.get(&root).copied().unwrap_or(0.0);
        let list = views.iter().find(|v| v.0 == root).map(|v| &v.3);
        let seen = |v: &View| {
            let mut first: Option<(f32, u32)> = None;
            for item in &list?.items {
                if let PaintItem::Text { y, .. } = item
                    && *y >= top
                    && first.is_none_or(|f| *y < f.0)
                    && let Some((n, _)) = v.found.within(item).next()
                {
                    first = Some((*y, n));
                }
            }
            first.map(|f| f.1)
        };
        let bar = shell.find.bars.get(&root).expect("it was there");
        let to = bar.first_from_view(seen, root);
        let bar = shell.find.bars.get_mut(&root).expect("it was there");
        // (The page is painted already.)
        ui.wants_redraw |= bar.current != to;
        bar.go_to(to);
        let steps = std::mem::take(&mut bar.steps);
        if steps != 0 {
            // The first step brought the user here.
            bar.step(if steps > 0 { steps - 1 } else { steps });
        }
    }
    let bar = shell.find.bars.get_mut(&root).expect("it was there");
    if bar.reveal
        && let Some((view, hit)) = bar.current
    {
        bar.reveal = false;
        let part = bar.views.get(&view).and_then(|v| v.found.hit(hit as usize).first().copied());
        if let Some(p) = part {
            reveal(shell, root, view, p.node, p.from);
            ui.wants_redraw = true;
        }
    }
}

/// Scrolls so that the character of a text node can be seen, in a frame or not.
fn reveal(shell: &mut Shell, root: TabId, mut view: TabId, node: NodeId, at: u32) {
    let Some(list) = shell.layouts.get(&view).map(|l| l.list.clone()) else { return };
    let mut place = None;
    walk(&list, |item, space| {
        if let PaintItem::Text { x, y, width, text, font, source: Some(source), .. } = item
            && source.node == node
        {
            let len = text.chars().count();
            let from = source.shown(at as usize, len);
            if from < len {
                // (About there: letters aren't all as wide.)
                let x = x + width * from as f32 / len as f32;
                place = Some((Rect::new(x, *y, font.size, font.line_height), space));
                return true;
            }
        }
        false
    });
    let Some((mut rect, mut space)) = place else { return };
    let zoom = shell.zoom_of(root);
    let mut list = list;
    for _ in 0..=oxide_core::frames::MAX_DEPTH {
        let around = shell.frames.get(view).map(|f| (f.parent, f.node));
        let outer = around.and_then(|(parent, node)| {
            let list = shell.layouts.get(&parent)?.list.clone();
            let (_, r, space) = frames_in(&list, |n| n == node).pop()?;
            Some((parent, list, r, space))
        });
        let size = match &outer {
            Some((_, _, r, _)) => (r.w, r.h),
            None => match shell.views.get(&view) {
                Some((r, _)) => (r.w, r.h),
                None => return,
            },
        };
        // The bar covers something at the top.
        let margin = if outer.is_none() { 64.0 / zoom } else { 0.0 };
        let seen = bring_into_view(shell, view, &list, (rect, space), size, margin);
        let Some((parent, parent_list, r, s)) = outer else { return };
        rect = seen.translate(r.x, r.y);
        (view, list, space) = (parent, parent_list, s);
    }
}

/// Scrolls a page, and what scrolls in it, until `rect` (in `space`, as laid out) is in view.
/// Only what the user could scroll as well: a page that sees anything else move would know
/// that it is being searched, and for what.
/// Returns where in the page's viewport it is then.
fn bring_into_view(
    shell: &mut Shell,
    view: TabId,
    list: &DisplayList,
    (mut r, space): (Rect, Option<usize>),
    size: (f32, f32),
    margin: f32,
) -> Rect {
    let Some((nav, _)) = shell.page_of(view) else { return r };
    // Where to scroll to, to have [a, b] in [from, to]: nowhere if it is.
    let axis = |a: f32, b: f32, from: f32, to: f32, now: f32| {
        if a - now >= from && b - now <= to { now } else { (a + b) * 0.5 - (from + to) * 0.5 }
    };
    let positions = shell.scrolling.positions(view, nav);
    let g = &list.geometry;
    for i in g.around(space) {
        let s = &g.spaces[i];
        match s.kind {
            SpaceKind::Fixed => return r,
            SpaceKind::Scroll { user } => {
                let Some(node) = s.scroller() else { continue };
                let at = positions.get(&node).copied().unwrap_or_default();
                let scale = (s.scale.0.abs().max(0.001), s.scale.1.abs().max(0.001));
                let c = s.clip;
                let mut to = (
                    (axis(r.x, r.right(), c.x, c.right(), at.0 * scale.0) / scale.0).clamp(0.0, s.max.0.max(0.0)),
                    (axis(r.y, r.bottom(), c.y, c.bottom(), at.1 * scale.1) / scale.1).clamp(0.0, s.max.1.max(0.0)),
                );
                to = (if user.0 { to.0 } else { at.0 }, if user.1 { to.1 } else { at.1 });
                if to != at {
                    shell.scrolling.put(view, nav, node, to);
                }
                r = r.translate(-to.0 * scale.0, -to.1 * scale.1);
            }
            SpaceKind::Turned { to } => r = crate::ui::mapped(&to, r),
            _ => {}
        }
    }
    let now = |m: &HashMap<TabId, f32>| m.get(&view).copied().unwrap_or(0.0);
    let at = (now(&shell.page_scroll_x), now(&shell.page_scroll));
    let max = ((list.width - size.0).max(0.0), (list.height - size.1).max(0.0));
    let to = (axis(r.x, r.right(), 0.0, size.0, at.0).clamp(0.0, max.0), axis(r.y, r.bottom(), margin, size.1, at.1).clamp(0.0, max.1));
    let to = (if g.locked_x { at.0 } else { to.0 }, if g.locked { at.1 } else { to.1 });
    if to != at {
        shell.scroll_glides.remove(&view);
        shell.page_scroll_x.insert(view, to.0);
        shell.page_scroll.insert(view, to.1);
        shell.scroll_jumps.insert(view);
        shell.coming_back.remove(&view);
    }
    r.translate(-to.0, -to.1)
}

fn field(tab: TabId) -> Id {
    id(("find.field", tab))
}

/// Draws the bars of the tabs in front, over their pages.
pub fn draw(ui: &mut Ui, shell: &mut Shell) {
    for (tab, pane) in shell.panes.clone() {
        if shell.find.is_open(tab) {
            update(ui, shell, tab);
            bar(ui, shell, tab, pane);
        }
    }
    // (Its tab may have gone out of sight.)
    shell.find.focus = None;
}

fn bar(ui: &mut Ui, shell: &mut Shell, tab: TabId, pane: Rect) {
    use crate::commands::Command;
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let (pad, h) = (tk.space.s2, tk.space.s8);
    let w = 400.0f32.min(pane.w - 2.0 * pad);
    if w < 160.0 {
        return;
    }
    let r = Rect::new((pane.right() - w - tk.space.s4).max(pane.x + pad), pane.y + pad, w, h + 2.0 * pad);
    ui.quad(Quad::shadow(r.translate(0.0, 2.0), tk.radius.md, 12.0, p.shadow));
    ui.panel(r, p.bg_elevated, tk.radius.md, p.border_strong);
    ui.block(id(("find.bar", tab)), r);
    shell.over.push(r);

    let button = |n: usize| Rect::new(r.right() - pad - (n + 1) as f32 * h, r.y + pad, h, h);
    let (number, count, more) = shell.find.tally(tab).unwrap_or_default();
    let empty = shell.find.bars.get(&tab).is_none_or(|b| b.query.is_none());
    let searching = shell.find.bars.get(&tab).is_some_and(|b| !b.pending.is_empty());
    let says = match count {
        _ if empty => String::new(),
        0 if searching => "…".into(),
        0 => "Not found".into(),
        n => format!("{number} of {n}{}", if more { "+" } else { "" }),
    };
    let style = tk.type_.meta;
    let says_w = ui.measure(&style, &says).width.ceil();
    let line = Rect::new(r.x + pad, r.y + pad, button(3).x - r.x - 2.0 * pad, h);
    let key = field(tab);
    // Buttons leave the keyboard where it was: in the field.
    if ui.state.focus == Some(key) && ui.input.pressed && ui.input.mouse.is_some_and(|m| r.contains(m)) {
        ui.keeps_focus = true;
    }
    let takes = shell.find.focus == Some(tab);
    if takes {
        ui.state.fields.remove(&key);
        (ui.state.focus, ui.state.focus_visible) = (Some(key), true);
    }
    let text = shell.find.bars.get(&tab).map(|b| b.text.clone()).unwrap_or_default();
    let field_r = Rect::new(line.x, line.y, line.w - if says_w > 0.0 { says_w + pad } else { 0.0 }, line.h);
    let out = text_field(ui, key, field_r, &text, Options { hint: "Find in page", ..Default::default() });
    if takes {
        ui.state.focus_visible = false;
    }
    let color = if count == 0 && !empty && !searching { p.danger } else { p.text_secondary };
    ui.label(&style, &says, Rect::new(field_r.right() + pad, line.y, says_w, line.h), color, Align::End, None);
    let case = shell.settings.bool("find.case");
    if let Some(text) = out.changed {
        shell.find.last.clone_from(&text);
        if let Some(b) = shell.find.bars.get_mut(&tab) {
            b.begin(text, case);
        }
        ui.wants_redraw = true;
    }
    let mut steps = match (out.entered, ui.input.shift) {
        (true, true) => -1,
        (true, false) => 1,
        _ => 0,
    };

    // Capitals matter.
    let c = button(3);
    let resp = ui.interact(id(("find.case", tab)), c, true);
    let fill = if case { p.accent.fade(0.25) } else { ui.theme.interactive_fill(p.bg_elevated, resp.hover_t, resp.press_t) };
    ui.fill(c.inset(2.0), fill, tk.radius.sm);
    ui.label(&tk.type_.badge, "Aa", c, if case { p.text_primary } else { p.text_secondary }, Align::Center, None);
    if resp.focused {
        ui.focus_ring(c.inset(2.0), tk.radius.sm);
    }
    if resp.hovered {
        shell.tip = Some(("Match capitals and accents".into(), None, c));
    }
    if resp.clicked {
        shell.settings.set("find.case", if case { "0" } else { "1" });
    }
    let some = count > 0;
    let around = [(2, Icon::ChevronUp, "Previous", Command::FindPrev, -1), (1, Icon::ChevronDown, "Next", Command::FindNext, 1)];
    for (n, icon, says, cmd, by) in around {
        let r = button(n);
        let resp = ui.icon_button(id(("find.step", tab, by)), icon, r, p.bg_elevated, some);
        if resp.hovered {
            shell.tip = Some((says.into(), Some(cmd), r));
        }
        if resp.clicked {
            steps += by;
        }
    }
    let close = ui.icon_button(id(("find.close", tab)), Icon::X, button(0), p.bg_elevated, true);
    if steps != 0
        && let Some(b) = shell.find.bars.get_mut(&tab)
    {
        b.step(steps);
        ui.wants_redraw = true;
    }
    if out.cancelled || close.clicked {
        // The keyboard is the page's again.
        (ui.state.focus, ui.state.focus_visible) = (None, false);
        shell.find.close(tab);
        ui.wants_redraw = true;
    }
}
