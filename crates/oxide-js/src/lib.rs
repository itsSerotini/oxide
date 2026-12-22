//! JavaScript runtime and Web APIs.
//!
//! [`Runtime`] embeds Boa (pure Rust) and owns one document. The DOM API is split:
//! - `natives.rs`: ~45 Rust primitives over node ids (tree access and mutation,
//!   selectors, timers, console, navigation and network *requests*);
//! - `prelude.js`: the web-facing API built on them (`Node`/`Element`/`Document`
//!   wrappers with identity caching, events with capture/bubble and inline `on*`
//!   handlers, timers, `fetch`/XHR, `location`, `history`, storage, observers…).
//!
//! The runtime never blocks: network work is returned as [`HostRequest`]s, which the
//! host answers with [`Runtime::complete_fetch`] / [`Runtime::run_loaded_script`].
//! A runtime is tied to its thread (Boa contexts are `!Send`), one per tab.

mod canvas;
mod input;
mod modules;
mod natives;
mod worker;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;

use boa_engine::builtins::promise::{OperationType, Promise, PromiseState};
use boa_engine::context::HostHooks;
use boa_engine::object::builtins::JsPromise;
use boa_engine::{Context, JsObject, JsString, JsValue, Script, Source, js_string};
use oxide_html::{Document, NodeId};
use url::Url;

pub use input::{KeyInput, Modifiers};
pub use modules::ModuleFetcher;
pub use natives::{CookieStore, HostRequest, LogLevel, MessageTarget, WsData};
pub use worker::{WorkerEvent, WorkerHost};

const PRELUDE: &str = include_str!("prelude.js");
/// Scripts that take longer than this (parse, compile and run) are logged at info.
const SLOW_SCRIPT: std::time::Duration = std::time::Duration::from_millis(100);

/// Minimal engine abstraction, kept so the engine could be swapped later.
pub trait ScriptEngine {
    type Error: std::fmt::Debug;
    /// Evaluates a classic script and returns its completion value as a string.
    fn eval(&mut self, source: &str) -> Result<String, Self::Error>;
}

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

/// A completed network response for `fetch()`/XHR.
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
    ctx: Context,
    modules: Rc<modules::Modules>,
    hooks: Rc<Hooks>,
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

    /// Inside Boa's parser or bytecode compiler, which always end (unlike running code).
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

/// Iterations one loop may run before Boa throws an uncatchable `RuntimeLimit` error.
///
/// A backstop for runaway scripts: a renderer process that hangs is killed by the
/// browser's watchdog, but a renderer *thread* (single-process mode) can't be, so the
/// loop has to end itself. About 268 million iterations take ~20 s in Boa (measured),
/// far beyond what a real page runs in one loop.
pub const LOOP_ITERATION_LIMIT: u64 = 1 << 28;

/// Most values Boa's VM stack may hold (all frames together). YouTube's attestation VM (an
/// `eval`ed interpreter, recursing with large frames) overflowed 1 Mi values.
pub const VALUE_STACK_LIMIT: usize = 1 << 22;

/// Boa's host hooks. Only the promise rejection tracker differs from the defaults: it
/// keeps the promises rejected with no handler, which the end of each microtask
/// checkpoint reports (HTML's "notify about rejected promises").
#[derive(Default)]
struct Hooks {
    rejected: RefCell<Vec<JsObject<Promise>>>,
}

impl HostHooks for Hooks {
    fn promise_rejection_tracker(&self, promise: &JsObject<Promise>, operation: OperationType, _: &mut Context) {
        let mut list = self.rejected.borrow_mut();
        match operation {
            OperationType::Reject => list.push(promise.clone()),
            OperationType::Handle => list.retain(|p| !JsObject::equals(&p.clone().upcast(), &promise.clone().upcast())),
        }
    }
}

impl Runtime {
    /// Overrides [`LOOP_ITERATION_LIMIT`] (tests use a small one).
    pub fn set_loop_iteration_limit(&mut self, limit: u64) {
        self.ctx.runtime_limits_mut().set_loop_iteration_limit(limit);
    }

    /// Creates the runtime for `doc` at `url`. Only one runtime may live per thread.
    pub fn new(doc: Document, url: Url, viewport: (f32, f32)) -> Self {
        natives::install(doc, url, viewport);
        let modules = Rc::new(modules::Modules::default());
        let hooks = Rc::new(Hooks::default());
        let mut ctx =
            Context::builder().module_loader(modules.clone()).host_hooks(hooks.clone()).build().expect("building a context cannot fail");
        ctx.runtime_limits_mut().set_recursion_limit(4096);
        // Values on the VM stack across all frames (a heap Vec). Boa's default (10,240) runs
        // out long before the recursion limit for frames with many locals (Google's search
        // check hit it); this is ~256 values per frame at the recursion limit.
        ctx.runtime_limits_mut().set_stack_size_limit(VALUE_STACK_LIMIT);
        ctx.runtime_limits_mut().set_loop_iteration_limit(LOOP_ITERATION_LIMIT);
        natives::register(&mut ctx).expect("registering natives cannot fail");
        // Structured clone and MessagePorts, shared with workers (worker.rs).
        if let Err(e) = ctx.eval(Source::from_bytes(worker::MESSAGING)) {
            panic!("messaging.js failed: {e}");
        }
        if let Err(e) = ctx.eval(Source::from_bytes(PRELUDE)) {
            // A broken prelude is a bug in Oxide, not in the page.
            panic!("prelude failed: {e}");
        }
        let _ = ctx.run_jobs();
        Self { ctx, modules, hooks, in_checkpoint: Cell::new(false), progress: Arc::default() }
    }

    /// Enables `new Worker()`: workers run on their own threads and reach the network
    /// and the page through `host`.
    pub fn set_worker_host(&mut self, host: std::sync::Arc<dyn WorkerHost>) {
        natives::with(|st| st.workers = Some(worker::Hub::new(host)));
    }

    /// Something from one of this page's workers (see [`WorkerHost::to_page`]).
    pub fn worker_event(&mut self, event: WorkerEvent) {
        let s = |v: &str| JsValue::from(JsString::from(v));
        let ids = |ports: &[u64], ctx: &mut Context| -> JsValue {
            boa_engine::object::builtins::JsArray::from_iter(ports.iter().map(|&p| JsValue::from(p as f64)), ctx).into()
        };
        match event {
            WorkerEvent::Message { worker, data, ports } => {
                let ports = ids(&ports, &mut self.ctx);
                self.call_global("__oxide_workerMessage", &[JsValue::from(worker), s(&data), ports]);
            }
            WorkerEvent::Port { port, data, ports } => {
                let ports = ids(&ports, &mut self.ctx);
                self.call_global("__oxide_portMessage", &[JsValue::from(port as f64), s(&data), ports]);
            }
            WorkerEvent::Error { worker, message, filename, load } => {
                self.call_global("__oxide_workerError", &[JsValue::from(worker), s(&message), s(&filename), JsValue::from(load)]);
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

    fn call_global(&mut self, name: &str, args: &[JsValue]) {
        let f = match self.ctx.global_object().get(JsString::from(name), &mut self.ctx) {
            Ok(f) => f,
            Err(_) => return,
        };
        if let Some(f) = f.as_callable()
            && let Err(e) = f.call(&JsValue::undefined(), args, &mut self.ctx)
        {
            self.report(&format!("Uncaught {e}"));
        }
        self.run_jobs();
        // Every task (timer, event, callback) enters the page through here.
        self.progress.task_done();
    }

    fn report(&mut self, msg: &str) {
        natives::with(|st| st.console.push((LogLevel::Error, msg.to_string())));
    }

    /// Microtask checkpoint: promise jobs, then MutationObserver delivery (which can
    /// queue more of both; bounded so a self-triggering observer can't hang the page).
    pub(crate) fn run_jobs(&mut self) {
        self.deliver_jobs();
        self.start_inserted_scripts();
    }

    fn deliver_jobs(&mut self) {
        for _ in 0..16 {
            if let Err(e) = self.ctx.run_jobs() {
                self.report(&format!("Uncaught (in promise) {e}"));
            }
            if natives::with(|st| st.mutations.is_empty()) {
                self.notify_rejections();
                return;
            }
            let f = self.ctx.global_object().get(js_string!("__oxide_deliverMutations"), &mut self.ctx).unwrap_or_default();
            if let Some(f) = f.as_callable()
                && let Err(e) = f.call(&JsValue::undefined(), &[], &mut self.ctx)
            {
                self.report(&format!("Uncaught {e}"));
            }
        }
    }

    /// Promises still rejected without a handler at the end of a checkpoint fire
    /// `unhandledrejection` at the window; unless that is cancelled, the reason is
    /// logged as `Uncaught (in promise)`. (Late handlers don't fire `rejectionhandled`.)
    fn notify_rejections(&mut self) {
        let rejected = std::mem::take(&mut *self.hooks.rejected.borrow_mut());
        if rejected.is_empty() {
            return;
        }
        let notify = self.ctx.global_object().get(js_string!("__oxide_unhandledRejection"), &mut self.ctx).unwrap_or_default();
        for p in rejected {
            let PromiseState::Rejected(reason) = JsPromise::from(p.clone()).state() else { continue };
            let promise: JsValue = p.upcast().into();
            match notify.as_callable() {
                Some(f) => {
                    if let Err(e) = f.call(&JsValue::undefined(), &[promise, reason], &mut self.ctx) {
                        self.report(&format!("Uncaught {e}"));
                    }
                }
                None => self.report(&format!("Uncaught (in promise) {}", reason.display())),
            }
        }
        // Handlers may have queued more jobs.
        let _ = self.ctx.run_jobs();
    }

    /// Evaluates code typed into the DevTools console at global scope and returns its
    /// value as text (`Err`: what it threw). Promise jobs it queued run afterwards.
    pub fn eval_console(&mut self, source: &str) -> Result<String, String> {
        let out = match self.ctx.eval(Source::from_bytes(source)) {
            Ok(v) => Ok(v.display().to_string()),
            Err(e) => Err(format!("Uncaught {e}")),
        };
        self.run_jobs();
        out
    }

    /// Runs a classic script; errors are reported to the console, never propagated.
    pub fn run_script(&mut self, node: Option<NodeId>, source: &str, name: &str) {
        let id = node.map_or(JsValue::null(), |n| JsValue::from(n.0 as f64));
        self.call_global("__oxide_setCurrentScript", &[id]);
        if let Some(n) = node {
            natives::with(|st| st.mark_script_started(n));
        }
        if let Err(e) = self.eval_timed(source, name) {
            self.report(&format!("Uncaught {e} ({name})"));
        }
        self.call_global("__oxide_setCurrentScript", &[JsValue::null()]);
        self.run_jobs();
    }

    /// Parses, compiles and runs a classic script, logging how long each step took (at
    /// info for scripts slow enough to matter, else debug).
    fn eval_timed(&mut self, source: &str, name: &str) -> boa_engine::JsResult<JsValue> {
        let t = std::time::Instant::now();
        // Parsing and compiling a big bundle takes seconds but always ends: the page counts
        // as alive meanwhile. (Running it doesn't: that's where loops are.)
        self.progress.compiling.store(true, Ordering::Relaxed);
        let compiled = Script::parse(Source::from_bytes(source), None, &mut self.ctx)
            .map(|script| (script, t.elapsed()))
            .and_then(|(script, parsed)| script.codeblock(&mut self.ctx).map(|_| (script, parsed)));
        self.progress.compiling.store(false, Ordering::Relaxed);
        let (script, parsed) = compiled?;
        let compiled = t.elapsed();
        let result = script.evaluate(&mut self.ctx);
        let total = t.elapsed();
        let ms = |d: std::time::Duration| (d.as_secs_f64() * 1000.0).round() as u64;
        let (kb, parse, compile, run) = (source.len() / 1024, ms(parsed), ms(compiled - parsed), ms(total - compiled));
        if total >= SLOW_SCRIPT {
            tracing::info!(script = name, kb, parse_ms = parse, compile_ms = compile, run_ms = run, "slow script");
        } else {
            tracing::debug!(script = name, kb, parse_ms = parse, compile_ms = compile, run_ms = run, "script");
        }
        result
    }

    /// Marks a parser-inserted script as handled, so re-insertion doesn't rerun it.
    pub fn mark_script(&mut self, node: NodeId) {
        natives::with(|st| st.mark_script_started(node));
    }

    /// `"interactive"` fires `DOMContentLoaded`; `"complete"` fires `load`.
    pub fn lifecycle(&mut self, stage: &str) {
        self.call_global("__oxide_lifecycle", &[JsValue::from(JsString::from(stage))]);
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
        self.call_global("__oxide_fire", &[JsValue::from(node.0 as f64), JsValue::from(JsString::from(kind))]);
    }

    pub fn next_deadline(&self) -> Option<Instant> {
        natives::with(|st| st.next_deadline())
    }

    /// Runs every timer due at `now`.
    pub fn run_timers(&mut self, now: Instant) -> usize {
        let due = natives::with(|st| st.take_due(now));
        for id in &due {
            self.call_global("__oxide_fireTimer", &[JsValue::from(*id as f64)]);
        }
        due.len()
    }

    pub fn complete_fetch(&mut self, id: u32, result: Result<FetchResponse, String>) {
        let s = |v: &str| JsValue::from(JsString::from(v));
        match result {
            Ok(r) => {
                let flat: Vec<JsValue> = r.headers.iter().flat_map(|(k, v)| [s(k), s(v)]).collect();
                let headers = boa_engine::object::builtins::JsArray::from_iter(flat, &mut self.ctx);
                // Bytes cross into the page as a Uint8Array, so binary bodies stay exact.
                let body: JsValue = match boa_engine::object::builtins::JsUint8Array::from_iter(r.body, &mut self.ctx) {
                    Ok(a) => a.into(),
                    Err(_) => JsValue::null(),
                };
                self.call_global(
                    "__oxide_fetchDone",
                    &[
                        JsValue::from(id as f64),
                        JsValue::from(true),
                        JsValue::from(r.status as f64),
                        s(&r.status_text),
                        s(&r.url),
                        body,
                        headers.into(),
                    ],
                );
            }
            Err(e) => self.call_global("__oxide_fetchDone", &[JsValue::from(id as f64), JsValue::from(false), s(&e)]),
        }
    }

    /// Executes a dynamically inserted `<script src>` (or fires its `error` event).
    pub fn run_loaded_script(&mut self, node: NodeId, source: Result<String, String>, url: &str) {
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
            Some(u) => self.modules.add_external(node, u, Some(source), true, &mut self.ctx),
            None => self.modules.add_inline(node, source.as_deref().unwrap_or_default(), true, &mut self.ctx),
        }
        self.drive_modules();
    }

    /// The host's answer to a [`HostRequest::LoadModule`].
    pub fn module_loaded(&mut self, url: &str, source: Result<String, String>) {
        self.modules.arrived(url, source, &mut self.ctx);
        self.drive_modules();
    }

    /// The browser left (or refused) fullscreen: the page's fullscreen element is reset.
    pub fn fullscreen_exited(&mut self) {
        self.call_global("__oxide_fullscreenExited", &[]);
    }

    /// A CSS transition or animation event the browser scheduled from a restyle:
    /// `transitionrun`, `transitionstart`, `transitionend`, `animationstart` or `animationend`.
    pub fn motion_event(&mut self, node: NodeId, event: &str, name: &str, elapsed: f32) {
        let s = |v: &str| JsValue::from(JsString::from(v));
        self.call_global("__oxide_motion", &[JsValue::from(node.0 as f64), s(event), s(name), JsValue::from(elapsed as f64)]);
    }

    /// What this renderer can decode (answers `canPlayType` and `isTypeSupported`).
    pub fn set_media_caps(&mut self, caps: oxide_media::Caps) {
        natives::with(|st| st.media_caps = caps);
    }

    /// Delivers a media engine event to the page's media elements and source buffers.
    pub fn media_event(&mut self, e: &oxide_media::engine::Event) {
        let json = media_event_json(e);
        self.call_global("__oxide_mediaEvent", &[JsValue::from(JsString::from(json.as_str()))]);
    }

    /// What became of an image (see [`HostRequest::LoadImage`]): its intrinsic size, or
    /// `None` if it failed. The `<img>`s showing it get `load` or `error`.
    pub fn image_loaded(&mut self, url: &str, size: Option<(f32, f32)>) {
        let (w, h) = size.unwrap_or((0.0, 0.0));
        self.call_global(
            "__oxide_imageLoaded",
            &[JsValue::from(JsString::from(url)), JsValue::from(size.is_some()), JsValue::from(w as f64), JsValue::from(h as f64)],
        );
    }

    /// The page is shown in an `<iframe>`: `parent` and `top` become other windows.
    pub fn set_framed(&mut self, framed: bool) {
        self.call_global("__oxide_setFramed", &[JsValue::from(framed)]);
    }

    /// A `postMessage` from another window (see [`MessageTarget`]): `data` is JSON,
    /// `origin` the sender's (as the browser knows it), `source` the `<iframe>` element
    /// it came through (`None`: from the parent or an ancestor).
    pub fn deliver_message(&mut self, data: &str, origin: &str, source: Option<NodeId>) {
        let src = source.map_or(JsValue::null(), |n| JsValue::from(n.0 as f64));
        self.call_global("__oxide_message", &[JsValue::from(JsString::from(data)), JsValue::from(JsString::from(origin)), src]);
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
        let s = |v: Option<String>| v.map_or(JsValue::null(), |v| JsValue::from(JsString::from(v.as_str())));
        self.call_global("__oxide_storageEvent", &[s(key), s(old), s(new), JsValue::from(JsString::from(url))]);
    }

    /// WebSocket `id` connected: `open`, with the subprotocol and extensions agreed.
    pub fn ws_opened(&mut self, id: u32, protocol: &str, extensions: &str) {
        let s = |v: &str| JsValue::from(JsString::from(v));
        self.call_global("__oxide_ws", &[JsValue::from(id), s("open"), s(protocol), s(extensions)]);
    }

    /// A message arrived on WebSocket `id`.
    pub fn ws_message(&mut self, id: u32, data: WsData) {
        let data: JsValue = match data {
            WsData::Text(t) => JsValue::from(JsString::from(t.as_str())),
            WsData::Binary(b) => match boa_engine::object::builtins::JsUint8Array::from_iter(b, &mut self.ctx) {
                Ok(a) => a.into(),
                Err(_) => return,
            },
        };
        self.call_global("__oxide_ws", &[JsValue::from(id), JsValue::from(js_string!("message")), data]);
    }

    /// WebSocket `id` closed (`error`: it failed, or closed uncleanly).
    pub fn ws_closed(&mut self, id: u32, code: u16, reason: &str, clean: bool, error: bool) {
        self.call_global(
            "__oxide_ws",
            &[
                JsValue::from(id),
                JsValue::from(js_string!("close")),
                JsValue::from(code),
                JsValue::from(JsString::from(reason)),
                JsValue::from(clean),
                JsValue::from(error),
            ],
        );
    }

    /// Canvas bitmaps that changed since the last call: (element, width, height,
    /// premultiplied RGBA).
    pub fn take_canvas_frames(&mut self) -> Vec<(NodeId, u32, u32, Vec<u8>)> {
        natives::with(|st| st.canvases.take_frames())
    }

    /// Whether parser-inserted module scripts are still waiting for their imports.
    pub fn modules_pending(&self) -> bool {
        self.modules.ordered_pending()
    }

    /// Fetches modules for `import()` synchronously (provided by the host).
    pub fn set_module_fetcher(&mut self, f: std::sync::Arc<dyn ModuleFetcher>) {
        self.modules.set_fetcher(f);
    }

    /// Loads waiting module graphs, then evaluates the roots that are ready.
    fn drive_modules(&mut self) {
        for done in self.modules.drive(&mut self.ctx) {
            let ok = match done.result {
                Ok(module) => {
                    let evaluated = module.link(&mut self.ctx).and_then(|()| module.evaluate(&mut self.ctx));
                    match evaluated {
                        Ok(p) => {
                            modules::mark_handled(&p, &mut self.ctx);
                            self.run_jobs();
                            if let boa_engine::builtins::promise::PromiseState::Rejected(e) = p.state() {
                                let msg = format!("Uncaught {}", e.display());
                                self.report(&msg);
                            }
                            true
                        }
                        Err(e) => {
                            self.report(&format!("Uncaught {e}"));
                            false
                        }
                    }
                }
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
                    natives::InsertedScript::Classic { node, source } => {
                        self.run_script(Some(node), &source, "inline");
                    }
                    natives::InsertedScript::Module { node, url: Some(url), .. } => {
                        self.modules.add_external(Some(node), &url, None, false, &mut self.ctx);
                        modules = true;
                    }
                    natives::InsertedScript::Module { node, url: None, source } => {
                        self.modules.add_inline(Some(node), &source, false, &mut self.ctx);
                        modules = true;
                    }
                }
            }
        }
        if modules {
            self.drive_modules();
        }
        self.in_checkpoint.set(false);
    }

    pub fn take_requests(&mut self) -> Vec<HostRequest> {
        natives::with(|st| std::mem::take(&mut st.requests))
    }

    pub fn take_console(&mut self) -> Vec<(LogLevel, String)> {
        natives::with(|st| std::mem::take(&mut st.console))
    }

    /// Whether the DOM changed since the last call.
    pub fn take_dirty(&mut self) -> bool {
        natives::with(|st| std::mem::take(&mut st.dirty))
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
        natives::with(|st| st.viewport = (w, h));
        self.call_global("__oxide_resize", &[]);
    }

    /// The browser laid the page out: each element's border box (page coordinates) and
    /// the page size. Geometry APIs answer from this until the next layout.
    pub fn set_layout(&mut self, boxes: impl IntoIterator<Item = (NodeId, [f32; 4])>, page: (f32, f32)) {
        natives::with(|st| {
            st.geometry = boxes.into_iter().collect();
            st.page_size = page;
        });
        self.call_global("__oxide_geometry", &[]);
    }

    /// The page was scrolled (by the user or after a `scrollTo`): fires `scroll`.
    pub fn set_scroll(&mut self, x: f32, y: f32) {
        let changed = natives::with(|st| std::mem::replace(&mut st.scroll, (x, y)) != (x, y));
        if changed {
            self.call_global("__oxide_scrolled", &[]);
        }
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        natives::uninstall();
    }
}

impl ScriptEngine for Runtime {
    type Error = String;

    fn eval(&mut self, source: &str) -> Result<String, String> {
        let r = self.ctx.eval(Source::from_bytes(source)).map_err(|e| e.to_string())?;
        let out = r.to_string(&mut self.ctx).map_err(|e| e.to_string())?.to_std_string_escaped();
        self.run_jobs();
        Ok(out)
    }
}

#[cfg(test)]
mod compat_tests;
#[cfg(test)]
mod engine_tests;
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
        E::Unsupported { player, message } => format!("{{\"type\":\"unsupported\",\"player\":{player},\"message\":{}}}", s(message)),
    }
}
