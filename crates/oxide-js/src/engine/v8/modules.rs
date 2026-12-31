//! ES modules on V8: compiling, loading a graph through the [`Loader`], and `import()`.
//!
//! A module's name (its script origin) is its URL.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use v8::{Global, Local, PinScope};

use super::super::Result;
use super::code::compile_with;
use super::{Cx, Engine, InRealm, caught, error_text, origin, shared, string};

struct Data {
    url: String,
    module: Global<v8::Module>,
    /// Its imports by specifier, once [`load`] found them.
    imports: RefCell<HashMap<String, Module>>,
}

/// A compiled module.
#[derive(Clone)]
pub(crate) struct Module(Rc<Data>);

/// The promise an `import()` has given its script.
pub(crate) struct Import(Global<v8::PromiseResolver>);

/// A running (or finished) module: the promise of its completion.
pub(crate) type Evaluation = Global<v8::Promise>;

impl Cx<'_, '_, '_> {
    pub fn compile_module(&mut self, src: &str, kept: Option<&[u8]>, url: &str) -> Result<Module, String> {
        let limits = shared(self.scope).limits.clone();
        limits.exempt(|| {
            v8::tc_scope!(let tc, &mut *self.scope);
            compile(tc, src, kept, url).ok_or_else(|| caught(tc))
        })
    }
}

fn compile(scope: &mut PinScope, src: &str, kept: Option<&[u8]>, url: &str) -> Option<Module> {
    let origin = origin(scope, url, true);
    let m =
        compile_with(scope, src, kept, &origin, |scope, source, how, why| v8::script_compiler::compile_module2(scope, source, how, why))?;
    let module = Module(Rc::new(Data { url: url.into(), module: Global::new(scope, m), imports: RefCell::default() }));
    shared(scope).modules.borrow_mut().entry(m.get_identity_hash().get()).or_default().push(module.clone());
    Some(module)
}

/// The [`Module`] V8 means by `m`.
fn find(scope: &PinScope, m: Local<v8::Module>) -> Option<Module> {
    let shared = shared(scope);
    let modules = shared.modules.borrow();
    modules.get(&m.get_identity_hash().get())?.iter().find(|c| Local::new(scope, &c.0.module) == m).cloned()
}

/// Asks the loader for everything `root` imports, directly or not. After a failure the
/// rest of the graph is still asked for, so the host can fetch siblings in parallel.
fn load(scope: &mut PinScope, root: &Module) -> Result<(), String> {
    let shared = shared(scope);
    let (mut todo, mut seen, mut result) = (vec![root.clone()], HashSet::new(), Ok(()));
    while let Some(m) = todo.pop() {
        if !seen.insert(Rc::as_ptr(&m.0)) {
            continue;
        }
        let requests = Local::new(scope, &m.0.module).get_module_requests();
        for i in 0..requests.length() {
            let Some(r) = requests.get(scope, i).and_then(|r| Local::<v8::ModuleRequest>::try_from(r).ok()) else { continue };
            let spec = r.get_specifier().to_rust_string_lossy(scope);
            let known = m.0.imports.borrow().get(&spec).cloned();
            let found = match (known, &shared.loader) {
                (Some(k), _) => Ok(k),
                (None, Some(l)) => l.import(&mut Cx { scope }, &m.0.url, &spec),
                (None, None) => Err("modules can't be loaded here".into()),
            };
            match found {
                Ok(d) => {
                    m.0.imports.borrow_mut().insert(spec, d.clone());
                    todo.push(d);
                }
                Err(e) => result = result.and(Err(e)),
            }
        }
    }
    result
}

fn resolve<'s>(
    context: Local<'s, v8::Context>,
    spec: Local<'s, v8::String>,
    _: Local<'s, v8::FixedArray>,
    referrer: Local<'s, v8::Module>,
) -> Option<Local<'s, v8::Module>> {
    v8::callback_scope!(unsafe scope, context);
    let from = find(scope, referrer)?;
    let found = from.0.imports.borrow().get(&spec.to_rust_string_lossy(scope)).cloned()?;
    Some(Local::new(scope, &found.0.module))
}

/// Links and starts a loaded module.
fn evaluate<'s>(scope: &mut PinScope<'s, '_>, m: &Module) -> Option<Local<'s, v8::Promise>> {
    let m = Local::new(scope, &m.0.module);
    m.instantiate_module(scope, resolve)?;
    Local::<v8::Promise>::try_from(m.evaluate(scope)?).ok()
}

impl Engine {
    pub fn compile_module(&mut self, src: &str, kept: Option<&[u8]>, url: &str) -> Result<Module, String> {
        self.enter(|scope| Cx { scope }.compile_module(src, kept, url))
    }

    /// Finds everything `m` imports, directly or not. After an error it can be called again.
    pub fn load_module(&mut self, m: &Module) -> Result<(), String> {
        self.enter(|scope| load(scope, m))
    }

    /// Links and runs a loaded module.
    pub fn evaluate_module(&mut self, m: &Module) -> Result<Evaluation, String> {
        self.attempt(|scope| {
            let p = evaluate(scope, m)?;
            // Its failure is the caller's to report.
            p.mark_as_handled();
            Some(Global::new(scope, p))
        })
    }

    /// What the module threw, if it failed.
    pub fn rejection(&mut self, e: &Evaluation) -> Option<String> {
        self.enter(|scope| {
            let p = Local::new(scope, e);
            (p.state() == v8::PromiseState::Rejected).then(|| {
                let reason = p.result(scope);
                error_text(scope, reason)
            })
        })
    }
}

/// Starts a loaded module: a promise of its namespace, or what it is rejected with. `None`:
/// the script was stopped.
fn start<'s>(scope: &mut PinScope<'s, '_>, m: &Module) -> Option<Result<Local<'s, v8::Promise>, Local<'s, v8::Value>>> {
    let started = {
        v8::tc_scope!(let tc, scope);
        match evaluate(tc, m) {
            Some(p) => Ok(Global::new(tc, p)),
            // Being stopped isn't an exception the page may see.
            None if tc.has_terminated() => return None,
            None => Err(tc.exception().map(|e| Global::new(tc, e))),
        }
    };
    Some(match started {
        Ok(p) => {
            let namespace = Local::new(scope, &m.0.module).get_module_namespace();
            let give = v8::Function::builder(|_: &mut PinScope, a: v8::FunctionCallbackArguments, mut rv: v8::ReturnValue| {
                rv.set(a.data());
            });
            let give = give.data(namespace).build(scope)?;
            Ok(Local::new(scope, &p).then(scope, give)?)
        }
        Err(Some(e)) => Err(Local::new(scope, &e)),
        Err(None) => Err(v8::undefined(scope).into()),
    })
}

fn type_error<'s>(scope: &mut PinScope<'s, '_>, message: &str) -> Local<'s, v8::Value> {
    let message = string(scope, message);
    v8::Exception::type_error(scope, message)
}

impl Engine {
    /// Settles an `import()`, whose modules are there now (or won't be).
    pub fn finish_import(&mut self, import: &Import, loaded: Result<Module, String>) {
        let _ = self.attempt(|scope| {
            let outcome = match loaded {
                Ok(m) => start(scope, &m)?,
                Err(e) => Err(type_error(scope, &e)),
            };
            let promise = Local::new(scope, &import.0);
            match outcome {
                Ok(p) => promise.resolve(scope, p.into()),
                Err(e) => promise.reject(scope, e),
            }
        });
    }
}

/// `import(spec)`: starts the module at once if its graph is there (or the loader waits for
/// it), otherwise when it is.
pub(super) fn on_dynamic_import<'s, 'i>(
    scope: &mut PinScope<'s, 'i>,
    _: Local<'s, v8::Data>,
    referrer: Local<'s, v8::Value>,
    spec: Local<'s, v8::String>,
    _: Local<'s, v8::FixedArray>,
) -> Option<Local<'s, v8::Promise>> {
    let _realm = InRealm::of(scope.get_current_context());
    let (from, spec) = (referrer.to_rust_string_lossy(scope), spec.to_rust_string_lossy(scope));
    let mut loaded = Err("modules can't be loaded here".to_string());
    let loader = shared(scope).loader.clone();
    if let Some(l) = loader {
        let missing = l.without_waiting(&mut || {
            loaded = l.import(&mut Cx { scope }, &from, &spec).and_then(|m| load(scope, &m).map(|()| m));
        });
        if missing {
            let promise = v8::PromiseResolver::new(scope)?;
            let import = Import(Global::new(scope, promise));
            l.later(&mut Cx { scope }, &from, &spec, import);
            return Some(promise.get_promise(scope));
        }
    }
    let reason = match loaded {
        Ok(m) => match start(scope, &m)? {
            Ok(p) => return Some(p),
            Err(e) => e,
        },
        Err(message) => type_error(scope, &message),
    };
    let promise = v8::PromiseResolver::new(scope)?;
    promise.reject(scope, reason);
    Some(promise.get_promise(scope))
}

pub(super) unsafe extern "C" fn on_import_meta(context: Local<v8::Context>, module: Local<v8::Module>, meta: Local<v8::Object>) {
    v8::callback_scope!(unsafe scope, context);
    if let Some(m) = find(scope, module) {
        let (key, url) = (string(scope, "url"), string(scope, &m.0.url));
        meta.create_data_property(scope, key.into(), url.into());
    }
}
