//! The engine interface on Boa (`--features oxide-js/boa`), kept while V8 is being
//! checked against it.

use std::cell::RefCell;
use std::marker::PhantomData;
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use boa_engine::builtins::is_html_dda::IsHTMLDDA;
use boa_engine::builtins::promise::{OperationType, Promise, PromiseState};
use boa_engine::context::HostHooks;
use boa_engine::module::{ModuleLoader, ModuleRequest, Referrer};
use boa_engine::object::ObjectInitializer;
use boa_engine::object::builtins::{JsArray, JsFloat64Array, JsPromise, JsUint8Array};
use boa_engine::property::Attribute;
use boa_engine::{Context, JsError, JsNativeError, JsObject, JsResult, JsString, JsValue, NativeFunction, Source, js_string};

use super::{Error, Loader, Native, Options, Result, Value};

pub(crate) type Pending = JsError;
pub(crate) type Module = boa_engine::Module;
pub(crate) type Script = boa_engine::Script;
pub(crate) type Evaluation = JsPromise;

/// Most values Boa's VM stack may hold (all frames together). YouTube's attestation VM (an
/// `eval`ed interpreter, recursing with large frames) overflowed 1 Mi values.
const VALUE_STACK_LIMIT: usize = 1 << 22;

/// Boa counts loop iterations, not time: about 2^28 take 20 s.
fn iterations(budget: Duration) -> u64 {
    ((budget.as_secs_f64() / 20.0 * (1u64 << 28) as f64) as u64).max(1000)
}

/// Boa can't be stopped from outside.
#[derive(Clone)]
pub(crate) struct Stopper;

impl Stopper {
    pub fn stop(&self) {}
}

pub(crate) struct Engine {
    ctx: Context,
    hooks: Rc<Hooks>,
}

/// Keeps the promises rejected with no handler, for [`Engine::take_rejections`].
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

struct Modules(Option<Rc<dyn Loader>>);

impl ModuleLoader for Modules {
    fn load_imported_module(
        self: Rc<Self>,
        referrer: Referrer,
        request: ModuleRequest,
        context: &RefCell<&mut Context>,
    ) -> impl Future<Output = JsResult<Module>> {
        let from = referrer.path().and_then(Path::to_str).unwrap_or_default().to_owned();
        let found = match &self.0 {
            Some(l) => l.import(&mut Cx::new(&mut context.borrow_mut()), &from, &request.specifier().to_std_string_escaped()),
            None => Err("modules can't be loaded here".into()),
        };
        std::future::ready(found.map_err(|e| JsNativeError::typ().with_message(e).into()))
    }

    fn init_import_meta(self: Rc<Self>, meta: &JsObject, module: &Module, ctx: &mut Context) {
        let url = module.path().and_then(Path::to_str).unwrap_or_default();
        let _ = meta.set(js_string!("url"), JsString::from(url), false, ctx);
    }
}

fn to_js(v: &Value, ctx: &mut Context) -> JsValue {
    match v {
        Value::Undefined => JsValue::undefined(),
        Value::Null => JsValue::null(),
        Value::Bool(b) => JsValue::from(*b),
        Value::Num(n) => JsValue::from(*n),
        Value::Str(s) => JsValue::from(JsString::from(s.as_str())),
        Value::Bytes(b) => JsUint8Array::from_iter(b.iter().copied(), ctx).map_or(JsValue::null(), Into::into),
        Value::List(l) => {
            let items: Vec<JsValue> = l.iter().map(|v| to_js(v, ctx)).collect();
            JsArray::from_iter(items, ctx).into()
        }
    }
}

fn from_js(v: &JsValue) -> Value {
    if v.is_undefined() {
        Value::Undefined
    } else if v.is_null() {
        Value::Null
    } else if let Some(n) = v.as_number() {
        Value::Num(n)
    } else if let Some(s) = v.as_string() {
        Value::Str(s.to_std_string_escaped())
    } else {
        Value::Bool(v.to_boolean())
    }
}

fn error_text(e: &JsValue, ctx: &mut Context) -> String {
    match JsError::from_opaque(e.clone()).try_native(ctx) {
        Ok(n) => n.to_string(),
        Err(_) => e.display().to_string(),
    }
}

fn trampoline(f: Native, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    match f(&mut Call { args: a, ctx, _s: PhantomData }) {
        Ok(v) => Ok(to_js(&v, ctx)),
        Err(Error::Plain(m)) => Err(JsNativeError::error().with_message(m).into()),
        Err(Error::Type(m)) => Err(JsNativeError::typ().with_message(m).into()),
        Err(Error::Range(m)) => Err(JsNativeError::range().with_message(m).into()),
        Err(Error::Pending(e)) => Err(e),
    }
}

impl Engine {
    pub fn new(o: Options) -> Self {
        let hooks = Rc::new(Hooks::default());
        let mut ctx = Context::builder()
            .module_loader(Rc::new(Modules(o.loader)))
            .host_hooks(hooks.clone())
            .build()
            .expect("building a context cannot fail");
        let limits = ctx.runtime_limits_mut();
        limits.set_recursion_limit(4096);
        limits.set_stack_size_limit(VALUE_STACK_LIMIT);
        limits.set_loop_iteration_limit(iterations(o.budget));
        Self { ctx, hooks }
    }

    pub fn stopper(&self) -> Stopper {
        Stopper
    }

    pub fn out_of_memory(&self) -> bool {
        false
    }

    pub fn wake_with(&mut self, _: std::sync::Arc<dyn Fn() + Send + Sync>) {}

    pub fn next_task(&self) -> Option<std::time::Instant> {
        None
    }

    pub fn run_tasks(&mut self, _: std::time::Instant) -> bool {
        false
    }

    pub fn set_budget(&mut self, budget: Duration) {
        self.ctx.runtime_limits_mut().set_loop_iteration_limit(iterations(budget));
    }

    pub fn register(&mut self, object: &str, natives: &[(&str, Native, usize)]) {
        let mut obj = ObjectInitializer::new(&mut self.ctx);
        for &(name, f, len) in natives {
            let f = NativeFunction::from_copy_closure(move |_, a, ctx| trampoline(f, a, ctx));
            obj.function(f, JsString::from(name), len);
        }
        let all = NativeFunction::from_fn_ptr(|_, a, _| {
            Ok(JsObject::from_proto_and_data(a.first().and_then(JsValue::as_object), IsHTMLDDA).into())
        });
        obj.function(all, js_string!("allCollection"), 1);
        let obj = obj.build();
        self.ctx.register_global_property(JsString::from(object), obj, Attribute::all()).expect("registering natives cannot fail");
    }

    pub fn compile(&mut self, src: &str, name: &str) -> Result<Script, String> {
        let s = Script::parse(Source::from_bytes(src).with_path(Path::new(name)), None, &mut self.ctx).map_err(|e| e.to_string())?;
        s.codeblock(&mut self.ctx).map_err(|e| e.to_string())?;
        Ok(s)
    }

    pub fn run(&mut self, script: &Script) -> Result<(), String> {
        script.evaluate(&mut self.ctx).map(|_| ()).map_err(|e| e.to_string())
    }

    pub fn eval_to_string(&mut self, src: &str) -> Result<String, String> {
        let v = self.ctx.eval(Source::from_bytes(src)).map_err(|e| e.to_string())?;
        v.to_string(&mut self.ctx).map(|s| s.to_std_string_escaped()).map_err(|e| e.to_string())
    }

    pub fn eval_to_display(&mut self, src: &str) -> Result<String, String> {
        self.ctx.eval(Source::from_bytes(src)).map(|v| v.display().to_string()).map_err(|e| e.to_string())
    }

    pub fn call(&mut self, name: &str, args: &[Value]) -> Result<Value, String> {
        let args: Vec<JsValue> = args.iter().map(|v| to_js(v, &mut self.ctx)).collect();
        self.call_js(name, &args)
    }

    fn call_js(&mut self, name: &str, args: &[JsValue]) -> Result<Value, String> {
        let f = self.ctx.global_object().get(JsString::from(name), &mut self.ctx).unwrap_or_default();
        let Some(f) = f.as_callable() else { return Ok(Value::Undefined) };
        f.call(&JsValue::undefined(), args, &mut self.ctx).map(|v| from_js(&v)).map_err(|e| e.to_string())
    }

    pub fn run_jobs(&mut self) -> Result<(), String> {
        self.ctx.run_jobs().map_err(|e| e.to_string())
    }

    pub fn notify_rejections(&mut self, handler: &str) -> Option<Vec<String>> {
        let rejected = std::mem::take(&mut *self.hooks.rejected.borrow_mut());
        if rejected.is_empty() {
            return None;
        }
        let mut errors = Vec::new();
        for p in rejected {
            let PromiseState::Rejected(reason) = JsPromise::from(p.clone()).state() else { continue };
            if let Err(e) = self.call_js(handler, &[p.upcast().into(), reason]) {
                errors.push(e);
            }
        }
        Some(errors)
    }

    pub fn compile_module(&mut self, src: &str, url: &str) -> Result<Module, String> {
        Cx::new(&mut self.ctx).compile_module(src, url)
    }

    pub fn load_module(&mut self, m: &Module) -> Result<(), String> {
        let promise = m.load(&mut self.ctx);
        self.mark_handled(&promise);
        let _ = self.ctx.run_jobs();
        match promise.state() {
            PromiseState::Fulfilled(_) => Ok(()),
            PromiseState::Rejected(e) => Err(error_text(&e, &mut self.ctx)),
            PromiseState::Pending => Err("the module graph is still loading".into()),
        }
    }

    pub fn evaluate_module(&mut self, m: &Module) -> Result<Evaluation, String> {
        let p = m.link(&mut self.ctx).and_then(|()| m.evaluate(&mut self.ctx)).map_err(|e| e.to_string())?;
        self.mark_handled(&p);
        Ok(p)
    }

    pub fn rejection(&mut self, p: &Evaluation) -> Option<String> {
        match p.state() {
            PromiseState::Rejected(e) => Some(e.display().to_string()),
            _ => None,
        }
    }

    fn mark_handled(&mut self, promise: &JsPromise) {
        let noop = NativeFunction::from_fn_ptr(|_, _, _| Ok(JsValue::undefined())).to_js_function(self.ctx.realm());
        let _ = promise.catch(noop, &mut self.ctx);
    }
}

pub(crate) struct Cx<'a, 's, 'i> {
    ctx: &'a mut Context,
    _s: PhantomData<(&'s (), &'i ())>,
}

impl<'a> Cx<'a, '_, '_> {
    fn new(ctx: &'a mut Context) -> Self {
        Self { ctx, _s: PhantomData }
    }

    pub fn compile_module(&mut self, src: &str, url: &str) -> Result<Module, String> {
        Module::parse(Source::from_bytes(src).with_path(Path::new(url)), None, self.ctx).map_err(|e| e.to_string())
    }

    pub fn json_strings(&mut self, json: &str, key: &str) -> Vec<(String, String)> {
        let ctx = &mut *self.ctx;
        let mut read = || -> Option<Vec<(String, String)>> {
            let parse = ctx.global_object().get(js_string!("JSON"), ctx).ok()?.as_object()?.get(js_string!("parse"), ctx).ok()?;
            let map = parse.as_callable()?.call(&JsValue::undefined(), &[JsValue::from(JsString::from(json))], ctx).ok()?;
            let map = map.as_object()?.get(JsString::from(key), ctx).ok()?.as_object()?;
            let mut out = Vec::new();
            for k in map.own_property_keys(ctx).ok()? {
                let name = k.to_string();
                if let Some(v) = map.get(k, ctx).ok()?.as_string() {
                    out.push((name, v.to_std_string_escaped()));
                }
            }
            Some(out)
        };
        read().unwrap_or_default()
    }

    pub fn blocking<R>(&mut self, f: impl FnOnce() -> R) -> R {
        f()
    }
}

pub(crate) struct Call<'a, 's, 'i> {
    args: &'a [JsValue],
    ctx: &'a mut Context,
    _s: PhantomData<(&'s (), &'i ())>,
}

impl Call<'_, '_, '_> {
    fn present(&self, i: usize) -> Option<&JsValue> {
        self.args.get(i).filter(|v| !v.is_undefined() && !v.is_null())
    }

    pub fn opt_str(&mut self, i: usize) -> Result<Option<String>> {
        let Some(v) = self.present(i).cloned() else { return Ok(None) };
        Ok(Some(v.to_string(self.ctx).map_err(Error::Pending)?.to_std_string_escaped()))
    }

    /// Whether argument `i` is missing, `undefined` or `null`.
    pub fn is_nullish(&self, i: usize) -> bool {
        self.present(i).is_none()
    }

    /// Argument `i` if it is a number (no conversion).
    pub fn num(&self, i: usize) -> Option<f64> {
        self.args.get(i)?.as_number()
    }

    pub fn number(&mut self, i: usize) -> Result<Option<f64>> {
        self.args.get(i).cloned().map(|v| v.to_number(self.ctx).map_err(Error::Pending)).transpose()
    }

    pub fn truthy(&self, i: usize) -> bool {
        self.args.get(i).is_some_and(JsValue::to_boolean)
    }

    pub fn bytes(&mut self, i: usize) -> Result<Option<Vec<u8>>> {
        let Some(o) = self.args.get(i).and_then(JsValue::as_object) else { return Ok(None) };
        let a = JsUint8Array::from_object(o.clone()).map_err(|_| Error::Type("not a Uint8Array".into()))?;
        a.to_vec(self.ctx).map(Some).map_err(Error::Pending)
    }

    pub fn nums(&mut self, i: usize) -> Result<Vec<f64>> {
        let Some(o) = self.args.get(i).and_then(JsValue::as_object) else { return Ok(Vec::new()) };
        if let Ok(a) = JsFloat64Array::from_object(o.clone()) {
            return Ok(a.iter(self.ctx).collect());
        }
        self.items(&o, |v, ctx| v.to_number(ctx))
    }

    pub fn strs(&mut self, i: usize) -> Result<Vec<String>> {
        let Some(o) = self.args.get(i).and_then(JsValue::as_object) else { return Ok(Vec::new()) };
        self.items(&o, |v, ctx| Ok(v.to_string(ctx)?.to_std_string_escaped()))
    }

    fn items<T>(&mut self, o: &JsObject, f: impl Fn(JsValue, &mut Context) -> JsResult<T>) -> Result<Vec<T>> {
        let mut read = || {
            let a = JsArray::from_object(o.clone())?;
            let n = a.length(self.ctx)?.min(super::MAX_ITEMS as u64);
            (0..n).map(|i| a.get(i, self.ctx).and_then(|v| f(v, self.ctx))).collect::<JsResult<Vec<T>>>()
        };
        read().map_err(Error::Pending)
    }

    pub fn run_script(&mut self, src: &str, name: &str) -> Result<()> {
        let script = Script::parse(Source::from_bytes(src).with_path(Path::new(name)), None, self.ctx).map_err(Error::Pending)?;
        script.evaluate(self.ctx).map(|_| ()).map_err(Error::Pending)
    }

    pub fn blocking<R>(&mut self, f: impl FnOnce() -> R) -> R {
        f()
    }
}
