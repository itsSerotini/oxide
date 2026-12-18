//! ES modules: the page's module map, specifier resolution (with import maps) and
//! Boa's module-loading host hook.
//!
//! The runtime never blocks on the network, but Boa's loader hook must answer at once
//! (its job executor can't keep a pending load across calls). So module graphs load in
//! rounds:
//! - A `<script type=module>` is a *root*. Loading its graph asks the hook for each
//!   import; a module that isn't in the map yet is requested from the host
//!   ([`HostRequest::LoadModule`]) and the load fails for now. When the host answers
//!   ([`crate::Runtime::module_loaded`]), every waiting root is loaded again. Each round
//!   discovers one more level of the graph, and siblings are fetched in parallel.
//! - `import()` can't be retried like that (its promise belongs to the page), so a
//!   dynamic import of a module that isn't loaded yet fetches it synchronously through
//!   the [`ModuleFetcher`], blocking the page until the host answers.
//!
//! Module URLs are kept as each module's Boa `path`, so the hook can resolve relative
//! specifiers against the importing module and `import.meta.url` can report it.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

use boa_engine::builtins::promise::PromiseState;
use boa_engine::module::{ModuleLoader, ModuleRequest, Referrer};
use boa_engine::{Context, JsError, JsNativeError, JsObject, JsResult, JsString, JsValue, Module, Source, js_string};
use oxide_html::{Document, NodeId};
use url::Url;

use crate::natives::{self, HostRequest};

/// Marks a promise Oxide inspects itself as handled, so its rejection isn't reported as
/// an unhandled one.
pub(crate) fn mark_handled(promise: &boa_engine::object::builtins::JsPromise, ctx: &mut Context) {
    let noop = boa_engine::NativeFunction::from_fn_ptr(|_, _, _| Ok(JsValue::undefined())).to_js_function(ctx.realm());
    let _ = promise.catch(noop, ctx);
}

/// Fetches a module's source synchronously, for `import()` (provided by the host).
pub trait ModuleFetcher: Send + Sync {
    fn fetch_module(&self, url: &Url) -> Result<String, String>;
}

enum Entry {
    /// Requested from the host; the answer arrives as [`crate::Runtime::module_loaded`].
    Fetching,
    Ready(Module),
    Failed(String),
}

/// A `<script type=module>` whose graph is loading.
struct Root {
    node: Option<NodeId>,
    /// The map key of an external root (`None` for inline: `module` is set at once).
    url: Option<String>,
    module: Option<Module>,
    /// Parser-inserted roots run in document order, before `DOMContentLoaded`.
    ordered: bool,
    /// External scripts fire `load` / `error` at their element.
    events: bool,
    state: RootState,
}

enum RootState {
    Loading,
    Loaded,
    Failed(String),
}

/// What [`Modules::drive`] hands back: roots ready to run (or that failed), in order.
pub(crate) struct Finished {
    pub node: Option<NodeId>,
    pub events: bool,
    pub result: Result<Module, String>,
}

#[derive(Default)]
struct Inner {
    map: HashMap<String, Entry>,
    /// The import map's `imports`, resolved (read once, at the first bare specifier).
    import_map: Option<Vec<(String, String)>>,
    fetcher: Option<Arc<dyn ModuleFetcher>>,
    /// Loading a root's graph: missing modules are requested, not fetched synchronously.
    deferring: bool,
    /// Modules a deferring load found missing (requested now or earlier).
    missing: usize,
    roots: Vec<Root>,
}

/// The page's module map and loader. Shared by the runtime and Boa's context.
#[derive(Default)]
pub(crate) struct Modules {
    inner: RefCell<Inner>,
}

fn type_error(msg: impl Into<String>) -> JsError {
    JsNativeError::typ().with_message(msg.into()).into()
}

impl Modules {
    pub fn set_fetcher(&self, f: Arc<dyn ModuleFetcher>) {
        self.inner.borrow_mut().fetcher = Some(f);
    }

    /// Parser-inserted roots that haven't run yet (`DOMContentLoaded` waits for them).
    pub fn ordered_pending(&self) -> bool {
        self.inner.borrow().roots.iter().any(|r| r.ordered)
    }

    /// Adds an external root (`<script type=module src>`); its source may already be
    /// known (parser-inserted scripts are fetched with the page).
    pub fn add_external(&self, node: Option<NodeId>, url: &str, source: Option<Result<String, String>>, ordered: bool, ctx: &mut Context) {
        let key = match Url::parse(url) {
            Ok(u) => u.to_string(),
            Err(e) => {
                let mut i = self.inner.borrow_mut();
                let state = RootState::Failed(format!("Failed to load module {url}: {e}"));
                i.roots.push(Root { node, url: None, module: None, ordered, events: true, state });
                return;
            }
        };
        if let Some(src) = source
            && !matches!(self.inner.borrow().map.get(&key), Some(Entry::Ready(_) | Entry::Failed(_)))
        {
            let _ = self.insert(&key, src, ctx);
        }
        self.inner.borrow_mut().roots.push(Root { node, url: Some(key), module: None, ordered, events: true, state: RootState::Loading });
    }

    /// Adds an inline root. Its `import.meta.url` and base URL are the document's.
    pub fn add_inline(&self, node: Option<NodeId>, source: &str, ordered: bool, ctx: &mut Context) {
        let base = natives::with(|st| st.url.to_string());
        let (module, state) = match Module::parse(Source::from_bytes(source).with_path(Path::new(&base)), None, ctx) {
            Ok(m) => (Some(m), RootState::Loading),
            Err(e) => (None, RootState::Failed(format!("{e} (inline module)"))),
        };
        self.inner.borrow_mut().roots.push(Root { node, url: None, module, ordered, events: false, state });
    }

    /// The host answered a [`HostRequest::LoadModule`].
    pub fn arrived(&self, url: &str, source: Result<String, String>, ctx: &mut Context) {
        let Ok(key) = Url::parse(url).map(|u| u.to_string()) else { return };
        // Only answers to our requests (a synchronous fetch may have beaten it).
        if matches!(self.inner.borrow().map.get(&key), Some(Entry::Fetching)) {
            let _ = self.insert(&key, source, ctx);
        }
    }

    /// Parses a fetched module into the map.
    fn insert(&self, key: &str, source: Result<String, String>, ctx: &mut Context) -> JsResult<Module> {
        let entry = match source {
            Ok(src) => match Module::parse(Source::from_bytes(&src).with_path(Path::new(key)), None, ctx) {
                Ok(m) => Entry::Ready(m),
                Err(e) => Entry::Failed(format!("{e} ({key})")),
            },
            Err(e) => Entry::Failed(format!("Failed to load module {key}: {e}")),
        };
        let out = match &entry {
            Entry::Ready(m) => Ok(m.clone()),
            Entry::Failed(e) => Err(type_error(e.clone())),
            Entry::Fetching => unreachable!("insert stores a result"),
        };
        self.inner.borrow_mut().map.insert(key.to_string(), entry);
        out
    }

    /// Loads every waiting root's graph as far as the map allows, then returns the
    /// roots that can run now: unordered ones as soon as they're loaded, ordered ones
    /// only after every earlier ordered root.
    pub fn drive(&self, ctx: &mut Context) -> Vec<Finished> {
        // Page promise jobs run first, so none runs while loads are deferring (an
        // `import()` in one must fetch synchronously, not be deferred).
        let _ = ctx.run_jobs();
        let count = self.inner.borrow().roots.len();
        for i in 0..count {
            let (url, module) = {
                let inner = self.inner.borrow();
                let r = &inner.roots[i];
                if !matches!(r.state, RootState::Loading) {
                    continue;
                }
                (r.url.clone(), r.module.clone())
            };
            let module = match module {
                Some(m) => m,
                None => {
                    let key = url.expect("roots without a module are external");
                    let mut inner = self.inner.borrow_mut();
                    match inner.map.get(&key) {
                        Some(Entry::Ready(m)) => {
                            let m = m.clone();
                            inner.roots[i].module = Some(m.clone());
                            m
                        }
                        Some(Entry::Failed(e)) => {
                            inner.roots[i].state = RootState::Failed(e.clone());
                            continue;
                        }
                        Some(Entry::Fetching) => continue,
                        None => {
                            inner.map.insert(key.clone(), Entry::Fetching);
                            natives::with(|st| st.requests.push(HostRequest::LoadModule { url: key }));
                            continue;
                        }
                    }
                }
            };
            {
                let mut inner = self.inner.borrow_mut();
                inner.deferring = true;
                inner.missing = 0;
            }
            let promise = module.load(ctx);
            mark_handled(&promise, ctx);
            let _ = ctx.run_jobs();
            let missing = {
                let mut inner = self.inner.borrow_mut();
                inner.deferring = false;
                inner.missing
            };
            let state = match promise.state() {
                PromiseState::Fulfilled(_) => RootState::Loaded,
                PromiseState::Rejected(_) if missing > 0 => RootState::Loading,
                PromiseState::Rejected(e) => RootState::Failed(error_text(&e, ctx)),
                PromiseState::Pending => RootState::Loading,
            };
            self.inner.borrow_mut().roots[i].state = state;
        }

        let mut out = Vec::new();
        let mut inner = self.inner.borrow_mut();
        let mut blocked = false;
        let mut keep = Vec::new();
        for r in std::mem::take(&mut inner.roots) {
            let done = !matches!(r.state, RootState::Loading);
            if r.ordered && (blocked || !done) {
                blocked = true;
                keep.push(r);
                continue;
            }
            if !done {
                keep.push(r);
                continue;
            }
            let result = match r.state {
                RootState::Loaded => Ok(r.module.expect("a loaded root has its module")),
                RootState::Failed(e) => Err(e),
                RootState::Loading => unreachable!("only finished roots get here"),
            };
            out.push(Finished { node: r.node, events: r.events, result });
        }
        inner.roots = keep;
        out
    }

    /// Resolves a module specifier against `base` (HTML "resolve a module specifier").
    fn resolve(&self, spec: &str, base: &Url, ctx: &RefCell<&mut Context>) -> JsResult<Url> {
        let relative = spec.starts_with('/') || spec.starts_with("./") || spec.starts_with("../");
        if relative {
            return base.join(spec).map_err(|e| type_error(format!("Invalid module specifier \"{spec}\": {e}")));
        }
        if self.inner.borrow().import_map.is_none() {
            let map = read_import_map(&mut ctx.borrow_mut());
            self.inner.borrow_mut().import_map = Some(map);
        }
        let inner = self.inner.borrow();
        let imports = inner.import_map.as_deref().unwrap_or_default();
        // An exact entry, else the longest matching prefix entry (a key ending in `/`).
        if let Some((_, to)) = imports.iter().find(|(k, _)| k == spec) {
            return Url::parse(to).map_err(|e| type_error(format!("Invalid import map entry for \"{spec}\": {e}")));
        }
        let prefix = imports.iter().filter(|(k, _)| k.ends_with('/') && spec.starts_with(k.as_str())).max_by_key(|(k, _)| k.len());
        if let Some((k, to)) = prefix {
            return Url::parse(to)
                .and_then(|u| u.join(&spec[k.len()..]))
                .map_err(|e| type_error(format!("Invalid import map entry for \"{spec}\": {e}")));
        }
        Url::parse(spec).map_err(|_| {
            type_error(format!(
                "Failed to resolve module specifier \"{spec}\". Relative references must start with \"/\", \"./\", or \"../\"."
            ))
        })
    }

    fn load_now(&self, referrer: &Referrer, spec: &JsString, ctx: &RefCell<&mut Context>) -> JsResult<Module> {
        let base =
            referrer.path().and_then(Path::to_str).and_then(|s| Url::parse(s).ok()).unwrap_or_else(|| natives::with(|st| st.url.clone()));
        let url = self.resolve(&spec.to_std_string_escaped(), &base, ctx)?;
        if !matches!(url.scheme(), "http" | "https" | "data") {
            return Err(type_error(format!("Unsupported module URL scheme: {url}")));
        }
        let key = url.to_string();
        let (known, deferring, fetcher) = {
            let inner = self.inner.borrow();
            let known = match inner.map.get(&key) {
                Some(Entry::Ready(m)) => Some(Ok(m.clone())),
                Some(Entry::Failed(e)) => Some(Err(type_error(e.clone()))),
                Some(Entry::Fetching) | None => None,
            };
            (known, inner.deferring, inner.fetcher.clone())
        };
        if let Some(r) = known {
            return r;
        }
        if deferring {
            let mut inner = self.inner.borrow_mut();
            inner.missing += 1;
            if !inner.map.contains_key(&key) {
                inner.map.insert(key.clone(), Entry::Fetching);
                natives::with(|st| st.requests.push(HostRequest::LoadModule { url: key.clone() }));
            }
            return Err(type_error(format!("module {key} is still loading")));
        }
        let source = match fetcher {
            Some(f) => f.fetch_module(&url),
            None => Err("modules can't be fetched here".to_string()),
        };
        self.insert(&key, source, &mut ctx.borrow_mut())
    }
}

impl ModuleLoader for Modules {
    fn load_imported_module(
        self: Rc<Self>,
        referrer: Referrer,
        request: ModuleRequest,
        context: &RefCell<&mut Context>,
    ) -> impl Future<Output = JsResult<Module>> {
        std::future::ready(self.load_now(&referrer, request.specifier(), context))
    }

    fn init_import_meta(self: Rc<Self>, import_meta: &JsObject, module: &Module, context: &mut Context) {
        let url = module.path().and_then(Path::to_str).map(str::to_string).unwrap_or_else(|| natives::with(|st| st.url.to_string()));
        let _ = import_meta.set(js_string!("url"), JsString::from(url.as_str()), false, context);
    }
}

/// The `imports` of the document's `<script type=importmap>` elements, with their
/// targets resolved against the document URL. Malformed maps are skipped.
fn read_import_map(ctx: &mut Context) -> Vec<(String, String)> {
    let (texts, base) = natives::with(|st| {
        let doc = &st.doc;
        let texts: Vec<String> = doc
            .descendants(Document::ROOT)
            .filter(|&n| {
                doc.element(n)
                    .is_some_and(|e| &*e.name == "script" && e.attr("type").is_some_and(|t| t.trim().eq_ignore_ascii_case("importmap")))
            })
            .map(|n| doc.text_content(n))
            .collect();
        (texts, st.url.clone())
    });
    let mut out = Vec::new();
    for text in texts {
        let Ok(json) = ctx.global_object().get(js_string!("JSON"), ctx) else { continue };
        let Some(json) = json.as_object() else { continue };
        let Ok(parse) = json.get(js_string!("parse"), ctx) else { continue };
        let Some(parse) = parse.as_callable() else { continue };
        let Ok(map) = parse.call(&JsValue::undefined(), &[JsValue::from(JsString::from(text.as_str()))], ctx) else { continue };
        let Some(imports) = map.as_object().and_then(|m| m.get(js_string!("imports"), ctx).ok()).and_then(|v| v.as_object()) else {
            continue;
        };
        let Ok(keys) = imports.own_property_keys(ctx) else { continue };
        for k in keys {
            let name = k.to_string();
            let Ok(v) = imports.get(k, ctx) else { continue };
            let Some(v) = v.as_string().map(|s| s.to_std_string_escaped()) else { continue };
            if let Ok(u) = base.join(&v) {
                out.push((name, u.to_string()));
            }
        }
    }
    out
}

fn error_text(e: &JsValue, ctx: &mut Context) -> String {
    match JsError::from_opaque(e.clone()).try_native(ctx) {
        Ok(n) => n.to_string(),
        Err(_) => e.display().to_string(),
    }
}
