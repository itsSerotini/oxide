//! What stops a runaway script: a time budget per task, a heap limit, and being told to.
//!
//! V8 has no limits of its own that a script can't outrun, but any thread may ask it to
//! end the running script with an exception that `catch` doesn't see. After the time
//! budget the engine carries on with the next task. After running out of memory, or
//! [`Limits::stop`], it is [`Limits::stopped`] for good.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::Thread;
use std::time::{Duration, Instant};

/// The most memory one engine's heap may take. A page that needs more fails alone, well
/// before its renderer reaches the sandbox's limit. (Array buffers live outside the heap:
/// one that can't be allocated is a `RangeError`.)
pub const HEAP_LIMIT: usize = 2 << 30;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stopped {
    OutOfMemory,
    Asked,
}

pub struct Limits {
    isolate: OnceLock<v8::IsolateHandle>,
    /// Odd while a task runs script; each start and end adds one.
    task: AtomicU64,
    budget_ms: AtomicU64,
    /// Work that is bounded or isn't script (compiling, waiting for the network).
    exempt: AtomicU32,
    /// The budget thread is about to stop, or has stopped, the running task.
    firing: AtomicBool,
    /// Held while the budget thread decides, so a task can't end in the middle of it.
    decide: Mutex<()>,
    out_of_memory: AtomicBool,
    asked: AtomicBool,
    closed: AtomicBool,
    /// The budget thread sleeps until the next task.
    parked: AtomicBool,
    thread: OnceLock<Thread>,
}

impl Limits {
    pub fn new(budget: Duration) -> Arc<Self> {
        Arc::new(Self {
            isolate: OnceLock::new(),
            task: AtomicU64::new(0),
            budget_ms: AtomicU64::new(budget.as_millis() as u64),
            exempt: AtomicU32::new(0),
            firing: AtomicBool::new(false),
            decide: Mutex::new(()),
            out_of_memory: AtomicBool::new(false),
            asked: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            parked: AtomicBool::new(false),
            thread: OnceLock::new(),
        })
    }

    /// Puts `isolate` under these limits. They must outlive it.
    pub fn watch(self: &Arc<Self>, isolate: &mut v8::Isolate) {
        let _ = self.isolate.set(isolate.thread_safe_handle());
        isolate.add_near_heap_limit_callback(near_heap_limit, Arc::as_ptr(self) as *mut c_void);
        let limits = self.clone();
        match std::thread::Builder::new().name("oxide-js-budget".into()).stack_size(256 << 10).spawn(move || limits.run()) {
            Ok(t) => drop(self.thread.set(t.thread().clone())),
            Err(e) => tracing::warn!(error = %e, "no script time limit: couldn't start its thread"),
        }
    }

    pub fn set_budget(&self, budget: Duration) {
        self.budget_ms.store(budget.as_millis() as u64, SeqCst);
        self.wake();
    }

    fn wake(&self) {
        if let Some(t) = self.thread.get() {
            t.unpark();
        }
    }

    /// Why no more script may run, if so.
    pub fn stopped(&self) -> Option<Stopped> {
        if self.out_of_memory.load(SeqCst) { Some(Stopped::OutOfMemory) } else { self.asked.load(SeqCst).then_some(Stopped::Asked) }
    }

    /// Ends the running script, and every later one, from any thread.
    pub fn stop(&self) {
        self.asked.store(true, SeqCst);
        self.terminate();
    }

    fn terminate(&self) {
        if let Some(i) = self.isolate.get() {
            i.terminate_execution();
        }
    }

    pub fn close(&self) {
        self.closed.store(true, SeqCst);
        self.wake();
    }

    /// Script starts running.
    pub fn begin(&self) {
        self.task.fetch_add(1, SeqCst);
        if self.parked.swap(false, SeqCst) {
            self.wake();
        }
    }

    /// Script ended. Clears a termination meant for it, so the next task starts clean.
    pub fn end(&self, isolate: &v8::Isolate) {
        self.task.fetch_add(1, SeqCst);
        // Either the budget thread sees the new count and does nothing, or this sees it
        // firing and waits for it to finish.
        if self.firing.load(SeqCst) {
            let _done = self.decide.lock().unwrap_or_else(|e| e.into_inner());
            self.firing.store(false, SeqCst);
            if self.stopped().is_none() {
                isolate.cancel_terminate_execution();
            }
        }
    }

    /// Runs `f` without counting its time.
    pub fn exempt<R>(&self, f: impl FnOnce() -> R) -> R {
        self.exempt.fetch_add(1, SeqCst);
        let r = f();
        self.exempt.fetch_sub(1, SeqCst);
        r
    }

    /// The budget thread.
    fn run(&self) {
        let (mut task, mut used) = (0, Duration::ZERO);
        // `OXIDE_SLOW=<seconds>`: where a script is that has run for so long.
        let slow = std::env::var("OXIDE_SLOW").ok().and_then(|s| s.parse().ok()).map(Duration::from_secs_f32);
        let mut told = Duration::ZERO;
        while !self.closed.load(SeqCst) {
            let now = self.task.load(SeqCst);
            if now != task {
                (task, used, told) = (now, Duration::ZERO, Duration::ZERO);
            }
            if task % 2 == 0 {
                self.parked.store(true, SeqCst);
                if self.task.load(SeqCst) == task && !self.closed.load(SeqCst) {
                    std::thread::park();
                }
                continue;
            }
            let budget = Duration::from_millis(self.budget_ms.load(SeqCst));
            let tick = (budget / 20).clamp(Duration::from_millis(5), Duration::from_secs(1));
            let t = Instant::now();
            std::thread::park_timeout(tick);
            // The time the machine slept isn't the script's.
            if self.exempt.load(SeqCst) == 0 {
                used += t.elapsed().min(tick * 2);
            }
            if slow.is_some_and(|s| used >= told + s)
                && let Some(i) = self.isolate.get()
            {
                told = used;
                i.request_interrupt(tell_where, std::ptr::null_mut());
            }
            if used >= budget {
                let _deciding = self.decide.lock().unwrap_or_else(|e| e.into_inner());
                self.firing.store(true, SeqCst);
                if self.task.load(SeqCst) == task {
                    self.terminate();
                } else {
                    self.firing.store(false, SeqCst);
                }
                used = Duration::ZERO;
            }
        }
    }
}

/// Writes down where the running script is.
unsafe extern "C" fn tell_where(isolate: v8::UnsafeRawIsolatePtr, _: *mut c_void) {
    // SAFETY: V8 calls this on the isolate's own thread, between two steps of its script.
    let mut isolate = unsafe { v8::Isolate::from_raw_isolate_ptr(isolate) };
    v8::scope!(let scope, &mut isolate);
    // SAFETY: the two only differ in a marker for whether a context has been entered. One
    // has: a script is running.
    let scope = unsafe { &mut *std::ptr::from_mut(scope).cast::<v8::PinScope<'_, '_>>() };
    let Some(stack) = v8::StackTrace::current_stack_trace(scope, 12) else { return };
    let mut text = String::new();
    for frame in (0..stack.get_frame_count()).filter_map(|i| stack.get_frame(scope, i)) {
        let of = |s: Option<v8::Local<v8::String>>| s.map(|s| s.to_rust_string_lossy(scope)).unwrap_or_default();
        let (name, file) = (of(frame.get_function_name(scope)), of(frame.get_script_name_or_source_url(scope)));
        text += &format!("\n  {name} {file}:{}:{}", frame.get_line_number(), frame.get_column());
    }
    eprintln!("a script has been running for a while:{text}");
}

/// V8 calls this when garbage collection can't keep the heap under its limit; returning
/// the same limit would end the process. The script is stopped, with some headroom for
/// the unwinding. If it still allocates to twice the limit, V8 does end the process.
unsafe extern "C" fn near_heap_limit(data: *mut c_void, current: usize, initial: usize) -> usize {
    // SAFETY: `watch` passed its `Limits`, which the engine keeps until the isolate is gone.
    let limits = unsafe { &*data.cast::<Limits>() };
    limits.out_of_memory.store(true, SeqCst);
    limits.terminate();
    if current < initial.saturating_mul(2) { current + initial / 4 } else { current }
}
