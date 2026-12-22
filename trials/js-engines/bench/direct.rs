//! Host-object calls through each engine's own API, without the facade: a `Host` class
//! with a number property, a string property and a method, as DOM bindings generated for
//! that engine would have.

use super::median;

const LOOPS: &str = r#"
(function (h, now) {
  const N = 300000, out = {};
  function time(f) { f(1000); const t = now(); f(N); return (now() - t) * 1e6 / N; }
  function best(f) { const v = []; for (let i = 0; i < 5; i++) v.push(time(f)); return v.sort((a, b) => a - b)[2]; }
  let sink = 0;
  out.empty_loop = best((n) => { for (let i = 0; i < n; i++) sink += i & 1; });
  out.method = best((n) => { for (let i = 0; i < n; i++) sink += h.add(i, 1); });
  out.num_get = best((n) => { for (let i = 0; i < n; i++) sink += h.num; });
  out.num_set = best((n) => { for (let i = 0; i < n; i++) h.num = i; });
  out.str_get = best((n) => { for (let i = 0; i < n; i++) sink += h.str.length; });
  out.str_set = best((n) => { for (let i = 0; i < n; i++) h.str = "some-class"; });
  globalThis.__sink = sink;
  return Object.keys(out).map((k) => k + " " + out[k].toFixed(1)).join("\n");
})
"#;

#[derive(Default)]
struct Host {
    num: f64,
    text: String,
}

fn print(result: &str) {
    let mut lines: Vec<&str> = result.lines().collect();
    lines.sort_unstable();
    for l in lines {
        let (k, v) = l.split_once(' ').unwrap();
        println!("host_{k}_ns {v}");
    }
}

fn now_ms() -> f64 {
    thread_local!(static T: std::time::Instant = std::time::Instant::now());
    T.with(|t| t.elapsed().as_secs_f64() * 1000.0)
}

pub fn host_calls() {
    let _ = median;
    engine::host_calls();
}

pub fn finalizers() -> String {
    engine::finalizers()
}

#[cfg(feature = "boa")]
mod engine {
    use super::*;
    use boa_engine::class::{Class, ClassBuilder};
    use boa_engine::property::Attribute;
    use boa_engine::{Context, Finalize, JsData, JsNativeError, JsResult, JsString, JsValue, NativeFunction, Source, Trace, js_string};
    use std::cell::{Cell, RefCell};

    #[derive(Trace, Finalize, JsData)]
    struct Obj(#[unsafe_ignore_trace] RefCell<Host>);

    fn this<R>(this: &JsValue, f: impl FnOnce(&mut Host) -> R) -> JsResult<R> {
        let o = this.as_object().ok_or_else(|| JsNativeError::typ().with_message("not a Host"))?;
        let h = o.downcast_ref::<Obj>().ok_or_else(|| JsNativeError::typ().with_message("not a Host"))?;
        Ok(f(&mut h.0.borrow_mut()))
    }

    impl Class for Obj {
        const NAME: &'static str = "Host";
        fn data_constructor(_: &JsValue, _: &[JsValue], _: &mut Context) -> JsResult<Self> {
            Ok(Obj(RefCell::new(Host { num: 1.0, text: "some-class".into() })))
        }
        fn init(c: &mut ClassBuilder<'_>) -> JsResult<()> {
            let realm = c.context().realm().clone();
            let f = |f: boa_engine::native_function::NativeFunctionPointer| NativeFunction::from_fn_ptr(f).to_js_function(&realm);
            let (ng, ns) = (
                f(|t, _, _| this(t, |h| h.num).map(JsValue::from)),
                f(|t, a, ctx| {
                    let n = a[0].to_number(ctx)?;
                    this(t, |h| h.num = n)?;
                    Ok(JsValue::undefined())
                }),
            );
            let (sg, ss) = (
                f(|t, _, _| this(t, |h| JsValue::from(JsString::from(h.text.as_str())))),
                f(|t, a, ctx| {
                    let s = a[0].to_string(ctx)?.to_std_string_escaped();
                    this(t, |h| h.text = s)?;
                    Ok(JsValue::undefined())
                }),
            );
            c.accessor(js_string!("num"), Some(ng), Some(ns), Attribute::all());
            c.accessor(js_string!("str"), Some(sg), Some(ss), Attribute::all());
            c.method(
                js_string!("add"),
                2,
                NativeFunction::from_fn_ptr(|t, a, ctx| {
                    let (x, y) = (a[0].to_number(ctx)?, a[1].to_number(ctx)?);
                    this(t, |h| JsValue::from(h.num + x + y))
                }),
            );
            Ok(())
        }
    }

    pub fn host_calls() {
        let mut ctx = Context::default();
        ctx.register_global_class::<Obj>().unwrap();
        let f = ctx.eval(Source::from_bytes(LOOPS)).unwrap();
        let h = ctx.eval(Source::from_bytes("new Host()")).unwrap();
        let now = NativeFunction::from_fn_ptr(|_, _, _| Ok(JsValue::from(now_ms()))).to_js_function(ctx.realm());
        let r = f.as_callable().unwrap().call(&JsValue::undefined(), &[h, now.into()], &mut ctx).unwrap();
        print(&r.to_string(&mut ctx).unwrap().to_std_string_escaped());
    }

    thread_local!(static DROPPED: Cell<u32> = const { Cell::new(0) });
    #[derive(Trace, JsData)]
    struct Fin;
    impl Finalize for Fin {
        fn finalize(&self) {
            DROPPED.set(DROPPED.get() + 1);
        }
    }
    pub fn finalizers() -> String {
        let ctx = Context::default();
        for _ in 0..100 {
            boa_engine::JsObject::from_proto_and_data(None, Fin);
        }
        boa_gc::force_collect();
        drop(ctx);
        format!("{} of 100 host objects finalized", DROPPED.get())
    }
}

#[cfg(feature = "v8")]
mod engine {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::ffi::c_void;
    use std::rc::Rc;
    use v8::{FunctionCallbackArguments as Args, Local, PinScope, ReturnValue};

    fn host<'a>(a: &Args) -> &'a RefCell<Host> {
        // SAFETY: field 0 holds the `Host` made in `host_calls`, which outlives the calls.
        unsafe { &*a.this().get_aligned_pointer_from_internal_field(0, 0).cast::<RefCell<Host>>() }
    }
    fn num_get(_: &mut PinScope, a: Args, mut rv: ReturnValue) {
        rv.set_double(host(&a).borrow().num);
    }
    fn num_set(s: &mut PinScope, a: Args, _: ReturnValue) {
        host(&a).borrow_mut().num = a.get(0).number_value(s).unwrap_or(f64::NAN);
    }
    fn str_get(s: &mut PinScope, a: Args, mut rv: ReturnValue) {
        rv.set(v8::String::new(s, &host(&a).borrow().text).unwrap().into());
    }
    fn str_set(s: &mut PinScope, a: Args, _: ReturnValue) {
        host(&a).borrow_mut().text = a.get(0).to_rust_string_lossy(s);
    }
    fn add(s: &mut PinScope, a: Args, mut rv: ReturnValue) {
        let (x, y) = (a.get(0).number_value(s).unwrap_or(0.0), a.get(1).number_value(s).unwrap_or(0.0));
        rv.set_double(host(&a).borrow().num + x + y);
    }
    fn now(_: &mut PinScope, _: Args, mut rv: ReturnValue) {
        rv.set_double(now_ms());
    }

    fn with(f: impl for<'s, 'i> FnOnce(&mut PinScope<'s, 'i>)) {
        boa_engine::eng::init_platform();
        let isolate = &mut v8::Isolate::new(Default::default());
        v8::scope!(let scope, isolate);
        let context = v8::Context::new(scope, Default::default());
        let scope = &mut v8::ContextScope::new(scope, context);
        f(scope);
    }

    pub fn host_calls() {
        with(|s| {
            let class = v8::FunctionTemplate::new(s, |_: &mut PinScope, _: Args, _: ReturnValue| {});
            let proto = class.prototype_template(s);
            let (g, t) = (v8::FunctionTemplate::new(s, num_get), v8::FunctionTemplate::new(s, num_set));
            let k = v8::String::new(s, "num").unwrap();
            proto.set_accessor_property(k.into(), Some(g), Some(t), v8::PropertyAttribute::NONE);
            let (g, t) = (v8::FunctionTemplate::new(s, str_get), v8::FunctionTemplate::new(s, str_set));
            let k = v8::String::new(s, "str").unwrap();
            proto.set_accessor_property(k.into(), Some(g), Some(t), v8::PropertyAttribute::NONE);
            let k = v8::String::new(s, "add").unwrap();
            proto.set(k.into(), v8::FunctionTemplate::new(s, add).into());
            let inst = class.instance_template(s);
            inst.set_internal_field_count(1);
            let data = Box::new(RefCell::new(Host { num: 1.0, text: "some-class".into() }));
            let h = inst.new_instance(s).unwrap();
            h.set_aligned_pointer_in_internal_field(0, (&*data as *const RefCell<Host>).cast_mut().cast::<c_void>(), 0);
            let code = v8::String::new(s, LOOPS).unwrap();
            let f = v8::Script::compile(s, code, None).unwrap().run(s).unwrap();
            let f = Local::<v8::Function>::try_from(f).unwrap();
            let now = v8::Function::new(s, now).unwrap();
            let u = v8::undefined(s).into();
            let r = f.call(s, u, &[h.into(), now.into()]).unwrap();
            print(&r.to_rust_string_lossy(s));
        });
    }

    pub fn finalizers() -> String {
        let n = Rc::new(Cell::new(0));
        let m = n.clone();
        with(move |s| {
            let mut weak = Vec::new();
            {
                v8::scope!(let inner, s);
                for _ in 0..100 {
                    let o = v8::Object::new(inner);
                    let m = m.clone();
                    weak.push(v8::Weak::with_guaranteed_finalizer(inner, o, Box::new(move || m.set(m.get() + 1))));
                }
            }
            s.low_memory_notification();
        });
        format!("{} of 100 host objects finalized", n.get())
    }
}

#[cfg(feature = "quickjs")]
mod engine {
    use super::*;
    use rquickjs_sys as q;
    use std::cell::{Cell, RefCell};
    use std::ffi::{c_int, c_void};

    const UNDEFINED: q::JSValue = q::JS_MKVAL(q::JS_TAG_UNDEFINED, 0);
    thread_local! {
        static CLASS: Cell<q::JSClassID> = const { Cell::new(0) };
        static DROPPED: Cell<u32> = const { Cell::new(0) };
    }
    type V = q::JSValue;
    type C = *mut q::JSContext;

    // SAFETY (all callbacks): called by the engine with a live context, `this` and
    // `argc` arguments; `Host` lives as long as its object.
    unsafe fn host<'a>(this: V) -> &'a RefCell<Host> {
        unsafe { &*q::JS_GetOpaque(this, CLASS.get()).cast::<RefCell<Host>>() }
    }
    unsafe fn f64_of(c: C, v: V) -> f64 {
        let mut n = 0.0;
        unsafe { q::JS_ToFloat64(c, &mut n, v) };
        n
    }
    unsafe extern "C" fn num_get(_: C, this: V, _: c_int, _: *mut V) -> V {
        q::JS_NewFloat64(unsafe { host(this) }.borrow().num)
    }
    unsafe extern "C" fn num_set(c: C, this: V, _: c_int, a: *mut V) -> V {
        unsafe { host(this).borrow_mut().num = f64_of(c, *a) };
        UNDEFINED
    }
    unsafe extern "C" fn str_get(c: C, this: V, _: c_int, _: *mut V) -> V {
        unsafe {
            let h = host(this).borrow();
            q::JS_NewStringLen(c, h.text.as_ptr().cast(), h.text.len() as q::size_t)
        }
    }
    unsafe extern "C" fn str_set(c: C, this: V, _: c_int, a: *mut V) -> V {
        unsafe {
            let mut len = 0;
            let p = q::JS_ToCStringLen2(c, &mut len, *a, false);
            host(this).borrow_mut().text = String::from_utf8_lossy(std::slice::from_raw_parts(p.cast::<u8>(), len as usize)).into_owned();
            q::JS_FreeCString(c, p);
        }
        UNDEFINED
    }
    unsafe extern "C" fn add(c: C, this: V, _: c_int, a: *mut V) -> V {
        unsafe { q::JS_NewFloat64(host(this).borrow().num + f64_of(c, *a) + f64_of(c, *a.add(1))) }
    }
    unsafe extern "C" fn now(_: C, _: V, _: c_int, _: *mut V) -> V {
        q::JS_NewFloat64(now_ms())
    }
    unsafe extern "C" fn finalize(_: *mut q::JSRuntime, v: V) {
        let p = unsafe { q::JS_GetOpaque(v, CLASS.get()) }.cast::<RefCell<Host>>();
        if !p.is_null() {
            // SAFETY: made by `Box::into_raw` below.
            drop(unsafe { Box::from_raw(p) });
            DROPPED.set(DROPPED.get() + 1);
        }
    }

    /// A runtime with the `Host` class registered.
    unsafe fn with(f: impl FnOnce(C)) {
        unsafe {
            let rt = boa_engine::eng::new_runtime();
            let mut id = 0;
            q::JS_NewClassID(rt, &mut id);
            CLASS.set(id);
            let def = q::JSClassDef {
                class_name: c"Host".as_ptr(),
                finalizer: Some(finalize),
                gc_mark: None,
                call: None,
                exotic: std::ptr::null_mut(),
            };
            q::JS_NewClass(rt, id, &def);
            let c = q::JS_NewContext(rt);
            f(c);
            q::JS_FreeContext(c);
            q::JS_FreeRuntime(rt);
        }
    }
    unsafe fn new_host(c: C) -> V {
        unsafe {
            let h = q::JS_NewObjectClass(c, CLASS.get());
            let data = Box::new(RefCell::new(Host { num: 1.0, text: "some-class".into() }));
            q::JS_SetOpaque(h, Box::into_raw(data).cast::<c_void>());
            h
        }
    }

    pub fn host_calls() {
        // SAFETY: C API calls on one thread; every owned value is freed or consumed.
        unsafe {
            with(|c| {
                let func = |f: unsafe extern "C" fn(C, V, c_int, *mut V) -> V, n| {
                    q::JS_NewCFunction2(c, Some(f), c"f".as_ptr(), n, q::JSCFunctionEnum_JS_CFUNC_generic, 0)
                };
                let proto = q::JS_NewObject(c);
                let accessor = |name: &std::ffi::CStr, g: V, s: V| {
                    let atom = q::JS_NewAtom(c, name.as_ptr());
                    q::JS_DefinePropertyGetSet(c, proto, atom, g, s, q::JS_PROP_C_W_E as c_int);
                    q::JS_FreeAtom(c, atom);
                };
                accessor(c"num", func(num_get, 0), func(num_set, 1));
                accessor(c"str", func(str_get, 0), func(str_set, 1));
                q::JS_SetPropertyStr(c, proto, c"add".as_ptr(), func(add, 2));
                q::JS_SetClassProto(c, CLASS.get(), proto);
                let h = new_host(c);
                let src = std::ffi::CString::new(LOOPS).unwrap();
                let f = q::JS_Eval(c, src.as_ptr(), LOOPS.len() as q::size_t, c"loops".as_ptr(), q::JS_EVAL_TYPE_GLOBAL as c_int);
                let mut args = [h, func(now, 0)];
                let r = q::JS_Call(c, f, UNDEFINED, 2, args.as_mut_ptr());
                let mut len = 0;
                let p = q::JS_ToCStringLen2(c, &mut len, r, false);
                print(std::str::from_utf8(std::slice::from_raw_parts(p.cast::<u8>(), len as usize)).unwrap());
                q::JS_FreeCString(c, p);
                for v in [args[0], args[1], r, f] {
                    q::JS_FreeValue(c, v);
                }
            })
        }
    }

    pub fn finalizers() -> String {
        // SAFETY: as above.
        unsafe {
            with(|c| {
                for _ in 0..100 {
                    let h = new_host(c);
                    q::JS_FreeValue(c, h);
                }
            })
        }
        format!("{} of 100 host objects finalized (at once, by reference count)", DROPPED.get())
    }
}
