//! Runs page loads on a Tokio runtime and reports back to the UI thread through a channel
//! plus a wake callback (the UI's event-loop proxy). One in-flight load per tab: starting
//! a new navigation aborts the previous one.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};

use oxide_css::media::MediaContext;
use oxide_html::NodeId;
use oxide_net::{HttpsMode, NetClient};
use tokio::runtime::Runtime;
use tokio::task::AbortHandle;
use url::Url;

use crate::TabId;
use crate::devtools::{ConsoleSource, SharedLog, TabLog};
use crate::guard::Queued;
use crate::page::{FrameLoad, Page, PageError};
use crate::script::{HostMsg, ScriptHandle};
use crate::watchdog::WatchdogConfig;

#[derive(Debug)]
pub enum LoadEvent {
    /// The page `(tab, nav)` leads to an address another program opens ([`crate::external`]).
    External {
        tab: TabId,
        nav: u64,
        url: String,
    },
    Progress {
        tab: TabId,
        nav: u64,
        progress: f32,
    },
    Done {
        tab: TabId,
        nav: u64,
        result: Result<Arc<Page>, PageError>,
    },
    /// More of the page's images have been decoded.
    ImagesUpdated {
        tab: TabId,
        nav: u64,
    },
    /// Scripts changed the DOM: a restyled snapshot replaces the tab's page.
    Updated {
        tab: TabId,
        nav: u64,
        page: Arc<Page>,
    },
    /// A script (or a link click it handled) asked to navigate the tab.
    Navigate {
        tab: TabId,
        nav: u64,
        url: String,
        post: Option<crate::PostBody>,
        /// In place of the current history entry (`location.replace()`).
        replace: bool,
        /// The `sandbox` attribute its frame's element has by now, if known.
        sandbox: Option<String>,
    },
    /// The page wants to show something in another window: a frame, or a tab (the UI opens a
    /// new one only right after the user did something). See [`oxide_js::OpenTab`].
    OpenTab {
        tab: TabId,
        nav: u64,
        url: String,
        target: String,
        window: u32,
        post: Option<crate::PostBody>,
        /// It comes from a frame that may not save files.
        no_downloads: bool,
    },
    /// The page wants to save what is at an address of its own origin (checked by the
    /// broker) under a name of its choice.
    Download {
        tab: TabId,
        nav: u64,
        url: Url,
        name: String,
    },
    /// The page wants to save something it made.
    SaveData {
        tab: TabId,
        nav: u64,
        name: String,
        mime: String,
        data: Vec<u8>,
    },
    /// The user asked for a menu on a link or a picture of the page.
    Menu {
        tab: TabId,
        nav: u64,
        link: Option<Url>,
        image: Option<Url>,
    },
    /// A page added, changed or moved to a history entry (addresses checked by the broker).
    History {
        tab: TabId,
        nav: u64,
        change: oxide_js::HistoryChange,
    },
    /// The page's renderer process died: the tab shows a crash page.
    Crashed {
        tab: TabId,
        nav: u64,
        reason: String,
    },
    /// The page's renderer stopped answering (`true`) or answers again (`false`); see
    /// [`crate::watchdog`]. The UI offers to wait or to stop it.
    Unresponsive {
        tab: TabId,
        nav: u64,
        unresponsive: bool,
    },
    /// The page asked to be scrolled to this position (`scrollTo`, `scrollIntoView`).
    ScrollTo {
        tab: TabId,
        nav: u64,
        x: f32,
        y: f32,
        smooth: bool,
    },
    /// What the page wants of the window that shows it (checked by the broker).
    Pointer {
        tab: TabId,
        nav: u64,
        ask: crate::script::PointerAsk,
    },
    /// The renderer was stopped because it hung: by the watchdog, or `by_user` choosing
    /// *Stop*. The tab shows the stopped page.
    Hung {
        tab: TabId,
        nav: u64,
        by_user: bool,
    },
    /// The page wants an element shown fullscreen (`on`), or left fullscreen. The UI only
    /// enters it right after the user interacted with that page.
    Fullscreen {
        tab: TabId,
        nav: u64,
        on: bool,
    },
    /// The page wants `text` on the clipboard (the user copied or cut). The UI only
    /// honours it right after the user asked to copy in that page.
    Copy {
        tab: TabId,
        nav: u64,
        text: String,
    },
    /// The page wants something that takes a click, or the user's yes. The UI decides
    /// (checked by the broker: none of it is too long).
    Site {
        tab: TabId,
        nav: u64,
        ask: oxide_js::SiteAsk,
    },
    /// The page asks to show the picker of a control (see [`crate::page::Control`]). The UI does so only as the user acts in that page.
    OpenPicker {
        tab: TabId,
        nav: u64,
        node: oxide_html::NodeId,
    },
    /// What is wrong with a field of a form that wasn't sent.
    Complain {
        tab: TabId,
        nav: u64,
        node: oxide_html::NodeId,
        text: String,
    },
    /// The page wants something else of a window.
    TellWindow {
        tab: TabId,
        nav: u64,
        target: oxide_js::MessageTarget,
        ask: oxide_js::WindowAsk,
    },
    /// The page posted a message to another window; [`crate::frames::FrameTree::route_message`]
    /// delivers it.
    PostMessage {
        tab: TabId,
        nav: u64,
        target: oxide_js::MessageTarget,
        data: String,
        target_origin: String,
    },
}

pub type Waker = Arc<dyn Fn() + Send + Sync>;

/// Tells the tab when its load ends in a panic, which would otherwise go on forever.
struct Unfinished {
    tab: TabId,
    nav: u64,
    tx: Sender<Queued>,
    wake: Waker,
}

impl Drop for Unfinished {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let result = Err(PageError::Crashed("Oxide couldn't process this page. Reload to try again.".into()));
            let _ = self.tx.send((LoadEvent::Done { tab: self.tab, nav: self.nav, result }, None));
            (self.wake)();
        }
    }
}

pub struct Loader {
    private: bool,
    rt: Runtime,
    net: NetClient,
    tx: Sender<Queued>,
    rx: Receiver<Queued>,
    wake: Waker,
    tasks: HashMap<TabId, AbortHandle>,
    /// One renderer (thread or process) per loaded tab.
    hosts: HashMap<TabId, ScriptHandle>,
    /// Each frame's current load: its navigation, and the element that shows it (with the
    /// tab or frame whose document that is in).
    places: HashMap<TabId, (u64, (TabId, NodeId))>,
    renderer: crate::script::RendererMode,
    /// What loads now get as their `history.state`, if they turn out to be its origin's.
    states: HashMap<TabId, (u64, crate::HeldState)>,
    /// Tabs that pages opened, and what those call them: their pages have an `opener`.
    pub(crate) opened: HashMap<TabId, String>,
    /// Sandbox job holding every renderer process (created on first use).
    job: Option<crate::sandbox::Job>,
    watchdog: WatchdogConfig,
    /// DevTools' console and network log, per tab.
    logs: HashMap<TabId, SharedLog>,
    /// The newest load of each tab and frame.
    newest: HashMap<TabId, u64>,
    /// Those of the pages that are still there while another loads in their tab.
    old_logs: HashMap<TabId, SharedLog>,
    /// Every origin's `localStorage` (persisted in the profile).
    storage: Arc<crate::storage::LocalStorage>,
    site_data: Arc<crate::sitedata::SiteData>,
    downloads: crate::downloads::Downloads,
}

impl Loader {
    pub fn new(mode: HttpsMode, wake: Waker) -> std::io::Result<Self> {
        Self::with_profile(mode, wake, None)
    }

    /// Like [`Loader::new`]; with a profile folder, cookies and the HTTP cache persist.
    pub fn with_profile(mode: HttpsMode, wake: Waker, profile: Option<&std::path::Path>) -> std::io::Result<Self> {
        Self::made(mode, wake, profile, false)
    }

    /// For a private window: nothing of what pages do or keep is ever written to the disk.
    /// (Files the user saves are, without the address they came from.)
    pub fn private(mode: HttpsMode, wake: Waker) -> std::io::Result<Self> {
        Self::made(mode, wake, None, true)
    }

    fn made(mode: HttpsMode, wake: Waker, profile: Option<&std::path::Path>, private: bool) -> std::io::Result<Self> {
        oxide_css::style::start_threads();
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .max_blocking_threads(8)
            .thread_name("oxide-net")
            // Pages are parsed and styled here.
            .thread_stack_size(oxide_css::style::STACK_SIZE)
            .enable_all()
            .build()?;
        let net = {
            let _guard = rt.enter();
            NetClient::with_storage(mode, profile)
        };
        let storage = crate::storage::LocalStorage::open(profile.map(|p| p.join("Local Storage.db")).as_deref());
        let site_data = if private { crate::sitedata::SiteData::in_memory() } else { crate::sitedata::SiteData::open(profile) };
        let (tx, rx) = channel();
        let place = crate::downloads::default_dir();
        let downloads = crate::downloads::Downloads::new(place, net.clone(), rt.handle().clone(), wake.clone(), private);
        Ok(Self {
            private,
            rt,
            net,
            tx,
            rx,
            wake,
            tasks: HashMap::new(),
            hosts: HashMap::new(),
            places: HashMap::new(),
            renderer: crate::script::RendererMode::Thread,
            states: HashMap::new(),
            opened: HashMap::new(),
            job: None,
            watchdog: WatchdogConfig::default(),
            logs: HashMap::new(),
            newest: HashMap::new(),
            old_logs: HashMap::new(),
            storage,
            site_data,
            downloads,
        })
    }

    /// Hang-detection timings for renderers started from now on.
    pub fn set_watchdog(&mut self, config: WatchdogConfig) {
        self.watchdog = config;
    }

    /// The user's answer to an unresponsive page: keep waiting for it.
    pub fn wait_for(&self, tab: TabId) {
        if let Some(h) = self.hosts.get(&tab) {
            h.wait();
        }
    }

    /// The tab's DevTools log (console output and requests since it navigated).
    pub fn devtools_log(&self, tab: TabId) -> Option<SharedLog> {
        self.logs.get(&tab).cloned()
    }

    /// Runs `source` in the tab's page, as typed into the DevTools console. The input
    /// and, when it arrives, its value appear in the tab's log. False if the tab has no
    /// live page.
    pub fn eval(&self, tab: TabId, source: &str) -> bool {
        let Some(host) = self.hosts.get(&tab) else { return false };
        if let Some(log) = self.logs.get(&tab) {
            log.lock().console(oxide_js::LogLevel::Log, ConsoleSource::Input, source);
        }
        host.send(HostMsg::Eval(source.to_string()))
    }

    /// What the user wants of requests and pages from now on.
    pub fn set_policy(&self, policy: oxide_net::Policy) {
        if *self.net.policy() != policy {
            self.net.set_policy(policy);
            for h in self.hosts.values() {
                h.policy_changed(&self.net);
            }
        }
    }

    /// The size the tab's page is shown at; media queries and viewport units follow it.
    pub fn set_viewport(&self, tab: TabId, media: MediaContext) {
        if let Some(h) = self.hosts.get(&tab) {
            h.set_viewport(media);
        }
    }

    /// The user's answer to an unresponsive page: stop it.
    pub fn stop(&self, tab: TabId) {
        if let Some(h) = self.hosts.get(&tab) {
            h.stop();
        }
    }

    /// Runs pages in sandboxed renderer processes (`exe --renderer`) instead of threads.
    pub fn set_renderer(&mut self, mode: crate::script::RendererMode) {
        if matches!(mode, crate::script::RendererMode::Process { .. }) && self.job.is_none() {
            self.job = crate::sandbox::Job::new();
        }
        if let crate::script::RendererMode::Process { exe } = &mode {
            crate::code::compile_with(exe.clone());
        }
        self.renderer = mode;
    }

    /// The renderer process id of a tab's page (multi-process mode).
    pub fn renderer_pid(&self, tab: TabId) -> Option<u32> {
        self.hosts.get(&tab).and_then(|h| h.pid())
    }

    /// Deletes what every site keeps: `localStorage`, databases and caches ("Clear browsing
    /// data", with cookies).
    pub fn clear_site_data(&self) {
        self.storage.clear_all();
        self.site_data.clear_since(None);
    }

    /// Deletes what sites changed at or after `since`.
    pub fn clear_site_data_since(&self, since: std::time::SystemTime) {
        self.storage.clear_since(since);
        self.site_data.clear_since(Some(since));
    }

    /// [`Self::clear_site_data`] or [`Self::clear_site_data_since`], when the browser is about to
    /// end: databases are gone when it returns, if that doesn't take too long.
    pub fn clear_site_data_now(&self, since: Option<std::time::SystemTime>) {
        match since {
            Some(t) => self.storage.clear_since(t),
            None => self.storage.clear_all(),
        }
        self.site_data.clear_now(since, std::time::Duration::from_secs(5));
    }

    /// Deletes all that one site keeps, cookies too, and what others keep within its pages.
    pub fn clear_site(&self, site: &str) {
        self.net.clear_cookies_of(site, false);
        self.storage.clear_site(site);
        self.site_data.clear_site(site);
    }

    /// Another window has done so.
    pub fn site_was_cleared(&self, site: &str) {
        self.net.clear_cookies_of(site, true);
        self.storage.read_again();
        self.site_data.look();
    }

    /// Another window has deleted cookies, and what sites keep. (It did so on the disk, where
    /// there may be newer ones by now.)
    pub fn site_data_was_cleared(&self, since: Option<std::time::SystemTime>) {
        self.net.cookies_were_cleared(since);
        self.storage.read_again();
        self.site_data.look();
    }

    /// Looks for new versions of Oxide from now on, as the user wishes, if this one does that.
    pub fn start_updates(&self, wishes: crate::updates::Wishes) -> crate::updates::Updates {
        let updates = crate::updates::Updates::new();
        updates.set_wishes(wishes);
        updates.start(self.rt.handle(), self.net.clone(), self.wake.clone());
        updates
    }

    /// Filters what pages request from now on, with the lists in `dir`, which are kept up
    /// to date there (a private window only reads them). `set` turns it off where the user
    /// did, before anything is asked for.
    pub fn start_filters(&mut self, dir: std::path::PathBuf, set: impl FnOnce(&oxide_net::filter::Filters)) -> oxide_net::filter::Filters {
        let filters = if self.private { oxide_net::filter::Filters::reader(dir) } else { oxide_net::filter::Filters::new(dir) };
        set(&filters);
        filters.start(self.rt.handle(), self.net.clone(), self.wake.clone());
        self.net = self.net.with_filters(filters.clone());
        filters
    }

    /// Where files are saved, instead of the user's folder for downloads. Before the first.
    pub fn save_downloads_in(&mut self, dir: std::path::PathBuf) {
        self.downloads =
            crate::downloads::Downloads::new(Some(dir), self.net.clone(), self.rt.handle().clone(), self.wake.clone(), self.private);
    }

    /// The files the user saves.
    pub fn downloads(&self) -> &crate::downloads::Downloads {
        &self.downloads
    }

    pub fn net(&self) -> &NetClient {
        &self.net
    }

    pub fn start(&mut self, tab: TabId, nav: u64, url: Url, media: MediaContext) {
        self.start_with(tab, nav, url, None, None, media);
    }

    /// Starts a load; `post` makes it a POST form submission, and `asked_by` is the site
    /// whose page wants it (`None`: the user).
    pub fn start_with(
        &mut self,
        tab: TabId,
        nav: u64,
        url: Url,
        post: Option<crate::PostBody>,
        asked_by: Option<String>,
        media: MediaContext,
    ) {
        if asked_by.is_none() {
            // The user takes it elsewhere: whoever opened it has no part in that.
            self.opened.remove(&tab);
        }
        self.start_inner(tab, nav, url, post, asked_by, None, media);
    }

    /// Loads a frame: `id` is the frame's own id (see [`crate::frames`]), `place` the
    /// parent and its `<iframe>` element. Requests and cookies are partitioned by the
    /// top-level page's URL.
    #[allow(clippy::too_many_arguments)]
    pub fn start_frame(
        &mut self,
        id: TabId,
        nav: u64,
        url: Url,
        post: Option<crate::PostBody>,
        load: FrameLoad,
        place: (TabId, NodeId),
        media: MediaContext,
    ) {
        self.start_inner(id, nav, url, post, None, Some(load), media);
        self.places.insert(id, (nav, place));
    }

    /// The entry that load `nav` is for has this state.
    pub fn with_state(&mut self, tab: TabId, nav: u64, state: Option<crate::HeldState>) {
        match state {
            Some(s) => self.states.insert(tab, (nav, s)),
            None => self.states.remove(&tab),
        };
    }

    /// Whether a page opened this tab, which may then close itself.
    pub fn was_opened(&self, tab: TabId) -> bool {
        self.opened.contains_key(&tab)
    }

    /// Whether a frame's document runs in its parent's renderer.
    pub fn is_attached(&self, id: TabId) -> bool {
        self.hosts.get(&id).is_some_and(|h| h.is_attached())
    }

    #[allow(clippy::too_many_arguments)]
    fn start_inner(
        &mut self,
        tab: TabId,
        nav: u64,
        url: Url,
        post: Option<crate::PostBody>,
        asked_by: Option<String>,
        frame: Option<FrameLoad>,
        media: MediaContext,
    ) {
        // The document it shows goes on until the next one arrives: what comes can be a file.
        let (host, log) = (self.hosts.remove(&tab), self.old_logs.remove(&tab).or_else(|| self.logs.remove(&tab)));
        self.cancel(tab);
        if let Some(h) = host {
            self.hosts.insert(tab, h);
            self.old_logs.extend(log.map(|l| (tab, l)));
        }
        // DevTools starts a fresh log with every navigation; the load task records its
        // requests (document, styles, images) into it.
        let log = TabLog::shared();
        let net = self.net.with_observer(crate::devtools::observer(&log));
        self.logs.insert(tab, log);
        self.newest.insert(tab, nav);
        let tx = self.tx.clone();
        let wake = self.wake.clone();
        let progress_tx = tx.clone();
        let progress_wake = wake.clone();
        let last = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let progress: Arc<dyn Fn(f32) + Send + Sync> = Arc::new(move |p: f32| {
            // Throttle to ~2% steps so a fast download doesn't flood the UI thread.
            let step = (p * 50.0) as u32;
            if last.swap(step, std::sync::atomic::Ordering::Relaxed) != step {
                let _ = progress_tx.send((LoadEvent::Progress { tab, nav, progress: p }, None));
                progress_wake();
            }
        });
        tracing::debug!(%url, ?tab, nav, "load start");
        let handle = self.rt.spawn(async move {
            let unfinished = Unfinished { tab, nav, tx: tx.clone(), wake: wake.clone() };
            let result = crate::page::load_page_with(&net, url, post, asked_by, frame, media, progress).await.map(Arc::new);
            // (Before the first layout, which says whether fonts are still to come.)
            let page = result.as_ref().ok().map(|p| (p.clone(), p.fonts.want(p)));
            let _ = tx.send((LoadEvent::Done { tab, nav, result }, None));
            drop(unfinished);
            wake();
            // Images stream in after the page is shown; repaint at most every 50 ms.
            if let Some((page, faces)) = page {
                let last = std::sync::Mutex::new(std::time::Instant::now() - std::time::Duration::from_secs(1));
                let (itx, iwake) = (tx.clone(), wake.clone());
                let notify = move || {
                    if let Ok(mut l) = last.lock()
                        && l.elapsed() >= std::time::Duration::from_millis(50)
                    {
                        *l = std::time::Instant::now();
                        let _ = itx.send((LoadEvent::ImagesUpdated { tab, nav }, None));
                        iwake();
                    }
                };
                // Fonts and images stream in together; each arrival relays the page out.
                let notify: Arc<dyn Fn() + Send + Sync> = Arc::new(notify);
                // (The last font isn't held back: scripts wait for the layout with it.)
                let (ftx, fwake, soon, fonts) = (tx.clone(), wake.clone(), notify.clone(), page.fonts.clone());
                let font_came = move || {
                    if fonts.are_coming() {
                        return soon();
                    }
                    let _ = ftx.send((LoadEvent::ImagesUpdated { tab, nav }, None));
                    fwake();
                };
                tokio::join!(
                    crate::fonts::load_faces(&net, &page, faces, &font_came),
                    crate::image::load_images(&net, page.clone(), notify.clone())
                );
                let _ = tx.send((LoadEvent::ImagesUpdated { tab, nav }, None));
                wake();
            }
        });
        self.tasks.insert(tab, handle.abort_handle());
    }

    pub fn cancel(&mut self, tab: TabId) {
        if let Some(h) = self.tasks.remove(&tab) {
            h.abort();
        }
        // Dropping the handle ends the tab's script thread.
        self.hosts.remove(&tab);
        self.places.remove(&tab);
        self.states.remove(&tab);
        self.logs.remove(&tab);
        self.old_logs.remove(&tab);
    }

    /// Sends a message to the tab's script thread. False if the page runs no scripts.
    pub fn send(&self, tab: TabId, msg: HostMsg) -> bool {
        self.hosts.get(&tab).is_some_and(|h| h.send(msg))
    }

    /// The script side of a tab's or frame's page.
    pub fn host(&self, tab: TabId) -> Option<&ScriptHandle> {
        self.hosts.get(&tab)
    }

    /// Whether the tab has a live page thread (every loaded page does).
    pub fn has_host(&self, tab: TabId) -> bool {
        self.hosts.contains_key(&tab)
    }

    /// The window couldn't show a page (its layout or painting panicked): its tab gets the
    /// crash page, like one whose process died.
    pub fn crash(&self, tab: TabId, nav: u64, reason: &str) {
        let _ = self.tx.send((LoadEvent::Crashed { tab, nav, reason: reason.to_string() }, None));
        (self.wake)();
    }

    /// Stops loads and script threads of tabs that are gone or hibernated.
    pub fn retain(&mut self, keep: impl Fn(TabId) -> bool) {
        let dead: Vec<TabId> = self.tasks.keys().chain(self.hosts.keys()).copied().filter(|t| !keep(*t)).collect();
        for t in dead {
            self.cancel(t);
        }
        self.newest.retain(|t, _| keep(*t));
    }

    /// Events that arrived since the last call. A finished load starts the page's
    /// script thread.
    pub fn drain(&mut self) -> Vec<LoadEvent> {
        // Tasks stay registered after `Done`: they keep loading images until replaced.
        let events: Vec<LoadEvent> = self.rx.try_iter().map(|(e, _)| e).collect();
        for e in &events {
            // A renderer that hangs, or sends what none of ours would, is stopped right away:
            // dropping its handle kills the process.
            if let LoadEvent::Hung { tab, nav, .. } | LoadEvent::Crashed { tab, nav, .. } = e
                && self.hosts.get(tab).is_some_and(|h| h.nav() == *nav)
            {
                self.hosts.remove(tab);
            }
            // One that was ready just as the next began: the tab is no longer its place.
            if let LoadEvent::Done { tab, nav, .. } = e
                && self.newest.get(tab) != Some(nav)
            {
                continue;
            }
            if let LoadEvent::Done { tab, result: Err(PageError::File(_)), .. } = e {
                if let Some(log) = self.old_logs.remove(tab) {
                    self.logs.insert(*tab, log);
                }
                continue;
            }
            if let LoadEvent::Done { tab, nav, result } = e {
                self.hosts.remove(tab);
                self.old_logs.remove(tab);
                let place = self.places.get(tab).filter(|(n, _)| n == nav).map(|(_, p)| *p);
                if let Ok(page) = result
                    && (place.is_some() || !crate::frames::is_frame(*tab))
                {
                    // Documents of one origin share a renderer, so that their scripts can
                    // use each other's objects. Any other gets one of its own.
                    let attach = place.and_then(|(parent, node)| Some((self.hosts.get(&parent)?, node)));
                    let attach = attach.filter(|(h, _)| h.principal().same(&page.principal));
                    let state = self.states.remove(tab).filter(|(n, s)| n == nav && s.is_for(page)).map(|(_, s)| s.json);
                    let log = self.logs.get(tab).cloned();
                    let net = log.as_ref().map_or_else(|| self.net.clone(), |l| self.net.with_observer(crate::devtools::observer(l)));
                    let host = crate::script::spawn(
                        page.clone(),
                        *tab,
                        *nav,
                        self.tx.clone(),
                        self.wake.clone(),
                        net,
                        self.rt.handle().clone(),
                        &self.renderer,
                        self.job.as_ref(),
                        self.watchdog,
                        log,
                        self.storage.clone(),
                        &self.site_data,
                        attach,
                        self.opened.get(tab).cloned(),
                        state.map(|s| s.to_string()),
                    );
                    if let Some(h) = host {
                        self.hosts.insert(*tab, h);
                    } else {
                        // Nobody decodes its pictures.
                        page.images.close();
                    }
                }
            }
        }
        events
    }
}
