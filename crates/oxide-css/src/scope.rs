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
    let mut steps = 0;
    for root in std::iter::successors(Some(el), |n| match_parent(doc, *n)) {
        if *work == 0 {
            return false;
        }
        *work -= 1;
        let begins = match &scope.start {
            None => match owner {
                Some(o) => o == root,
                None => match_parent(doc, root).is_none() || doc.shadow_root(root).is_some_and(|r| r == doc.tree_root(el)),
            },
            Some(list) => each_root(outer, owner, doc, state, root, work, &mut |around, _| {
                let state = ElementState { scope: around, ..*state };
                list.iter().any(|s| s.matches_originating(doc, &state, root))
            }),
        };
        if begins {
            let here = ElementState { scope: Some(root), ..*state };
            let mut inside = std::iter::successors(Some(el), |n| match_parent(doc, *n).filter(|_| *n != root));
            let ends = |n: NodeId| scope.end.iter().flatten().any(|s| s.matches_originating(doc, &here, n));
            if !inside.any(ends) && test(Some(root), steps) {
                return true;
            }
        }
        steps += 1;
    }
    false
}
