//! Dedicated workers (`new Worker(url)`).
//!
//! Each worker runs its own engine on its own thread of the renderer, with a small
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
//! `ArrayBuffer`s are copied, not detached; no shared memory.

use std::cell::RefCell;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use url::Url;

use crate::LogLevel;
use crate::engine::{Call, Engine, Native, Options, Result, Stopper, Value};
use crate::forms::{self, FileId};

pub(crate) const MESSAGING: &str = include_str!("messaging.js");
pub(crate) const SHARED: &str = include_str!("shared.js");
const WORKER_PRELUDE: &str = include_str!("worker.js");

/// Workers one page may have alive at once.
const MAX_WORKERS: usize = 64;

/// What workers need from the renderer that hosts them.
pub trait WorkerHost: Send + Sync {
    /// Fetches a classic script (a worker's main script or an `importScripts` URL),
    /// blocking the calling thread.
    fn load_script(&self, url: &Url) -> Result<String, String>;
    /// Reads a piece of a file the user gave to the page, blocking the calling thread.
    fn read_file(&self, _id: FileId, _start: u64, _len: u64) -> Option<Vec<u8>> {
        None
    }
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
    Message {
        data: String,
        ports: Vec<u64>,
    },
    Port {
        port: u64,
        data: String,
        ports: Vec<u64>,
    },
    /// The engine has tasks to run.
    Wake,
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

struct Handle {
    tx: Sender<ToWorker>,
    /// Set once the worker's engine exists.
    stopper: Option<Stopper>,
}

impl Handle {
    /// Ends the worker, even in the middle of a task.
    fn terminate(self) {
        let _ = self.tx.send(ToWorker::Terminate);
        if let Some(s) = self.stopper {
            s.stop();
        }
    }
}

#[derive(Default)]
struct HubState {
    workers: HashMap<u32, Handle>,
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
                if let Some(h) = st.workers.get(&w) {
                    let _ = h.tx.send(m);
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
            st.workers.insert(id, Handle { tx: tx.clone(), stopper: None });
        }
        let hub = self.clone();
        let spawned = std::thread::Builder::new()
            .name(format!("oxide-worker-{id}"))
            // Deeply recursive scripts, as on the page thread.
            .stack_size(16 * 1024 * 1024)
            .spawn(move || {
                let init = Init { id, url, name, navigator };
                run(&hub, init, source, tx, rx);
                hub.lock().workers.remove(&id);
            });
        if spawned.is_err() {
            self.lock().workers.remove(&id);
            return false;
        }
        true
    }

    /// `worker.terminate()`: the worker stops at once.
    pub(crate) fn terminate(&self, id: u32) {
        if let Some(h) = self.lock().workers.remove(&id) {
            h.terminate();
        }
    }

    /// Stops every worker (the page is going away).
    pub(crate) fn shutdown(&self) {
        for (_, h) in self.lock().workers.drain() {
            h.terminate();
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

fn run(hub: &Arc<Hub>, init: Init, source: Option<String>, tx: Sender<ToWorker>, rx: Receiver<ToWorker>) {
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
    let mut engine = Engine::new(Options::default());
    engine.wake_with(Arc::new(move || drop(tx.send(ToWorker::Wake))));
    match hub.lock().workers.get_mut(&id) {
        Some(h) => h.stopper = Some(engine.stopper()),
        // Terminated already.
        None => return,
    }
    register(&mut engine);
    if let Err(e) = [(SHARED, "shared.js"), (MESSAGING, "messaging.js"), (WORKER_PRELUDE, "worker.js")]
        .into_iter()
        .try_for_each(|(src, name)| eval(&mut engine, src, name))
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
            if let Err(e) = eval(&mut engine, &src, url.as_str()) {
                report(&mut engine, &e);
            }
            run_jobs(&mut engine);
        }
        Err(e) => {
            hub.host.log(LogLevel::Error, format!("Failed to load worker script {url}: {e}"));
            hub.host.to_page(WorkerEvent::Error { worker: id, message: e, filename: url.to_string(), load: true });
            return;
        }
    }
    loop {
        if with(|st| st.closing) || engine.out_of_memory() {
            break;
        }
        let timer = with(|st| st.timers.peek().map(|t| t.due));
        let next = [timer, engine.next_task()].into_iter().flatten().min();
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
                let ports = Value::list(ports);
                call(&mut engine, "__oxide_message", &[Value::from(data), ports]);
            }
            Some(ToWorker::Port { port, data, ports }) => {
                let ports = Value::list(ports);
                call(&mut engine, "__oxide_portMessage", &[Value::from(port), Value::from(data), ports]);
            }
            Some(ToWorker::Wake) | None => {}
        }
        if engine.run_tasks(Instant::now()) {
            run_jobs(&mut engine);
        }
        for timer in due_timers(Instant::now()) {
            call(&mut engine, "__oxide_fireTimer", &[Value::from(timer)]);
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

fn eval(engine: &mut Engine, src: &str, name: &str) -> Result<(), String> {
    let script = engine.compile(src, name)?;
    engine.run(&script).map(|_| ())
}

fn run_jobs(engine: &mut Engine) {
    if let Err(e) = engine.run_jobs() {
        report(engine, &format!("(in promise) {e}"));
    }
}

/// Calls a host entry point of the worker global, then runs promise jobs.
fn call(engine: &mut Engine, name: &str, args: &[Value]) {
    if let Err(e) = engine.call(name, args) {
        report(engine, &e);
    }
    run_jobs(engine);
}

/// An uncaught error: `error` fires at the worker's global; unless a handler cancels
/// it, it's logged and fires at the page's `Worker` object too.
fn report(engine: &mut Engine, message: &str) {
    let (hub, id, url) = with(|st| (st.hub.clone(), st.id, st.url.to_string()));
    // No handler cancelled it (or there's no `__oxide_error` yet: `undefined`).
    let args = [Value::from(message), Value::from(url.as_str()), Value::from(0), Value::from(0)];
    let forward = engine.call("__oxide_error", &args).map_or(true, |v| v == Value::Undefined || v.truthy());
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

/// Port ids (a flat array of numbers) from a script.
pub(crate) fn ids_arg(c: &mut Call, i: usize) -> Result<Vec<u64>> {
    let mut out: Vec<u64> = c.nums(i)?.into_iter().filter(|n| n.is_finite() && *n >= 1.0).map(|n| n as u64).collect();
    // Pairs only (port, partner).
    out.truncate(out.len() & !1);
    Ok(out)
}

fn num_arg(c: &Call, i: usize) -> f64 {
    c.num(i).filter(|n| n.is_finite()).unwrap_or(0.0)
}

// ---------------------------------------------------------------------------------------
// Natives of the worker global (`__oxide`, removed by worker.js)

fn log(c: &mut Call) -> Result<Value> {
    let level = match c.str(0)?.as_str() {
        "warn" => LogLevel::Warn,
        "error" => LogLevel::Error,
        "debug" => LogLevel::Debug,
        _ => LogLevel::Log,
    };
    let text = c.str(1)?;
    let hub = with(|st| st.hub.clone());
    hub.host.log(level, text);
    Ok(Value::Undefined)
}

fn now(_: &mut Call) -> Result<Value> {
    Ok(Value::from(with(|st| st.start.elapsed().as_secs_f64() * 1000.0)))
}

fn time_origin(_: &mut Call) -> Result<Value> {
    Ok(Value::from(with(|st| st.epoch_ms)))
}

fn set_timer(c: &mut Call) -> Result<Value> {
    let id = num_arg(c, 0) as u32;
    let repeat = c.truthy(2);
    let d = crate::natives::timer_delay(num_arg(c, 1));
    // Intervals below 4 ms are clamped, as browsers do, so loops can't spin.
    let interval = repeat.then(|| d.max(Duration::from_millis(4)));
    with(|st| {
        st.cancelled.remove(&id);
        st.timers.push(Timer { due: Instant::now() + d, id, interval });
    });
    Ok(Value::Undefined)
}

fn clear_timer(c: &mut Call) -> Result<Value> {
    let id = num_arg(c, 0) as u32;
    with(|st| {
        if st.timers.iter().any(|t| t.id == id) {
            st.cancelled.insert(id);
        }
    });
    Ok(Value::Undefined)
}

fn post_to_parent(c: &mut Call) -> Result<Value> {
    let data = c.str(0)?;
    let ports = ids_arg(c, 1)?;
    let (hub, id) = with(|st| (st.hub.clone(), st.id));
    hub.post_to_page(id, data, ports);
    Ok(Value::Undefined)
}

fn port_send(c: &mut Call) -> Result<Value> {
    let port = num_arg(c, 0) as u64;
    let data = c.str(1)?;
    let ports = ids_arg(c, 2)?;
    let hub = with(|st| st.hub.clone());
    hub.port_send(port, data, ports);
    Ok(Value::Undefined)
}

fn new_port_id(_: &mut Call) -> Result<Value> {
    let (hub, id) = with(|st| (st.hub.clone(), st.id));
    Ok(Value::from(hub.new_port(Owner::Worker(id)) as f64))
}

/// `readFile(id, start, length)`: as in pages.
fn read_file(c: &mut Call) -> Result<Value> {
    let Some((id, start, len)) = forms::wanted(c)? else { return Ok(Value::Null) };
    let hub = with(|st| st.hub.clone());
    Ok(c.blocking(|| hub.host.read_file(id, start, len)).map_or(Value::Null, Value::Bytes))
}

/// `importScripts(url)`: fetches and runs one classic script in the worker's global
/// scope. Returns null, or the network error as a string (worker.js throws a
/// `NetworkError`); the script's own exceptions propagate.
fn import_script(c: &mut Call) -> Result<Value> {
    let spec = c.str(0)?;
    let (hub, base) = with(|st| (st.hub.clone(), st.url.clone()));
    let url = match base.join(&spec) {
        Ok(u) if matches!(u.scheme(), "http" | "https" | "data") => u,
        Ok(u) => return Ok(Value::from(format!("importScripts: unsupported URL {u}"))),
        Err(e) => return Ok(Value::from(format!("importScripts: invalid URL {spec}: {e}"))),
    };
    match c.blocking(|| hub.host.load_script(&url)) {
        Ok(src) => {
            c.run_script(&src, url.as_str())?;
            Ok(Value::Null)
        }
        Err(e) => Ok(Value::from(format!("Failed to load {url}: {e}"))),
    }
}

/// `uncaught(message, stack)`: worker.js caught an error in a task, fired `error` at the
/// global, and nothing cancelled it.
fn uncaught(c: &mut Call) -> Result<Value> {
    let message = c.str(0)?;
    let stack = c.str(1)?;
    let (hub, id, url) = with(|st| (st.hub.clone(), st.id, st.url.to_string()));
    forward_uncaught(&hub, id, &url, &message, &stack);
    Ok(Value::Undefined)
}

fn close(_: &mut Call) -> Result<Value> {
    with(|st| st.closing = true);
    Ok(Value::Undefined)
}

fn info(_: &mut Call) -> Result<Value> {
    let (url, name, nav) = with(|st| (st.url.to_string(), st.name.clone(), st.navigator.clone()));
    let items = [url, name, nav].map(Value::from);
    Ok(Value::list(items))
}

fn register(engine: &mut Engine) {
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
        ("readFile", read_file, 3),
        ("randomBytes", crate::natives::random_bytes, 1),
        ("close", close, 0),
        ("uncaught", uncaught, 2),
        ("info", info, 0),
    ];
    engine.register("__oxide", &[table, crate::text::NATIVES].concat());
}
