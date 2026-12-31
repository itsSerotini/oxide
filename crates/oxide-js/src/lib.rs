//! JavaScript runtime and Web APIs.
//!
//! [`Runtime`] owns one document and its JavaScript engine (`engine.rs`). The DOM API is split:
//! - `natives.rs`: Rust primitives over node ids (tree access and mutation,
//!   selectors, timers, console, navigation and network *requests*);
//! - `prelude.js`: the web-facing API built on them (`Node`/`Element`/`Document`
//!   wrappers with identity caching, events with capture/bubble and inline `on*`
//!   handlers, timers, `fetch`/XHR, `location`, `history`, storage, observers…).
//!
//! The runtime never blocks: network work is returned as [`HostRequest`]s, which the
//! host answers with [`Runtime::complete_fetch`] / [`Runtime::run_loaded_script`].
//! A runtime is tied to its thread, one per page.

mod asks;
mod blob;
mod canvas;
mod css;
mod engine;
mod forms;
mod geometry;
pub mod idb;
mod input;
pub mod measure;
mod modules;
mod motion;
mod natives;
mod permits;
mod ranges;
mod text;
mod worker;
mod write;

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use oxide_css::animate::{Effect, Part, Target};
use oxide_html::{Document, NodeId};
use url::Url;

use engine::{Engine, Options, Setup, Value};

pub use asks::{FetchHead, FetchPart, HostAnswer};
pub use blob::Blob;
pub use css::SheetSource;
pub use engine::Memory;
pub use forms::{BodyPart, ChosenFile, FileId, MAX_READ};
pub use input::FieldRow;
pub use input::{KeyInput, Modifiers};
pub use motion::MotionNews;
pub use natives::{
    CookieStore, HistoryChange, HostRequest, LogLevel, MAX_STATE, MessageSource, MessageTarget, OpenTab, WindowAsk, WsData, may_become,
};
pub use permits::{MAX_CLIP, Notice, NoticeEvent, Permit, Power, SiteAsk, SiteSaid, is_secure};
pub use ranges::Ends;
pub use worker::{WorkerEvent, WorkerHost, WorkerInbox};

const PRELUDE: &str = include_str!("prelude.js");
const CSSOM: &str = include_str!("cssom.js");
const ANIMATIONS: &str = include_str!("animations.js");
const MATRIX: &str = include_str!("matrix.js");
const XML: &str = include_str!("xml.js");
/// The names of the scripts the browser's own interfaces are made of.
const OWN_SCRIPTS: &[&str] = &[
    "shared.js",
    "messaging.js",
    "net.js",
    "idb.js",
    "caches.js",
    "cssom.js",
    "animations.js",
    "matrix.js",
    "xml.js",
    "forms.js",
    "permits.js",
    "prelude.js",
];
/// Scripts that take longer than this (parse, compile and run) are logged at info.
const SLOW_SCRIPT: Duration = Duration::from_millis(100);
/// How long the events of databases may go on before others get their turn.
const IDB_TURN: Duration = Duration::from_millis(8);

pub use natives::is_async_script;

/// Script `type` values that run as classic scripts (HTML §4.12.1.1).
pub fn is_classic_script(ty: Option<&str>) -> bool {
    match ty.map(|t| t.trim().to_ascii_lowercase()) {
        None => true,
        Some(t) => matches!(
            t.as_str(),
            "" | "text/javascript"
                | "application/javascript"
                | "text/ecmascript"
                | "application/ecmascript"
                | "application/x-javascript"
                | "text/jscript"
        ),
    }
}

/// A picture for a canvas: premultiplied RGBA, how large that is, and the picture's own size
/// in CSS px.
#[derive(Debug, Clone)]
pub struct PicturePixels {
    pub width: u32,
    pub height: u32,
    pub own: (f32, f32),
    pub pixels: Vec<u8>,
    /// Whether the page may read what it is.
    pub clean: bool,
}

/// The pictures the browser loaded for this page, provided by the host, for its canvases.
pub trait PictureSource: Send + Sync {
    /// A picture that has loaded ([`HostRequest::LoadImage`]), or what a `<video>` shows now
    /// ([`video_key`]).
    fn picture(&self, key: &str) -> Option<PicturePixels>;
    /// Decodes a file the page has.
    fn decode(&self, file: Vec<u8>) -> Option<PicturePixels>;
}

/// What [`PictureSource::picture`] calls what a `<video>` shows.
pub fn video_key(node: NodeId) -> String {
    format!("oxide-video:{}", node.0)
}

/// The `<video>` of such a key.
pub fn video_of_key(key: &str) -> Option<NodeId> {
    key.strip_prefix("oxide-video:")?.parse().ok().map(NodeId)
}

/// A whole network response, for [`Runtime::complete_fetch`].
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct FetchResponse {
    pub status: u16,
    pub status_text: String,
    pub url: String,
    /// The body's bytes, exactly as received (after content decoding).
    pub body: Vec<u8>,
    pub headers: Vec<(String, String)>,
}

pub struct Runtime {
    engine: Engine,
    /// Inside the script checkpoint (inserted scripts don't start re-entrantly).
    in_checkpoint: Cell<bool>,
    progress: Arc<Progress>,
}

/// How far the page thread has got, readable from other threads. The renderer answers
/// the browser's hang-detection pings from it: a page that finishes tasks, waits for
/// work or is parsing and compiling a script is alive; a script stuck in a loop is not.
#[derive(Debug, Default)]
pub struct Progress {
    tasks: AtomicU64,
    compiling: AtomicBool,
    idle: AtomicBool,
}

impl Progress {
    /// Tasks finished so far (timers, events, callbacks, scripts).
    pub fn tasks(&self) -> u64 {
        self.tasks.load(Ordering::Relaxed)
    }

    /// Inside the engine's parser or compiler, which always end (unlike running code).
    pub fn compiling(&self) -> bool {
        self.compiling.load(Ordering::Relaxed)
    }

    /// The page loop is waiting for messages.
    pub fn idle(&self) -> bool {
        self.idle.load(Ordering::Relaxed)
    }

    /// Set by the page loop around its wait for messages.
    pub fn set_idle(&self, idle: bool) {
        self.idle.store(idle, Ordering::Relaxed);
    }

    /// Marks bounded work that isn't running page code (the renderer's startup).
    pub fn set_compiling(&self, on: bool) {
        self.compiling.store(on, Ordering::Relaxed);
    }

    fn task_done(&self) {
        self.tasks.fetch_add(1, Ordering::Relaxed);
    }
}

/// How long one task (a script, an event, a timer callback and the promise jobs after it)
/// may run before the engine stops it with an error scripts can't catch.
///
/// A backstop for runaway scripts: a renderer process that hangs is killed by the
/// browser's watchdog, but a renderer *thread* (single-process mode) can't be, so the
/// script has to end itself. Compiling and waiting for the network don't count.
pub const SCRIPT_BUDGET: Duration = Duration::from_secs(20);

impl Runtime {
    /// Overrides [`SCRIPT_BUDGET`] (tests use a short one).
    pub fn set_script_budget(&mut self, budget: Duration) {
        self.engine.set_budget(budget);
    }

    /// Creates the runtime for `doc` at `url`. Only one runtime may live per thread.
    pub fn new(doc: Document, url: Url, viewport: (f32, f32)) -> Self {
        let (width, height) = viewport;
        Self::with_media(doc, url, oxide_css::media::MediaContext { width, height, ..Default::default() })
    }

    /// One whose window is like `media` from the start: images choose by it at once.
    pub fn with_media(doc: Document, url: Url, media: oxide_css::media::MediaContext) -> Self {
        natives::install(doc, url, (media.width, media.height));
        natives::with(|st| st.prefers = media);
        let mut engine = Engine::new(Options { loader: Some(Rc::new(modules::Current)), ..Options::default() });
        // Structured clone and MessagePorts are shared with workers (worker.rs).
        let scripts = &[
            (worker::SHARED, "shared.js"),
            (worker::MESSAGING, "messaging.js"),
            (worker::NET, "net.js"),
            (worker::IDB, "idb.js"),
            (worker::CACHES, "caches.js"),
            (CSSOM, "cssom.js"),
            (ANIMATIONS, "animations.js"),
            (MATRIX, "matrix.js"),
            (XML, "xml.js"),
            (forms::FORMS, "forms.js"),
            (permits::PERMITS, "permits.js"),
            (PRELUDE, "prelude.js"),
        ];
        if let Err(e) = engine.set_up(Setup { object: "__oxide", natives: natives::natives(), scripts }) {
            // A bug in Oxide, not in the page.
            panic!("the web APIs failed: {e}");
        }
        let _ = engine.run_jobs();
        Self { engine, in_checkpoint: Cell::new(false), progress: Arc::default() }
    }

    /// Enables `new Worker()`: workers run on their own threads and reach the network
    /// and the page through `host`.
    pub fn set_worker_host(&mut self, host: std::sync::Arc<dyn WorkerHost>) {
        natives::with(|st| {
            st.script_host = Some(host.clone());
            st.workers = Some(worker::Hub::new(host));
        });
    }

    /// Something from one of this page's workers (see [`WorkerHost::to_page`]).
    pub fn worker_event(&mut self, event: WorkerEvent) {
        match event {
            WorkerEvent::Message { worker, data, ports, buffers } => {
                let args = [Value::from(worker), Value::from(data), Value::list(ports), Value::list(buffers)];
                self.call_global("__oxide_workerMessage", &args);
            }
            WorkerEvent::Port { port, data, ports, buffers } => {
                let args = [Value::from(port), Value::from(data), Value::list(ports), Value::list(buffers)];
                self.call_global("__oxide_portMessage", &args);
            }
            WorkerEvent::Error { worker, message, filename, at, load } => {
                self.call_global(
                    "__oxide_workerError",
                    &[Value::from(worker), Value::from(message), Value::from(filename), Value::from(load), at.0.into(), at.1.into()],
                );
            }
        }
    }

    /// The page thread's progress, for answering hang pings from another thread.
    pub fn progress(&self) -> Arc<Progress> {
        self.progress.clone()
    }

    /// Shares `progress` with a thread that started before the runtime existed.
    pub fn set_progress(&mut self, progress: Arc<Progress>) {
        self.progress = progress;
    }

    fn call_global(&mut self, name: &str, args: &[Value]) {
        natives::with(|st| st.time_goes_on());
        if let Err(e) = self.engine.call(name, args) {
            self.report(&format!("Uncaught {e}"));
        }
        self.run_jobs();
        // Every task (timer, event, callback) enters the page through here.
        self.progress.task_done();
    }

    fn report(&mut self, msg: &str) {
        natives::with(|st| st.console.push((LogLevel::Error, msg.to_string())));
    }

    /// Runs `f` with `realm` selected.
    fn within<R>(&mut self, realm: u32, f: impl FnOnce(&mut Self) -> R) -> R {
        let was = self.engine.select(realm);
        let out = f(self);
        self.engine.select(if self.engine.has_realm(was) { was } else { 0 });
        out
    }

    /// Microtask checkpoint: promise jobs, then MutationObserver delivery (which can
    /// queue more of both; bounded so a self-triggering observer can't hang the page).
    /// Same-origin frames share the page's jobs, so it covers their documents too.
    pub(crate) fn run_jobs(&mut self) {
        self.deliver_jobs();
        // Database transactions made in the task can't be used after it.
        for realm in natives::realms_where(|st| st.idb_fresh) {
            self.within(realm, |rt| {
                natives::with(|st| st.idb_fresh = false);
                if let Err(e) = rt.engine.call("__oxide_idbEnded", &[]) {
                    rt.report(&format!("Uncaught {e}"));
                }
            });
        }
        self.start_inserted_scripts();
    }

    /// Fires the events databases have for the documents, for a while.
    fn run_idb(&mut self) {
        let until = Instant::now() + IDB_TURN;
        for realm in natives::realms_where(|st| st.idb_due) {
            self.within(realm, |rt| {
                while Instant::now() < until && natives::with(|st| !st.closed && std::mem::take(&mut st.idb_due)) {
                    match rt.engine.call("__oxide_idbNext", &[]) {
                        Ok(more) if !more.truthy() => {}
                        r => {
                            natives::with(|st| st.idb_due = true);
                            r.map_or_else(|e| rt.report(&format!("Uncaught {e}")), drop);
                        }
                    }
                    rt.run_jobs();
                    rt.progress.task_done();
                }
            });
        }
    }

    /// What the browser says to something this document asked: `fetch`, a WebSocket, a
    /// database.
    pub fn answer(&mut self, answer: HostAnswer) {
        let (name, args) = answer.call();
        self.call_global(name, &args);
    }

    fn deliver_jobs(&mut self) {
        for _ in 0..16 {
            if let Err(e) = self.engine.run_jobs() {
                self.report(&format!("Uncaught (in promise) {e}"));
            }
            let changed = natives::realms_where(|st| !st.mutations.is_empty() || !st.slots.touched.is_empty());
            if changed.is_empty() {
                self.notify_rejections();
                return;
            }
            for realm in changed {
                self.within(realm, |rt| {
                    if let Err(e) = rt.engine.call("__oxide_deliverMutations", &[]) {
                        rt.report(&format!("Uncaught {e}"));
                    }
                });
            }
        }
    }

    /// Promises still rejected without a handler at the end of a checkpoint fire
    /// `unhandledrejection` at the window; unless that is cancelled, the reason is
    /// logged as `Uncaught (in promise)`. (Late handlers don't fire `rejectionhandled`.)
    fn notify_rejections(&mut self) {
        let Some(errors) = self.engine.notify_rejections("__oxide_unhandledRejection") else { return };
        for e in errors {
            self.report(&format!("Uncaught {e}"));
        }
        // Handlers may have queued more jobs.
        let _ = self.engine.run_jobs();
    }

    /// Evaluates code at global scope and returns its value as JavaScript's `String()` gives
    /// it, then runs the promise jobs it queued.
    pub fn eval(&mut self, source: &str) -> Result<String, String> {
        let out = self.engine.eval_to_string(source)?;
        self.run_jobs();
        Ok(out)
    }

    /// Evaluates code typed into the DevTools console at global scope and returns its
    /// value as text (`Err`: what it threw). Promise jobs it queued run afterwards.
    pub fn eval_console(&mut self, source: &str) -> Result<String, String> {
        let out = self.engine.eval_to_display(source).map_err(|e| format!("Uncaught {e}"));
        self.run_jobs();
        out
    }

    /// Runs a classic script; errors are reported to the console, never propagated.
    pub fn run_script(&mut self, node: Option<NodeId>, source: &str, name: &str) {
        let id = Value::from(node.map(|n| n.0));
        self.call_global("__oxide_setCurrentScript", &[id]);
        if let Some(n) = node {
            natives::with(|st| st.mark_script_started(n));
        }
        if let Err(e) = self.eval_timed(source, name) {
            self.report(&format!("Uncaught {e} ({name})"));
        }
        self.call_global("__oxide_setCurrentScript", &[Value::Null]);
        self.run_jobs();
    }

    /// Parses, compiles and runs a classic script, logging how long each step took (at
    /// info for scripts slow enough to matter, else debug).
    fn eval_timed(&mut self, source: &str, name: &str) -> Result<(), String> {
        let t = Instant::now();
        // Parsing and compiling a big bundle takes seconds but always ends: the page counts
        // as alive meanwhile. (Running it doesn't: that's where loops are.)
        self.progress.compiling.store(true, Ordering::Relaxed);
        let compiled = self.engine.compile(source, name);
        self.progress.compiling.store(false, Ordering::Relaxed);
        let script = compiled.inspect_err(|e| {
            tracing::debug!(script = name, error = %e, starts = %source.chars().take(120).collect::<String>(), "script doesn't parse");
        })?;
        let compiled = t.elapsed();
        let result = self.engine.run_reporting(&script, "__oxide_uncaught");
        let total = t.elapsed();
        let ms = |d: Duration| (d.as_secs_f64() * 1000.0).round() as u64;
        let (kb, compile, run) = (source.len() / 1024, ms(compiled), ms(total - compiled));
        if total >= SLOW_SCRIPT {
            tracing::info!(script = name, kb, compile_ms = compile, run_ms = run, "slow script");
        } else {
            tracing::debug!(script = name, kb, compile_ms = compile, run_ms = run, "script");
        }
        result
    }

    /// Marks a parser-inserted script as handled, so re-insertion doesn't rerun it.
    pub fn mark_script(&mut self, node: NodeId) {
        natives::with(|st| st.mark_script_started(node));
    }

    /// Asks for the `<script async src>`s that the parser found.
    pub fn start_async_scripts(&mut self) {
        natives::with(|st| st.start_async_scripts());
    }

    /// Whether scripts of the page are still being fetched, which `load` waits for.
    pub fn scripts_pending(&self) -> bool {
        natives::with(|st| !st.scripts_out.is_empty())
    }

    /// The user went to another history entry of this document's (Back, Forward).
    pub fn traverse_history(&mut self, entry: u32) {
        self.call_global("__oxide_traverse", &[Value::from(entry as f64)]);
    }

    /// What `history.state` was when the entry this document is loaded into was last shown.
    pub fn set_history_state(&mut self, state: &str) {
        self.call_global("__oxide_state", &[Value::from(state)]);
    }

    /// `"interactive"` fires `DOMContentLoaded`; `"complete"` fires `load`.
    pub fn lifecycle(&mut self, stage: &str) {
        natives::with(|st| st.check_links());
        self.call_global("__oxide_lifecycle", &[Value::from(stage)]);
    }

    /// A full trusted click at `node`: press (with focus), release, then `click` and its
    /// default action (following a link becomes a [`HostRequest::Navigate`]) unless a
    /// listener cancels it.
    pub fn dispatch_click(&mut self, node: NodeId) {
        self.pointer_down(Some(node), 0);
        self.pointer_up(Some(node), 0);
        self.click(node);
    }

    /// Fires an event of `kind` at `node` (no default action).
    pub fn fire(&mut self, node: NodeId, kind: &str) {
        self.call_global("__oxide_fire", &[Value::from(node.0), Value::from(kind)]);
    }

    /// When [`Runtime::run_timers`] next has something to do.
    pub fn next_deadline(&self) -> Option<Instant> {
        let timer = natives::next_deadline();
        [timer, self.engine.next_task()].into_iter().flatten().min()
    }

    /// `wake` is called, from any thread, when the engine has work for the page's thread
    /// (a finished WebAssembly compile, say): [`Runtime::next_deadline`] changed.
    pub fn wake_with(&mut self, wake: Arc<dyn Fn() + Send + Sync>) {
        self.engine.wake_with(wake);
    }

    /// The page's scripts used up the memory a page may have. Nothing runs any more: the
    /// host should end the page.
    pub fn out_of_memory(&self) -> bool {
        self.engine.out_of_memory()
    }

    /// Runs every timer due at `now`, and the engine's own tasks.
    pub fn run_timers(&mut self, now: Instant) -> usize {
        if self.engine.run_tasks(now) {
            self.run_jobs();
        }
        self.run_idb();
        let mut fired = 0;
        for realm in natives::realms_where(|st| st.next_deadline().is_some_and(|d| d <= now)) {
            self.within(realm, |rt| {
                let due = natives::with(|st| st.take_due(now));
                for id in &due {
                    // A timer may have closed the frame.
                    if natives::with(|st| st.closed) {
                        break;
                    }
                    rt.call_global("__oxide_fireTimer", &[Value::from(*id)]);
                    fired += 1;
                }
            });
        }
        fired
    }

    /// All of a response at once.
    pub fn complete_fetch(&mut self, id: u32, result: Result<FetchResponse, String>) {
        let mut part = |part| self.answer(HostAnswer::Fetch { id, part });
        match result {
            Ok(FetchResponse { status, status_text, url, body, headers }) => {
                part(FetchPart::Head(FetchHead { status, status_text, url, headers }));
                if !body.is_empty() {
                    part(FetchPart::Data(Blob(body)));
                }
                part(FetchPart::End(None));
            }
            Err(e) => part(FetchPart::End(Some(e))),
        }
    }

    /// Executes a dynamically inserted `<script src>` (or fires its `error` event).
    pub fn run_loaded_script(&mut self, node: NodeId, source: Result<String, String>, url: &str) {
        // Those that are to run in their order wait for the ones before them.
        for (node, source, url) in natives::with(|st| st.script_came(node, source, url)) {
            self.run_one_loaded(node, source, &url);
        }
    }

    fn run_one_loaded(&mut self, node: NodeId, source: Result<String, String>, url: &str) {
        match source {
            Ok(src) => {
                self.run_script(Some(node), &src, url);
                self.fire(node, "load");
            }
            Err(e) => {
                self.report(&format!("Failed to load script {url}: {e}"));
                self.fire(node, "error");
            }
        }
    }

    /// Starts a parser-inserted `<script type=module>`: external ones (`url`) with the
    /// source fetched with the page, inline ones with `url` `None`. Parser-inserted
    /// modules run in document order; [`Runtime::modules_pending`] says whether some
    /// still wait for their imports (`DOMContentLoaded` waits for them).
    pub fn run_module(&mut self, node: Option<NodeId>, url: Option<&str>, source: Result<String, String>) {
        if let Some(n) = node {
            natives::with(|st| st.mark_script_started(n));
        }
        match url {
            Some(u) => self.modules().add_external(node, u, Some(source), true, &mut self.engine),
            None => self.modules().add_inline(node, source.as_deref().unwrap_or_default(), true, &mut self.engine),
        }
        self.drive_modules();
    }

    /// The host's answer to a [`HostRequest::LoadModule`].
    pub fn module_loaded(&mut self, url: &str, source: Result<String, String>) {
        self.modules().arrived(url, source, &mut self.engine);
        self.drive_modules();
    }

    /// The browser left (or refused) fullscreen: the page's fullscreen element is reset.
    pub fn fullscreen_exited(&mut self) {
        natives::with(|st| st.user_acted(false));
        self.call_global("__oxide_fullscreenExited", &[]);
    }

    /// A CSS transition or animation event the browser scheduled from a restyle:
    /// `transitionrun`, `transitionstart`, `transitionend`, `animationstart` or `animationend`.
    pub fn motion_event(&mut self, node: NodeId, part: Part, event: &str, name: &str, elapsed: f32) {
        let pseudo = match part {
            Part::Element => "",
            Part::Before => "::before",
            Part::After => "::after",
        };
        let args = [Value::from(node.0), Value::from(event), Value::from(name), Value::from(elapsed), Value::from(pseudo)];
        self.call_global("__oxide_motion", &args);
    }

    /// The browser gets the page as it is now (`document`: if that changed): the values
    /// scripts have seen since the last time, and what they animate, if that changed.
    pub fn motion_update(&mut self, document: Option<Arc<Document>>) -> MotionNews {
        natives::with(|st| st.motion_update(document))
    }

    /// The browser has the page as `document`, before any update.
    pub fn shown_as(&mut self, document: Arc<Document>) {
        natives::with(|st| st.shown_as(document));
    }

    /// What animates in the page, as the browser has it after `after` updates.
    pub fn motion_came(&mut self, after: u64, effects: Vec<(Target, Vec<Effect>)>) {
        natives::with(|st| st.motion_came(after, effects));
        self.call_global("__oxide_motionCame", &[]);
    }

    /// What the user wants of pages (its size counts for nothing here).
    pub fn set_media(&mut self, media: oxide_css::media::MediaContext) {
        let changed = natives::with(|st| {
            let changed = !std::mem::replace(&mut st.prefers, media).same_wants(&media);
            st.sheet_generation += changed as u64;
            changed
        });
        if changed {
            self.call_global("__oxide_media", &[]);
        }
    }

    pub fn set_wants(&mut self, wants: Wants) {
        let new = wants.clone();
        let old = natives::with(|st| std::mem::replace(&mut st.wants, new));
        if old != wants {
            self.call_global("__oxide_wants", &[Value::from(old.read() != wants.read())]);
        }
    }

    /// The user did something in the page: from now on it may play what it wants.
    pub fn activate(&mut self) {
        if natives::with(|st| !std::mem::replace(&mut st.activated, true) && st.wants.autoplay != Autoplay::Allow) {
            self.call_global("__oxide_wants", &[Value::from(false)]);
        }
    }

    /// What this renderer can decode (answers `canPlayType` and `isTypeSupported`): asked
    /// when a page first wants to know, since looking for decoders takes a while.
    pub fn set_media_caps(&mut self, caps: fn() -> oxide_media::Caps) {
        natives::with(|st| st.media_caps = caps);
    }

    /// Delivers a media engine event to the page's media elements and source buffers.
    pub fn media_event(&mut self, e: &oxide_media::engine::Event) {
        let json = media_event_json(e);
        self.call_global("__oxide_mediaEvent", &[Value::from(json.as_str())]);
    }

    /// What became of an image (see [`HostRequest::LoadImage`]): its intrinsic size, or
    /// `None` if it failed. The `<img>`s showing it get `load` or `error`.
    /// Layouts know it from version `pictures` of the page's pictures on.
    pub fn image_loaded(&mut self, url: &str, size: Option<(f32, f32)>, pictures: u64) {
        natives::with(|st| {
            st.images_out.remove(url);
            // (Its layout may have come first.)
            if size.is_some() && pictures > st.pictures_laid {
                let newest = st.image_came.map_or(pictures, |i| i.1.max(pictures));
                st.image_came = Some((std::time::Instant::now(), newest));
            }
        });
        let (w, h) = size.unwrap_or((0.0, 0.0));
        self.call_global("__oxide_imageLoaded", &[Value::from(url), Value::from(size.is_some()), Value::from(w), Value::from(h)]);
    }

    /// Lets scripts read the page's stylesheets (`getComputedStyle`, `cssRules`).
    pub fn set_sheet_source(&mut self, source: Arc<dyn SheetSource>) {
        natives::with(|st| st.set_sheet_source(source));
    }

    /// Gives canvases the page's pictures and videos to draw.
    pub fn set_picture_source(&mut self, source: Arc<dyn PictureSource>) {
        natives::with(|st| st.picture_source = Some(source));
    }

    /// What became of a stylesheet (see [`HostRequest::LoadSheet`]): the `<link>`s that
    /// asked for it get `load` or `error`.
    pub fn sheet_loaded(&mut self, url: &str, ok: bool) {
        for n in natives::with(|st| st.sheet_settled(url)) {
            self.fire(n, if ok { "load" } else { "error" });
        }
    }

    /// The page is shown in an `<iframe>`: `parent` and `top` become other windows.
    pub fn set_framed(&mut self, framed: bool) {
        self.call_global("__oxide_setFramed", &[Value::from(framed)]);
    }

    /// A `postMessage` from another window (see [`MessageTarget`]): `data` is JSON,
    /// `origin` the sender's (as the browser knows it).
    pub fn deliver_message(&mut self, data: &str, origin: &str, source: MessageSource) {
        let (kind, which) = match source {
            MessageSource::Above => ("above", 0),
            MessageSource::Child(n) => ("child", n.0),
            MessageSource::Window(w) => ("window", w),
            MessageSource::Opener => ("opener", 0),
        };
        self.call_global("__oxide_message", &[Value::from(data), Value::from(origin), Value::from(kind), Value::from(which)]);
    }

    /// The page is in a tab that another page opened, which called it `name`.
    pub fn set_opened(&mut self, name: &str) {
        self.call_global("__oxide_setOpened", &[Value::from(name)]);
    }

    /// A tab the page has opened is gone; 0: the page that opened this one is.
    pub fn window_closed(&mut self, window: u32) {
        self.call_global("__oxide_windowClosed", &[Value::from(window)]);
    }

    /// The origin's `localStorage` items at startup; with `persists`, writes become
    /// [`HostRequest::Storage`] requests (opaque origins keep their storage in memory).
    pub fn set_local_storage(&mut self, items: Vec<(String, String)>, persists: bool) {
        natives::with(|st| {
            st.local_storage = items;
            st.local_storage_persists = persists;
        });
    }

    /// Another page of this origin changed `localStorage` (`key` `None`: it cleared it):
    /// the change applies here, and the page gets a `storage` event.
    pub fn storage_changed(&mut self, key: Option<String>, old: Option<String>, new: Option<String>, url: &str) {
        natives::with(|st| match (&key, &new) {
            (None, _) => st.local_storage.clear(),
            (Some(k), Some(v)) => match st.local_storage.iter().position(|(ik, _)| ik == k) {
                Some(i) => st.local_storage[i].1 = v.clone(),
                None => st.local_storage.push((k.clone(), v.clone())),
            },
            (Some(k), None) => st.local_storage.retain(|(ik, _)| ik != k),
        });
        self.call_global("__oxide_storageEvent", &[Value::from(key), Value::from(old), Value::from(new), Value::from(url)]);
    }

    /// Canvas bitmaps that changed since the last call: (element, width, height,
    /// premultiplied RGBA).
    pub fn take_canvas_frames(&mut self) -> Vec<(NodeId, u32, u32, Vec<u8>)> {
        natives::with(|st| st.canvases.take_frames())
    }

    /// Whether images are on their way that `load` waits for (all but lazy ones).
    pub fn images_pending(&self) -> bool {
        natives::with(|st| !st.images_out.is_empty())
    }

    /// When the last image came, if the page has no layout with it yet.
    pub fn image_came(&self) -> Option<std::time::Instant> {
        natives::with(|st| st.image_came.map(|i| i.0))
    }

    /// Whether parser-inserted module scripts are still waiting for their imports.
    pub fn modules_pending(&self) -> bool {
        self.modules().ordered_pending()
    }

    fn modules(&self) -> Rc<modules::Modules> {
        natives::with(|st| st.modules.clone())
    }

    /// Loads waiting module graphs, then evaluates the roots that are ready.
    fn drive_modules(&mut self) {
        for done in self.modules().drive(&mut self.engine) {
            if let Some(import) = done.import {
                self.engine.finish_import(&import, done.result);
                self.run_jobs();
                continue;
            }
            let ok = match done.result {
                Ok(module) => match self.engine.evaluate_module(&module) {
                    Ok(p) => {
                        self.run_jobs();
                        if let Some(e) = self.engine.rejection(&p) {
                            self.report(&format!("Uncaught {e}"));
                        }
                        true
                    }
                    Err(e) => {
                        self.report(&format!("Uncaught {e}"));
                        false
                    }
                },
                Err(e) => {
                    self.report(&e);
                    false
                }
            };
            if let (Some(n), true) = (done.node, done.events) {
                self.fire(n, if ok { "load" } else { "error" });
            }
        }
        self.run_jobs();
    }

    /// Starts scripts the page inserted since the last checkpoint.
    fn start_inserted_scripts(&mut self) {
        if self.in_checkpoint.replace(true) {
            return;
        }
        for realm in natives::realms_where(|st| !st.ce_reactions.is_empty() || !st.inserted_scripts.is_empty()) {
            self.within(realm, Self::start_inserted_here);
        }
        self.in_checkpoint.set(false);
    }

    fn start_inserted_here(&mut self) {
        // Custom element reactions the page's DOM calls left (normally run at once).
        if natives::with(|st| !st.ce_reactions.is_empty()) {
            self.call_global("__oxide_ceFlush", &[]);
        }
        let mut modules = false;
        // Bounded: a script that keeps inserting scripts can't hang the page here.
        for _ in 0..64 {
            let batch = natives::with(|st| std::mem::take(&mut st.inserted_scripts));
            if batch.is_empty() {
                break;
            }
            for s in batch {
                match s {
                    natives::InsertedScript::Blob { node, url } => {
                        let source = match self.engine.call("__oxide_blobText", &[Value::from(url.as_str())]) {
                            Ok(Value::Str(s)) => Ok(s),
                            _ => Err("no such object".to_string()),
                        };
                        self.run_loaded_script(node, source, &url);
                    }
                    natives::InsertedScript::Classic { node, source } => {
                        self.run_script(Some(node), &source, "inline");
                    }
                    natives::InsertedScript::Module { node, url: Some(url), .. } => {
                        self.modules().add_external(Some(node), &url, None, false, &mut self.engine);
                        modules = true;
                    }
                    natives::InsertedScript::Module { node, url: None, source } => {
                        self.modules().add_inline(Some(node), &source, false, &mut self.engine);
                        modules = true;
                    }
                }
            }
        }
        if modules {
            self.drive_modules();
        }
    }

    pub fn take_requests(&mut self) -> Vec<HostRequest> {
        natives::with(|st| {
            st.tell_selection();
            std::mem::take(&mut st.requests)
        })
    }

    pub fn take_console(&mut self) -> Vec<(LogLevel, String)> {
        natives::with(|st| std::mem::take(&mut st.console))
    }

    /// Whether the DOM changed since the last call.
    pub fn take_dirty(&mut self) -> bool {
        self.judge_forms();
        natives::with(|st| {
            let dirty = std::mem::take(&mut st.dirty);
            if dirty {
                st.next_revision();
            }
            dirty
        })
    }

    pub fn with_document<R>(&self, f: impl FnOnce(&Document) -> R) -> R {
        natives::with(|st| f(&st.doc))
    }

    /// The document URL (changes with `history.pushState`).
    pub fn url(&self) -> Url {
        natives::with(|st| st.url.clone())
    }

    /// Connects `document.cookie` to the browser's cookie jar.
    pub fn set_cookie_store(&mut self, store: std::sync::Arc<dyn CookieStore>) {
        natives::with(|st| st.cookies = Some(store));
    }

    pub fn set_viewport(&mut self, w: f32, h: f32) {
        let changed = natives::with(|st| {
            let old = std::mem::replace(&mut st.viewport, (w, h));
            if old == (w, h) {
                return false;
            }
            st.moved();
            st.user_acted(old.0 > 0.0);
            true
        });
        if changed {
            self.call_global("__oxide_resize", &[]);
        }
    }

    /// Where the browser's layout put things, for tests: elements' border boxes on the
    /// unscrolled page, later ones on top, and the page size.
    pub fn set_layout(&mut self, boxes: impl IntoIterator<Item = (NodeId, [f32; 4])>, page: (f32, f32)) {
        let now = natives::with(|st| st.doc.revision);
        self.set_layout_of(now, boxes, page);
    }

    /// [`Runtime::set_layout`] for the document's `revision`.
    pub fn set_layout_of(&mut self, revision: u64, boxes: impl IntoIterator<Item = (NodeId, [f32; 4])>, page: (f32, f32)) {
        use oxide_layout::geometry::{Region, RegionKind};
        let region = |(node, [x, y, w, h]): (NodeId, [f32; 4])| Region {
            rect: oxide_layout::Rect::new(x, y, w, h),
            node,
            space: None,
            kind: RegionKind::Box,
        };
        let hits = boxes.into_iter().map(region).collect();
        self.set_geometry(revision, 0, std::sync::Arc::new(oxide_layout::Geometry { hits, ..Default::default() }), page);
    }

    /// Whether the browser has laid the document out.
    pub fn laid_out(&self) -> bool {
        natives::with(|st| st.laid.page != (0.0, 0.0))
    }

    /// The browser laid the document's `revision` out. Geometry APIs answer from this until
    /// the next layout, or until a script measures what it has just changed: those keep
    /// seeing the newer document, while observers see this layout. `pictures`: see
    /// [`Runtime::image_loaded`].
    pub fn set_geometry(&mut self, revision: u64, pictures: u64, geometry: std::sync::Arc<oxide_layout::Geometry>, page: (f32, f32)) {
        let moved = natives::with(|st| {
            let nodes = st.nodes_in(revision);
            let sizes = geometry.containers.iter().copied().collect();
            st.laid = geometry::Laid::new(geometry, page, nodes);
            st.pictures_laid = st.pictures_laid.max(pictures);
            st.image_came.take_if(|i| i.1 <= pictures);
            st.layout_came(revision);
            if st.measuring.forced().is_none() {
                st.containers_are(sizes);
            }
            st.limit_scrolls(revision)
        });
        self.call_global("__oxide_geometry", &[]);
        // (Scripts find out like this that a font has come: the text in a hidden box got narrower.)
        for node in moved {
            self.call_global("__oxide_elementScrolled", &[Value::from(node.0)]);
        }
    }

    /// The user scrolled an element (or the browser kept a script's position to its
    /// limits): fires `scroll` at it.
    pub fn set_element_scroll(&mut self, node: NodeId, x: f32, y: f32) {
        let changed = natives::with(|st| {
            let revision = st.revision_now();
            let old = st.scroll_of(node);
            st.element_scroll.insert(node, geometry::ElementScroll { at: (x, y), revision });
            st.moved();
            old != st.scroll_of(node)
        });
        if changed {
            self.call_global("__oxide_elementScrolled", &[Value::from(node.0)]);
        }
    }

    /// The page was scrolled (by the user or after a `scrollTo`): fires `scroll`.
    pub fn set_scroll(&mut self, x: f32, y: f32) {
        let changed = natives::with(|st| {
            st.moved();
            std::mem::replace(&mut st.scroll, (x, y)) != (x, y)
        });
        if changed {
            self.call_global("__oxide_scrolled", &[]);
        }
    }
}

/// What sound and video a page may start before the user does something in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum Autoplay {
    #[default]
    Allow,
    /// Without its sound.
    Muted,
    Block,
}

/// What the user wants of a page, besides what media queries tell.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct Wants {
    /// The languages they read, the best first (none: Oxide's own).
    pub languages: Vec<String>,
    pub autoplay: Autoplay,
    /// Nothing the page keeps may stay (`localStorage`, databases, caches).
    pub no_data: bool,
    pub notifications: Permit,
    /// Reading it.
    pub clipboard: Permit,
}

impl Wants {
    /// The languages pages hear of.
    pub(crate) fn read(&self) -> Vec<&str> {
        if self.languages.is_empty() { vec!["en-US", "en"] } else { self.languages.iter().map(String::as_str).collect() }
    }
}

/// A document for a frame of the page's own origin.
pub struct FrameDocument {
    pub document: Document,
    pub url: Url,
    /// The URL that names its origin, if that isn't an opaque one.
    pub principal: Option<Url>,
    /// What its relative URLs resolve against (`about:` pages have their creator's).
    pub base: Url,
    /// Whether its sandbox lets scripts run.
    pub scripts: bool,
    pub media: oxide_css::media::MediaContext,
    pub wants: Wants,
}

/// Same-origin frames. Their documents live in the page's runtime as *realms*, so scripts
/// can reach from one into another; everything else about them is as separate as the
/// documents of two tabs. [`Runtime::select`] says which one the other methods work on.
impl Runtime {
    /// The other methods work on `realm` from now on (0: the page's own document, whose
    /// realm always exists). Does nothing if it's closed.
    pub fn select(&mut self, realm: u32) {
        self.engine.select(realm);
    }

    /// Whether the document is still shown.
    pub fn is_open(&self, realm: u32) -> bool {
        self.engine.has_realm(realm)
    }

    /// Who the selected document is: the URL that names its origin (`None`: an opaque
    /// one), its base URL, and whether its sandbox lets scripts run.
    pub fn set_identity(&mut self, principal: Option<Url>, base: Url, scripts: bool) {
        natives::with(|st| {
            st.principal = principal;
            st.loaded_from = base;
            st.no_scripts = !scripts;
        });
    }

    /// Shows a document in the `<iframe>` element `node` of `parent`'s. The initial
    /// `about:blank` a script already uses there stays, if that is what is to be shown.
    /// Answers its realm, and whether it was there before.
    pub fn open_frame(&mut self, parent: u32, node: NodeId, doc: FrameDocument) -> Option<(u32, bool)> {
        if !self.is_open(parent) || self.within(parent, |rt| rt.with_document(|d| node.index() >= d.len())) {
            return None;
        }
        let key = (parent, node.0);
        if let Some(old) = self.engine.frame_realm(key) {
            let unused = self.within(old, |_| natives::with(|st| st.initial.take().is_some()));
            if unused && doc.url.as_str() == "about:blank" {
                self.within(old, |_| natives::with(|st| st.touch()));
                return Some((old, true));
            }
            self.close_frame(old, false);
        }
        let realm = self.within(parent, |_| natives::install_frame(doc.document, doc.url, (doc.media.width, doc.media.height), None));
        self.engine.show_frame(realm, key);
        self.within(realm, |rt| {
            rt.set_identity(doc.principal, doc.base, doc.scripts);
            rt.set_media(doc.media);
            rt.set_wants(doc.wants);
        });
        Some((realm, false))
    }

    /// Ends a frame's document. Its window stays for the next one, unless the frame is `gone`.
    pub fn close_frame(&mut self, realm: u32, gone: bool) {
        if realm != 0 {
            self.engine.select(0);
            self.engine.close_realm(realm, gone);
        }
    }

    /// The `<iframe>` element `node` of the selected document shows a document of another
    /// origin, which runs elsewhere.
    pub fn frame_is_remote(&mut self, node: NodeId) {
        let parent = self.realm();
        if let Some(old) = self.engine.frame_realm((parent, node.0)) {
            self.close_frame(old, false);
            self.engine.select(parent);
        }
        self.engine.frame_is_remote((parent, node.0), "__oxide_remoteWindow");
        self.call_global("__oxide_frameIsRemote", &[Value::from(node.0)]);
    }

    /// The selected document's realm.
    pub fn realm(&self) -> u32 {
        self.engine.realm()
    }

    /// Whether `node` is in the selected document (not removed from it).
    pub fn is_connected(&self, node: NodeId) -> bool {
        self.with_document(|d| node.index() < d.len() && d.is_connected(node))
    }

    /// Closes documents scripts made in `<iframe>`s they have removed since, before the
    /// browser heard of them.
    pub fn sweep_frames(&mut self) {
        for realm in natives::realms_where(|st| st.initial.is_some()) {
            let Some((parent, node)) = self.within(realm, |_| natives::with(|st| st.initial)) else { continue };
            if !self.is_open(parent) || !self.within(parent, |rt| rt.is_connected(node)) {
                let was = self.realm();
                self.close_frame(realm, true);
                self.engine.select(was);
            }
        }
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        natives::uninstall();
    }
}

#[cfg(test)]
mod canvas_tests;
#[cfg(test)]
mod compat_tests;
#[cfg(test)]
mod form_tests;
#[cfg(test)]
mod frame_tests;
#[cfg(test)]
mod geometry_tests;
#[cfg(test)]
mod limits_tests;
#[cfg(test)]
mod motion_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod worker_tests;

/// A media engine event as JSON for the prelude (NaN and infinities become null).
fn media_event_json(e: &oxide_media::engine::Event) -> String {
    use oxide_media::engine::Event as E;
    let n = |x: f64| if x.is_finite() { format!("{x}") } else { "null".into() };
    let ranges = |r: &[(f64, f64)]| format!("[{}]", r.iter().map(|&(s, e)| format!("[{},{}]", n(s), n(e))).collect::<Vec<_>>().join(","));
    let s = |t: &str| {
        let mut o = String::from("\"");
        for c in t.chars() {
            match c {
                '"' => o.push_str("\\\""),
                '\\' => o.push_str("\\\\"),
                c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
                c => o.push(c),
            }
        }
        o.push('"');
        o
    };
    match e {
        E::Appended { sb, buffered, init, error } => {
            let init = match init {
                Some(i) => format!(
                    "{{\"duration\":{},\"width\":{},\"height\":{},\"video\":{},\"audio\":{}}}",
                    n(i.duration),
                    i.width,
                    i.height,
                    i.has_video,
                    i.has_audio
                ),
                None => "null".into(),
            };
            let error = error.as_deref().map(s).unwrap_or_else(|| "null".into());
            format!("{{\"type\":\"appended\",\"sb\":{sb},\"buffered\":{},\"init\":{init},\"error\":{error}}}", ranges(buffered))
        }
        E::Removed { sb, buffered } => format!("{{\"type\":\"removed\",\"sb\":{sb},\"buffered\":{}}}", ranges(buffered)),
        E::State { player, ready, buffered } => {
            format!("{{\"type\":\"state\",\"player\":{player},\"ready\":{ready},\"buffered\":{}}}", ranges(buffered))
        }
        E::Resize { player, width, height } => format!("{{\"type\":\"resize\",\"player\":{player},\"width\":{width},\"height\":{height}}}"),
        E::Time { player, time, playing } => {
            format!("{{\"type\":\"time\",\"player\":{player},\"time\":{},\"playing\":{playing}}}", n(*time))
        }
        E::Seeked { player, time } => format!("{{\"type\":\"seeked\",\"player\":{player},\"time\":{}}}", n(*time)),
        E::Ended { player } => format!("{{\"type\":\"ended\",\"player\":{player}}}"),
        E::Error { player, message } => format!("{{\"type\":\"error\",\"player\":{player},\"message\":{}}}", s(message)),
        E::LoadedMeta { player, info } => format!(
            "{{\"type\":\"meta\",\"player\":{player},\"init\":{{\"duration\":{},\"width\":{},\"height\":{},\"video\":{},\"audio\":{}}}}}",
            n(info.duration),
            info.width,
            info.height,
            info.has_video,
            info.has_audio
        ),
        E::Duration { player, duration } => format!("{{\"type\":\"duration\",\"player\":{player},\"duration\":{}}}", n(*duration)),
        E::Unsupported { player, message } => format!("{{\"type\":\"unsupported\",\"player\":{player},\"message\":{}}}", s(message)),
    }
}
