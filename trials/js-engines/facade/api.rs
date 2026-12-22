//! The part of `boa_engine` 0.22's API that `oxide-js` uses, over another engine.
//!
//! `oxide-js` compiles against this crate unmodified, so the real browser runs on V8 or
//! QuickJS-ng for the trial. Shared by `facade-v8` and `facade-quickjs`; each provides
//! `mod eng` with the engine-specific half. **Trial code, not a migration:** values cross
//! as owned Rust values and object handles, which costs more than the engines' own handle
//! types would, and lone surrogates in strings become U+FFFD.

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::fmt;
use std::future::Future;
use std::marker::PhantomData;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use crate::eng;

pub type JsResult<T> = Result<T, JsError>;

// ----------------------------------------------------------------------------- strings

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct JsString(pub(crate) Rc<str>);

impl JsString {
    pub fn to_std_string_escaped(&self) -> String {
        self.0.to_string()
    }
}
impl From<&str> for JsString {
    fn from(v: &str) -> Self {
        Self(v.into())
    }
}
impl From<String> for JsString {
    fn from(v: String) -> Self {
        Self(v.into())
    }
}

#[macro_export]
macro_rules! js_string {
    ($s:expr) => {
        $crate::JsString::from($s)
    };
}

// ------------------------------------------------------------------------------ values

#[derive(Clone, Debug, Default)]
pub enum JsValue {
    #[default]
    Undefined,
    Null,
    Bool(bool),
    Num(f64),
    Str(JsString),
    Obj(JsObject),
}

/// Displays a value roughly as Boa's `display()` does (strings quoted).
pub struct Display(String);
impl fmt::Display for Display {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl JsValue {
    pub fn undefined() -> Self {
        Self::Undefined
    }
    pub fn null() -> Self {
        Self::Null
    }
    pub fn is_undefined(&self) -> bool {
        matches!(self, Self::Undefined)
    }
    pub fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }
    pub fn is_number(&self) -> bool {
        matches!(self, Self::Num(_))
    }
    pub fn as_number(&self) -> Option<f64> {
        if let Self::Num(n) = self { Some(*n) } else { None }
    }
    pub fn as_string(&self) -> Option<JsString> {
        if let Self::Str(s) = self { Some(s.clone()) } else { None }
    }
    pub fn as_object(&self) -> Option<JsObject> {
        if let Self::Obj(o) = self { Some(o.clone()) } else { None }
    }
    pub fn as_callable(&self) -> Option<JsObject> {
        self.as_object().filter(|o| eng::is_callable(&o.h))
    }
    pub fn to_boolean(&self) -> bool {
        match self {
            Self::Undefined | Self::Null => false,
            Self::Bool(b) => *b,
            Self::Num(n) => *n != 0.0 && !n.is_nan(),
            Self::Str(s) => !s.0.is_empty(),
            Self::Obj(_) => true,
        }
    }
    pub fn to_string(&self, _: &mut Context) -> JsResult<JsString> {
        match self {
            Self::Str(s) => Ok(s.clone()),
            Self::Undefined => Ok("undefined".into()),
            Self::Null => Ok("null".into()),
            Self::Bool(b) => Ok((if *b { "true" } else { "false" }).into()),
            _ => eng::to_string(self).map(JsString::from),
        }
    }
    pub fn to_number(&self, _: &mut Context) -> JsResult<f64> {
        match self {
            Self::Num(n) => Ok(*n),
            Self::Undefined => Ok(f64::NAN),
            Self::Null => Ok(0.0),
            Self::Bool(b) => Ok(*b as u8 as f64),
            _ => eng::to_number(self),
        }
    }
    pub fn display(&self) -> Display {
        Display(match self {
            Self::Str(s) => format!("{:?}", s.0),
            Self::Obj(o) if eng::is_array(&o.h) => {
                eng::to_string(self).map_or_else(|e| e.to_string(), |s| format!("[ {} ]", s.replace(',', ", ")))
            }
            v => eng::to_string(v).unwrap_or_else(|e| e.to_string()),
        })
    }
}

macro_rules! from_num {
    ($($t:ty),*) => {$(
        impl From<$t> for JsValue {
            fn from(v: $t) -> Self { Self::Num(v as f64) }
        }
    )*};
}
from_num!(f64, f32, i32, u32, u16, u8, u64, usize);
impl From<bool> for JsValue {
    fn from(v: bool) -> Self {
        Self::Bool(v)
    }
}
impl From<JsString> for JsValue {
    fn from(v: JsString) -> Self {
        Self::Str(v)
    }
}
impl<T> From<JsObject<T>> for JsValue {
    fn from(v: JsObject<T>) -> Self {
        Self::Obj(v.upcast())
    }
}

// ----------------------------------------------------------------------------- objects

#[derive(Debug)]
pub struct Erased;

#[derive(Debug)]
pub struct JsObject<T = Erased> {
    pub(crate) h: eng::Handle,
    kind: PhantomData<T>,
}
impl<T> Clone for JsObject<T> {
    fn clone(&self) -> Self {
        Self::new(self.h.clone())
    }
}

#[derive(Clone, Debug)]
pub enum PropertyKey {
    Str(JsString),
    Index(u32),
}
impl From<JsString> for PropertyKey {
    fn from(v: JsString) -> Self {
        Self::Str(v)
    }
}
impl From<u32> for PropertyKey {
    fn from(v: u32) -> Self {
        Self::Index(v)
    }
}
impl From<u64> for PropertyKey {
    fn from(v: u64) -> Self {
        Self::Index(v as u32)
    }
}
impl fmt::Display for PropertyKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Str(s) => f.write_str(&s.0),
            Self::Index(i) => write!(f, "{i}"),
        }
    }
}

impl<T> JsObject<T> {
    pub(crate) fn new(h: eng::Handle) -> Self {
        Self { h, kind: PhantomData }
    }
    pub fn upcast(self) -> JsObject {
        JsObject::new(self.h)
    }
    pub fn equals(a: &Self, b: &Self) -> bool {
        eng::same(&a.h, &b.h)
    }
}
impl JsObject {
    /// Only `IsHTMLDDA` data is used (`document.all`).
    pub fn from_proto_and_data(proto: Option<JsObject>, _: builtins::is_html_dda::IsHTMLDDA) -> Self {
        Self::new(eng::html_dda(proto.as_ref().map(|p| &p.h)))
    }
    pub fn get(&self, key: impl Into<PropertyKey>, _: &mut Context) -> JsResult<JsValue> {
        eng::get(&self.h, &key.into())
    }
    pub fn set(&self, key: impl Into<PropertyKey>, v: impl Into<JsValue>, _throw: bool, _: &mut Context) -> JsResult<bool> {
        eng::set(&self.h, &key.into(), &v.into()).map(|()| true)
    }
    pub fn call(&self, this: &JsValue, args: &[JsValue], _: &mut Context) -> JsResult<JsValue> {
        eng::call(&self.h, this, args)
    }
    pub fn own_property_keys(&self, _: &mut Context) -> JsResult<Vec<PropertyKey>> {
        Ok(eng::own_keys(&self.h)?.into_iter().map(|k| PropertyKey::Str(k.into())).collect())
    }
}

// ------------------------------------------------------------------------------ errors

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    Error,
    Type,
    Range,
}

#[derive(Clone, Debug)]
pub struct JsNativeError {
    pub(crate) kind: ErrorKind,
    pub(crate) message: Cow<'static, str>,
}
impl JsNativeError {
    pub fn typ() -> Self {
        Self { kind: ErrorKind::Type, message: "".into() }
    }
    pub fn range() -> Self {
        Self { kind: ErrorKind::Range, message: "".into() }
    }
    pub fn error() -> Self {
        Self { kind: ErrorKind::Error, message: "".into() }
    }
    pub fn with_message(mut self, m: impl Into<Cow<'static, str>>) -> Self {
        self.message = m.into();
        self
    }
}
impl fmt::Display for JsNativeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let k = match self.kind {
            ErrorKind::Error => "Error",
            ErrorKind::Type => "TypeError",
            ErrorKind::Range => "RangeError",
        };
        write!(f, "{k}: {}", self.message)
    }
}

#[derive(Clone, Debug)]
pub enum JsError {
    Native(JsNativeError),
    /// A thrown value and its text (made when it was caught).
    Thrown(JsValue, String),
    /// The engine stopped the script (runaway loop); scripts can't catch it.
    Stopped,
}
impl JsError {
    pub fn from_opaque(v: JsValue) -> Self {
        let text = eng::to_string(&v).unwrap_or_else(|_| "exception".into());
        Self::Thrown(v, text)
    }
    pub fn try_native(&self, _: &mut Context) -> Result<JsNativeError, JsError> {
        match self {
            Self::Native(n) => Ok(n.clone()),
            e => Err(e.clone()),
        }
    }
}
impl From<JsNativeError> for JsError {
    fn from(e: JsNativeError) -> Self {
        Self::Native(e)
    }
}
impl fmt::Display for JsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Native(n) => n.fmt(f),
            Self::Thrown(_, t) => f.write_str(t),
            Self::Stopped => f.write_str("RuntimeLimit: Maximum loop iteration limit exceeded (script stopped)"),
        }
    }
}
impl std::error::Error for JsError {}

// ------------------------------------------------------------------------------ source

pub struct Source<'a> {
    pub(crate) text: &'a [u8],
    pub(crate) path: Option<PathBuf>,
}
impl<'a> Source<'a> {
    pub fn from_bytes<T: AsRef<[u8]> + ?Sized>(b: &'a T) -> Self {
        Self { text: b.as_ref(), path: None }
    }
    pub fn with_path(mut self, p: &Path) -> Self {
        self.path = Some(p.into());
        self
    }
}

pub struct Realm;

pub struct Script(eng::Script);
impl Script {
    pub fn parse(src: Source<'_>, _: Option<Realm>, _: &mut Context) -> JsResult<Self> {
        let name = src.path.as_deref().and_then(Path::to_str).unwrap_or("script");
        eng::compile(src.text, name).map(Self)
    }
    /// Both engines compile while parsing (functions lazily).
    pub fn codeblock(&self, _: &mut Context) -> JsResult<()> {
        Ok(())
    }
    pub fn evaluate(&self, _: &mut Context) -> JsResult<JsValue> {
        eng::run(&self.0)
    }
}

// ----------------------------------------------------------------------------- context

#[derive(Clone, Debug)]
pub struct RuntimeLimits {
    pub(crate) loop_iterations: Cell<u64>,
}
impl RuntimeLimits {
    /// The engines limit the native stack instead (`eng::STACK_BYTES`).
    pub fn set_recursion_limit(&mut self, _: usize) {}
    pub fn set_stack_size_limit(&mut self, _: usize) {}
    /// Neither engine counts iterations: the limit becomes a time budget, at the rate
    /// `oxide-js` documents for Boa (2^28 iterations ≈ 20 s), at least 200 ms.
    pub fn set_loop_iteration_limit(&mut self, n: u64) {
        self.loop_iterations.set(n);
        eng::set_time_budget(((n as f64 / (1u64 << 28) as f64 * 20_000.0) as u64).max(200));
    }
}

/// The page's engine. One per thread (as in `oxide-js`): the engine half finds it
/// through a thread local, so a `Context` is only a token.
pub struct Context {
    owned: bool,
    limits: RuntimeLimits,
}
impl Default for Context {
    fn default() -> Self {
        Self::builder().build().expect("context")
    }
}
impl Drop for Context {
    fn drop(&mut self) {
        if self.owned {
            HOST.take();
            eng::shutdown();
        }
    }
}

/// The host hooks and module loader of this thread's context.
#[derive(Clone, Default)]
pub(crate) struct Host {
    pub hooks: Option<Rc<dyn context::HostHooks>>,
    pub loader: Option<Rc<dyn DynLoader>>,
}
thread_local! {
    static HOST: RefCell<Host> = RefCell::default();
}
pub(crate) fn host() -> Host {
    HOST.with_borrow(Clone::clone)
}

#[derive(Default)]
pub struct ContextBuilder(Host);
impl ContextBuilder {
    pub fn module_loader<L: module::ModuleLoader + 'static>(mut self, l: Rc<L>) -> Self {
        self.0.loader = Some(Rc::new(LoaderBox(l)));
        self
    }
    pub fn host_hooks<H: context::HostHooks + 'static>(mut self, h: Rc<H>) -> Self {
        self.0.hooks = Some(h);
        self
    }
    pub fn build(self) -> JsResult<Context> {
        HOST.set(self.0);
        eng::start();
        Ok(Context { owned: true, limits: RuntimeLimits { loop_iterations: Cell::new(u64::MAX) } })
    }
}

impl Context {
    pub fn builder() -> ContextBuilder {
        ContextBuilder::default()
    }
    /// The context as seen from an engine callback.
    pub(crate) fn borrowed() -> Self {
        Self { owned: false, limits: RuntimeLimits { loop_iterations: Cell::new(0) } }
    }
    pub fn runtime_limits_mut(&mut self) -> &mut RuntimeLimits {
        &mut self.limits
    }
    pub fn eval(&mut self, src: Source<'_>) -> JsResult<JsValue> {
        Script::parse(src, None, self)?.evaluate(self)
    }
    pub fn run_jobs(&mut self) -> JsResult<()> {
        eng::run_jobs()
    }
    pub fn global_object(&self) -> JsObject {
        JsObject::new(eng::global())
    }
    pub fn realm(&self) -> &Realm {
        &Realm
    }
    pub fn register_global_property(&mut self, k: JsString, v: impl Into<JsValue>, _: property::Attribute) -> JsResult<()> {
        eng::set(&eng::global(), &PropertyKey::Str(k), &v.into())
    }
}

// --------------------------------------------------------------------------- functions

pub mod native_function {
    use super::*;
    pub type NativeFunctionPointer = fn(&JsValue, &[JsValue], &mut Context) -> JsResult<JsValue>;

    #[derive(Clone, Copy)]
    pub struct NativeFunction(pub(crate) NativeFunctionPointer);
    impl NativeFunction {
        pub fn from_fn_ptr(f: NativeFunctionPointer) -> Self {
            Self(f)
        }
        pub fn to_js_function(self, _: &Realm) -> JsObject {
            JsObject::new(eng::function(self.0, "", 0))
        }
    }
}
pub use native_function::NativeFunction;

pub mod property {
    pub struct Attribute;
    impl Attribute {
        pub fn all() -> Self {
            Self
        }
    }
}

pub mod object {
    pub use super::JsObject;
    use super::*;

    pub struct ObjectInitializer(eng::Handle);
    impl ObjectInitializer {
        pub fn new(_: &mut Context) -> Self {
            Self(eng::object())
        }
        pub fn function(&mut self, f: NativeFunction, name: JsString, len: usize) -> &mut Self {
            let func = JsObject::<Erased>::new(eng::function(f.0, &name.0, len));
            let _ = eng::set(&self.0, &PropertyKey::Str(name), &func.into());
            self
        }
        pub fn build(self) -> JsObject {
            JsObject::new(self.0)
        }
    }
    // `obj.build()` is called on a value whose `function` calls borrowed it mutably.

    pub mod builtins {
        use super::super::*;
        use crate::builtins::promise::{Promise, PromiseState};

        pub struct JsArray(JsObject);
        impl JsArray {
            pub fn from_iter(items: impl IntoIterator<Item = JsValue>, _: &mut Context) -> Self {
                let items: Vec<JsValue> = items.into_iter().collect();
                Self(JsObject::new(eng::array(&items)))
            }
            pub fn from_object(o: JsObject) -> JsResult<Self> {
                if eng::is_array(&o.h) { Ok(Self(o)) } else { Err(JsNativeError::typ().with_message("object is not an Array").into()) }
            }
            pub fn length(&self, _: &mut Context) -> JsResult<u64> {
                Ok(eng::get(&self.0.h, &PropertyKey::Str("length".into()))?.as_number().unwrap_or(0.0) as u64)
            }
            pub fn get(&self, i: impl Into<PropertyKey>, ctx: &mut Context) -> JsResult<JsValue> {
                self.0.get(i, ctx)
            }
        }
        impl From<JsArray> for JsValue {
            fn from(a: JsArray) -> Self {
                a.0.into()
            }
        }

        pub struct JsUint8Array(JsObject);
        impl JsUint8Array {
            pub fn from_iter(bytes: impl IntoIterator<Item = u8>, _: &mut Context) -> JsResult<Self> {
                let v: Vec<u8> = bytes.into_iter().collect();
                Ok(Self(JsObject::new(eng::bytes(&v))))
            }
            pub fn from_object(o: JsObject) -> JsResult<Self> {
                match eng::typed_kind(&o.h) {
                    Some(eng::Typed::U8) => Ok(Self(o)),
                    _ => Err(JsNativeError::typ().with_message("object is not a Uint8Array").into()),
                }
            }
            pub fn to_vec(&self, _: &mut Context) -> JsResult<Vec<u8>> {
                Ok(eng::view_bytes(&self.0.h))
            }
        }
        impl From<JsUint8Array> for JsValue {
            fn from(a: JsUint8Array) -> Self {
                a.0.into()
            }
        }

        pub struct JsFloat64Array(JsObject);
        impl JsFloat64Array {
            pub fn from_object(o: JsObject) -> JsResult<Self> {
                match eng::typed_kind(&o.h) {
                    Some(eng::Typed::F64) => Ok(Self(o)),
                    _ => Err(JsNativeError::typ().with_message("object is not a Float64Array").into()),
                }
            }
            pub fn iter(&self, _: &mut Context) -> impl Iterator<Item = f64> + use<> {
                let b = eng::view_bytes(&self.0.h);
                (0..b.len() / 8).map(move |i| f64::from_le_bytes(b[i * 8..i * 8 + 8].try_into().unwrap()))
            }
        }

        #[derive(Clone)]
        pub struct JsPromise(JsObject<Promise>);
        impl From<JsObject<Promise>> for JsPromise {
            fn from(o: JsObject<Promise>) -> Self {
                Self(o)
            }
        }
        impl JsPromise {
            pub(crate) fn from_handle(h: eng::Handle) -> Self {
                Self(JsObject::new(h))
            }
            pub fn state(&self) -> PromiseState {
                eng::promise_state(&self.0.h)
            }
            /// Only used to mark a promise handled.
            pub fn catch(&self, _: JsObject, _: &mut Context) -> JsResult<()> {
                eng::mark_handled(&self.0.h);
                Ok(())
            }
        }
    }
}

pub mod builtins {
    pub mod is_html_dda {
        pub struct IsHTMLDDA;
    }
    pub mod promise {
        use super::super::JsValue;
        #[derive(Debug)]
        pub struct Promise;
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum OperationType {
            Reject,
            Handle,
        }
        #[derive(Debug, Clone)]
        pub enum PromiseState {
            Pending,
            Fulfilled(JsValue),
            Rejected(JsValue),
        }
    }
}

pub mod context {
    use super::builtins::promise::{OperationType, Promise};
    use super::{Context, JsObject};
    pub trait HostHooks {
        fn promise_rejection_tracker(&self, _: &JsObject<Promise>, _: OperationType, _: &mut Context) {}
    }
}

// ----------------------------------------------------------------------------- modules

pub mod module {
    pub use super::Module;
    use super::*;

    /// The importing module (its path), or a script.
    pub struct Referrer(pub(crate) Option<PathBuf>);
    impl Referrer {
        pub fn path(&self) -> Option<&Path> {
            self.0.as_deref()
        }
    }
    pub struct ModuleRequest(pub(crate) JsString);
    impl ModuleRequest {
        pub fn specifier(&self) -> &JsString {
            &self.0
        }
    }
    pub trait ModuleLoader {
        fn load_imported_module(
            self: Rc<Self>,
            referrer: Referrer,
            request: ModuleRequest,
            context: &RefCell<&mut Context>,
        ) -> impl Future<Output = JsResult<Module>>;
        fn init_import_meta(self: Rc<Self>, _: &JsObject, _: &Module, _: &mut Context) {}
    }
}

#[derive(Clone)]
pub struct Module(pub(crate) eng::Module);
impl Module {
    pub fn parse(src: Source<'_>, _: Option<Realm>, _: &mut Context) -> JsResult<Self> {
        let path = src.path.unwrap_or_default();
        eng::module_parse(src.text, path).map(Self)
    }
    pub fn path(&self) -> Option<&Path> {
        Some(self.0.path())
    }
    /// Asks the loader for the whole graph; the promise is already settled.
    pub fn load(&self, _: &mut Context) -> object::builtins::JsPromise {
        object::builtins::JsPromise::from_handle(eng::settled(eng::module_load(self)))
    }
    pub fn link(&self, _: &mut Context) -> JsResult<()> {
        eng::module_link(self)
    }
    pub fn evaluate(&self, _: &mut Context) -> JsResult<object::builtins::JsPromise> {
        eng::module_evaluate(self).map(object::builtins::JsPromise::from_handle)
    }
}

/// `ModuleLoader` returns `impl Future`, so it isn't object safe; Oxide's loader always
/// answers at once.
pub(crate) trait DynLoader {
    fn load(&self, referrer: Option<PathBuf>, spec: &str) -> JsResult<Module>;
    fn meta(&self, meta: JsObject, m: &Module);
}
struct LoaderBox<L>(Rc<L>);
impl<L: module::ModuleLoader> DynLoader for LoaderBox<L> {
    fn load(&self, referrer: Option<PathBuf>, spec: &str) -> JsResult<Module> {
        let mut ctx = Context::borrowed();
        let cell = RefCell::new(&mut ctx);
        let fut = self.0.clone().load_imported_module(module::Referrer(referrer), module::ModuleRequest(spec.into()), &cell);
        let mut fut = std::pin::pin!(fut);
        match fut.as_mut().poll(&mut std::task::Context::from_waker(std::task::Waker::noop())) {
            std::task::Poll::Ready(r) => r,
            std::task::Poll::Pending => Err(JsNativeError::error().with_message("module loader is not synchronous").into()),
        }
    }
    fn meta(&self, meta: JsObject, m: &Module) {
        self.0.clone().init_import_meta(&meta, m, &mut Context::borrowed());
    }
}
pub(crate) fn load_import(referrer: Option<PathBuf>, spec: &str) -> JsResult<Module> {
    match host().loader {
        Some(l) => l.load(referrer, spec),
        None => Err(JsNativeError::typ().with_message("no module loader").into()),
    }
}
/// Reports a promise's rejection (or its late handling) to the host hooks.
pub(crate) fn rejection(h: eng::Handle, op: builtins::promise::OperationType) {
    if let Some(hooks) = host().hooks {
        hooks.promise_rejection_tracker(&JsObject::new(h), op, &mut Context::borrowed());
    }
}
