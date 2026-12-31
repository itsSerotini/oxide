//! What scripts can ask about where elements are, and their scroll positions.
//!
//! Answers come from the browser's last layout, or from one a script forced since (see
//! [`crate::measure`]). Both are of the unscrolled page: scroll positions, `position:
//! fixed` and `sticky` are applied here, with the same code the browser paints with.

use std::cell::{OnceCell, Ref, RefCell};
use std::collections::HashMap;
use std::sync::Arc;

use oxide_html::NodeId;
use oxide_layout::Rect;
use oxide_layout::geometry::{ElementBox, Geometry, Metrics, Placed, Scrolled, SpaceKind};

use crate::HostRequest;
use crate::engine::{Call, Native, Result, Value};
use crate::natives::{State, id_arg, ids, valid, with};

/// Scroll positions a page asks for are cut off here ("as far as it goes").
const FAR: f32 = 1e8;

/// A layout, and what is worked out from it when a script asks.
#[derive(Default)]
pub(crate) struct Laid {
    pub geometry: Arc<Geometry>,
    /// The page's size (zero: there was no layout yet).
    pub page: (f32, f32),
    /// How many nodes the document had: later ones aren't in it.
    pub nodes: usize,
    boxes: OnceCell<HashMap<NodeId, ElementBox>>,
    metrics: OnceCell<HashMap<NodeId, Metrics>>,
    /// The space each scroll container makes.
    scrollers: OnceCell<HashMap<NodeId, usize>>,
    /// Where the spaces are, for the scroll positions numbered by the first field.
    placed: RefCell<Option<(u64, Vec<Placed>)>>,
}

impl Laid {
    pub fn new(geometry: Arc<Geometry>, page: (f32, f32), nodes: usize) -> Self {
        Self { geometry, page, nodes, ..Default::default() }
    }

    pub fn element(&self, id: NodeId) -> Option<ElementBox> {
        self.boxes.get_or_init(|| self.geometry.element_boxes()).get(&id).copied()
    }

    /// The tracks of a grid.
    pub fn tracks(&self, id: NodeId) -> Option<Arc<oxide_css::grid::Tracks>> {
        self.geometry.grids.iter().find(|(n, _)| *n == id).map(|(_, t)| t.clone())
    }

    fn metrics(&self, id: NodeId) -> Option<Metrics> {
        self.metrics.get_or_init(|| self.geometry.metrics.iter().copied().collect()).get(&id).copied()
    }

    /// The space `id` makes as a scroll container.
    fn scroller(&self, id: NodeId) -> Option<usize> {
        let find = || self.geometry.spaces.iter().enumerate().filter_map(|(i, s)| Some((s.scroller()?, i))).collect();
        self.scrollers.get_or_init(find).get(&id).copied()
    }
}

/// An element's scroll position, and the document revision it was set in.
#[derive(Clone, Copy)]
pub(crate) struct ElementScroll {
    pub at: (f32, f32),
    pub revision: u64,
}

impl State {
    /// The newest layout of either side.
    pub fn laid_now(&self) -> &Laid {
        self.measuring.forced().unwrap_or(&self.laid)
    }

    /// `id`'s box in the newest layout, on the unscrolled page.
    pub fn box_now(&self, id: NodeId) -> Option<Rect> {
        self.laid_now().element(id).map(|b| b.rect)
    }

    /// The revision that has the document as it is now.
    pub fn revision_now(&self) -> u64 {
        self.doc.revision + u64::from(self.dirty)
    }

    /// Scroll positions (or the viewport) changed.
    pub fn moved(&mut self) {
        self.scroll_epoch += 1;
    }

    fn placed<'a>(&self, laid: &'a Laid) -> Ref<'a, Vec<Placed>> {
        if laid.placed.borrow().as_ref().is_none_or(|(e, _)| *e != self.scroll_epoch) {
            let of = |n| self.element_scroll.get(&n).map_or((0.0, 0.0), |s| s.at);
            let s = Scrolled { page: self.scroll, viewport: self.viewport, of: &of };
            *laid.placed.borrow_mut() = Some((self.scroll_epoch, laid.geometry.place(&s)));
        }
        Ref::map(laid.placed.borrow(), |p| &p.as_ref().expect("just placed").1)
    }

    /// `b` where it is in the viewport.
    fn in_viewport(&self, laid: &Laid, b: &ElementBox) -> Rect {
        let at = b.space.map_or(Placed::UNMOVED, |s| self.placed(laid)[s as usize]);
        at.bounds(b.rect).translate(-self.scroll.0, -self.scroll.1)
    }

    /// Edges `[left, top, right, bottom]` in the viewport of the part of `id` that the
    /// scroll containers and clips between it and `root` show (`None`: all of them), and
    /// `near` px around what the former show.
    fn seen_part(&self, laid: &Laid, b: &ElementBox, root: Option<NodeId>, near: f32) -> Option<[f32; 4]> {
        let mut e = [b.rect.x, b.rect.y, b.rect.right(), b.rect.bottom()];
        let placed = self.placed(laid);
        let (mut cuts, mut seen) = (true, true);
        // From the inside out: `e` is among the places in each space, then around it.
        for i in laid.geometry.around(b.space.map(|s| s as usize)) {
            let sp = &laid.geometry.spaces[i];
            cuts &= root.is_none() || sp.node != root || matches!(sp.kind, SpaceKind::Turned { .. });
            if let SpaceKind::Turned { to } = &sp.kind {
                e = to.bounds(e);
                continue;
            }
            let around = sp.parent.map_or((0.0, 0.0), |p| placed[p].shift);
            let (dx, dy) = (placed[i].shift.0 - around.0, placed[i].shift.1 - around.1);
            e = [e[0] + dx, e[1] + dy, e[2] + dx, e[3] + dy];
            if sp.clips() && cuts {
                let mut c = sp.clip;
                if near > 0.0 && matches!(sp.kind, SpaceKind::Scroll { .. }) {
                    c = Rect::new(c.x - near, c.y - near, c.w + 2.0 * near, c.h + 2.0 * near);
                }
                e = [e[0].max(c.x), e[1].max(c.y), e[2].min(c.right()), e[3].min(c.bottom())];
                seen &= e[0] <= e[2] && e[1] <= e[3];
            }
        }
        seen.then(|| [e[0] - self.scroll.0, e[1] - self.scroll.1, e[2] - self.scroll.0, e[3] - self.scroll.1])
    }

    /// How far `id` can scroll, if it is a scroll container.
    fn scroll_limit(&self, id: NodeId) -> Option<(f32, f32)> {
        let laid = self.laid_now();
        laid.scroller(id).map(|i| laid.geometry.spaces[i].max)
    }

    /// `id`'s scroll position.
    pub fn scroll_of(&self, id: NodeId) -> (f32, f32) {
        let at = self.element_scroll.get(&id).map_or((0.0, 0.0), |s| s.at);
        match self.scroll_limit(id) {
            Some(max) => (at.0.min(max.0), at.1.min(max.1)),
            None if id.index() >= self.laid_now().nodes => at,
            None => (0.0, 0.0),
        }
    }

    /// A script scrolls `id`. Returns whether that moved it.
    /// (Smoothly: it moves as the browser says.)
    pub fn scroll_element(&mut self, id: NodeId, x: f32, y: f32, smooth: bool) -> bool {
        self.bring_up_to_date(id, true);
        let old = self.scroll_of(id);
        let mut at = (x.clamp(0.0, FAR), y.clamp(0.0, FAR));
        // What a script's own layout calls the end may be a line off: the browser gets
        // to hear that it should be the end.
        let mut ask = at;
        match self.scroll_limit(id) {
            Some(max) => {
                at = (at.0.min(max.0), at.1.min(max.1));
                if self.measuring.forced().is_none() {
                    ask = at;
                }
            }
            // Not a scroll container, or not laid out yet.
            None if id.index() < self.laid_now().nodes => return false,
            None => {}
        }
        let on_its_way = self.gliding.remove(&id);
        if at == old && !on_its_way {
            return false;
        }
        let revision = self.revision_now();
        self.requests.retain(|r| !matches!(r, HostRequest::ScrollElement { node, .. } if *node == id));
        self.requests.push(HostRequest::ScrollElement { node: id, x: ask.0, y: ask.1, revision, smooth });
        if smooth {
            self.gliding.insert(id);
            return false;
        }
        self.element_scroll.insert(id, ElementScroll { at, revision });
        self.moved();
        at != old
    }

    /// The page can only scroll so far.
    fn page_limit(&self) -> (f32, f32) {
        let (w, h) = self.laid_now().page;
        ((w - self.viewport.0).max(0.0), (h - self.viewport.1).max(0.0))
    }

    /// A script scrolls the page. Returns whether that moved it.
    pub fn scroll_page(&mut self, x: f32, y: f32, smooth: bool) -> bool {
        self.bring_up_to_date(oxide_html::Document::ROOT, true);
        let ask = (x.clamp(0.0, FAR), y.clamp(0.0, FAR));
        let mut at = ask;
        if self.laid_now().page != (0.0, 0.0) {
            let max = self.page_limit();
            at = (at.0.min(max.0), at.1.min(max.1));
        }
        self.requests.retain(|r| !matches!(r, HostRequest::Scroll { .. }));
        self.requests.push(HostRequest::Scroll { x: ask.0, y: ask.1, smooth });
        if smooth {
            return false;
        }
        self.moved();
        std::mem::replace(&mut self.scroll, at) != at
    }

    /// The browser's layout of `revision` came: positions set before it keep to its limits.
    /// Returns what that moved.
    pub fn limit_scrolls(&mut self, revision: u64) -> Vec<NodeId> {
        let laid = &self.laid;
        let mut moved = Vec::new();
        self.element_scroll.retain(|id, s| {
            if s.revision <= revision {
                let max = laid.scroller(*id).map_or((0.0, 0.0), |i| laid.geometry.spaces[i].max);
                let at = (s.at.0.min(max.0), s.at.1.min(max.1));
                if at != s.at {
                    moved.push(*id);
                }
                s.at = at;
            }
            s.at != (0.0, 0.0)
        });
        self.moved();
        moved.sort_unstable_by_key(|n| n.0);
        moved
    }

    /// Whether a script has made `id` impossible to hit since the last layout.
    fn hidden_since(&mut self, id: NodeId) -> bool {
        if !self.doc.is_connected(id) {
            return true;
        }
        if !self.measuring.anything_restyled() {
            return false;
        }
        let is = |st: &mut State, n, name: &str, v: &str| st.computed(n, "", name).as_deref() == Some(v);
        if is(self, id, "pointer-events", "none") || is(self, id, "visibility", "hidden") {
            return true;
        }
        let up: Vec<NodeId> = std::iter::successors(Some(id), |&n| self.doc.node(n).parent.or_else(|| self.doc.shadow_host(n))).collect();
        up.into_iter().any(|n| self.measuring.is_restyled(n) && is(self, n, "display", "none"))
    }

    /// The box of an element that is newer than the last layout, on a page that has used up
    /// its time for others: as large as its styles say, if they do. (Pages take one of 0 by 0
    /// for hidden by an ad blocker.)
    fn box_said(&mut self, id: NodeId) -> Option<Rect> {
        if id.index() < self.laid_now().nodes || !self.doc.is_connected(id) {
            return None;
        }
        let around = self.box_now(self.doc.node(id).parent?)?;
        let mut say = |name: &str| self.computed(id, "", name).unwrap_or_default();
        if matches!(&*say("display"), "" | "none" | "contents" | "inline") {
            return None;
        }
        let mut px = |name: &str| say(name).strip_suffix("px").and_then(|n| n.parse::<f32>().ok());
        let (mut w, mut h) = (px("width")?, px("height")?);
        let (left, top) = (px("left").unwrap_or(0.0), px("top").unwrap_or(0.0));
        let mut edges = |sides: [&str; 2]| -> f32 {
            sides.iter().map(|s| px(&format!("padding-{s}")).unwrap_or(0.0) + px(&format!("border-{s}-width")).unwrap_or(0.0)).sum()
        };
        let (across, down) = (edges(["left", "right"]), edges(["top", "bottom"]));
        if say("box-sizing") != "border-box" {
            (w, h) = (w + across, h + down);
        }
        Some(Rect::new(around.x + left, around.y + top, w, h))
    }
}

fn node(c: &Call, i: usize) -> Option<NodeId> {
    id_arg(c, i).filter(|&n| with(|st| valid(&st.doc, n)))
}

fn numbers<const N: usize>(v: [f32; N]) -> Value {
    Value::list(v.map(|v| Value::from(f64::from(v))))
}

fn rect_value(r: Option<Rect>) -> Value {
    r.map_or(Value::Null, |r| numbers([r.x, r.y, r.w, r.h]))
}

/// `rect(id)`: the element's border box `[x, y, w, h]` in the viewport, or `null` if it
/// has none.
fn rect(c: &mut Call) -> Result<Value> {
    let Some(id) = node(c, 0) else { return Ok(Value::Null) };
    Ok(rect_value(with(|st| {
        st.bring_up_to_date(id, false);
        let laid = st.laid_now();
        let known = laid.element(id).filter(|_| st.doc.is_connected(id)).map(|b| st.in_viewport(laid, &b));
        known.or_else(|| st.box_said(id).map(|r| r.translate(-st.scroll.0, -st.scroll.1)))
    })))
}

/// `pageRect(id)`: the same on the unscrolled page.
fn page_rect(c: &mut Call) -> Result<Value> {
    let Some(id) = node(c, 0) else { return Ok(Value::Null) };
    Ok(rect_value(with(|st| {
        st.bring_up_to_date(id, false);
        st.box_now(id).filter(|_| st.doc.is_connected(id)).or_else(|| st.box_said(id))
    })))
}

/// `finishedRect(id, root | -1, near)`: `[x, y, w, h]` from the browser's last layout, for
/// observers, then the edges of the part of it that shows inside `root` if any does.
fn finished_rect(c: &mut Call) -> Result<Value> {
    let near = c.number(2)?.filter(|n| n.is_finite()).unwrap_or(0.0) as f32;
    let (Some(id), root) = (node(c, 0), node(c, 1)) else { return Ok(Value::Null) };
    with(|st| {
        let Some(b) = st.laid.element(id).filter(|_| st.doc.is_connected(id)) else { return Ok(Value::Null) };
        let r = st.in_viewport(&st.laid, &b);
        let all = [r.x, r.y, r.w, r.h];
        Ok(match st.seen_part(&st.laid, &b, root, near) {
            Some(e) => numbers([all[0], all[1], all[2], all[3], e[0], e[1], e[2], e[3]]),
            None => numbers(all),
        })
    })
}

/// `metrics(id, content)`: `[border top, right, bottom, left, scroll width, scroll
/// height, positioned, fixed, zoom]`, or `null` if it has no box of its own. `content`: the
/// scroll size is wanted, which changes inside the element change.
fn metrics(c: &mut Call) -> Result<Value> {
    let content = c.truthy(1);
    let Some(id) = node(c, 0) else { return Ok(Value::Null) };
    with(|st| {
        st.bring_up_to_date(id, content);
        let laid = st.laid_now();
        let Some(b) = laid.element(id).filter(|b| b.own && st.doc.is_connected(id)) else { return Ok(Value::Null) };
        let m = laid.metrics(id).unwrap_or(Metrics { content: (b.rect.w, b.rect.h), ..Default::default() });
        let [t, r, bt, l] = m.border;
        Ok(numbers([
            t,
            r,
            bt,
            l,
            m.content.0,
            m.content.1,
            f32::from(m.positioned),
            f32::from(m.fixed),
            if m.zoom > 0.0 { m.zoom } else { 1.0 },
        ]))
    })
}

/// `hitTest(x, y)`: the elements at a point of the viewport, topmost first.
fn hit_test(c: &mut Call) -> Result<Value> {
    let (x, y) = (c.number(0)?.unwrap_or(0.0) as f32, c.number(1)?.unwrap_or(0.0) as f32);
    let found = with(|st| {
        st.bring_all_up_to_date();
        let of = |n| st.element_scroll.get(&n).map_or((0.0, 0.0), |s| s.at);
        let s = Scrolled { page: st.scroll, viewport: st.viewport, of: &of };
        let mut all = st.laid_now().geometry.all_at(x + st.scroll.0, y + st.scroll.1, &s);
        all.retain(|&n| valid(&st.doc, n) && !st.hidden_since(n));
        all
    });
    Ok(ids(found))
}

/// `scrollers(id)`: what scrolls an element, innermost first: elements, then the page (-1).
fn scrollers(c: &mut Call) -> Result<Value> {
    let Some(id) = node(c, 0) else { return Ok(Value::list([] as [Value; 0])) };
    Ok(Value::list(with(|st| {
        st.bring_up_to_date(id, false);
        let laid = st.laid_now();
        let Some(b) = laid.element(id) else { return Vec::new() };
        let mut out = Vec::new();
        for i in laid.geometry.around(b.space.map(|s| s as usize)) {
            let space = &laid.geometry.spaces[i];
            if space.kind == SpaceKind::Fixed {
                return out;
            }
            out.extend(space.scroller().map(|n| Value::from(n.0)));
        }
        out.push(Value::from(-1));
        out
    })))
}

/// `[scrollX, scrollY, pageWidth, pageHeight]`; with `true`, as of the document now.
fn scroll_state(c: &mut Call) -> Result<Value> {
    let fresh = c.truthy(0);
    Ok(numbers(with(|st| {
        if fresh {
            st.bring_up_to_date(oxide_html::Document::ROOT, true);
        }
        let page = st.laid_now().page;
        [st.scroll.0, st.scroll.1, page.0, page.1]
    })))
}

fn finite(c: &mut Call, i: usize) -> Result<f32> {
    let v = c.number(i)?.unwrap_or(0.0) as f32;
    Ok(if v.is_nan() { 0.0 } else { v.clamp(-FAR, FAR) })
}

/// Whether a script's scrolling is smooth: 1 yes, 2 no, 0 as the style of `id` says.
fn is_smooth(st: &mut State, how: f64, id: NodeId) -> bool {
    how == 1.0 || how != 2.0 && st.computed(id, "", "scroll-behavior").as_deref() == Some("smooth")
}

/// `scrollTo(x, y, how, root)`: scrolls the page; whether that moved it.
fn scroll_to(c: &mut Call) -> Result<Value> {
    let (x, y, how, root) = (finite(c, 0)?, finite(c, 1)?, c.num(2).unwrap_or(0.0), node(c, 3));
    Ok(with(|st| {
        let smooth = root.is_some_and(|r| is_smooth(st, how, r));
        st.scroll_page(x, y, smooth)
    })
    .into())
}

/// `elScroll(id)`: `[scrollLeft, scrollTop]`.
fn el_scroll(c: &mut Call) -> Result<Value> {
    let Some(id) = node(c, 0) else { return Ok(Value::Null) };
    let (x, y) = with(|st| {
        if st.element_scroll.contains_key(&id) {
            st.bring_up_to_date(id, true);
        }
        st.scroll_of(id)
    });
    Ok(numbers([x, y]))
}

/// `setElScroll(id, x, y, how)`: scrolls an element; whether that moved it.
fn set_el_scroll(c: &mut Call) -> Result<Value> {
    let (x, y) = (finite(c, 1)?, finite(c, 2)?);
    let Some(id) = node(c, 0) else { return Ok(Value::from(false)) };
    let how = c.num(3).unwrap_or(0.0);
    Ok(with(|st| {
        let smooth = is_smooth(st, how, id);
        st.scroll_element(id, x, y, smooth)
    })
    .into())
}

/// `wheelListeners([id, …])`: the nodes whose `wheel` listeners aren't passive.
fn wheel_listeners(c: &mut Call) -> Result<Value> {
    let nodes: Vec<NodeId> = c.nums(0)?.into_iter().map(|n| NodeId(n as u32)).collect();
    with(|st| {
        st.requests.retain(|r| !matches!(r, HostRequest::WheelListeners(_)));
        st.requests.push(HostRequest::WheelListeners(nodes));
    });
    Ok(Value::Undefined)
}

/// `pressTaken()`: the page handles the pointer's press itself.
fn press_taken(_: &mut Call) -> Result<Value> {
    with(|st| st.requests.push(HostRequest::PressTaken));
    Ok(Value::Undefined)
}

pub(crate) const NATIVES: &[(&str, Native, usize)] = &[
    ("rect", rect, 1),
    ("pageRect", page_rect, 1),
    ("finishedRect", finished_rect, 3),
    ("metrics", metrics, 2),
    ("hitTest", hit_test, 2),
    ("scrollers", scrollers, 1),
    ("scrollState", scroll_state, 1),
    ("scrollTo", scroll_to, 4),
    ("elScroll", el_scroll, 1),
    ("setElScroll", set_el_scroll, 4),
    ("wheelListeners", wheel_listeners, 1),
    ("pressTaken", press_taken, 0),
];
