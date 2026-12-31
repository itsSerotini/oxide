//! The renderer: runs a page's DOM and JavaScript, and those of the frames in it that have
//! its origin ([`Doc`]). It has no network access and no
//! styling or painting; everything it needs from the browser goes through a [`Link`].
//!
//! It runs either as a thread in the browser process (single-process mode and tests) or
//! as its own sandboxed process, `oxide --renderer`, talking over stdin/stdout ([`main`]).
//!
//! Event loop, per iteration:
//! 1. wait for a message (pointer, key, fetch/script result, resize) or the next timer;
//! 2. run due timers (microtasks run after every task inside the runtime);
//! 3. forward network requests and console output to the browser;
//! 4. if the DOM or the interaction state changed, send an [`FromPage::Update`].

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

use oxide_html::NodeId;
use oxide_js::{HostRequest, Runtime};
use oxide_media::engine::{Engine, Event as MediaEvent};
use url::Url;

use crate::ipc::{
    Ask, Blob, FetchRequest, FormPost, FromPage, HostMsg, MotionUpdate, PageInit, PicturePixels, PointerAsk, ToPage, read_frame,
    write_frame,
};
use crate::page::PageScript;

/// The renderer's connection to the browser.
pub trait Link: Send + Sync {
    fn send(&self, msg: FromPage);
    /// `document.cookie` (synchronous: blocks until the browser answers).
    fn get_cookie(&self, url: &Url) -> String;
    /// A script, or a module, for a worker (blocks the calling thread until the browser
    /// answers; many threads may call it at the same time).
    fn load_script(&self, url: &Url, module: bool, main: bool) -> Result<String, String>;
    /// A piece of a file the user gave to a document here (blocks likewise).
    fn read_file(&self, file: oxide_js::FileId, start: u64, len: u64) -> Option<Vec<u8>>;
    /// A picture the page shows, for a canvas (blocks likewise).
    fn read_picture(&self, url: &str) -> Option<PicturePixels>;
    /// The files of a stylesheet the browser has loaded for the page (blocks until the
    /// browser answers).
    fn sheet_parts(&self, url: &str) -> Option<Arc<Vec<oxide_css::sheets::SheetPart>>>;
    /// The link of another document in this renderer.
    fn for_document(&self, doc: u64) -> Option<Arc<dyn Link>>;
}

struct SheetBridge(Arc<dyn Link>);

impl oxide_js::SheetSource for SheetBridge {
    fn parts(&self, url: &str) -> Option<Arc<Vec<oxide_css::sheets::SheetPart>>> {
        self.0.sheet_parts(url)
    }
}

struct PictureBridge(Arc<dyn Link>);

impl oxide_js::PictureSource for PictureBridge {
    fn picture(&self, key: &str) -> Option<oxide_js::PicturePixels> {
        let PicturePixels { width, height, own, pixels, clean } = self.0.read_picture(key)?;
        Some(oxide_js::PicturePixels { width, height, own, pixels: pixels.0, clean })
    }

    fn decode(&self, file: Vec<u8>) -> Option<oxide_js::PicturePixels> {
        // On a thread where a decoder's panic costs the picture only.
        let decode = move || crate::picture::decode(&Arc::new(Blob(file)), crate::picture::PictureKind::Raster);
        let p = std::thread::Builder::new().name(crate::picture::THREAD.into()).spawn(decode).ok()?.join().ok()??;
        let (width, height, own) = (p.raster_width, p.raster_height, (p.width, p.height));
        Some(oxide_js::PicturePixels { width, height, own, pixels: p.pixels.0, clean: true })
    }
}

struct CookieBridge(Arc<dyn Link>);

impl oxide_js::CookieStore for CookieBridge {
    fn get(&self, url: &Url) -> String {
        self.0.get_cookie(url)
    }

    fn set(&self, url: &Url, value: &str) {
        self.0.send(FromPage::SetCookie(url.clone(), value.to_string()));
    }
}

/// The workers of all documents, by document and number: what the browser answers them goes
/// straight there, whatever their page is doing.
#[derive(Default)]
struct Workers(std::sync::Mutex<std::collections::HashMap<(u64, u32), oxide_js::WorkerInbox>>);

impl Workers {
    fn all(&self) -> std::sync::MutexGuard<'_, std::collections::HashMap<(u64, u32), oxide_js::WorkerInbox>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Workers ask the browser through the link, and reach the page through its inbox.
struct WorkerBridge {
    link: Arc<dyn Link>,
    inbox: Mailbox,
    workers: Arc<Workers>,
}

impl oxide_js::WorkerHost for WorkerBridge {
    fn load_script(&self, url: &Url) -> Result<String, String> {
        self.link.load_script(url, false, false)
    }

    fn load_main(&self, url: &Url, module: bool) -> Result<String, String> {
        self.link.load_script(url, module, true)
    }

    fn load_module(&self, url: &Url) -> Result<String, String> {
        self.link.load_script(url, true, false)
    }

    fn joined(&self, worker: u32, inbox: oxide_js::WorkerInbox) {
        self.workers.all().insert((self.inbox.doc, worker), inbox);
    }

    fn left(&self, worker: u32) {
        self.workers.all().remove(&(self.inbox.doc, worker));
        self.link.send(FromPage::ClientLeft(worker));
    }

    fn request(&self, worker: u32, req: HostRequest) {
        if let Ok(ask) = ask(req) {
            self.link.send(FromPage::Ask(worker, ask));
        }
    }

    fn read_file(&self, id: oxide_js::FileId, start: u64, len: u64) -> Option<Vec<u8>> {
        self.link.read_file(id, start, len)
    }

    fn to_page(&self, event: oxide_js::WorkerEvent) {
        self.inbox.send(Inbox::Worker(event));
    }

    fn log(&self, level: oxide_js::LogLevel, msg: String) {
        self.link.send(FromPage::Log(level, msg));
    }
}

/// What the page loop waits for: the browser's messages, and the media engine's events.
enum Inbox {
    Host(HostMsg),
    /// Show a document in an `<iframe>` element of document `parent`.
    Open {
        parent: u64,
        node: NodeId,
        init: Box<PageInit>,
    },
    /// The document is over.
    Close,
    Media(MediaEvent),
    /// From one of the page's workers.
    Worker(oxide_js::WorkerEvent),
    /// The script engine has work for the page's thread (`Runtime::wake_with`).
    Engine,
    /// The browser dropped the page (its channel closed).
    Closed,
}

/// The page loop's inbox, for messages about one document.
struct Mailbox {
    doc: u64,
    tx: std::sync::Mutex<Sender<(u64, Inbox)>>,
}

impl Mailbox {
    fn new(doc: u64, tx: &Sender<(u64, Inbox)>) -> Self {
        Self { doc, tx: std::sync::Mutex::new(tx.clone()) }
    }

    fn send(&self, m: Inbox) {
        let _ = self.tx.lock().unwrap_or_else(|e| e.into_inner()).send((self.doc, m));
    }
}

/// The media engine's output: events to the page loop, pictures, audio and sink commands
/// to the browser.
struct MediaOut {
    inbox: Mailbox,
    link: Arc<dyn Link>,
}

impl oxide_media::engine::Output for MediaOut {
    fn event(&self, e: MediaEvent) {
        self.inbox.send(Inbox::Media(e));
    }
    fn sink(&self, player: u32, cmd: oxide_media::engine::SinkCmd) {
        self.link.send(FromPage::MediaSink { player, cmd });
    }
    fn video(&self, player: u32, epoch: u32, frame: oxide_media::decode::VideoFrame) {
        self.link.send(FromPage::MediaVideo { player, epoch, frame });
    }
    fn audio(&self, player: u32, epoch: u32, chunk: oxide_media::decode::AudioChunk) {
        self.link.send(FromPage::MediaAudio { player, epoch, chunk });
    }
    fn fetch(&self, player: u32, id: u32, url: String, start: u64, end: u64) {
        self.link.send(FromPage::MediaFetch { player, id, url, start, end });
    }
}

/// The page's inbox thread: forwards the browser's messages to the page loop, except
/// hang pings, which it answers itself once the page shows it's alive: it finished a
/// task since the ping arrived, is waiting for work, or is parsing and compiling a script
/// (seconds for a big bundle, but it always ends). A script stuck in a loop does none of
/// these, so its ping goes unanswered and the browser's watchdog takes over.
fn answer_and_forward(
    rx: Receiver<(u64, ToPage)>,
    tx: Sender<(u64, Inbox)>,
    progress: &oxide_js::Progress,
    link: &dyn Link,
    workers: &Workers,
) {
    let mut pictures = crate::picture::Pictures::default();
    let mut ping: Option<(u64, u64)> = None; // (seq, tasks when it arrived)
    loop {
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok((_, ToPage::Host(HostMsg::Ping(seq)))) => ping = Some((seq, progress.tasks())),
            Ok((doc, ToPage::Host(HostMsg::Answer(worker, a)))) if worker != 0 => {
                if let Some(w) = workers.all().get(&(doc, worker)) {
                    w.answer(a);
                }
            }
            Ok((doc, m)) => {
                let m = match m {
                    ToPage::Host(m) => Inbox::Host(m),
                    ToPage::Open { parent, node, init } => Inbox::Open { parent, node, init: Box::new(init) },
                    ToPage::Close => {
                        pictures.close(doc);
                        Inbox::Close
                    }
                    // Whatever the page is busy with.
                    ToPage::Picture(job) => {
                        if let Some(link) = link.for_document(doc) {
                            pictures.take(doc, link, job);
                        }
                        continue;
                    }
                    // Answers to blocking requests go to who asked (`pump_stdin`).
                    ToPage::Init(_)
                    | ToPage::Cookie(_)
                    | ToPage::Script(..)
                    | ToPage::FileRead(..)
                    | ToPage::PictureRead(..)
                    | ToPage::Sheet(..) => continue,
                };
                if tx.send((doc, m)).is_err() {
                    return;
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                let _ = tx.send((0, Inbox::Closed));
                return;
            }
        }
        if let Some((seq, tasks)) = ping
            && (progress.tasks() != tasks || progress.idle() || progress.compiling())
        {
            link.send(FromPage::Pong(seq));
            ping = None;
        }
    }
}

/// How far a document is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Load {
    /// Its scripts are running, or modules are on their way.
    Scripts,
    /// `DOMContentLoaded` has fired. `load` waits for the first layout, as handlers measure
    /// things; but not for long, as nobody lays out what isn't shown.
    Layout(Instant),
    /// `load` waits for the frames in it, until then.
    Frames(Instant),
    /// `load` has fired.
    Done,
}

/// How long `load` waits for a layout.
const LAYOUT_WAIT: Duration = Duration::from_millis(500);

/// How long `load` waits for a layout with the last picture in it.
const PICTURE_WAIT: Duration = Duration::from_millis(300);

/// How long `load` waits for frames and images. One that takes longer shouldn't hold the page up.
const FRAMES_WAIT: Duration = Duration::from_secs(10);

/// One document: the page's own, or that of a same-origin frame.
struct Doc {
    /// Its number, which its messages carry.
    no: u64,
    /// Its realm in the runtime.
    realm: u32,
    /// The document around it, and the `<iframe>` element there.
    place: Option<(u64, NodeId)>,
    link: Arc<dyn Link>,
    /// Decodes for its media elements, once it has any.
    media: Option<Engine>,
    load: Load,
    /// The `<iframe>`s that had their `load`.
    frames: std::collections::HashSet<NodeId>,
    scripts: usize,
    /// Those of them still to run, each with its place in [`PageInit::scripts`].
    queue: VecDeque<(usize, PageScript)>,
    start: Instant,
}

/// Everything the page's thread runs.
struct Renderer {
    rt: Runtime,
    docs: Vec<Doc>,
    inbox: Sender<(u64, Inbox)>,
    workers: Arc<Workers>,
}

/// Runs the page, and the frames the browser puts in it, until `rx` closes (the browser
/// dropped it or navigated away).
pub fn run_page(mut init: PageInit, rx: Receiver<(u64, ToPage)>, link: Arc<dyn Link>) {
    crate::sampler::start_if_requested();
    let start = Instant::now();
    // The inbox thread answers hang pings from the start: building the runtime (the
    // prelude, the media probe) is Oxide's own bounded work, and can take a while on a
    // loaded machine.
    let progress = Arc::new(oxide_js::Progress::default());
    progress.set_compiling(true);
    let (inbox_tx, inbox) = channel::<(u64, Inbox)>();
    let workers = Arc::new(Workers::default());
    {
        let tx = inbox_tx.clone();
        let (progress, link, workers) = (progress.clone(), link.clone(), workers.clone());
        let _ = std::thread::Builder::new()
            .name("oxide-page-inbox".into())
            .spawn(move || answer_and_forward(rx, tx, &progress, &*link, &workers));
    }
    let mut rt = Runtime::with_media((*init.document).clone(), init.url.clone(), init.media);
    rt.set_progress(progress.clone());
    rt.set_identity(init.principal.clone(), init.base.clone(), !init.no_scripts);
    rt.set_wants(init.wants.clone());
    rt.shown_as(init.document.clone());
    {
        let engine = Mailbox::new(0, &inbox_tx);
        rt.wake_with(Arc::new(move || engine.send(Inbox::Engine)));
    }
    let mut r = Renderer { rt, docs: Vec::new(), inbox: inbox_tx, workers };
    let page = Doc {
        no: 0,
        realm: 0,
        place: None,
        link: link.clone(),
        media: None,
        load: Load::Scripts,
        frames: Default::default(),
        scripts: init.scripts.len(),
        queue: VecDeque::new(),
        start,
    };
    // (Not kept: what a script is made of goes once it has run.)
    let scripts = std::mem::take(&mut init.scripts);
    r.start(page, &init, scripts, || progress.set_compiling(false));

    loop {
        // No script can run any more: end this page (the browser reports why).
        if r.rt.out_of_memory() {
            link.send(FromPage::OutOfMemory);
            return;
        }
        progress.set_idle(true);
        let waiting = r.docs.iter().filter_map(|d| match d.load {
            Load::Layout(until) | Load::Frames(until) => Some(until),
            _ => None,
        });
        let msg = match r.rt.next_deadline().into_iter().chain(waiting).min() {
            Some(d) => match inbox.recv_timeout(d.saturating_duration_since(Instant::now())) {
                Ok(m) => Some(m),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => break,
            },
            None => match inbox.recv() {
                Ok(m) => Some(m),
                Err(_) => break,
            },
        };
        progress.set_idle(false);
        // Handle everything already queued before publishing once.
        let mut batch: Vec<(u64, Inbox)> = msg.into_iter().collect();
        batch.extend(inbox.try_iter());
        for (doc, m) in batch {
            if matches!(m, Inbox::Closed) {
                return;
            }
            r.receive(doc, m);
        }
        // Timers of frames that are gone don't run any more.
        r.rt.sweep_frames();
        r.rt.run_timers(Instant::now());
        r.rt.sweep_frames();
        r.settle();
    }
}

impl Renderer {
    fn find(&self, no: u64) -> Option<usize> {
        self.docs.iter().position(|d| d.no == no)
    }

    /// Starts a new document's scripts. `ready` is called when its runtime is set up.
    fn start(&mut self, mut doc: Doc, init: &PageInit, scripts: Arc<Vec<PageScript>>, ready: impl FnOnce()) {
        let (rt, link) = (&mut self.rt, doc.link.clone());
        rt.select(doc.realm);
        rt.set_cookie_store(Arc::new(CookieBridge(link.clone())));
        rt.set_sheet_source(Arc::new(SheetBridge(link.clone())));
        rt.set_picture_source(Arc::new(PictureBridge(link.clone())));
        if init.depth > 0 {
            rt.set_framed(init.depth);
        }
        if let Some(name) = &init.opened {
            rt.set_opened(name);
        }
        if let Some(state) = &init.state {
            rt.set_history_state(state);
        }
        rt.set_local_storage(init.local_storage.clone().unwrap_or_default(), init.local_storage.is_some());
        let (inbox, workers) = (Mailbox::new(doc.no, &self.inbox), self.workers.clone());
        rt.set_worker_host(Arc::new(WorkerBridge { link: link.clone(), inbox, workers }));
        rt.set_media_caps(oxide_media::decode::probe);
        ready();

        let (no, loaded) = (doc.no, doc.load == Load::Done);
        // They are in the order they run in; module scripts do once their imports have loaded.
        if !init.no_scripts && !loaded {
            doc.queue = Arc::unwrap_or_clone(scripts).into_iter().enumerate().collect();
        }
        // The parser's own, all of them: one a page moves before its turn isn't a new one.
        for (_, s) in &doc.queue {
            self.rt.mark_script(s.node);
        }
        self.docs.push(doc);
        if !init.no_scripts && !loaded {
            self.rt.start_async_scripts();
            self.service(no);
        }
        self.run_ready(no);
        self.settle();
    }

    /// Runs the document's scripts in their order, as far as they are here: one that is
    /// still coming holds up those behind it.
    fn run_ready(&mut self, no: u64) {
        // (Selected again for each: a script can close the frame it is in.)
        while let Some(i) = self.select(no) {
            let d = &mut self.docs[i];
            if d.queue.front().is_none_or(|(_, s)| s.source.is_none()) {
                return;
            }
            let Some((_, s)) = d.queue.pop_front() else { return };
            let Some(source) = s.source else { return };
            if s.module {
                self.rt.run_module(Some(s.node), s.external.then_some(s.name.as_str()), source);
            } else {
                match source {
                    Ok(src) => self.rt.run_source(Some(s.node), &src, &s.name),
                    Err(e) => d.link.send(FromPage::Log(oxide_js::LogLevel::Warn, format!("script {} failed to load: {e}", s.name))),
                }
            }
            self.service(no);
        }
    }

    /// Reports what every document did since the last time.
    fn settle(&mut self) {
        // Frames' scripts reach each other: any of them may have work for the browser.
        let all: Vec<u64> = self.docs.iter().map(|d| d.no).collect();
        for &no in &all {
            self.service(no);
        }
        // From the inside out: a frame's `load` comes before that of the page around it.
        for &no in all.iter().rev() {
            self.finish_loading(no);
        }
        for no in all {
            self.service(no);
            self.publish(no);
        }
        self.rt.select(0);
    }

    /// Selects document `no` in the runtime.
    fn select(&mut self, no: u64) -> Option<usize> {
        let i = self.find(no)?;
        self.rt.select(self.docs[i].realm);
        Some(i)
    }

    /// `DOMContentLoaded` waits for module scripts, whose imports arrive in the loop.
    fn finish_loading(&mut self, no: u64) {
        let Some(i) = self.select(no) else { return };
        match self.docs[i].load {
            Load::Scripts if self.docs[i].queue.is_empty() && !self.rt.modules_pending() => {
                // Without scripts there is nothing to measure.
                let wait = if self.docs[i].scripts > 0 || self.docs[i].place.is_none() { LAYOUT_WAIT } else { Duration::ZERO };
                self.docs[i].load = Load::Layout(Instant::now() + wait);
                self.rt.lifecycle("interactive");
                self.service(no);
                self.publish(no);
                let d = &self.docs[i];
                d.link.send(FromPage::ScriptsRan { count: d.scripts, ms: d.start.elapsed().as_millis() as u64 });
            }
            Load::Layout(until) if self.rt.laid_out() || Instant::now() >= until => {
                self.docs[i].load = Load::Frames(Instant::now() + FRAMES_WAIT);
                self.finish_loading(no);
            }
            Load::Frames(until)
                if Instant::now() < until && (self.rt.images_pending() || self.rt.scripts_pending() || self.awaits_frames(i)) => {}
            // Scripts measure pictures at `load`, so it comes after a layout that has them.
            Load::Frames(until) if Instant::now() < until && self.rt.image_came().is_some() => {
                let due = self.rt.image_came().map_or(until, |t| t + PICTURE_WAIT);
                if due < until {
                    self.docs[i].load = Load::Frames(due);
                    self.finish_loading(no);
                }
            }
            Load::Frames(_) => {
                self.docs[i].load = Load::Done;
                self.rt.lifecycle("complete");
                self.service(no);
                self.publish(no);
                self.frame_loaded(i);
            }
            _ => {}
        }
    }

    /// Whether document `i` (which is selected) has frames that are still loading.
    fn awaits_frames(&self, i: usize) -> bool {
        let shown = &self.docs[i].frames;
        self.rt.with_document(|doc| {
            let is = |n: NodeId, f: &dyn Fn(&oxide_html::ElementData) -> bool| doc.element(n).is_some_and(f);
            let iframes = doc.descendants_and_shadows(oxide_html::Document::ROOT).filter(|&n| is(n, &|e| &*e.name == "iframe"));
            // Those the browser shows (see `FrameTree::sync`). Lazy ones hold nothing up.
            let shows = iframes.take(crate::frames::MAX_FRAMES_PER_PAGE);
            shows.filter(|&n| !is(n, &|e| e.attr("loading").is_some_and(|l| l.eq_ignore_ascii_case("lazy")))).any(|n| !shown.contains(&n))
        })
    }

    /// `load` at the `<iframe>` element that shows document `i`.
    fn frame_loaded(&mut self, i: usize) {
        if let Some((parent, node)) = self.docs[i].place
            && let Some(p) = self.select(parent)
            && self.rt.is_connected(node)
        {
            self.docs[p].frames.insert(node);
            self.rt.fire(node, "load");
        }
    }

    fn receive(&mut self, no: u64, msg: Inbox) {
        if let Inbox::Open { parent, node, init } = msg {
            return self.open(no, parent, node, *init);
        }
        // Messages for a document that has closed meanwhile have nobody to go to.
        let Some(i) = self.select(no) else { return };
        match msg {
            Inbox::Closed | Inbox::Open { .. } => {}
            Inbox::Engine => {} // `run_timers` runs it
            Inbox::Close => {
                let gone = match self.docs[i].place {
                    Some((parent, node)) => self.select(parent).is_none() || !self.rt.is_connected(node),
                    None => return,
                };
                let d = self.docs.remove(i);
                self.rt.close_frame(d.realm, gone);
                // The frames inside went with it.
                let rt = &self.rt;
                self.docs.retain(|d| rt.is_open(d.realm));
            }
            Inbox::Media(e) => self.rt.media_event(&e),
            Inbox::Worker(e) => self.rt.worker_event(e),
            Inbox::Host(HostMsg::Eval(src)) => {
                let r = self.rt.eval_console(&src);
                // Output the code produced (console.log in it) comes before its value.
                self.service(no);
                self.docs[i].link.send(FromPage::EvalResult(r));
            }
            Inbox::Host(HostMsg::MediaClock { player, epoch, time, playing }) => {
                if let Some(m) = &mut self.docs[i].media {
                    m.clock(player, epoch, time, playing);
                }
            }
            Inbox::Host(HostMsg::MediaData { player, id, result }) => {
                if let Some(m) = &mut self.docs[i].media {
                    m.media_data(player, id, result);
                }
            }
            Inbox::Host(HostMsg::PageScript { index, source }) => {
                if let Some((_, s)) = self.docs[i].queue.iter_mut().find(|(n, s)| *n == index && s.source.is_none()) {
                    s.source = Some(source);
                    self.run_ready(no);
                }
            }
            Inbox::Host(HostMsg::FrameLoaded { node, remote }) => {
                if !self.rt.is_connected(node) {
                    return;
                }
                if remote {
                    self.rt.frame_is_remote(node);
                } else if self.docs.iter().any(|d| d.place == Some((no, node))) {
                    // Its own scripts come first: see `finish_loading`.
                    return;
                }
                self.docs[i].frames.insert(node);
                self.rt.fire(node, "load");
            }
            Inbox::Host(m) => {
                let link = self.docs[i].link.clone();
                handle(&mut self.rt, m, &*link);
            }
        }
    }

    /// Shows a document in the `<iframe>` element `node` of document `parent`.
    fn open(&mut self, no: u64, parent: u64, node: NodeId, mut init: PageInit) {
        let start = Instant::now();
        let Some(p) = self.find(parent) else { return };
        let Some(link) = self.docs[p].link.for_document(no) else { return };
        let doc = oxide_js::FrameDocument {
            document: (*init.document).clone(),
            url: init.url.clone(),
            principal: init.principal.clone(),
            base: init.base.clone(),
            scripts: !init.no_scripts,
            media: init.media,
            wants: init.wants.clone(),
        };
        // A document scripts already filled is loaded, as far as they are concerned.
        let Some((realm, loaded)) = self.rt.open_frame(self.docs[p].realm, node, doc) else { return };
        if !loaded {
            self.rt.select(realm);
            self.rt.shown_as(init.document.clone());
        }
        let rt = &self.rt;
        self.docs.retain(|d| rt.is_open(d.realm));
        let doc = Doc {
            no,
            realm,
            place: Some((parent, node)),
            link,
            media: None,
            load: if loaded { Load::Done } else { Load::Scripts },
            frames: Default::default(),
            scripts: init.scripts.len(),
            queue: VecDeque::new(),
            start,
        };
        let scripts = std::mem::take(&mut init.scripts);
        self.start(doc, &init, scripts, || ());
        // (Nothing yet, if a script has already said what the element is to show instead.)
        if loaded && let Some(i) = self.find(no) {
            let source = |d: &oxide_html::Document| crate::frames::iframe_source(d, node, &init.base);
            let waits = |d: &oxide_html::Document| source(d).is_some_and(|s| s.url.as_str() != "about:blank");
            if self.select(parent).is_some() && !self.rt.with_document(waits) {
                self.frame_loaded(i);
            }
        }
    }

    /// Forwards console output and the document's requests to the browser.
    fn service(&mut self, no: u64) {
        let Some(i) = self.select(no) else { return };
        let link = self.docs[i].link.clone();
        for (level, msg) in self.rt.take_console() {
            link.send(FromPage::Log(level, msg.chars().take(500).collect()));
        }
        for req in self.rt.take_requests() {
            match req {
                HostRequest::Media(cmd) => {
                    // The browser only opens sinks for elements its copy of the DOM has.
                    if matches!(cmd, oxide_media::engine::Command::AttachSource { .. } | oxide_media::engine::Command::AttachUrl { .. }) {
                        self.publish(no);
                    }
                    let inbox = &self.inbox;
                    let out = || Arc::new(MediaOut { inbox: Mailbox::new(no, inbox), link: link.clone() });
                    self.docs[i].media.get_or_insert_with(|| Engine::new(oxide_media::decode::probe(), out())).command(cmd);
                }
                HostRequest::Navigate(_) | HostRequest::Replace(_) | HostRequest::Submit { .. } => {
                    let sandbox = self.sandbox_around(i);
                    request(&*link, req, sandbox);
                }
                // The browser looks at its own copy for what to show, and where.
                HostRequest::OpenPicker(node) => {
                    self.publish(no);
                    link.send(FromPage::OpenPicker(node));
                }
                HostRequest::Complain { node, text } => {
                    self.publish(no);
                    link.send(FromPage::Complain { node, text });
                }
                // A frame that was put in just now can be the one.
                HostRequest::OpenTab(ref open) if !open.target.is_empty() => {
                    self.publish(no);
                    request(&*link, req, None);
                }
                req => request(&*link, req, None),
            }
        }
    }

    /// The `sandbox` attribute of the `<iframe>` that shows document `i`, as it is now.
    fn sandbox_around(&mut self, i: usize) -> Option<String> {
        let (parent, node) = self.docs[i].place?;
        let realm = self.docs[self.find(parent)?].realm;
        self.rt.select(realm);
        let sandbox = self.rt.with_document(|d| d.element(node).and_then(|e| e.attr("sandbox")).map(str::to_string));
        self.rt.select(self.docs[i].realm);
        sandbox
    }

    /// Sends the DOM (if it changed) and the interaction state to the browser.
    fn publish(&mut self, no: u64) {
        let Some(i) = self.select(no) else { return };
        let (rt, link) = (&mut self.rt, &self.docs[i].link);
        let dom = rt.take_dirty();
        let interaction = rt.take_interaction_dirty();
        if dom || interaction {
            let document = dom.then(|| Arc::new(rt.with_document(|d| d.clone())));
            let oxide_js::MotionNews { seen, scripts, controls } = rt.motion_update(document.clone());
            let motion = MotionUpdate { seen, scripts, controls };
            link.send(FromPage::Update { document, url: rt.url(), state: rt.element_state(), form: rt.form_state(), motion });
        }
        // After the DOM: the browser only accepts frames for canvases its copy has.
        for (node, width, height, pixels) in rt.take_canvas_frames() {
            link.send(FromPage::Canvas { node, width, height, pixels: Blob(pixels) });
        }
    }
}

fn handle(rt: &mut Runtime, msg: HostMsg, link: &dyn Link) {
    // Node ids come from the browser's layout, which can lag behind the DOM for a
    // moment: ignore ids this document doesn't have.
    let n = rt.with_document(|d| d.len());
    let known = |id: &oxide_html::NodeId| id.index() < n;
    let msg = match msg {
        HostMsg::PointerMove(Some(id))
        | HostMsg::PointerDown(Some(id), _)
        | HostMsg::PointerUp(Some(id), _)
        | HostMsg::Click(id)
        | HostMsg::Motion { node: id, .. }
            if !known(&id) =>
        {
            return;
        }
        m => m,
    };
    match msg {
        HostMsg::PointerMove(n) => rt.pointer_move(n),
        HostMsg::PointerPos(x, y) => rt.pointer_pos(x, y),
        HostMsg::PointerDown(n, b) => {
            rt.activate();
            rt.pointer_down(n, b);
        }
        HostMsg::PointerUp(n, b) => rt.pointer_up(n, b),
        HostMsg::Click(node) => rt.click(node),
        HostMsg::Key { down: true, key } => {
            // (Escape is for leaving things.)
            if key.key != "Escape" {
                rt.activate();
            }
            rt.key_down(&key);
        }
        HostMsg::Key { down: false, key } => rt.key_up(&key),
        HostMsg::Text(t) => rt.commit_text(&t),
        HostMsg::Composition(t) => rt.set_composition(t),
        HostMsg::StorageChanged(c) => rt.storage_changed(c.key, c.old, c.new, &c.url),
        // (Workers' go to them: see `answer_and_forward`.)
        HostMsg::Answer(_, a) => rt.answer(a),
        HostMsg::Paste(t) => rt.paste(&t),
        HostMsg::Site(said) => rt.site_said(said),
        HostMsg::SelectOption { node, index } => {
            if known(&node) {
                rt.select_option(node, index);
            }
        }
        HostMsg::Files { node, files } => {
            if known(&node) {
                rt.files_chosen(node, files);
            }
        }
        HostMsg::DropFiles { node, at, files } => rt.files_dropped(node.filter(known), at, files),
        HostMsg::Picked { node, value, done } => {
            if known(&node) {
                rt.value_picked(node, value, done);
            }
        }
        HostMsg::Fill(all) => {
            for (node, text) in all {
                if known(&node) {
                    rt.fill(node, &text.0);
                }
            }
        }
        HostMsg::Caret { node, caret, extend } => {
            if known(&node) {
                rt.set_caret(node, caret, extend);
            }
        }
        HostMsg::Selection(ends) => rt.text_selected(ends),
        HostMsg::Resize(media) => {
            rt.set_media(media);
            rt.set_viewport(media.width, media.height);
        }
        HostMsg::Wants(w) => rt.set_wants(w),
        HostMsg::Animations { after, effects } => rt.motion_came(after, effects),
        HostMsg::ScriptLoaded(node, url, r) => rt.run_loaded_script(node, r, &url),
        HostMsg::ModuleLoaded(url, r) => rt.module_loaded(&url, r),
        HostMsg::SheetLoaded { url, ok } => rt.sheet_loaded(&url, ok),
        HostMsg::ImageLoaded { url, size, pictures } => rt.image_loaded(&url, size, pictures),
        HostMsg::Message { data, origin, source } => {
            if !matches!(&source, oxide_js::MessageSource::Child(n) if !known(n)) {
                rt.deliver_message(&data, &origin, source);
            }
        }
        HostMsg::WindowClosed(w) => rt.window_closed(w),
        HostMsg::Rows(node, rows) => rt.set_rows(node, rows),
        HostMsg::Layout { revision, pictures, geometry, width, height } => rt.set_geometry(revision, pictures, geometry, (width, height)),
        HostMsg::Scroll(x, y) => rt.set_scroll(x, y),
        HostMsg::ElementScroll(node, x, y) => {
            if known(&node) {
                rt.set_element_scroll(node, x, y);
            }
        }
        HostMsg::Wheel { node, delta, mods, id } => {
            let scroll = rt.wheel(node.filter(known), delta, mods, id.is_some());
            if let Some(id) = id {
                link.send(FromPage::Pointer(PointerAsk::WheelDone { id, scroll }));
            }
        }
        HostMsg::FullscreenExited => rt.fullscreen_exited(),
        HostMsg::Traverse(entry) => rt.traverse_history(entry),
        HostMsg::Motion { node, part, event, name, elapsed } => rt.motion_event(node, part, &event, &name, elapsed),
        // `Renderer::receive` has these.
        HostMsg::Ping(_)
        | HostMsg::Eval(_)
        | HostMsg::MediaClock { .. }
        | HostMsg::MediaData { .. }
        | HostMsg::FrameLoaded { .. }
        | HostMsg::PageScript { .. } => {}
    }
}

/// What a page and a worker may both ask for; anything else comes back.
#[allow(clippy::result_large_err)] // (It is what came in, not an error.)
fn ask(req: HostRequest) -> Result<Ask, HostRequest> {
    Ok(match req {
        HostRequest::Fetch { id, url, method, body, headers, mode, credentials, redirect, cache } => {
            Ask::Fetch { id, request: FetchRequest { url, method, body, headers, mode, credentials, redirect, cache } }
        }
        HostRequest::FetchTook { id, bytes } => Ask::FetchTook { id, bytes },
        HostRequest::FetchAbort { id } => Ask::FetchAbort { id },
        HostRequest::WsOpen { id, url, protocols } => Ask::WsOpen { id, url, protocols },
        HostRequest::WsSend { id, data } => Ask::WsSend { id, data },
        HostRequest::WsClose { id, code, reason } => Ask::WsClose { id, code, reason },
        HostRequest::Idb(ask) => Ask::Idb(ask),
        req => return Err(req),
    })
}

/// Forwards a request of the runtime's to the browser. `sandbox`: see [`FromPage::Navigate`].
fn request(link: &dyn Link, req: HostRequest, sandbox: Option<String>) {
    let req = match ask(req) {
        Ok(a) => return link.send(FromPage::Ask(0, a)),
        Err(req) => req,
    };
    link.send(match req {
        HostRequest::Navigate(url) => FromPage::Navigate { url, post: None, replace: false, sandbox },
        HostRequest::Replace(url) => FromPage::Navigate { url, post: None, replace: true, sandbox },
        HostRequest::Submit { url, content_type, body } => {
            FromPage::Navigate { url, post: Some(FormPost { content_type, body }), replace: false, sandbox }
        }
        HostRequest::History(change) => FromPage::History(change),
        HostRequest::OpenTab(open) => FromPage::OpenTab(open),
        HostRequest::TellWindow { target, ask } => FromPage::TellWindow { target, ask },
        HostRequest::Download { url, name } => FromPage::Download { url, name },
        HostRequest::SaveData { name, mime, data } => FromPage::SaveData { name, mime, data },
        HostRequest::Menu { link, image } => FromPage::Menu { link, image },
        HostRequest::LoadScript { node, url } => FromPage::LoadScript { node, url },
        HostRequest::LoadModule { url } => FromPage::LoadModule { url },
        HostRequest::LoadSheet { url } => FromPage::LoadSheet(url),
        HostRequest::LoadImage { url } => FromPage::LoadImage(url),
        HostRequest::Copy(text) => FromPage::Copy(text),
        HostRequest::Site(ask) => FromPage::Site(ask),
        HostRequest::Storage { key, value } => FromPage::Storage { key, value },
        HostRequest::PostMessage { target, data, target_origin } => FromPage::PostMessage { target, data, target_origin },
        HostRequest::Scroll { x, y, smooth } => FromPage::ScrollTo { x, y, smooth },
        HostRequest::ScrollElement { node, x, y, revision, smooth } => {
            FromPage::Pointer(PointerAsk::ScrollElement { node, x, y, revision, smooth })
        }
        HostRequest::WheelListeners(nodes) => FromPage::Pointer(PointerAsk::WheelListeners(nodes)),
        HostRequest::PressTaken => FromPage::Pointer(PointerAsk::PressTaken),
        HostRequest::Select(ends) => FromPage::Pointer(PointerAsk::Select(ends)),
        // `Renderer::service` has these, and `ask` the others.
        HostRequest::Media(_)
        | HostRequest::OpenPicker(_)
        | HostRequest::Complain { .. }
        | HostRequest::Fetch { .. }
        | HostRequest::FetchTook { .. }
        | HostRequest::FetchAbort { .. }
        | HostRequest::WsOpen { .. }
        | HostRequest::WsSend { .. }
        | HostRequest::WsClose { .. }
        | HostRequest::Idb(_) => return,
        HostRequest::Fullscreen(node) => FromPage::Fullscreen(node),
    });
}

// ---------------------------------------------------------------------------------------
// The renderer process

/// One document's [`Link`] over the process's stdout.
struct StdioLink {
    doc: u64,
    io: Arc<Stdio>,
}

/// The process's stdout, and the answers threads wait for, which the stdin reader brings.
/// Only one document's script runs at a time, so those need no document.
struct Stdio {
    out: std::sync::Mutex<std::io::Stdout>,
    cookies: std::sync::Mutex<Receiver<String>>,
    sheets: std::sync::Mutex<Receiver<SheetAnswer>>,
    /// Threads waiting for a [`FromPage::LoadScriptSync`] answer, by request id.
    scripts: Arc<Waiters<Result<String, String>>>,
    /// And for a [`FromPage::ReadFileSync`] answer.
    files: Arc<Waiters<Option<Vec<u8>>>>,
    /// And for a [`FromPage::ReadPictureSync`] answer.
    pictures: Arc<Waiters<Option<PicturePixels>>>,
    next_id: std::sync::atomic::AtomicU64,
}

/// A stylesheet URL and its files.
type SheetAnswer = (String, Option<Arc<Vec<oxide_css::sheets::SheetPart>>>);

/// Threads that wait for an answer, by the number they asked with.
struct Waiters<T>(std::sync::Mutex<std::collections::HashMap<u64, Sender<T>>>);

impl<T> Default for Waiters<T> {
    fn default() -> Self {
        Self(Default::default())
    }
}

impl<T> Waiters<T> {
    fn all(&self) -> std::sync::MutexGuard<'_, std::collections::HashMap<u64, Sender<T>>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn ask(&self, id: u64, most: Duration, ask: impl FnOnce()) -> Option<T> {
        let (tx, rx) = channel();
        self.all().insert(id, tx);
        ask();
        let r = rx.recv_timeout(most).ok();
        self.all().remove(&id);
        r
    }

    /// A late answer (its thread timed out) has nobody waiting: it is dropped.
    fn answer(&self, id: u64, r: T) {
        if let Some(tx) = self.all().remove(&id) {
            let _ = tx.send(r);
        }
    }
}

impl StdioLink {
    fn next_id(&self) -> u64 {
        self.io.next_id.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    }
}

impl Link for StdioLink {
    fn send(&self, msg: FromPage) {
        let mut out = self.io.out.lock().unwrap_or_else(|e| e.into_inner());
        if write_frame(&mut *out, &(self.doc, msg)).is_err() {
            // The browser is gone: nothing left to render for.
            std::process::exit(0);
        }
    }

    fn get_cookie(&self, url: &Url) -> String {
        self.send(FromPage::GetCookie(url.clone()));
        let rx = self.io.cookies.lock().unwrap_or_else(|e| e.into_inner());
        rx.recv_timeout(Duration::from_secs(5)).unwrap_or_default()
    }

    fn load_script(&self, url: &Url, module: bool, main: bool) -> Result<String, String> {
        let id = self.next_id();
        let ask = || self.send(FromPage::LoadScriptSync { id, url: url.clone(), module, main });
        self.io.scripts.ask(id, Duration::from_secs(30), ask).unwrap_or_else(|| Err("timed out".into()))
    }

    fn read_file(&self, file: oxide_js::FileId, start: u64, len: u64) -> Option<Vec<u8>> {
        let id = self.next_id();
        self.io.files.ask(id, Duration::from_secs(30), || self.send(FromPage::ReadFileSync { id, file, start, len }))?
    }

    fn read_picture(&self, url: &str) -> Option<PicturePixels> {
        let id = self.next_id();
        self.io.pictures.ask(id, Duration::from_secs(30), || self.send(FromPage::ReadPictureSync { id, url: url.to_string() }))?
    }

    fn sheet_parts(&self, url: &str) -> Option<Arc<Vec<oxide_css::sheets::SheetPart>>> {
        let rx = self.io.sheets.lock().unwrap_or_else(|e| e.into_inner());
        self.send(FromPage::GetSheetSync(url.to_string()));
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok((u, parts)) if u == url => return parts,
                // A late answer to an earlier request that timed out.
                Ok(_) => continue,
                Err(_) => return None,
            }
        }
    }

    fn for_document(&self, doc: u64) -> Option<Arc<dyn Link>> {
        Some(Arc::new(StdioLink { doc, io: self.io.clone() }))
    }
}

/// Entry point of `oxide --renderer`: sandbox, read the page, run it.
pub fn main() -> i32 {
    // A panic on any thread but those that decode pictures ends the process (the tab shows a crash page): nothing goes on
    // with a page in an unknown state.
    let print = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        print(info);
        // (A decoder has nothing of the page: its picture is broken, and that is all.)
        if !std::thread::current().name().is_some_and(|n| n.starts_with(crate::picture::THREAD)) {
            std::process::abort();
        }
    }));
    // Confine the process before it sees any page content.
    let report = crate::sandbox::lower_current_process();
    if !report.complete() {
        tracing::error!(?report, "not confined: no page runs here");
        return 3;
    }
    let mut stdin = std::io::stdin().lock();
    let init = match read_frame::<(u64, ToPage)>(&mut stdin) {
        Ok(Some((_, ToPage::Init(init)))) => init,
        _ => return 2,
    };
    let (host_tx, host_rx) = channel::<(u64, ToPage)>();
    let (cookie_tx, cookie_rx) = channel::<String>();
    let (sheet_tx, sheet_rx) = channel::<SheetAnswer>();
    let io = Arc::new(Stdio {
        out: std::sync::Mutex::new(std::io::stdout()),
        cookies: std::sync::Mutex::new(cookie_rx),
        sheets: std::sync::Mutex::new(sheet_rx),
        scripts: Arc::default(),
        files: Arc::default(),
        pictures: Arc::default(),
        next_id: std::sync::atomic::AtomicU64::new(1),
    });
    let link = Arc::new(StdioLink { doc: 0, io: io.clone() });
    link.send(FromPage::Ready(report));
    drop(stdin);
    // stdin → page loop. When the browser closes the pipe, the loop ends.
    std::thread::Builder::new()
        .name("oxide-renderer-in".into())
        .spawn({
            let io = io.clone();
            move || pump_stdin(host_tx, cookie_tx, sheet_tx, &io)
        })
        .expect("spawning the input thread");
    // Run the page on a thread with a large stack (deeply recursive scripts).
    let page = std::thread::Builder::new()
        .name("oxide-renderer-page".into())
        .stack_size(16 * 1024 * 1024)
        .spawn(move || run_page(init, host_rx, link))
        .expect("spawning the page thread");
    let _ = page.join();
    0
}

fn pump_stdin(page: Sender<(u64, ToPage)>, cookies: Sender<String>, sheets: Sender<SheetAnswer>, io: &Stdio) {
    let mut stdin = std::io::stdin().lock();
    while let Ok(Some((doc, msg))) = read_frame::<(u64, ToPage)>(&mut stdin) {
        let ok = match msg {
            ToPage::Cookie(c) => cookies.send(c).is_ok(),
            ToPage::Sheet(u, parts) => sheets.send((u, parts)).is_ok(),
            ToPage::Script(id, r) => {
                io.scripts.answer(id, r);
                true
            }
            ToPage::FileRead(id, r) => {
                io.files.answer(id, r);
                true
            }
            ToPage::PictureRead(id, r) => {
                io.pictures.answer(id, r);
                true
            }
            msg => page.send((doc, msg)).is_ok(),
        };
        if !ok {
            break;
        }
    }
}
