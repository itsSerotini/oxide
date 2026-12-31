//! What was closed, so that it can come back: tabs, groups and workspaces, as they were.
//!
//! It is in memory only: nothing of it is written anywhere, so nothing of a private window can
//! be found later, and nothing comes back after a restart. What the user clears of the history
//! is not to come back either: see [`Browser::forget_closed`].

use crate::{Browser, LoadState, Tab, TabGroup, TabId, Workspace, title_for_url};

/// How many closings can be taken back.
const MOST: usize = 25;

/// One act of closing: it comes back whole.
#[derive(Debug)]
pub(crate) struct Closed {
    /// The tabs, each with its place in the list, the first first.
    tabs: Vec<(usize, Tab)>,
    /// The groups they were in.
    groups: Vec<TabGroup>,
    /// The workspace they were in, by name; `removed` with it where it was, if it went too.
    workspace: String,
    removed: Option<usize>,
}

/// A tab with nothing in it: there is nothing to bring back.
fn empty(t: &Tab) -> bool {
    t.history.len() == 1 && t.url() == "oxide://newtab"
}

/// Lets go of what is large or alive. Where it was stays.
fn put_away(t: &mut Tab) {
    (t.before, t.opener, t.audible, t.hibernated) = (None, None, false, false);
    (t.load, t.nav) = (LoadState::Unloaded, 0);
}

impl Browser {
    /// Keeps the tabs of workspace `home` that `goes` picks, which are about to be closed.
    /// `removed`: the workspace goes with them, from that place.
    pub(crate) fn remember(&mut self, home: usize, removed: Option<usize>, goes: impl Fn(&Tab) -> bool) {
        let Some(w) = self.workspaces.get(home) else { return };
        let picked = w.tabs.iter().enumerate().filter(|(_, t)| goes(t) && !empty(t));
        let tabs: Vec<(usize, Tab)> = picked
            .map(|(i, t)| {
                let mut t = t.clone();
                put_away(&mut t);
                (i, t)
            })
            .collect();
        if tabs.is_empty() {
            return;
        }
        let groups = w.groups.iter().filter(|g| tabs.iter().any(|t| t.1.group == Some(g.id))).cloned().collect();
        self.closed.push(Closed { tabs, groups, workspace: w.name.clone(), removed });
        if self.closed.len() > MOST {
            self.closed.remove(0);
        }
    }

    /// Whether [`Browser::reopen_closed`] has something to bring back.
    pub fn can_reopen(&self) -> bool {
        !self.closed.is_empty()
    }

    /// Brings back what was closed last, shows it and returns the first of its tabs.
    pub fn reopen_closed(&mut self) -> Option<TabId> {
        let Closed { tabs, groups, workspace, removed } = self.closed.pop()?;
        let home = match self.workspaces.iter().position(|w| w.name == workspace) {
            _ if removed.is_some() && self.workspaces.len() < crate::arrange::MAX_WORKSPACES => {
                let at = removed.unwrap_or_default().min(self.workspaces.len());
                self.workspaces.insert(at, Workspace::named(&workspace));
                at
            }
            Some(i) => i,
            // Its workspace is gone, or has another name now.
            None => self.active_workspace,
        };
        self.active_workspace = home;
        let mut first = None;
        for (at, mut tab) in tabs {
            // A new one: what the old one's page still says is not about it.
            tab.id = TabId(self.bump());
            tab.title = if tab.title.is_empty() { title_for_url(tab.url()) } else { tab.title };
            first.get_or_insert(tab.id);
            // (Its frames are gone: their steps go with the next look at them.)
            self.has_steps |= tab.places.iter().any(|p| p.step.is_some());
            let w = &mut self.workspaces[home];
            if let Some(g) = tab.group
                && !w.groups.iter().any(|x| x.id == g)
            {
                w.groups.extend(groups.iter().find(|x| x.id == g).cloned());
            }
            w.tabs.insert(at.min(w.tabs.len()), tab);
        }
        self.workspaces[home].tidy();
        if let Some(id) = first {
            self.activate(id);
        }
        first
    }

    /// Forgets all that was closed: the history is being cleared.
    pub fn forget_closed(&mut self) {
        self.closed.clear();
    }

    /// Forgets what was closed of which any tab has been at one of `urls`.
    pub(crate) fn forget_closed_at(&mut self, urls: &[String]) {
        self.closed.retain(|c| !c.tabs.iter().any(|t| t.1.history.iter().any(|u| urls.contains(u))));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn browser() -> (Browser, Vec<TabId>) {
        let mut b = Browser::with_demo_session();
        let w = b.workspace_mut();
        w.tabs.clear();
        w.groups.clear();
        w.active = None;
        let ids = (0..4).map(|i| b.open_tab(&format!("https://{i}.example/"))).collect();
        (b, ids)
    }

    fn urls(b: &Browser) -> Vec<String> {
        b.workspace().tabs.iter().map(|t| t.url().to_string()).collect()
    }

    #[test]
    fn a_closed_tab_comes_back_where_it_was_with_its_history() {
        let (mut b, ids) = browser();
        b.navigate(ids[1], "https://1.example/next");
        let before = urls(&b);
        b.close_tab(ids[1]);
        let back = b.reopen_closed().unwrap();
        assert_ne!(back, ids[1]);
        assert_eq!(urls(&b), before);
        assert_eq!(b.workspace().active, Some(back));
        let t = b.tab(back).unwrap();
        assert_eq!((t.history.len(), t.cursor), (2, 1));
        assert!(matches!(t.load, LoadState::Loading { .. }));
        assert!(!b.can_reopen());
    }

    #[test]
    fn the_last_closed_comes_first_and_only_so_many_are_kept() {
        let (mut b, ids) = browser();
        b.close_tab(ids[0]);
        b.close_tab(ids[2]);
        let back = b.reopen_closed().unwrap();
        assert_eq!(b.tab(back).unwrap().url(), "https://2.example/");
        for _ in 0..30 {
            let id = b.open_tab("https://many.example/");
            b.close_tab(id);
        }
        assert_eq!(b.closed.len(), MOST);
    }

    #[test]
    fn a_group_comes_back_whole_and_so_do_the_others() {
        let (mut b, ids) = browser();
        let g = b.new_group(ids[1]).unwrap();
        b.move_tab(ids[2], crate::arrange::Spot::List { before: None, group: Some(g) });
        let before = urls(&b);
        b.close_group(g);
        assert_eq!(b.workspace().tabs.len(), 2);
        b.reopen_closed().unwrap();
        assert_eq!(urls(&b), before);
        assert_eq!(b.workspace().tabs.iter().filter(|t| t.group == Some(g)).count(), 2);

        let first = b.workspace().tabs[0].id;
        b.close_others(first);
        assert_eq!(b.workspace().tabs.len(), 1);
        b.reopen_closed().unwrap();
        assert_eq!(urls(&b), before);
    }

    #[test]
    fn a_removed_workspace_comes_back() {
        let (mut b, _) = browser();
        let w = b.add_workspace().unwrap();
        b.active_workspace = w;
        b.rename_workspace(w, "Work");
        b.open_tab("https://work.example/");
        let n = b.workspaces.len();
        b.remove_workspace(w, false);
        assert_eq!(b.workspaces.len(), n - 1);
        b.reopen_closed().unwrap();
        assert_eq!(b.workspaces.len(), n);
        assert_eq!(b.workspace().name, "Work");
        assert_eq!(urls(&b), ["https://work.example/"]);
    }

    #[test]
    fn what_is_cleared_does_not_come_back() {
        let (mut b, ids) = browser();
        b.close_tab(ids[0]);
        b.close_tab(ids[1]);
        b.forget_visits(vec!["https://1.example/".into()]);
        let back = b.reopen_closed().unwrap();
        assert_eq!(b.tab(back).unwrap().url(), "https://0.example/");
        b.close_tab(back);
        b.clear_history();
        assert!(!b.can_reopen());
        b.close_tab(ids[2]);
        b.forget_day("2026-01-01".into());
        assert!(!b.can_reopen());
    }

    #[test]
    fn an_empty_new_tab_and_a_window_a_page_closes_are_not_kept() {
        let (mut b, ids) = browser();
        let new = b.open_tab("oxide://newtab");
        b.close_tab(new);
        b.close_tab_any(ids[0]);
        assert!(!b.can_reopen());
    }
}
