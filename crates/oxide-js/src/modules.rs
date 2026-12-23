//! ES modules: the page's module map and specifier resolution (with import maps).
//!
//! The runtime never blocks on the network, but the engine wants a whole module graph at
//! once. So graphs load in rounds:
//! - A `<script type=module>` is a *root*. Loading its graph asks [`Loader::import`] for
//!   each import; a module that isn't in the map yet is requested from the host
//!   ([`HostRequest::LoadModule`]) and the load fails for now. When the host answers
//!   ([`crate::Runtime::module_loaded`]), every waiting root is loaded again. Each round
//!   discovers one more level of the graph, and siblings are fetched in parallel.
//! - `import()` can't be retried like that (its promise belongs to the page), so a
//!   dynamic import of a module that isn't loaded yet fetches it synchronously through
//!   the [`ModuleFetcher`], blocking the page until the host answers.
//!
//! A module's name in the engine is its URL, which is how relative specifiers resolve
//! against the importing module and what `import.meta.url` reports.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

use oxide_html::{Document, NodeId};
use url::Url;

use crate::engine::{Cx, Engine, Loader, Module};
use crate::natives::{self, HostRequest};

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

/// The page's module map and loader. Shared by the runtime and its engine.
#[derive(Default)]
pub(crate) struct Modules {
    inner: RefCell<Inner>,
}

impl Modules {
    pub fn set_fetcher(&self, f: Arc<dyn ModuleFetcher>) {
        self.inner.borrow_mut().fetcher = Some(f);
    }

    /// Fetches the way another document's modules do.
    pub fn share_fetcher(&self, other: &Modules) {
        self.inner.borrow_mut().fetcher = other.inner.borrow().fetcher.clone();
    }

    /// Parser-inserted roots that haven't run yet (`DOMContentLoaded` waits for them).
    pub fn ordered_pending(&self) -> bool {
        self.inner.borrow().roots.iter().any(|r| r.ordered)
    }

    /// Adds an external root (`<script type=module src>`); its source may already be
    /// known (parser-inserted scripts are fetched with the page).
    pub fn add_external(
        &self,
        node: Option<NodeId>,
        url: &str,
        source: Option<Result<String, String>>,
        ordered: bool,
        engine: &mut Engine,
    ) {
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
            let _ = self.insert(&key, src, |src, url| engine.compile_module(src, url));
        }
        self.inner.borrow_mut().roots.push(Root { node, url: Some(key), module: None, ordered, events: true, state: RootState::Loading });
    }

    /// Adds an inline root. Its `import.meta.url` and base URL are the document's.
    pub fn add_inline(&self, node: Option<NodeId>, source: &str, ordered: bool, engine: &mut Engine) {
        let base = natives::with(|st| st.base().to_string());
        let (module, state) = match engine.compile_module(source, &base) {
            Ok(m) => (Some(m), RootState::Loading),
            Err(e) => (None, RootState::Failed(format!("{e} (inline module)"))),
        };
        self.inner.borrow_mut().roots.push(Root { node, url: None, module, ordered, events: false, state });
    }

    /// The host answered a [`HostRequest::LoadModule`].
    pub fn arrived(&self, url: &str, source: Result<String, String>, engine: &mut Engine) {
        let Ok(key) = Url::parse(url).map(|u| u.to_string()) else { return };
        // Only answers to our requests (a synchronous fetch may have beaten it).
        if matches!(self.inner.borrow().map.get(&key), Some(Entry::Fetching)) {
            let _ = self.insert(&key, source, |src, url| engine.compile_module(src, url));
        }
    }

    /// Parses a fetched module into the map.
    fn insert(
        &self,
        key: &str,
        source: Result<String, String>,
        compile: impl FnOnce(&str, &str) -> Result<Module, String>,
    ) -> Result<Module, String> {
        let entry = match source {
            Ok(src) => match compile(&src, key) {
                Ok(m) => Entry::Ready(m),
                Err(e) => Entry::Failed(format!("{e} ({key})")),
            },
            Err(e) => Entry::Failed(format!("Failed to load module {key}: {e}")),
        };
        let out = match &entry {
            Entry::Ready(m) => Ok(m.clone()),
            Entry::Failed(e) => Err(e.clone()),
            Entry::Fetching => unreachable!("insert stores a result"),
        };
        self.inner.borrow_mut().map.insert(key.to_string(), entry);
        out
    }

    /// Loads every waiting root's graph as far as the map allows, then returns the
    /// roots that can run now: unordered ones as soon as they're loaded, ordered ones
    /// only after every earlier ordered root.
    pub fn drive(&self, engine: &mut Engine) -> Vec<Finished> {
        // Page promise jobs run first, so none runs while loads are deferring (an
        // `import()` in one must fetch synchronously, not be deferred).
        let _ = engine.run_jobs();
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
            let loaded = engine.load_module(&module);
            let missing = {
                let mut inner = self.inner.borrow_mut();
                inner.deferring = false;
                inner.missing
            };
            let state = match loaded {
                Ok(()) => RootState::Loaded,
                Err(_) if missing > 0 => RootState::Loading,
                Err(e) => RootState::Failed(e),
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
    fn resolve(&self, spec: &str, base: &Url, cx: &mut Cx) -> Result<Url, String> {
        let relative = spec.starts_with('/') || spec.starts_with("./") || spec.starts_with("../");
        if relative {
            return base.join(spec).map_err(|e| format!("Invalid module specifier \"{spec}\": {e}"));
        }
        if self.inner.borrow().import_map.is_none() {
            let map = read_import_map(cx);
            self.inner.borrow_mut().import_map = Some(map);
        }
        let inner = self.inner.borrow();
        let imports = inner.import_map.as_deref().unwrap_or_default();
        // An exact entry, else the longest matching prefix entry (a key ending in `/`).
        if let Some((_, to)) = imports.iter().find(|(k, _)| k == spec) {
            return Url::parse(to).map_err(|e| format!("Invalid import map entry for \"{spec}\": {e}"));
        }
        let prefix = imports.iter().filter(|(k, _)| k.ends_with('/') && spec.starts_with(k.as_str())).max_by_key(|(k, _)| k.len());
        if let Some((k, to)) = prefix {
            return Url::parse(to)
                .and_then(|u| u.join(&spec[k.len()..]))
                .map_err(|e| format!("Invalid import map entry for \"{spec}\": {e}"));
        }
        Url::parse(spec).map_err(|_| {
            format!("Failed to resolve module specifier \"{spec}\". Relative references must start with \"/\", \"./\", or \"../\".")
        })
    }
}

/// The engine's loader: the modules of the document that asks.
pub(crate) struct Current;

impl Loader for Current {
    fn import(&self, cx: &mut Cx, from: &str, spec: &str) -> Result<Module, String> {
        natives::with(|st| st.modules.clone()).import(cx, from, spec)
    }
}

impl Loader for Modules {
    fn import(&self, cx: &mut Cx, from: &str, spec: &str) -> Result<Module, String> {
        let base = Url::parse(from).unwrap_or_else(|_| natives::with(|st| st.base()));
        let url = self.resolve(spec, &base, cx)?;
        if !matches!(url.scheme(), "http" | "https" | "data") {
            return Err(format!("Unsupported module URL scheme: {url}"));
        }
        let key = url.to_string();
        let (known, deferring, fetcher) = {
            let inner = self.inner.borrow();
            let known = match inner.map.get(&key) {
                Some(Entry::Ready(m)) => Some(Ok(m.clone())),
                Some(Entry::Failed(e)) => Some(Err(e.clone())),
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
            return Err(format!("module {key} is still loading"));
        }
        let source = match fetcher {
            Some(f) => cx.blocking(|| f.fetch_module(&url)),
            None => Err("modules can't be fetched here".to_string()),
        };
        self.insert(&key, source, |src, url| cx.compile_module(src, url))
    }
}

/// The `imports` of the document's `<script type=importmap>` elements, with their
/// targets resolved against the document URL. Malformed maps are skipped.
fn read_import_map(cx: &mut Cx) -> Vec<(String, String)> {
    let (texts, base) = natives::with(|st| {
        let base = st.base();
        let doc = &st.doc;
        let texts: Vec<String> = doc
            .descendants(Document::ROOT)
            .filter(|&n| {
                doc.element(n)
                    .is_some_and(|e| &*e.name == "script" && e.attr("type").is_some_and(|t| t.trim().eq_ignore_ascii_case("importmap")))
            })
            .map(|n| doc.text_content(n))
            .collect();
        (texts, base)
    });
    let mut out = Vec::new();
    for text in texts {
        for (name, target) in cx.json_strings(&text, "imports") {
            if let Ok(u) = base.join(&target) {
                out.push((name, u.to_string()));
            }
        }
    }
    out
}
