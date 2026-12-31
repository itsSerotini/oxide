//! The browser's persistent state as plain data: the open session (workspaces, tabs
//! with their back/forward lists, groups, essentials) and the changes to history and
//! bookmarks the profile store should record.

use std::time::Instant;

use crate::bookmarks::{Bookmarks, Edit};
use crate::{Browser, GroupColor, GroupId, HistoryEntry, HttpsMode, LoadState, Tab, TabGroup, TabId, Workspace, title_for_url};

/// A change for the profile store, queued by [`Browser`] and drained by the UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProfileChange {
    /// A page finished loading (a history visit).
    Visit(HistoryEntry),
    /// The user did something to the bookmarks.
    Marks(Edit),
    /// Browsing history was cleared: visits since this time (`None`: all of it).
    ClearHistory { since: Option<std::time::SystemTime> },
    /// All visits to these addresses are forgotten.
    Forget(Vec<String>),
    /// The visits of a day are (`2026-12-22`, as the clock here says).
    ForgetDay(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionTab {
    pub title: String,
    /// Back/forward list and the current position in it.
    pub history: Vec<String>,
    pub cursor: usize,
    /// Index into the workspace's groups.
    pub group: Option<usize>,
    pub muted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionGroup {
    pub name: String,
    pub color: GroupColor,
    pub collapsed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionWorkspace {
    pub name: String,
    pub groups: Vec<SessionGroup>,
    pub tabs: Vec<SessionTab>,
    /// Indexes into `tabs`, and on from there into the pinned ones.
    pub active: Option<usize>,
    pub split: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Session {
    pub essentials: Vec<SessionTab>,
    pub workspaces: Vec<SessionWorkspace>,
    pub active_workspace: usize,
}

impl Session {
    /// Leaves each tab only the page it is on.
    pub fn forget_past(&mut self) {
        for t in self.essentials.iter_mut().chain(self.workspaces.iter_mut().flat_map(|w| w.tabs.iter_mut())) {
            t.history = t.history.get(t.cursor).cloned().into_iter().collect();
            t.cursor = 0;
        }
    }
}

/// A tab as a session has it, not yet loaded.
fn restored(b: &mut Browser, s: &SessionTab, groups: &[GroupId]) -> Option<Tab> {
    if s.history.is_empty() {
        return None;
    }
    let mut t = b.make_tab(&s.history[0]);
    t.history = s.history.clone();
    t.cursor = s.cursor.min(t.history.len() - 1);
    t.title = if s.title.is_empty() { title_for_url(t.url()) } else { s.title.clone() };
    t.group = s.group.and_then(|g| groups.get(g).copied());
    t.muted = s.muted;
    t.load = LoadState::Unloaded;
    t.last_active = Instant::now();
    Some(t)
}

fn snapshot_tab(t: &Tab, groups: &[TabGroup]) -> SessionTab {
    // Steps of frames are the page's own address again.
    let own = |i: &usize| *i == 0 || t.places.get(*i).is_none_or(|p| p.step.is_none());
    let history: Vec<String> = (0..t.history.len()).filter(own).map(|i| t.history[i].clone()).collect();
    SessionTab {
        title: t.title.clone(),
        cursor: (0..=t.cursor.min(t.history.len().saturating_sub(1))).filter(own).count().saturating_sub(1),
        history,
        group: t.group.and_then(|g| groups.iter().position(|x| x.id == g)),
        muted: t.muted,
    }
}

/// What the user moves to another window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Moved {
    Tab(TabId),
    Group(GroupId),
}

impl Browser {
    /// The open session, for saving.
    pub fn session(&self) -> Session {
        let place = |w: &Workspace, id| w.tabs.iter().chain(&self.essentials).position(|t| t.id == id);
        Session {
            essentials: self.essentials.iter().map(|t| snapshot_tab(t, &[])).collect(),
            workspaces: self
                .workspaces
                .iter()
                .map(|w| SessionWorkspace {
                    name: w.name.clone(),
                    groups: w
                        .groups
                        .iter()
                        .map(|g| SessionGroup { name: g.name.clone(), color: g.color, collapsed: g.collapsed })
                        .collect(),
                    tabs: w.tabs.iter().map(|t| snapshot_tab(t, &w.groups)).collect(),
                    active: w.active.and_then(|a| place(w, a)),
                    split: w.split.and_then(|a| place(w, a)),
                })
                .collect(),
            active_workspace: self.active_workspace,
        }
    }

    /// What goes to another window when these tabs do, as a session of one workspace, and
    /// which tabs they are. `None`: they are pinned, not of the workspace shown, or all there is.
    pub fn parcel(&self, what: Moved) -> Option<(Session, Vec<TabId>)> {
        let w = self.workspace();
        let (tabs, group): (Vec<&Tab>, Option<&TabGroup>) = match what {
            Moved::Tab(id) => (w.tabs.iter().filter(|t| t.id == id).collect(), None),
            Moved::Group(id) => (w.tabs.iter().filter(|t| t.group == Some(id)).collect(), w.group(id)),
        };
        let all: usize = self.essentials.len() + self.workspaces.iter().map(|w| w.tabs.len()).sum::<usize>();
        if tabs.is_empty() || tabs.len() >= all {
            return None;
        }
        let groups: Vec<TabGroup> = group.into_iter().cloned().collect();
        let session = Session {
            workspaces: vec![SessionWorkspace {
                name: w.name.clone(),
                groups: groups.iter().map(|g| SessionGroup { name: g.name.clone(), color: g.color, collapsed: false }).collect(),
                tabs: tabs.iter().map(|t| snapshot_tab(t, &groups)).collect(),
                active: Some(0),
                split: None,
            }],
            ..Session::default()
        };
        Some((session, tabs.iter().map(|t| t.id).collect()))
    }

    /// Adds the tabs another window sent after those of the workspace shown, the first in
    /// front.
    pub fn take_in(&mut self, session: Session) {
        let Some(sent) = session.workspaces.into_iter().next() else { return };
        let groups: Vec<TabGroup> = sent
            .groups
            .iter()
            .map(|g| TabGroup { id: GroupId(self.bump()), name: g.name.clone(), color: g.color, collapsed: g.collapsed })
            .collect();
        let ids: Vec<GroupId> = groups.iter().map(|g| g.id).collect();
        let tabs: Vec<Tab> = sent.tabs.iter().filter_map(|s| restored(self, s, &ids)).collect();
        let Some(first) = tabs.first().map(|t| t.id) else { return };
        let w = self.workspace_mut();
        w.groups.extend(groups);
        w.tabs.extend(tabs);
        w.tidy();
        self.activate(first);
    }

    /// Takes away tabs that went to another window: they are not closed, and don't come back.
    pub fn moved_away(&mut self, tabs: &[TabId]) {
        for &id in tabs {
            self.close_tab_any(id);
        }
    }

    /// Forgets the tabs of all workspaces, and what was to be loaded for them. The pinned
    /// ones stay, and load once they are shown.
    pub fn forget_tabs(&mut self) {
        for ws in &mut self.workspaces {
            (ws.tabs, ws.groups, ws.active, ws.split) = Default::default();
        }
        self.pending.clear();
        self.traversals.clear();
        self.frame_moves.clear();
        for t in self.essentials.iter_mut().filter(|t| matches!(t.load, LoadState::Loading { .. })) {
            t.load = LoadState::Unloaded;
        }
    }

    /// Every workspace shows something: an empty one gets a tab, which loads once it is shown.
    pub fn show_something(&mut self, workspace: usize, url: &str) {
        if self.workspaces.get(workspace).is_some_and(|w| w.tabs.is_empty()) {
            let t = self.make_tab(url);
            self.workspaces[workspace].active = Some(t.id);
            self.workspaces[workspace].tabs.push(t);
        }
    }

    /// Rebuilds a browser from a saved session. Tabs come back unloaded and load when
    /// first shown (the active one immediately). An empty session yields one new tab.
    pub fn from_session(session: Session, history: Vec<HistoryEntry>, bookmarks: Bookmarks) -> Self {
        let mut b = Browser {
            essentials: Vec::new(),
            workspaces: Vec::new(),
            active_workspace: 0,
            history,
            bookmarks,
            https_mode: HttpsMode::HttpsOnly,
            sleep_after: Some(crate::HIBERNATE_AFTER),
            next_id: 1,
            next_nav: 1,
            pending: Vec::new(),
            traversals: Vec::new(),
            frame_moves: Vec::new(),
            has_steps: false,
            changes: Vec::new(),
            closed: Vec::new(),
            unresponsive: Default::default(),
        };
        for s in &session.essentials {
            if let Some(t) = restored(&mut b, s, &[]) {
                b.essentials.push(t);
            }
        }
        for w in &session.workspaces {
            let groups: Vec<TabGroup> = w
                .groups
                .iter()
                .map(|g| TabGroup { id: GroupId(b.bump()), name: g.name.clone(), color: g.color, collapsed: g.collapsed })
                .collect();
            let ids: Vec<GroupId> = groups.iter().map(|g| g.id).collect();
            let tabs: Vec<Tab> = w.tabs.iter().filter_map(|s| restored(&mut b, s, &ids)).collect();
            let pick = |i: Option<usize>| i.and_then(|i| tabs.iter().chain(&b.essentials).nth(i)).map(|t| t.id);
            let (active, split) = (pick(w.active).or(tabs.first().map(|t| t.id)), pick(w.split));
            let mut ws = Workspace { name: w.name.clone(), tabs, groups, active, split: split.filter(|s| Some(*s) != active) };
            ws.tidy();
            b.workspaces.push(ws);
        }
        if b.workspaces.is_empty() {
            b.workspaces.extend(["Personal", "Work", "Research"].map(Workspace::named));
        }
        b.active_workspace = session.active_workspace.min(b.workspaces.len() - 1);
        for i in 0..b.workspaces.len() {
            // (A pinned tab may be all that it showed.)
            if b.workspaces[i].active.is_none() {
                b.show_something(i, "oxide://newtab");
            }
        }
        if let Some(a) = b.workspace().active {
            b.activate(a);
        }
        if let Some(s) = b.workspace().split {
            b.ensure_loaded(s);
        }
        b
    }

    /// Changes that couldn't be saved now: they are the first the next time.
    pub fn keep_profile_changes(&mut self, mut changes: Vec<ProfileChange>) {
        const MOST: usize = 10_000;
        changes.append(&mut self.changes);
        // (Of too many, the oldest visits go.)
        let mut over = changes.len().saturating_sub(MOST);
        changes.retain(|c| {
            let goes = over > 0 && matches!(c, ProfileChange::Visit(_));
            over -= usize::from(goes);
            !goes
        });
        self.changes = changes;
    }

    /// Changes for the profile store since the last call.
    pub fn take_profile_changes(&mut self) -> Vec<ProfileChange> {
        std::mem::take(&mut self.changes)
    }

    pub fn is_bookmarked(&self, url: &str) -> bool {
        self.bookmarks.has(url)
    }

    /// Changes the bookmarks, here and in the profile. False if there was nothing to do.
    pub fn edit_bookmarks(&mut self, edit: Edit) -> bool {
        let done = self.bookmarks.apply(&edit, crate::profile::now_ms());
        if done {
            self.changes.push(ProfileChange::Marks(edit));
        }
        done
    }

    /// Forgets that the user was at these addresses.
    pub fn forget_visits(&mut self, urls: Vec<String>) {
        self.history.retain(|h| !urls.contains(&h.url));
        self.forget_closed_at(&urls);
        self.changes.push(ProfileChange::Forget(urls));
    }

    /// Forgets the visits of a day. (What else is in memory of it goes once the profile says
    /// what is left.)
    pub fn forget_day(&mut self, day: String) {
        // (Which addresses those are only the profile knows: all that was closed goes.)
        self.forget_closed();
        self.changes.push(ProfileChange::ForgetDay(day));
    }

    pub fn clear_history(&mut self) {
        self.history.clear();
        self.forget_closed();
        self.changes.push(ProfileChange::ClearHistory { since: None });
    }

    /// The id a restored tab got (tests and the UI's first frame).
    pub fn tab_ids(&self) -> Vec<TabId> {
        self.essentials.iter().chain(self.workspaces.iter().flat_map(|w| w.tabs.iter())).map(|t| t.id).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sessions_round_trip() {
        let mut b = Browser::with_demo_session();
        let id = b.open_tab("https://example.com/a");
        b.navigate(id, "https://example.com/b");
        b.go_back(id);
        let s = b.session();
        let r = Browser::from_session(s.clone(), Vec::new(), Default::default());
        assert_eq!(r.session(), s, "restoring and saving again is lossless");
        let restored = r.workspace().tabs.iter().find(|t| t.history.len() == 2).unwrap();
        assert_eq!(restored.url(), "https://example.com/a");
        assert!(restored.can_go_forward());
        // Groups map back to the right tabs.
        let docs = &r.workspaces[0].groups[0];
        assert_eq!(r.workspaces[0].tabs.iter().filter(|t| t.group == Some(docs.id)).count(), 3);
    }

    /// Pinned tabs that are alone in front, one of them beside the other.
    #[test]
    fn pinned_tabs_in_front_of_nothing_come_back() {
        let mut b = Browser::with_demo_session();
        let (one, two) = (b.essentials[0].id, b.essentials[1].id);
        b.close_others(one);
        b.workspace_mut().split = Some(two);
        let r = Browser::from_session(b.session(), Vec::new(), Default::default());
        let ws = r.workspace();
        assert!(ws.tabs.is_empty());
        assert_eq!((ws.active, ws.split), (Some(r.essentials[0].id), Some(r.essentials[1].id)));
        assert!(!matches!(r.essentials[1].load, crate::LoadState::Unloaded), "both are seen");
    }

    /// What was open isn't asked of anyone if the user starts with something else.
    #[test]
    fn forgotten_tabs_are_not_loaded() {
        let mut b = Browser::with_demo_session();
        let id = b.open_tab("https://secret.test/");
        b.activate(id);
        let s = b.session();
        let mut r = Browser::from_session(s.clone(), Vec::new(), Default::default());
        assert_eq!(r.pending.len(), 1);
        r.forget_tabs();
        assert!(r.take_load_requests().is_empty() && r.workspaces.iter().all(|w| w.tabs.is_empty() && w.active.is_none()));
        // A pinned tab that was shown loads when it is shown again.
        let mut r = Browser::from_session(s, Vec::new(), Default::default());
        let pinned = r.essentials[0].id;
        r.activate(pinned);
        r.forget_tabs();
        assert!(r.take_load_requests().is_empty());
        r.activate(pinned);
        assert_eq!(r.take_load_requests().len(), 1);
    }

    #[test]
    fn empty_sessions_get_a_new_tab_and_changes_are_queued() {
        let mut b = Browser::from_session(Session::default(), Vec::new(), Default::default());
        assert_eq!(b.workspace().tabs.len(), 1);
        assert_eq!(b.active_tab().unwrap().url(), "oxide://newtab");
        let add = Edit::Add { parent: crate::bookmarks::BAR, at: None, url: "https://servo.org".into(), title: "Servo".into() };
        assert!(b.edit_bookmarks(add));
        assert!(b.is_bookmarked("https://servo.org"));
        assert!(b.edit_bookmarks(Edit::Remove("https://servo.org".into())));
        assert!(!b.is_bookmarked("https://servo.org") && !b.edit_bookmarks(Edit::Remove("https://servo.org".into())));
        assert_eq!(b.take_profile_changes().len(), 2);
        assert!(b.take_profile_changes().is_empty());
    }
}
