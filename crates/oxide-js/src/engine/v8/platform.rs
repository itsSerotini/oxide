//! Tasks V8 wants run on an engine's own thread: finished WebAssembly compiles,
//! `FinalizationRegistry` callbacks, garbage collection steps.
//!
//! V8's background threads post them at any time. They queue here per isolate until the
//! engine's owner calls [`super::Engine::run_tasks`]; [`Queue::wake_with`]'s callback wakes
//! an owner that is waiting for messages.

use std::collections::{HashMap, VecDeque};
use std::ffi::c_void;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, Once};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

/// Threads V8 may use for background compiling and garbage collection, per process.
const BACKGROUND_THREADS: u32 = 4;

/// Starts V8, once per process. `OXIDE_V8_FLAGS` passes flags to it (`--jitless`…).
pub fn init() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        // `Intl`'s default locale is `navigator.language`'s.
        v8::icu::set_default_locale("en-US");
        // This pass also removes the interruption check of loops it finds short, and in V8
        // 15.8 it wrongly takes an endless loop around a short one for such (`for (;;) new
        // Array(1000)`): nothing could stop that script, neither the time limit nor closing
        // its worker. `limits_tests` has the case; try without the flag after an update.
        v8::V8::set_flags_from_string("--no-turboshaft-loop-unrolling");
        if let Ok(flags) = std::env::var("OXIDE_V8_FLAGS") {
            v8::V8::set_flags_from_string(&flags);
        }
        // "Unprotected": engines start on threads that don't descend from this one.
        v8::V8::initialize_platform(v8::new_custom_platform(BACKGROUND_THREADS, false, true, Tasks).make_shared());
        v8::V8::initialize();
    });
}

type Waker = Arc<dyn Fn() + Send + Sync>;

#[derive(Default)]
struct Inner {
    ready: VecDeque<v8::Task>,
    delayed: Vec<(Instant, v8::Task)>,
    waker: Option<Waker>,
    /// The thread the engine runs on; it sees its own tasks without being woken.
    owner: Option<ThreadId>,
    /// The isolate is going away: new tasks are dropped.
    closed: bool,
}

#[derive(Default)]
pub struct Queue(Mutex<Inner>);

/// By isolate address. An entry exists from the first task or [`queue`] to [`close`].
static QUEUES: LazyLock<Mutex<HashMap<usize, Arc<Queue>>>> = LazyLock::new(Mutex::default);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn queue(isolate: usize) -> Arc<Queue> {
    lock(&QUEUES).entry(isolate).or_default().clone()
}

/// Forgets a disposed isolate, before its address can be used again.
pub fn forget(isolate: usize) {
    lock(&QUEUES).remove(&isolate);
}

impl Queue {
    pub fn own(&self) {
        lock(&self.0).owner = Some(std::thread::current().id());
    }

    pub fn wake_with(&self, waker: Waker) {
        lock(&self.0).waker = Some(waker);
    }

    fn post(&self, task: v8::Task, delay: Duration) {
        let mut q = lock(&self.0);
        if q.closed {
            // Dropping a task can run V8 code: not under the lock.
            drop(q);
            drop(task);
            return;
        }
        if delay.is_zero() {
            q.ready.push_back(task);
        } else {
            // (V8 names its own delays, but no clock counts to all of them.)
            let now = Instant::now();
            q.delayed.push((now.checked_add(delay).unwrap_or(now + Duration::from_secs(86400)), task));
        }
        let waker = q.waker.clone().filter(|_| q.owner != Some(std::thread::current().id()));
        drop(q);
        if let Some(wake) = waker {
            wake();
        }
    }

    /// The tasks to run at `now`.
    pub fn take_due(&self, now: Instant) -> Vec<v8::Task> {
        let mut q = lock(&self.0);
        let mut due: Vec<_> = q.ready.drain(..).collect();
        due.extend(q.delayed.extract_if(.., |(at, _)| *at <= now).map(|(_, t)| t));
        due
    }

    pub fn next_due(&self) -> Option<Instant> {
        let q = lock(&self.0);
        if q.ready.is_empty() { q.delayed.iter().map(|(at, _)| *at).min() } else { Some(Instant::now()) }
    }

    /// Drops what's queued and everything posted from now on.
    pub fn close(&self) {
        let mut q = lock(&self.0);
        q.closed = true;
        let old = std::mem::take(&mut *q);
        q.closed = true;
        drop(q);
        drop(old);
    }
}

struct Tasks;

impl v8::PlatformImpl for Tasks {
    fn post_task(&self, isolate: *mut c_void, task: v8::Task) {
        queue(isolate as usize).post(task, Duration::ZERO);
    }

    fn post_non_nestable_task(&self, isolate: *mut c_void, task: v8::Task) {
        self.post_task(isolate, task);
    }

    fn post_delayed_task(&self, isolate: *mut c_void, task: v8::Task, delay_in_seconds: f64) {
        queue(isolate as usize).post(task, Duration::try_from_secs_f64(delay_in_seconds).unwrap_or_default());
    }

    fn post_non_nestable_delayed_task(&self, isolate: *mut c_void, task: v8::Task, delay_in_seconds: f64) {
        self.post_delayed_task(isolate, task, delay_in_seconds);
    }

    fn post_idle_task(&self, _: *mut c_void, task: v8::IdleTask) {
        // The platform is created without idle tasks.
        drop(task);
    }
}
