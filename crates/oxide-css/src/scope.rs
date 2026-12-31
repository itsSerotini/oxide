//! `@scope`: rules for what is in some element, down to some others.

use oxide_html::{Document, NodeId};

use crate::parser::{Condition, Scope, Within};
use crate::selector::{ElementState, Selector, match_parent};

/// The `@scope` rules in `within`, from the inside out.
fn scopes(within: Option<&Within>) -> impl Iterator<Item = (&Scope, Option<&Within>)> {
    std::iter::successors(within, |w| w.outer.as_deref()).filter_map(|w| match &w.rule {
        Condition::Scope(s) => Some((s, w.outer.as_deref())),
        Condition::Container(_) => None,
    })
}

/// Every selector that says where these rules hold.
pub fn selectors(within: Option<&Within>) -> impl Iterator<Item = &Selector> {
    scopes(within).flat_map(|(s, _)| s.start.iter().chain(&s.end).flatten())
}

/// Elements looked at for one of them, however the scopes nest.
const MAX_WORK: usize = 2000;

/// Whether `selector` matches `el` in one of the scopes there are for it, and how many steps
/// up that scope begins: nearer ones win. `owner`: what the sheet belongs to.
pub fn matches(
    within: &Within,
    owner: Option<NodeId>,
    selector: &Selector,
    doc: &Document,
    state: &ElementState,
    el: NodeId,
) -> Option<u32> {
    if scopes(Some(within)).next().is_none() {
        return selector.matches_originating(doc, state, el).then_some(u32::MAX);
    }
    // (Before looking for one: rules of a scope are for few elements, mostly.)
    if !selector.fits_itself(doc, state, el) {
        return None;
    }
    let mut work = MAX_WORK;
    let mut near = None;
    each_root(Some(within), owner, doc, state, el, &mut work, &mut |root, steps| {
        let found = selector.matches_originating(doc, &ElementState { scope: root, ..*state }, el);
        near = found.then_some(steps);
        found
    });
    near
}

/// Calls `test` with the roots of the innermost scope that `el` is in, the nearest first, until
/// it says yes. (`None`: there is no scope.)
fn each_root(
    within: Option<&Within>,
    owner: Option<NodeId>,
    doc: &Document,
    state: &ElementState,
    el: NodeId,
    work: &mut usize,
    test: &mut dyn FnMut(Option<NodeId>, u32) -> bool,
) -> bool {
    let Some((scope, outer)) = scopes(within).next() else { return test(state.scope, u32::MAX) };
    // (Rules that belong to no element hold for the page itself, which isn't one either.)
    let page =
        |n: NodeId| (scope.start.is_none() && owner.is_none() && doc.node(n).parent == Some(Document::ROOT)).then_some(Document::ROOT);
    let up = |n: &NodeId| if *n == Document::ROOT { None } else { match_parent(doc, *n).or_else(|| page(*n)) };
    for (steps, root) in (0..).zip(std::iter::successors(Some(el), up)) {
        if *work == 0 {
            return false;
        }
        *work -= 1;
        let begins = match &scope.start {
            None => match owner {
                Some(o) => o == root,
                None => root == Document::ROOT || doc.shadow_root(root).is_some_and(|r| r == doc.tree_root(el)),
            },
            // (Most elements begin none, wherever they are: that is quickly seen.)
            Some(list) if !list.iter().any(|s| s.fits_itself(doc, state, root)) => false,
            Some(list) => each_root(outer, owner, doc, state, root, work, &mut |around, _| {
                let state = ElementState { scope: around, ..*state };
                list.iter().any(|s| s.matches_originating(doc, &state, root))
            }),
        };
        if begins {
            let here = ElementState { scope: Some(root), ..*state };
            let mut inside = std::iter::successors(Some(el), |n| up(n).filter(|p| *n != root && *p != Document::ROOT));
            let ends = |n: NodeId| scope.end.iter().flatten().any(|s| s.matches_originating(doc, &here, n));
            if !inside.any(ends) && test(Some(root), steps) {
                return true;
            }
        }
    }
    false
}
