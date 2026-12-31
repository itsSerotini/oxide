//! How the user arranges tabs: pinned ones, groups and workspaces. Only the user does:
//! nothing a page sends leads here.

use crate::{Browser, GroupId, Tab, TabGroup, TabId, Workspace};

/// Longest name of a group or workspace, in characters.
const MAX_NAME: usize = 60;
/// Most workspaces a window has.
pub const MAX_WORKSPACES: usize = 50;

/// The colour of a group. The theme says what each looks like.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum GroupColor {
    #[default]
    Grey,
    Blue,
    Green,
    Sand,
    Clay,
    Violet,
    Teal,
}

impl GroupColor {
    pub const ALL: [GroupColor; 7] =
        [GroupColor::Grey, GroupColor::Blue, GroupColor::Green, GroupColor::Sand, GroupColor::Clay, GroupColor::Violet, GroupColor::Teal];

    /// Its number in a profile.
    pub fn number(self) -> usize {
        self as usize
    }

    /// The colour with a number, and grey for those of a newer Oxide.
    pub fn of(number: usize) -> Self {
        Self::ALL.get(number).copied().unwrap_or_default()
    }

    pub fn name(self) -> &'static str {
        match self {
            GroupColor::Grey => "Grey",
            GroupColor::Blue => "Blue",
            GroupColor::Green => "Green",
            GroupColor::Sand => "Sand",
            GroupColor::Clay => "Clay",
            GroupColor::Violet => "Violet",
            GroupColor::Teal => "Teal",
        }
    }
}

/// A place for a tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Spot {
    /// Among the pinned ones, before another or last.
    Pinned { before: Option<TabId> },
    /// In the list of the workspace that is shown: before another tab, or last in the group
    /// or the list.
    List { before: Option<TabId>, group: Option<GroupId> },
}

/// A name as it is kept: one line, not too long, without characters that turn text around.
/// `None` if nothing is left.
pub fn clean_name(name: &str) -> Option<String> {
    let turns = |c: char| matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    let name: String = name.trim().chars().filter(|c| !c.is_control() && !turns(*c)).take(MAX_NAME).collect();
    let name = name.trim();
    (!name.is_empty()).then(|| name.to_string())
}

impl Workspace {
    pub fn named(name: &str) -> Self {
        Workspace { name: name.into(), tabs: Vec::new(), groups: Vec::new(), active: None, split: None }
    }

    pub fn group(&self, id: GroupId) -> Option<&TabGroup> {
        self.groups.iter().find(|g| g.id == id)
    }

    /// Whether a tab is in the list as it is shown: a folded group only shows the tab in front.
    pub fn is_shown(&self, t: &Tab) -> bool {
        self.active == Some(t.id) || t.group.and_then(|g| self.group(g)).is_none_or(|g| !g.collapsed)
    }

    fn position(&self, id: TabId) -> Option<usize> {
        self.tabs.iter().position(|t| t.id == id)
    }

    /// The tabs of a group are beside each other, and a group without tabs is none.
    pub(crate) fn tidy(&mut self) {
        let mut rest = std::mem::take(&mut self.tabs);
        for t in &mut rest {
            t.group = t.group.filter(|g| self.groups.iter().any(|x| x.id == *g));
        }
        while !rest.is_empty() {
            let first = rest.remove(0);
            let group = first.group;
            self.tabs.push(first);
            if group.is_some() {
                let (own, others) = rest.into_iter().partition(|t| t.group == group);
                self.tabs.extend::<Vec<Tab>>(own);
                rest = others;
            }
        }
        self.groups.retain(|g| self.tabs.iter().any(|t| t.group == Some(g.id)));
    }
}

impl Browser {
    /// The workspace that has a tab, which a pinned one hasn't.
    fn home_of(&self, id: TabId) -> Option<usize> {
        self.workspaces.iter().position(|w| w.position(id).is_some())
    }

    /// Takes a tab from where it is. [`Browser::settle`] is to come after it.
    fn take(&mut self, id: TabId) -> Option<Tab> {
        if let Some(i) = self.essentials.iter().position(|t| t.id == id) {
            return Some(self.essentials.remove(i));
        }
        let home = self.home_of(id)?;
        let w = &mut self.workspaces[home];
        w.position(id).map(|i| w.tabs.remove(i))
    }

    /// Makes every workspace show something it has, after tabs went elsewhere. `near`: where
    /// in the list of a workspace the last one was.
    pub(crate) fn settle(&mut self, near: Option<(usize, usize)>) {
        for (i, w) in self.workspaces.iter_mut().enumerate() {
            w.tidy();
            let there = |id: TabId| self.essentials.iter().any(|t| t.id == id) || w.tabs.iter().any(|t| t.id == id);
            w.split = w.split.filter(|s| there(*s));
            if !w.active.is_some_and(there) {
                let at = near.filter(|n| n.0 == i).map_or(0, |n| n.1);
                w.active = w.split.take().or_else(|| w.tabs.get(at).or(w.tabs.last()).map(|t| t.id));
            }
            w.split = w.split.filter(|s| w.active != Some(*s));
        }
        for shown in [self.workspace().active, self.workspace().split].into_iter().flatten() {
            self.ensure_loaded(shown);
        }
    }

    /// Where a tab is in the list of its workspace, for [`Browser::settle`].
    pub(crate) fn near(&self, id: TabId) -> Option<(usize, usize)> {
        let w = self.home_of(id)?;
        Some((w, self.workspaces[w].position(id)?))
    }

    /// Puts a tab somewhere else.
    pub fn move_tab(&mut self, id: TabId, mut to: Spot) {
        let near = self.near(id);
        let shown = self.workspace().active == Some(id);
        // (The place it has in the list, for a group that has no other tab.)
        let was = near.filter(|n| n.0 == self.active_workspace).map(|n| n.1);
        match &mut to {
            Spot::Pinned { before } if *before == Some(id) => return,
            Spot::List { group: Some(g), .. } if self.workspace().group(*g).is_none() => return,
            Spot::List { before, group } if *before == Some(id) => {
                let w = self.workspace();
                let Some(i) = w.position(id).filter(|i| w.tabs[*i].group != *group) else { return };
                // It stays where it is, but not in its group: before what comes next.
                *before = w.tabs.get(i + 1).map(|t| t.id);
            }
            _ => {}
        }
        let Some(mut tab) = self.take(id) else { return };
        match to {
            Spot::Pinned { before } => {
                tab.group = None;
                let at = before.and_then(|b| self.essentials.iter().position(|t| t.id == b)).unwrap_or(self.essentials.len());
                self.essentials.insert(at, tab);
            }
            Spot::List { before, group } => {
                tab.group = group;
                let w = self.workspace_mut();
                let before = before.and_then(|b| w.position(b));
                let end = w.tabs.len();
                let at = match (before, group) {
                    (Some(b), None) => {
                        // Not into the middle of a group.
                        let g = w.tabs[b].group;
                        if g.is_some() { w.tabs.iter().position(|t| t.group == g).unwrap_or(b) } else { b }
                    }
                    (Some(b), Some(_)) if w.tabs[b].group == group => b,
                    (_, Some(_)) => w.tabs.iter().rposition(|t| t.group == group).map_or(was.unwrap_or(end), |i| i + 1),
                    (None, None) => end,
                };
                w.tabs.insert(at.min(end), tab);
            }
        }
        self.settle(near);
        if shown {
            self.workspace_mut().active = Some(id);
        }
    }

    /// Pins a tab, after the others, or takes it back into the list, at its start.
    pub fn set_pinned(&mut self, id: TabId, on: bool) {
        if on == self.is_essential(id) {
            return;
        }
        let first = self.workspace().tabs.first().map(|t| t.id);
        self.move_tab(id, if on { Spot::Pinned { before: None } } else { Spot::List { before: first, group: None } });
    }

    /// Moves a tab by one place, into and out of groups on its way.
    pub fn nudge(&mut self, id: TabId, down: bool) {
        let next = |i: usize| if down { i + 1 } else { i.wrapping_sub(1) };
        if let Some(i) = self.essentials.iter().position(|t| t.id == id) {
            if next(i) < self.essentials.len() {
                self.essentials.swap(i, next(i));
            }
            return;
        }
        let w = self.workspace_mut();
        let Some(i) = w.position(id) else { return };
        let own = w.tabs[i].group;
        let other = w.tabs.get(next(i)).map(|t| t.group);
        match (own, other) {
            (Some(g), o) if o != Some(Some(g)) => w.tabs[i].group = None,
            (_, None) => {}
            (None, Some(Some(g))) if w.group(g).is_some_and(|g| !g.collapsed) => w.tabs[i].group = Some(g),
            (None, Some(Some(g))) => {
                // Past a folded one.
                let tab = w.tabs.remove(i);
                let at = if down {
                    w.tabs.iter().rposition(|t| t.group == Some(g)).map(|i| i + 1)
                } else {
                    w.tabs.iter().position(|t| t.group == Some(g))
                };
                w.tabs.insert(at.unwrap_or(i), tab);
            }
            _ => w.tabs.swap(i, next(i)),
        }
        w.tidy();
    }

    /// Closes the other tabs of the list a tab is in, or for a pinned one all that are not.
    pub fn close_others(&mut self, id: TabId) {
        let here = self.is_essential(id).then_some(self.active_workspace);
        let Some(w) = self.home_of(id).or(here) else { return };
        self.remember(w, None, |t| t.id != id);
        let w = &mut self.workspaces[w];
        w.tabs.retain(|t| t.id == id);
        w.active = Some(id);
        self.settle(None);
    }

    // ---- groups -------------------------------------------------------------------------

    /// Makes a group of a tab, in a colour that others don't have if there is one.
    pub fn new_group(&mut self, id: TabId) -> Option<GroupId> {
        self.set_pinned(id, false);
        self.leave_group(id);
        let group = GroupId(self.bump());
        let w = self.workspace_mut();
        let i = w.position(id)?;
        let used = |c: &GroupColor| w.groups.iter().filter(|g| g.color == *c).count();
        let color = GroupColor::ALL[1..].iter().min_by_key(|c| used(c)).copied().unwrap_or_default();
        w.groups.push(TabGroup { id: group, name: "New group".into(), color, collapsed: false });
        w.tabs[i].group = Some(group);
        Some(group)
    }

    /// Takes a tab out of its group; it is after it then.
    pub fn leave_group(&mut self, id: TabId) {
        let w = self.workspace();
        let Some(g) = w.position(id).and_then(|i| w.tabs[i].group) else { return };
        let after = w.tabs.iter().rposition(|t| t.group == Some(g)).and_then(|i| w.tabs.get(i + 1)).map(|t| t.id);
        self.move_tab(id, Spot::List { before: after, group: None });
    }

    pub fn group_mut(&mut self, id: GroupId) -> Option<&mut TabGroup> {
        self.workspace_mut().groups.iter_mut().find(|g| g.id == id)
    }

    pub fn rename_group(&mut self, id: GroupId, name: &str) {
        if let (Some(g), Some(name)) = (self.group_mut(id), clean_name(name)) {
            g.name = name;
        }
    }

    /// Undoes a group: its tabs stay.
    pub fn ungroup(&mut self, id: GroupId) {
        let w = self.workspace_mut();
        w.tabs.iter_mut().filter(|t| t.group == Some(id)).for_each(|t| t.group = None);
        w.tidy();
    }

    /// Closes the tabs of a group, and so the group.
    pub fn close_group(&mut self, id: GroupId) {
        let w = self.workspace();
        let at = w.tabs.iter().position(|t| t.group == Some(id)).unwrap_or(0);
        let near = (self.active_workspace, at);
        self.remember(self.active_workspace, None, |t| t.group == Some(id));
        self.workspace_mut().tabs.retain(|t| t.group != Some(id));
        self.settle(Some(near));
    }

    /// Moves a group and its tabs before another tab, or to the end of the list.
    pub fn move_group(&mut self, id: GroupId, before: Option<TabId>) {
        let w = self.workspace_mut();
        if w.group(id).is_none() || before.is_some_and(|b| w.tabs.iter().any(|t| t.id == b && t.group == Some(id))) {
            return;
        }
        let (own, rest): (Vec<Tab>, Vec<Tab>) = std::mem::take(&mut w.tabs).into_iter().partition(|t| t.group == Some(id));
        if own.is_empty() {
            w.tabs = rest;
            return;
        }
        w.tabs = rest;
        let at = match before.and_then(|b| w.position(b)) {
            Some(b) => {
                // Not into the middle of another group.
                let g = w.tabs[b].group;
                if g.is_some() { w.tabs.iter().position(|t| t.group == g).unwrap_or(b) } else { b }
            }
            None => w.tabs.len(),
        };
        w.tabs.splice(at..at, own);
        self.settle(None);
    }

    /// Takes away tabs that went to another window: they are not closed, and don't come back.
    pub fn moved_away(&mut self, tabs: &[TabId]) {
        let at = self.workspace().tabs.iter().position(|t| tabs.contains(&t.id)).unwrap_or(0);
        let near = (self.active_workspace, at);
        // (All at once: one at a time, the next of them would come to the front and load.)
        self.workspace_mut().tabs.retain(|t| !tabs.contains(&t.id));
        self.settle(Some(near));
    }

    // ---- workspaces ---------------------------------------------------------------------

    /// Adds a workspace after the others, which has no tabs yet. Returns which one it is.
    pub fn add_workspace(&mut self) -> Option<usize> {
        let n = self.workspaces.len();
        if n >= MAX_WORKSPACES {
            return None;
        }
        let free = |k: &usize| !self.workspaces.iter().any(|w| w.name == format!("Workspace {k}"));
        let k = (n + 1..).find(free)?;
        self.workspaces.push(Workspace::named(&format!("Workspace {k}")));
        Some(n)
    }

    pub fn rename_workspace(&mut self, i: usize, name: &str) {
        if let (Some(w), Some(name)) = (self.workspaces.get_mut(i), clean_name(name)) {
            w.name = name;
        }
    }

    /// Moves a workspace to another place among them. The one that is shown stays so.
    pub fn move_workspace(&mut self, from: usize, to: usize) {
        let n = self.workspaces.len();
        if from >= n || to >= n || from == to {
            return;
        }
        let w = self.workspaces.remove(from);
        self.workspaces.insert(to, w);
        let shown = &mut self.active_workspace;
        if *shown == from {
            *shown = to;
        } else {
            *shown = *shown - usize::from(from < *shown) + usize::from(to < *shown || to == *shown && from > *shown);
        }
    }

    /// Where the tabs of a workspace go if it is removed and they are kept.
    pub fn neighbour(&self, i: usize) -> Option<usize> {
        let there = self.workspaces.len() > 1 && i < self.workspaces.len();
        there.then(|| if i == 0 { 1 } else { i - 1 })
    }

    /// Removes a workspace, but never the last one. Its tabs close, or go to the one beside
    /// it with their groups (`keep`).
    pub fn remove_workspace(&mut self, i: usize, keep: bool) {
        let Some(to) = self.neighbour(i) else { return };
        if !keep {
            self.remember(i, Some(i), |_| true);
        }
        let gone = self.workspaces.remove(i);
        let to = to - usize::from(to > i);
        let shown = self.active_workspace == i;
        self.active_workspace = if shown { to } else { self.active_workspace - usize::from(self.active_workspace > i) };
        if keep {
            let w = &mut self.workspaces[to];
            w.tabs.extend(gone.tabs);
            w.groups.extend(gone.groups);
            // What the user was looking at stays in front.
            if shown && gone.active.is_some() {
                (w.active, w.split) = (gone.active, gone.split);
            }
        }
        self.settle(None);
    }

    /// Moves a tab to another workspace, after those it has. The user stays where they are.
    pub fn move_to_workspace(&mut self, id: TabId, to: usize) {
        if to >= self.workspaces.len() || self.home_of(id) == Some(to) {
            return;
        }
        let near = self.near(id);
        let Some(mut tab) = self.take(id) else { return };
        tab.group = None;
        self.workspaces[to].tabs.push(tab);
        self.settle(near);
    }

    /// Moves a group and its tabs to another workspace, after those it has. The user stays
    /// where they are.
    pub fn move_group_to_workspace(&mut self, id: GroupId, to: usize) {
        let Some(from) = self.workspaces.iter().position(|w| w.group(id).is_some()) else { return };
        if to >= self.workspaces.len() || from == to {
            return;
        }
        let w = &mut self.workspaces[from];
        let near = w.tabs.iter().position(|t| t.group == Some(id)).map(|at| (from, at));
        let Some(gi) = w.groups.iter().position(|g| g.id == id) else { return };
        let group = w.groups.remove(gi);
        let (own, rest): (Vec<Tab>, Vec<Tab>) = std::mem::take(&mut w.tabs).into_iter().partition(|t| t.group == Some(id));
        w.tabs = rest;
        if own.is_empty() {
            self.settle(near);
            return;
        }
        let dst = &mut self.workspaces[to];
        dst.groups.push(group);
        dst.tabs.extend(own);
        self.settle(near);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::LoadState;

    /// The list of the workspace that is shown: `a`, or `x:a` in a group called x.
    fn list(b: &Browser) -> String {
        let w = b.workspace();
        let of = |t: &Tab| {
            let host = crate::host_of(t.url()).replace(".test", "");
            t.group.and_then(|g| w.group(g)).map_or(host.clone(), |g| format!("{}:{host}", g.name))
        };
        w.tabs.iter().map(of).collect::<Vec<_>>().join(" ")
    }

    fn pins(b: &Browser) -> String {
        b.essentials.iter().map(|t| crate::host_of(t.url()).replace(".test", "")).collect::<Vec<_>>().join(" ")
    }

    /// A window with the tabs a to f, of which c and d are in the group x. b is in front.
    fn window() -> (Browser, Vec<TabId>, GroupId) {
        let mut b = Browser::from_session(Default::default(), Vec::new(), Default::default());
        let first = b.workspace().tabs[0].id;
        let ids: Vec<TabId> = "abcdef".chars().map(|c| b.open_tab(&format!("https://{c}.test/"))).collect();
        b.close_tab(first);
        let x = b.new_group(ids[2]).unwrap();
        b.rename_group(x, "x");
        b.move_tab(ids[3], Spot::List { before: None, group: Some(x) });
        b.activate(ids[1]);
        assert_eq!(list(&b), "a b x:c x:d e f");
        (b, ids, x)
    }

    #[test]
    fn tabs_go_where_they_are_put() {
        let (b, t, x) = window();
        let (a, c, e, f) = (t[0], t[2], t[4], t[5]);
        for (tab, before, group, then) in [
            (a, Some(f), None, "b x:c x:d e a f"),
            (a, None, None, "b x:c x:d e f a"),
            (a, Some(c), Some(x), "b x:a x:c x:d e f"),
            (a, None, Some(x), "b x:c x:d x:a e f"),
            (f, Some(t[3]), None, "a b f x:c x:d e"),
            (e, Some(a), Some(x), "a b x:c x:d x:e f"),
            (c, Some(a), None, "c a b x:d e f"),
            (c, None, Some(x), "a b x:d x:c e f"),
            (a, Some(a), None, "a b x:c x:d e f"),
            (a, None, Some(GroupId(9999)), "a b x:c x:d e f"),
        ] {
            let mut b = Browser::from_session(b.session(), Vec::new(), Default::default());
            // (The same tabs, with other ids.)
            let ids: Vec<TabId> = b.workspace().tabs.iter().map(|t| t.id).collect();
            let now = |id: TabId| ids[t.iter().position(|o| *o == id).unwrap()];
            let own = b.workspace().groups[0].id;
            b.move_tab(now(tab), Spot::List { before: before.map(now), group: group.map(|g| if g == x { own } else { g }) });
            assert_eq!(list(&b), then);
            assert_eq!(b.workspace().active, Some(now(t[1])), "the same tab is in front");
        }
    }

    #[test]
    fn pinned_tabs_are_in_every_workspace() {
        let (mut b, t, _) = window();
        b.set_pinned(t[1], true);
        b.set_pinned(t[2], true);
        assert_eq!((pins(&b).as_str(), list(&b).as_str()), ("b c", "a x:d e f"));
        assert_eq!(b.workspace().active, Some(t[1]), "it is still in front");
        b.move_tab(t[5], Spot::Pinned { before: Some(t[2]) });
        assert_eq!(pins(&b), "b f c");
        b.nudge(t[5], false);
        b.nudge(t[5], false);
        assert_eq!(pins(&b), "f b c");
        // Another workspace shows a pinned one that then goes into the list of this one.
        b.switch_workspace(1);
        b.activate(t[1]);
        b.switch_workspace(0);
        b.set_pinned(t[1], false);
        assert_eq!((pins(&b).as_str(), list(&b).as_str()), ("f c", "b a x:d e f".trim_end_matches(" f")));
        let other = &b.workspaces[1];
        assert!(other.active.is_some_and(|a| other.tabs.iter().any(|t| t.id == a)), "it shows one of its own");
    }

    #[test]
    fn a_tab_goes_step_by_step() {
        let (mut b, t, x) = window();
        for then in ["b a x:c x:d e f", "b x:a x:c x:d e f", "b x:c x:a x:d e f", "b x:c x:d x:a e f", "b x:c x:d a e f", "b x:c x:d e a f"]
        {
            b.nudge(t[0], true);
            assert_eq!(list(&b), then);
        }
        for then in ["b x:c x:d a e f", "b x:c x:d x:a e f"] {
            b.nudge(t[0], false);
            assert_eq!(list(&b), then);
        }
        // Past a folded group, and no further than the end.
        b.toggle_group(x);
        b.nudge(t[4], false);
        assert_eq!(list(&b), "b e x:c x:d x:a f");
        b.nudge(t[5], true);
        b.nudge(t[1], false);
        assert_eq!(list(&b), "b e x:c x:d x:a f");
        b.nudge(t[4], true);
        assert_eq!(list(&b), "b x:c x:d x:a e f");
    }

    #[test]
    fn groups_come_and_go() {
        let (mut b, t, x) = window();
        let y = b.new_group(t[2]).unwrap();
        b.rename_group(y, " \u{202e}y\n ");
        assert_eq!(list(&b), "a b x:d y:c e f");
        b.rename_group(y, " \u{202e} ");
        assert_eq!(b.group_mut(y).unwrap().name, "y", "it keeps its name");
        let color = |g| b.workspace().group(g).unwrap().color;
        assert_ne!(color(x), color(y));
        b.leave_group(t[3]);
        assert_eq!(list(&b), "a b d y:c e f");
        assert_eq!(b.workspace().groups.len(), 1, "nothing was left of x");
        b.ungroup(y);
        assert!(list(&b) == "a b d c e f" && b.workspace().groups.is_empty());
        let z = b.new_group(t[1]).unwrap();
        b.move_tab(t[0], Spot::List { before: None, group: Some(z) });
        b.activate(t[0]);
        b.close_group(z);
        assert_eq!((list(&b).as_str(), b.workspace().active), ("d c e f", Some(t[3])));
        // The last tab of a group closes, and it with it.
        b.new_group(t[3]);
        b.close_tab(t[3]);
        assert!(b.workspace().groups.is_empty() && b.workspace().active == Some(t[2]));
        b.close_others(t[4]);
        assert_eq!((list(&b).as_str(), b.workspace().active), ("e", Some(t[4])));
    }

    #[test]
    fn a_folded_group_shows_the_tab_in_front() {
        let (mut b, t, x) = window();
        b.toggle_group(x);
        let shown = |b: &Browser| b.workspace().tabs.iter().filter(|t| b.workspace().is_shown(t)).count();
        assert_eq!(shown(&b), 4);
        b.activate(t[2]);
        assert_eq!(shown(&b), 5);
    }

    #[test]
    fn workspaces_come_and_go() {
        let (mut b, t, _) = window();
        let names = |b: &Browser| b.workspaces.iter().map(|w| w.name.clone()).collect::<Vec<_>>().join(" ");
        b.workspaces[2].name = "Workspace 4".into();
        let i = b.add_workspace().unwrap();
        b.rename_workspace(i, "New");
        b.rename_workspace(i, "\n");
        assert_eq!(b.workspaces[b.workspaces.len() - 1].name, "New");
        b.rename_workspace(2, "R");
        assert_eq!(names(&b), "Personal Work R New");
        for (from, to, then, shown) in
            [(0, 2, "Work R Personal New", 2), (3, 0, "New Work R Personal", 3), (0, 3, "Work R Personal New", 2)]
        {
            b.move_workspace(from, to);
            assert_eq!((names(&b).as_str(), b.active_workspace), (then, shown));
        }
        b.move_workspace(1, 9);
        assert_eq!(list(&b), "a b x:c x:d e f");

        // A tab goes elsewhere, and the user stays.
        b.move_to_workspace(t[1], 3);
        assert_eq!((list(&b).as_str(), b.workspace().active), ("a x:c x:d e f", Some(t[2])));
        assert_eq!(b.workspaces[3].active, Some(t[1]));

        // Its tabs go to the one before, with their groups.
        b.remove_workspace(2, true);
        assert_eq!((names(&b).as_str(), b.active_workspace), ("Work R New", 1));
        assert!(list(&b).ends_with("a x:c x:d e f") && b.workspace().active == Some(t[2]));
        // One that isn't shown, with its tabs.
        b.remove_workspace(0, false);
        assert_eq!((names(&b).as_str(), b.active_workspace), ("R New", 0));
        b.remove_workspace(0, false);
        assert_eq!((names(&b).as_str(), list(&b).as_str(), b.workspace().active), ("New", "b", Some(t[1])));
        b.remove_workspace(0, false);
        assert_eq!(names(&b), "New", "there is always one");
        while b.add_workspace().is_some() {}
        assert_eq!(b.workspaces.len(), MAX_WORKSPACES);
    }

    /// What is in front after another tab went is loaded, if it wasn't yet.
    #[test]
    fn what_comes_to_the_front_loads() {
        let (b, ..) = window();
        for how in [0, 1, 2] {
            let mut b = Browser::from_session(b.session(), Vec::new(), Default::default());
            let front = b.workspace().active.unwrap();
            match how {
                0 => b.close_tab(front),
                1 => b.move_to_workspace(front, 1),
                _ => b.set_pinned(front, true),
            }
            let now = b.active_tab().unwrap();
            assert_eq!(now.id == front, how == 2);
            assert!(matches!(now.load, LoadState::Loading { .. }));
        }
    }

    #[test]
    fn a_page_goes_on_in_a_workspace_that_is_not_shown() {
        let (mut b, t, _) = window();
        b.move_to_workspace(t[1], 1);
        b.take_load_requests();
        let nav = b.tab_any(t[1]).unwrap().nav;
        let to =
            |url: &str, replace| crate::loader::LoadEvent::Navigate { tab: t[1], nav, url: url.into(), post: None, replace, sandbox: None };
        assert!(b.apply_load_event(to("https://b.test/2", false)));
        let asked: Vec<_> = b.take_load_requests().into_iter().map(|r| (r.tab, r.url.to_string())).collect();
        assert_eq!(asked, [(t[1], "https://b.test/2".to_string())]);
    }

    #[test]
    fn groups_go_where_they_are_put() {
        let (mut b, t, x) = window();
        let y = b.new_group(t[4]).unwrap();
        b.rename_group(y, "y");
        b.move_tab(t[5], Spot::List { before: None, group: Some(y) });
        b.group_mut(x).unwrap().color = GroupColor::Teal;
        b.toggle_group(x);
        b.workspace_mut().split = Some(t[2]);
        assert_eq!(list(&b), "a b x:c x:d y:e y:f");

        // Before the start, before another group's inner tab (lands before the group), to the end.
        b.move_group(x, Some(t[0]));
        assert_eq!(list(&b), "x:c x:d a b y:e y:f");
        b.move_group(x, Some(t[5]));
        assert_eq!(list(&b), "a b x:c x:d y:e y:f");
        b.move_group(x, None);
        assert_eq!(list(&b), "a b y:e y:f x:c x:d");
        // Before one of its own tabs, or an unknown group, does nothing.
        b.move_group(x, Some(t[2]));
        b.move_group(x, Some(t[3]));
        b.move_group(GroupId(9999), Some(t[0]));
        assert_eq!(list(&b), "a b y:e y:f x:c x:d");
        // Group metadata, active tab, and split stay intact.
        let g = b.workspace().group(x).unwrap();
        assert_eq!((g.name.as_str(), g.color, g.collapsed), ("x", GroupColor::Teal, true));
        assert_eq!((b.workspace().active, b.workspace().split), (Some(t[1]), Some(t[2])));
    }

    #[test]
    fn a_group_goes_to_another_workspace() {
        let (mut b, t, x) = window();
        let empty = b.add_workspace().unwrap();
        b.group_mut(x).unwrap().color = GroupColor::Violet;
        b.toggle_group(x);

        // Moving to an invalid or same workspace, or moving an unknown group, does nothing.
        b.move_group_to_workspace(x, 0);
        b.move_group_to_workspace(x, 99);
        b.move_group_to_workspace(GroupId(9999), empty);
        assert_eq!(list(&b), "a b x:c x:d e f");

        // Active tab is in the group and split is outside: split takes over as active.
        b.activate(t[2]);
        b.workspace_mut().split = Some(t[4]);
        b.move_group_to_workspace(x, empty);
        assert_eq!(b.active_workspace, 0, "the user stays where they are");
        assert_eq!((list(&b).as_str(), b.workspace().active, b.workspace().split), ("a b e f", Some(t[4]), None));
        assert!(b.workspace().groups.is_empty());

        let dst = &b.workspaces[empty];
        let dst_ids: Vec<TabId> = dst.tabs.iter().map(|tab| tab.id).collect();
        assert_eq!(dst_ids, [t[2], t[3]]);
        assert_eq!(dst.active, Some(t[2]), "an empty workspace activates the group's first tab");
        let g = dst.group(x).unwrap();
        assert_eq!((g.name.as_str(), g.color, g.collapsed), ("x", GroupColor::Violet, true));

        // Active tab is in the group without split: neighbour comes to the front and loads.
        let mut b = Browser::from_session(b.session(), Vec::new(), Default::default());
        b.switch_workspace(empty);
        let g2 = b.workspace().groups[0].id;
        b.move_group_to_workspace(g2, 0);
        assert_eq!(b.workspace().active, None);
        assert_eq!(b.workspaces[0].groups.len(), 1);

        // Active tab is outside the group, split is inside: split clears and active stays.
        let (mut b, t, x) = window();
        b.workspace_mut().split = Some(t[3]);
        b.move_group_to_workspace(x, 1);
        assert_eq!((list(&b).as_str(), b.workspace().active, b.workspace().split), ("a b e f", Some(t[1]), None));
        assert_eq!(b.workspaces[1].groups.len(), 1);

        // Active tab is inside the group with no split: neighbour comes to the front and loads.
        let (mut b, t, _) = window();
        b.activate(t[2]);
        let mut b = Browser::from_session(b.session(), Vec::new(), Default::default());
        let gx = b.workspace().groups[0].id;
        let active_before = b.workspace().active.unwrap();
        b.move_group_to_workspace(gx, 1);
        let now = b.active_tab().unwrap();
        assert_ne!(now.id, active_before);
        assert!(matches!(now.load, LoadState::Loading { .. }));
    }
}

#[cfg(test)]
mod moved {
    use super::*;
    use crate::{Browser, Moved, Session, SessionWorkspace};

    #[test]
    fn a_group_that_moves_is_gone_here_and_whole_there() {
        let mut here = Browser::from_session(Default::default(), Vec::new(), Default::default());
        let one = SessionWorkspace { name: "w".into(), groups: vec![], tabs: vec![], active: None, split: None };
        let alone = Browser::from_session(Session { workspaces: vec![one], ..Default::default() }, Vec::new(), Default::default());
        // (The only tab of a window stays.)
        assert!(alone.parcel(Moved::Tab(alone.workspace().tabs[0].id)).is_none());
        let a = here.open_tab("https://a.test/");
        let b = here.open_tab("https://b.test/");
        let g = here.new_group(a).unwrap();
        here.move_tab(b, Spot::List { before: None, group: Some(g) });
        here.rename_group(g, "pair");
        let (session, ids) = here.parcel(Moved::Group(g)).unwrap();
        assert_eq!(ids, [a, b]);
        here.moved_away(&ids);
        assert!(here.workspace().group(g).is_none() && !here.can_reopen());
        assert_eq!(here.workspace().tabs.len(), 1);

        let mut there = Browser::from_session(Default::default(), Vec::new(), Default::default());
        there.take_in(session);
        let w = there.workspace();
        let came: Vec<_> = w.tabs.iter().filter(|t| t.group.is_some()).map(|t| t.url().to_string()).collect();
        assert_eq!(came, ["https://a.test/", "https://b.test/"]);
        assert_eq!(w.groups.iter().map(|g| g.name.as_str()).collect::<Vec<_>>(), ["pair"]);
        assert_eq!(there.active_tab().unwrap().url().to_string(), "https://a.test/");
    }
}
