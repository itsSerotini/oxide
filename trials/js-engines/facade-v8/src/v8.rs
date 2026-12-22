//! The V8 half of the facade.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Once, OnceLock};
use std::time::{Duration, Instant};

use smallvec::SmallVec;
use v8::{Global, Local, PinScope};

use crate::api::{ErrorKind, Module as ApiModule};
use crate::builtins::promise::{OperationType, PromiseState};
use crate::native_function::NativeFunctionPointer;
use crate::{Context, JsError, JsNativeError, JsObject, JsResult, JsString, JsValue, PropertyKey};

pub type Handle = Global<v8::Object>;

/// V8's stack limit, for Oxide's 16 MB page and worker threads.
pub const STACK_BYTES: usize = 8 << 20;

struct Engine {
    isolate: v8::OwnedIsolate,
    context: Global<v8::Context>,
    watchdog: Arc<Watchdog>,
    depth: Cell<u32>,
    /// Compiled modules by identity hash (for the resolve and import.meta callbacks).
    modules: RefCell<HashMap<i32, Vec<ApiModule>>>,
}

thread_local! {
    static ENGINE: Cell<*mut Engine> = const { Cell::new(std::ptr::null_mut()) };
}

fn engine() -> &'static mut Engine {
    let p = ENGINE.get();
    assert!(!p.is_null(), "no engine on this thread");
    // SAFETY: set by `start`, cleared by `shutdown`; one thread only. V8's isolate is
    // used re-entrantly by design (native callbacks), which Rust's `&mut` can't express.
    unsafe { &mut *p }
}

// ------------------------------------------------------------- start, stop, time budget

static PLATFORM: OnceLock<v8::SharedRef<v8::Platform>> = OnceLock::new();

pub fn init_platform() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        v8::V8::set_flags_from_string(&format!("--stack-size={}", STACK_BYTES / 1024));
        if let Ok(f) = std::env::var("OXIDE_V8_FLAGS") {
            v8::V8::set_flags_from_string(&f);
        }
        let platform = v8::new_default_platform(0, false).make_shared();
        let _ = PLATFORM.set(platform.clone());
        v8::V8::initialize_platform(platform);
        v8::V8::initialize();
    });
}

/// Stops scripts that run longer than their budget (V8 has no iteration limit).
struct Watchdog {
    budget_ms: AtomicU64,
    /// When the running outermost script entered, in ms since `epoch` + 1; 0 when idle.
    since: AtomicU64,
    closed: AtomicBool,
    epoch: Instant,
}

pub fn start() {
    init_platform();
    assert!(ENGINE.get().is_null(), "one engine per thread");
    let mut isolate = v8::Isolate::new(v8::CreateParams::default());
    isolate.set_microtasks_policy(v8::MicrotasksPolicy::Explicit);
    isolate.set_promise_reject_callback(on_reject);
    isolate.set_host_import_module_dynamically_callback(on_dynamic_import);
    isolate.set_host_initialize_import_meta_object_callback(on_import_meta);
    isolate.add_gc_prologue_callback(gc_start, std::ptr::null_mut(), v8::GCType::kGCTypeAll);
    isolate.add_gc_epilogue_callback(gc_end, std::ptr::null_mut(), v8::GCType::kGCTypeAll);
    let context = {
        v8::scope!(let scope, &mut isolate);
        let c = v8::Context::new(scope, Default::default());
        Global::new(scope, c)
    };
    let watchdog = Arc::new(Watchdog {
        budget_ms: AtomicU64::new(u64::MAX),
        since: AtomicU64::new(0),
        closed: AtomicBool::new(false),
        epoch: Instant::now(),
    });
    ENGINE.set(Box::into_raw(Box::new(Engine { isolate, context, watchdog, depth: Cell::new(0), modules: RefCell::default() })));
}

pub fn shutdown() {
    let p = ENGINE.replace(std::ptr::null_mut());
    if !p.is_null() {
        // SAFETY: made by `Box::into_raw` in `start`.
        let e = unsafe { Box::from_raw(p) };
        e.watchdog.closed.store(true, Relaxed);
        drop(e);
    }
}

pub fn set_time_budget(ms: u64) {
    let e = engine();
    if e.watchdog.budget_ms.swap(ms, Relaxed) != u64::MAX {
        return;
    }
    let (w, h) = (e.watchdog.clone(), e.isolate.thread_safe_handle());
    std::thread::spawn(move || {
        while !w.closed.load(Relaxed) {
            std::thread::sleep(Duration::from_millis(50));
            let since = w.since.load(Relaxed);
            if since != 0 && (w.epoch.elapsed().as_millis() as u64 + 1).saturating_sub(since) > w.budget_ms.load(Relaxed) {
                h.terminate_execution();
            }
        }
    });
}

/// Marks the outermost entry into script, for the watchdog.
struct Entered;
impl Entered {
    fn new() -> Self {
        let e = engine();
        if e.depth.replace(e.depth.get() + 1) == 0 {
            e.watchdog.since.store(e.watchdog.epoch.elapsed().as_millis() as u64 + 1, Relaxed);
        }
        Self
    }
}
impl Drop for Entered {
    fn drop(&mut self) {
        let e = engine();
        e.depth.set(e.depth.get() - 1);
        if e.depth.get() == 0 {
            e.watchdog.since.store(0, Relaxed);
            if e.isolate.is_execution_terminating() {
                e.isolate.cancel_terminate_execution();
            }
        }
    }
}

// ---------------------------------------------------------------------------- GC timing

thread_local! {
    static GC_T: Cell<Option<Instant>> = const { Cell::new(None) };
    static GC: Cell<(u32, f64, f64)> = const { Cell::new((0, 0.0, 0.0)) };
}
unsafe extern "C" fn gc_start(_: v8::UnsafeRawIsolatePtr, _: v8::GCType, _: v8::GCCallbackFlags, _: *mut std::ffi::c_void) {
    GC_T.set(Some(Instant::now()));
}
unsafe extern "C" fn gc_end(_: v8::UnsafeRawIsolatePtr, _: v8::GCType, _: v8::GCCallbackFlags, _: *mut std::ffi::c_void) {
    if let Some(t) = GC_T.take() {
        let ms = t.elapsed().as_secs_f64() * 1000.0;
        let (n, total, max) = GC.get();
        GC.set((n + 1, total + ms, max.max(ms)));
    }
}
/// (pauses, total ms, longest ms) on this thread.
pub fn gc_pauses() -> (u32, f64, f64) {
    GC.get()
}
pub fn full_gc() {
    engine().isolate.low_memory_notification();
}
pub fn heap_bytes() -> usize {
    let h = engine().isolate.get_heap_statistics();
    h.used_heap_size() + h.external_memory()
}

// ------------------------------------------------------------------------------- scopes

/// Runs `f` in a new handle scope with the context entered.
fn enter<R>(f: impl for<'s, 'i> FnOnce(&mut PinScope<'s, 'i>) -> R) -> R {
    let e = engine();
    v8::scope!(let scope, &mut e.isolate);
    let context = Local::new(scope, &e.context);
    let scope = &mut v8::ContextScope::new(scope, context);
    f(scope)
}

/// Runs script-calling code, turning an exception into `Err`.
fn attempt<R>(f: impl for<'s, 'i> FnOnce(&mut PinScope<'s, 'i>) -> Option<R>) -> JsResult<R> {
    let _in = Entered::new();
    enter(|scope| {
        v8::tc_scope!(let tc, scope);
        if let Some(r) = f(tc) {
            return Ok(r);
        }
        if tc.has_terminated() {
            return Err(JsError::Stopped);
        }
        let Some(ex) = tc.exception() else { return Err(JsNativeError::error().with_message("no exception").into()) };
        let mut text = ex.to_rust_string_lossy(tc);
        if std::env::var_os("OXIDE_JS_STACK").is_some()
            && let Some(s) = tc.stack_trace()
        {
            text = s.to_rust_string_lossy(tc);
        }
        Err(JsError::Thrown(from_v8(tc, ex), text))
    })
}

fn str8<'s>(scope: &PinScope<'s, '_>, s: &str) -> Local<'s, v8::String> {
    v8::String::new(scope, s).unwrap_or_else(|| v8::String::empty(scope))
}

fn from_v8<'s>(scope: &PinScope<'s, '_>, v: Local<'s, v8::Value>) -> JsValue {
    if v.is_string() {
        JsValue::Str(JsString::from(v.to_rust_string_lossy(scope)))
    } else if v.is_number() {
        JsValue::Num(v.number_value(scope).unwrap_or(f64::NAN))
    } else if v.is_undefined() {
        JsValue::Undefined
    } else if v.is_null() {
        JsValue::Null
    } else if v.is_boolean() {
        JsValue::Bool(v.is_true())
    } else if let Ok(o) = Local::<v8::Object>::try_from(v) {
        JsValue::Obj(JsObject::new(Global::new(scope, o)))
    } else {
        // Symbols and BigInts never cross in Oxide.
        JsValue::Str(JsString::from(v.to_detail_string(scope).map(|s| s.to_rust_string_lossy(scope)).unwrap_or_default()))
    }
}

fn to_v8<'s>(scope: &PinScope<'s, '_>, v: &JsValue) -> Local<'s, v8::Value> {
    match v {
        JsValue::Undefined => v8::undefined(scope).into(),
        JsValue::Null => v8::null(scope).into(),
        JsValue::Bool(b) => v8::Boolean::new(scope, *b).into(),
        JsValue::Num(n) => v8::Number::new(scope, *n).into(),
        JsValue::Str(s) => str8(scope, &s.0).into(),
        JsValue::Obj(o) => Local::new(scope, &o.h).into(),
    }
}

fn key<'s>(scope: &PinScope<'s, '_>, k: &PropertyKey) -> Local<'s, v8::Value> {
    match k {
        PropertyKey::Str(s) => str8(scope, &s.0).into(),
        PropertyKey::Index(i) => v8::Integer::new_from_unsigned(scope, *i).into(),
    }
}

fn exception<'s>(scope: &PinScope<'s, '_>, e: &JsError) -> Local<'s, v8::Value> {
    match e {
        JsError::Thrown(v, _) => to_v8(scope, v),
        JsError::Native(n) => {
            let m = str8(scope, &n.message);
            match n.kind {
                ErrorKind::Error => v8::Exception::error(scope, m),
                ErrorKind::Type => v8::Exception::type_error(scope, m),
                ErrorKind::Range => v8::Exception::range_error(scope, m),
            }
        }
        JsError::Stopped => {
            let m = str8(scope, "script stopped");
            v8::Exception::error(scope, m)
        }
    }
}

// ------------------------------------------------------------------------------- values

pub fn to_string(v: &JsValue) -> JsResult<String> {
    attempt(|s| to_v8(s, v).to_string(s).map(|t| t.to_rust_string_lossy(s)))
}
pub fn to_number(v: &JsValue) -> JsResult<f64> {
    attempt(|s| to_v8(s, v).number_value(s))
}
pub fn is_callable(h: &Handle) -> bool {
    enter(|s| Local::new(s, h).is_callable())
}
pub fn is_array(h: &Handle) -> bool {
    enter(|s| Local::new(s, h).is_array())
}
pub fn same(a: &Handle, b: &Handle) -> bool {
    a == b
}
pub fn global() -> Handle {
    enter(|s| {
        let g = s.get_current_context().global(s);
        Global::new(s, g)
    })
}
pub fn object() -> Handle {
    enter(|s| {
        let o = v8::Object::new(s);
        Global::new(s, o)
    })
}
pub fn array(items: &[JsValue]) -> Handle {
    enter(|s| {
        let v: SmallVec<[Local<v8::Value>; 16]> = items.iter().map(|i| to_v8(s, i)).collect();
        let a: Local<v8::Object> = v8::Array::new_with_elements(s, &v).into();
        Global::new(s, a)
    })
}
pub fn bytes(b: &[u8]) -> Handle {
    enter(|s| {
        let store = v8::ArrayBuffer::new_backing_store_from_vec(b.to_vec()).make_shared();
        let buf = v8::ArrayBuffer::with_backing_store(s, &store);
        let a: Local<v8::Object> = v8::Uint8Array::new(s, buf, 0, b.len()).expect("Uint8Array").into();
        Global::new(s, a)
    })
}
pub enum Typed {
    U8,
    F64,
}
pub fn typed_kind(h: &Handle) -> Option<Typed> {
    enter(|s| {
        let o = Local::new(s, h);
        if o.is_uint8_array() {
            Some(Typed::U8)
        } else if o.is_float64_array() {
            Some(Typed::F64)
        } else {
            None
        }
    })
}
pub fn view_bytes(h: &Handle) -> Vec<u8> {
    enter(|s| {
        let o: Local<v8::Value> = Local::new(s, h).into();
        let Ok(v) = Local::<v8::ArrayBufferView>::try_from(o) else { return Vec::new() };
        let mut out = vec![0; v.byte_length()];
        v.copy_contents(&mut out);
        out
    })
}
pub fn get(h: &Handle, k: &PropertyKey) -> JsResult<JsValue> {
    attempt(|s| {
        let k = key(s, k);
        let v = Local::new(s, h).get(s, k)?;
        Some(from_v8(s, v))
    })
}
pub fn set(h: &Handle, k: &PropertyKey, v: &JsValue) -> JsResult<()> {
    attempt(|s| {
        let (k, v) = (key(s, k), to_v8(s, v));
        Local::new(s, h).set(s, k, v).map(|_| ())
    })
}
pub fn own_keys(h: &Handle) -> JsResult<Vec<String>> {
    attempt(|s| {
        let names = Local::new(s, h).get_own_property_names(s, Default::default())?;
        Some((0..names.length()).filter_map(|i| names.get_index(s, i)).map(|k| k.to_rust_string_lossy(s)).collect())
    })
}
pub fn call(h: &Handle, this: &JsValue, args: &[JsValue]) -> JsResult<JsValue> {
    attempt(|s| {
        let f: Local<v8::Value> = Local::new(s, h).into();
        let f = Local::<v8::Function>::try_from(f).ok()?;
        let args: SmallVec<[Local<v8::Value>; 8]> = args.iter().map(|a| to_v8(s, a)).collect();
        let this = to_v8(s, this);
        let r = f.call(s, this, &args)?;
        Some(from_v8(s, r))
    })
}

#[cfg(all(windows, target_arch = "x86_64"))]
unsafe extern "C" {
    /// `v8::ObjectTemplate::MarkAsUndetectable()`, which the `v8` crate doesn't wrap. It
    /// takes only `this`, so its MSVC-mangled symbol can be called directly.
    #[link_name = "?MarkAsUndetectable@ObjectTemplate@v8@@QEAAXXZ"]
    fn mark_as_undetectable(this: *const v8::ObjectTemplate);
}

/// An `[[IsHTMLDDA]]` object. V8 requires undetectable objects to be callable.
pub fn html_dda(proto: Option<&Handle>) -> Handle {
    enter(|s| {
        let t = v8::ObjectTemplate::new(s);
        // SAFETY: `t` is a live template; the method takes no other argument.
        unsafe { mark_as_undetectable(&*t) };
        t.set_call_as_function_handler(|_: &mut PinScope, _: v8::FunctionCallbackArguments, mut rv: v8::ReturnValue| rv.set_null(), None);
        let o = t.new_instance(s).expect("document.all");
        if let Some(p) = proto {
            let p = Local::new(s, p);
            o.set_prototype(s, p.into());
        }
        Global::new(s, o)
    })
}

// ---------------------------------------------------------------------------- functions

fn trampoline<'s>(scope: &mut PinScope<'s, '_>, args: v8::FunctionCallbackArguments<'s>, mut rv: v8::ReturnValue) {
    let p = Local::<v8::External>::try_from(args.data()).expect("native data").value();
    // SAFETY: `function` stored a `NativeFunctionPointer` there.
    let f = unsafe { std::mem::transmute::<*mut std::ffi::c_void, NativeFunctionPointer>(p) };
    let list: SmallVec<[JsValue; 8]> = (0..args.length()).map(|i| from_v8(scope, args.get(i))).collect();
    // Oxide's natives ignore `this`.
    match f(&JsValue::Undefined, &list, &mut Context::borrowed()) {
        Ok(JsValue::Undefined) => {}
        Ok(JsValue::Null) => rv.set_null(),
        Ok(JsValue::Bool(b)) => rv.set_bool(b),
        Ok(JsValue::Num(n)) => rv.set_double(n),
        Ok(v) => rv.set(to_v8(scope, &v)),
        Err(e) => {
            let e = exception(scope, &e);
            scope.throw_exception(e);
        }
    }
}

pub fn function(f: NativeFunctionPointer, name: &str, len: usize) -> Handle {
    enter(|s| {
        let data = v8::External::new(s, f as *mut std::ffi::c_void);
        let func = v8::Function::builder(trampoline).data(data.into()).length(len as i32).build(s).expect("function");
        func.set_name(str8(s, name));
        let o: Local<v8::Object> = func.into();
        Global::new(s, o)
    })
}

// ------------------------------------------------------------------------ scripts, jobs

pub struct Script(Global<v8::Script>);

fn origin<'s>(s: &PinScope<'s, '_>, name: &str, module: bool) -> v8::ScriptOrigin<'s> {
    v8::ScriptOrigin::new(s, str8(s, name).into(), 0, 0, false, -1, None, false, false, module, None)
}

pub fn compile(src: &[u8], name: &str) -> JsResult<Script> {
    attempt(|s| {
        let code = v8::String::new_from_utf8(s, src, v8::NewStringType::Normal)?;
        let o = origin(s, name, false);
        let sc = v8::Script::compile(s, code, Some(&o))?;
        Some(Script(Global::new(s, sc)))
    })
}
pub fn run(sc: &Script) -> JsResult<JsValue> {
    attempt(|s| {
        let r = Local::new(s, &sc.0).run(s)?;
        Some(from_v8(s, r))
    })
}

pub fn run_jobs() -> JsResult<()> {
    let _in = Entered::new();
    enter(|s| s.perform_microtask_checkpoint());
    // V8's own foreground tasks (GC steps, finished background compiles).
    let e = engine();
    if let Some(p) = PLATFORM.get() {
        while v8::Platform::pump_message_loop(p, &e.isolate, false) {}
    }
    Ok(())
}

unsafe extern "C" fn on_reject(msg: v8::PromiseRejectMessage) {
    let op = match msg.get_event() {
        v8::PromiseRejectEvent::PromiseRejectWithNoHandler => OperationType::Reject,
        v8::PromiseRejectEvent::PromiseHandlerAddedAfterReject => OperationType::Handle,
        _ => return,
    };
    v8::callback_scope!(unsafe scope, &msg);
    let p: Local<v8::Object> = msg.get_promise().into();
    let h = Global::new(scope, p);
    crate::api::rejection(h, op);
}

pub fn promise_state(h: &Handle) -> PromiseState {
    enter(|s| {
        let v: Local<v8::Value> = Local::new(s, h).into();
        let p = Local::<v8::Promise>::try_from(v).expect("a promise");
        match p.state() {
            v8::PromiseState::Pending => PromiseState::Pending,
            v8::PromiseState::Fulfilled => PromiseState::Fulfilled(from_v8(s, p.result(s))),
            v8::PromiseState::Rejected => PromiseState::Rejected(from_v8(s, p.result(s))),
        }
    })
}
pub fn mark_handled(h: &Handle) {
    enter(|s| {
        let v: Local<v8::Value> = Local::new(s, h).into();
        if let Ok(p) = Local::<v8::Promise>::try_from(v) {
            p.mark_as_handled();
        }
    });
}
/// A promise already settled with `r`.
pub fn settled(r: JsResult<()>) -> Handle {
    enter(|s| {
        let res = v8::PromiseResolver::new(s).expect("resolver");
        let p = res.get_promise(s);
        match r {
            Ok(()) => {
                let u = v8::undefined(s);
                res.resolve(s, u.into());
            }
            Err(e) => {
                p.mark_as_handled();
                let e = exception(s, &e);
                res.reject(s, e);
            }
        }
        let o: Local<v8::Object> = p.into();
        Global::new(s, o)
    })
}

// ------------------------------------------------------------------------------ modules

pub struct ModuleData {
    path: PathBuf,
    module: Global<v8::Module>,
    /// Imports resolved by `module_load`, by specifier.
    deps: RefCell<HashMap<String, ApiModule>>,
}
#[derive(Clone)]
pub struct Module(Rc<ModuleData>);
impl Module {
    pub fn path(&self) -> &Path {
        &self.0.path
    }
}

pub fn module_parse(src: &[u8], path: PathBuf) -> JsResult<Module> {
    let name = path.to_string_lossy().into_owned();
    let (module, hash) = attempt(|s| {
        let code = v8::String::new_from_utf8(s, src, v8::NewStringType::Normal)?;
        let o = origin(s, &name, true);
        let mut source = v8::script_compiler::Source::new(code, Some(&o));
        let m = v8::script_compiler::compile_module(s, &mut source)?;
        Some((Global::new(s, m), m.get_identity_hash().get()))
    })?;
    let m = Module(Rc::new(ModuleData { path, module, deps: RefCell::default() }));
    engine().modules.borrow_mut().entry(hash).or_default().push(ApiModule(m.clone()));
    Ok(m)
}

fn find(s: &PinScope<'_, '_>, m: Local<v8::Module>) -> Option<ApiModule> {
    let map = engine().modules.borrow();
    map.get(&m.get_identity_hash().get())?.iter().find(|c| Local::new(s, &c.0.0.module) == m).cloned()
}

pub fn module_load(m: &ApiModule) -> JsResult<()> {
    let (mut todo, mut seen, mut failed) = (vec![m.clone()], Vec::new(), None);
    while let Some(m) = todo.pop() {
        if seen.iter().any(|&p| p == Rc::as_ptr(&m.0.0)) {
            continue;
        }
        seen.push(Rc::as_ptr(&m.0.0));
        let specs: Vec<String> = enter(|s| {
            let reqs = Local::new(s, &m.0.0.module).get_module_requests();
            (0..reqs.length())
                .filter_map(|i| reqs.get(s, i))
                .filter_map(|r| Local::<v8::ModuleRequest>::try_from(r).ok())
                .map(|r| r.get_specifier().to_rust_string_lossy(s))
                .collect()
        });
        for spec in specs {
            let known = m.0.0.deps.borrow().get(&spec).cloned();
            match known.map_or_else(|| crate::api::load_import(Some(m.0.0.path.clone()), &spec), Ok) {
                Ok(d) => {
                    m.0.0.deps.borrow_mut().insert(spec, d.clone());
                    todo.push(d);
                }
                // Siblings are still asked for, so the host fetches them in parallel.
                Err(e) => failed = failed.or(Some(e)),
            }
        }
    }
    failed.map_or(Ok(()), Err)
}

fn resolve<'s>(
    context: Local<'s, v8::Context>,
    spec: Local<'s, v8::String>,
    _: Local<'s, v8::FixedArray>,
    referrer: Local<'s, v8::Module>,
) -> Option<Local<'s, v8::Module>> {
    v8::callback_scope!(unsafe scope, context);
    let from = find(scope, referrer)?;
    let dep = from.0.0.deps.borrow().get(&spec.to_rust_string_lossy(scope)).cloned()?;
    Some(Local::new(scope, &dep.0.0.module))
}

pub fn module_link(m: &ApiModule) -> JsResult<()> {
    attempt(|s| Local::new(s, &m.0.0.module).instantiate_module(s, resolve).map(|_| ()))
}
pub fn module_evaluate(m: &ApiModule) -> JsResult<Handle> {
    attempt(|s| {
        let r = Local::new(s, &m.0.0.module).evaluate(s)?;
        let o = Local::<v8::Object>::try_from(r).ok()?;
        Some(Global::new(s, o))
    })
}

fn on_dynamic_import<'s, 'i>(
    scope: &mut PinScope<'s, 'i>,
    _: Local<'s, v8::Data>,
    referrer: Local<'s, v8::Value>,
    spec: Local<'s, v8::String>,
    _: Local<'s, v8::FixedArray>,
) -> Option<Local<'s, v8::Promise>> {
    let from = PathBuf::from(referrer.to_rust_string_lossy(scope));
    let loaded = crate::api::load_import(Some(from), &spec.to_rust_string_lossy(scope)).and_then(|m| {
        module_load(&m)?;
        module_link(&m)?;
        let p = module_evaluate(&m)?;
        Ok((m, p))
    });
    let res = v8::PromiseResolver::new(scope)?;
    match loaded {
        Ok((m, p)) => {
            mark_handled(&p);
            let ns = Local::new(scope, &m.0.0.module).get_module_namespace();
            match promise_state(&p) {
                PromiseState::Rejected(e) => {
                    let e = to_v8(scope, &e);
                    res.reject(scope, e);
                }
                PromiseState::Fulfilled(_) => {
                    res.resolve(scope, ns);
                }
                // Top-level await: settle with the namespace once it finishes.
                PromiseState::Pending => {
                    let v: Local<v8::Value> = Local::new(scope, &p).into();
                    let p = Local::<v8::Promise>::try_from(v).ok()?;
                    let give = v8::Function::builder(|_: &mut PinScope, a: v8::FunctionCallbackArguments, mut rv: v8::ReturnValue| {
                        rv.set(a.data())
                    })
                    .data(ns)
                    .build(scope)?;
                    return p.then(scope, give);
                }
            }
        }
        Err(e) => {
            let e = exception(scope, &e);
            res.reject(scope, e);
        }
    }
    Some(res.get_promise(scope))
}

unsafe extern "C" fn on_import_meta(context: Local<v8::Context>, module: Local<v8::Module>, meta: Local<v8::Object>) {
    v8::callback_scope!(unsafe scope, context);
    if let (Some(m), Some(l)) = (find(scope, module), crate::api::host().loader) {
        let meta = JsObject::new(Global::new(scope, meta));
        l.meta(meta, &m);
    }
}
