//! The renderer: runs one page's DOM and JavaScript. It has no network access and no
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

use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

use oxide_js::{HostRequest, Runtime};
use oxide_media::engine::{Engine, Event as MediaEvent};
use url::Url;

use crate::ipc::{FetchRequest, FromPage, HostMsg, PageInit, PointerAsk, ToPage, read_frame, write_frame};

/// The renderer's connection to the browser.
pub trait Link: Send + Sync {
    fn send(&self, msg: FromPage);
    /// `document.cookie` (synchronous: blocks until the browser answers).
    fn get_cookie(&self, url: &Url) -> String;
    /// A module for `import()` (synchronous: blocks until the browser answers).
    fn load_module(&self, url: &Url) -> Result<String, String>;
    /// A classic script for a worker (blocks the calling thread until the browser answers;
    /// page and worker threads may call it at the same time).
    fn load_script(&self, url: &Url) -> Result<String, String>;
    /// The files of a stylesheet the browser has loaded for the page (blocks until the
    /// browser answers).
    fn sheet_parts(&self, url: &str) -> Option<Arc<Vec<oxide_css::sheets::SheetPart>>>;
}

struct ModuleBridge(Arc<dyn Link>);

impl oxide_js::ModuleFetcher for ModuleBridge {
    fn fetch_module(&self, url: &Url) -> Result<String, String> {
        self.0.load_module(url)
    }
}

struct SheetBridge(Arc<dyn Link>);

impl oxide_js::SheetSource for SheetBridge {
    fn parts(&self, url: &str) -> Option<Arc<Vec<oxide_css::sheets::SheetPart>>> {
        self.0.sheet_parts(url)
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

/// Workers fetch their scripts through the link and reach the page through its inbox.
struct WorkerBridge {
    link: Arc<dyn Link>,
    inbox: std::sync::Mutex<Sender<Inbox>>,
}

impl oxide_js::WorkerHost for WorkerBridge {
    fn load_script(&self, url: &Url) -> Result<String, String> {
        self.link.load_script(url)
    }

    fn to_page(&self, event: oxide_js::WorkerEvent) {
        let _ = self.inbox.lock().unwrap_or_else(|e| e.into_inner()).send(Inbox::Worker(event));
    }

    fn log(&self, level: oxide_js::LogLevel, msg: String) {
        self.link.send(FromPage::Log(level, msg));
    }
}

/// What the page loop waits for: the browser's messages, and the media engine's events.
enum Inbox {
    Host(HostMsg),
    Media(MediaEvent),
    /// From one of the page's workers.
    Worker(oxide_js::WorkerEvent),
    /// The script engine has work for the page's thread (`Runtime::wake_with`).
    Engine,
    /// The browser dropped the page (its channel closed).
    Closed,
}

/// The media engine's output: events to the page loop, pictures, audio and sink commands
/// to the browser.
struct MediaOut {
    inbox: std::sync::Mutex<Sender<Inbox>>,
    link: Arc<dyn Link>,
}

impl oxide_media::engine::Output for MediaOut {
    fn event(&self, e: MediaEvent) {
        let _ = self.inbox.lock().unwrap_or_else(|e| e.into_inner()).send(Inbox::Media(e));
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

/// Runs the page until `rx` closes (the browser dropped it or navigated away).
/// The page's inbox thread: forwards the browser's messages to the page loop, except
/// hang pings, which it answers itself once the page shows it's alive: it finished a
/// task since the ping arrived, is waiting for work, or is parsing and compiling a script
/// (seconds for a big bundle, but it always ends). A script stuck in a loop does none of
/// these, so its ping goes unanswered and the browser's watchdog takes over.
fn answer_and_forward(rx: Receiver<HostMsg>, tx: Sender<Inbox>, progress: &oxide_js::Progress, link: &dyn Link) {
    let mut ping: Option<(u64, u64)> = None; // (seq, tasks when it arrived)
    loop {
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(HostMsg::Ping(seq)) => ping = Some((seq, progress.tasks())),
            Ok(m) => {
                if tx.send(Inbox::Host(m)).is_err() {
                    return;
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                let _ = tx.send(Inbox::Closed);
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

pub fn run_page(init: PageInit, rx: Receiver<HostMsg>, link: Arc<dyn Link>) {
    crate::sampler::start_if_requested();
    let start = Instant::now();
    // The inbox thread answers hang pings from the start: building the runtime (the
    // prelude, the media probe) is Oxide's own bounded work, and can take a while on a
    // loaded machine.
    let progress = Arc::new(oxide_js::Progress::default());
    progress.set_compiling(true);
    let (inbox_tx, inbox) = channel::<Inbox>();
    {
        let tx = inbox_tx.clone();
        let (progress, link) = (progress.clone(), link.clone());
        let _ = std::thread::Builder::new().name("oxide-page-inbox".into()).spawn(move || answer_and_forward(rx, tx, &progress, &*link));
    }
    let mut rt = Runtime::new((*init.document).clone(), init.url.clone(), init.viewport);
    rt.set_progress(progress.clone());
    rt.set_cookie_store(Arc::new(CookieBridge(link.clone())));
    rt.set_module_fetcher(Arc::new(ModuleBridge(link.clone())));
    rt.set_sheet_source(Arc::new(SheetBridge(link.clone())));
    if init.framed {
        rt.set_framed(true);
    }
    rt.set_local_storage(init.local_storage.clone().unwrap_or_default(), init.local_storage.is_some());

    rt.set_worker_host(Arc::new(WorkerBridge { link: link.clone(), inbox: std::sync::Mutex::new(inbox_tx.clone()) }));
    {
        let tx = std::sync::Mutex::new(inbox_tx.clone());
        rt.wake_with(Arc::new(move || {
            let _ = tx.lock().unwrap_or_else(|e| e.into_inner()).send(Inbox::Engine);
        }));
    }
    let caps = oxide_media::decode::probe();
    rt.set_media_caps(caps.clone());
    let mut media = Engine::new(caps, Arc::new(MediaOut { inbox: std::sync::Mutex::new(inbox_tx), link: link.clone() }));
    progress.set_compiling(false);

    // Classic scripts in document order, then module scripts (deferred, also in
    // document order once their imports have loaded).
    for s in init.scripts.iter().filter(|s| !s.module) {
        rt.mark_script(s.node);
        match &s.source {
            Ok(src) => rt.run_script(Some(s.node), src, &s.name),
            Err(e) => link.send(FromPage::Log(oxide_js::LogLevel::Warn, format!("script {} failed to load: {e}", s.name))),
        }
        service(&mut rt, &*link, &mut media);
    }
    for s in init.scripts.iter().filter(|s| s.module) {
        rt.run_module(Some(s.node), s.external.then_some(s.name.as_str()), s.source.clone());
        service(&mut rt, &*link, &mut media);
    }
    // `DOMContentLoaded` waits for module scripts, whose imports arrive in the loop.
    let mut loaded = false;
    let finish_loading = |rt: &mut Runtime, media: &mut Engine, loaded: &mut bool| {
        if *loaded || rt.modules_pending() {
            return;
        }
        *loaded = true;
        rt.lifecycle("interactive");
        rt.lifecycle("complete");
        service(rt, &*link, media);
        publish(rt, &*link);
        link.send(FromPage::ScriptsRan { count: init.scripts.len(), ms: start.elapsed().as_millis() as u64 });
    };
    finish_loading(&mut rt, &mut media, &mut loaded);
    service(&mut rt, &*link, &mut media);
    publish(&mut rt, &*link);

    loop {
        // No script can run any more: end this page (the browser reports why).
        if rt.out_of_memory() {
            link.send(FromPage::OutOfMemory);
            return;
        }
        progress.set_idle(true);
        let msg = match rt.next_deadline() {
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
        let mut batch: Vec<Inbox> = msg.into_iter().collect();
        batch.extend(inbox.try_iter());
        for m in batch {
            match m {
                Inbox::Closed => return,
                Inbox::Engine => {} // `run_timers` below runs it
                Inbox::Media(e) => rt.media_event(&e),
                Inbox::Worker(e) => rt.worker_event(e),
                Inbox::Host(HostMsg::Eval(src)) => {
                    let r = rt.eval_console(&src);
                    // Output the code produced (console.log in it) comes before its value.
                    service(&mut rt, &*link, &mut media);
                    link.send(FromPage::EvalResult(r));
                }
                Inbox::Host(HostMsg::MediaClock { player, epoch, time, playing }) => media.clock(player, epoch, time, playing),
                Inbox::Host(HostMsg::MediaData { player, id, result }) => media.media_data(player, id, result),
                Inbox::Host(m) => handle(&mut rt, m, &*link),
            }
        }
        rt.run_timers(Instant::now());
        service(&mut rt, &*link, &mut media);
        finish_loading(&mut rt, &mut media, &mut loaded);
        publish(&mut rt, &*link);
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
        HostMsg::PointerDown(n, b) => rt.pointer_down(n, b),
        HostMsg::PointerUp(n, b) => rt.pointer_up(n, b),
        HostMsg::Click(node) => rt.click(node),
        HostMsg::Key { down: true, key } => rt.key_down(&key),
        HostMsg::Key { down: false, key } => rt.key_up(&key),
        HostMsg::Text(t) => rt.commit_text(&t),
        HostMsg::Composition(t) => rt.set_composition(t),
        HostMsg::StorageChanged(c) => rt.storage_changed(c.key, c.old, c.new, &c.url),
        HostMsg::WsOpened { id, protocol, extensions } => rt.ws_opened(id, &protocol, &extensions),
        HostMsg::WsMessage { id, data } => rt.ws_message(id, data),
        HostMsg::WsClosed { id, code, reason, clean, error } => rt.ws_closed(id, code, &reason, clean, error),
        HostMsg::Paste(t) => rt.paste(&t),
        HostMsg::SelectOption { node, index } => {
            if known(&node) {
                rt.select_option(node, index);
            }
        }
        HostMsg::Caret { node, caret, extend } => {
            if known(&node) {
                rt.set_caret(node, caret, extend);
            }
        }
        HostMsg::Resize(w, h) => rt.set_viewport(w, h),
        HostMsg::FetchDone(id, r) => rt.complete_fetch(id, r),
        HostMsg::ScriptLoaded(node, url, r) => rt.run_loaded_script(node, r, &url),
        HostMsg::ModuleLoaded(url, r) => rt.module_loaded(&url, r),
        HostMsg::SheetLoaded { url, ok } => rt.sheet_loaded(&url, ok),
        HostMsg::ImageLoaded { url, size } => rt.image_loaded(&url, size),
        HostMsg::Message { data, origin, source } => rt.deliver_message(&data, &origin, source.filter(known)),
        HostMsg::FrameLoaded(node) => {
            if known(&node) {
                rt.fire(node, "load");
            }
        }
        // Answered in `run_page`, which owns the link.
        HostMsg::Layout { revision, geometry, width, height } => rt.set_geometry(revision, geometry, (width, height)),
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
        HostMsg::Motion { node, event, name, elapsed } => rt.motion_event(node, &event, &name, elapsed),
        HostMsg::Ping(_) | HostMsg::Eval(_) | HostMsg::MediaClock { .. } | HostMsg::MediaData { .. } => {}
    }
}

/// Forwards console output and the runtime's requests to the browser.
fn service(rt: &mut Runtime, link: &dyn Link, media: &mut Engine) {
    for (level, msg) in rt.take_console() {
        link.send(FromPage::Log(level, msg.chars().take(500).collect()));
    }
    for req in rt.take_requests() {
        if let HostRequest::Media(cmd) = req {
            // The browser only opens sinks for elements its copy of the DOM has.
            if matches!(cmd, oxide_media::engine::Command::AttachSource { .. } | oxide_media::engine::Command::AttachUrl { .. }) {
                publish(rt, link);
            }
            media.command(cmd);
            continue;
        }
        link.send(match req {
            HostRequest::Navigate(url) => FromPage::Navigate { url, post: None },
            HostRequest::Submit { url, content_type, body } => {
                FromPage::Navigate { url, post: Some(crate::PostBody { content_type, body }) }
            }
            HostRequest::Fetch { id, url, method, body, headers, mode, credentials } => {
                FromPage::Fetch { id, request: FetchRequest { url, method, body, headers, mode, credentials } }
            }
            HostRequest::LoadScript { node, url } => FromPage::LoadScript { node, url },
            HostRequest::LoadModule { url } => FromPage::LoadModule { url },
            HostRequest::LoadSheet { url } => FromPage::LoadSheet(url),
            HostRequest::LoadImage { url } => FromPage::LoadImage(url),
            HostRequest::Copy(text) => FromPage::Copy(text),
            HostRequest::OpenSelect(node) => FromPage::OpenSelect(node),
            HostRequest::Storage { key, value } => FromPage::Storage { key, value },
            HostRequest::WsOpen { id, url, protocols } => FromPage::WsOpen { id, url, protocols },
            HostRequest::WsSend { id, data } => FromPage::WsSend { id, data },
            HostRequest::WsClose { id, code, reason } => FromPage::WsClose { id, code, reason },
            HostRequest::PostMessage { target, data, target_origin } => FromPage::PostMessage { target, data, target_origin },
            HostRequest::Scroll { x, y } => FromPage::ScrollTo { x, y },
            HostRequest::ScrollElement { node, x, y, revision } => FromPage::Pointer(PointerAsk::ScrollElement { node, x, y, revision }),
            HostRequest::WheelListeners(nodes) => FromPage::Pointer(PointerAsk::WheelListeners(nodes)),
            HostRequest::PressTaken => FromPage::Pointer(PointerAsk::PressTaken),
            HostRequest::Media(_) => continue,
            HostRequest::Fullscreen(node) => FromPage::Fullscreen(node),
        });
    }
}

/// Sends the DOM (if it changed) and the interaction state to the browser.
fn publish(rt: &mut Runtime, link: &dyn Link) {
    let dom = rt.take_dirty();
    let interaction = rt.take_interaction_dirty();
    if dom || interaction {
        let document = dom.then(|| Arc::new(rt.with_document(|d| d.clone())));
        link.send(FromPage::Update { document, url: rt.url(), state: rt.element_state(), form: rt.form_state() });
    }
    // After the DOM: the browser only accepts frames for canvases its copy has.
    for (node, width, height, pixels) in rt.take_canvas_frames() {
        link.send(FromPage::Canvas { node, width, height, pixels });
    }
}

// ---------------------------------------------------------------------------------------
// The renderer process

/// A [`Link`] over the process's stdout; cookie answers arrive via the stdin reader.
struct StdioLink {
    out: std::sync::Mutex<std::io::Stdout>,
    cookies: std::sync::Mutex<Receiver<String>>,
    modules: std::sync::Mutex<Receiver<(Url, Result<String, String>)>>,
    sheets: std::sync::Mutex<Receiver<SheetAnswer>>,
    /// Threads waiting for a [`FromPage::LoadScriptSync`] answer, by request id.
    scripts: Arc<ScriptWaiters>,
    next_script: std::sync::atomic::AtomicU64,
}

/// A stylesheet URL and its files.
type SheetAnswer = (String, Option<Arc<Vec<oxide_css::sheets::SheetPart>>>);

type ScriptWaiters = std::sync::Mutex<std::collections::HashMap<u64, Sender<Result<String, String>>>>;

impl Link for StdioLink {
    fn send(&self, msg: FromPage) {
        let mut out = self.out.lock().unwrap_or_else(|e| e.into_inner());
        if write_frame(&mut *out, &msg).is_err() {
            // The browser is gone: nothing left to render for.
            std::process::exit(0);
        }
    }

    fn get_cookie(&self, url: &Url) -> String {
        self.send(FromPage::GetCookie(url.clone()));
        let rx = self.cookies.lock().unwrap_or_else(|e| e.into_inner());
        rx.recv_timeout(Duration::from_secs(5)).unwrap_or_default()
    }

    fn load_module(&self, url: &Url) -> Result<String, String> {
        self.send(FromPage::LoadModuleSync(url.clone()));
        let rx = self.modules.lock().unwrap_or_else(|e| e.into_inner());
        // Skip late answers to earlier requests that timed out.
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok((u, r)) if &u == url => return r,
                Ok(_) => continue,
                Err(_) => return Err("timed out".into()),
            }
        }
    }

    fn load_script(&self, url: &Url) -> Result<String, String> {
        let id = self.next_script.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let (tx, rx) = channel();
        self.scripts.lock().unwrap_or_else(|e| e.into_inner()).insert(id, tx);
        self.send(FromPage::LoadScriptSync { id, url: url.clone() });
        let r = rx.recv_timeout(Duration::from_secs(30)).unwrap_or_else(|_| Err("timed out".into()));
        self.scripts.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
        r
    }

    fn sheet_parts(&self, url: &str) -> Option<Arc<Vec<oxide_css::sheets::SheetPart>>> {
        let rx = self.sheets.lock().unwrap_or_else(|e| e.into_inner());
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
}

/// Entry point of `oxide --renderer`: sandbox, read the page, run it.
pub fn main() -> i32 {
    // Confine the process before it sees any page content.
    let report = crate::sandbox::lower_current_process();
    let mut stdin = std::io::stdin().lock();
    let init = match read_frame::<ToPage>(&mut stdin) {
        Ok(Some(ToPage::Init(init))) => init,
        _ => return 2,
    };
    let (host_tx, host_rx) = channel::<HostMsg>();
    let (cookie_tx, cookie_rx) = channel::<String>();
    let (module_tx, module_rx) = channel::<(Url, Result<String, String>)>();
    let (sheet_tx, sheet_rx) = channel::<SheetAnswer>();
    let link = Arc::new(StdioLink {
        out: std::sync::Mutex::new(std::io::stdout()),
        cookies: std::sync::Mutex::new(cookie_rx),
        modules: std::sync::Mutex::new(module_rx),
        sheets: std::sync::Mutex::new(sheet_rx),
        scripts: Arc::default(),
        next_script: std::sync::atomic::AtomicU64::new(1),
    });
    link.send(FromPage::Ready(report));
    drop(stdin);
    // stdin → page loop. When the browser closes the pipe, the loop ends.
    std::thread::Builder::new()
        .name("oxide-renderer-in".into())
        .spawn({
            let scripts = link.scripts.clone();
            move || pump_stdin(host_tx, cookie_tx, module_tx, sheet_tx, &scripts)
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

fn pump_stdin(
    host: Sender<HostMsg>,
    cookies: Sender<String>,
    modules: Sender<(Url, Result<String, String>)>,
    sheets: Sender<SheetAnswer>,
    scripts: &ScriptWaiters,
) {
    let mut stdin = std::io::stdin().lock();
    while let Ok(Some(msg)) = read_frame::<ToPage>(&mut stdin) {
        let ok = match msg {
            ToPage::Host(m) => host.send(m).is_ok(),
            ToPage::Cookie(c) => cookies.send(c).is_ok(),
            ToPage::Module(u, m) => modules.send((u, m)).is_ok(),
            ToPage::Sheet(u, parts) => sheets.send((u, parts)).is_ok(),
            ToPage::Script(id, r) => {
                // A late answer (its thread timed out) has nobody waiting: drop it.
                if let Some(tx) = scripts.lock().unwrap_or_else(|e| e.into_inner()).remove(&id) {
                    let _ = tx.send(r);
                }
                true
            }
            ToPage::Init(_) => true,
        };
        if !ok {
            break;
        }
    }
}
