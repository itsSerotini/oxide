//! Browser-process state and the page pipeline.
//!
//! [`Browser`] is the model the UI renders: workspaces, tabs, groups, history. Navigation
//! queues [`LoadRequest`]s that the UI hands to a [`loader::Loader`]; its
//! [`loader::LoadEvent`]s come back through [`Browser::apply_load_event`]. In Phase 5 the
//! loader moves into sandboxed renderer processes behind IPC.

pub mod image;
pub mod loader;
pub mod page;
pub mod ipc;
pub mod profile;
pub mod renderer;
pub mod sandbox;
pub mod script;
pub mod session;
pub mod watchdog;

pub use session::{ProfileChange, Session, SessionGroup, SessionTab, SessionWorkspace};

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub use oxide_net::{HttpsMode, SecurityState};

use crate::loader::LoadEvent;
use crate::page::{Page, PageError};

/// How long a background tab stays live before it is hibernated (document discarded,
/// history kept).
pub const HIBERNATE_AFTER: Duration = Duration::from_secs(10 * 60);

/// Where a tab's document is in its life cycle.
#[derive(Debug, Clone)]
pub enum LoadState {
    /// Not loaded: lazy session restore, hibernated, or an internal page.
    Unloaded,
    Loading { nav: u64, started: Instant, progress: f32 },
    Loaded(Arc<Page>),
    Failed(PageError),
}

/// A form submission's request body (POST navigations).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PostBody {
    pub content_type: String,
    pub body: Vec<u8>,
}

/// A navigation the UI should start on its loader.
#[derive(Debug, Clone)]
pub struct LoadRequest {
    pub tab: TabId,
    pub nav: u64,
    pub url: url::Url,
    /// Set for a POST form submission; `None` is a GET.
    pub post: Option<PostBody>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TabId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct GroupId(pub u64);

#[derive(Debug, Clone)]
pub struct Tab {
    pub id: TabId,
    pub title: String,
    pub history: Vec<String>,
    pub cursor: usize,
    pub group: Option<GroupId>,
    pub audible: bool,
    pub muted: bool,
    pub hibernated: bool,
    pub last_active: Instant,
    pub load: LoadState,
    /// Id of the tab's current navigation; events from older ones are ignored.
    pub nav: u64,
}

impl Tab {
    pub fn url(&self) -> &str {
        &self.history[self.cursor]
    }

    pub fn can_go_back(&self) -> bool {
        self.cursor > 0
    }

    pub fn can_go_forward(&self) -> bool {
        self.cursor + 1 < self.history.len()
    }

    pub fn security(&self) -> SecurityState {
        oxide_net::security_state_for(self.url())
    }

    /// Fraction of the load completed, or `None` when not loading.
    pub fn load_progress(&self) -> Option<f32> {
        match self.load {
            LoadState::Loading { progress, .. } => Some(progress),
            _ => None,
        }
    }

    pub fn page(&self) -> Option<&Arc<Page>> {
        match &self.load {
            LoadState::Loaded(p) => Some(p),
            _ => None,
        }
    }

    pub fn is_internal(&self) -> bool {
        self.url().starts_with("oxide://")
    }
}

#[derive(Debug, Clone)]
pub struct TabGroup {
    pub id: GroupId,
    pub name: String,
    pub collapsed: bool,
}

#[derive(Debug, Clone)]
pub struct Workspace {
    pub name: String,
    pub tabs: Vec<Tab>,
    pub groups: Vec<TabGroup>,
    pub active: Option<TabId>,
    /// Second tab shown side by side with `active` in split view.
    pub split: Option<TabId>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryEntry {
    pub url: String,
    pub title: String,
}

/// Everything the browser process knows about the session.
#[derive(Debug)]
pub struct Browser {
    /// Essentials: pinned across all workspaces.
    pub essentials: Vec<Tab>,
    pub workspaces: Vec<Workspace>,
    pub active_workspace: usize,
    pub history: Vec<HistoryEntry>,
    pub bookmarks: Vec<HistoryEntry>,
    pub https_mode: HttpsMode,
    next_id: u64,
    next_nav: u64,
    pending: Vec<LoadRequest>,
    /// History and bookmark changes for the profile store.
    changes: Vec<session::ProfileChange>,
    /// Tabs whose renderer stopped answering, with the navigation it was running.
    unresponsive: HashMap<TabId, u64>,
}

/// A title for a URL until the page itself provides one.
pub fn title_for_url(url: &str) -> String {
    match url {
        "oxide://newtab" => return "New Tab".into(),
        "oxide://tokens" => return "Design System".into(),
        "oxide://about" => return "About Oxide".into(),
        _ => {}
    }
    host_of(url).trim_start_matches("www.").to_string()
}

/// Host portion of a URL, without parsing beyond what the UI needs.
pub fn host_of(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    rest.split(['/', '?', '#']).next().unwrap_or(rest)
}

/// Turns omnibox input into a URL: keeps explicit URLs (the network layer applies the
/// HTTPS policy), assumes https for bare hosts, and sends anything else to search.
pub fn resolve_input(input: &str) -> String {
    let s = input.trim();
    // `data:` URLs have no `//`, so they'd otherwise be taken for a host name.
    if s.contains("://") || s.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("data:")) {
        return s.to_string();
    }
    let looks_like_host = !s.contains(' ')
        && s.contains('.')
        && !s.starts_with('.')
        && !s.ends_with('.');
    if looks_like_host {
        format!("https://{s}")
    } else {
        let q: String = s
            .chars()
            .map(|c| if c == ' ' { '+' } else { c })
            .collect();
        format!("https://duckduckgo.com/?q={q}")
    }
}

impl Browser {
    /// A believable first-run session so the UI has something to show.
    pub fn with_demo_session() -> Self {
        let mut b = Browser {
            essentials: Vec::new(),
            workspaces: Vec::new(),
            active_workspace: 0,
            history: Vec::new(),
            bookmarks: Vec::new(),
            https_mode: HttpsMode::HttpsOnly,
            next_id: 1,
            next_nav: 1,
            pending: Vec::new(),
            changes: Vec::new(),
            unresponsive: HashMap::new(),
        };
        for url in [
            "https://github.com",
            "https://mail.proton.me",
            "https://calendar.google.com",
            "https://open.spotify.com",
        ] {
            let t = b.make_tab(url);
            b.essentials.push(t);
        }
        b.essentials[3].audible = true;

        let mut personal = Workspace {
            name: "Personal".into(),
            tabs: Vec::new(),
            groups: Vec::new(),
            active: None,
            split: None,
        };
        let docs = GroupId(b.bump());
        personal.groups.push(TabGroup { id: docs, name: "Rust docs".into(), collapsed: false });
        for (url, group) in [
            ("oxide://tokens", None),
            ("https://news.ycombinator.com", None),
            ("https://en.wikipedia.org/wiki/Oxide", None),
            ("https://doc.rust-lang.org/std/index.html", Some(docs)),
            ("https://docs.rs/wgpu/latest/wgpu", Some(docs)),
            ("https://servo.org/blog", Some(docs)),
            ("https://example.com", None),
        ] {
            let mut t = b.make_tab(url);
            t.group = group;
            personal.tabs.push(t);
        }
        personal.tabs[6].hibernated = true;
        personal.active = Some(personal.tabs[0].id);

        let mut work = Workspace {
            name: "Work".into(),
            tabs: Vec::new(),
            groups: Vec::new(),
            active: None,
            split: None,
        };
        for url in ["https://linear.app", "https://www.figma.com", "https://vercel.com/dashboard"] {
            let t = b.make_tab(url);
            work.tabs.push(t);
        }
        work.active = Some(work.tabs[0].id);

        let mut research = Workspace {
            name: "Research".into(),
            tabs: Vec::new(),
            groups: Vec::new(),
            active: None,
            split: None,
        };
        let t = b.make_tab("https://arxiv.org/list/cs.PL/recent");
        research.active = Some(t.id);
        research.tabs.push(t);

        b.workspaces = vec![personal, work, research];
        b.history = [
            ("https://html.spec.whatwg.org/multipage/parsing.html", "HTML Standard — Parsing"),
            ("https://www.w3.org/TR/css-flexbox-1/", "CSS Flexible Box Layout Module Level 1"),
            ("https://github.com/gfx-rs/wgpu", "gfx-rs/wgpu: Cross-platform graphics API"),
            ("https://lobste.rs", "Lobsters"),
            ("https://blog.rust-lang.org", "Rust Blog"),
            ("https://developer.mozilla.org/en-US/docs/Web/CSS/Cascade", "Introduction to the CSS cascade"),
        ]
        .into_iter()
        .map(|(u, t)| HistoryEntry { url: u.into(), title: t.into() })
        .collect();
        b.bookmarks = vec![
            HistoryEntry { url: "https://servo.org".into(), title: "Servo".into() },
            HistoryEntry { url: "https://wpt.fyi".into(), title: "Web Platform Tests dashboard".into() },
        ];
        b
    }

    fn bump(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    fn make_tab(&mut self, url: &str) -> Tab {
        Tab {
            id: TabId(self.bump()),
            title: title_for_url(url),
            history: vec![url.to_string()],
            cursor: 0,
            group: None,
            audible: false,
            muted: false,
            hibernated: false,
            last_active: Instant::now(),
            load: LoadState::Unloaded,
            nav: 0,
        }
    }

    /// Finds a tab in any workspace (load results can arrive after a workspace switch).
    fn tab_mut_any(&mut self, id: TabId) -> Option<&mut Tab> {
        self.essentials
            .iter_mut()
            .chain(self.workspaces.iter_mut().flat_map(|w| w.tabs.iter_mut()))
            .find(|t| t.id == id)
    }

    /// Queues a load of the tab's current URL (internal pages render natively).
    fn request_load(&mut self, id: TabId) {
        self.request_load_with(id, None);
    }

    fn request_load_with(&mut self, id: TabId, post: Option<PostBody>) {
        let nav = self.next_nav;
        let Some(t) = self.tab_mut(id) else { return };
        t.hibernated = false;
        if t.is_internal() {
            t.load = LoadState::Unloaded;
            return;
        }
        match url::Url::parse(t.url()) {
            Ok(url) => {
                t.load = LoadState::Loading { nav, started: Instant::now(), progress: 0.02 };
                t.nav = nav;
                self.next_nav += 1;
                self.pending.push(LoadRequest { tab: id, nav, url, post: post.clone() });
            }
            Err(e) => {
                t.load = LoadState::Failed(PageError::Net(oxide_net::NetError::InvalidUrl(e.to_string())));
            }
        }
    }

    /// Loads the tab if it has never been loaded (lazy restore) or was hibernated.
    fn ensure_loaded(&mut self, id: TabId) {
        let needs = self.tab(id).is_some_and(|t| !t.is_internal() && matches!(t.load, LoadState::Unloaded));
        if needs {
            self.request_load(id);
        }
    }

    /// Whether the tab's page stopped responding (and is still the page it was running).
    pub fn is_unresponsive(&self, id: TabId) -> bool {
        let Some(&nav) = self.unresponsive.get(&id) else { return false };
        self.essentials
            .iter()
            .chain(self.workspaces.iter().flat_map(|w| w.tabs.iter()))
            .find(|t| t.id == id)
            .is_some_and(|t| t.nav == nav && matches!(t.load, LoadState::Loaded(_)))
    }

    /// Navigations queued since the last call, for the UI to hand to its loader.
    pub fn take_load_requests(&mut self) -> Vec<LoadRequest> {
        std::mem::take(&mut self.pending)
    }

    /// Applies a loader event. Stale events (from a superseded navigation) are ignored.
    /// Returns whether anything changed.
    pub fn apply_load_event(&mut self, ev: LoadEvent) -> bool {
        match ev {
            LoadEvent::Progress { tab, nav, progress } => match self.tab_mut_any(tab) {
                Some(Tab { load: LoadState::Loading { nav: n, progress: p, .. }, .. }) if *n == nav => {
                    *p = p.max(progress);
                    true
                }
                _ => false,
            },
            LoadEvent::ImagesUpdated { tab, .. } => self.tab(tab).is_some() || self.essentials.iter().any(|t| t.id == tab),
            LoadEvent::Updated { tab, nav, page } => {
                let Some(t) = self.tab_mut_any(tab) else { return false };
                if t.nav != nav || !matches!(t.load, LoadState::Loaded(_)) {
                    return false;
                }
                // `document.title = …` and `history.pushState` show up here.
                if let Some(title) = &page.title {
                    t.title = title.clone();
                }
                t.history[t.cursor] = page.url.to_string();
                t.load = LoadState::Loaded(page);
                true
            }
            LoadEvent::Navigate { tab, nav, url, post } => {
                if self.tab_mut_any(tab).is_none_or(|t| t.nav != nav) {
                    return false;
                }
                self.navigate_with(tab, &url, post);
                true
            }
            LoadEvent::Crashed { tab, nav, reason } => {
                let Some(t) = self.tab_mut_any(tab) else { return false };
                if t.nav != nav {
                    return false;
                }
                t.load = LoadState::Failed(PageError::Crashed(format!(
                    "The process running this page stopped ({reason}). Reload to try again."
                )));
                true
            }
            LoadEvent::Unresponsive { tab, nav, unresponsive } => {
                if self.tab_mut_any(tab).is_none_or(|t| t.nav != nav) {
                    return false;
                }
                if unresponsive {
                    self.unresponsive.insert(tab, nav).is_none()
                } else {
                    self.unresponsive.remove(&tab).is_some()
                }
            }
            LoadEvent::Hung { tab, nav, by_user } => {
                let Some(t) = self.tab_mut_any(tab) else { return false };
                if t.nav != nav {
                    return false;
                }
                t.load = LoadState::Failed(PageError::Stopped(if by_user {
                    "You stopped this page because a script kept it busy. Reload to try again.".into()
                } else {
                    "A script on this page kept it busy for too long, so Oxide stopped it. Reload to try again.".into()
                }));
                self.unresponsive.remove(&tab);
                true
            }
            LoadEvent::Done { tab, nav, result } => {
                let Some(t) = self.tab_mut_any(tab) else { return false };
                if !matches!(t.load, LoadState::Loading { nav: n, .. } if n == nav) {
                    return false;
                }
                let mut history_entry = None;
                match result {
                    Ok(page) => {
                        // Redirects: the history entry shows where we ended up.
                        let final_url = page.url.to_string();
                        t.history[t.cursor] = final_url.clone();
                        t.title = page.title.clone().unwrap_or_else(|| title_for_url(&final_url));
                        history_entry = Some(HistoryEntry { url: final_url, title: t.title.clone() });
                        t.load = LoadState::Loaded(page);
                    }
                    Err(e) => t.load = LoadState::Failed(e),
                }
                if let Some(h) = history_entry {
                    self.history.retain(|x| x.url != h.url);
                    self.history.insert(0, h.clone());
                    self.changes.push(session::ProfileChange::Visit(h));
                }
                true
            }
        }
    }

    /// Whether any visible tab is loading (drives the progress animation).
    pub fn is_loading(&self) -> bool {
        let ws = self.workspace();
        [ws.active, ws.split]
            .into_iter()
            .flatten()
            .filter_map(|id| self.tab(id))
            .any(|t| matches!(t.load, LoadState::Loading { .. }))
    }

    pub fn workspace(&self) -> &Workspace {
        &self.workspaces[self.active_workspace]
    }

    pub fn workspace_mut(&mut self) -> &mut Workspace {
        &mut self.workspaces[self.active_workspace]
    }

    pub fn tab(&self, id: TabId) -> Option<&Tab> {
        self.essentials
            .iter()
            .chain(self.workspace().tabs.iter())
            .find(|t| t.id == id)
    }

    pub fn tab_mut(&mut self, id: TabId) -> Option<&mut Tab> {
        let ws = self.active_workspace;
        self.essentials
            .iter_mut()
            .chain(self.workspaces[ws].tabs.iter_mut())
            .find(|t| t.id == id)
    }

    pub fn active_tab(&self) -> Option<&Tab> {
        self.workspace().active.and_then(|id| self.tab(id))
    }

    pub fn is_essential(&self, id: TabId) -> bool {
        self.essentials.iter().any(|t| t.id == id)
    }

    pub fn activate(&mut self, id: TabId) {
        let now = Instant::now();
        if let Some(t) = self.tab_mut(id) {
            t.last_active = now;
        }
        let ws = self.workspace_mut();
        if ws.split == Some(id) {
            ws.split = ws.active;
        }
        ws.active = Some(id);
        // Lazily restored and hibernated tabs load when first shown.
        self.ensure_loaded(id);
    }

    /// Opens `url` in a new tab after the active one and focuses it.
    pub fn open_tab(&mut self, url: &str) -> TabId {
        let mut tab = self.make_tab(url);
        let id = tab.id;
        let ws = self.workspace_mut();
        let at = ws
            .active
            .and_then(|a| ws.tabs.iter().position(|t| t.id == a))
            .map_or(ws.tabs.len(), |i| i + 1);
        // Inherit the group so tree-style ordering stays intact.
        tab.group = ws.tabs.get(at.wrapping_sub(1)).and_then(|t| t.group);
        ws.tabs.insert(at.min(ws.tabs.len()), tab);
        ws.active = Some(id);
        self.request_load(id);
        id
    }

    pub fn close_tab(&mut self, id: TabId) {
        if self.is_essential(id) {
            // Essentials never close; closing just deselects them.
            let ws = self.workspace_mut();
            if ws.active == Some(id) {
                ws.active = ws.tabs.first().map(|t| t.id);
            }
            return;
        }
        let ws = self.workspace_mut();
        let Some(i) = ws.tabs.iter().position(|t| t.id == id) else { return };
        ws.tabs.remove(i);
        if ws.split == Some(id) {
            ws.split = None;
        }
        if ws.active == Some(id) {
            ws.active = ws.split.take().or_else(|| {
                ws.tabs.get(i).or_else(|| ws.tabs.get(i.wrapping_sub(1))).map(|t| t.id)
            });
        }
    }

    pub fn navigate(&mut self, id: TabId, url: &str) {
        self.navigate_with(id, url, None);
    }

    /// Navigates with an optional POST body (form submission). History keeps the URL
    /// only: going back to it reloads it with GET.
    pub fn navigate_with(&mut self, id: TabId, url: &str, post: Option<PostBody>) {
        if let Some(t) = self.tab_mut(id) {
            t.history.truncate(t.cursor + 1);
            t.history.push(url.to_string());
            t.cursor += 1;
            t.title = title_for_url(url);
        }
        self.request_load_with(id, post);
    }

    pub fn go_back(&mut self, id: TabId) {
        if let Some(t) = self.tab_mut(id).filter(|t| t.can_go_back()) {
            t.cursor -= 1;
            t.title = title_for_url(t.url());
            self.request_load(id);
        }
    }

    pub fn go_forward(&mut self, id: TabId) {
        if let Some(t) = self.tab_mut(id).filter(|t| t.can_go_forward()) {
            t.cursor += 1;
            t.title = title_for_url(t.url());
            self.request_load(id);
        }
    }

    pub fn reload(&mut self, id: TabId) {
        self.request_load(id);
    }

    pub fn duplicate(&mut self, id: TabId) {
        if let Some(url) = self.tab(id).map(|t| t.url().to_string()) {
            self.open_tab(&url);
        }
    }

    pub fn toggle_split(&mut self) {
        let ws = self.workspace_mut();
        if ws.split.take().is_some() {
            return;
        }
        let Some(active) = ws.active else { return };
        // Pair with the neighbouring tab, preferring the next one.
        let i = ws.tabs.iter().position(|t| t.id == active);
        let other = match i {
            Some(i) => ws.tabs.get(i + 1).or_else(|| ws.tabs.get(i.wrapping_sub(1))),
            None => ws.tabs.first(),
        };
        ws.split = other.map(|t| t.id).filter(|&o| o != active);
    }

    pub fn toggle_group(&mut self, g: GroupId) {
        if let Some(group) = self.workspace_mut().groups.iter_mut().find(|x| x.id == g) {
            group.collapsed = !group.collapsed;
        }
    }

    pub fn switch_workspace(&mut self, index: usize) {
        if index < self.workspaces.len() {
            self.active_workspace = index;
            if let Some(a) = self.workspace().active {
                self.ensure_loaded(a);
            }
        }
    }

    /// Hibernates idle background tabs (drops their document, keeps history).
    /// Returns true while a visible tab is loading.
    pub fn tick(&mut self, now: Instant) -> bool {
        let ws = self.active_workspace;
        let visible = [self.workspaces[ws].active, self.workspaces[ws].split];
        for t in self.essentials.iter_mut().chain(self.workspaces[ws].tabs.iter_mut()) {
            if !visible.contains(&Some(t.id))
                && !t.audible
                && !t.hibernated
                && now.saturating_duration_since(t.last_active) > HIBERNATE_AFTER
            {
                t.hibernated = true;
                t.load = LoadState::Unloaded;
            }
        }
        self.is_loading()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_omnibox_input() {
        assert_eq!(resolve_input("example.com"), "https://example.com");
        assert_eq!(resolve_input("http://a.org/x"), "http://a.org/x");
        assert_eq!(resolve_input("rust wgpu"), "https://duckduckgo.com/?q=rust+wgpu");
        assert_eq!(resolve_input("oxide://tokens"), "oxide://tokens");
        assert_eq!(resolve_input("data:text/html,<p>hi</p>"), "data:text/html,<p>hi</p>");
    }

    #[test]
    fn host_and_title() {
        assert_eq!(host_of("https://www.figma.com/file/1"), "www.figma.com");
        assert_eq!(title_for_url("https://www.figma.com/file/1"), "figma.com");
    }

    #[test]
    fn open_close_keeps_a_sensible_active_tab() {
        let mut b = Browser::with_demo_session();
        let first = b.workspace().tabs[0].id;
        let new = b.open_tab("https://example.org");
        assert_eq!(b.workspace().active, Some(new));
        assert_eq!(b.workspace().tabs[1].id, new);
        b.close_tab(new);
        assert_eq!(b.workspace().active, Some(b.workspace().tabs[1].id));
        b.activate(first);
        b.close_tab(first);
        assert!(b.workspace().active.is_some());
    }

    #[test]
    fn back_forward() {
        let mut b = Browser::with_demo_session();
        let id = b.workspace().tabs[1].id;
        b.navigate(id, "https://a.test");
        b.navigate(id, "https://b.test");
        b.go_back(id);
        assert_eq!(b.tab(id).unwrap().url(), "https://a.test");
        b.go_forward(id);
        assert_eq!(b.tab(id).unwrap().url(), "https://b.test");
        assert!(!b.tab(id).unwrap().can_go_forward());
    }
}

#[cfg(test)]
mod load_tests {
    use super::*;
    use crate::loader::LoadEvent;

    #[test]
    fn navigation_queues_loads_and_stale_events_are_ignored() {
        let mut b = Browser::with_demo_session();
        let id = b.open_tab("https://example.org/");
        let reqs = b.take_load_requests();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].url.as_str(), "https://example.org/");
        let first_nav = reqs[0].nav;

        // A second navigation supersedes the first.
        b.navigate(id, "https://example.net/");
        let second = b.take_load_requests()[0].nav;
        assert!(!b.apply_load_event(LoadEvent::Progress { tab: id, nav: first_nav, progress: 0.5 }));
        assert!(b.apply_load_event(LoadEvent::Progress { tab: id, nav: second, progress: 0.5 }));
        assert_eq!(b.tab(id).unwrap().load_progress(), Some(0.5));

        let err = PageError::Net(oxide_net::NetError::Timeout);
        assert!(b.apply_load_event(LoadEvent::Done { tab: id, nav: second, result: Err(err.clone()) }));
        assert!(matches!(b.tab(id).unwrap().load, LoadState::Failed(ref e) if *e == err));
    }

    #[test]
    fn internal_pages_never_hit_the_network_and_lazy_tabs_load_on_activation() {
        let mut b = Browser::with_demo_session();
        b.open_tab("oxide://about");
        assert!(b.take_load_requests().is_empty());
        let hn = b.workspace().tabs.iter().find(|t| t.url().contains("ycombinator")).unwrap().id;
        assert!(matches!(b.tab(hn).unwrap().load, LoadState::Unloaded));
        b.activate(hn);
        assert_eq!(b.take_load_requests().len(), 1);
        b.activate(hn);
        assert!(b.take_load_requests().is_empty(), "already loading");
    }

    #[test]
    fn unresponsive_pages_are_flagged_per_navigation_and_stopped() {
        let mut b = Browser::with_demo_session();
        let id = b.open_tab("data:text/html,<p>hi</p>");
        let nav = b.take_load_requests()[0].nav;
        let url = url::Url::parse("data:text/html,<p>hi</p>").unwrap();
        let page = Arc::new(page::load_blocking(url, oxide_css::media::MediaContext::default()).unwrap());
        assert!(b.apply_load_event(LoadEvent::Done { tab: id, nav, result: Ok(page) }));

        assert!(!b.apply_load_event(LoadEvent::Unresponsive { tab: id, nav: nav + 99, unresponsive: true }), "stale");
        assert!(!b.is_unresponsive(id));
        assert!(b.apply_load_event(LoadEvent::Unresponsive { tab: id, nav, unresponsive: true }));
        assert!(b.is_unresponsive(id));
        assert!(b.apply_load_event(LoadEvent::Unresponsive { tab: id, nav, unresponsive: false }));
        assert!(!b.is_unresponsive(id));

        // Flagged, then a new navigation: the old flag no longer applies.
        assert!(b.apply_load_event(LoadEvent::Unresponsive { tab: id, nav, unresponsive: true }));
        assert!(b.apply_load_event(LoadEvent::Hung { tab: id, nav, by_user: true }));
        assert!(!b.is_unresponsive(id));
        let tab = b.tab(id).unwrap();
        assert!(matches!(&tab.load, LoadState::Failed(e @ PageError::Stopped(_)) if e.title() == "This page stopped responding"));
        b.reload(id);
        assert!(!b.is_unresponsive(id));
    }
}
