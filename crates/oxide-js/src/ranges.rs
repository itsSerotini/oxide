//! The ends of live `Range`s, and what is selected.
//!
//! Every change of the tree moves them as the DOM standard says, so they are kept where the
//! changes happen. An end is a node and an offset: UTF-16 units in text, children elsewhere.
//!
//! The selection is one of the ranges. The user makes it in the browser, which knows it by
//! characters of text nodes ([`Ends`]), and hears of it when a script does.

use std::collections::BTreeMap;

use oxide_html::{Document, NodeData, NodeId};

use crate::HostRequest;
use crate::engine::{Call, Native, Result, Value};
use crate::natives::{State, id_arg, valid, with};

/// Where a selection starts and ends, in characters of text nodes: the first is where the
/// user went from.
pub type Ends = ((NodeId, u32), (NodeId, u32));

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Bound {
    node: NodeId,
    at: u32,
}

#[derive(Default)]
pub(crate) struct Ranges {
    live: BTreeMap<u32, [Bound; 2]>,
    /// The one that is the selection, and whether the user went backwards.
    selection: Option<(u32, bool)>,
    /// What the browser was told of last, or said.
    told: Option<([Bound; 2], bool)>,
}

/// Which child of its parent a node is.
pub(crate) fn index_of(doc: &Document, node: NodeId) -> u32 {
    std::iter::successors(doc.node(node).prev_sibling, |n| doc.node(*n).prev_sibling).count() as u32
}

fn is_within(doc: &Document, node: NodeId, of: NodeId) -> bool {
    std::iter::successors(Some(node), |n| doc.node(*n).parent).any(|n| n == of)
}

fn units(text: &str) -> u32 {
    text.encode_utf16().count() as u32
}

impl Ranges {
    fn bounds(&mut self) -> impl Iterator<Item = &mut Bound> {
        self.live.values_mut().flatten()
    }

    pub fn is_empty(&self) -> bool {
        self.live.is_empty()
    }

    /// Whether something changes here when `child` leaves `parent`. (Which of many children one
    /// is takes long to find out.)
    pub fn touched_by(&self, doc: &Document, parent: NodeId, child: NodeId) -> bool {
        self.live.values().flatten().any(|b| if b.node == parent { b.at > 0 } else { is_within(doc, b.node, child) })
    }

    /// `child` was put into `parent`.
    pub fn inserted(&mut self, doc: &Document, parent: NodeId, child: NodeId) {
        // Nothing is after the last one.
        if doc.node(child).next_sibling.is_none() {
            return;
        }
        let mut index = None;
        for b in self.bounds().filter(|b| b.node == parent && b.at > 0) {
            if b.at > *index.get_or_insert_with(|| index_of(doc, child)) {
                b.at += 1;
            }
        }
    }

    /// `child`, which was the child `index` of `parent`, was taken out.
    pub fn removed(&mut self, doc: &Document, parent: NodeId, child: NodeId, index: u32) {
        for b in self.bounds() {
            if b.node == parent {
                b.at -= u32::from(b.at > index);
            } else if is_within(doc, b.node, child) {
                *b = Bound { node: parent, at: index };
            }
        }
    }

    /// All children of `parent` are about to go.
    pub fn emptied(&mut self, doc: &Document, parent: NodeId) {
        self.bounds().filter(|b| is_within(doc, b.node, parent)).for_each(|b| *b = Bound { node: parent, at: 0 });
    }

    /// In the text of `node`, `count` units from `at` on became `len` others.
    fn replaced(&mut self, node: NodeId, at: u32, count: u32, len: u32) {
        let end = at.saturating_add(count);
        for b in self.bounds().filter(|b| b.node == node && b.at > at) {
            b.at = if b.at <= end { at } else { (b.at - count).saturating_add(len) };
        }
    }

    /// The text of `node` is about to change: all of it, or as `setText` says.
    pub fn text_changes(&mut self, c: &Call, node: NodeId, old: &str, new: &str) {
        if self.is_empty() {
            return;
        }
        let n = |i: usize| c.num(i).map(|v| v.clamp(0.0, f64::from(u32::MAX)) as u32);
        match (n(2), n(3), n(4)) {
            (Some(at), Some(count), Some(len)) => self.replaced(node, at, count, len),
            _ => self.replaced(node, 0, units(old), units(new)),
        }
    }
}

fn node_len(doc: &Document, n: NodeId) -> u32 {
    match &doc.node(n).data {
        NodeData::Text(t) | NodeData::Comment(t) => units(t),
        _ => doc.children(n).count() as u32,
    }
}

/// The next node in the document's order that is not in `n`.
fn after(doc: &Document, n: NodeId) -> Option<NodeId> {
    std::iter::successors(Some(n), |n| doc.node(*n).parent).find_map(|n| doc.node(n).next_sibling)
}

/// The first text at or after a place that is in none.
fn text_after(doc: &Document, b: Bound) -> Option<NodeId> {
    let mut at = doc.children(b.node).nth(b.at as usize).or_else(|| after(doc, b.node));
    while let Some(n) = at {
        if matches!(doc.node(n).data, NodeData::Text(_)) {
            return at;
        }
        at = doc.node(n).first_child.or_else(|| after(doc, n));
    }
    None
}

/// The last text before a place that is in none.
fn text_before(doc: &Document, b: Bound) -> Option<NodeId> {
    let last = |mut n: NodeId| {
        while let Some(c) = doc.node(n).last_child {
            n = c;
        }
        n
    };
    let before = |n: NodeId| match doc.node(n).prev_sibling {
        Some(p) => Some(last(p)),
        None => doc.node(n).parent,
    };
    let mut at = match b.at.checked_sub(1) {
        // (A comment has text, but no children.)
        Some(i) => doc.children(b.node).nth(i as usize).map(last).or_else(|| before(b.node)),
        None => before(b.node),
    };
    while let Some(n) = at {
        if matches!(doc.node(n).data, NodeData::Text(_)) {
            return at;
        }
        at = before(n);
    }
    None
}

/// Whether `a` comes before `b`, which is neither in it nor around it.
fn precedes(doc: &Document, a: NodeId, b: NodeId) -> bool {
    let path = |n| {
        let mut p: Vec<NodeId> = std::iter::successors(Some(n), |n| doc.node(*n).parent).collect();
        p.reverse();
        p
    };
    let (a, b) = (path(a), path(b));
    match a.iter().zip(&b).find(|(a, b)| a != b) {
        Some((a, b)) => index_of(doc, *a) < index_of(doc, *b),
        None => a.len() < b.len(),
    }
}

impl State {
    /// The first or the last (`end`) character of what a range has.
    fn char_at(&self, b: Bound, end: bool) -> Option<(NodeId, u32)> {
        let doc = &self.doc;
        if let NodeData::Text(t) = &doc.node(b.node).data {
            let mut left = b.at as usize;
            let chars = t.chars().take_while(|c| left.checked_sub(c.len_utf16()).map(|l| left = l).is_some()).count();
            return Some((b.node, chars as u32));
        }
        let n = if end { text_before(doc, b)? } else { text_after(doc, b)? };
        let NodeData::Text(t) = &doc.node(n).data else { return None };
        Some((n, if end { t.chars().count() as u32 } else { 0 }))
    }

    /// Tells the browser what is selected, if that is news.
    pub fn tell_selection(&mut self) {
        let r = &self.ranges;
        let now = r.selection.and_then(|(id, back)| Some((*r.live.get(&id)?, back)));
        if now == r.told {
            return;
        }
        self.ranges.told = now;
        let ends = now.filter(|(b, _)| b[0] != b[1]).and_then(|([from, to], back)| {
            let (from, to) = (self.char_at(from, false)?, self.char_at(to, true)?);
            // (There may be no text in it: then these are those around it.)
            let some = if from.0 == to.0 { from.1 < to.1 } else { precedes(&self.doc, from.0, to.0) };
            some.then_some(if back { (to, from) } else { (from, to) })
        });
        self.requests.retain(|r| !matches!(r, HostRequest::Select(_)));
        self.requests.push(HostRequest::Select(ends));
    }

    /// The browser knows what is selected now: it said so.
    pub fn selection_is_known(&mut self) {
        let r = &mut self.ranges;
        r.told = r.selection.and_then(|(id, back)| Some((*r.live.get(&id)?, back)));
    }

    /// A place in the text of the document, in UTF-16 units.
    pub fn units_at(&self, (n, chars): (NodeId, u32)) -> Option<(NodeId, u32)> {
        if !valid(&self.doc, n) {
            return None;
        }
        let NodeData::Text(t) = &self.doc.node(n).data else { return None };
        Some((n, t.chars().take(chars as usize).map(|c| c.len_utf16() as u32).sum()))
    }
}

fn n32(c: &Call, i: usize) -> u32 {
    c.num(i).unwrap_or(0.0).clamp(0.0, f64::from(u32::MAX)) as u32
}

/// `rangePut(id, node, offset, node, offset)`.
fn put(c: &mut Call) -> Result<Value> {
    let (id, a, b) = (n32(c, 0), id_arg(c, 1), id_arg(c, 3));
    let (at, bt) = (n32(c, 2), n32(c, 4));
    with(|st| {
        if let (Some(a), Some(b)) = (a.filter(|n| valid(&st.doc, *n)), b.filter(|n| valid(&st.doc, *n))) {
            st.ranges.live.insert(id, [Bound { node: a, at }, Bound { node: b, at: bt }]);
        }
    });
    Ok(Value::Undefined)
}

/// `rangeNode(id, which)`, `rangeAt(id, which)`: its start (0) or end (1).
fn node(c: &mut Call) -> Result<Value> {
    let b = with(|st| st.ranges.live.get(&n32(c, 0)).map(|r| r[n32(c, 1).min(1) as usize]));
    Ok(b.map_or(Value::Null, |b| Value::from(b.node.0)))
}

fn at(c: &mut Call) -> Result<Value> {
    let b = with(|st| st.ranges.live.get(&n32(c, 0)).map(|r| r[n32(c, 1).min(1) as usize]));
    Ok(Value::from(b.map_or(0, |b| b.at)))
}

/// `rangeDrop(id)`: nobody has it any more.
fn drop_range(c: &mut Call) -> Result<Value> {
    let id = n32(c, 0);
    with(|st| st.ranges.live.remove(&id));
    Ok(Value::Undefined)
}

/// `rangeSplit(node, rest, offset)`: `rest`, right after `node`, is to have its text from there.
fn split(c: &mut Call) -> Result<Value> {
    let (Some(n), Some(rest), offset) = (id_arg(c, 0), id_arg(c, 1), n32(c, 2)) else { return Ok(Value::Undefined) };
    with(|st| {
        if st.ranges.is_empty() || !valid(&st.doc, n) || !valid(&st.doc, rest) {
            return;
        }
        let next = st.doc.node(n).parent.map(|p| Bound { node: p, at: index_of(&st.doc, n) + 1 });
        for b in st.ranges.bounds() {
            if b.node == n && b.at > offset {
                *b = Bound { node: rest, at: b.at - offset };
            } else if Some(*b) == next {
                b.at += 1;
            }
        }
    });
    Ok(Value::Undefined)
}

/// `rangeMerge(from, to, offset)`: the text of `from` is now in `to`, from there on.
fn merge(c: &mut Call) -> Result<Value> {
    let (Some(from), Some(to), offset) = (id_arg(c, 0), id_arg(c, 1), n32(c, 2)) else { return Ok(Value::Undefined) };
    with(|st| {
        if st.ranges.is_empty() || !valid(&st.doc, from) || !valid(&st.doc, to) {
            return;
        }
        let place = st.doc.node(from).parent.map(|p| Bound { node: p, at: index_of(&st.doc, from) });
        for b in st.ranges.bounds() {
            if b.node == from {
                *b = Bound { node: to, at: b.at + offset };
            } else if Some(*b) == place {
                *b = Bound { node: to, at: offset };
            }
        }
    });
    Ok(Value::Undefined)
}

/// `selection(id | -1, backwards)`: which range it is.
fn selection(c: &mut Call) -> Result<Value> {
    let id = c.num(0).filter(|n| *n >= 0.0).map(|n| n as u32);
    let back = c.truthy(1);
    with(|st| st.ranges.selection = id.map(|id| (id, back)));
    Ok(Value::Undefined)
}

/// `indexOf(node)`: which child of its parent it is; `nodeLength(node)`.
fn index(c: &mut Call) -> Result<Value> {
    let n = id_arg(c, 0);
    Ok(Value::from(with(|st| n.filter(|n| valid(&st.doc, *n)).map_or(0, |n| index_of(&st.doc, n)))))
}

fn length(c: &mut Call) -> Result<Value> {
    let n = id_arg(c, 0);
    Ok(Value::from(with(|st| n.filter(|n| valid(&st.doc, *n)).map_or(0, |n| node_len(&st.doc, n)))))
}

pub(crate) const NATIVES: &[(&str, Native, usize)] = &[
    ("rangePut", put, 5),
    ("rangeNode", node, 2),
    ("rangeAt", at, 2),
    ("rangeDrop", drop_range, 1),
    ("rangeSplit", split, 3),
    ("rangeMerge", merge, 3),
    ("selection", selection, 2),
    ("indexOf", index, 1),
    ("nodeLength", length, 1),
];
