//! Dedicated workers (`new Worker(url)`).
//!
//! Each worker runs its own engine on its own thread of the renderer, with a small
//! worker global (`worker.js`) instead of the page's DOM prelude. Engines share no
//! objects: a message is serialized to a JSON tree by `messaging.js` (structured clone)
//! and moves between threads as a string, together with the ids of the `MessagePort`s
//! it transfers and the memory of its `ArrayBuffer`s, which isn't copied.
//!
//! The [`Hub`] routes everything. It knows which engine owns each port id: an id is
//! owned by the engine that allocated it, and moves to the receiving engine when a
//! message transfers it, so either side of a `MessageChannel` can later be handed to
//! another engine and keep talking (reCAPTCHA creates a channel inside its worker and
//! transfers one end to the page).
//!
//! What a worker asks of the browser (`asks.rs`) goes to it directly, and so do the answers:
//! the [`WorkerHost`] gives them to the worker's [`WorkerInbox`]. A page that is busy
//! holds none of its workers up.
//!
//! Limits: no workers inside workers; no shared memory.

use std::cell::RefCell;
use std::collections::{BinaryHeap, HashMap, HashSet, VecDeque};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use url::Url;

use crate::asks::{self, FetchPart, HostAnswer};
use crate::engine::{Call, Cx, Engine, Loader, Memory, Module, Native, Options, Result, Stopper, Value};
use crate::forms::{self, FileId};
use crate::natives::HostRequest;
use crate::{IDB_TURN, LogLevel};

pub(crate) const MESSAGING: &str = include_str!("messaging.js");
pub(crate) const SHARED: &str = include_str!("shared.js");
pub(crate) const NET: &str = include_str!("net.js");
pub(crate) const IDB: &str = include_str!("idb.js");
pub(crate) const CACHES: &str = include_str!("caches.js");
const WORKER_PRELUDE: &str = include_str!("worker.js");

/// Workers one page may have alive at once.
const MAX_WORKERS: usize = 64;

/// What workers need from the renderer that hosts them.
pub trait WorkerHost: Send + Sync {
    /// Fetches a classic script (an `importScripts` URL), blocking the calling thread.
    fn load_script(&self, url: &Url) -> Result<String, String>;
    /// The same for the script a worker begins with, which must be of the page's own origin.
    fn load_main(&self, url: &Url, module: bool) -> Result<String, String> {
        if module { self.load_module(url) } else { self.load_script(url) }
    }
    /// The same for a module.
    fn load_module(&self, _url: &Url) -> Result<String, String> {
        Err("modules can't be loaded here".into())
    }
    /// Worker `worker` starts: what the browser answers it goes to `inbox`.
    fn joined(&self, _worker: u32, _inbox: WorkerInbox) {}
    /// It has ended.
    fn left(&self, _worker: u32) {}
    /// It asks for something: one of the requests a page makes of the network or of
    /// databases.
    fn request(&self, _worker: u32, _req: HostRequest) {}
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
    Message { worker: u32, data: String, ports: Vec<u64>, buffers: Vec<Memory> },
    /// A message for a port the page owns.
    Port { port: u64, data: String, ports: Vec<u64>, buffers: Vec<Memory> },
    /// An uncaught error in the worker, or (`load`) its script couldn't be fetched.
    Error { worker: u32, message: String, filename: String, at: (u32, u32), load: bool },
}

/// Where a worker hears what became of its requests.
#[derive(Clone)]
pub struct WorkerInbox(Sender<ToWorker>);

impl WorkerInbox {
    pub fn answer(&self, answer: HostAnswer) {
        let _ = self.0.send(ToWorker::Answer(answer));
    }
}

enum ToWorker {
    Message {
        data: String,
        ports: Vec<u64>,
        buffers: Vec<Memory>,
    },
    Port {
        port: u64,
        data: String,
        ports: Vec<u64>,
        buffers: Vec<Memory>,
    },
    Answer(HostAnswer),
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

    pub(crate) fn host(&self) -> &dyn WorkerHost {
        &*self.host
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

    fn port_send(&self, port: u64, data: String, ports: Vec<u64>, buffers: Vec<Memory>) {
        let Some(owner) = self.lock().ports.get(&port).copied() else { return };
        let ids = ports.clone();
        self.route(owner, &ids, move || match owner {
            Owner::Page => Routed::Page(WorkerEvent::Port { port, data, ports, buffers }),
            Owner::Worker(_) => Routed::Worker(ToWorker::Port { port, data, ports, buffers }),
        });
    }

    fn post_to_worker(&self, worker: u32, data: String, ports: Vec<u64>, buffers: Vec<Memory>) {
        let ids = ports.clone();
        self.route(Owner::Worker(worker), &ids, move || Routed::Worker(ToWorker::Message { data, ports, buffers }));
    }

    fn post_to_page(&self, worker: u32, data: String, ports: Vec<u64>, buffers: Vec<Memory>) {
        let ids = ports.clone();
        self.route(Owner::Page, &ids, move || Routed::Page(WorkerEvent::Message { worker, data, ports, buffers }));
    }

    /// Starts a worker on a new thread.
    pub(crate) fn start(self: &Arc<Self>, init: Init) -> bool {
        let id = init.id;
        let (tx, rx) = channel();
        {
            let mut st = self.lock();
            if st.workers.len() >= MAX_WORKERS || st.workers.contains_key(&id) {
                return false;
            }
            st.workers.insert(id, Handle { tx: tx.clone(), stopper: None });
        }
        self.host.joined(id, WorkerInbox(tx.clone()));
        let hub = self.clone();
        let spawned = std::thread::Builder::new()
            .name(format!("oxide-worker-{id}"))
            // Deeply recursive scripts, as on the page thread.
            .stack_size(16 * 1024 * 1024)
            .spawn(move || {
                run(&hub, init, tx, rx);
                STATE.with_borrow_mut(|s| *s = None);
                INBOX.with_borrow_mut(|i| *i = None);
                hub.lock().workers.remove(&id);
                hub.host.left(id);
            });
        if spawned.is_err() {
            self.lock().workers.remove(&id);
            self.host.left(id);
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

    pub(crate) fn page_port_send(&self, port: u64, data: String, ports: Vec<u64>, buffers: Vec<Memory>) {
        self.port_send(port, data, ports, buffers);
    }

    pub(crate) fn page_post(&self, worker: u32, data: String, ports: Vec<u64>, buffers: Vec<Memory>) {
        self.post_to_worker(worker, data, ports, buffers);
    }
}

enum Routed {
    Page(WorkerEvent),
    Worker(ToWorker),
}

/// What a worker starts with.
pub(crate) struct Init {
    pub id: u32,
    pub url: Url,
    /// The script, if `url` is a `blob:` one, which the page knows; otherwise the worker
    /// fetches it.
    pub source: Option<String>,
    pub name: String,
    /// The page's navigator as JSON, which the worker's `WorkerNavigator` mirrors.
    pub navigator: String,
    pub module: bool,
    /// Whether its databases and caches may keep anything.
    pub may_store: bool,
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
    init: Init,
    start: Instant,
    epoch_ms: f64,
    timers: BinaryHeap<Timer>,
    cancelled: HashSet<u32>,
    closing: bool,
    next_ask: u32,
    /// `idb.js` has events to fire.
    idb_due: bool,
    /// It has transactions made in this task.
    idb_fresh: bool,
}

/// What comes to the worker, and what a script that waited for something else has left.
struct Inbox {
    rx: Receiver<ToWorker>,
    left: VecDeque<ToWorker>,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
    static INBOX: RefCell<Option<Inbox>> = const { RefCell::new(None) };
}

/// The worker whose thread this is.
pub(crate) fn here() -> Option<(Arc<Hub>, u32)> {
    STATE.with_borrow(|s| s.as_ref().map(|s| (s.hub.clone(), s.init.id)))
}

/// A number for something it asks of the browser.
pub(crate) fn next_ask() -> u32 {
    with(|st| {
        st.next_ask += 1;
        st.next_ask
    })
}

pub(crate) fn idb_due() {
    with(|st| st.idb_due = true);
}

pub(crate) fn idb_fresh() {
    with(|st| st.idb_fresh = true);
}

pub(crate) fn may_store() -> bool {
    with(|st| st.init.may_store)
}

/// The next message, by `until`.
fn receive(until: Option<Instant>) -> Result<ToWorker, RecvTimeoutError> {
    INBOX.with_borrow_mut(|i| {
        let i = i.as_mut().expect("the worker's thread has its inbox");
        match (i.left.pop_front(), until) {
            (Some(m), _) => Ok(m),
            (None, Some(t)) => i.rx.recv_timeout(t.saturating_duration_since(Instant::now())),
            (None, None) => i.rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
        }
    })
}

/// The worker's modules by URL. It waits for each: nothing of it goes on before they run.
#[derive(Default)]
struct Modules(RefCell<HashMap<String, Result<Module, String>>>);

impl Loader for Modules {
    fn import(&self, cx: &mut Cx, from: &str, spec: &str) -> Result<Module, String> {
        let base = Url::parse(from).unwrap_or_else(|_| with(|st| st.init.url.clone()));
        let relative = spec.starts_with('/') || spec.starts_with("./") || spec.starts_with("../");
        let url = if relative { base.join(spec) } else { Url::parse(spec) };
        let url = url.map_err(|e| format!("Failed to resolve module specifier \"{spec}\": {e}"))?;
        if !matches!(url.scheme(), "http" | "https" | "data") {
            return Err(format!("Unsupported module URL scheme: {url}"));
        }
        let known = self.0.borrow().get(url.as_str()).cloned();
        known.unwrap_or_else(|| {
            let hub = with(|st| st.hub.clone());
            let source = cx.blocking(|| hub.host.load_module(&url));
            let module = source
                .map_err(|e| format!("Failed to load module {url}: {e}"))
                .and_then(|src| cx.compile_module(&src, url.as_str()).map_err(|e| format!("{e} ({url})")));
            self.0.borrow_mut().insert(url.into(), module.clone());
            module
        })
    }
}

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    STATE.with_borrow_mut(|s| f(s.as_mut().expect("worker state is installed on this thread")))
}

fn run(hub: &Arc<Hub>, mut init: Init, tx: Sender<ToWorker>, rx: Receiver<ToWorker>) {
    let (id, url, source, module) = (init.id, init.url.clone(), init.source.take(), init.module);
    let epoch_ms = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64() * 1000.0);
    STATE.with_borrow_mut(|s| {
        *s = Some(State {
            hub: hub.clone(),
            init,
            start: Instant::now(),
            epoch_ms,
            timers: BinaryHeap::new(),
            cancelled: HashSet::new(),
            closing: false,
            next_ask: 0,
            idb_due: false,
            idb_fresh: false,
        })
    });
    INBOX.with_borrow_mut(|i| *i = Some(Inbox { rx, left: VecDeque::new() }));
    let modules = Rc::new(Modules::default());
    let mut engine = Engine::new(Options { loader: Some(modules.clone()), ..Options::default() });
    engine.wake_with(Arc::new(move || drop(tx.send(ToWorker::Wake))));
    match hub.lock().workers.get_mut(&id) {
        Some(h) => h.stopper = Some(engine.stopper()),
        // Terminated already.
        None => return,
    }
    register(&mut engine);
    let scripts = [
        (SHARED, "shared.js"),
        (MESSAGING, "messaging.js"),
        (NET, "net.js"),
        (IDB, "idb.js"),
        (CACHES, "caches.js"),
        (WORKER_PRELUDE, "worker.js"),
    ];
    if let Err(e) = scripts.into_iter().try_for_each(|(src, name)| eval(&mut engine, src, name)) {
        // A broken worker prelude is a bug in Oxide, not in the page.
        hub.host.log(LogLevel::Error, format!("worker setup failed: {e}"));
        return;
    }
    let source = match source {
        Some(s) => Ok(s),
        None => hub.host.load_main(&url, module),
    };
    match source {
        Ok(src) => {
            let ran = if module { run_module(&mut engine, &modules, &src, &url) } else { run_script(&mut engine, &src, url.as_str()) };
            if let Err(e) = ran {
                report(&mut engine, &e);
            }
            run_jobs(&mut engine);
        }
        Err(e) => {
            hub.host.log(LogLevel::Error, format!("Failed to load worker script {url}: {e}"));
            hub.host.to_page(WorkerEvent::Error { worker: id, message: e, filename: url.to_string(), at: (0, 0), load: true });
            return;
        }
    }
    loop {
        if with(|st| st.closing) || engine.out_of_memory() {
            break;
        }
        let (timer, idb) = with(|st| (st.timers.peek().map(|t| t.due), st.idb_due));
        let next = [timer, engine.next_task(), idb.then(Instant::now)].into_iter().flatten().min();
        let msg = match receive(next) {
            Ok(m) => Some(m),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        match msg {
            Some(ToWorker::Terminate) => break,
            Some(ToWorker::Message { data, ports, buffers }) => {
                call(&mut engine, "__oxide_message", &[Value::from(data), Value::list(ports), Value::list(buffers)]);
            }
            Some(ToWorker::Port { port, data, ports, buffers }) => {
                let args = [Value::from(port), Value::from(data), Value::list(ports), Value::list(buffers)];
                call(&mut engine, "__oxide_portMessage", &args);
            }
            Some(ToWorker::Answer(answer)) => {
                let (name, args) = answer.call();
                call(&mut engine, name, &args);
            }
            Some(ToWorker::Wake) | None => {}
        }
        if engine.run_tasks(Instant::now()) {
            run_jobs(&mut engine);
        }
        run_idb(&mut engine);
        for timer in due_timers(Instant::now()) {
            if !with(|st| st.closing) {
                call(&mut engine, "__oxide_fireTimer", &[Value::from(timer)]);
            }
        }
    }
}

/// Loads a module worker's modules, and runs them.
fn run_module(engine: &mut Engine, modules: &Modules, src: &str, url: &Url) -> Result<(), String> {
    let module = engine.compile_module(src, url.as_str())?;
    modules.0.borrow_mut().insert(url.to_string(), Ok(module.clone()));
    engine.load_module(&module)?;
    let done = engine.evaluate_module(&module)?;
    run_jobs(engine);
    engine.rejection(&done).map_or(Ok(()), Err)
}

/// Fires the events databases have for the worker, for a while.
fn run_idb(engine: &mut Engine) {
    let until = Instant::now() + IDB_TURN;
    while Instant::now() < until && with(|st| !st.closing && std::mem::take(&mut st.idb_due)) {
        match engine.call("__oxide_idbNext", &[]) {
            Ok(more) if !more.truthy() => {}
            r => {
                idb_due();
                r.map_or_else(|e| report(engine, &e), drop);
            }
        }
        run_jobs(engine);
    }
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

/// The worker's own script: what it throws is reported with its place.
fn run_script(engine: &mut Engine, src: &str, name: &str) -> Result<(), String> {
    let script = engine.compile(src, name)?;
    engine.run_reporting(&script, "__oxide_uncaught")
}

fn eval(engine: &mut Engine, src: &str, name: &str) -> Result<(), String> {
    let script = engine.compile(src, name)?;
    engine.run(&script).map(|_| ())
}

fn run_jobs(engine: &mut Engine) {
    if let Err(e) = engine.run_jobs() {
        report(engine, &format!("(in promise) {e}"));
    }
    if let Some(errors) = engine.notify_rejections("__oxide_unhandledRejection") {
        for e in errors {
            report(engine, &e);
        }
        // (Handlers may have queued more.)
        let _ = engine.run_jobs();
    }
    // Database transactions made in the task can't be used after it.
    if with(|st| std::mem::take(&mut st.idb_fresh))
        && let Err(e) = engine.call("__oxide_idbEnded", &[])
    {
        report(engine, &e);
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
    let (hub, id, url) = with(|st| (st.hub.clone(), st.init.id, st.init.url.to_string()));
    // No handler cancelled it (or there's no `__oxide_error` yet: `undefined`).
    let args = [Value::from(message), Value::from(url.as_str()), Value::from(0), Value::from(0)];
    let forward = engine.call("__oxide_error", &args).map_or(true, |v| v == Value::Undefined || v.truthy());
    if forward {
        forward_uncaught(&hub, id, &url, message, "", (0, 0));
    }
}

/// Logs an error the worker didn't handle and fires it at the page's `Worker` object.
fn forward_uncaught(hub: &Hub, id: u32, url: &str, message: &str, stack: &str, at: (u32, u32)) {
    let stack = if stack.is_empty() { String::new() } else { format!("\n{stack}") };
    hub.host.log(LogLevel::Error, format!("Uncaught {message} (worker {url}){stack}"));
    hub.host.to_page(WorkerEvent::Error { worker: id, message: message.to_string(), filename: url.to_string(), at, load: false });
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
    let buffers = c.memories(2)?;
    let (hub, id) = with(|st| (st.hub.clone(), st.init.id));
    hub.post_to_page(id, data, ports, buffers);
    Ok(Value::Undefined)
}

fn port_send(c: &mut Call) -> Result<Value> {
    let port = num_arg(c, 0) as u64;
    let data = c.str(1)?;
    let ports = ids_arg(c, 2)?;
    let buffers = c.memories(3)?;
    let hub = with(|st| st.hub.clone());
    hub.port_send(port, data, ports, buffers);
    Ok(Value::Undefined)
}

fn new_port_id(_: &mut Call) -> Result<Value> {
    let (hub, id) = with(|st| (st.hub.clone(), st.init.id));
    Ok(Value::from(hub.new_port(Owner::Worker(id)) as f64))
}

/// `readFile(id, start, length)`: as in pages.
fn read_file(c: &mut Call) -> Result<Value> {
    let Some((id, start, len)) = forms::wanted(c)? else { return Ok(Value::Null) };
    let hub = with(|st| st.hub.clone());
    Ok(c.blocking(|| hub.host.read_file(id, start, len)).map_or(Value::Null, Value::Bytes))
}

/// `fetchSync(…as fetch, timeout)`: the script waits for all of the response: `[status, text,
/// url, headers, body]`, or why there is none. Whatever else comes meanwhile waits too.
fn fetch_sync(c: &mut Call) -> Result<Value> {
    let req = asks::fetch_request(c)?;
    let HostRequest::Fetch { id, .. } = req else { return Ok(Value::Null) };
    let most = Duration::from_secs_f64(num_arg(c, 10).clamp(0.0, 1e9) / 1000.0);
    let until = (most > Duration::ZERO).then(|| Instant::now() + most);
    let (hub, me) = with(|st| (st.hub.clone(), st.init.id));
    hub.host.request(me, req);
    let got = c.blocking(|| {
        let (mut head, mut body, mut others) = (None, Vec::new(), VecDeque::new());
        let out = loop {
            match receive(until) {
                Ok(ToWorker::Answer(HostAnswer::Fetch { id: of, part })) if of == id => match part {
                    FetchPart::Head(h) => head = Some(h),
                    FetchPart::Data(b) => {
                        hub.host.request(me, HostRequest::FetchTook { id, bytes: b.0.len() as u64 });
                        body.extend(b.0);
                    }
                    FetchPart::End(None) => break head.take().map(|h| (h, body)).ok_or_else(|| "no response".to_string()),
                    FetchPart::End(Some(e)) => break Err(e),
                },
                Ok(ToWorker::Terminate) => {
                    others.push_front(ToWorker::Terminate);
                    break Err("the worker ends".into());
                }
                Ok(m) => others.push_back(m),
                Err(RecvTimeoutError::Timeout) => {
                    hub.host.request(me, HostRequest::FetchAbort { id });
                    break Err("timeout".into());
                }
                Err(RecvTimeoutError::Disconnected) => break Err("the page is gone".into()),
            }
        };
        INBOX.with_borrow_mut(|i| {
            let left = &mut i.as_mut().expect("the worker's thread has its inbox").left;
            others.append(left);
            *left = others;
        });
        out
    });
    Ok(match got {
        Ok((h, body)) => {
            let headers = Value::list(h.headers.into_iter().flat_map(|(k, v)| [k, v]));
            Value::List(vec![h.status.into(), h.status_text.into(), h.url.into(), headers, body.into()])
        }
        Err(e) => e.into(),
    })
}

/// `importScripts(url)`: fetches and runs one classic script in the worker's global
/// scope. Returns null, or the network error as a string (worker.js throws a
/// `NetworkError`); the script's own exceptions propagate.
fn import_script(c: &mut Call) -> Result<Value> {
    let spec = c.str(0)?;
    let (hub, base) = with(|st| (st.hub.clone(), st.init.url.clone()));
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

/// `uncaught(message, stack, file, line, column)`: worker.js caught an error in a task, fired `error` at the
/// global, and nothing cancelled it.
fn uncaught(c: &mut Call) -> Result<Value> {
    let message = c.str(0)?;
    let stack = c.str(1)?;
    let (hub, id, url) = with(|st| (st.hub.clone(), st.init.id, st.init.url.to_string()));
    let file = c.str(2).ok().filter(|f| !f.is_empty()).unwrap_or(url);
    forward_uncaught(&hub, id, &file, &message, &stack, (num_arg(c, 3) as u32, num_arg(c, 4) as u32));
    Ok(Value::Undefined)
}

fn close(_: &mut Call) -> Result<Value> {
    with(|st| st.closing = true);
    Ok(Value::Undefined)
}

fn info(_: &mut Call) -> Result<Value> {
    let (url, name, nav) = with(|st| (st.init.url.to_string(), st.init.name.clone(), st.init.navigator.clone()));
    let module = with(|st| st.init.module);
    Ok(Value::list([Value::from(url), name.into(), nav.into(), module.into()]))
}

fn register(engine: &mut Engine) {
    let table: &[(&str, Native, usize)] = &[
        ("log", log, 2),
        ("now", now, 0),
        ("timeOrigin", time_origin, 0),
        ("setTimer", set_timer, 3),
        ("clearTimer", clear_timer, 1),
        ("postToParent", post_to_parent, 3),
        ("portSend", port_send, 4),
        ("fetchSync", fetch_sync, 11),
        ("newPortId", new_port_id, 0),
        ("importScript", import_script, 1),
        ("readFile", read_file, 3),
        ("randomBytes", crate::natives::random_bytes, 1),
        ("close", close, 0),
        ("uncaught", uncaught, 2),
        ("info", info, 0),
    ];
    engine.register("__oxide", &[table, crate::asks::NATIVES, crate::text::NATIVES].concat());
}
