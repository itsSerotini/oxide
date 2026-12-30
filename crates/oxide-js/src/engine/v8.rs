//! The engine interface on V8.
//!
//! Handles, scopes and callbacks stay in this file and its submodules. An [`Engine`]'s
//! isolate is entered only while the engine is used, so several may live on one thread.

mod display;
mod limits;
mod memory;
mod modules;
mod platform;
mod realms;

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use v8::{Global, Local, PinScope};

use super::{Error, Loader, MAX_ITEMS, Native, Options, Result, Value};
use limits::{HEAP_LIMIT, Limits, Stopped};
pub use memory::Memory;
pub(crate) use modules::{Import, Module};
pub(crate) use realms::Setup;
use realms::{InRealm, PAGE};

/// V8 keeps the exception a native lets through itself.
pub(crate) type Pending = ();
pub(crate) type Script = Global<v8::Script>;

/// Native stack kept free below V8's limit, for the natives a deep script calls.
const STACK_RESERVE: usize = 1 << 20;
/// Most native stack script may use. Browsers allow about 1 MB, but YouTube's attestation
/// interpreter recurses deeply, and page and worker threads have 16 MB.
const STACK_MAX: usize = 8 << 20;

pub(crate) struct Engine {
    isolate: ManuallyDrop<v8::OwnedIsolate>,
    /// The realm methods work on.
    current: u32,
    shared: Rc<Shared>,
    tasks: Arc<platform::Queue>,
}

/// What callbacks need; also in the isolate's slot.
struct Shared {
    limits: Arc<Limits>,
    loader: Option<Rc<dyn Loader>>,
    /// Promises rejected with no handler, for [`Engine::notify_rejections`].
    rejected: RefCell<Vec<Global<v8::Promise>>>,
    /// Compiled modules by identity hash, to find the one a callback means.
    modules: RefCell<HashMap<i32, Vec<Module>>>,
    /// The global objects in use: the page's, and its same-origin frames'.
    realms: RefCell<HashMap<u32, Global<v8::Context>>>,
    frames: RefCell<HashMap<realms::Key, realms::Frame>>,
    prepared: RefCell<Rc<realms::Prepared>>,
    /// Bytes outside the heap it was told of ([`Call::held_outside`]).
    outside: std::cell::Cell<i64>,
}

fn shared(scope: &PinScope) -> Rc<Shared> {
    scope.get_slot::<Rc<Shared>>().expect("set when the engine was made").clone()
}

/// Ends an engine's script from another thread (`Worker.terminate`).
#[derive(Clone)]
pub(crate) struct Stopper(Arc<Limits>);

impl Stopper {
    pub fn stop(&self) {
        self.0.stop();
    }
}

/// The isolate is the thread's current one while this lives.
struct Entered(*const v8::Isolate);

impl Entered {
    /// # Safety
    /// `isolate` must outlive the guard.
    unsafe fn new(isolate: &v8::Isolate) -> Self {
        // SAFETY: an engine never leaves its thread; `drop` undoes this.
        unsafe { isolate.enter() };
        Self(isolate)
    }
}

impl Drop for Entered {
    fn drop(&mut self) {
        // SAFETY: alive (see `new`), and entered there.
        unsafe { (*self.0).exit() };
    }
}

impl Engine {
    pub fn new(o: Options) -> Self {
        platform::init();
        let limits = Limits::new(o.budget);
        let mut params = v8::CreateParams::default().heap_limits(0, o.heap_limit.unwrap_or(HEAP_LIMIT)).allow_atomics_wait(false);
        if let Some(limit) = stack_limit() {
            // SAFETY: an address in this thread's stack; the engine never leaves the thread.
            params = unsafe { params.set_stack_limit(limit) };
        }
        let mut isolate = v8::Isolate::new(params);
        let address = isolate_address(&isolate);
        let tasks = platform::queue(address);
        tasks.own();
        limits.watch(&mut isolate);
        isolate.set_microtasks_policy(v8::MicrotasksPolicy::Explicit);
        isolate.set_promise_reject_callback(on_reject);
        isolate.set_host_import_module_dynamically_callback(modules::on_dynamic_import);
        isolate.set_host_initialize_import_meta_object_callback(modules::on_import_meta);
        let shared = Rc::new(Shared {
            limits,
            loader: o.loader,
            rejected: RefCell::default(),
            modules: RefCell::default(),
            realms: RefCell::default(),
            frames: RefCell::default(),
            prepared: RefCell::default(),
            outside: std::cell::Cell::default(),
        });
        isolate.set_slot(shared.clone());
        let context = {
            v8::scope!(let scope, &mut isolate);
            let context = v8::Context::new(scope, Default::default());
            let scope = &mut v8::ContextScope::new(scope, context);
            realms::hide_shared_memory(scope);
            Global::new(scope, context)
        };
        shared.realms.borrow_mut().insert(PAGE, context);
        // SAFETY: `Isolate::new` entered it. From here on it's entered per use.
        unsafe { isolate.exit() };
        Self { isolate: ManuallyDrop::new(isolate), current: PAGE, shared, tasks }
    }

    /// Runs `f` in a handle scope with the selected realm's context entered.
    fn enter<R>(&mut self, f: impl for<'s, 'i> FnOnce(&mut PinScope<'s, 'i>) -> R) -> R {
        // SAFETY: `self` outlives this call.
        let _entered = unsafe { Entered::new(&self.isolate) };
        v8::scope!(let scope, &mut **self.isolate);
        let context = self.shared.realms.borrow().get(&self.current).cloned().expect("the selected realm exists");
        let context = Local::new(scope, context);
        let scope = &mut v8::ContextScope::new(scope, context);
        f(scope)
    }

    /// Runs script: `f` answers `None` when it threw. The exception becomes text.
    fn attempt<R>(&mut self, f: impl for<'s, 'i> FnOnce(&mut PinScope<'s, 'i>) -> Option<R>) -> Result<R, String> {
        let limits = self.shared.limits.clone();
        if let Some(why) = limits.stopped() {
            return Err(stopped_text(why).into());
        }
        limits.begin();
        let out = self.enter(|scope| {
            v8::tc_scope!(let tc, scope);
            match f(tc) {
                Some(r) => Ok(r),
                None => Err(caught(tc)),
            }
        });
        limits.end(&self.isolate);
        out
    }

    pub fn set_budget(&mut self, budget: Duration) {
        self.shared.limits.set_budget(budget);
    }

    pub fn stopper(&self) -> Stopper {
        Stopper(self.shared.limits.clone())
    }

    /// The heap reached its limit. No more script runs.
    pub fn out_of_memory(&self) -> bool {
        self.shared.limits.stopped() == Some(Stopped::OutOfMemory)
    }

    /// `wake` is called, from any thread, when there are tasks for [`Engine::run_tasks`].
    pub fn wake_with(&mut self, wake: Arc<dyn Fn() + Send + Sync>) {
        self.tasks.wake_with(wake);
    }

    /// When [`Engine::run_tasks`] next has something to do.
    pub fn next_task(&self) -> Option<Instant> {
        self.tasks.next_due()
    }

    /// Runs the engine's own tasks that are due; returns whether there were any (their
    /// promise jobs still have to run).
    pub fn run_tasks(&mut self, now: Instant) -> bool {
        let due = self.tasks.take_due(now);
        if due.is_empty() {
            return false;
        }
        let _ = self.attempt(|_| {
            due.into_iter().for_each(v8::Task::run);
            Some(())
        });
        true
    }

    /// Makes a global object of natives called `object`.
    pub fn register(&mut self, object: &str, natives: &[(&str, Native, usize)]) {
        self.enter(|scope| {
            let obj = register(scope, natives);
            let global = scope.get_current_context().global(scope);
            let name = string(scope, object);
            global.set(scope, name.into(), obj.into());
        });
    }

    /// Compiles a classic script. Functions inside it are compiled when first called.
    pub fn compile(&mut self, src: &str, name: &str) -> Result<Script, String> {
        let limits = self.shared.limits.clone();
        limits.exempt(|| {
            self.attempt(|scope| {
                let script = compile(scope, src, name)?;
                Some(Global::new(scope, script))
            })
        })
    }

    pub fn run(&mut self, script: &Script) -> Result<(), String> {
        self.attempt(|scope| Local::new(scope, script).run(scope).map(|_| ()))
    }

    /// Runs a script of the page. If it throws, `handler(error, file, line, column)` hears
    /// of it first; when that returns true, the error has been dealt with.
    pub fn run_reporting(&mut self, script: &Script, handler: &str) -> Result<(), String> {
        self.attempt(|scope| {
            v8::tc_scope!(let tc, scope);
            if Local::new(tc, script).run(tc).is_some() {
                return Some(());
            }
            if tc.has_terminated() || tc.is_execution_terminating() {
                return None;
            }
            let (e, at) = (tc.exception(), tc.message());
            if let (Some(e), Some(at), Some(f)) = (e, at, global_function(tc, handler)) {
                let file = at.get_script_resource_name(tc).unwrap_or_else(|| v8::undefined(tc).into());
                let line = v8::Number::new(tc, at.get_line_number(tc).unwrap_or(0) as f64);
                let column = v8::Number::new(tc, at.get_start_column() as f64 + 1.0);
                let this = v8::undefined(tc).into();
                v8::tc_scope!(let inner, &mut *tc);
                if f.call(inner, this, &[e, file, line.into(), column.into()]).is_some_and(|r| r.is_true()) {
                    return Some(());
                }
            }
            tc.rethrow();
            None
        })
    }

    /// Runs `src` and returns its value as `String()` gives it.
    pub fn eval_to_string(&mut self, src: &str) -> Result<String, String> {
        self.attempt(|scope| {
            let v = compile(scope, src, "")?.run(scope)?;
            Some(v.to_string(scope)?.to_rust_string_lossy(scope))
        })
    }

    /// Runs `src` and returns its value as a console shows it.
    pub fn eval_to_display(&mut self, src: &str) -> Result<String, String> {
        self.attempt(|scope| {
            let v = compile(scope, src, "")?.run(scope)?;
            Some(display::display(scope, v))
        })
    }

    /// Calls the global function `name`; `undefined` if there is none. An object it
    /// returns comes back as `true`.
    pub fn call(&mut self, name: &str, args: &[Value]) -> Result<Value, String> {
        self.attempt(|scope| {
            let Some(f) = global_function(scope, name) else { return Some(Value::Undefined) };
            let args: Vec<_> = args.iter().map(|v| to_js(scope, v)).collect();
            let this = v8::undefined(scope).into();
            let out = f.call(scope, this, &args)?;
            Some(from_js(scope, out))
        })
    }

    /// Runs promise jobs until there are none.
    pub fn run_jobs(&mut self) -> Result<(), String> {
        self.attempt(|scope| {
            scope.perform_microtask_checkpoint();
            // Jobs report their own errors as rejections: only a stop ends the checkpoint.
            (!scope.is_execution_terminating()).then_some(())
        })
    }

    /// Calls `handler(promise, reason)` for each promise rejected without a handler
    /// since the last call, and returns the errors those calls threw. `None`: no promise was.
    pub fn notify_rejections(&mut self, handler: &str) -> Option<Vec<String>> {
        let rejected = std::mem::take(&mut *self.shared.rejected.borrow_mut());
        if rejected.is_empty() {
            return None;
        }
        let mut errors = Vec::new();
        for p in rejected {
            let r = self.attempt(|scope| {
                let p = Local::new(scope, &p);
                let args = [p.into(), p.result(scope)];
                // The window it belongs to hears of it.
                let context = p.get_creation_context(scope).unwrap_or_else(|| scope.get_current_context());
                let scope = &mut v8::ContextScope::new(scope, context);
                let this = v8::undefined(scope).into();
                match global_function(scope, handler) {
                    Some(f) => f.call(scope, this, &args).map(|_| ()),
                    None => Some(()),
                }
            });
            errors.extend(r.err());
        }
        Some(errors)
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.shared.limits.close();
        self.tasks.close();
        self.shared.rejected.borrow_mut().clear();
        self.shared.modules.borrow_mut().clear();
        self.shared.frames.borrow_mut().clear();
        self.shared.realms.borrow_mut().clear();
        self.shared.prepared.take();
        let address = isolate_address(&self.isolate);
        // SAFETY: the fields aren't used again. An `OwnedIsolate` has to be the current
        // one when it's dropped, which also exits it. `limits`, which its callback uses,
        // is dropped after this.
        unsafe {
            self.isolate.enter();
            ManuallyDrop::drop(&mut self.isolate);
        }
        platform::forget(address);
    }
}

fn isolate_address(isolate: &v8::Isolate) -> usize {
    // SAFETY: only the address is used.
    let raw = unsafe { isolate.as_raw_isolate_ptr() };
    // SAFETY: `UnsafeRawIsolatePtr` is a transparent pointer to the C++ isolate, which is
    // what the platform's callbacks identify it by.
    unsafe { std::mem::transmute::<v8::UnsafeRawIsolatePtr, usize>(raw) }
}

/// Where script must stop using this thread's stack.
#[cfg(windows)]
fn stack_limit() -> Option<*mut u32> {
    use windows_sys::Win32::System::Threading::GetCurrentThreadStackLimits;
    let (mut low, mut high) = (0usize, 0usize);
    // SAFETY: writes the two bounds.
    unsafe { GetCurrentThreadStackLimits(&mut low, &mut high) };
    let here = &raw const low as usize;
    let room = here.checked_sub(low)?;
    let limit = (low + STACK_RESERVE.min(room / 2)).max(here.saturating_sub(STACK_MAX));
    Some((limit & !7) as *mut u32)
}

/// Elsewhere V8's default (about 1 MB from here) applies.
#[cfg(not(windows))]
fn stack_limit() -> Option<*mut u32> {
    None
}

fn stopped_text(why: Stopped) -> &'static str {
    match why {
        Stopped::OutOfMemory => "RangeError: the page ran out of memory",
        Stopped::Asked => "the script was stopped",
    }
}

/// The exception `tc` caught, as text; its stack goes to the debug log.
fn caught<'s>(tc: &mut v8::PinnedRef<'s, v8::TryCatch<'_, '_, v8::HandleScope<'_>>>) -> String {
    if tc.has_terminated() || tc.is_execution_terminating() {
        return match shared(tc).limits.stopped() {
            Some(why) => stopped_text(why).into(),
            None => "Error: the script ran for too long and was stopped".into(),
        };
    }
    let Some(e) = tc.exception() else { return "Error: unknown exception".into() };
    if tracing::enabled!(tracing::Level::DEBUG)
        && let Some(stack) = tc.stack_trace()
    {
        tracing::debug!(stack = %stack.to_rust_string_lossy(tc), "uncaught exception");
    }
    error_text(tc, e)
}

/// An exception as `String()` gives it ("TypeError: …").
fn error_text<'s>(scope: &mut PinScope<'s, '_>, e: Local<'s, v8::Value>) -> String {
    v8::tc_scope!(let tc, scope);
    match e.to_string(tc) {
        Some(s) => s.to_rust_string_lossy(tc),
        None => v8::Exception::create_message(tc, e).get(tc).to_rust_string_lossy(tc),
    }
}

fn string<'s>(scope: &PinScope<'s, '_>, s: &str) -> Local<'s, v8::String> {
    // Only a string over V8's limit (about 512 MB) fails.
    v8::String::new(scope, s).unwrap_or_else(|| v8::String::empty(scope))
}

fn register<'s>(scope: &mut PinScope<'s, '_>, natives: &[(&str, Native, usize)]) -> Local<'s, v8::Object> {
    let obj = v8::Object::new(scope);
    for &(name, f, len) in natives {
        let data = v8::External::new(scope, f as *mut c_void);
        let f = v8::Function::builder(native).data(data.into()).length(len as i32);
        let f = f.constructor_behavior(v8::ConstructorBehavior::Throw).build(scope).expect("a new function");
        let name = string(scope, name);
        f.set_name(name);
        obj.set(scope, name.into(), f.into());
    }
    let all = v8::Function::new(scope, all_collection).expect("a new function");
    let name = string(scope, "allCollection");
    obj.set(scope, name.into(), all.into());
    obj
}

fn global_function<'s>(scope: &mut PinScope<'s, '_>, name: &str) -> Option<Local<'s, v8::Function>> {
    let name = string(scope, name);
    let f = scope.get_current_context().global(scope).get(scope, name.into())?;
    Local::<v8::Function>::try_from(f).ok()
}

fn origin<'s>(scope: &PinScope<'s, '_>, name: &str, module: bool) -> v8::ScriptOrigin<'s> {
    v8::ScriptOrigin::new(scope, string(scope, name).into(), 0, 0, false, -1, None, false, false, module, None)
}

fn compile<'s>(scope: &mut PinScope<'s, '_>, src: &str, name: &str) -> Option<Local<'s, v8::Script>> {
    let code = v8::String::new(scope, src)?;
    let origin = origin(scope, name, false);
    v8::Script::compile(scope, code, Some(&origin))
}

fn to_js<'s>(scope: &mut PinScope<'s, '_>, v: &Value) -> Local<'s, v8::Value> {
    match v {
        Value::Undefined => v8::undefined(scope).into(),
        Value::Null => v8::null(scope).into(),
        Value::Bool(b) => v8::Boolean::new(scope, *b).into(),
        Value::Num(n) => v8::Number::new(scope, *n).into(),
        Value::Str(s) => string(scope, s).into(),
        Value::Bytes(b) => {
            let store = v8::ArrayBuffer::new_backing_store_from_vec(b.clone()).make_shared();
            let buffer = v8::ArrayBuffer::with_backing_store(scope, &store);
            v8::Uint8Array::new(scope, buffer, 0, b.len()).map_or_else(|| v8::null(scope).into(), Into::into)
        }
        Value::Memory(m) => m.buffer(scope).into(),
        Value::List(l) => {
            let items: Vec<_> = l.iter().map(|v| to_js(scope, v)).collect();
            v8::Array::new_with_elements(scope, &items).into()
        }
    }
}

fn from_js<'s>(scope: &mut PinScope<'s, '_>, v: Local<'s, v8::Value>) -> Value {
    if v.is_undefined() {
        Value::Undefined
    } else if v.is_null() {
        Value::Null
    } else if v.is_string() {
        Value::Str(v.to_rust_string_lossy(scope))
    } else if v.is_number() {
        Value::Num(v.number_value(scope).unwrap_or(f64::NAN))
    } else {
        Value::Bool(v.boolean_value(scope))
    }
}

/// Every native function: `data` holds the Rust one.
fn native<'s>(scope: &mut PinScope<'s, '_>, args: v8::FunctionCallbackArguments<'s>, mut rv: v8::ReturnValue) {
    let f = Local::<v8::External>::try_from(args.data()).expect("set by register").value();
    let _realm = InRealm::of(scope.get_current_context());
    // SAFETY: `register` stored a `Native` there.
    let f = unsafe { std::mem::transmute::<*mut c_void, Native>(f) };
    let thrown = match f(&mut Call { scope, args: &args }) {
        Ok(Value::Undefined) => return,
        Ok(Value::Null) => return rv.set_null(),
        Ok(Value::Bool(b)) => return rv.set_bool(b),
        Ok(Value::Num(n)) => return rv.set_double(n),
        Ok(v) => return rv.set(to_js(scope, &v)),
        Err(Error::Pending(())) => return,
        Err(Error::Plain(m)) => {
            let m = string(scope, &m);
            v8::Exception::error(scope, m)
        }
        Err(Error::Type(m)) => {
            let m = string(scope, &m);
            v8::Exception::type_error(scope, m)
        }
        Err(Error::Range(m)) => {
            let m = string(scope, &m);
            v8::Exception::range_error(scope, m)
        }
    };
    scope.throw_exception(thrown);
}

unsafe extern "C" {
    /// `v8::ObjectTemplate::MarkAsUndetectable()`, which the `v8` crate doesn't wrap. It
    /// takes only `this`, so its C++ symbol can be called directly.
    #[cfg_attr(windows, link_name = "?MarkAsUndetectable@ObjectTemplate@v8@@QEAAXXZ")]
    #[cfg_attr(not(windows), link_name = "_ZN2v814ObjectTemplate18MarkAsUndetectableEv")]
    fn mark_as_undetectable(this: *const v8::ObjectTemplate);
}

/// `allCollection(proto)`: an object with `[[IsHTMLDDA]]` (Annex B) for `document.all`:
/// `typeof` gives "undefined", it's falsy and `== null`, yet it isn't `=== undefined`.
fn all_collection<'s>(scope: &mut PinScope<'s, '_>, args: v8::FunctionCallbackArguments<'s>, mut rv: v8::ReturnValue) {
    let t = v8::ObjectTemplate::new(scope);
    // SAFETY: `t` is a live template and the method takes nothing else.
    unsafe { mark_as_undetectable(&*t) };
    // V8 only allows undetectable objects that can be called; `document.all()` is null.
    t.set_call_as_function_handler(|_: &mut PinScope, _: v8::FunctionCallbackArguments, mut rv: v8::ReturnValue| rv.set_null(), None);
    let Some(all) = t.new_instance(scope) else { return };
    if args.get(0).is_object() {
        all.set_prototype(scope, args.get(0));
    }
    rv.set(all.into());
}

unsafe extern "C" fn on_reject(msg: v8::PromiseRejectMessage) {
    v8::callback_scope!(unsafe scope, &msg);
    let shared = shared(scope);
    let promise = Global::new(scope, msg.get_promise());
    let mut list = shared.rejected.borrow_mut();
    match msg.get_event() {
        v8::PromiseRejectEvent::PromiseRejectWithNoHandler => list.push(promise),
        v8::PromiseRejectEvent::PromiseHandlerAddedAfterReject => list.retain(|p| *p != promise),
        _ => {}
    }
}

/// The engine as seen from inside a callback.
pub(crate) struct Cx<'a, 's, 'i> {
    scope: &'a mut PinScope<'s, 'i>,
}

impl Cx<'_, '_, '_> {
    /// The string properties of the object at `key` in a JSON text, in order.
    pub fn json_strings(&mut self, json: &str, key: &str) -> Vec<(String, String)> {
        v8::tc_scope!(let tc, &mut *self.scope);
        let read = || -> Option<Vec<(String, String)>> {
            let (json, key) = (string(tc, json), string(tc, key));
            let map = v8::json::parse(tc, json)?.to_object(tc)?.get(tc, key.into())?;
            let map = Local::<v8::Object>::try_from(map).ok()?;
            let names = map.get_own_property_names(tc, Default::default())?;
            let mut out = Vec::new();
            for i in 0..names.length() {
                let name = names.get_index(tc, i)?;
                let value = map.get(tc, name)?;
                if value.is_string() {
                    out.push((name.to_rust_string_lossy(tc), value.to_rust_string_lossy(tc)));
                }
            }
            Some(out)
        };
        read().unwrap_or_default()
    }

    /// Runs `f`, which waits for something outside the page: it isn't the script's time.
    pub fn blocking<R>(&mut self, f: impl FnOnce() -> R) -> R {
        shared(self.scope).limits.exempt(f)
    }
}

/// A native function's arguments.
pub(crate) struct Call<'a, 's, 'i> {
    scope: &'a mut PinScope<'s, 'i>,
    args: &'a v8::FunctionCallbackArguments<'s>,
}

impl<'s> Call<'_, 's, '_> {
    /// So many more bytes outside the heap (or fewer) hang on objects in it, so that garbage
    /// with much behind it is collected in time.
    /// (Never below nothing: V8 ends the process then, and what is let go may have been
    /// another engine's on this thread.)
    pub fn held_outside(&mut self, more: i64) {
        let outside = &shared(self.scope).outside;
        let more = more.max(-outside.get());
        outside.set(outside.get() + more);
        self.scope.adjust_amount_of_external_allocated_memory(more);
    }

    /// Whether argument `i` is missing, `undefined` or `null`.
    pub fn is_nullish(&self, i: usize) -> bool {
        self.args.get(i as i32).is_null_or_undefined()
    }

    /// Argument `i` as a string (`ToString`), unless it's missing, `undefined` or `null`.
    pub fn opt_str(&mut self, i: usize) -> Result<Option<String>> {
        let v = self.args.get(i as i32);
        if v.is_null_or_undefined() {
            return Ok(None);
        }
        let s = v.to_string(self.scope).ok_or(Error::Pending(()))?;
        Ok(Some(s.to_rust_string_lossy(self.scope)))
    }

    /// Argument `i` if it is a number (no conversion).
    pub fn num(&self, i: usize) -> Option<f64> {
        Local::<v8::Number>::try_from(self.args.get(i as i32)).ok().map(|n| n.value())
    }

    /// Argument `i` converted to a number, or `None` if it wasn't passed.
    pub fn number(&mut self, i: usize) -> Result<Option<f64>> {
        if i as i32 >= self.args.length() {
            return Ok(None);
        }
        self.args.get(i as i32).number_value(self.scope).map(Some).ok_or(Error::Pending(()))
    }

    /// Whether argument `i` is a function from one of the scripts named in `names`.
    pub fn is_function_of(&mut self, i: usize, names: &[&str]) -> bool {
        let Ok(f) = Local::<v8::Function>::try_from(self.args.get(i as i32)) else { return false };
        let Some(name) = f.get_script_origin(self.scope).resource_name() else { return false };
        name.is_string() && names.contains(&name.to_rust_string_lossy(self.scope).as_str())
    }

    pub fn truthy(&self, i: usize) -> bool {
        self.args.get(i as i32).boolean_value(self.scope)
    }

    /// A copy of a `Uint8Array` argument; `None` if it isn't an object.
    pub fn bytes(&mut self, i: usize) -> Result<Option<Vec<u8>>> {
        let v = self.args.get(i as i32);
        if !v.is_object() {
            return Ok(None);
        }
        let a = Local::<v8::Uint8Array>::try_from(v).map_err(|_| Error::Type("not a Uint8Array".into()))?;
        Ok(Some(contents(a.into())))
    }

    /// An array (or `Float64Array`) of numbers; empty if it isn't an object.
    pub fn nums(&mut self, i: usize) -> Result<Vec<f64>> {
        if let Ok(a) = Local::<v8::Float64Array>::try_from(self.args.get(i as i32)) {
            return Ok(contents(a.into()).as_chunks().0.iter().map(|b| f64::from_ne_bytes(*b)).collect());
        }
        self.items(i, |v, scope| v.number_value(scope))
    }

    /// An array of `Uint8Array`s, as [`Call::bytes`].
    pub fn all_bytes(&mut self, i: usize) -> Result<Vec<Vec<u8>>> {
        self.items(i, |v, _| Local::<v8::Uint8Array>::try_from(v).ok().map(|a| contents(a.into())))
    }

    /// Takes the memory of an array of `ArrayBuffer`s: they are empty afterwards.
    pub fn memories(&mut self, i: usize) -> Result<Vec<Memory>> {
        self.items(i, |v, _| Local::<v8::ArrayBuffer>::try_from(v).ok().map(Memory::take))
    }

    /// An array of strings; empty if it isn't an object.
    pub fn strs(&mut self, i: usize) -> Result<Vec<String>> {
        self.items(i, |v, scope| Some(v.to_string(scope)?.to_rust_string_lossy(scope)))
    }

    fn items<T>(&mut self, i: usize, f: impl Fn(Local<'s, v8::Value>, &PinScope<'s, '_>) -> Option<T>) -> Result<Vec<T>> {
        let v = self.args.get(i as i32);
        if !v.is_object() {
            return Ok(Vec::new());
        }
        let a = Local::<v8::Array>::try_from(v).map_err(|_| Error::Type("not an array".into()))?;
        (0..a.length().min(MAX_ITEMS))
            .map(|i| f(a.get_index(self.scope, i).ok_or(())?, self.scope).ok_or(()))
            .collect::<Result<_, ()>>()
            .map_err(Error::Pending)
    }

    /// Runs a classic script in the global scope, now.
    pub fn run_script(&mut self, src: &str, name: &str) -> Result<()> {
        let limits = shared(self.scope).limits.clone();
        let script = limits.exempt(|| compile(self.scope, src, name)).ok_or(Error::Pending(()))?;
        script.run(self.scope).map(|_| ()).ok_or(Error::Pending(()))
    }

    /// See [`Cx::blocking`].
    pub fn blocking<R>(&mut self, f: impl FnOnce() -> R) -> R {
        Cx { scope: self.scope }.blocking(f)
    }
}

fn contents(view: Local<v8::ArrayBufferView>) -> Vec<u8> {
    let mut out = vec![0; view.byte_length()];
    let n = view.copy_contents(&mut out);
    out.truncate(n);
    out
}
