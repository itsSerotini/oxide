//! The QuickJS-ng half of the facade, on the raw C API.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Instant;

use rquickjs_sys as q;
use smallvec::SmallVec;

use crate::api::{ErrorKind, JsNativeError, Module as ApiModule};
use crate::builtins::promise::{OperationType, PromiseState};
use crate::native_function::NativeFunctionPointer;
use crate::{Context, JsError, JsObject, JsResult, JsString, JsValue, PropertyKey};

/// The native stack scripts may use, for Oxide's 16 MB page and worker threads. MSVC
/// builds take about 3 KB of it per JS call, so this allows some 4,800 nested calls.
pub const STACK_BYTES: usize = 14 << 20;

struct Engine {
    rt: *mut q::JSRuntime,
    ctx: *mut q::JSContext,
    depth: Cell<u32>,
    since: Cell<Option<Instant>>,
    budget_ms: Cell<u64>,
    stopped: Cell<bool>,
    /// Compiled modules by their unique internal name.
    modules: RefCell<HashMap<String, ApiModule>>,
    next_module: Cell<u32>,
}

thread_local! {
    static ENGINE: Cell<*const Engine> = const { Cell::new(std::ptr::null()) };
}
fn engine() -> &'static Engine {
    let p = ENGINE.get();
    assert!(!p.is_null(), "no engine on this thread");
    // SAFETY: set by `start`, cleared by `shutdown`; one thread only.
    unsafe { &*p }
}
fn cx() -> *mut q::JSContext {
    engine().ctx
}

/// An owned reference to an object.
pub struct Handle(q::JSValue);
impl std::fmt::Debug for Handle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Handle")
    }
}
impl Clone for Handle {
    fn clone(&self) -> Self {
        // SAFETY: the value is live while the handle is.
        Self(unsafe { q::JS_DupValue(cx(), self.0) })
    }
}
impl Drop for Handle {
    fn drop(&mut self) {
        let p = ENGINE.get();
        if !p.is_null() {
            // SAFETY: we own one reference; the engine is alive.
            unsafe { q::JS_FreeValue((*p).ctx, self.0) };
        }
    }
}

// ------------------------------------------------------------- start, stop, time budget

unsafe extern "C" fn mi_calloc(_: *mut c_void, n: q::size_t, s: q::size_t) -> *mut c_void {
    unsafe { libmimalloc_sys::mi_calloc(n as usize, s as usize) }
}
unsafe extern "C" fn mi_malloc(_: *mut c_void, s: q::size_t) -> *mut c_void {
    unsafe { libmimalloc_sys::mi_malloc(s as usize) }
}
unsafe extern "C" fn mi_free(_: *mut c_void, p: *mut c_void) {
    unsafe { libmimalloc_sys::mi_free(p) }
}
unsafe extern "C" fn mi_realloc(_: *mut c_void, p: *mut c_void, s: q::size_t) -> *mut c_void {
    unsafe { libmimalloc_sys::mi_realloc(p, s as usize) }
}
unsafe extern "C" fn mi_size(p: *const c_void) -> q::size_t {
    unsafe { libmimalloc_sys::mi_usable_size(p) as q::size_t }
}

pub fn new_runtime() -> *mut q::JSRuntime {
    // The browser's allocator (mimalloc), as Boa gets.
    let mf = q::JSMallocFunctions {
        js_calloc: Some(mi_calloc),
        js_malloc: Some(mi_malloc),
        js_free: Some(mi_free),
        js_realloc: Some(mi_realloc),
        js_malloc_usable_size: Some(mi_size),
    };
    // SAFETY: the functions are static.
    unsafe { q::JS_NewRuntime2(&mf, std::ptr::null_mut()) }
}

pub fn start() {
    assert!(ENGINE.get().is_null(), "one engine per thread");
    // SAFETY: plain C API set-up on this thread.
    unsafe {
        let rt = new_runtime();
        assert!(!rt.is_null());
        // Threads with less stack than Oxide's (the main thread, tests) set this lower.
        let stack = std::env::var("OXIDE_QJS_STACK").ok().and_then(|s| s.parse().ok()).unwrap_or(STACK_BYTES);
        q::JS_SetMaxStackSize(rt, stack as q::size_t);
        q::JS_SetInterruptHandler(rt, Some(on_interrupt), std::ptr::null_mut());
        q::JS_SetHostPromiseRejectionTracker(rt, Some(on_reject), std::ptr::null_mut());
        q::JS_SetModuleLoaderFunc(rt, Some(normalize), Some(load), std::ptr::null_mut());
        let ctx = q::JS_NewContext(rt);
        assert!(!ctx.is_null());
        ENGINE.set(Box::into_raw(Box::new(Engine {
            rt,
            ctx,
            depth: Cell::new(0),
            since: Cell::new(None),
            budget_ms: Cell::new(u64::MAX),
            stopped: Cell::new(false),
            modules: RefCell::default(),
            next_module: Cell::new(0),
        })));
        // QuickJS tags the global object "global"; Oxide's prelude makes it a Window.
        let fix = c"delete globalThis[Symbol.toStringTag]";
        q::JS_FreeValue(ctx, q::JS_Eval(ctx, fix.as_ptr(), fix.to_bytes().len() as q::size_t, c"init".as_ptr(), 0));
    }
}

pub fn shutdown() {
    let p = ENGINE.get();
    if p.is_null() {
        return;
    }
    // Held modules and their handles go first.
    let modules = engine().modules.take();
    drop(modules);
    ENGINE.set(std::ptr::null());
    // SAFETY: made in `start`; nothing uses the engine after this.
    unsafe {
        let e = Box::from_raw(p.cast_mut());
        q::JS_FreeContext(e.ctx);
        q::JS_FreeRuntime(e.rt);
    }
}

pub fn set_time_budget(ms: u64) {
    engine().budget_ms.set(ms);
}

unsafe extern "C" fn on_interrupt(_: *mut q::JSContext, _: *mut c_void) -> c_int {
    let e = engine();
    let over = e.since.get().is_some_and(|t| t.elapsed().as_millis() as u64 > e.budget_ms.get());
    if over {
        e.stopped.set(true);
    }
    over as c_int
}

struct Entered;
impl Entered {
    fn new() -> Self {
        let e = engine();
        if e.depth.replace(e.depth.get() + 1) == 0 {
            e.since.set(Some(Instant::now()));
            // SAFETY: the stack limit is measured from here.
            unsafe { q::JS_UpdateStackTop(e.rt) };
        }
        Self
    }
}
impl Drop for Entered {
    fn drop(&mut self) {
        let e = engine();
        e.depth.set(e.depth.get() - 1);
        if e.depth.get() == 0 {
            e.since.set(None);
            e.stopped.set(false);
        }
    }
}

// ---------------------------------------------------------------------------- GC timing

/// QuickJS frees by reference counting; its cycle collector has no timing hooks.
pub fn gc_pauses() -> (u32, f64, f64) {
    (0, 0.0, 0.0)
}
pub fn full_gc() {
    // SAFETY: C API call.
    unsafe { q::JS_RunGC(engine().rt) };
}
pub fn heap_bytes() -> usize {
    // SAFETY: a plain-data struct filled by the call.
    unsafe {
        let mut m: q::JSMemoryUsage = std::mem::zeroed();
        q::JS_ComputeMemoryUsage(engine().rt, &mut m);
        m.malloc_size as usize
    }
}

// ------------------------------------------------------------------------------- values

fn tag(v: q::JSValue) -> i32 {
    // SAFETY: reads the tag.
    unsafe { q::JS_VALUE_GET_TAG(v) }
}
const UNDEFINED: q::JSValue = q::JS_MKVAL(q::JS_TAG_UNDEFINED, 0);
const NULL: q::JSValue = q::JS_MKVAL(q::JS_TAG_NULL, 0);
const EXCEPTION: q::JSValue = q::JS_MKVAL(q::JS_TAG_EXCEPTION, 0);

fn text(v: q::JSValue) -> Option<String> {
    // SAFETY: `v` is live; the C string is copied, then freed.
    unsafe {
        let mut len = 0;
        let p = q::JS_ToCStringLen2(cx(), &mut len, v, false);
        if p.is_null() {
            return None;
        }
        // Lone surrogates come out as invalid UTF-8.
        let s = String::from_utf8_lossy(std::slice::from_raw_parts(p.cast::<u8>(), len as usize)).into_owned();
        q::JS_FreeCString(cx(), p);
        Some(s)
    }
}

/// Converts a borrowed value.
fn from_q(v: q::JSValue) -> JsValue {
    // SAFETY: `v` is live and read according to its tag.
    unsafe {
        match tag(v) {
            q::JS_TAG_INT => JsValue::Num(q::JS_VALUE_GET_INT(v) as f64),
            q::JS_TAG_FLOAT64 => JsValue::Num(q::JS_VALUE_GET_FLOAT64(v)),
            q::JS_TAG_BOOL => JsValue::Bool(q::JS_VALUE_GET_BOOL(v)),
            q::JS_TAG_NULL => JsValue::Null,
            q::JS_TAG_STRING | q::JS_TAG_STRING_ROPE => JsValue::Str(JsString::from(text(v).unwrap_or_default())),
            q::JS_TAG_OBJECT => JsValue::Obj(JsObject::new(Handle(q::JS_DupValue(cx(), v)))),
            _ => JsValue::Undefined,
        }
    }
}
/// Converts and frees an owned value.
fn take(v: q::JSValue) -> JsValue {
    let r = from_q(v);
    // SAFETY: the caller owned `v`.
    unsafe { q::JS_FreeValue(cx(), v) };
    r
}
/// Makes an owned value.
fn to_q(v: &JsValue) -> q::JSValue {
    // SAFETY: constructors of the C API.
    unsafe {
        match v {
            JsValue::Undefined => UNDEFINED,
            JsValue::Null => NULL,
            JsValue::Bool(b) => q::JS_MKVAL(q::JS_TAG_BOOL, *b as i32),
            JsValue::Num(n) => number(*n),
            JsValue::Str(s) => q::JS_NewStringLen(cx(), s.0.as_ptr().cast(), s.0.len() as q::size_t),
            JsValue::Obj(o) => q::JS_DupValue(cx(), o.h.0),
        }
    }
}
/// Small integers stay ints, which the interpreter's fast paths expect.
fn number(n: f64) -> q::JSValue {
    let i = n as i32;
    if i as f64 == n && !(i == 0 && n.is_sign_negative()) { q::JS_MKVAL(q::JS_TAG_INT, i) } else { q::__JS_NewFloat64(n) }
}

fn pending() -> JsError {
    if engine().stopped.get() {
        // SAFETY: takes the pending exception.
        unsafe { q::JS_FreeValue(cx(), q::JS_GetException(cx())) };
        return JsError::Stopped;
    }
    // SAFETY: takes the pending exception; we own the result.
    let ex = unsafe { q::JS_GetException(cx()) };
    let mut msg = text(ex).unwrap_or_else(|| "exception".into());
    if std::env::var_os("OXIDE_JS_STACK").is_some() && tag(ex) == q::JS_TAG_OBJECT {
        // SAFETY: `ex` is a live object.
        let stack = unsafe { q::JS_GetPropertyStr(cx(), ex, c"stack".as_ptr()) };
        if let JsValue::Str(s) = take(stack) {
            msg = format!("{msg}\n{}", s.0);
        }
    }
    JsError::Thrown(take(ex), msg)
}
fn check(v: q::JSValue) -> JsResult<q::JSValue> {
    if tag(v) == q::JS_TAG_EXCEPTION { Err(pending()) } else { Ok(v) }
}
fn check_int(r: c_int) -> JsResult<()> {
    if r < 0 { Err(pending()) } else { Ok(()) }
}
fn exception(e: &JsError) -> q::JSValue {
    match e {
        JsError::Thrown(v, _) => to_q(v),
        JsError::Native(n) => {
            let ctor = match n.kind {
                ErrorKind::Error => c"Error",
                ErrorKind::Type => c"TypeError",
                ErrorKind::Range => c"RangeError",
            };
            // SAFETY: calls the global constructor with one string.
            unsafe {
                let g = q::JS_GetGlobalObject(cx());
                let c = q::JS_GetPropertyStr(cx(), g, ctor.as_ptr());
                let mut m = to_q(&JsValue::Str(JsString::from(&*n.message)));
                let e = q::JS_Call(cx(), c, UNDEFINED, 1, &mut m);
                for v in [m, c, g] {
                    q::JS_FreeValue(cx(), v);
                }
                e
            }
        }
        JsError::Stopped => to_q(&JsValue::Str("script stopped".into())),
    }
}

pub fn to_string(v: &JsValue) -> JsResult<String> {
    let _in = Entered::new();
    let v = to_q(v);
    let s = text(v);
    // SAFETY: owned above.
    unsafe { q::JS_FreeValue(cx(), v) };
    s.ok_or_else(pending)
}
pub fn to_number(v: &JsValue) -> JsResult<f64> {
    let _in = Entered::new();
    let v = to_q(v);
    let mut out = 0.0;
    // SAFETY: `v` is live; freed after.
    let r = unsafe {
        let r = q::JS_ToFloat64(cx(), &mut out, v);
        q::JS_FreeValue(cx(), v);
        r
    };
    check_int(r).map(|()| out)
}
pub fn is_callable(h: &Handle) -> bool {
    // SAFETY: live handle.
    unsafe { q::JS_IsFunction(cx(), h.0) }
}
pub fn is_array(h: &Handle) -> bool {
    // SAFETY: live handle.
    unsafe { q::JS_IsArray(h.0) }
}
pub fn same(a: &Handle, b: &Handle) -> bool {
    // SAFETY: live handles.
    unsafe { q::JS_VALUE_GET_PTR(a.0) == q::JS_VALUE_GET_PTR(b.0) }
}
pub fn global() -> Handle {
    // SAFETY: returns an owned reference.
    Handle(unsafe { q::JS_GetGlobalObject(cx()) })
}
pub fn object() -> Handle {
    // SAFETY: returns an owned reference.
    Handle(unsafe { q::JS_NewObject(cx()) })
}
pub fn array(items: &[JsValue]) -> Handle {
    let v: SmallVec<[q::JSValue; 16]> = items.iter().map(to_q).collect();
    // SAFETY: `JS_NewArrayFrom` takes ownership of the values.
    Handle(unsafe { q::JS_NewArrayFrom(cx(), v.len() as c_int, v.as_ptr()) })
}
pub fn bytes(b: &[u8]) -> Handle {
    // SAFETY: copies `b`.
    Handle(unsafe { q::JS_NewUint8ArrayCopy(cx(), b.as_ptr(), b.len() as q::size_t) })
}
pub enum Typed {
    U8,
    F64,
}
pub fn typed_kind(h: &Handle) -> Option<Typed> {
    // SAFETY: live handle.
    match unsafe { q::JS_GetTypedArrayType(h.0) } {
        q::JSTypedArrayEnum_JS_TYPED_ARRAY_UINT8 => Some(Typed::U8),
        q::JSTypedArrayEnum_JS_TYPED_ARRAY_FLOAT64 => Some(Typed::F64),
        _ => None,
    }
}
pub fn view_bytes(h: &Handle) -> Vec<u8> {
    // SAFETY: the buffer's bytes are copied before anything can run script.
    unsafe {
        let (mut off, mut len, mut size) = (0, 0, 0);
        let buf = q::JS_GetTypedArrayBuffer(cx(), h.0, &mut off, &mut len, std::ptr::null_mut());
        if tag(buf) == q::JS_TAG_EXCEPTION {
            let _ = pending();
            return Vec::new();
        }
        let p = q::JS_GetArrayBuffer(cx(), &mut size, buf);
        let out = if p.is_null() || len == 0 { Vec::new() } else { std::slice::from_raw_parts(p.add(off as usize), len as usize).to_vec() };
        q::JS_FreeValue(cx(), buf);
        out
    }
}
pub fn get(h: &Handle, k: &PropertyKey) -> JsResult<JsValue> {
    let _in = Entered::new();
    // SAFETY: live handle; the result is owned.
    let v = unsafe {
        match k {
            PropertyKey::Str(s) => {
                let s = CString::new(&*s.0).unwrap_or_default();
                q::JS_GetPropertyStr(cx(), h.0, s.as_ptr())
            }
            PropertyKey::Index(i) => q::JS_GetPropertyUint32(cx(), h.0, *i),
        }
    };
    check(v).map(take)
}
pub fn set(h: &Handle, k: &PropertyKey, v: &JsValue) -> JsResult<()> {
    let _in = Entered::new();
    let v = to_q(v);
    // SAFETY: the setters take ownership of `v`.
    check_int(unsafe {
        match k {
            PropertyKey::Str(s) => {
                let s = CString::new(&*s.0).unwrap_or_default();
                q::JS_SetPropertyStr(cx(), h.0, s.as_ptr(), v)
            }
            PropertyKey::Index(i) => q::JS_SetPropertyUint32(cx(), h.0, *i, v),
        }
    })
}
pub fn own_keys(h: &Handle) -> JsResult<Vec<String>> {
    // SAFETY: the table is read, then freed.
    unsafe {
        let (mut tab, mut n) = (std::ptr::null_mut(), 0);
        // JS_GPN_STRING_MASK | JS_GPN_ENUM_ONLY
        check_int(q::JS_GetOwnPropertyNames(cx(), &mut tab, &mut n, h.0, 1 | (1 << 4)))?;
        let mut out = Vec::new();
        for i in 0..n as usize {
            let v = q::JS_AtomToValue(cx(), (*tab.add(i)).atom);
            out.extend(text(v));
            q::JS_FreeValue(cx(), v);
        }
        q::JS_FreePropertyEnum(cx(), tab, n);
        Ok(out)
    }
}
pub fn call(h: &Handle, this: &JsValue, args: &[JsValue]) -> JsResult<JsValue> {
    let _in = Entered::new();
    let mut a: SmallVec<[q::JSValue; 8]> = args.iter().map(to_q).collect();
    let this = to_q(this);
    // SAFETY: arguments stay owned by us and are freed after the call.
    let r = unsafe {
        let r = q::JS_Call(cx(), h.0, this, a.len() as c_int, a.as_mut_ptr());
        for v in a.into_iter().chain([this]) {
            q::JS_FreeValue(cx(), v);
        }
        r
    };
    check(r).map(take)
}

/// An `[[IsHTMLDDA]]` object (the engine has the flag built in).
pub fn html_dda(proto: Option<&Handle>) -> Handle {
    // SAFETY: a new object, marked once.
    unsafe {
        let o = match proto {
            Some(p) => q::JS_NewObjectProto(cx(), p.0),
            None => q::JS_NewObject(cx()),
        };
        q::JS_SetIsHTMLDDA(cx(), o);
        Handle(o)
    }
}

// ---------------------------------------------------------------------------- functions

unsafe extern "C" fn trampoline(
    _: *mut q::JSContext,
    _: q::JSValue,
    argc: c_int,
    argv: *mut q::JSValue,
    _: c_int,
    data: *mut q::JSValue,
) -> q::JSValue {
    // SAFETY: `function` stored the pointer's two halves as int32s; `argv` has `argc`
    // values.
    let (f, args) = unsafe {
        let half = |i| q::JS_VALUE_GET_INT(*data.add(i)) as u32 as usize;
        let f = std::mem::transmute::<usize, NativeFunctionPointer>(half(0) | half(1) << 32);
        let args: SmallVec<[JsValue; 8]> = (0..argc as usize).map(|i| from_q(*argv.add(i))).collect();
        (f, args)
    };
    // Oxide's natives ignore `this`.
    match f(&JsValue::Undefined, &args, &mut Context::borrowed()) {
        Ok(v) => to_q(&v),
        Err(e) => {
            // SAFETY: `JS_Throw` takes ownership.
            unsafe { q::JS_Throw(cx(), exception(&e)) };
            EXCEPTION
        }
    }
}

pub fn function(f: NativeFunctionPointer, _name: &str, len: usize) -> Handle {
    let p = f as usize;
    let mut data = [q::JS_MKVAL(q::JS_TAG_INT, p as u32 as i32), q::JS_MKVAL(q::JS_TAG_INT, (p >> 32) as u32 as i32)];
    // SAFETY: the data values are copied into the function.
    Handle(unsafe { q::JS_NewCFunctionData(cx(), Some(trampoline), len as c_int, 0, 2, data.as_mut_ptr()) })
}

// ------------------------------------------------------------------------ scripts, jobs

/// Compiled code; running it consumes one reference, so it can run once per `run`.
pub struct Script(Handle);

fn eval_raw(src: &[u8], name: &str, flags: u32) -> JsResult<q::JSValue> {
    let _in = Entered::new();
    let name = CString::new(name).unwrap_or_default();
    // The parser needs a terminating NUL.
    let mut code = Vec::with_capacity(src.len() + 1);
    code.extend_from_slice(src);
    code.push(0);
    // SAFETY: both strings outlive the call.
    check(unsafe { q::JS_Eval(cx(), code.as_ptr().cast(), src.len() as q::size_t, name.as_ptr(), flags as c_int) })
}
pub fn compile(src: &[u8], name: &str) -> JsResult<Script> {
    eval_raw(src, name, q::JS_EVAL_TYPE_GLOBAL | q::JS_EVAL_FLAG_COMPILE_ONLY).map(|v| Script(Handle(v)))
}
pub fn run(s: &Script) -> JsResult<JsValue> {
    let _in = Entered::new();
    // SAFETY: `JS_EvalFunction` consumes the duplicated reference.
    check(unsafe { q::JS_EvalFunction(cx(), q::JS_DupValue(cx(), s.0.0)) }).map(take)
}

pub fn run_jobs() -> JsResult<()> {
    let _in = Entered::new();
    let mut out = Ok(());
    loop {
        let mut c = std::ptr::null_mut();
        // SAFETY: runs one queued job.
        match unsafe { q::JS_ExecutePendingJob(engine().rt, &mut c) } {
            0 => return out,
            n if n < 0 => out = Err(pending()),
            _ => {}
        }
    }
}

unsafe extern "C" fn on_reject(ctx: *mut q::JSContext, promise: q::JSValue, _: q::JSValue, handled: bool, _: *mut c_void) {
    // SAFETY: `promise` is live during the call.
    let h = Handle(unsafe { q::JS_DupValue(ctx, promise) });
    crate::api::rejection(h, if handled { OperationType::Handle } else { OperationType::Reject });
}

pub fn promise_state(h: &Handle) -> PromiseState {
    // SAFETY: live handle; the result is owned.
    unsafe {
        match q::JS_PromiseState(cx(), h.0) {
            q::JSPromiseStateEnum_JS_PROMISE_FULFILLED => PromiseState::Fulfilled(take(q::JS_PromiseResult(cx(), h.0))),
            q::JSPromiseStateEnum_JS_PROMISE_REJECTED => PromiseState::Rejected(take(q::JS_PromiseResult(cx(), h.0))),
            _ => PromiseState::Pending,
        }
    }
}
fn noop(_: &JsValue, _: &[JsValue], _: &mut Context) -> JsResult<JsValue> {
    Ok(JsValue::Undefined)
}
/// The C API can't mark a promise handled, so a handler is attached.
pub fn mark_handled(h: &Handle) {
    if let Ok(JsValue::Obj(f)) = get(h, &PropertyKey::Str("catch".into())) {
        let this = JsValue::Obj(JsObject::new(h.clone()));
        let _ = call(&f.h, &this, &[JsValue::Obj(JsObject::new(function(noop, "", 0)))]);
    }
}
pub fn settled(r: JsResult<()>) -> Handle {
    let (how, v) = match r {
        Ok(()) => ("resolve", JsValue::Undefined),
        Err(e) => ("reject", take(exception(&e))),
    };
    let p = get(&global(), &PropertyKey::Str("Promise".into())).expect("Promise");
    let JsValue::Obj(ctor) = &p else { panic!("Promise is gone") };
    let Ok(JsValue::Obj(f)) = get(&ctor.h, &PropertyKey::Str(how.into())) else { panic!("Promise.{how} is gone") };
    match call(&f.h, &p, &[v]) {
        Ok(JsValue::Obj(o)) => o.h.clone(),
        _ => panic!("Promise.{how} failed"),
    }
}

// ------------------------------------------------------------------------------ modules

/// A module's source and compilation.
///
/// QuickJS resolves a module's imports while compiling it, and synchronously; Oxide
/// needs the syntax checked first and the graph loaded in rounds. So a module is compiled
/// once against empty stand-ins to check it and list its imports, the graph is walked
/// here, and a module with imports is compiled again once they are all there.
pub struct ModuleData {
    path: PathBuf,
    source: Vec<u8>,
    /// Its internal name: the path, `\u{1}` and a number.
    name: String,
    requests: Vec<String>,
    imports: RefCell<HashMap<String, ApiModule>>,
    compiled: Cell<Option<q::JSValue>>,
}
#[derive(Clone)]
pub struct Module(Rc<ModuleData>);
impl Module {
    pub fn path(&self) -> &Path {
        &self.0.path
    }
}

thread_local! {
    /// The imports of the module being checked, while it's compiled against stand-ins.
    static LISTING: RefCell<Option<Vec<String>>> = const { RefCell::new(None) };
}
const STAND_IN: &CStr = c"\x01stand-in";

fn compile_module(m: &ApiModule, name: &str) -> JsResult<q::JSValue> {
    let v = eval_raw(&m.0.0.source, name, q::JS_EVAL_TYPE_MODULE | q::JS_EVAL_FLAG_COMPILE_ONLY)?;
    m.0.0.compiled.set(Some(v));
    // SAFETY: a module value points at its definition; the meta object is owned.
    unsafe {
        let def = q::JS_VALUE_GET_PTR(v).cast::<q::JSModuleDef>();
        let meta = JsObject::new(Handle(q::JS_GetImportMeta(cx(), def)));
        if let Some(l) = crate::api::host().loader {
            l.meta(meta, m);
        }
    }
    Ok(v)
}
fn compiled(m: &ApiModule) -> JsResult<q::JSValue> {
    m.0.0.compiled.get().map_or_else(|| compile_module(m, &m.0.0.name), Ok)
}

pub fn module_parse(src: &[u8], path: PathBuf) -> JsResult<Module> {
    let e = engine();
    e.next_module.set(e.next_module.get() + 1);
    let checked = format!("{}\u{1}{}", path.display(), e.next_module.get());
    let new = |name: &str, requests| {
        let (path, name) = (path.clone(), name.to_string());
        ApiModule(Module(Rc::new(ModuleData {
            path,
            source: src.to_vec(),
            name,
            requests,
            imports: RefCell::default(),
            compiled: Cell::new(None),
        })))
    };
    let first = new(&checked, Vec::new());
    LISTING.set(Some(Vec::new()));
    let r = compile_module(&first, &checked);
    let requests = LISTING.take().unwrap_or_default();
    let v = r?;
    let m = if requests.is_empty() {
        first
    } else {
        // SAFETY: the checked copy is never run.
        unsafe { q::JS_FreeValue(cx(), v) };
        new(&format!("{checked}\u{1}"), requests)
    };
    e.modules.borrow_mut().insert(m.0.0.name.clone(), m.clone());
    Ok(m.0)
}

/// Names the module an import refers to. A static import was found by `module_load`;
/// a dynamic one is asked for, with its graph, now.
unsafe extern "C" fn normalize(ctx: *mut q::JSContext, base: *const c_char, name: *const c_char, _: *mut c_void) -> *mut c_char {
    // SAFETY: C strings from the engine; the result is allocated with its allocator.
    unsafe {
        let (base, name) = (CStr::from_ptr(base).to_string_lossy(), CStr::from_ptr(name).to_string_lossy());
        let listing = LISTING.with_borrow_mut(|l| {
            l.as_mut().map(|l| {
                if !l.contains(&name.to_string()) {
                    l.push(name.to_string());
                }
            })
        });
        if listing.is_some() {
            return q::js_strdup(ctx, STAND_IN.as_ptr());
        }
        let from = engine().modules.borrow().get(&*base).cloned();
        let known = from.and_then(|m| m.0.0.imports.borrow().get(&*name).cloned());
        let r = known.map_or_else(
            || {
                let path = base.split('\u{1}').next().unwrap_or_default();
                let m = crate::api::load_import(Some(PathBuf::from(path)), &name)?;
                module_load(&m)?;
                Ok(m)
            },
            Ok,
        );
        match r {
            Ok(m) => {
                let n = CString::new(m.0.0.name.as_str()).unwrap_or_default();
                q::js_strdup(ctx, n.as_ptr())
            }
            Err(e) => {
                q::JS_Throw(ctx, exception(&e));
                std::ptr::null_mut()
            }
        }
    }
}
unsafe extern "C" fn stand_in_init(_: *mut q::JSContext, _: *mut q::JSModuleDef) -> c_int {
    0
}
/// Compiles a module the engine hasn't seen under its internal name.
unsafe extern "C" fn load(ctx: *mut q::JSContext, name: *const c_char, _: *mut c_void) -> *mut q::JSModuleDef {
    // SAFETY: a C string from the engine; module values point at their definitions.
    unsafe {
        let name = CStr::from_ptr(name);
        if name == STAND_IN {
            return q::JS_NewCModule(ctx, name.as_ptr(), Some(stand_in_init));
        }
        let m = engine().modules.borrow().get(&*name.to_string_lossy()).cloned();
        let r = m.ok_or_else(|| JsNativeError::typ().with_message("unknown module").into()).and_then(|m| compiled(&m));
        match r {
            Ok(v) => q::JS_VALUE_GET_PTR(v).cast(),
            Err(e) => {
                q::JS_Throw(ctx, exception(&e));
                std::ptr::null_mut()
            }
        }
    }
}

/// Finds every module of the graph. Each missing import is asked for before this fails,
/// so siblings are requested together.
pub fn module_load(m: &ApiModule) -> JsResult<()> {
    let _in = Entered::new();
    let (mut todo, mut seen, mut result) = (vec![m.clone()], vec![m.0.0.name.clone()], Ok(()));
    while let Some(m) = todo.pop() {
        for spec in &m.0.0.requests {
            let known = m.0.0.imports.borrow().get(spec).cloned();
            match known.map_or_else(|| crate::api::load_import(Some(m.0.0.path.clone()), spec), Ok) {
                Ok(to) => {
                    m.0.0.imports.borrow_mut().insert(spec.clone(), to.clone());
                    if !seen.contains(&to.0.0.name) {
                        seen.push(to.0.0.name.clone());
                        todo.push(to);
                    }
                }
                Err(e) if result.is_ok() => result = Err(e),
                Err(_) => {}
            }
        }
    }
    result
}
/// Linking happens in `JS_EvalFunction`.
pub fn module_link(m: &ApiModule) -> JsResult<()> {
    let _in = Entered::new();
    compiled(m).map(|_| ())
}
pub fn module_evaluate(m: &ApiModule) -> JsResult<Handle> {
    let _in = Entered::new();
    let v = compiled(m)?;
    // SAFETY: consumes a duplicated reference; returns the evaluation promise.
    let p = check(unsafe { q::JS_EvalFunction(cx(), q::JS_DupValue(cx(), v)) })?;
    Ok(Handle(p))
}
