//! The browser side of a page: launches its renderer (a thread or a sandboxed process,
//! see [`crate::renderer`]) and brokers everything the renderer may not do itself.
//!
//! The broker thread, one per tab:
//! - restyles each [`FromPage::Update`] off the UI thread (full cascade after DOM
//!   changes, incremental after hover/focus/typing) and publishes a new [`Page`];
//! - performs the renderer's fetches and script loads on the shared Tokio runtime,
//!   enforcing CORS, and answers cookie reads, only ever for the page's own origin;
//! - turns script navigations into [`LoadEvent::Navigate`];
//! - reports a renderer that exits unexpectedly as [`LoadEvent::Crashed`];
//! - pings the renderer and reports or stops one that hangs ([`crate::watchdog`]).
//!
//! A frame of its parent's origin has a broker of its own too, but shares the parent's
//! renderer ([`Documents`]).
//!
//! Dropping the [`ScriptHandle`] closes the renderer.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use oxide_css::animate::{Restyled, Timeline, clock};
use oxide_css::container::Sizes;
use oxide_css::sheets::{SheetPart, same_sheets};
use oxide_css::{Restyler, StyleContext, Styles, Stylesheet};
use oxide_html::NodeId;
use oxide_js::{FetchHead, FetchResponse, LogLevel, Source};
pub use oxide_js::{FieldRow, KeyInput, MessageTarget, Modifiers, WindowAsk};
pub use oxide_js::{MAX_CLIP, Notice, NoticeEvent, Permit, Power, SiteAsk, SiteSaid, is_secure};
use oxide_net::preflight::{Allowed, Asked};
use oxide_net::upload::Upload;
use oxide_net::{Asker, CacheUse, Destination, Download, NetClient, Request};
use url::Url;

use crate::TabId;
use crate::asks::Asks;
use crate::devtools::{ConsoleSource, SharedLog};
use crate::files::Files;
pub use crate::guard::Queued;
use crate::guard::{Budget, Events, INBOUND, MAX_URL, Outbox, REQUESTS, Rate, Ticket};
use crate::ipc::{
    FetchRequest, FormPost, FromPage, MAX_FROM_PAGE, MotionUpdate, PageInit, PicturePixels, ToPage, frame, read_sized, write_frame,
};
pub use crate::ipc::{Hidden, HostMsg, PointerAsk};
use crate::loader::{LoadEvent, Waker};
use crate::origin::Principal;
use crate::page::{Page, fetch_script, fetch_script_text};
use crate::renderer::{Link, run_page};
use crate::sandbox::Job;
use crate::watchdog::{WatchAction, Watchdog, WatchdogConfig};

/// Where pages run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RendererMode {
    /// A thread in the browser process (tests, `OXIDE_SINGLE_PROCESS=1`).
    Thread,
    /// A sandboxed child process: `exe --renderer`.
    Process { exe: PathBuf },
}

impl RendererMode {
    /// Separate renderer processes (this executable with `--renderer`), unless
    /// `OXIDE_SINGLE_PROCESS` is set or the executable path is unknown.
    pub fn default_for_app() -> Self {
        if std::env::var_os("OXIDE_SINGLE_PROCESS").is_some() {
            return RendererMode::Thread;
        }
        std::env::current_exe().map_or(RendererMode::Thread, |exe| RendererMode::Process { exe })
    }
}

/// Sends input and replies to one document of a renderer.
#[derive(Clone)]
pub(crate) struct PageSender {
    /// The document's number in its renderer.
    doc: u64,
    to: Sink,
}

#[derive(Clone)]
enum Sink {
    Thread(Sender<(u64, ToPage)>),
    Process(Arc<Outbox>),
}

impl PageSender {
    /// Whether the renderer isn't far behind.
    pub(crate) fn has_room(&self) -> bool {
        match &self.to {
            Sink::Process(out) => out.has_room(),
            Sink::Thread(_) => true,
        }
    }

    pub(crate) fn send(&self, msg: ToPage) -> bool {
        match &self.to {
            Sink::Thread(tx) => match msg {
                // Thread renderers read cookies and the like directly.
                ToPage::Cookie(_) | ToPage::Script(..) | ToPage::FileRead(..) | ToPage::PictureRead(..) | ToPage::Sheet(..) => true,
                msg => tx.send((self.doc, msg)).is_ok(),
            },
            Sink::Process(out) => frame(&(self.doc, msg)).is_ok_and(|f| out.send(f)),
        }
    }
}

/// The documents of one renderer, by number: a page, and its same-origin frames.
#[derive(Default)]
struct Documents {
    routes: Mutex<HashMap<u64, Route>>,
    last: AtomicU64,
    /// What the user gave to them.
    files: Arc<Files>,
}

struct Route {
    broker: Sender<BrokerMsg>,
    /// A renderer thread's link for the document.
    link: Option<Arc<ThreadLink>>,
}

impl Documents {
    fn routes(&self) -> std::sync::MutexGuard<'_, HashMap<u64, Route>> {
        self.routes.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Hands a renderer's message to the broker of the document it is about. A renderer
    /// can only speak for documents it was given.
    fn deliver(&self, doc: u64, msg: FromPage, held: Option<Ticket>) {
        if let Some(r) = self.routes().get(&doc) {
            let _ = r.broker.send(BrokerMsg::Page(msg, held));
        }
    }
}

/// What a new size may change in the styles of a document.
struct Sized {
    /// Which document, with which sheets. (Weak: their places aren't used again.)
    of: (std::sync::Weak<oxide_html::Document>, std::sync::Weak<Vec<Stylesheet>>),
    /// The sheets of its components.
    shadow: Vec<Arc<Stylesheet>>,
    /// Whether anything is measured by the window.
    units: bool,
}

impl Sized {
    fn of(p: &Page, sheets: &[&Stylesheet]) -> Self {
        let shadow = oxide_css::style::sheets_in_shadow_trees(&p.document);
        let all: Vec<&Stylesheet> = sheets.iter().copied().chain(shadow.iter().map(|s| &**s)).collect();
        let units = oxide_css::dependence::uses_viewport_units(&all, &p.document);
        Self { of: (Arc::downgrade(&p.document), Arc::downgrade(&p.sheets)), shadow, units }
    }

    fn is_of(&self, p: &Page) -> bool {
        self.of.0.as_ptr() == Arc::as_ptr(&p.document) && self.of.1.as_ptr() == Arc::as_ptr(&p.sheets)
    }
}

/// What the user wants of documents of the origin of `url` on the page `top`.
fn wants(net: &NetClient, url: &Url, top: &Url) -> oxide_js::Wants {
    let p = net.policy();
    let autoplay = match p.autoplay_for(top) {
        oxide_net::Autoplay::Allow => oxide_js::Autoplay::Allow,
        oxide_net::Autoplay::Muted => oxide_js::Autoplay::Muted,
        oxide_net::Autoplay::Block => oxide_js::Autoplay::Block,
    };
    // (A frame of another site has the page's say in nothing: the user is asked for the site
    // they are on. The window looks at all the pages between them too.)
    let own = url.origin().is_tuple() && url.origin() == top.origin() && oxide_js::is_secure(url);
    let permit = |v: oxide_net::Permit| match v {
        _ if !own => oxide_js::Permit::Block,
        oxide_net::Permit::Ask => oxide_js::Permit::Ask,
        oxide_net::Permit::Allow => oxide_js::Permit::Allow,
        oxide_net::Permit::Block => oxide_js::Permit::Block,
    };
    let (notifications, clipboard) = p.permits_for(url);
    oxide_js::Wants {
        languages: p.languages.clone(),
        autoplay,
        no_data: !p.keeps_data(url, top),
        notifications: permit(notifications),
        clipboard: permit(clipboard),
    }
}

/// Owned by the loader; dropping it closes the page's renderer (or, for a frame that
/// shares its parent's, its document).
pub struct ScriptHandle {
    to_page: PageSender,
    /// The broker's inbox, for the user's answer to an unresponsive page.
    broker: Sender<BrokerMsg>,
    /// The navigation whose page this renderer runs.
    nav: u64,
    child: Option<crate::sandbox::Child>,
    closing: Arc<AtomicBool>,
    /// How often its page has sent something that isn't just a question.
    sent: Arc<AtomicU64>,
    /// Its page's parser-inserted scripts have run.
    ran: Arc<AtomicBool>,
    documents: Arc<Documents>,
    /// What brings it the scripts that weren't there when it started.
    forwarder: Option<tokio::task::AbortHandle>,
    /// Its pictures, which its renderer decodes.
    images: Arc<crate::image::ImageStore>,
    principal: Principal,
    /// The page the user is on.
    top: Url,
}

impl ScriptHandle {
    pub fn send(&self, msg: HostMsg) -> bool {
        if let HostMsg::Layout { geometry, .. } = &msg
            && (!geometry.containers.is_empty() || self.images.by_layout.load(Ordering::Relaxed))
        {
            let _ = self.broker.send(BrokerMsg::Containers(geometry.clone()));
        }
        self.to_page.send(ToPage::Host(msg))
    }

    /// Whether the scripts the page came with have run, which some may still be fetched for.
    pub fn scripts_ran(&self) -> bool {
        self.ran.load(Ordering::Relaxed)
    }

    /// How often the page has sent a form or another request with contents.
    pub fn sent(&self) -> u64 {
        self.sent.load(Ordering::Relaxed)
    }

    /// The user chose the files at `paths` for an `<input type=file>` (`None`: none, they
    /// closed the window).
    pub fn choose_files(&self, node: NodeId, paths: Option<Vec<PathBuf>>) {
        let _ = self.broker.send(BrokerMsg::Files(To::Input(node), paths));
    }

    /// The user dropped files on the page.
    pub fn drop_files(&self, node: Option<NodeId>, at: (f32, f32), paths: Vec<PathBuf>) {
        let _ = self.broker.send(BrokerMsg::Files(To::Page(node, at), Some(paths)));
    }

    /// The user chose to wait for an unresponsive page: the watchdog's clocks restart.
    pub fn wait(&self) {
        let _ = self.broker.send(BrokerMsg::Wait);
    }

    /// The user chose to stop an unresponsive page.
    pub fn stop(&self) {
        let _ = self.broker.send(BrokerMsg::Stop);
    }

    /// The viewport the page is shown in: the broker re-runs the cascade if a media
    /// query or viewport unit now resolves differently. The renderer hears of it from here,
    /// so that it does before it gets a layout of that size.
    pub fn set_viewport(&self, media: oxide_css::media::MediaContext) {
        self.send(HostMsg::Resize(media));
        let _ = self.broker.send(BrokerMsg::Viewport(media));
    }

    /// The user may want something else of pages now.
    pub fn policy_changed(&self, net: &NetClient) {
        self.send(HostMsg::Wants(wants(net, self.principal.url(), &self.top)));
    }

    /// The navigation whose page this renderer runs.
    pub fn nav(&self) -> u64 {
        self.nav
    }

    /// The document's origin.
    pub fn principal(&self) -> &Principal {
        &self.principal
    }

    /// Whether the document runs in its parent's renderer.
    pub fn is_attached(&self) -> bool {
        self.to_page.doc != 0
    }

    /// The renderer's process id (multi-process mode).
    pub fn pid(&self) -> Option<u32> {
        self.child.as_ref().map(|c| c.id())
    }
}

impl Drop for ScriptHandle {
    fn drop(&mut self) {
        // An exit we caused isn't a crash.
        self.closing.store(true, Ordering::SeqCst);
        self.images.close();
        // Nobody waits for its scripts: their fetches end.
        if let Some(f) = self.forwarder.take() {
            f.abort();
        }
        self.documents.routes().remove(&self.to_page.doc);
        self.documents.files.forget(self.to_page.doc);
        if self.is_attached() {
            self.to_page.send(ToPage::Close);
        }
        if let Some(mut c) = self.child.take() {
            c.kill();
            // Reap it off-thread so closing a tab never waits on the process.
            std::thread::spawn(move || {
                c.wait();
            });
        }
    }
}

/// What reaches the broker thread.
// Page messages dominate and are moved through a channel one at a time: boxing them would
// cost an allocation each for nothing.
#[allow(clippy::large_enum_variant)]
enum BrokerMsg {
    /// With its place among the renderer's messages that wait.
    Page(FromPage, Option<Ticket>),
    /// The renderer process ended without being asked to.
    Exited(String),
    /// The user's answer to an unresponsive page.
    Wait,
    Stop,
    /// A stylesheet this broker fetched has settled (it is in the page's store).
    SheetLoaded(String),
    /// The page's viewport changed size (or another media feature changed).
    Viewport(oxide_css::media::MediaContext),
    /// A layout says how large the containers in the page are, and its SVGs.
    Containers(Arc<oxide_layout::Geometry>),
    /// The user gave the page files (`None`: they chose none after all).
    Files(To, Option<Vec<PathBuf>>),
}

/// What files are for.
enum To {
    Input(NodeId),
    Page(Option<NodeId>, (f32, f32)),
}

/// A renderer thread's link: cookies straight from the jar, messages over a channel.
struct ThreadLink {
    tx: Mutex<Sender<BrokerMsg>>,
    documents: std::sync::Weak<Documents>,
    net: NetClient,
    rt: tokio::runtime::Handle,
    page: Principal,
    asker: Asker,
    sheets: Arc<oxide_css::sheets::SheetStore>,
    images: Arc<crate::image::ImageStore>,
    players: Arc<crate::media::MediaHub>,
}

impl Link for ThreadLink {
    fn send(&self, msg: FromPage) {
        let _ = self.tx.lock().unwrap_or_else(|e| e.into_inner()).send(BrokerMsg::Page(msg, None));
    }

    fn get_cookie(&self, url: &Url) -> String {
        if self.page.has(url) { self.net.document_cookie(url, &self.asker) } else { String::new() }
    }

    fn load_script(&self, url: &Url, module: bool, main: bool) -> Result<String, String> {
        self.rt.block_on(fetch_worker_script(&self.net, url, module, main, self.page.url(), &self.asker))
    }

    fn read_file(&self, file: oxide_js::FileId, start: u64, len: u64) -> Option<Vec<u8>> {
        self.documents.upgrade()?.files.read(file, start, len)
    }

    fn read_picture(&self, url: &str) -> Option<PicturePixels> {
        self.images.pixels(&self.players, url)
    }

    fn sheet_parts(&self, url: &str) -> Option<Arc<Vec<SheetPart>>> {
        self.sheets.parts(url)
    }

    fn for_document(&self, doc: u64) -> Option<Arc<dyn Link>> {
        let link = self.documents.upgrade()?.routes().get(&doc)?.link.clone()?;
        Some(link)
    }
}

/// The longest name of a window that a page may use.
const MAX_NAME: usize = 256;

/// An address that a page may show in a tab: nothing of the browser's own, and nothing that
/// passes for a page of its own making.
fn for_a_window(url: &str) -> Option<String> {
    let u = Url::parse(url).ok()?;
    (u.as_str() == "about:blank" || matches!(u.scheme(), "https" | "http") && u.as_str().len() <= MAX_URL).then(|| u.into())
}

/// Sends a page's renderer the scripts that weren't there yet when it started, as they come.
fn forward_scripts(page: &Page, to: PageSender, rt: &tokio::runtime::Handle) -> Option<tokio::task::AbortHandle> {
    let mut missing: std::collections::HashSet<usize> =
        page.scripts.iter().enumerate().filter(|(_, s)| s.source.is_none()).map(|(i, _)| i).collect();
    if missing.is_empty() {
        return None;
    }
    let arriving = page.coming.lock().unwrap_or_else(|e| e.into_inner()).take();
    let task = rt.spawn(async move {
        if let Some(mut arriving) = arriving {
            while !missing.is_empty() {
                let Some((index, source)) = arriving.recv().await else { break };
                missing.remove(&index);
                if !to.send(ToPage::Host(HostMsg::PageScript { index, source })) {
                    return;
                }
            }
        }
        // Nothing else is going to bring these, and no page waits for ever.
        for index in missing {
            to.send(ToPage::Host(HostMsg::PageScript { index, source: Err("not fetched".into()) }));
        }
    });
    Some(task.abort_handle())
}

/// Starts the renderer for `page` and its broker, which sends to `events`, or with `attach` has the renderer of the
/// parent run it too, for that `<iframe>` element of its document. `None` if that fails.
#[allow(clippy::too_many_arguments)]
pub fn spawn(
    page: Arc<Page>,
    tab: TabId,
    nav: u64,
    events: Sender<Queued>,
    wake: Waker,
    net: NetClient,
    rt: tokio::runtime::Handle,
    mode: &RendererMode,
    job: Option<&Job>,
    watchdog: WatchdogConfig,
    log: Option<SharedLog>,
    storage: Arc<crate::storage::LocalStorage>,
    site_data: &Arc<crate::sitedata::SiteData>,
    attach: Option<(&ScriptHandle, NodeId)>,
    opened: Option<String>,
    state: Option<String>,
) -> Option<ScriptHandle> {
    // The boundary between origins: checked here too, whatever the caller says.
    if attach.is_some_and(|(h, _)| !h.principal.same(&page.principal)) {
        return None;
    }
    // The page's `localStorage`, by the origin the browser knows it has.
    let storage_key = crate::storage::StorageKey::for_page(page.principal.url(), &page.asker.top);
    let wants = wants(&net, page.principal.url(), &page.asker.top);
    let init = PageInit {
        url: page.url.clone(),
        principal: page.principal.named_by().cloned(),
        base: page.loaded_from.clone(),
        no_scripts: page.no_scripts,
        depth: page.depth,
        opened,
        state,
        local_storage: storage_key.as_ref().filter(|_| !wants.no_data).map(|k| storage.items(k)),
        document: page.document.clone(),
        media: page.media,
        wants,
        scripts: page.scripts.clone(),
    };
    let (broker_tx, broker_rx) = channel::<BrokerMsg>();
    let closing = Arc::new(AtomicBool::new(false));
    let documents = attach.map_or_else(Arc::default, |(h, _)| h.documents.clone());
    let doc = if attach.is_some() { documents.last.fetch_add(1, Ordering::Relaxed) + 1 } else { 0 };
    let link = matches!(mode, RendererMode::Thread).then(|| {
        Arc::new(ThreadLink {
            tx: Mutex::new(broker_tx.clone()),
            documents: Arc::downgrade(&documents),
            net: net.clone(),
            rt: rt.clone(),
            page: page.principal.clone(),
            asker: page.asker.clone(),
            sheets: page.sheet_store.clone(),
            images: page.images.clone(),
            players: page.players.clone(),
        })
    });
    documents.routes().insert(doc, Route { broker: broker_tx.clone(), link: link.clone() });
    let (to_page, child) = match (attach, mode) {
        (Some((parent, node)), _) => {
            let to_page = PageSender { doc, to: parent.to_page.to.clone() };
            if !to_page.send(ToPage::Open { parent: parent.to_page.doc, node, init }) {
                documents.routes().remove(&doc);
                return None;
            }
            (to_page, None)
        }
        (None, RendererMode::Thread) => {
            let (host_tx, host_rx) = channel();
            let link = link?;
            std::thread::Builder::new()
                .name(format!("oxide-js-{}", tab.0))
                // Deeply recursive scripts need room; the engine also enforces a recursion limit.
                .stack_size(16 * 1024 * 1024)
                .spawn(move || run_page(init, host_rx, link))
                .ok()?;
            (PageSender { doc, to: Sink::Thread(host_tx) }, None)
        }
        (None, RendererMode::Process { exe }) => {
            let (sender, child) = launch(exe, &init, tab, broker_tx.clone(), &documents, closing.clone(), job)?;
            (sender, Some(child))
        }
    };
    let forwarder = forward_scripts(&page, to_page.clone(), &rt);
    let (principal, top, images) = (page.principal.clone(), page.asker.top.clone(), page.images.clone());
    images.open({
        let to_page = to_page.clone();
        move |job| {
            to_page.send(ToPage::Picture(job));
        }
    });
    let page_for_images = page.clone();
    let requests = Arc::new(tokio::sync::Semaphore::new(REQUESTS));
    let databases = storage_key.clone().map(|k| crate::asks::databases(site_data, k, to_page.clone()));
    let asks = Asks::new(
        to_page.clone(),
        net.clone(),
        rt.clone(),
        requests.clone(),
        documents.files.clone(),
        log.clone(),
        wake.clone(),
        &page,
        databases,
    );
    let sent = Arc::new(AtomicU64::new(0));
    let ran = Arc::new(AtomicBool::new(false));
    let broker = Broker {
        sent: sent.clone(),
        ran: ran.clone(),
        files: documents.files.clone(),
        me: broker_tx.clone(),
        sheets_requested: Default::default(),
        sheets_awaited: Default::default(),

        tab,
        nav,
        page,
        events: Events::new(events, closing.clone()),
        wake,
        net,
        rt,
        requests,
        asks,
        history: Rate::new(200, Duration::from_secs(10)),
        to_page: to_page.clone(),
        started: Instant::now(),
        watchdog: match mode {
            RendererMode::Thread => Watchdog::new(watchdog),
            RendererMode::Process { .. } => Watchdog::of_process(watchdog, Instant::now()),
        },
        closing: closing.clone(),
        log,
        sized: None,
        storage: storage.clone(),
        storage_key: storage_key.clone(),
        storage_id: NEXT_STORAGE_ID.fetch_add(1, Ordering::Relaxed),
        restyler: Restyler::default(),
        adopted: None,
        svgs: Default::default(),
        initial_images: crate::image::image_urls(&page_for_images).into_iter().collect(),
        images_requested: Default::default(),
        images_awaited: Default::default(),
        media_fetches: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        motion: Timeline::default(),
        updates: 0,
        watches: attach.is_none(),
        audible: false,
    };
    if let Some(key) = storage_key {
        let tx = broker.to_page.clone();
        storage.subscribe(
            broker.storage_id,
            key,
            Box::new(move |c| {
                tx.send(ToPage::Host(HostMsg::StorageChanged(c)));
            }),
        );
    }
    std::thread::Builder::new()
        .name(format!("oxide-broker-{}", tab.0))
        .stack_size(oxide_css::style::STACK_SIZE)
        .spawn(move || {
            // Whatever goes wrong with a page's content ends that page, not the browser.
            let (events, wake) = (broker.events.clone(), broker.wake.clone());
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| broker.run(broker_rx))).is_err() {
                let reason = "Oxide couldn't process it".to_string();
                events.send_now(LoadEvent::Crashed { tab, nav, reason });
                wake();
            }
        })
        .ok()?;
    Some(ScriptHandle { to_page, broker: broker_tx, nav, child, closing, sent, ran, documents, forwarder, images, principal, top })
}

/// Starts `exe --renderer`, sends it the page and pumps its messages to the broker.
fn launch(
    exe: &std::path::Path,
    init: &PageInit,
    tab: TabId,
    broker: Sender<BrokerMsg>,
    documents: &Arc<Documents>,
    closing: Arc<AtomicBool>,
    job: Option<&Job>,
) -> Option<(PageSender, crate::sandbox::Child)> {
    let mut child = match crate::sandbox::start(exe, &["--renderer"], job) {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!(exe = %exe.display(), error = %e, "couldn't start a renderer process");
            return None;
        }
    };
    let mut stdin = child.stdin.take()?;
    let mut stdout = child.stdout.take()?;
    if write_frame(&mut stdin, &(0u64, ToPage::Init(init.clone()))).is_err() {
        child.kill();
        return None;
    }
    let documents = documents.clone();
    let give_up = {
        let (broker, closing) = (broker.clone(), closing.clone());
        move || {
            if !closing.load(Ordering::SeqCst) {
                let _ = broker.send(BrokerMsg::Exited("the page's process stopped taking input".into()));
            }
        }
    };
    let out = Outbox::new(format!("oxide-renderer-in-{}", tab.0), stdin, give_up).ok()?;
    std::thread::Builder::new()
        .name(format!("oxide-renderer-out-{}", tab.0))
        .spawn(move || {
            let inbound = Budget::new(INBOUND);
            let reason = loop {
                match read_sized::<(u64, FromPage)>(&mut stdout, MAX_FROM_PAGE) {
                    // Even the smallest takes some memory, and work.
                    Ok(Some(((doc, m), size))) => match inbound.take(size + 1024, &closing) {
                        Some(held) => documents.deliver(doc, m, Some(held)),
                        None => return,
                    },
                    Ok(None) => break "the renderer process exited".to_string(),
                    Err(e) => break format!("the renderer sent a bad message ({e})"),
                }
            };
            if !closing.load(Ordering::SeqCst) {
                let _ = broker.send(BrokerMsg::Exited(reason));
            }
        })
        .ok()?;
    Some((PageSender { doc: 0, to: Sink::Process(Arc::new(out)) }, child))
}

struct Broker {
    /// See [`ScriptHandle::sent`].
    sent: Arc<AtomicU64>,
    ran: Arc<AtomicBool>,
    tab: TabId,
    /// The files the renderer's documents were given.
    files: Arc<Files>,
    /// This broker's own inbox, for work it finishes elsewhere.
    me: Sender<BrokerMsg>,
    /// Stylesheets fetched since the page loaded, and those a `<link>` waits to hear of.
    sheets_requested: std::collections::HashSet<String>,
    sheets_awaited: std::collections::HashSet<String>,

    nav: u64,
    /// The latest snapshot (sent or not): styles diff against it.
    page: Arc<Page>,
    events: Events,
    /// Lets so many requests run at a time.
    requests: Arc<tokio::sync::Semaphore>,
    /// What it and its workers ask of the network and their databases.
    asks: Asks,
    /// Changes to the tab's history, as many as other browsers take.
    history: Rate,
    wake: Waker,
    net: NetClient,
    rt: tokio::runtime::Handle,
    to_page: PageSender,
    started: Instant,
    watchdog: Watchdog,
    /// Set when the browser closed the page on purpose.
    closing: Arc<AtomicBool>,
    /// The tab's DevTools log (console output, blocked requests).
    log: Option<SharedLog>,
    /// What a new size may change in the styles of a document.
    sized: Option<Sized>,
    storage: Arc<crate::storage::LocalStorage>,
    /// Whose `localStorage` the page uses (`None`: an opaque origin).
    storage_key: Option<crate::storage::StorageKey>,
    /// This broker's subscription to storage changes.
    storage_id: u64,
    restyler: Restyler,
    /// How often the containers of a document had other sizes.
    adopted: Option<(std::sync::Weak<oxide_html::Document>, u32)>,
    /// What each inline <svg> was last rasterised from.
    svgs: crate::svg::SvgCache,
    /// Images the page loader fetches for the page as loaded.
    initial_images: std::collections::HashSet<String>,
    /// Images this broker fetches (scripts added them, or later snapshots show them).
    images_requested: std::collections::HashSet<String>,
    /// Images the page asked about that the page loader hasn't settled yet.
    images_awaited: std::collections::HashSet<String>,
    /// In-flight progressive media range fetches for this page (capped).
    media_fetches: Arc<std::sync::atomic::AtomicUsize>,
    /// The page's transitions and animations.
    motion: Timeline,
    /// How many updates the page has sent.
    updates: u64,
    /// Whether this broker watches the renderer: the page's own does, a frame's has nothing to.
    watches: bool,
    /// Whether the page played sound when the window last heard of it.
    audible: bool,
}

/// How often one document's containers may change their size while nothing else happens to
/// it (a window that is dragged, a side bar that slides in).
const MAX_ADOPTED: u32 = 500;
/// Longest console message kept.
const MAX_LOG: usize = 64 << 10;
/// Images one page may have the browser fetch (beyond those it loaded with).
const MAX_PAGE_IMAGES: usize = 2000;
/// Stylesheets one page may have the browser fetch (beyond those it loaded with).
const MAX_PAGE_SHEETS: usize = 1000;
/// Elements of one page the wheel waits for (their `wheel` listeners can cancel it).
const MAX_WHEEL_LISTENERS: usize = 1000;
/// Largest single byte range the broker will fetch for a progressive media element.
const MAX_MEDIA_FETCH: u64 = 4 << 20;
/// Maximum concurrent progressive media range fetches per page.
const MAX_MEDIA_CONCURRENT: usize = 16;

static NEXT_STORAGE_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

impl Drop for Broker {
    fn drop(&mut self) {
        self.storage.unsubscribe(self.storage_id);
    }
}

impl Broker {
    fn run(mut self, rx: Receiver<BrokerMsg>) {
        // Inline SVGs of the page as loaded (later snapshots draw theirs as they publish).
        let p = self.page.clone();
        // Animations the page as loaded runs.
        if self.move_on(None, &p.styles, &p.document, MotionUpdate::default()) {
            self.publish_motion();
        }
        self.draw_svgs(&p);
        // (Or the page as loaded, its document, styles and scripts, stays as long as this runs.)
        drop(p);
        let start = Instant::now();
        loop {
            // Wake up at least every watchdog tick, messages or not, and more often while
            // media plays (the renderer hears its clocks from here).
            let wait = if self.page.players.is_empty() {
                self.watchdog.poll_interval()
            } else {
                self.watchdog.poll_interval().min(Duration::from_millis(50))
            };
            // The page's `load` waits to hear of its first pictures.
            let wait = match self.images_awaited.is_empty() || start.elapsed() > Duration::from_secs(10) {
                true => wait,
                false => wait.min(Duration::from_millis(20)),
            };
            let wait = match self.motion.next_event() {
                Some(due) => wait.min(Duration::from_secs_f64((due - clock()).clamp(0.0, 3600.0))),
                None => wait,
            };
            let first = match rx.recv_timeout(wait) {
                Ok(m) => Some(m),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return,
            };
            if self.closing.load(Ordering::SeqCst) {
                return;
            }
            if let Some(first) = first
                && !self.run_batch(first, &rx)
            {
                return;
            }
            self.settle_awaited_images();
            self.page.images.tidy(clock());
            self.send_motion_events();
            for (player, epoch, time, playing) in self.page.players.due_reports() {
                self.to_page.send(ToPage::Host(HostMsg::MediaClock { player, epoch, time, playing }));
            }
            // The window shows which tabs play sound, those behind as well.
            let audible = self.page.players.is_audible();
            if std::mem::replace(&mut self.audible, audible) != audible {
                self.events.send(LoadEvent::ImagesUpdated { tab: self.tab, nav: self.nav });
                (self.wake)();
            }
            let action = if self.watches { self.watchdog.tick(Instant::now()) } else { WatchAction::None };
            match action {
                WatchAction::None => {}
                WatchAction::Ping(seq) => {
                    self.to_page.send(ToPage::Host(HostMsg::Ping(seq)));
                }
                WatchAction::Unresponsive => {
                    tracing::warn!(tab = self.tab.0, url = %self.page.url, "page stopped responding");
                    self.report_unresponsive(true);
                }
                WatchAction::Kill => {
                    tracing::warn!(tab = self.tab.0, url = %self.page.url, "stopping a page that stopped responding");
                    self.stop_hung(false);
                    return;
                }
            }
        }
    }

    /// The page shows image `url` (untrusted: any string). Answers at once if the image
    /// is settled, waits for the page loader if it's fetching it, else fetches it.
    fn load_image(&mut self, url: String) {
        // (As the browser itself would write it.)
        let parsed = oxide_css::srcset::Source::of_key(&url).filter(|(u, _)| matches!(u.scheme(), "http" | "https" | "data"));
        let Some(u) = parsed.map(|(u, cors)| oxide_css::srcset::Source::key(&u, cors)) else {
            self.to_page.send(ToPage::Host(HostMsg::ImageLoaded { url, size: None, pictures: 0 }));
            return;
        };
        if let Some(size) = self.page.images.outcome(&u) {
            let pictures = self.page.images.version();
            self.to_page.send(ToPage::Host(HostMsg::ImageLoaded { url, size, pictures }));
        } else if self.initial_images.contains(&u) {
            // Answered when the page loader settles it (`settle_awaited_images`).
            if self.images_awaited.len() < MAX_PAGE_IMAGES {
                self.images_awaited.insert(url);
            }
        } else {
            // An image already being fetched answers when it lands.
            self.fetch_image(u);
        }
    }

    /// Answers the page about images the page loader has settled since.
    fn settle_awaited_images(&mut self) {
        if self.images_awaited.is_empty() {
            return;
        }
        let images = self.page.images.clone();
        let mut settled = Vec::new();
        self.images_awaited.retain(|url| match images.outcome(url) {
            Some(size) => {
                settled.push(HostMsg::ImageLoaded { url: url.clone(), size, pictures: images.version() });
                false
            }
            None => true,
        });
        for m in settled {
            self.to_page.send(ToPage::Host(m));
        }
    }

    /// Fetches images a snapshot shows that nobody has fetched (CSS backgrounds and
    /// `<img>`s scripts added).
    fn fetch_new_images(&mut self, snapshot: &Page) {
        for u in crate::image::image_urls(snapshot) {
            if !self.initial_images.contains(&u) && snapshot.images.outcome(&u).is_none() {
                self.fetch_image(u);
            }
        }
    }

    /// Fetches and decodes an image into the page's store (once), then repaints and
    /// tells the page what became of it.
    fn fetch_image(&mut self, url: String) {
        if self.images_requested.contains(&url) {
            return;
        }
        if self.images_requested.len() >= MAX_PAGE_IMAGES {
            self.to_page.send(ToPage::Host(HostMsg::ImageLoaded { url, size: None, pictures: 0 }));
            return;
        }
        self.images_requested.insert(url.clone());
        let (net, page) = (self.net.clone(), self.page.clone());
        let (events, wake, to_page, tab, nav) = (self.events.clone(), self.wake.clone(), self.to_page.clone(), self.tab, self.nav);
        self.rt.spawn(async move {
            let size = crate::image::fetch_image(&net, &url, &page).await;
            let pictures = page.images.version();
            drop(page);
            if size.is_some() {
                events.send_now(LoadEvent::ImagesUpdated { tab, nav });
                wake();
            }
            to_page.send(ToPage::Host(HostMsg::ImageLoaded { url, size, pictures }));
        });
    }

    /// Has the inline SVGs drawn that look different than they did.
    fn draw_svgs(&mut self, page: &Page) {
        let (events, wake, tab, nav) = (self.events.clone(), self.wake.clone(), self.tab, self.nav);
        let drawn = move || {
            events.send_now(LoadEvent::ImagesUpdated { tab, nav });
            wake();
        };
        crate::svg::rasterize_inline(&page.document, &page.styles, &page.images, &mut self.svgs, &(Arc::new(drawn) as Arc<_>));
    }

    /// Fetches a stylesheet into the page's store (once).
    fn fetch_sheet(&mut self, url: Url) {
        if self.sheets_requested.len() >= MAX_PAGE_SHEETS || !self.sheets_requested.insert(url.to_string()) {
            return;
        }
        let page = self.page.principal.url().clone();
        let (net, asker, store, me, media) =
            (self.net.clone(), self.page.asker.clone(), self.page.sheet_store.clone(), self.me.clone(), self.page.media);
        let turns = self.requests.clone();
        self.rt.spawn(async move {
            let load = crate::page::SheetLoad::new(store.clone(), turns);
            let parts = crate::page::fetch_sheet(net, url.clone(), page, asker, media, load).await;
            let u = url.to_string();
            let _ = tokio::task::spawn_blocking(move || store.insert(&u, parts)).await;
            let _ = me.send(BrokerMsg::SheetLoaded(url.into()));
        });
    }

    /// A `<link>` of the page wants stylesheet `url` (untrusted: any string).
    fn load_sheet(&mut self, url: String) {
        let parsed = Url::parse(&url).ok().filter(|u| matches!(u.scheme(), "http" | "https" | "data"));
        let settled = match &parsed {
            Some(u) if self.sheets_requested.contains(u.as_str()) || self.sheets_requested.len() < MAX_PAGE_SHEETS => {
                self.page.sheet_store.outcome(u.as_str())
            }
            _ => Some(false),
        };
        match (settled, parsed) {
            (Some(ok), _) => {
                self.to_page.send(ToPage::Host(HostMsg::SheetLoaded { url, ok }));
            }
            (None, Some(u)) => {
                self.sheets_awaited.insert(u.to_string());
                self.fetch_sheet(u);
            }
            (None, None) => {}
        }
    }

    /// Restyles the current document if the sheets it has changed (one of them loaded).
    fn sheets_changed(&mut self) {
        let p = self.page.clone();
        let sheets = p.sheet_store.assemble(&p.document, &p.loaded_from, &p.media).sheets;
        if same_sheets(&sheets, &p.sheets) {
            return;
        }
        let t = Instant::now();
        let hide = p.hiding.as_ref().map(|h| h.current());
        let refs: Vec<&Stylesheet> = sheets.iter().chain(hide.as_deref()).collect();
        let ctx = StyleContext { media: p.media, state: p.styles.state };
        let styles = Arc::new(self.restyler.restyle(&p.document, &p.styles, &p.document, &refs, &ctx));
        self.move_on(Some(&p.styles), &styles, &p.document, MotionUpdate::default());
        let animations = self.motion.animations().clone();
        let snapshot = Arc::new(Page { styles, animations, sheets: Arc::new(sheets), scripts: Arc::new(Vec::new()), ..(*p).clone() });
        self.page = snapshot.clone();
        self.draw_svgs(&snapshot);
        self.fetch_new_images(&snapshot);
        self.fetch_new_fonts(&snapshot);
        tracing::debug!(tab = self.tab.0, ms = t.elapsed().as_secs_f32() * 1000.0, "restyled for a stylesheet");
        self.events.send(LoadEvent::Updated { tab: self.tab, nav: self.nav, page: snapshot });
        (self.wake)();
    }

    /// Fetches web fonts that the page's text needs only now.
    fn fetch_new_fonts(&mut self, page: &Arc<Page>) {
        let faces = page.fonts.want(page);
        if faces.is_empty() {
            return;
        }
        let (net, page, events, wake, tab, nav) =
            (self.net.clone(), page.clone(), self.events.clone(), self.wake.clone(), self.tab, self.nav);
        self.rt.spawn(async move {
            let notify = move || {
                events.send_now(LoadEvent::ImagesUpdated { tab, nav });
                wake();
            };
            crate::fonts::load_faces(&net, &page, faces, &notify).await;
        });
    }

    fn report_unresponsive(&self, unresponsive: bool) {
        self.events.send(LoadEvent::Unresponsive { tab: self.tab, nav: self.nav, unresponsive });
        (self.wake)();
    }

    /// Reports the page as stopped; the UI then drops the [`ScriptHandle`], which kills
    /// the renderer process. (A renderer thread can't be killed: it's left to finish.)
    fn stop_hung(&self, by_user: bool) {
        self.events.send(LoadEvent::Hung { tab: self.tab, nav: self.nav, by_user });
        (self.wake)();
    }

    /// Handles a burst of messages. Returns false when the broker should end.
    fn run_batch(&mut self, first: BrokerMsg, rx: &Receiver<BrokerMsg>) -> bool {
        // Coalesce: of a burst of updates only the last DOM and state matter.
        let mut batch = vec![first];
        batch.extend(rx.try_iter());
        type Update = (Option<Arc<oxide_html::Document>>, Url, oxide_css::ElementState, oxide_html::FormState, MotionUpdate);
        let mut pending: Option<Update> = None;
        let mut viewport = None;
        let mut containers = None;
        let mut sheet_loaded = false;
        for m in batch {
            match m {
                BrokerMsg::Page(FromPage::Update { document, url, state, form, mut motion }, _) => {
                    self.updates += 1;
                    let mut doc = document;
                    if let Some((d, .., m)) = pending.take() {
                        doc = doc.or(d);
                        motion.follow(m);
                    }
                    // Untrusted input: a renderer that sends a broken page is stopped
                    // before anything walks it.
                    let against = doc.as_deref().unwrap_or(&self.page.document);
                    if let Err(e) = check_update(doc.as_deref(), against, &state, &form, &motion) {
                        tracing::warn!(tab = self.tab.0, url = %self.page.url, "renderer sent an invalid page: {e}");
                        let reason = format!("the renderer sent an invalid page ({e})");
                        self.events.send(LoadEvent::Crashed { tab: self.tab, nav: self.nav, reason });
                        (self.wake)();
                        return false;
                    }
                    pending = Some((doc, url, state, form, motion));
                }
                BrokerMsg::Page(FromPage::Pong(seq), _) => {
                    if self.watchdog.pong(seq) {
                        tracing::info!(tab = self.tab.0, "page is responding again");
                        self.report_unresponsive(false);
                    }
                }
                // What came of pictures: nothing the updates before it have a part in.
                BrokerMsg::Page(FromPage::Picture(id, picture), _) => self.page.images.answer(id, picture.map(|p| *p)),
                BrokerMsg::Page(FromPage::Frame { id, index, delay, pixels }, _) => {
                    if self.page.images.frame(id, index, delay, pixels.0) {
                        self.show_images();
                    }
                }
                BrokerMsg::Page(FromPage::FrameEnd { id, total }, _) => {
                    if self.page.images.frame_end(id, total) {
                        self.show_images();
                    }
                }
                BrokerMsg::Page(FromPage::OutOfMemory, _) => {
                    let reason = "the page ran out of memory".to_string();
                    tracing::warn!(tab = self.tab.0, url = %self.page.url, "{reason}");
                    self.events.send(LoadEvent::Crashed { tab: self.tab, nav: self.nav, reason });
                    (self.wake)();
                    return false;
                }
                BrokerMsg::Page(other, held) => {
                    if let Some((d, u, s, f, m)) = pending.take() {
                        self.publish(d, u, s, f, m);
                    }
                    self.handle(other, held);
                }
                BrokerMsg::Viewport(m) => viewport = Some(m),
                BrokerMsg::Containers(g) => containers = Some(g),
                BrokerMsg::Files(to, paths) => self.give_files(to, paths),
                BrokerMsg::SheetLoaded(url) => {
                    if self.sheets_awaited.remove(&url) {
                        let ok = self.page.sheet_store.outcome(&url) == Some(true);
                        self.to_page.send(ToPage::Host(HostMsg::SheetLoaded { url, ok }));
                    }
                    sheet_loaded = true;
                }
                BrokerMsg::Wait => {
                    if self.watchdog.wait(Instant::now()) {
                        self.report_unresponsive(false);
                    }
                }
                BrokerMsg::Stop => {
                    tracing::info!(tab = self.tab.0, url = %self.page.url, "page stopped by the user");
                    self.stop_hung(true);
                    return false;
                }
                BrokerMsg::Exited(reason) => {
                    tracing::warn!(tab = self.tab.0, url = %self.page.url, "{reason}");
                    self.events.send(LoadEvent::Crashed { tab: self.tab, nav: self.nav, reason });
                    (self.wake)();
                    return false;
                }
            }
        }
        if let Some((d, u, s, f, m)) = pending.take() {
            self.publish(d, u, s, f, m);
        }
        if sheet_loaded {
            self.sheets_changed();
        }
        if let Some(g) = containers {
            if self.svgs.are_as_large_as(&g) {
                self.draw_svgs(&self.page.clone());
            }
            self.containers_are(&g);
        }
        if let Some(m) = viewport {
            self.resize(m);
        }
        true
    }

    /// A layout found containers to be of these sizes: the styles in them go by that from now on.
    fn containers_are(&mut self, geometry: &oxide_layout::Geometry) {
        let p = self.page.clone();
        let n = p.document.len();
        let sizes: Sizes = geometry.containers.iter().filter(|c| c.0.index() < n).copied().collect();
        if sizes == *p.styles.sizes {
            return;
        }
        // (Each layout begins with these styles, so this ends with the second one. If a page
        // should have found a way around that, the layouts go on without it.)
        let same = |a: &(std::sync::Weak<oxide_html::Document>, u32)| a.0.as_ptr() == Arc::as_ptr(&p.document);
        let times = self.adopted.as_ref().filter(|a| same(a)).map_or(0, |a| a.1);
        if times == MAX_ADOPTED {
            return;
        }
        self.adopted = Some((Arc::downgrade(&p.document), times + 1));
        self.restyler.sizes = Arc::new(sizes);
        let ctx = StyleContext { media: p.media, state: p.styles.state };
        let refs: Vec<&Stylesheet> = p.styles.sheets().iter().collect();
        let styles = Arc::new(self.restyler.restyle(&p.document, &p.styles, &p.document, &refs, &ctx));
        // What is first seen now doesn't come from anywhere.
        let old = (!p.styles.sizes.is_empty()).then_some(&*p.styles);
        self.move_on(old, &styles, &p.document, MotionUpdate::default());
        let animations = self.motion.animations().clone();
        self.page = Arc::new(Page { styles, animations, scripts: Arc::new(Vec::new()), ..(*p).clone() });
        self.fetch_new_images(&self.page.clone());
        self.fetch_new_fonts(&self.page.clone());
        self.events.send(LoadEvent::Updated { tab: self.tab, nav: self.nav, page: self.page.clone() });
        (self.wake)();
    }

    /// The page's pictures look different.
    fn show_images(&self) {
        self.events.send(LoadEvent::ImagesUpdated { tab: self.tab, nav: self.nav });
        (self.wake)();
    }

    /// Fetches byte range `[start, end)` of `url` for a progressive media element.
    /// Untrusted: validates the URL scheme, caps the byte range and concurrent requests.
    fn media_fetch(&mut self, player: u32, id: u32, url: String, start: u64, end: u64) {
        let to_page = self.to_page.clone();
        if url.len() > 8192 || end <= start {
            to_page.send(ToPage::Host(HostMsg::MediaData { player, id, result: Err("invalid media range request".into()) }));
            return;
        }
        let Ok(parsed) = Url::parse(&url) else {
            to_page.send(ToPage::Host(HostMsg::MediaData { player, id, result: Err("invalid media URL".into()) }));
            return;
        };
        if !matches!(parsed.scheme(), "http" | "https" | "data") {
            to_page.send(ToPage::Host(HostMsg::MediaData {
                player,
                id,
                result: Err(format!("{}: media URL scheme is not supported", parsed.scheme())),
            }));
            return;
        }
        let end = end.min(start.saturating_add(MAX_MEDIA_FETCH));
        let players = self.page.players.clone();
        let prev = self.media_fetches.fetch_add(1, Ordering::Relaxed);
        if prev >= MAX_MEDIA_CONCURRENT {
            self.media_fetches.fetch_sub(1, Ordering::Relaxed);
            to_page.send(ToPage::Host(HostMsg::MediaData { player, id, result: Err("too many concurrent media fetches".into()) }));
            return;
        }
        let (net, page, asker, counter) =
            (self.net.clone(), self.page.principal.clone(), self.page.asker.clone(), self.media_fetches.clone());
        self.rt.spawn(async move {
            let result = fetch_media_range(&net, parsed, &page, &asker, start, end).await.map(|(chunk, own)| {
                if !own {
                    players.taint(player);
                }
                chunk
            });
            counter.fetch_sub(1, Ordering::Relaxed);
            to_page.send(ToPage::Host(HostMsg::MediaData { player, id, result }));
        });
    }

    /// Runs a request for the page, once it is its turn. `held`: what the page's message
    /// takes of the room for them, until it is done.
    fn request(&self, held: Option<Ticket>, work: impl Future<Output = ()> + Send + 'static) {
        let turns = self.requests.clone();
        self.rt.spawn(async move {
            let _turn = turns.acquire_owned().await;
            work.await;
            drop(held);
        });
    }

    /// Tells the page of files the user gave it. Looks at them elsewhere: they can be on a
    /// slow disk, or a network's.
    fn give_files(&self, to: To, paths: Option<Vec<PathBuf>>) {
        let (table, page, closing) = (self.files.clone(), self.to_page.clone(), self.closing.clone());
        self.rt.spawn_blocking(move || {
            let files = paths.map(|p| table.give(page.doc, p));
            if closing.load(Ordering::SeqCst) {
                // It is over meanwhile (a renderer goes on with its other documents).
                return table.forget(page.doc);
            }
            page.send(ToPage::Host(match to {
                To::Input(node) => HostMsg::Files { node, files },
                To::Page(node, at) => HostMsg::DropFiles { node, at, files: files.unwrap_or_default() },
            }));
        });
    }

    /// What a form sends, with its files. Better nothing than half a form.
    fn form(&self, post: Option<FormPost>) -> Result<Option<crate::PostBody>, ()> {
        // (The type is one of ours, with a boundary at most.)
        let Some(p) = post else { return Ok(None) };
        if p.content_type.len() > MAX_NAME {
            return Err(());
        }
        match self.files.upload(p.body) {
            Ok(body) => Ok(Some(crate::PostBody { content_type: p.content_type, body })),
            Err(e) => {
                self.refuse(&format!("The form was not sent: {e}"));
                Err(())
            }
        }
    }

    fn ask_another(&self, url: String) {
        self.events.send(LoadEvent::External { tab: self.tab, nav: self.nav, url });
        (self.wake)();
    }

    fn refuse_download(&self) {
        self.refuse("This frame is sandboxed without `allow-downloads`: it can't save files.");
    }

    /// Tells the page's console what it doesn't get.
    fn refuse(&self, why: &str) {
        if let Some(log) = &self.log {
            log.lock().console(LogLevel::Error, ConsoleSource::Browser, why);
            (self.wake)();
        }
    }

    /// Does what the page's process asks, if it may. HANDOFF has the list of messages and
    /// what is checked for each.
    fn handle(&mut self, msg: FromPage, held: Option<Ticket>) {
        match msg {
            FromPage::Ready(r) => {
                self.watchdog.ready();
                tracing::info!(
                    tab = self.tab.0,
                    app_container = r.app_container,
                    low_integrity = r.low_integrity,
                    privileges_dropped = r.privileges_dropped,
                    writes_blocked = r.writes_blocked,
                    ms = self.started.elapsed().as_millis() as u64,
                    "renderer ready"
                );
            }
            FromPage::Update { .. } => unreachable!("updates are batched in run()"),
            FromPage::Picture(..) | FromPage::Frame { .. } | FromPage::FrameEnd { .. } => {} // `run_batch` has these
            FromPage::Navigate { url, post, replace, sandbox } => {
                // Another program's: the window asks, and the page hears nothing of it.
                if let Some(url) = crate::external::external(&url) {
                    return self.ask_another(url);
                }
                // Where a page may lead, and nothing of the browser's own.
                let to = Url::parse(&url).or_else(|_| self.page.url.join(&url)).ok();
                let to = to.filter(|u| matches!(u.scheme(), "http" | "https" | "data" | "about") && u.as_str().len() <= MAX_URL);
                let Some(url) = to.map(String::from) else { return };
                let Ok(post) = self.form(post) else { return };
                if post.is_some() {
                    self.sent.fetch_add(1, Ordering::Relaxed);
                }
                self.events.send(LoadEvent::Navigate { tab: self.tab, nav: self.nav, url, post, replace, sandbox });
                (self.wake)();
            }
            FromPage::OpenTab(oxide_js::OpenTab { url, target, window, post }) => {
                if let Some(url) = crate::external::external(&url) {
                    return self.ask_another(url);
                }
                // (None: the window as it is.)
                let url = if url.is_empty() { Some(url) } else { for_a_window(&url) };
                let Some(url) = url.filter(|_| target.len() <= MAX_NAME) else { return };
                let Ok(post) = self.form(post.map(|(content_type, body)| FormPost { content_type, body })) else { return };
                let no_downloads = self.page.no_downloads;
                self.events.send(LoadEvent::OpenTab { tab: self.tab, nav: self.nav, url, no_downloads, target, window, post });
                (self.wake)();
            }
            FromPage::TellWindow { target, mut ask } => {
                if let oxide_js::WindowAsk::Go(url) = &mut ask {
                    if let Some(url) = crate::external::external(url) {
                        return self.ask_another(url);
                    }
                    let Some(to) = for_a_window(url) else { return };
                    *url = to;
                }
                self.events.send(LoadEvent::TellWindow { tab: self.tab, nav: self.nav, target, ask });
                (self.wake)();
            }
            FromPage::Download { url, mut name } => {
                if self.page.no_downloads {
                    return self.refuse_download();
                }
                name.truncate(name.floor_char_boundary(1024));
                let web = |u: &Url| matches!(u.scheme(), "https" | "http") && u.as_str().len() <= MAX_URL;
                let Some(url) = Url::parse(&url).ok().filter(web) else { return };
                let (tab, nav) = (self.tab, self.nav);
                self.events.send(if self.page.principal.has(&url) {
                    LoadEvent::Download { tab, nav, url, name }
                } else {
                    // Another origin decides itself whether that is a file.
                    LoadEvent::Navigate { tab, nav, url: url.into(), post: None, replace: false, sandbox: None }
                });
                (self.wake)();
            }
            FromPage::SaveData { mut name, mut mime, data } => {
                if self.page.no_downloads {
                    return self.refuse_download();
                }
                name.truncate(name.floor_char_boundary(1024));
                mime.truncate(mime.floor_char_boundary(256));
                self.events.send(LoadEvent::SaveData { tab: self.tab, nav: self.nav, name, mime, data });
                (self.wake)();
            }
            FromPage::Menu { link, image } => {
                // Only what a link may lead to: the user can open or save it from there.
                let web = |u: Option<String>| {
                    u.and_then(|u| Url::parse(&u).ok()).filter(|u| matches!(u.scheme(), "https" | "http") && u.as_str().len() <= MAX_URL)
                };
                let (link, image) = (web(link), web(image));
                self.events.send(LoadEvent::Menu { tab: self.tab, nav: self.nav, link, image });
                (self.wake)();
            }
            FromPage::History(mut change) => {
                use oxide_js::HistoryChange::{Push, Replace};
                // A page may change its URL, never to another origin's.
                if let Push { url, state, .. } | Replace { url, state, .. } = &mut change {
                    state.take_if(|s| s.len() > oxide_js::MAX_STATE);
                    let to = Url::parse(url).ok().filter(|u| oxide_js::may_become(&self.page.url, u) && u.as_str().len() <= MAX_URL);
                    // As parsed: what was sent may hold line breaks and such.
                    match to {
                        Some(u) => *url = u.into(),
                        None => return,
                    }
                }
                if !self.history.allow(Instant::now()) {
                    tracing::debug!(tab = self.tab.0, "history changes too fast");
                    return;
                }
                self.events.send(LoadEvent::History { tab: self.tab, nav: self.nav, change });
                (self.wake)();
            }
            FromPage::Ask(client, ask) => {
                if matches!(&ask, crate::ipc::Ask::Fetch { request, .. } if !matches!(request.method.as_str(), "GET" | "HEAD" | "OPTIONS"))
                {
                    self.sent.fetch_add(1, Ordering::Relaxed);
                }
                self.asks.ask(client, ask, held);
            }
            FromPage::ClientLeft(client) => self.asks.left(client),
            FromPage::LoadScript { node, url } => {
                let (net, tx, page, asker) =
                    (self.net.clone(), self.to_page.clone(), self.page.principal.url().clone(), self.page.asker.clone());
                self.request(held, async move {
                    let r = match Url::parse(&url) {
                        Ok(u) => fetch_script(&net, u, &page, &asker).await,
                        Err(e) => Err(e.to_string()),
                    };
                    tx.send(ToPage::Host(HostMsg::ScriptLoaded(node, url, r)));
                });
            }
            // Modules are fetched in CORS mode, so a renderer can't read a cross-origin
            // resource through them that the server didn't share.
            FromPage::LoadModule { url } => {
                let (net, tx, page, asker) =
                    (self.net.clone(), self.to_page.clone(), self.page.principal.url().clone(), self.page.asker.clone());
                self.request(held, async move {
                    let r = match Url::parse(&url) {
                        Ok(u) => fetch_module(&net, &u, &page, &asker).await,
                        Err(e) => Err(e.to_string()),
                    };
                    tx.send(ToPage::Host(HostMsg::ModuleLoaded(url, r)));
                });
            }
            FromPage::LoadImage(url) => self.load_image(url),
            FromPage::ReadPictureSync { id, url } => {
                self.to_page.send(ToPage::PictureRead(id, self.page.images.pixels(&self.page.players, &url)));
            }
            FromPage::LoadSheet(url) => self.load_sheet(url),
            FromPage::GetSheetSync(url) => {
                let parts = self.page.sheet_store.parts(&url);
                self.to_page.send(ToPage::Sheet(url, parts));
            }
            FromPage::LoadScriptSync { id, url, module, main } => {
                let (net, tx, page, asker) =
                    (self.net.clone(), self.to_page.clone(), self.page.principal.url().clone(), self.page.asker.clone());
                self.request(held, async move {
                    let r = fetch_worker_script(&net, &url, module, main, &page, &asker).await;
                    tx.send(ToPage::Script(id, r));
                });
            }
            // A renderer only ever gets its own page's cookies.
            FromPage::GetCookie(url) => {
                let c = if self.page.principal.has(&url) { self.net.document_cookie(&url, &self.page.asker) } else { String::new() };
                self.to_page.send(ToPage::Cookie(c));
            }
            FromPage::SetCookie(url, value) => {
                if self.page.principal.has(&url) {
                    self.net.set_document_cookie(&url, &self.page.asker, &value);
                }
            }
            FromPage::Log(level, mut msg) => {
                msg.truncate(msg.floor_char_boundary(MAX_LOG));
                match level {
                    LogLevel::Error => tracing::warn!(target: "js", url = %self.page.url, "{msg}"),
                    LogLevel::Warn => tracing::info!(target: "js", "{msg}"),
                    LogLevel::Log | LogLevel::Debug => tracing::debug!(target: "js", "{msg}"),
                }
                if let Some(log) = &self.log {
                    log.lock().console(level, ConsoleSource::Page, &msg);
                    (self.wake)();
                }
            }
            FromPage::ScriptsRan { count, ms } => {
                self.ran.store(true, Ordering::Relaxed);
                (self.wake)();
                tracing::info!(url = %self.page.url, scripts = count, ms, "scripts ran");
            }
            FromPage::ScrollTo { x, y, smooth } => {
                // Untrusted: only finite, non-negative positions.
                if x.is_finite() && y.is_finite() {
                    let (x, y) = (x.max(0.0), y.max(0.0));
                    self.events.send(LoadEvent::ScrollTo { tab: self.tab, nav: self.nav, x, y, smooth });
                    (self.wake)();
                }
            }
            FromPage::Pointer(ask) => {
                // Untrusted: only this page's elements, and real positions.
                let doc = &self.page.document;
                let ask = match ask {
                    PointerAsk::ScrollElement { node, x, y, .. } if !x.is_finite() || !y.is_finite() || node.index() >= doc.len() => return,
                    PointerAsk::ScrollElement { node, x, y, revision, smooth } => {
                        PointerAsk::ScrollElement { node, x: x.max(0.0), y: y.max(0.0), revision, smooth }
                    }
                    PointerAsk::WheelListeners(mut nodes) => {
                        nodes.retain(|n| n.index() < doc.len());
                        nodes.truncate(MAX_WHEEL_LISTENERS);
                        PointerAsk::WheelListeners(nodes)
                    }
                    PointerAsk::Select(Some((a, b))) if a.0.index() >= doc.len() || b.0.index() >= doc.len() => return,
                    ask => ask,
                };
                self.events.send(LoadEvent::Pointer { tab: self.tab, nav: self.nav, ask });
                (self.wake)();
            }
            FromPage::Pong(_) | FromPage::OutOfMemory => unreachable!("handled in run_batch()"),
            FromPage::Storage { key, value } => {
                // Untrusted: applied to the page's own origin, within its quota.
                if let Some(sk) = self.storage_key.as_ref().filter(|_| self.asks.may_keep()) {
                    let op = match (key, value) {
                        (Some(k), Some(v)) => crate::storage::StorageOp::Set(k, v),
                        (Some(k), None) => crate::storage::StorageOp::Remove(k),
                        (None, _) => crate::storage::StorageOp::Clear,
                    };
                    if !self.storage.apply(sk, op, self.storage_id, self.page.url.as_str()) {
                        tracing::debug!(tab = self.tab.0, "localStorage write over quota refused");
                    }
                }
            }
            FromPage::ReadFileSync { id, file, start, len } => {
                let (files, tx) = (self.files.clone(), self.to_page.clone());
                // A script waits for each: there are never many, unless the renderer isn't ours.
                let Ok(place) = files.waiting.clone().try_acquire_owned() else {
                    tx.send(ToPage::FileRead(id, None));
                    return;
                };
                self.rt.spawn(async move {
                    // One at a time gets read and sent, of few.
                    let _place = place;
                    let _turn = files.readers.clone().acquire_owned().await;
                    let r = tokio::task::spawn_blocking(move || files.read(file, start, len)).await.unwrap_or_default();
                    tx.send(ToPage::FileRead(id, r));
                    drop(held);
                });
            }
            FromPage::OpenPicker(node) => {
                // What it is goes by the browser's own copy of the page.
                if crate::page::Control::of(&self.page, node).is_none() {
                    return;
                }
                self.events.send(LoadEvent::OpenPicker { tab: self.tab, nav: self.nav, node });
                (self.wake)();
            }
            FromPage::Complain { node, text } => {
                if text.len() <= 4096 && self.page.document.get_element(node).is_some() {
                    self.events.send(LoadEvent::Complain { tab: self.tab, nav: self.nav, node, text });
                    (self.wake)();
                }
            }
            FromPage::Copy(text) => {
                if text.len() <= 16 << 20 {
                    self.events.send(LoadEvent::Copy { tab: self.tab, nav: self.nav, text });
                    (self.wake)();
                }
            }
            FromPage::Site(ask) => {
                use oxide_js::SiteAsk;
                let short = |s: &str| s.len() <= 4096;
                let ok = match &ask {
                    SiteAsk::WriteClip(_, text) => text.len() <= oxide_js::MAX_CLIP,
                    SiteAsk::Notify(_, n) => [&n.title, &n.body, &n.tag].iter().all(|s| short(s)),
                    _ => true,
                };
                if ok {
                    self.events.send(LoadEvent::Site { tab: self.tab, nav: self.nav, ask });
                    (self.wake)();
                }
            }
            FromPage::Fullscreen(node) => {
                // Untrusted: only an element of this page.
                let ok = node.is_none_or(|n| self.page.document.get_element(n).is_some());
                if ok {
                    self.events.send(LoadEvent::Fullscreen { tab: self.tab, nav: self.nav, on: node.is_some() });
                    (self.wake)();
                }
            }
            FromPage::MediaSink { player, cmd } => {
                // Untrusted: a sink only opens for a <video> or <audio> of this page.
                let doc = self.page.document.clone();
                self.page.players.command(player, cmd, |n| doc.get_element(n).is_some_and(|e| matches!(&*e.name, "video" | "audio")));
                self.events.send(LoadEvent::ImagesUpdated { tab: self.tab, nav: self.nav });
                (self.wake)();
            }
            FromPage::MediaVideo { player, epoch, frame } => {
                if self.page.players.video(player, epoch, frame) {
                    // A new intrinsic size: lay the page out again.
                    self.page.images.touch();
                    self.events.send(LoadEvent::ImagesUpdated { tab: self.tab, nav: self.nav });
                    (self.wake)();
                }
                // The UI repaints on its own while a clock runs; this shows paused pictures.
                if !self.page.players.animating() {
                    self.events.send(LoadEvent::ImagesUpdated { tab: self.tab, nav: self.nav });
                    (self.wake)();
                }
            }
            FromPage::MediaAudio { player, epoch, chunk } => self.page.players.audio(player, epoch, chunk),
            FromPage::MediaFetch { player, id, url, start, end } => self.media_fetch(player, id, url, start, end),
            FromPage::Canvas { node, width, height, pixels } => {
                // Untrusted: a canvas of this page, with exactly the pixels its size needs.
                let p = &self.page;
                let is_canvas = p.document.get_element(node).is_some_and(|e| &*e.name == "canvas");
                let pixels = pixels.0;
                let area = width as u64 * height as u64;
                if is_canvas && area > 0 && area <= 4096 * 4096 && width.max(height) <= 8192 && pixels.len() as u64 == area * 4 {
                    let img = crate::image::DecodedImage {
                        id: crate::image::new_image_id(),
                        version: 0,
                        width: width as f32,
                        height: height as f32,
                        raster_width: width,
                        raster_height: height,
                        pixels: pixels.into(),
                        clean: false,
                        shape_only: false,
                    };
                    p.images.insert_quiet(crate::image::canvas_key(node), Arc::new(img));
                    self.events.send(LoadEvent::ImagesUpdated { tab: self.tab, nav: self.nav });
                    (self.wake)();
                }
            }
            FromPage::PostMessage { target, data, target_origin } => {
                // Untrusted: the browser decides who receives it, and with which origin.
                if data.len() <= 16 << 20 && target_origin.len() <= 2048 {
                    self.events.send(LoadEvent::PostMessage { tab: self.tab, nav: self.nav, target, data, target_origin });
                    (self.wake)();
                }
            }
            FromPage::EvalResult(r) => {
                if let Some(log) = &self.log {
                    match r {
                        Ok(v) => log.lock().console(LogLevel::Log, ConsoleSource::Result, &v),
                        Err(e) => log.lock().console(LogLevel::Error, ConsoleSource::Result, &e),
                    }
                }
                (self.wake)();
            }
        }
    }

    /// A new viewport (the renderer knows: [`ScriptHandle::set_viewport`]). The
    /// cascade re-runs only if a media condition or a viewport unit resolves differently.
    fn resize(&mut self, media: oxide_css::media::MediaContext) {
        let p = self.page.clone();
        if p.media == media {
            return;
        }
        let hide = p.hiding.as_ref().map(|h| h.current());
        let refs: Vec<&Stylesheet> = p.sheets.iter().chain(hide.as_deref()).collect();
        // Components have sheets of their own. (A window that is dragged has many sizes.)
        if self.sized.as_ref().is_none_or(|s| !s.is_of(&p)) {
            self.sized = Some(Sized::of(&p, &refs));
        }
        let Some(sized) = &self.sized else { return };
        let all: Vec<&Stylesheet> = refs.iter().copied().chain(sized.shadow.iter().map(|s| &**s)).collect();
        let size_changed = (p.media.width, p.media.height) != (media.width, media.height);
        let text = |m: &oxide_css::media::MediaContext| (m.font_size, m.min_font_size);
        let restyle = (size_changed && sized.units)
            // (`light-dark()`, `color-scheme` and system colours need no media query.)
            || p.media.dark != media.dark
            || text(&p.media) != text(&media)
            || oxide_css::dependence::media_results(&all, &p.media) != oxide_css::dependence::media_results(&all, &media);
        if !restyle {
            // Later restyles use the new media, and now perhaps some pictures.
            let sources = self.sources(&p, &p.document, &p.url, media);
            let page = Arc::new(Page { media, styles: Arc::new(p.styles.same_for(media)), sources, ..(*p).clone() });
            self.page = page.clone();
            // (Moving pictures stop or go on.)
            self.fetch_new_fonts(&self.page.clone());
            if page.sources != p.sources || p.media.reduced_motion != media.reduced_motion {
                let page = Arc::new(Page { scripts: Arc::new(Vec::new()), ..(*page).clone() });
                self.fetch_new_images(&page);
                self.events.send(LoadEvent::Updated { tab: self.tab, nav: self.nav, page });
                (self.wake)();
            }
            return;
        }
        let t = Instant::now();
        let ctx = StyleContext { media, state: p.styles.state };
        let styles = Arc::new(self.restyler.style(&p.document, &refs, &ctx));
        self.move_on(Some(&p.styles), &styles, &p.document, MotionUpdate::default());
        let animations = self.motion.animations().clone();
        let sources = self.sources(&p, &p.document, &p.url, media);
        let snapshot = Arc::new(Page { media, styles, animations, sources, scripts: Arc::new(Vec::new()), ..(*p).clone() });
        self.page = snapshot.clone();
        self.fetch_new_images(&snapshot);
        self.fetch_new_fonts(&snapshot);
        tracing::debug!(tab = self.tab.0, width = media.width, ms = t.elapsed().as_secs_f32() * 1000.0, "restyled for the viewport");
        self.events.send(LoadEvent::Updated { tab: self.tab, nav: self.nav, page: snapshot });
        (self.wake)();
    }

    /// What the `<img>`s of a document that follows on `p` show.
    fn sources(
        &self,
        p: &Page,
        doc: &oxide_html::Document,
        url: &Url,
        media: oxide_css::media::MediaContext,
    ) -> Arc<crate::image::Sources> {
        // (`about:` pages have their creator's base.)
        let base = oxide_css::sheets::base_url(doc, if url.scheme() == "about" { &p.loaded_from } else { url });
        Arc::new(crate::image::Sources::of(doc, &base, &media, Some((&p.sources, &p.media)), &p.images))
    }

    /// Starts and stops the animations a restyle does, and tells the page's process. True if
    /// the page looks different for it.
    fn move_on(&mut self, old: Option<&Styles>, new: &Styles, doc: &oxide_html::Document, motion: MotionUpdate) -> bool {
        let now = clock();
        let mut moved = self.motion.restyled(now, Restyled { old, new, doc, seen: &motion.seen, scripts: motion.scripts });
        for c in &motion.controls {
            moved |= self.motion.control(c, now);
        }
        if moved {
            self.tell_motion(now);
        }
        moved
    }

    fn tell_motion(&self, now: f64) {
        let effects = self.motion.animations().to_send(now);
        self.to_page.send(ToPage::Host(HostMsg::Animations { after: self.updates, effects }));
    }

    /// Tells the page what its animations have come to.
    fn send_motion_events(&mut self) {
        let now = clock();
        if self.motion.next_event().is_none_or(|t| t > now) {
            return;
        }
        let (events, over) = self.motion.events(now);
        if over {
            // Before the events: scripts look at once.
            self.tell_motion(now);
        }
        for e in events {
            let (node, part) = (e.target.node, e.target.part);
            let (event, elapsed) = (e.kind.to_string(), e.elapsed as f32);
            self.to_page.send(ToPage::Host(HostMsg::Motion { node, part, event, name: e.name, elapsed }));
        }
        if over {
            self.publish_motion();
        }
    }

    /// Shows the page with the animations it has now.
    fn publish_motion(&mut self) {
        let animations = self.motion.animations().clone();
        self.page = Arc::new(Page { animations, scripts: Arc::new(Vec::new()), ..(*self.page).clone() });
        self.events.send(LoadEvent::Updated { tab: self.tab, nav: self.nav, page: self.page.clone() });
        (self.wake)();
    }

    /// Restyles and sends a new page snapshot to the UI if anything visible changed.
    fn publish(
        &mut self,
        document: Option<Arc<oxide_html::Document>>,
        url: Url,
        state: oxide_css::ElementState,
        form: oxide_html::FormState,
        motion: MotionUpdate,
    ) {
        let t = Instant::now();
        let p = self.page.clone();
        // `history.pushState` may change the URL, never the origin.
        let url = if oxide_js::may_become(&p.url, &url) { url } else { p.url.clone() };
        let ctx = StyleContext { media: p.media, state };
        // Scripts add stylesheets: the document says which it has now.
        let mut sheets = p.sheets.clone();
        if let Some(d) = &document {
            let now = p.sheet_store.assemble(d, &p.loaded_from, &p.media);
            if !same_sheets(&now.sheets, &sheets) {
                sheets = Arc::new(now.sheets);
            }
            now.missing.into_iter().for_each(|u| self.fetch_sheet(u));
        }
        let hide = p.hiding.as_ref().map(|h| document.as_ref().map_or_else(|| h.current(), |d| h.sheet(d)));
        let refs: Vec<&Stylesheet> = sheets.iter().chain(hide.as_deref()).collect();
        let dom = document.is_some();
        let document = document.unwrap_or_else(|| p.document.clone());
        let styles = Arc::new(self.restyler.restyle(&p.document, &p.styles, &document, &refs, &ctx));
        let restyled = self.restyler.changed;
        let moved = self.move_on(Some(&p.styles), &styles, &document, motion);
        // Hovering things no rule styles changes nothing on screen.
        let visible = dom || moved || restyled != 0 || form != *p.form || url != p.url;
        let sources = if dom { self.sources(&p, &document, &url, p.media) } else { p.sources.clone() };
        let snapshot = Arc::new(Page {
            url: url.clone(),
            principal: p.principal.clone(),
            depth: p.depth,
            no_scripts: p.no_scripts,
            no_downloads: p.no_downloads,
            asker: p.asker.clone(),
            // (`about:` pages have their creator's.)
            base: if (dom || url != p.url) && url.scheme() != "about" {
                oxide_css::sheets::base_url(&document, &url)
            } else {
                p.base.clone()
            },
            status: p.status,
            http_version: p.http_version,
            content_type: p.content_type.clone(),
            title: if dom { document.title() } else { p.title.clone() },
            document,
            styles,
            animations: self.motion.animations().clone(),
            form: if form == *p.form { p.form.clone() } else { Arc::new(form) },
            stats: p.stats.clone(),
            sources,
            images: p.images.clone(),
            fonts: p.fonts.clone(),
            players: p.players.clone(),
            hiding: p.hiding.clone(),
            sheets,
            sheet_store: p.sheet_store.clone(),
            loaded_from: p.loaded_from.clone(),
            media: p.media,
            // Already executed: snapshots never rerun scripts.
            scripts: Arc::new(Vec::new()),
            coming: Default::default(),
        });
        self.page = snapshot.clone();
        self.draw_svgs(&snapshot);
        self.fetch_new_images(&snapshot);
        if dom || restyled != 0 || !Arc::ptr_eq(&snapshot.sheets, &p.sheets) {
            self.fetch_new_fonts(&snapshot);
        }
        if !visible {
            return;
        }
        tracing::debug!(tab = self.tab.0, dom, restyled, ms = t.elapsed().as_secs_f32() * 1000.0, "page snapshot");
        self.events.send(LoadEvent::Updated { tab: self.tab, nav: self.nav, page: snapshot });
        (self.wake)();
    }
}

/// Checks a renderer's update before the broker uses it: a new document must be a
/// well-formed tree, and every node the interaction and form state name must exist in
/// the document the update applies to (`against`).
fn check_update(
    document: Option<&oxide_html::Document>,
    against: &oxide_html::Document,
    state: &oxide_css::ElementState,
    form: &oxide_html::FormState,
    motion: &MotionUpdate,
) -> Result<(), String> {
    if let Some(d) = document {
        d.validate()?;
    }
    let n = against.len();
    let ids = [state.hover, state.active, state.focus, state.fullscreen, form.focus].into_iter().chain(state.modals);
    let ids = ids.flatten().chain(form.values.keys().copied());
    for id in ids {
        if id.index() >= n {
            return Err(format!("state names node {} of {n}", id.0));
        }
    }
    motion.check(n)
}

/// The fields `js_fetch` needs (the renderer sends them as an IPC `FetchRequest`).
type JsFetch = FetchRequest;

/// The most a response may be that nobody takes part by part.
const MAX_WHOLE: usize = 32 << 20;

/// A script for a worker: a classic one, like `<script src>`, readable from any origin
/// (`importScripts`), or a module. `main`: the one it begins with, which has the page's origin
/// from then on. So it is of that origin, however often the server sends one elsewhere.
async fn fetch_worker_script(net: &NetClient, url: &Url, module: bool, main: bool, page: &Url, asker: &Asker) -> Result<String, String> {
    let fetched = match (main, module) {
        (true, _) => fetch_checked(net, url, "same-origin", page, asker).await,
        (false, true) => fetch_checked(net, url, "cors", page, asker).await,
        (false, false) => fetch_script_text(net, url.clone(), page, asker).await,
    };
    fetched.map(|(text, _)| text)
}

/// Fetches a module script the way browsers do: in CORS mode (cookies only for the
/// page's own origin), and only if it's served as JavaScript.
pub(crate) async fn fetch_module(net: &NetClient, url: &Url, page: &Url, asker: &Asker) -> Result<Source, String> {
    let (text, cached) = fetch_checked(net, url, "cors", page, asker).await?;
    Ok(crate::code::with_code(net, &asker.top, text, true, cached).await)
}

/// The request [`fetch_module`] begins with.
pub(crate) fn module_request(url: Url, page: &Url, asker: &Asker) -> Request {
    let same_origin = url.origin() == page.origin();
    let mut r = Request::subresource(url, Destination::Script, asker);
    (r.follow, r.credentials) = (false, same_origin);
    if !same_origin {
        r.browser_headers.push(("origin".into(), page.origin().ascii_serialization()));
    }
    r
}

/// The text, and whether the cache has it.
async fn fetch_checked(net: &NetClient, url: &Url, mode: &str, page: &Url, asker: &Asker) -> Result<(String, bool), String> {
    let req = FetchRequest {
        url: url.to_string(),
        method: "GET".into(),
        body: None,
        headers: Vec::new(),
        mode: mode.into(),
        credentials: "same-origin".into(),
        redirect: "follow".into(),
        cache: "default".into(),
    };
    let (r, cached) = js_fetch(net, req, None, Destination::Script, page, asker).await?;
    if !(200..300).contains(&r.status) {
        return Err(format!("HTTP {}", r.status));
    }
    let mime = r.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("content-type")).map(|(_, v)| v.as_str()).unwrap_or("");
    let essence = mime.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    if !is_javascript_mime(&essence) {
        return Err(format!("refused to run a script served as \"{essence}\" (it must be JavaScript)"));
    }
    Ok((String::from_utf8_lossy(&r.body).into_owned(), cached))
}

/// JavaScript MIME type essences (MIME Sniffing §4.6).
pub(crate) fn is_javascript_mime(essence: &str) -> bool {
    matches!(
        essence,
        "text/javascript"
            | "application/javascript"
            | "application/ecmascript"
            | "application/x-ecmascript"
            | "application/x-javascript"
            | "text/ecmascript"
            | "text/javascript1.0"
            | "text/javascript1.1"
            | "text/javascript1.2"
            | "text/javascript1.3"
            | "text/javascript1.4"
            | "text/javascript1.5"
            | "text/jscript"
            | "text/livescript"
            | "text/x-ecmascript"
            | "text/x-javascript"
    )
}

/// Headers a page may send cross-origin without a preflight (Fetch §2.2.2, simplified).
fn cors_safelisted(name: &str, value: &str) -> bool {
    match name.to_ascii_lowercase().as_str() {
        "accept" | "accept-language" | "content-language" => true,
        "content-type" => {
            let essence = value.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
            matches!(essence.as_str(), "application/x-www-form-urlencoded" | "multipart/form-data" | "text/plain")
        }
        _ => false,
    }
}

fn header<'a>(r: &'a oxide_net::Response, name: &str) -> Option<&'a str> {
    r.headers.get(name).and_then(|v| v.to_str().ok()).map(str::trim)
}

/// Whether a cross-origin response may be shown to the page (Fetch §4.9 CORS check).
fn cors_allows(r: &oxide_net::Response, origin: &str, credentials: bool) -> bool {
    match header(r, "access-control-allow-origin") {
        Some("*") => !credentials,
        Some(o) if o == origin => !credentials || header(r, "access-control-allow-credentials") == Some("true"),
        _ => false,
    }
}

/// `fetch()` for scripts, enforcing the same-origin policy:
/// - same-origin requests send cookies unless `credentials: 'omit'`;
/// - cross-origin requests carry `Origin`, send cookies only with `credentials: 'include'`,
///   need an approving `OPTIONS` preflight unless they're "simple", and their responses
///   are only exposed with a matching `Access-Control-Allow-Origin`;
/// - `no-cors` requests get an opaque response (status 0, no body or headers).
///
/// `what`: a script, or anything else the page fetches.
/// A response, and whether the cache has it.
async fn js_fetch(
    net: &NetClient,
    req: JsFetch,
    body: Option<Upload>,
    what: Destination,
    page: &Url,
    asker: &Asker,
) -> Result<(FetchResponse, bool), String> {
    let (FetchHead { status, status_text, url, headers }, body) = js_open(net, req, body, what, page, asker).await?;
    let kept = matches!(&body, Body::Net(d) if d.head.kept);
    let body = match body {
        Body::Whole(b) => b,
        Body::Net(mut d) => {
            let mut all = Vec::new();
            while let Some(b) = d.chunk().await.map_err(|e| e.to_string())? {
                if all.len() + b.len() > MAX_WHOLE {
                    return Err("it is too large".into());
                }
                all.extend_from_slice(&b);
            }
            all
        }
    };
    Ok((FetchResponse { status, status_text, url, body, headers }, kept))
}

/// Where the body of a response comes from.
pub(crate) enum Body {
    Whole(Vec<u8>),
    Net(Box<Download>),
}

/// [`js_fetch`], which gives a response as soon as it begins.
pub(crate) async fn js_open(
    net: &NetClient,
    mut req: JsFetch,
    mut body: Option<Upload>,
    what: Destination,
    page: &Url,
    asker: &Asker,
) -> Result<(FetchHead, Body), String> {
    let mut url = Url::parse(&req.url).map_err(|e| e.to_string())?;
    if url.scheme() == "data" {
        let (b, mime) = crate::image::data_url(url.as_str()).ok_or("invalid data: URL")?;
        let head = FetchHead { status: 200, status_text: "OK".into(), url: url.to_string(), headers: vec![("content-type".into(), mime)] };
        return Ok((head, Body::Whole(b.to_vec())));
    }
    if !matches!(url.scheme(), "http" | "https") {
        return Err(format!("{}: URL scheme is not supported", url.scheme()));
    }
    // (Whether another site's page is in the cache is nobody's business.)
    if req.cache == "only-if-cached" && req.mode != "same-origin" {
        return Err("only-if-cached needs same-origin mode".into());
    }
    let cache = match req.cache.as_str() {
        "no-store" => CacheUse::NoStore,
        "reload" => CacheUse::Reload,
        "no-cache" => CacheUse::NoCache,
        "force-cache" => CacheUse::Force,
        "only-if-cached" => CacheUse::Only,
        _ => CacheUse::Default,
    };
    let mut method = oxide_net::Method::from_bytes(req.method.as_bytes()).map_err(|_| format!("invalid method {}", req.method))?;
    let mut origin = page.origin().ascii_serialization();
    // Each redirect is a request of its own to the policy: a page's own server may send it
    // anywhere. Once another origin was involved, the response is that origin's to share.
    let (mut crossed, mut way) = (false, Vec::new());
    let (d, same_origin, opaque, credentials) = loop {
        let here = url.origin() == page.origin();
        crossed |= !here;
        let same_origin = !crossed;
        if !same_origin && req.mode == "same-origin" {
            return Err("cross-origin request in same-origin mode".into());
        }
        let opaque = !same_origin && req.mode == "no-cors";
        if opaque && !matches!(method.as_str(), "GET" | "HEAD" | "POST") {
            return Err(format!("{method} is not allowed in no-cors mode"));
        }
        let credentials = match req.credentials.as_str() {
            "omit" => false,
            "include" => true,
            _ => here,
        };
        let simple = matches!(method.as_str(), "GET" | "HEAD" | "POST") && req.headers.iter().all(|(k, v)| cors_safelisted(k, v));

        // CORS preflight for non-simple cross-origin requests.
        let unsafe_headers: Vec<String> =
            req.headers.iter().filter(|(k, v)| !cors_safelisted(k, v)).map(|(k, _)| k.to_ascii_lowercase()).collect();
        let asked = Asked { top: asker.top.origin().ascii_serialization(), origin: origin.clone(), url: url.to_string(), credentials };
        let covers = |a: &Allowed| a.covers(method.as_str(), &unsafe_headers, credentials);
        if !same_origin && !opaque && !simple && !net.preflight(&asked).is_some_and(|a| covers(&a)) {
            let mut pre = Request::subresource(url.clone(), what, asker).with_body(oxide_net::Method::OPTIONS, None, None);
            pre.follow = false;
            pre.credentials = false;
            pre.browser_headers.push(("origin".into(), origin.clone()));
            pre.browser_headers.push(("access-control-request-method".into(), method.to_string()));
            if !unsafe_headers.is_empty() {
                pre.browser_headers.push(("access-control-request-headers".into(), unsafe_headers.join(",")));
            }
            let r = tokio::time::timeout(Duration::from_secs(30), net.fetch(pre, &|_, _| {}))
                .await
                .map_err(|_| "preflight timeout".to_string())?
                .map_err(|e| e.to_string())?;
            let list = |name: &str| -> Vec<String> {
                header(&r, name).unwrap_or("").split(',').map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty()).collect()
            };
            let allowed = Allowed { methods: list("access-control-allow-methods"), headers: list("access-control-allow-headers") };
            if !r.status.is_success() || !cors_allows(&r, &origin, credentials) || !covers(&allowed) {
                net.forget_preflight(&asked);
                return Err(format!("CORS preflight for {url} was not approved"));
            }
            // (Many have the origin `null`.)
            if origin != "null" {
                net.keep_preflight(asked.clone(), allowed, header(&r, "access-control-max-age"));
            }
        }

        let mut request = Request::subresource(url.clone(), what, asker).with_body(method.clone(), body.clone(), None);
        request.headers = req.headers.clone();
        // Nobody asks the server first whether it wants others.
        if opaque {
            request.headers.retain(|(k, v)| cors_safelisted(k, v));
        }
        request.follow = false;
        request.way.clone_from(&way);
        request.credentials = credentials;
        request.cache = cache;
        if !same_origin || !matches!(request.method.as_str(), "GET" | "HEAD") {
            request.browser_headers.push(("origin".into(), origin.clone()));
        }
        let time = Duration::from_secs(30) + body.as_ref().map_or(Duration::ZERO, Upload::time);
        let d = tokio::time::timeout(time, net.open(request)).await.map_err(|_| "timeout".to_string())?.map_err(|e| e.to_string())?;
        let r = &d.head;
        // What another origin answers is only for pages it lets in, redirects too.
        if !same_origin && !opaque && !cors_allows(r, &origin, credentials) {
            // The server may have changed its mind about more than this.
            net.forget_preflight(&asked);
            return Err(format!("CORS: {url} did not allow access from {origin}"));
        }
        let moved = matches!(r.status.as_u16(), 301 | 302 | 303 | 307 | 308);
        match req.redirect.as_str() {
            "error" if moved => return Err(format!("{url} redirects, which the page doesn't want")),
            // The page may know that there is one, not where it leads.
            "manual" if moved => {
                return Ok((FetchHead { url: req.url, ..FetchHead::default() }, Body::Whole(Vec::new())));
            }
            _ => {}
        }
        let Some(next) = header(r, "location").filter(|_| moved) else { break (d, same_origin, opaque, credentials) };
        way.push(url.clone());
        if way.len() > 20 {
            return Err("too many redirects".into());
        }
        let mut next = r.url.join(next).map_err(|e| e.to_string())?;
        if next.scheme() == "http" && r.url.scheme() == "https" {
            // As the network client does: a page over HTTPS doesn't go back to HTTP.
            let _ = next.set_scheme("https");
        }
        if !matches!(next.scheme(), "http" | "https") {
            return Err(format!("{}: redirected to a URL whose scheme is not supported", next.scheme()));
        }
        if next.origin() != url.origin() {
            // Another origin mustn't get what was for this one, nor learn who asks once a
            // third is involved.
            req.headers.retain(|(k, _)| !k.eq_ignore_ascii_case("authorization"));
            if url.origin() != page.origin() {
                origin = "null".into();
            }
        }
        let s = r.status.as_u16();
        if (s == 303 && method != oxide_net::Method::HEAD) || (matches!(s, 301 | 302) && method == oxide_net::Method::POST) {
            method = oxide_net::Method::GET;
            body = None;
            req.headers.retain(|(k, _)| !k.to_ascii_lowercase().starts_with("content-"));
        }
        url = next;
    };
    if opaque {
        return Ok((FetchHead::default(), Body::Whole(Vec::new())));
    }
    let r = &d.head;
    // Cross-origin responses expose only safelisted headers and those the server lists.
    let exposed: Vec<String> =
        header(r, "access-control-expose-headers").unwrap_or("").split(',').map(|s| s.trim().to_ascii_lowercase()).collect();
    let visible = |k: &str| {
        same_origin
            || matches!(
                k,
                "cache-control" | "content-language" | "content-length" | "content-type" | "expires" | "last-modified" | "pragma"
            )
            || exposed.iter().any(|e| e == k || (e == "*" && !credentials))
    };
    let head = FetchHead {
        status: r.status.as_u16(),
        status_text: r.status.canonical_reason().unwrap_or("").to_string(),
        url: r.url.to_string(),
        headers: r
            .headers
            .iter()
            .filter(|(k, _)| k.as_str() != "set-cookie" && k.as_str() != "set-cookie2" && visible(k.as_str()))
            .filter_map(|(k, v)| Some((k.to_string(), v.to_str().ok()?.to_string())))
            .collect(),
    };
    Ok((head, Body::Net(Box::new(d))))
}

/// An `<img crossorigin>`'s file and its media type, if the page may read it: from its own
/// origin, or from one that lets it.
pub(crate) async fn fetch_cors_image(
    net: &NetClient,
    url: &Url,
    credentials: bool,
    page: &Url,
    asker: &Asker,
) -> Result<(Vec<u8>, Option<String>), String> {
    let req = JsFetch {
        url: url.to_string(),
        method: "GET".into(),
        body: None,
        headers: Vec::new(),
        mode: "cors".into(),
        credentials: if credentials { "include" } else { "same-origin" }.into(),
        redirect: "follow".into(),
        cache: "default".into(),
    };
    let (r, _) = js_fetch(net, req, None, Destination::Image, page, asker).await?;
    if !(200..300).contains(&r.status) {
        return Err(format!("HTTP {}", r.status));
    }
    let mime = r.headers.into_iter().find(|(k, _)| k == "content-type").map(|(_, v)| v);
    Ok((r.body, mime))
}

/// Fetches byte range `[start, end)` (`end` exclusive, already capped) for progressive
/// media playback using `Range` headers (or slices a `data:` URL), and whether it is all of the
/// page's own origin.
async fn fetch_media_range(
    net: &NetClient,
    url: Url,
    page: &Principal,
    asker: &Asker,
    start: u64,
    end: u64,
) -> Result<(oxide_media::engine::MediaChunk, bool), String> {
    use oxide_media::engine::MediaChunk;
    if url.scheme() == "data" {
        let (b, _) = crate::image::data_url(url.as_str()).ok_or("invalid data: URL")?;
        let total = b.len() as u64;
        if start >= total {
            return Ok((MediaChunk { offset: start, total: Some(total), data: Vec::new() }, true));
        }
        let s = start as usize;
        let e = (end as usize).clamp(s, b.len());
        return Ok((MediaChunk { offset: start, total: Some(total), data: b[s..e].to_vec() }, true));
    }
    let mut req = Request::subresource(url, Destination::Media, asker);
    req.browser_headers.push(("range".into(), format!("bytes={start}-{}", end - 1)));
    let resp = tokio::time::timeout(Duration::from_secs(30), net.fetch(req, &|_, _| {}))
        .await
        .map_err(|_| "media fetch timeout".to_string())?
        .map_err(|e| e.to_string())?;
    if !crate::guard::may_play(&resp, page.url()) {
        return Err(format!("{} is no media", resp.url));
    }
    let own = resp.way.iter().chain([&resp.url]).all(|u| page.has(u));
    let status = resp.status.as_u16();
    match status {
        206 => {
            if resp.body.len() as u64 > MAX_MEDIA_FETCH {
                return Err("media range response exceeded cap".into());
            }
            let (offset, total) =
                header(&resp, "content-range").and_then(parse_content_range).map(|(s, t)| (s.unwrap_or(start), t)).unwrap_or((start, None));
            Ok((MediaChunk { offset, total, data: resp.body.to_vec() }, own))
        }
        200 => {
            // The server ignored `Range` and returned the whole resource.
            let total = resp.body.len() as u64;
            if start >= total {
                return Ok((MediaChunk { offset: start, total: Some(total), data: Vec::new() }, own));
            }
            if start == 0 && total <= MAX_MEDIA_FETCH {
                return Ok((MediaChunk { offset: 0, total: Some(total), data: resp.body.to_vec() }, own));
            }
            let s = start as usize;
            let e = (end as usize).min(resp.body.len());
            Ok((MediaChunk { offset: start, total: Some(total), data: resp.body[s..e].to_vec() }, own))
        }
        416 => {
            let total = header(&resp, "content-range").and_then(parse_content_range).and_then(|(_, t)| t);
            Ok((MediaChunk { offset: start, total, data: Vec::new() }, own))
        }
        _ => Err(format!("HTTP {status}")),
    }
}

/// Parses an HTTP `Content-Range` header (`bytes 0-65535/123456`, `bytes 0-65535/*`,
/// or `bytes */123456`). Returns `(start, total)`.
fn parse_content_range(value: &str) -> Option<(Option<u64>, Option<u64>)> {
    let (unit, rest) = value.trim().split_once(char::is_whitespace)?;
    if !unit.eq_ignore_ascii_case("bytes") {
        return None;
    }
    let (range, total) = rest.trim().split_once('/')?;
    let total = if total.trim() == "*" { None } else { Some(total.trim().parse().ok()?) };
    let start = if range.trim() == "*" {
        None
    } else {
        let (s, _e) = range.split_once('-')?;
        Some(s.trim().parse().ok()?)
    };
    Some((start, total))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renderer_updates_are_checked() {
        let doc = oxide_html::parse("<p>a</p>");
        let (state, form) = (oxide_css::ElementState::default(), oxide_html::FormState::default());
        assert_eq!(check_update(Some(&doc), &doc, &state, &form, &MotionUpdate::default()), Ok(()));
        let far = oxide_html::NodeId(doc.len() as u32 + 5);
        let hover = oxide_css::ElementState { hover: Some(far), ..Default::default() };
        assert!(check_update(None, &doc, &hover, &form, &MotionUpdate::default()).is_err(), "hover names a node that doesn't exist");
        let mut typed = oxide_html::FormState::default();
        typed.values.insert(far, "x".into());
        assert!(check_update(None, &doc, &state, &typed, &MotionUpdate::default()).is_err());
    }

    fn resp(headers: &[(&str, &str)]) -> oxide_net::Response {
        let mut r = oxide_net::Response::synthetic(Url::parse("https://api.example.org/x").unwrap(), "text/plain", Vec::new());
        for (k, v) in headers {
            r.headers.insert(http_name(k), v.parse().unwrap());
        }
        r
    }

    fn http_name(k: &str) -> oxide_net::HeaderName {
        oxide_net::HeaderName::from_bytes(k.as_bytes()).unwrap()
    }

    #[test]
    fn cors_checks() {
        let o = "https://site.example";
        assert!(cors_allows(&resp(&[("access-control-allow-origin", "*")]), o, false));
        assert!(!cors_allows(&resp(&[("access-control-allow-origin", "*")]), o, true), "no wildcard with credentials");
        assert!(!cors_allows(&resp(&[("access-control-allow-origin", "https://other.example")]), o, false));
        assert!(!cors_allows(&resp(&[("access-control-allow-origin", o)]), o, true), "credentials need allow-credentials");
        assert!(cors_allows(&resp(&[("access-control-allow-origin", o), ("access-control-allow-credentials", "true")]), o, true));
        assert!(!cors_allows(&resp(&[]), o, false));
        assert!(cors_safelisted("Content-Type", "application/x-www-form-urlencoded; charset=UTF-8"));
        assert!(!cors_safelisted("Content-Type", "application/json"));
        assert!(!cors_safelisted("X-Token", "1"));
    }

    #[test]
    fn content_range_parsing() {
        assert_eq!(parse_content_range("bytes 0-65535/788493"), Some((Some(0), Some(788493))));
        assert_eq!(parse_content_range("BYTES 1024-2047/*"), Some((Some(1024), None)));
        assert_eq!(parse_content_range("bytes */12345"), Some((None, Some(12345))));
        assert_eq!(parse_content_range("items 0-10/20"), None);
        assert_eq!(parse_content_range("bytes nope/10"), None);
    }
}

#[cfg(test)]
mod document_tests {
    use super::*;

    /// A renderer names the document each message is about: only its own count.
    #[test]
    fn renderers_speak_only_for_their_documents() {
        let documents = Documents::default();
        let (broker, inbox) = channel();
        documents.routes().insert(0, Route { broker, link: None });
        for doc in [1, 7, u64::MAX] {
            documents.deliver(doc, FromPage::Pong(doc), None);
        }
        assert!(inbox.try_recv().is_err());
        documents.deliver(0, FromPage::Pong(5), None);
        assert!(matches!(inbox.try_recv(), Ok(BrokerMsg::Page(FromPage::Pong(5), _))));
    }

    /// Whatever the loader asks, a document of another origin isn't put in a renderer.
    #[test]
    fn a_renderer_takes_no_other_origin() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let net = {
            let _g = rt.enter();
            NetClient::new(oxide_net::HttpsMode::HttpsOnly)
        };
        let load = |url: &str| {
            Arc::new(
                rt.block_on(crate::page::load_page_with(
                    &net,
                    Url::parse(url).unwrap(),
                    None,
                    None,
                    None,
                    Default::default(),
                    Arc::new(|_| {}),
                ))
                .unwrap(),
            )
        };
        let (tx, _rx) = channel();
        let run = |page: Arc<Page>, attach: Option<(&ScriptHandle, NodeId)>| {
            spawn(
                page,
                TabId(1),
                1,
                tx.clone(),
                Arc::new(|| {}),
                net.clone(),
                rt.handle().clone(),
                &RendererMode::Thread,
                None,
                Default::default(),
                None,
                crate::storage::LocalStorage::open(None),
                &crate::sitedata::SiteData::open(None),
                attach,
                None,
                None,
            )
        };
        let page = load("data:text/html,<iframe></iframe>");
        let node = page.document.find_element("iframe").unwrap();
        let host = run(page.clone(), None).unwrap();
        assert!(run(load("data:text/html,other"), Some((&host, node))).is_none());
        assert!(run(page, Some((&host, node))).is_some_and(|h| h.is_attached()));
    }
}

#[cfg(test)]
mod hostile_tests {
    use super::*;
    use oxide_css::ElementState;
    use oxide_html::FormState;
    use oxide_js::idb::*;
    use oxide_js::{HistoryChange, MessageTarget, WsData};
    use oxide_media::engine::SinkCmd;

    use crate::ipc::{Ask, Blob};

    fn runtime(mode: oxide_net::HttpsMode) -> (tokio::runtime::Runtime, NetClient) {
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        let net = {
            let _g = rt.enter();
            NetClient::new(mode)
        };
        (rt, net)
    }

    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn of<T: Clone>(&mut self, all: &[T]) -> T {
            all[self.next() as usize % all.len()].clone()
        }

        fn node(&mut self) -> NodeId {
            NodeId(self.of(&[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 500, u32::MAX]))
        }

        fn float(&mut self) -> f32 {
            self.of(&[0.0, -1.0, 7.5, 1e30, f32::MAX, f32::MIN, f32::NAN, f32::INFINITY, f32::NEG_INFINITY])
        }

        fn num(&mut self) -> i64 {
            self.of(&[0, 1, -1, 40_000, i64::MAX, i64::MIN, i64::MAX - 1])
        }

        fn text(&mut self) -> String {
            let long = "é".repeat(100_000);
            self.of(&["", "a", "\n\0\u{7f}", "a=b; Max-Age=9223372036854775807", "text/html", "get", "é", long.as_str()]).to_string()
        }

        fn url(&mut self) -> String {
            // No name resolves: nothing here leaves the computer.
            self.of(&[
                "",
                "x",
                "data:text/html,<p>x",
                "data:,\nx",
                "https://no.invalid/a",
                "http://no.invalid:0/",
                "oxide://settings",
                "file:///C:/Windows/win.ini",
                "javascript:1",
                "about:blank",
                "ws://no.invalid/",
                "https://[::",
            ])
            .to_string()
        }

        fn motion(&mut self) -> MotionUpdate {
            use oxide_css::animate::{Part, Prop, ScriptEffect, Timing, Val};
            use oxide_css::motion::{Direction, Fill};
            // (What is refused ends the page: rare, too.)
            let seen = (self.next().is_multiple_of(30)).then(|| (NodeId(3), vec![(self.of(Prop::ALL), Val::Number(self.float()))]));
            let time = |r: &mut Self| r.of(&[0.0, 0.0, 1e-300, 0.01, -5.0, 1e8, f64::MAX, f64::NAN]);
            let frame = |r: &mut Self, at| {
                let css = r.of(&[
                    "opacity:0",
                    "width:1e38px",
                    "transform:scale(0) translate(1e30%)",
                    "all:unset;color:red",
                    ";;:",
                    "font-size:1e9em",
                ]);
                (at, css.to_string(), Default::default())
            };
            let scripts = (self.next().is_multiple_of(12)).then(|| {
                let easing = Default::default();
                let (delay, duration, iterations) = (time(self), time(self).abs(), self.of(&[1.0, 0.0, 1e300, f64::INFINITY]));
                let direction = self.of(&[Direction::Normal, Direction::AlternateReverse]);
                let timing = Timing { delay, duration, iterations, iteration_start: 0.5, direction, fill: Fill::Both, easing };
                let (time, rate) = (time(self), self.of(&[1.0, -1.0, 0.0, 1e-300, 1e300]));
                let frames = vec![frame(self, 0.0), frame(self, 1.0)];
                vec![ScriptEffect { id: 1, node: NodeId(3), part: Part::Element, timing, time, paused: false, rate, frames }]
            });
            MotionUpdate { seen: seen.into_iter().collect(), scripts, controls: Vec::new() }
        }

        fn database(&mut self, id: u32) -> IdbAsk {
            let bytes = |r: &mut Self| {
                let long = vec![0x41; 100_000];
                Blob(r.of(&[&[][..], &[0x10], &[0x50, 0], &[0x30, b'b', 0], &[0x30, 0], &[0x50, 0x50, 0x50], &long]).to_vec())
            };
            let (conn, tx, req) = (self.of(&[1, 2, id]), self.of(&[1, 5, 6, id]), self.next() as u32);
            let (store, index) = (self.of(&[0, 1, 2, u64::MAX]), self.of(&[None, Some(3), Some(u64::MAX)]));
            let range = IdbRange { lower: Some(bytes(self)), upper: None, lower_open: true, upper_open: false };
            let name = self.of(&["\"a\"", "", "null", r#""\ud800""#]).to_string();
            let op = match self.next() % 9 {
                0 | 1 => {
                    let indexes = vec![(3, vec![IndexKey { key: bytes(self), hole: self.of(&[None, Some(0), Some(u32::MAX)]) }])];
                    IdbOp::Put { store, key: Some(bytes(self)), value: bytes(self), add: true, indexes }
                }
                2 => IdbOp::Delete { store, range },
                3 => IdbOp::Count { store, index, range },
                4 => IdbOp::CreateStore { id: store, name: name.clone(), key_path: "\"-\"".into(), auto: true },
                5 => IdbOp::CreateIndex { store, id: 3, name: name.clone(), key_path: String::new(), unique: true, multi: true },
                6 => IdbOp::FillIndex { index: 3, records: vec![(bytes(self), vec![bytes(self); 3])] },
                7 => IdbOp::DeleteIndex { id: 3 },
                _ => IdbOp::Scan(IdbScan {
                    store,
                    index,
                    range,
                    back: self.of(&[true, false]),
                    unique: true,
                    after: Some((bytes(self), bytes(self))),
                    to: Some((bytes(self), None)),
                    skip: u32::MAX,
                    limit: u32::MAX,
                    some: false,
                    want: IdbWant::Values,
                }),
            };
            match self.next() % 12 {
                0 | 1 => {
                    let version = self.of(&[None, Some(1), Some(2), Some(0), Some(u64::MAX)]);
                    IdbAsk::Open { req: conn, kind: self.of(&[IdbKind::Database, IdbKind::Cache]), name, version }
                }
                2 => IdbAsk::Delete { req, name },
                3 => IdbAsk::List { req },
                4 => IdbAsk::Close { conn },
                5 => IdbAsk::Heard { conn },
                6 => IdbAsk::Begin { conn, tx, stores: vec![store], write: true, strict: true },
                7 => IdbAsk::Commit { tx },
                8 => IdbAsk::Abort { tx },
                _ => IdbAsk::Do { tx, req, op },
            }
        }

        fn message(&mut self) -> FromPage {
            let (node, id) = (self.node(), self.of(&[0u32, 1, 2, u32::MAX]));
            match self.next() % 58 {
                0 | 1 => {
                    // The state below names more nodes than an empty page has, which ends the
                    // browser's trust: rare, so that most pages live to send the rest.
                    let html = if self.next().is_multiple_of(12) {
                        ""
                    } else {
                        self.of(&["<p>a", "<video><canvas><select><option>", "<svg><g><rect></svg><input><textarea>"])
                    };
                    let mut modals = [None; oxide_css::selector::MAX_MODALS];
                    modals[0] = Some(NodeId(self.next() as u32 % 6));
                    FromPage::Update {
                        document: (self.next().is_multiple_of(2)).then(|| Arc::new(oxide_html::parse(html))),
                        url: Url::parse("data:text/html,x#frag").unwrap(),
                        state: ElementState { hover: Some(NodeId(3)), modals, ..Default::default() },
                        form: FormState { focus: Some(NodeId(4)), caret: usize::MAX, anchor: Some(usize::MAX), ..Default::default() },
                        motion: self.motion(),
                    }
                }
                2 => FromPage::Navigate { url: self.url(), post: None, replace: false, sandbox: Some(self.text()) },
                3 => FromPage::History(match self.next() % 4 {
                    0 => HistoryChange::Push { url: self.url(), entry: id, state: Some("x".repeat(oxide_js::MAX_STATE + 1)) },
                    1 => HistoryChange::Replace { url: self.url(), entry: id, state: Some("{".into()) },
                    2 => HistoryChange::At(id),
                    _ => HistoryChange::Go(self.of(&[0, -1, i32::MAX, i32::MIN])),
                }),
                4 if self.of(&[true, false]) => {
                    let target =
                        self.of(&[MessageTarget::Own, MessageTarget::Opener, MessageTarget::Window(1), MessageTarget::Child(node)]);
                    FromPage::TellWindow { target, ask: oxide_js::WindowAsk::Go(self.url()) }
                }
                4 => {
                    let post = self.of(&[true, false]).then(|| (self.text(), Vec::new()));
                    FromPage::OpenTab(oxide_js::OpenTab { url: self.url(), target: self.text(), window: 1, post })
                }
                5 => {
                    let request = FetchRequest {
                        url: self.url(),
                        method: self.text(),
                        body: None,
                        headers: vec![(self.text(), self.text())],
                        mode: self.text(),
                        credentials: self.text(),
                        redirect: self.text(),
                        cache: self.text(),
                    };
                    FromPage::Ask(self.of(&[0, 1, u32::MAX]), Ask::Fetch { id, request })
                }
                6 => FromPage::LoadScript { node, url: self.url() },
                7 => FromPage::LoadModule { url: self.url() },
                8 => FromPage::LoadImage(self.url()),
                9 => FromPage::LoadSheet(self.url()),
                10 => FromPage::GetSheetSync(self.url()),
                11 => FromPage::SetCookie(Url::parse("https://site.example/").unwrap(), self.text()),
                12 => FromPage::GetCookie(Url::parse("https://site.example/").unwrap()),
                13 => FromPage::Log(LogLevel::Log, self.text()),
                14 => FromPage::Pong(self.next()),
                15 => FromPage::ScrollTo { x: self.float(), y: self.float(), smooth: self.of(&[true, false]) },
                16 => FromPage::Pointer(match self.next() % 4 {
                    0 => PointerAsk::ScrollElement {
                        node,
                        x: self.float(),
                        y: self.float(),
                        revision: u64::MAX,
                        smooth: self.of(&[true, false]),
                    },
                    1 => PointerAsk::WheelListeners(vec![node; 5000]),
                    2 => PointerAsk::WheelDone { id, scroll: true },
                    3 => PointerAsk::Select(Some(((node, id), (node, u32::MAX)))),
                    _ => PointerAsk::PressTaken,
                }),
                17 => FromPage::EvalResult(Ok(self.text())),
                18 => FromPage::Copy(self.text()),
                19 => FromPage::OpenPicker(node),
                57 => FromPage::Complain { node, text: self.text() },
                56 => FromPage::Site(match self.next() % 5 {
                    0 => oxide_js::SiteAsk::Power(id, oxide_js::Power::Clipboard),
                    1 => oxide_js::SiteAsk::ReadClip(id),
                    2 => oxide_js::SiteAsk::WriteClip(id, self.text()),
                    3 => oxide_js::SiteAsk::Notify(id, oxide_js::Notice { title: self.text(), body: self.text(), ..Default::default() }),
                    _ => oxide_js::SiteAsk::CloseNotice(id),
                }),
                34 => {
                    let part = oxide_js::BodyPart::File { id: oxide_js::FileId(self.next() as u128), start: self.next(), len: self.next() };
                    let post = Some(crate::ipc::FormPost { content_type: self.text(), body: vec![part] });
                    FromPage::Navigate { url: self.url(), post, replace: true, sandbox: None }
                }
                35 => FromPage::ReadFileSync {
                    id: self.next(),
                    file: oxide_js::FileId(self.next() as u128),
                    start: self.next(),
                    len: self.next(),
                },
                20 => FromPage::Storage { key: Some(self.text()), value: Some(self.text()) },
                21 => FromPage::Ask(0, Ask::WsOpen { id, url: self.url(), protocols: vec![self.text()] }),
                22 => FromPage::Ask(id, Ask::WsSend { id, data: WsData::Text(self.text()) }),
                23 => FromPage::Ask(0, Ask::WsClose { id, code: Some(self.next() as u16), reason: self.text() }),
                41 => FromPage::Ask(self.of(&[0, 1]), Ask::FetchTook { id, bytes: self.next() }),
                42 => FromPage::Ask(self.of(&[0, 1]), Ask::FetchAbort { id }),
                43 => FromPage::ClientLeft(self.of(&[0, 1, u32::MAX])),
                44..=55 => FromPage::Ask(self.of(&[0, 1]), Ask::Idb(self.database(id))),
                24 => FromPage::Fullscreen(Some(node)),
                25 => FromPage::MediaSink { player: id, cmd: SinkCmd::Open { node: node.0 as _ } },
                26 => {
                    let cmd = match self.next() % 8 {
                        0 => SinkCmd::Close,
                        1 => SinkCmd::Start { epoch: 0, time: self.num(), has_audio: true },
                        2 => SinkCmd::Play,
                        3 => SinkCmd::Pause,
                        4 => SinkCmd::Stall(false),
                        5 => SinkCmd::Rate(self.float() as _),
                        6 => SinkCmd::Volume(self.float() as _),
                        _ => SinkCmd::End(self.num()),
                    };
                    FromPage::MediaSink { player: id, cmd }
                }
                27 => {
                    let (width, height) = self.of(&[(4, 2), (4, 3), (0, 2), (u32::MAX, u32::MAX), (1 << 16, 1 << 16)]);
                    let frame = oxide_media::decode::VideoFrame { pts: self.num(), duration: self.num(), width, height, nv12: vec![9; 12] };
                    FromPage::MediaVideo { player: id, epoch: 0, frame }
                }
                // As many samples as there are channels never add up here: no device opens.
                28 => {
                    let chunk = oxide_media::decode::AudioChunk { pts: self.num(), rate: 48_000, channels: 7, samples: vec![f32::NAN; 3] };
                    FromPage::MediaAudio { player: id, epoch: 0, chunk }
                }
                29 => FromPage::MediaFetch { player: id, id, url: self.url(), start: self.next(), end: self.next() },
                30 => {
                    let (width, height) = self.of(&[(1, 1), (0, 1), (1 << 16, 1 << 16), (8193, 1), (u32::MAX, 1)]);
                    FromPage::Canvas { node, width, height, pixels: crate::ipc::Blob(vec![1; 4]) }
                }
                31 => FromPage::Download { url: self.url(), name: self.text() },
                32 => FromPage::SaveData { name: self.text(), mime: self.text(), data: vec![7; 9] },
                36 => FromPage::Picture(
                    id.into(),
                    Some(Box::new(crate::picture::Picture {
                        width: self.float(),
                        height: self.float(),
                        raster_width: self.next() as u32,
                        raster_height: 1,
                        pixels: crate::ipc::Blob(vec![1; 4]),
                        moving: Some(crate::picture::Movement { plays: Some(self.next() as u32), delay: self.next() as u32 }),
                        shape_only: false,
                    })),
                ),
                37 => FromPage::Frame {
                    id: id.into(),
                    index: self.next() as u32,
                    delay: self.next() as u32,
                    pixels: crate::ipc::Blob(vec![1; 4]),
                },
                38 => FromPage::FrameEnd { id: id.into(), total: self.next() as u32 },
                39 => FromPage::ReadPictureSync { id: id.into(), url: self.url() },
                33 => FromPage::Menu { link: Some(self.url()), image: (id == 1).then(|| self.url()) },
                _ => {
                    let target = self.of(&[MessageTarget::Parent, MessageTarget::Top, MessageTarget::Child(node)]);
                    FromPage::PostMessage { target, data: self.text(), target_origin: self.url() }
                }
            }
        }
    }

    /// Thousands of messages with anything in them, as built and with bytes changed on the
    /// way: the page may end for them, the browser takes no harm, and what it passes on to
    /// the window is in order.
    #[test]
    fn a_broker_takes_any_message() {
        let (rt, net) = runtime(oxide_net::HttpsMode::HttpsOnly);
        let html = "data:text/html,<p>a<video></video><canvas></canvas><select><option>o</select><input>";
        let url = Url::parse(html).unwrap();
        let page = rt.block_on(crate::page::load_page_with(&net, url, None, None, None, Default::default(), Arc::new(|_| {}))).unwrap();
        let site = Url::parse("https://site.example/").unwrap();
        let page = Arc::new(Page { principal: Principal::of(&site), asker: Asker::page(&site), ..page });
        let (mut updates, mut ended) = (0, 0);
        for seed in 1..=24u64 {
            let (tx, rx) = channel();
            let host = spawn(
                page.clone(),
                TabId(1),
                1,
                tx,
                Arc::new(|| {}),
                net.clone(),
                rt.handle().clone(),
                &RendererMode::Thread,
                None,
                Default::default(),
                None,
                crate::storage::LocalStorage::open(None),
                &crate::sitedata::SiteData::open(None),
                None,
                None,
                None,
            )
            .unwrap();
            let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
            for i in 0..400 {
                let mut msg = rng.message();
                // Half of the pages also get messages with a few bits flipped.
                if seed % 2 == 0 && i % 4 == 0 {
                    let mut bytes = frame(&(0u64, msg)).unwrap();
                    let at = 5 + rng.next() as usize % (bytes.len() - 5);
                    bytes[at] ^= 1 << (rng.next() % 8);
                    match read_sized::<(u64, FromPage)>(&mut &bytes[..], MAX_FROM_PAGE) {
                        Ok(Some(((_, m), _))) => msg = m,
                        _ => continue,
                    }
                    // A changed address could be a real one: not from a test.
                    let text = format!("{msg:?}");
                    if text.contains("http") || text.contains("ws:") {
                        continue;
                    }
                }
                host.documents.deliver(0, msg, None);
            }
            // The user stops the page: the broker is there to hear it, or has ended it.
            host.stop();
            let deadline = Instant::now() + Duration::from_secs(60);
            loop {
                match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())).expect("an end").0 {
                    LoadEvent::Hung { .. } => break,
                    LoadEvent::Crashed { reason, .. } => {
                        assert!(reason.contains("invalid page"), "seed {seed}: {reason}");
                        ended += 1;
                        break;
                    }
                    LoadEvent::Navigate { url, post, .. } => {
                        assert!(post.is_none(), "a form with files nobody gave it");
                        assert!(["https", "http", "data", "about"].contains(&Url::parse(&url).unwrap().scheme()), "{url}");
                    }
                    LoadEvent::OpenTab { url, .. } if url.is_empty() => {}
                    LoadEvent::OpenTab { url, .. } | LoadEvent::TellWindow { ask: oxide_js::WindowAsk::Go(url), .. } => {
                        assert!(url == "about:blank" || ["https", "http"].contains(&Url::parse(&url).unwrap().scheme()), "{url}");
                    }
                    LoadEvent::History { change: HistoryChange::Push { url, .. } | HistoryChange::Replace { url, .. }, .. } => {
                        assert!(!url.contains('\n') && Url::parse(&url).is_ok(), "{url}");
                    }
                    LoadEvent::Complain { node, text, .. } => assert!(node.index() < 20 && text.len() <= 4096),
                    LoadEvent::OpenPicker { node, .. } => assert!(node.index() < 20),
                    LoadEvent::Download { url, name, .. } => assert!(url.host_str() == Some("site.example") && name.len() <= 1024),
                    LoadEvent::SaveData { name, mime, .. } => assert!(name.len() <= 1024 && mime.len() <= 256),
                    LoadEvent::Menu { link, image, .. } => {
                        assert!(link.iter().chain(&image).all(|u| matches!(u.scheme(), "http" | "https")));
                    }
                    LoadEvent::Updated { .. } => updates += 1,
                    _ => {}
                }
            }
        }
        assert!(updates > 0 && ended < 24, "{updates} updates, {ended} ended");
    }

    #[test]
    fn state_names_only_nodes_there_are() {
        let doc = oxide_html::parse("<p>a</p>");
        let form = FormState::default();
        let far = Some(NodeId(900));
        let full = ElementState { fullscreen: far, ..Default::default() };
        let mut modal = ElementState::default();
        modal.modals[2] = far;
        assert!(
            check_update(None, &doc, &full, &form, &MotionUpdate::default()).is_err()
                && check_update(None, &doc, &modal, &form, &MotionUpdate::default()).is_err()
        );
    }

    /// A server that answers each request with what `answer` says for its first line and head.
    fn server(answer: impl Fn(&str) -> String + Send + 'static) -> u16 {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for s in listener.incoming() {
                let Ok(mut s) = s else { return };
                let (mut head, mut buf) = (Vec::new(), [0; 2048]);
                while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                    match s.read(&mut buf) {
                        Ok(n) if n > 0 => head.extend(&buf[..n]),
                        _ => break,
                    }
                }
                let _ = s.write_all(answer(&String::from_utf8_lossy(&head)).as_bytes());
            }
        });
        port
    }

    fn reply(status: &str, headers: &str, body: &str) -> String {
        format!("HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n{headers}\r\n{body}", body.len())
    }

    /// A page from another site inside this one gets its style sheets, not its documents.
    #[test]
    fn only_style_sheets_are_read_as_such() {
        let (rt, net) = runtime(oxide_net::HttpsMode::Permissive);
        let port = server(|head| match head {
            h if h.contains(" /a.css") => reply("200 OK", "content-type: text/css\r\n", "p { color: red }"),
            h if h.contains(" /untyped.css") => reply("200 OK", "", "p { color: red }"),
            h if h.contains(" /untyped") => reply("200 OK", "", "<p>private"),
            _ => reply("200 OK", "content-type: text/html\r\n", "<p>private"),
        });
        let site = Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap();
        let frame = Url::parse("https://frame.example/").unwrap();
        let read = |path: &str, page: &Url| {
            let load = crate::page::SheetLoad::new(Arc::default(), Arc::new(tokio::sync::Semaphore::new(1)));
            let f =
                crate::page::fetch_sheet(net.clone(), site.join(path).unwrap(), page.clone(), Asker::page(&site), Default::default(), load);
            rt.block_on(f).is_some()
        };
        assert!(read("a.css", &site) && read("a.css", &frame) && read("page", &site));
        assert!(!read("page", &frame));
        assert!(read("untyped.css", &frame) && read("untyped", &site) && !read("untyped", &frame));
    }

    /// A page's own server can redirect its `fetch()` anywhere: what another origin
    /// answers is still only for those that origin lets in.
    #[test]
    fn a_redirect_opens_no_other_origin() {
        let (rt, net) = runtime(oxide_net::HttpsMode::Permissive);
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let heard = seen.clone();
        let other = server(move |head| {
            heard.lock().unwrap().push(head.to_ascii_lowercase());
            match head {
                h if h.contains("?") => {
                    let age = if h.contains("?long") { 600 } else { 0 };
                    let says = format!("access-control-allow-headers: X-One\r\naccess-control-max-age: {age}\r\n");
                    reply("200 OK", &format!("access-control-allow-origin: *\r\n{says}"), "shared")
                }
                h if h.contains(" /open") => reply("200 OK", "access-control-allow-origin: *\r\n", "shared"),
                _ => reply("200 OK", "", "private"),
            }
        });
        let own = server(move |head| {
            let to = |path: &str| reply("302 Found", &format!("location: http://127.0.0.1:{other}{path}\r\n"), "");
            match head.split(' ').nth(1).unwrap_or("") {
                "/open?long" => to("/open?long"),
                "/open?never" => to("/open?never"),
                "/open" => to("/open"),
                "/private" => to("/private"),
                "/same" => reply("302 Found", "location: /end\r\n", ""),
                "/loop" => reply("302 Found", "location: /loop\r\n", ""),
                _ => reply("200 OK", "", "own"),
            }
        });
        let page = Url::parse(&format!("http://127.0.0.1:{own}/")).unwrap();
        let get = |path: &str, headers: Vec<(String, String)>| {
            let url = page.join(path).unwrap().to_string();
            let (mode, credentials) = ("cors".into(), "same-origin".into());
            let req = FetchRequest {
                url,
                method: "GET".into(),
                body: None,
                headers,
                mode,
                credentials,
                redirect: "follow".into(),
                cache: "default".into(),
            };
            rt.block_on(js_fetch(&net, req, None, Destination::Fetch, &page, &Asker::page(&page)))
                .map(|(r, _)| String::from_utf8(r.body).unwrap())
        };
        assert_eq!(get("/same", Vec::new()).as_deref(), Ok("own"));
        assert_eq!(get("/open", Vec::new()).as_deref(), Ok("shared"));
        let e = get("/private", Vec::new()).unwrap_err();
        assert!(e.contains("CORS"), "{e}");
        assert!(get("/loop", Vec::new()).unwrap_err().contains("redirects"));
        assert!(seen.lock().unwrap().iter().all(|h| h.contains(&format!("origin: http://127.0.0.1:{own}"))));
        // Headers that need asking first don't follow a redirect unasked.
        seen.lock().unwrap().clear();
        assert!(get("/private", vec![("x-secret".into(), "1".into())]).is_err());
        {
            let seen = seen.lock().unwrap();
            assert!(seen.len() == 1 && seen[0].starts_with("options") && !seen[0].contains("x-secret: 1"), "{seen:?}");
        }
        // One that may be sent is asked about once for as long as the server says.
        for (path, asks) in [("/open?long", 1), ("/open?never", 2)] {
            seen.lock().unwrap().clear();
            for _ in 0..2 {
                assert_eq!(get(path, vec![("x-one".into(), "1".into())]).as_deref(), Ok("shared"));
            }
            let options = seen.lock().unwrap().iter().filter(|h| h.starts_with("options")).count();
            assert_eq!((options, seen.lock().unwrap().len()), (asks, asks + 2), "{path}");
            // Another header is another question.
            assert!(get(path, vec![("x-two".into(), "1".into())]).is_err());
            net.clear_cache();
        }
        // Nor does one that the page may not read the answer of have them.
        seen.lock().unwrap().clear();
        let ask = |mode: &str, cache: &str| {
            let req = FetchRequest {
                url: page.join("/private").unwrap().to_string(),
                method: "GET".into(),
                body: None,
                headers: vec![("x-secret".into(), "1".into()), ("accept-language".into(), "de".into())],
                mode: mode.into(),
                credentials: "omit".into(),
                redirect: "follow".into(),
                cache: cache.into(),
            };
            rt.block_on(js_fetch(&net, req, None, Destination::Fetch, &page, &Asker::page(&page)))
        };
        assert!(ask("no-cors", "default").is_ok_and(|(r, _)| r.body.is_empty()));
        {
            let seen = seen.lock().unwrap();
            assert!(seen.len() == 1 && !seen[0].contains("x-secret") && seen[0].contains("accept-language: de"), "{seen:?}");
        }
        // Whether something is in the cache is told of one's own origin only.
        assert!(ask("no-cors", "only-if-cached").is_err() && ask("cors", "only-if-cached").is_err());
    }
}

#[cfg(test)]
mod size_tests {
    use super::*;

    /// What a resize looks at is kept for as long as the document is the same, and has the
    /// sheet of a component once.
    #[test]
    fn sheets_of_components_are_read_once() {
        let one = "<x-a><template shadowrootmode=open><style>p{width:5vw}</style><p>a</template></x-a>";
        let load = |html: &str| {
            let url = Url::parse(&format!("data:text/html,{html}")).unwrap();
            crate::page::load_blocking(url, Default::default()).unwrap()
        };
        let (p, other) = (load(&one.repeat(20)), load("<p>x"));
        let s = Sized::of(&p, &[]);
        assert_eq!((s.shadow.len(), s.units), (1, true));
        assert!(s.is_of(&p) && s.is_of(&p.clone()) && !s.is_of(&other));
        assert!(!Sized::of(&other, &[]).units);
    }
}
