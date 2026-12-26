//! Browser-process state and the page pipeline.
//!
//! [`Browser`] is the model the UI renders: workspaces, tabs, groups, history. Navigation
//! queues [`LoadRequest`]s that the UI hands to a [`loader::Loader`]; its
//! [`loader::LoadEvent`]s come back through [`Browser::apply_load_event`]. In Phase 5 the
//! loader moves into sandboxed renderer processes behind IPC.

pub mod arrange;
pub mod default_browser;
pub mod devtools;
pub mod downloads;
pub mod files;
pub mod fonts;
pub mod frames;
mod guard;
pub mod hiding;
pub mod image;
pub mod ipc;
pub mod loader;
pub mod media;
pub mod origin;
pub mod page;
pub mod picture;
pub mod profile;
pub mod renderer;
pub mod sampler;
pub mod sandbox;
pub mod script;
pub mod session;
pub mod storage;
pub mod svg;
pub mod updates;
pub mod watchdog;
pub mod windows;

pub use arrange::{GroupColor, Spot};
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
    Loading {
        nav: u64,
        started: Instant,
        progress: f32,
    },
    Loaded(Arc<Page>),
    Failed(PageError),
}

/// A form submission's request body (POST navigations).
#[derive(Debug, Clone)]
pub struct PostBody {
    pub content_type: String,
    pub body: oxide_net::upload::Upload,
}

/// A navigation the UI should start on its loader.
#[derive(Debug, Clone)]
pub struct LoadRequest {
    pub tab: TabId,
    pub nav: u64,
    pub url: url::Url,
    /// Set for a POST form submission; `None` is a GET.
    pub post: Option<PostBody>,
    /// The site whose page asks for it (`None`: the user).
    pub asked_by: Option<String>,
    /// How far down the page was when the user last saw this history entry.
    pub scroll: f32,
}

/// Whose a history entry is, for as long as its document is around.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Place {
    /// The navigation that loaded the document, and the document's number for the entry.
    pub nav: u64,
    pub entry: u32,
    pub scroll: f32,
    /// The site whose page led here (`None`: the user did). Coming back to it or loading
    /// it again is asking the same way.
    pub asked_by: Option<String>,
}

/// What a tab showed when a load began.
#[derive(Debug, Clone)]
pub struct Before {
    load: LoadState,
    nav: u64,
    title: String,
    history: Vec<String>,
    places: Vec<Place>,
    cursor: usize,
}

/// Entries a tab keeps; the oldest go first.
const MAX_HISTORY: usize = 100;
/// Visited pages the browser keeps at hand; the oldest go first.
const MAX_VISITED: usize = 50_000;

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
    /// One for each entry of `history` (missing ones are as the default).
    pub places: Vec<Place>,
    pub group: Option<GroupId>,
    pub audible: bool,
    pub muted: bool,
    pub hibernated: bool,
    pub last_active: Instant,
    pub load: LoadState,
    /// Id of the tab's current navigation; events from older ones are ignored.
    pub nav: u64,
    /// What it goes back to if the current load turns out to be a file to save.
    before: Option<Box<Before>>,
    /// The tab that was in front when this one opened: it is again if this one turns out to
    /// be for a file only.
    opener: Option<TabId>,
}

impl Tab {
    pub fn url(&self) -> &str {
        &self.history[self.cursor]
    }

    pub fn place(&self, i: usize) -> Place {
        self.places.get(i).cloned().unwrap_or_default()
    }

    /// Notes what the tab shows, as it is about to go elsewhere.
    fn note_before(&mut self) {
        // While something loads, what was there before that counts.
        if matches!(self.load, LoadState::Loading { .. }) {
            return;
        }
        // A sleeping tab has nothing to go back to.
        self.before = None;
        if matches!(self.load, LoadState::Unloaded) && !self.is_internal() {
            return;
        }
        self.before = Some(Box::new(Before {
            load: self.load.clone(),
            nav: self.nav,
            title: self.title.clone(),
            history: self.history.clone(),
            places: self.places.clone(),
            cursor: self.cursor,
        }));
    }

    fn place_mut(&mut self) -> &mut Place {
        self.places.resize(self.history.len(), Place::default());
        &mut self.places[self.cursor]
    }

    /// Adds an entry after the current one, in place of those that were there.
    fn push_entry(&mut self, url: &str, place: Place) {
        self.places.resize(self.history.len(), Place::default());
        self.history.truncate(self.cursor + 1);
        self.places.truncate(self.cursor + 1);
        self.history.push(url.to_string());
        self.places.push(place);
        if self.history.len() > MAX_HISTORY {
            self.history.remove(0);
            self.places.remove(0);
        }
        self.cursor = self.history.len() - 1;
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
    pub color: GroupColor,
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
    traversals: Vec<(TabId, u32)>,
    /// History and bookmark changes for the profile store.
    changes: Vec<session::ProfileChange>,
    /// Tabs whose renderer stopped answering, with the navigation it was running.
    unresponsive: HashMap<TabId, u64>,
    /// How long a tab in the background keeps its page (`None`: always).
    pub sleep_after: Option<std::time::Duration>,
}

/// Whether an address is one of Oxide's own pages, which only the user can open: no page
/// can lead to them, nor show one that looks as if it were at their address.
pub fn is_internal_url(url: &str) -> bool {
    url.trim_start().get(..6).is_some_and(|s| s.eq_ignore_ascii_case("oxide:"))
}

/// A title for a URL until the page itself provides one.
pub fn title_for_url(url: &str) -> String {
    match url {
        "oxide://newtab" => return "New Tab".into(),
        "oxide://tokens" => return "Design System".into(),
        "oxide://about" => return "About Oxide".into(),
        "oxide://blank" => return "Empty Page".into(),
        "oxide://settings" => return "Settings".into(),
        u if u.starts_with("oxide://settings/") => return "Settings".into(),
        _ => {}
    }
    site_name(url)
}

/// Whose page an address is, for the user to see: the server that is asked, with its port.
/// Neither a name before an `@` nor what a `data:` address says is one; an address without
/// a server is only called by its kind.
pub fn host_of(url: &str) -> String {
    let Ok(u) = url::Url::parse(url) else { return url.to_string() };
    match (u.scheme(), u.host_str()) {
        ("http" | "https" | "ws" | "wss" | "oxide", Some(host)) => match u.port() {
            Some(p) => format!("{host}:{p}"),
            None => host.to_string(),
        },
        ("about", _) => format!("about:{}", u.path()),
        (scheme, _) => format!("{scheme}:"),
    }
}

/// [`host_of`] without a `www.` nobody needs.
pub fn site_name(url: &str) -> String {
    let host = host_of(url);
    host.strip_prefix("www.").filter(|h| h.contains('.')).map(str::to_string).unwrap_or(host)
}

/// An address for the user to read: without a name and password, which could look like the
/// server.
pub fn shown_url(url: &str) -> std::borrow::Cow<'_, str> {
    match url::Url::parse(url) {
        Ok(mut u) if u.has_authority() && (!u.username().is_empty() || u.password().is_some()) => {
            let _ = (u.set_username(""), u.set_password(None));
            u.to_string().into()
        }
        _ => url.into(),
    }
}

/// The address that omnibox input is, if it is one: explicit URLs are kept (the network
/// layer applies the HTTPS policy), and bare hosts get https.
pub fn as_address(input: &str) -> Option<String> {
    let s = input.trim();
    // `data:` URLs have no `//`, so they'd otherwise be taken for a host name.
    if s.contains("://") || s.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("data:")) {
        return Some(s.to_string());
    }
    let looks_like_host = !s.contains(' ') && s.contains('.') && !s.starts_with('.') && !s.ends_with('.');
    looks_like_host.then(|| format!("https://{s}"))
}

/// [`as_address`], or a search for it (without a profile that says with what).
pub fn resolve_input(input: &str) -> String {
    as_address(input).unwrap_or_else(|| format!("https://duckduckgo.com/?q={}", oxide_net::form_encode(input.trim())))
}

impl Browser {
    /// A browser with all kinds of things in it, for tests and benches. Users never get it.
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
            traversals: Vec::new(),
            changes: Vec::new(),
            unresponsive: HashMap::new(),
            sleep_after: Some(HIBERNATE_AFTER),
        };
        for url in ["https://github.com", "https://mail.proton.me", "https://calendar.google.com", "https://open.spotify.com"] {
            let t = b.make_tab(url);
            b.essentials.push(t);
        }
        b.essentials[3].audible = true;

        let mut personal = Workspace::named("Personal");
        let docs = GroupId(b.bump());
        personal.groups.push(TabGroup { id: docs, name: "Rust docs".into(), color: GroupColor::Blue, collapsed: false });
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

        let mut work = Workspace::named("Work");
        for url in ["https://linear.app", "https://www.figma.com", "https://vercel.com/dashboard"] {
            let t = b.make_tab(url);
            work.tabs.push(t);
        }
        work.active = Some(work.tabs[0].id);

        let mut research = Workspace::named("Research");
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
            places: Vec::new(),
            group: None,
            audible: false,
            muted: false,
            hibernated: false,
            last_active: Instant::now(),
            load: LoadState::Unloaded,
            nav: 0,
            before: None,
            opener: None,
        }
    }

    /// Finds a tab in any workspace (load results can arrive after a workspace switch).
    fn tab_mut_any(&mut self, id: TabId) -> Option<&mut Tab> {
        self.essentials.iter_mut().chain(self.workspaces.iter_mut().flat_map(|w| w.tabs.iter_mut())).find(|t| t.id == id)
    }

    /// Queues a load of the tab's current URL (internal pages render natively).
    fn request_load(&mut self, id: TabId) {
        self.request_load_with(id, None);
    }

    fn request_load_with(&mut self, id: TabId, post: Option<PostBody>) {
        let nav = self.next_nav;
        // (A page goes on in a workspace that isn't shown.)
        let Some(t) = self.tab_mut_any(id) else { return };
        t.hibernated = false;
        if t.is_internal() {
            t.load = LoadState::Unloaded;
            t.before = None;
            // Nothing the page before still says is about this one.
            t.nav = nav;
            self.next_nav += 1;
            return;
        }
        match url::Url::parse(t.url()) {
            Ok(url) => {
                t.load = LoadState::Loading { nav, started: Instant::now(), progress: 0.02 };
                t.nav = nav;
                let place = t.place_mut();
                (place.nav, place.entry) = (nav, 0);
                let (scroll, asked_by) = (place.scroll, place.asked_by.clone());
                self.next_nav += 1;
                self.pending.push(LoadRequest { tab: id, nav, url, post, asked_by, scroll });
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

    /// History entries the user went to that the tab's page has itself, by the page's
    /// numbers: for the UI to tell the page.
    pub fn take_traversals(&mut self) -> Vec<(TabId, u32)> {
        std::mem::take(&mut self.traversals)
    }

    /// Notes how far down its page a tab is, for when the user comes back to the entry.
    pub fn note_scroll(&mut self, id: TabId, y: f32) {
        if let Some(t) = self.tab_mut(id).filter(|t| t.place(t.cursor).scroll != y) {
            t.place_mut().scroll = y;
        }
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
                if let Some(b) = t.before.as_mut().filter(|b| b.nav == nav && t.nav != nav && matches!(b.load, LoadState::Loaded(_))) {
                    b.load = LoadState::Loaded(page);
                    return false;
                }
                if t.nav != nav || !matches!(t.load, LoadState::Loaded(_)) {
                    return false;
                }
                // `document.title = …` shows up here; addresses come as `LoadEvent::History`.
                if let Some(title) = &page.title {
                    t.title = title.clone();
                }
                t.load = LoadState::Loaded(page);
                true
            }
            LoadEvent::Navigate { tab, nav, url, post, replace, .. } => {
                let Some(t) = self.tab_mut_any(tab).filter(|t| t.nav == nav && !is_internal_url(&url)) else { return false };
                let by = t.page().map(|p| p.site()).unwrap_or_default();
                if replace {
                    t.note_before();
                    t.place_mut().asked_by = Some(by);
                    let c = t.cursor;
                    t.history[c] = url;
                    t.title = title_for_url(t.url());
                    self.request_load_with(tab, post);
                } else {
                    self.navigate_with(tab, &url, post, Some(by));
                }
                true
            }
            LoadEvent::History { tab, nav, change } => {
                use oxide_js::HistoryChange as C;
                let Some(t) = self.tab_mut_any(tab).filter(|t| t.nav == nav) else { return false };
                let find = |t: &Tab, entry| (0..t.history.len()).find(|&i| (t.place(i).nav, t.place(i).entry) == (nav, entry));
                match change {
                    C::Push { url, entry } => {
                        // The page's own address, so of its own site.
                        let asked_by = t.page().map(|p| p.site());
                        t.push_entry(&url, Place { nav, entry, scroll: 0.0, asked_by });
                        let visit = HistoryEntry { url, title: t.title.clone() };
                        self.visited(visit);
                    }
                    C::Replace { url, entry } => match find(t, entry) {
                        Some(i) => t.history[i] = url,
                        None => return false,
                    },
                    C::At(entry) => match find(t, entry) {
                        Some(i) => t.cursor = i,
                        None => return false,
                    },
                    C::Go(by) => self.go(tab, by),
                }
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
                if unresponsive { self.unresponsive.insert(tab, nav).is_none() } else { self.unresponsive.remove(&tab).is_some() }
            }
            // Scrolling belongs to the window (`app.rs` handles it).
            // Handled by the UI (it owns scrolling and the frame tree).
            LoadEvent::ScrollTo { .. }
            | LoadEvent::Pointer { .. }
            | LoadEvent::PostMessage { .. }
            | LoadEvent::Copy { .. }
            | LoadEvent::OpenPicker { .. }
            | LoadEvent::OpenTab { .. }
            | LoadEvent::TellWindow { .. }
            | LoadEvent::Download { .. }
            | LoadEvent::SaveData { .. }
            | LoadEvent::Menu { .. }
            | LoadEvent::Fullscreen { .. } => false,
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
                let essential = self.is_essential(tab);
                let Some(t) = self.tab_mut_any(tab) else { return false };
                if !matches!(t.load, LoadState::Loading { nav: n, .. } if n == nav) {
                    return false;
                }
                let before = t.before.take();
                let mut history_entry = None;
                match result {
                    // Nothing to show: the tab is as it was, or closes if it was only for this.
                    Err(PageError::File(f)) => match before {
                        Some(b) => {
                            let Before { load, nav, title, history, places, cursor } = *b;
                            (t.load, t.nav, t.title) = (load, nav, title);
                            (t.history, t.places, t.cursor) = (history, places, cursor);
                        }
                        None if t.history.len() == 1 && !essential => self.close_tab_any(tab),
                        None => t.load = LoadState::Failed(PageError::File(f)),
                    },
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
                    self.visited(h);
                }
                true
            }
        }
    }

    fn visited(&mut self, mut h: HistoryEntry) {
        // Pages choose both: what is kept for good has limits.
        if h.url.len() > 8192 {
            return;
        }
        h.title = h.title.chars().take(1024).collect();
        self.history.retain(|x| x.url != h.url);
        self.history.insert(0, h.clone());
        self.history.truncate(MAX_VISITED);
        self.changes.push(session::ProfileChange::Visit(h));
    }

    /// Whether any visible tab is loading (drives the progress animation).
    pub fn is_loading(&self) -> bool {
        let ws = self.workspace();
        [ws.active, ws.split].into_iter().flatten().filter_map(|id| self.tab(id)).any(|t| matches!(t.load, LoadState::Loading { .. }))
    }

    pub fn workspace(&self) -> &Workspace {
        &self.workspaces[self.active_workspace]
    }

    pub fn workspace_mut(&mut self) -> &mut Workspace {
        &mut self.workspaces[self.active_workspace]
    }

    pub fn tab(&self, id: TabId) -> Option<&Tab> {
        self.essentials.iter().chain(self.workspace().tabs.iter()).find(|t| t.id == id)
    }

    pub fn tab_mut(&mut self, id: TabId) -> Option<&mut Tab> {
        let ws = self.active_workspace;
        self.essentials.iter_mut().chain(self.workspaces[ws].tabs.iter_mut()).find(|t| t.id == id)
    }

    /// Silences the pages of muted tabs, frames included, and lets the others be heard.
    pub fn apply_mute(&self, frames: &frames::FrameTree) {
        // Of every workspace: tabs play on in those not shown.
        let tabs = || self.essentials.iter().chain(self.workspaces.iter().flat_map(|w| &w.tabs));
        for t in tabs() {
            if let Some(p) = t.page() {
                p.players.set_muted(t.muted);
            }
        }
        for f in frames.all() {
            if let Some(p) = f.page() {
                p.players.set_muted(tabs().any(|t| t.id == f.root && t.muted));
            }
        }
    }

    /// Finds out which tabs play sound, frames included.
    pub fn hear(&mut self, frames: &frames::FrameTree) -> bool {
        let in_frames: std::collections::HashSet<TabId> =
            frames.all().filter(|f| f.page().is_some_and(|p| p.players.is_audible())).map(|f| f.root).collect();
        let mut changed = false;
        for t in self.essentials.iter_mut().chain(self.workspaces.iter_mut().flat_map(|w| &mut w.tabs)) {
            let audible = t.page().is_some_and(|p| p.players.is_audible()) || in_frames.contains(&t.id);
            changed |= std::mem::replace(&mut t.audible, audible) != audible;
        }
        changed
    }

    /// A tab of any workspace.
    pub fn tab_any(&self, id: TabId) -> Option<&Tab> {
        self.essentials.iter().chain(self.workspaces.iter().flat_map(|w| &w.tabs)).find(|t| t.id == id)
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
        self.open_tab_for(url, None)
    }

    /// Like [`Browser::open_tab`], for a page of the site `asked_by`.
    pub fn open_tab_for(&mut self, url: &str, asked_by: Option<String>) -> TabId {
        self.open_tab_with(url, None, asked_by)
    }

    /// And with what a form sends there.
    pub fn open_tab_with(&mut self, url: &str, post: Option<PostBody>, asked_by: Option<String>) -> TabId {
        let url = if asked_by.is_some() && is_internal_url(url) { "about:blank" } else { url };
        let mut tab = self.make_tab(url);
        tab.place_mut().asked_by = asked_by;
        let id = tab.id;
        let ws = self.workspace_mut();
        tab.opener = ws.active;
        let after = ws.active;
        self.put_after(tab, after);
        if let Some(r) = self.pending.iter_mut().rev().find(|r| r.tab == id) {
            r.post = post;
        }
        id
    }

    /// Puts a new tab after another, in its group, and in front.
    fn put_after(&mut self, mut tab: Tab, after: Option<TabId>) {
        let id = tab.id;
        let ws = self.workspace_mut();
        let i = after.and_then(|a| ws.tabs.iter().position(|t| t.id == a));
        tab.group = i.and_then(|i| ws.tabs[i].group);
        ws.tabs.insert(i.map_or(ws.tabs.len(), |i| i + 1), tab);
        ws.active = Some(id);
        self.request_load(id);
    }

    /// Closes a tab of any workspace.
    /// Closes a tab of any workspace.
    pub fn close_tab_any(&mut self, id: TabId) {
        let Some(i) = self.workspaces.iter().position(|w| w.tabs.iter().any(|t| t.id == id)) else { return };
        let shown = std::mem::replace(&mut self.active_workspace, i);
        let ws = self.workspace();
        let back = ws.tabs.iter().find(|t| t.id == id).and_then(|t| t.opener).filter(|_| ws.active == Some(id));
        self.close_tab(id);
        if let Some(o) = back.filter(|&o| self.is_essential(o) || self.workspace().tabs.iter().any(|t| t.id == o)) {
            self.workspace_mut().active = Some(o);
        }
        self.active_workspace = shown;
    }

    pub fn close_tab(&mut self, id: TabId) {
        if self.is_essential(id) {
            // Essentials never close; closing just deselects them.
            let ws = self.workspace_mut();
            if ws.active == Some(id) {
                ws.active = None;
                self.settle(None);
            }
            return;
        }
        let near = self.near(id);
        let ws = self.workspace_mut();
        ws.tabs.retain(|t| t.id != id);
        self.settle(near);
    }

    pub fn navigate(&mut self, id: TabId, url: &str) {
        self.navigate_with(id, url, None, None);
    }

    /// Navigates with an optional POST body (form submission). History keeps the URL
    /// only: going back to it reloads it with GET. `asked_by`: the site whose page wants
    /// it (`None`: the user).
    pub fn navigate_with(&mut self, id: TabId, url: &str, post: Option<PostBody>, asked_by: Option<String>) {
        if asked_by.is_some() && is_internal_url(url) {
            return;
        }
        if let Some(t) = self.tab_mut_any(id) {
            t.note_before();
            t.push_entry(url, Place { asked_by, ..Place::default() });
            t.title = title_for_url(url);
        }
        self.request_load_with(id, post);
    }

    pub fn go_back(&mut self, id: TabId) {
        self.go(id, -1);
    }

    /// Goes `by` entries forward (back if negative), if there are that many. An entry of the
    /// document that is showing isn't loaded: the page goes there itself.
    fn go(&mut self, id: TabId, by: i32) {
        let Some(t) = self.tab_mut_any(id) else { return };
        let Some(to) = t.cursor.checked_add_signed(by as isize).filter(|&i| i < t.history.len()) else { return };
        let place = t.place(to);
        if place.nav != t.nav || t.nav == 0 {
            t.note_before();
        }
        t.cursor = to;
        if place.nav == t.nav && t.nav != 0 && matches!(t.load, LoadState::Loaded(_)) {
            self.traversals.push((id, place.entry));
        } else {
            t.title = title_for_url(t.url());
            self.request_load(id);
        }
    }

    pub fn go_forward(&mut self, id: TabId) {
        self.go(id, 1);
    }

    pub fn reload(&mut self, id: TabId) {
        if let Some(t) = self.tab_mut(id) {
            t.note_before();
        }
        self.request_load(id);
    }

    pub fn duplicate(&mut self, id: TabId) {
        let Some((url, by)) = self.tab(id).map(|t| (t.url().to_string(), t.place(t.cursor).asked_by)) else { return };
        let mut tab = self.make_tab(&url);
        tab.place_mut().asked_by = by;
        self.put_after(tab, Some(id));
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
            // (The second one of a split may have gone to sleep.)
            for t in [self.workspace().active, self.workspace().split].into_iter().flatten() {
                self.ensure_loaded(t);
            }
        }
    }

    /// Hibernates idle background tabs (drops their document, keeps history).
    /// Returns true while a visible tab is loading.
    pub fn tick(&mut self, now: Instant) -> bool {
        let ws = self.active_workspace;
        let visible = [self.workspaces[ws].active, self.workspaces[ws].split];
        for t in self.essentials.iter_mut().chain(self.workspaces.iter_mut().flat_map(|w| w.tabs.iter_mut())) {
            if visible.contains(&Some(t.id)) {
                t.last_active = now;
            } else if !t.audible
                && !t.hibernated
                && !t.is_internal()
                && self.sleep_after.is_some_and(|after| now.saturating_duration_since(t.last_active) > after)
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
        assert_eq!(title_for_url("https://www.com/"), "www.com");
        assert_eq!(host_of("http://127.0.0.1:8080/x"), "127.0.0.1:8080");
        assert_eq!(host_of("oxide://settings/look"), "settings");
    }

    #[test]
    fn an_address_shows_whose_page_it_is() {
        for (url, host) in [
            ("https://bank.com@evil.test/", "evil.test"),
            ("https://bank.com:443%2f@evil.test/a", "evil.test"),
            ("https:\\\\evil.test\\@bank.com/", "evil.test"),
            ("https://evil.test?@bank.com/", "evil.test"),
            ("data:text/html,x://oxide:settings/", "data:"),
            ("data:text/html,x://bank.com/", "data:"),
            ("blob:https://bank.com/1", "blob:"),
            ("javascript://bank.com/", "javascript:"),
            ("oxides://settings/", "oxides:"),
            ("about:blank", "about:blank"),
        ] {
            assert_eq!(host_of(url), host, "{url}");
            assert_eq!(title_for_url(url), host, "{url}");
        }
        assert_eq!(shown_url("https://bank.com:x@evil.test/a?b"), "https://evil.test/a?b");
        assert_eq!(shown_url("https://a.test/@b"), "https://a.test/@b");
    }

    #[test]
    fn no_page_opens_a_page_of_the_browser() {
        let mut b = Browser::with_demo_session();
        let tab = b.open_tab("https://a.test/");
        for url in ["oxide://settings", " OXIDE://settings/privacy", "oxide:settings"] {
            b.navigate_with(tab, url, None, Some("a.test".into()));
            assert_eq!(b.tab(tab).unwrap().url(), "https://a.test/");
            let new = b.open_tab_for(url, Some("a.test".into()));
            assert_eq!(b.tab(new).unwrap().url(), "about:blank");
            let nav = b.tab(tab).unwrap().nav;
            for replace in [false, true] {
                b.activate(tab);
                let ev = LoadEvent::Navigate { tab, nav, url: url.into(), post: None, replace, sandbox: None };
                assert!(!b.apply_load_event(ev) && b.tab(tab).unwrap().url() == "https://a.test/");
            }
        }
        b.navigate(tab, "oxide://settings");
        assert_eq!(b.tab(tab).unwrap().title, "Settings", "the user can");
    }

    #[test]
    fn background_tabs_sleep_when_the_user_wants() {
        let mut b = Browser::with_demo_session();
        let later = Instant::now() + std::time::Duration::from_secs(3600);
        b.sleep_after = None;
        b.tick(later);
        assert!(!b.workspace().tabs[1].hibernated);
        b.sleep_after = Some(std::time::Duration::from_secs(1800));
        // One that plays music goes on, wherever it is.
        b.workspaces[1].tabs[1].audible = true;
        b.tick(later);
        assert!(b.workspace().tabs[1].hibernated && b.workspaces[1].tabs[2].hibernated);
        assert!(!b.workspaces[1].tabs[1].hibernated);
        // The one in front was looked at until now.
        let (front, other) = (b.workspace().tabs[0].id, b.workspace().tabs[2].id);
        b.navigate(front, "https://front.test/");
        b.activate(front);
        b.tick(later);
        b.activate(other);
        b.tick(later);
        assert!(!b.tab(front).unwrap().hibernated);
    }

    #[test]
    fn a_duplicate_is_beside_its_tab() {
        let mut b = Browser::with_demo_session();
        let tabs = &b.workspace().tabs;
        let (one, docs) = (tabs[3].id, tabs[3].group);
        b.duplicate(one);
        let copy = &b.workspace().tabs[4];
        assert_eq!((copy.url(), copy.group, b.workspace().active), ("https://doc.rust-lang.org/std/index.html", docs, Some(copy.id)));
        let pinned = b.essentials[0].id;
        b.duplicate(pinned);
        let last = b.workspace().tabs.last().unwrap();
        assert_eq!((last.url(), last.group), ("https://github.com", None));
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

    fn loaded(b: &mut Browser, id: TabId) -> u64 {
        let nav = b.take_load_requests().pop().expect("a load").nav;
        let url = url::Url::parse("data:text/html,<title>t</title>").unwrap();
        let mut page = page::load_blocking(url, Default::default()).unwrap();
        page.url = url::Url::parse(b.tab(id).unwrap().url()).unwrap();
        assert!(b.apply_load_event(LoadEvent::Done { tab: id, nav, result: Ok(Arc::new(page)) }));
        nav
    }

    #[test]
    fn a_pages_own_history_entries_are_steps_that_load_nothing() {
        use oxide_js::HistoryChange::{At, Go, Push, Replace};
        let mut b = Browser::with_demo_session();
        let id = b.open_tab("https://example.org/");
        loaded(&mut b, id);
        b.note_scroll(id, 700.0);
        b.navigate(id, "https://example.org/app");
        let nav = loaded(&mut b, id);
        let page = |b: &mut Browser, change| b.apply_load_event(LoadEvent::History { tab: id, nav, change });
        let at = |b: &Browser| b.tab(id).map(|t| (t.url()[19..].to_string(), t.cursor, t.history.len())).unwrap();
        assert!(page(&mut b, Push { url: "https://example.org/app/1".into(), entry: 1 }));
        assert!(page(&mut b, Push { url: "https://example.org/app/2".into(), entry: 2 }));
        assert!(page(&mut b, Replace { url: "https://example.org/app/two".into(), entry: 2 }));
        assert_eq!(at(&b), ("/app/two".into(), 3, 4));

        b.go_back(id);
        assert_eq!(at(&b), ("/app/1".into(), 2, 4));
        assert_eq!(b.take_traversals(), [(id, 1)], "the page goes there itself");
        assert!(b.take_load_requests().is_empty());
        // The page went by itself; then on from there.
        assert!(page(&mut b, At(0)));
        assert!(page(&mut b, Push { url: "https://example.org/app/3".into(), entry: 3 }));
        assert_eq!(at(&b), ("/app/3".into(), 2, 3));

        // Past its own entries: the page before is loaded, where the user had scrolled it to.
        assert!(page(&mut b, Go(-2)));
        assert_eq!(at(&b), ("/".into(), 0, 3));
        assert!(b.take_traversals().is_empty());
        let r = b.take_load_requests();
        assert_eq!((r.len(), r[0].url.path(), r[0].scroll), (1, "/", 700.0));
        assert!(!page(&mut b, Go(1)), "from the page that was left");
    }

    #[test]
    fn replacing_navigations_leave_no_step_behind() {
        let mut b = Browser::with_demo_session();
        let id = b.open_tab("https://example.org/");
        let nav = loaded(&mut b, id);
        let to = |url: &str, replace| LoadEvent::Navigate { tab: id, nav, url: url.into(), post: None, replace, sandbox: None };
        assert!(b.apply_load_event(to("https://example.org/b", true)));
        assert_eq!(b.tab(id).unwrap().history, ["https://example.org/b"]);
        assert_eq!(b.take_load_requests()[0].url.path(), "/b");
        for i in 0..150 {
            b.navigate(id, &format!("https://example.org/{i}"));
        }
        assert_eq!((b.tab(id).unwrap().history.len(), b.tab(id).unwrap().url()), (100, "https://example.org/149"));
    }

    /// Cookies depend on which site asks: coming back or loading again is no other way in.
    #[test]
    fn a_page_keeps_who_asked_for_it() {
        let mut b = Browser::with_demo_session();
        let asked = |b: &mut Browser| b.take_load_requests().pop().expect("a load").asked_by;
        let id = b.open_tab("https://a.example.org/");
        assert_eq!(asked(&mut b), None, "the user");
        let nav = b.tab(id).unwrap().nav;
        let page = |url: &str| {
            let doc = crate::page::load_blocking(url::Url::parse("data:text/html,x").unwrap(), Default::default()).unwrap();
            Arc::new(Page { principal: origin::Principal::of(&url::Url::parse(url).unwrap()), url: url::Url::parse(url).unwrap(), ..doc })
        };
        b.apply_load_event(LoadEvent::Done { tab: id, nav, result: Ok(page("https://a.example.org/")) });
        let to = |url: &str, nav| LoadEvent::Navigate { tab: id, nav, url: url.into(), post: None, replace: false, sandbox: None };
        assert!(b.apply_load_event(to("https://bank.test/pay", nav)));
        let by = Some("example.org".to_string());
        assert_eq!(asked(&mut b), by);
        b.reload(id);
        assert_eq!(asked(&mut b), by);
        b.duplicate(id);
        assert_eq!(asked(&mut b), by);
        b.activate(id);
        b.go_back(id);
        assert_eq!(asked(&mut b), None);
        b.go_forward(id);
        assert_eq!(asked(&mut b), by);
        b.navigate(id, "https://bank.test/pay");
        assert_eq!(asked(&mut b), None, "typed by the user");
        b.open_tab_for("https://bank.test/", by.clone());
        assert_eq!(asked(&mut b), by);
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

/// Whether the user has asked the system for less motion ("Animation effects" on Windows).
pub fn reduced_motion() -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{SPI_GETCLIENTAREAANIMATION, SystemParametersInfoW};
        let mut on: windows_sys::core::BOOL = 1;
        // SAFETY: this setting is one BOOL, which `on` has room for.
        let ok = unsafe { SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, (&raw mut on).cast(), 0) };
        ok != 0 && on == 0
    }
    #[cfg(not(windows))]
    false
}
