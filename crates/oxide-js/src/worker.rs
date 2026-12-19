//! Dedicated workers (`new Worker(url)`).
//!
//! Each worker runs a second Boa engine on its own thread of the renderer, with a small
//! worker global (`worker.js`) instead of the page's DOM prelude. Engines share no
//! objects: a message is serialized to a JSON tree by `messaging.js` (structured clone)
//! and moves between threads as a string, together with the ids of the `MessagePort`s
//! it transfers.
//!
//! The [`Hub`] routes everything. It knows which engine owns each port id: an id is
//! owned by the engine that allocated it, and moves to the receiving engine when a
//! message transfers it, so either side of a `MessageChannel` can later be handed to
//! another engine and keep talking (reCAPTCHA creates a channel inside its worker and
//! transfers one end to the page).
//!
//! Limits: no `fetch`/XHR, IndexedDB or WebSockets inside workers yet; transferred
//! `ArrayBuffer`s are copied, not detached; a worker stuck in a loop can't be stopped
//! before Boa's loop-iteration limit ends it (`terminate()` takes effect between tasks).

use std::cell::RefCell;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use boa_engine::object::ObjectInitializer;
use boa_engine::object::builtins::JsArray;
use boa_engine::{Context, JsResult, JsString, JsValue, NativeFunction, Script, Source, js_string};
use url::Url;

use crate::LogLevel;

pub(crate) const MESSAGING: &str = include_str!("messaging.js");
const WORKER_PRELUDE: &str = include_str!("worker.js");

/// Workers one page may have alive at once.
const MAX_WORKERS: usize = 64;

/// What workers need from the renderer that hosts them.
pub trait WorkerHost: Send + Sync {
    /// Fetches a classic script (a worker's main script or an `importScripts` URL),
    /// blocking the calling thread.
    fn load_script(&self, url: &Url) -> Result<String, String>;
    /// Hands an event to the page thread and wakes its loop, which passes it to
    /// [`crate::Runtime::worker_event`].
    fn to_page(&self, event: WorkerEvent);
    /// Console output from a worker.
    fn log(&self, level: LogLevel, msg: String);
}

/// From workers to their page.
#[derive(Debug, Clone, PartialEq)]
pub enum WorkerEvent {
    /// The worker called `postMessage`.
    Message { worker: u32, data: String, ports: Vec<u64> },
    /// A message for a port the page owns.
    Port { port: u64, data: String, ports: Vec<u64> },
    /// An uncaught error in the worker, or (`load`) its script couldn't be fetched.
    Error { worker: u32, message: String, filename: String, load: bool },
}

enum ToWorker {
    Message { data: String, ports: Vec<u64> },
    Port { port: u64, data: String, ports: Vec<u64> },
    Terminate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Owner {
    Page,
    Worker(u32),
}

/// Routes messages between a page and its workers (threads of one renderer).
pub struct Hub {
    host: Arc<dyn WorkerHost>,
    state: Mutex<HubState>,
    next_port: AtomicU64,
}

#[derive(Default)]
struct HubState {
    workers: HashMap<u32, Sender<ToWorker>>,
    ports: HashMap<u64, Owner>,
}

impl Hub {
    pub fn new(host: Arc<dyn WorkerHost>) -> Arc<Self> {
        Arc::new(Self { host, state: Mutex::default(), next_port: AtomicU64::new(0) })
    }

    fn lock(&self) -> MutexGuard<'_, HubState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn new_port(&self, owner: Owner) -> u64 {
        let id = self.next_port.fetch_add(1, Ordering::Relaxed) + 1;
        self.lock().ports.insert(id, owner);
        id
    }

    /// Delivers to whoever owns `to`, moving the transferred `ports` (id, partner pairs)
    /// to that owner first, so messages sent to them later follow.
    fn route(&self, to: Owner, ports: &[u64], msg: impl FnOnce() -> Routed) {
        let mut st = self.lock();
        for pair in ports.chunks(2) {
            st.ports.insert(pair[0], to);
        }
        match (to, msg()) {
            (Owner::Page, Routed::Page(e)) => {
                drop(st);
                self.host.to_page(e);
            }
            (Owner::Worker(w), Routed::Worker(m)) => {
                if let Some(tx) = st.workers.get(&w) {
                    let _ = tx.send(m);
                }
            }
            _ => {}
        }
    }

    fn port_send(&self, port: u64, data: String, ports: Vec<u64>) {
        let Some(owner) = self.lock().ports.get(&port).copied() else { return };
        let ids = ports.clone();
        self.route(owner, &ids, move || match owner {
            Owner::Page => Routed::Page(WorkerEvent::Port { port, data, ports }),
            Owner::Worker(_) => Routed::Worker(ToWorker::Port { port, data, ports }),
        });
    }

    fn post_to_worker(&self, worker: u32, data: String, ports: Vec<u64>) {
        let ids = ports.clone();
        self.route(Owner::Worker(worker), &ids, move || Routed::Worker(ToWorker::Message { data, ports }));
    }

    fn post_to_page(&self, worker: u32, data: String, ports: Vec<u64>) {
        let ids = ports.clone();
        self.route(Owner::Page, &ids, move || Routed::Page(WorkerEvent::Message { worker, data, ports }));
    }

    /// Starts worker `id` on a new thread. `source` is the script for `blob:` URLs (the
    /// page resolved it); otherwise the worker fetches `url` itself. `navigator` is the
    /// page's navigator as JSON, which the worker's `WorkerNavigator` mirrors.
    pub(crate) fn start(self: &Arc<Self>, id: u32, url: Url, source: Option<String>, name: String, navigator: String) -> bool {
        let (tx, rx) = channel();
        {
            let mut st = self.lock();
            if st.workers.len() >= MAX_WORKERS || st.workers.contains_key(&id) {
                return false;
            }
            st.workers.insert(id, tx);
        }
        let hub = self.clone();
        let spawned = std::thread::Builder::new()
            .name(format!("oxide-worker-{id}"))
            // Deeply recursive scripts, as on the page thread.
            .stack_size(16 * 1024 * 1024)
            .spawn(move || {
                let init = Init { id, url, name, navigator };
                run(&hub, init, source, rx);
                hub.lock().workers.remove(&id);
            });
        if spawned.is_err() {
            self.lock().workers.remove(&id);
            return false;
        }
        true
    }

    /// `worker.terminate()`: the worker stops before its next task.
    pub(crate) fn terminate(&self, id: u32) {
        if let Some(tx) = self.lock().workers.remove(&id) {
            let _ = tx.send(ToWorker::Terminate);
        }
    }

    /// Stops every worker (the page is going away).
    pub(crate) fn shutdown(&self) {
        for (_, tx) in self.lock().workers.drain() {
            let _ = tx.send(ToWorker::Terminate);
        }
    }

    pub(crate) fn page_new_port(&self) -> u64 {
        self.new_port(Owner::Page)
    }

    pub(crate) fn page_port_send(&self, port: u64, data: String, ports: Vec<u64>) {
        self.port_send(port, data, ports);
    }

    pub(crate) fn page_post(&self, worker: u32, data: String, ports: Vec<u64>) {
        self.post_to_worker(worker, data, ports);
    }
}

enum Routed {
    Page(WorkerEvent),
    Worker(ToWorker),
}

struct Init {
    id: u32,
    url: Url,
    name: String,
    navigator: String,
}

// ---------------------------------------------------------------------------------------
// The worker thread

struct Timer {
    due: Instant,
    id: u32,
    interval: Option<Duration>,
}

impl Ord for Timer {
    fn cmp(&self, o: &Self) -> std::cmp::Ordering {
        // Min-heap on due time, then id (FIFO for equal deadlines).
        o.due.cmp(&self.due).then(o.id.cmp(&self.id))
    }
}
impl PartialOrd for Timer {
    fn partial_cmp(&self, o: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(o))
    }
}
impl PartialEq for Timer {
    fn eq(&self, o: &Self) -> bool {
        self.due == o.due && self.id == o.id
    }
}
impl Eq for Timer {}

struct State {
    hub: Arc<Hub>,
    id: u32,
    url: Url,
    name: String,
    navigator: String,
    start: Instant,
    epoch_ms: f64,
    timers: BinaryHeap<Timer>,
    cancelled: HashSet<u32>,
    closing: bool,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    STATE.with_borrow_mut(|s| f(s.as_mut().expect("worker state is installed on this thread")))
}

fn run(hub: &Arc<Hub>, init: Init, source: Option<String>, rx: Receiver<ToWorker>) {
    let (id, url) = (init.id, init.url.clone());
    let epoch_ms = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64() * 1000.0);
    STATE.with_borrow_mut(|s| {
        *s = Some(State {
            hub: hub.clone(),
            id,
            url: init.url,
            name: init.name,
            navigator: init.navigator,
            start: Instant::now(),
            epoch_ms,
            timers: BinaryHeap::new(),
            cancelled: HashSet::new(),
            closing: false,
        })
    });
    let mut ctx = Context::default();
    ctx.runtime_limits_mut().set_recursion_limit(4096);
    ctx.runtime_limits_mut().set_stack_size_limit(crate::VALUE_STACK_LIMIT);
    ctx.runtime_limits_mut().set_loop_iteration_limit(crate::LOOP_ITERATION_LIMIT);
    if let Err(e) =
        register(&mut ctx).and_then(|_| ctx.eval(Source::from_bytes(MESSAGING))).and_then(|_| ctx.eval(Source::from_bytes(WORKER_PRELUDE)))
    {
        // A broken worker prelude is a bug in Oxide, not in the page.
        hub.host.log(LogLevel::Error, format!("worker setup failed: {e}"));
        return;
    }
    let source = match source {
        Some(s) => Ok(s),
        None => hub.host.load_script(&url),
    };
    match source {
        Ok(src) => {
            if let Err(e) = eval_script(&mut ctx, &src, url.as_str()) {
                report(&mut ctx, &e.to_string());
            }
            run_jobs(&mut ctx);
        }
        Err(e) => {
            hub.host.log(LogLevel::Error, format!("Failed to load worker script {url}: {e}"));
            hub.host.to_page(WorkerEvent::Error { worker: id, message: e, filename: url.to_string(), load: true });
            return;
        }
    }
    loop {
        if with(|st| st.closing) {
            break;
        }
        let next = with(|st| st.timers.peek().map(|t| t.due));
        let msg = match next {
            Some(due) => match rx.recv_timeout(due.saturating_duration_since(Instant::now())) {
                Ok(m) => Some(m),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => break,
            },
            None => match rx.recv() {
                Ok(m) => Some(m),
                Err(_) => break,
            },
        };
        match msg {
            Some(ToWorker::Terminate) => break,
            Some(ToWorker::Message { data, ports }) => {
                let ports = id_array(&ports, &mut ctx);
                call(&mut ctx, "__oxide_message", &[JsValue::from(JsString::from(data)), ports]);
            }
            Some(ToWorker::Port { port, data, ports }) => {
                let ports = id_array(&ports, &mut ctx);
                call(&mut ctx, "__oxide_portMessage", &[JsValue::from(port as f64), JsValue::from(JsString::from(data)), ports]);
            }
            None => {}
        }
        for timer in due_timers(Instant::now()) {
            call(&mut ctx, "__oxide_fireTimer", &[JsValue::from(timer as f64)]);
        }
    }
    STATE.with_borrow_mut(|s| *s = None);
}

/// Takes the timers due at `now` (intervals are rescheduled; cleared ones dropped).
fn due_timers(now: Instant) -> Vec<u32> {
    with(|st| {
        let mut due = Vec::new();
        while st.timers.peek().is_some_and(|t| t.due <= now) {
            let Some(t) = st.timers.pop() else { break };
            if st.cancelled.remove(&t.id) {
                continue;
            }
            if let Some(every) = t.interval {
                st.timers.push(Timer { due: now + every, id: t.id, interval: t.interval });
            }
            due.push(t.id);
        }
        due
    })
}

fn eval_script(ctx: &mut Context, src: &str, name: &str) -> JsResult<JsValue> {
    let script = Script::parse(Source::from_bytes(src).with_path(std::path::Path::new(name)), None, ctx)?;
    script.evaluate(ctx)
}

fn run_jobs(ctx: &mut Context) {
    if let Err(e) = ctx.run_jobs() {
        report(ctx, &format!("(in promise) {e}"));
    }
}

/// Calls a host entry point of the worker global, then runs promise jobs.
fn call(ctx: &mut Context, name: &str, args: &[JsValue]) {
    let f = ctx.global_object().get(JsString::from(name), ctx).unwrap_or_default();
    if let Some(f) = f.as_callable()
        && let Err(e) = f.call(&JsValue::undefined(), args, ctx)
    {
        report(ctx, &e.to_string());
    }
    run_jobs(ctx);
}

/// An uncaught error: `error` fires at the worker's global; unless a handler cancels
/// it, it's logged and fires at the page's `Worker` object too.
fn report(ctx: &mut Context, message: &str) {
    let (hub, id, url) = with(|st| (st.hub.clone(), st.id, st.url.to_string()));
    let f = ctx.global_object().get(js_string!("__oxide_error"), ctx).unwrap_or_default();
    let args = [JsValue::from(JsString::from(message)), JsValue::from(JsString::from(url.as_str())), JsValue::from(0), JsValue::from(0)];
    let forward = match f.as_callable() {
        Some(f) => f.call(&JsValue::undefined(), &args, ctx).map(|v| v.to_boolean()).unwrap_or(true),
        None => true,
    };
    if forward {
        forward_uncaught(&hub, id, &url, message, "");
    }
}

/// Logs an error the worker didn't handle and fires it at the page's `Worker` object.
fn forward_uncaught(hub: &Hub, id: u32, url: &str, message: &str, stack: &str) {
    let stack = if stack.is_empty() { String::new() } else { format!("\n{stack}") };
    hub.host.log(LogLevel::Error, format!("Uncaught {message} (worker {url}){stack}"));
    hub.host.to_page(WorkerEvent::Error { worker: id, message: message.to_string(), filename: url.to_string(), load: false });
}

fn id_array(ids: &[u64], ctx: &mut Context) -> JsValue {
    JsArray::from_iter(ids.iter().map(|&i| JsValue::from(i as f64)), ctx).into()
}

/// Port ids (a flat array of numbers) from a script.
pub(crate) fn ids_arg(a: &[JsValue], i: usize, ctx: &mut Context) -> JsResult<Vec<u64>> {
    let Some(obj) = a.get(i).and_then(JsValue::as_object) else { return Ok(Vec::new()) };
    let list = JsArray::from_object(obj.clone())?;
    let len = list.length(ctx)?;
    let mut out = Vec::with_capacity(len as usize);
    for k in 0..len {
        let n = list.get(k, ctx)?.to_number(ctx)?;
        if n.is_finite() && n >= 1.0 {
            out.push(n as u64);
        }
    }
    // Pairs only (port, partner).
    out.truncate(out.len() & !1);
    Ok(out)
}

fn str_arg(a: &[JsValue], i: usize, ctx: &mut Context) -> JsResult<String> {
    match a.get(i) {
        Some(v) if !v.is_undefined() && !v.is_null() => Ok(v.to_string(ctx)?.to_std_string_escaped()),
        _ => Ok(String::new()),
    }
}

fn num_arg(a: &[JsValue], i: usize) -> f64 {
    a.get(i).and_then(JsValue::as_number).filter(|n| n.is_finite()).unwrap_or(0.0)
}

// ---------------------------------------------------------------------------------------
// Natives of the worker global (`__oxide`, removed by worker.js)

fn log(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let level = match str_arg(a, 0, ctx)?.as_str() {
        "warn" => LogLevel::Warn,
        "error" => LogLevel::Error,
        "debug" => LogLevel::Debug,
        _ => LogLevel::Log,
    };
    let text = str_arg(a, 1, ctx)?;
    let hub = with(|st| st.hub.clone());
    hub.host.log(level, text);
    Ok(JsValue::undefined())
}

fn now(_: &JsValue, _: &[JsValue], _: &mut Context) -> JsResult<JsValue> {
    Ok(JsValue::from(with(|st| st.start.elapsed().as_secs_f64() * 1000.0)))
}

fn time_origin(_: &JsValue, _: &[JsValue], _: &mut Context) -> JsResult<JsValue> {
    Ok(JsValue::from(with(|st| st.epoch_ms)))
}

fn set_timer(_: &JsValue, a: &[JsValue], _: &mut Context) -> JsResult<JsValue> {
    let id = num_arg(a, 0) as u32;
    let ms = num_arg(a, 1).max(0.0);
    let repeat = a.get(2).is_some_and(JsValue::to_boolean);
    let d = Duration::from_secs_f64(ms / 1000.0);
    // Intervals below 4 ms are clamped, as browsers do, so loops can't spin.
    let interval = repeat.then(|| d.max(Duration::from_millis(4)));
    with(|st| {
        st.cancelled.remove(&id);
        st.timers.push(Timer { due: Instant::now() + d, id, interval });
    });
    Ok(JsValue::undefined())
}

fn clear_timer(_: &JsValue, a: &[JsValue], _: &mut Context) -> JsResult<JsValue> {
    let id = num_arg(a, 0) as u32;
    with(|st| {
        if st.timers.iter().any(|t| t.id == id) {
            st.cancelled.insert(id);
        }
    });
    Ok(JsValue::undefined())
}

fn post_to_parent(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let data = str_arg(a, 0, ctx)?;
    let ports = ids_arg(a, 1, ctx)?;
    let (hub, id) = with(|st| (st.hub.clone(), st.id));
    hub.post_to_page(id, data, ports);
    Ok(JsValue::undefined())
}

fn port_send(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let port = num_arg(a, 0) as u64;
    let data = str_arg(a, 1, ctx)?;
    let ports = ids_arg(a, 2, ctx)?;
    let hub = with(|st| st.hub.clone());
    hub.port_send(port, data, ports);
    Ok(JsValue::undefined())
}

fn new_port_id(_: &JsValue, _: &[JsValue], _: &mut Context) -> JsResult<JsValue> {
    let (hub, id) = with(|st| (st.hub.clone(), st.id));
    Ok(JsValue::from(hub.new_port(Owner::Worker(id)) as f64))
}

/// `importScripts(url)`: fetches and runs one classic script in the worker's global
/// scope. Returns null, or the network error as a string (worker.js throws a
/// `NetworkError`); the script's own exceptions propagate.
fn import_script(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let spec = str_arg(a, 0, ctx)?;
    let (hub, base) = with(|st| (st.hub.clone(), st.url.clone()));
    let url = match base.join(&spec) {
        Ok(u) if matches!(u.scheme(), "http" | "https" | "data") => u,
        Ok(u) => return Ok(JsValue::from(JsString::from(format!("importScripts: unsupported URL {u}")))),
        Err(e) => return Ok(JsValue::from(JsString::from(format!("importScripts: invalid URL {spec}: {e}")))),
    };
    match hub.host.load_script(&url) {
        Ok(src) => {
            eval_script(ctx, &src, url.as_str())?;
            Ok(JsValue::null())
        }
        Err(e) => Ok(JsValue::from(JsString::from(format!("Failed to load {url}: {e}")))),
    }
}

/// `uncaught(message, stack)`: worker.js caught an error in a task, fired `error` at the
/// global, and nothing cancelled it.
fn uncaught(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let message = str_arg(a, 0, ctx)?;
    let stack = str_arg(a, 1, ctx)?;
    let (hub, id, url) = with(|st| (st.hub.clone(), st.id, st.url.to_string()));
    forward_uncaught(&hub, id, &url, &message, &stack);
    Ok(JsValue::undefined())
}

fn close(_: &JsValue, _: &[JsValue], _: &mut Context) -> JsResult<JsValue> {
    with(|st| st.closing = true);
    Ok(JsValue::undefined())
}

fn info(_: &JsValue, _: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let (url, name, nav) = with(|st| (st.url.to_string(), st.name.clone(), st.navigator.clone()));
    let items = [url, name, nav].map(|s| JsValue::from(JsString::from(s)));
    Ok(JsArray::from_iter(items, ctx).into())
}

fn register(ctx: &mut Context) -> JsResult<()> {
    type Native = fn(&JsValue, &[JsValue], &mut Context) -> JsResult<JsValue>;
    let table: &[(&str, Native, usize)] = &[
        ("log", log, 2),
        ("now", now, 0),
        ("timeOrigin", time_origin, 0),
        ("setTimer", set_timer, 3),
        ("clearTimer", clear_timer, 1),
        ("postToParent", post_to_parent, 2),
        ("portSend", port_send, 3),
        ("newPortId", new_port_id, 0),
        ("importScript", import_script, 1),
        ("urlParts", crate::natives::url_parts, 2),
        ("randomBytes", crate::natives::random_bytes, 1),
        ("close", close, 0),
        ("uncaught", uncaught, 2),
        ("info", info, 0),
    ];
    let mut obj = ObjectInitializer::new(ctx);
    for (name, f, len) in table {
        obj.function(NativeFunction::from_fn_ptr(*f), JsString::from(*name), *len);
    }
    let obj = obj.build();
    ctx.register_global_property(js_string!("__oxide"), obj, boa_engine::property::Attribute::all())?;
    Ok(())
}
