//! Native primitives exposed to the prelude as `__oxide.*`.
//!
//! Everything works on node ids (numbers; `null` for none) and strings, which keeps
//! the Rust/JS boundary small. The DOM itself lives in a thread-local [`State`]: one
//! runtime per thread, matching one script thread per tab.

use std::cell::RefCell;
use std::collections::BinaryHeap;
use std::time::{Duration, Instant};

use boa_engine::builtins::is_html_dda::IsHTMLDDA;
use boa_engine::object::builtins::JsArray;
use boa_engine::object::{JsObject, ObjectInitializer};
use boa_engine::{Context, JsResult, JsString, JsValue, NativeFunction, js_string};
use oxide_css::ElementState;
use oxide_css::media::{MediaContext, MediaList};
use oxide_css::parser::parse_values;
use oxide_css::selector::{Selector, parse_list};
use oxide_html::{Document, FormState, NodeData, NodeId};
use url::Url;

/// Something the runtime needs its host to do.
#[derive(Debug, Clone, PartialEq)]
pub enum HostRequest {
    /// Navigate the tab (a link click, `location.href = …`).
    Navigate(String),
    /// Navigate with a POST body (a `method=post` form submission).
    Submit {
        url: String,
        content_type: String,
        body: Vec<u8>,
    },
    /// `fetch()` / XHR: answer with [`crate::Runtime::complete_fetch`]. `mode` and
    /// `credentials` are the Fetch API's (`cors`/`no-cors`/`same-origin`,
    /// `omit`/`same-origin`/`include`); the host enforces CORS.
    Fetch {
        id: u32,
        url: String,
        method: String,
        body: Option<Vec<u8>>,
        headers: Vec<(String, String)>,
        mode: String,
        credentials: String,
    },
    /// A `<script src>` was inserted: answer with [`crate::Runtime::run_loaded_script`].
    LoadScript {
        node: NodeId,
        url: String,
    },
    /// A module a module graph imports: answer with [`crate::Runtime::module_loaded`].
    LoadModule {
        url: String,
    },
    /// Put text on the clipboard (the user copied or cut a selection).
    Copy(String),
    /// Show the option popup of this `<select>` (opened from the keyboard).
    OpenSelect(NodeId),
    /// A `localStorage` change to persist: (`None` key: `clear()`; `None` value: removal).
    Storage {
        key: Option<String>,
        value: Option<String>,
    },
    /// `new WebSocket(url, protocols)`: answer with [`crate::Runtime::ws_opened`], then
    /// messages and finally [`crate::Runtime::ws_closed`].
    WsOpen {
        id: u32,
        url: String,
        protocols: Vec<String>,
    },
    WsSend {
        id: u32,
        data: WsData,
    },
    /// `close(code, reason)` (`code` `None`: no code given).
    WsClose {
        id: u32,
        code: Option<u16>,
        reason: String,
    },
    /// `postMessage` to another window: the browser routes it and checks the origin.
    PostMessage {
        target: MessageTarget,
        data: String,
        target_origin: String,
    },
    /// An `<img>` shows this URL: answer with [`crate::Runtime::image_loaded`].
    LoadImage {
        url: String,
    },
    /// `scrollTo` / `scrollIntoView`: scroll the page so its top-left is at this page
    /// position (CSS px).
    Scroll {
        x: f32,
        y: f32,
    },
    /// A media element, MediaSource or SourceBuffer call for the renderer's media engine.
    Media(oxide_media::engine::Command),
    /// The page wants this element shown fullscreen (`None`: it left fullscreen). The
    /// browser decides (it needs a recent user gesture) and answers a refusal with
    /// [`crate::Runtime::fullscreen_exited`].
    Fullscreen(Option<NodeId>),
}

/// A WebSocket message.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum WsData {
    Text(String),
    Binary(Vec<u8>),
}

/// Which window a cross-window `postMessage` is for, seen from the sender.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum MessageTarget {
    /// `window.parent` (the window itself when it isn't framed).
    Parent,
    /// `window.top`.
    Top,
    /// The window an `<iframe>` element of this document shows.
    Child(NodeId),
}

/// Script access to the cookie jar (`document.cookie`), provided by the host.
pub trait CookieStore: Send + Sync {
    /// Cookies visible to scripts on the page at `url` (`HttpOnly` excluded).
    fn get(&self, url: &Url) -> String;
    /// Applies a `document.cookie = …` assignment from the page at `url`.
    fn set(&self, url: &Url, value: &str);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum LogLevel {
    Debug,
    Log,
    Warn,
    Error,
}

#[derive(Debug, PartialEq, Eq)]
struct Timer {
    due: Instant,
    id: u32,
    interval: Option<Duration>,
}

impl Ord for Timer {
    fn cmp(&self, o: &Self) -> std::cmp::Ordering {
        // Min-heap on due time, then id (FIFO for equal deadlines).
        o.due.cmp(&self.due).then(o.id.cmp(&self.id))
    }
}

impl PartialOrd for Timer {
    fn partial_cmp(&self, o: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(o))
    }
}

pub(crate) struct State {
    pub doc: Document,
    pub url: Url,
    pub viewport: (f32, f32),
    pub dirty: bool,
    pub requests: Vec<HostRequest>,
    pub console: Vec<(LogLevel, String)>,
    timers: BinaryHeap<Timer>,
    cancelled: std::collections::HashSet<u32>,
    next_timer: u32,
    next_fetch: u32,
    start: Instant,
    /// Script elements already executed or requested (so re-insertion doesn't rerun).
    started_scripts: std::collections::HashSet<NodeId>,
    /// Inserted scripts the runtime starts at its next checkpoint (inline classic
    /// scripts and every module script).
    pub inserted_scripts: Vec<InsertedScript>,
    /// Custom-element-named elements whose connection changed: (element, connected).
    /// The prelude runs `connectedCallback`/`disconnectedCallback` (and upgrades) from it.
    pub ce_reactions: Vec<(NodeId, bool)>,
    /// This origin's `localStorage` items, in insertion order, and whether the browser
    /// persists them (opaque origins keep them in memory).
    pub local_storage: Vec<(String, String)>,
    pub local_storage_persists: bool,
    next_socket: u32,
    /// `<canvas>` bitmaps.
    pub canvases: crate::canvas::Canvases,
    /// Hover/active/focus state for `:hover` etc. (`estate.focus` mirrors `form.focus`).
    pub estate: ElementState,
    /// Typed values, focus and caret.
    pub form: FormState,
    /// The focused field's value when it gained focus (for `change` on blur).
    pub focus_value: Option<String>,
    /// Element state or form values changed since the last publish.
    pub interaction_dirty: bool,
    /// The browser's cookie jar, for `document.cookie` (none in tests: always empty).
    pub cookies: Option<std::sync::Arc<dyn CookieStore>>,
    /// Some `MutationObserver` is observing: record DOM changes.
    pub observing: bool,
    pub mutations: Vec<MutationRecord>,
    /// Border boxes from the browser's last layout, in page coordinates.
    pub geometry: std::collections::HashMap<NodeId, [f32; 4]>,
    /// The laid-out page's size and the current scroll position.
    pub page_size: (f32, f32),
    pub scroll: (f32, f32),
    /// What `canPlayType` / `isTypeSupported` can answer yes to (none in tests).
    pub media_caps: oxide_media::Caps,
    /// Routes messages to and from this page's dedicated workers (none until the host
    /// provides a [`crate::worker::WorkerHost`]: tests without one get no `Worker`s).
    pub workers: Option<std::sync::Arc<crate::worker::Hub>>,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

pub(crate) fn install(doc: Document, url: Url, viewport: (f32, f32)) {
    STATE.with_borrow_mut(|s| {
        *s = Some(State {
            doc,
            url,
            viewport,
            dirty: false,
            requests: Vec::new(),
            console: Vec::new(),
            timers: BinaryHeap::new(),
            cancelled: Default::default(),
            next_timer: 1,
            next_fetch: 1,
            start: Instant::now(),
            started_scripts: Default::default(),
            inserted_scripts: Vec::new(),
            ce_reactions: Vec::new(),
            local_storage: Vec::new(),
            local_storage_persists: false,
            next_socket: 1,
            canvases: Default::default(),
            estate: ElementState::default(),
            form: FormState::default(),
            focus_value: None,
            interaction_dirty: false,
            cookies: None,
            observing: false,
            mutations: Vec::new(),
            geometry: Default::default(),
            page_size: (0.0, 0.0),
            scroll: (0.0, 0.0),
            media_caps: oxide_media::Caps::default(),
            workers: None,
        })
    });
}

pub(crate) fn uninstall() {
    // Workers die with their page.
    STATE.with_borrow(|s| {
        if let Some(hub) = s.as_ref().and_then(|s| s.workers.as_ref()) {
            hub.shutdown();
        }
    });
    STATE.with_borrow_mut(|s| *s = None);
}

pub(crate) fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    STATE.with_borrow_mut(|s| f(s.as_mut().expect("runtime state is installed on this thread")))
}

impl State {
    pub fn next_deadline(&self) -> Option<Instant> {
        self.timers.peek().map(|t| t.due)
    }

    /// Timers due at `now`, re-arming intervals.
    pub fn take_due(&mut self, now: Instant) -> Vec<u32> {
        let mut out = Vec::new();
        while self.timers.peek().is_some_and(|t| t.due <= now) {
            let t = self.timers.pop().expect("peeked");
            if self.cancelled.remove(&t.id) {
                continue;
            }
            if let Some(iv) = t.interval {
                self.timers.push(Timer { due: now + iv, id: t.id, interval: Some(iv) });
            }
            out.push(t.id);
        }
        out
    }

    pub fn mark_script_started(&mut self, n: NodeId) -> bool {
        self.started_scripts.insert(n)
    }
}

// ---------------------------------------------------------------------------------------
// Argument helpers

fn valid(doc: &Document, id: NodeId) -> bool {
    id.index() < doc.len()
}

fn id_arg(args: &[JsValue], i: usize) -> Option<NodeId> {
    let n = args.get(i)?.as_number()?;
    (n >= 0.0).then_some(NodeId(n as u32))
}

fn str_arg(args: &[JsValue], i: usize, ctx: &mut Context) -> JsResult<String> {
    match args.get(i) {
        Some(v) if !v.is_undefined() && !v.is_null() => Ok(v.to_string(ctx)?.to_std_string_escaped()),
        _ => Ok(String::new()),
    }
}

fn s(v: &str) -> JsValue {
    JsValue::from(JsString::from(v))
}

fn id_val(id: Option<NodeId>) -> JsValue {
    id.map_or(JsValue::null(), |i| JsValue::from(i.0 as f64))
}

fn ids(v: impl Iterator<Item = NodeId>, ctx: &mut Context) -> JsValue {
    JsArray::from_iter(v.map(|i| JsValue::from(i.0 as f64)), ctx).into()
}

/// Runs `f` on the node if the id is valid, else returns `default`.
fn on_node<R>(args: &[JsValue], default: R, f: impl FnOnce(&mut State, NodeId) -> R) -> R {
    let Some(id) = id_arg(args, 0) else { return default };
    with(|st| if valid(&st.doc, id) { f(st, id) } else { default })
}

fn selectors(sel: &str) -> Option<Vec<Selector>> {
    parse_list(&parse_values(sel))
}

// ---------------------------------------------------------------------------------------
// Tree reading

fn node_type(_: &JsValue, a: &[JsValue], _: &mut Context) -> JsResult<JsValue> {
    let t = on_node(a, 0, |st, id| match st.doc.node(id).data {
        NodeData::Element(_) => 1,
        NodeData::Text(_) => 3,
        NodeData::Comment(_) => 8,
        NodeData::Document => 9,
        NodeData::Doctype { .. } => 10,
    });
    Ok(JsValue::from(t as f64))
}

fn node_name(_: &JsValue, a: &[JsValue], _: &mut Context) -> JsResult<JsValue> {
    let n = on_node(a, String::new(), |st, id| match &st.doc.node(id).data {
        NodeData::Element(e) => e.name.to_ascii_uppercase().to_string(),
        NodeData::Text(_) => "#text".into(),
        NodeData::Comment(_) => "#comment".into(),
        NodeData::Document => "#document".into(),
        NodeData::Doctype { name } => name.clone(),
    });
    Ok(s(&n))
}

macro_rules! link_fn {
    ($name:ident, $field:ident) => {
        fn $name(_: &JsValue, a: &[JsValue], _: &mut Context) -> JsResult<JsValue> {
            Ok(id_val(on_node(a, None, |st, id| st.doc.node(id).$field)))
        }
    };
}
link_fn!(parent, parent);
link_fn!(first_child, first_child);
link_fn!(last_child, last_child);
link_fn!(next_sibling, next_sibling);
link_fn!(prev_sibling, prev_sibling);

fn child_nodes(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let v: Vec<NodeId> = on_node(a, Vec::new(), |st, id| st.doc.children(id).collect());
    Ok(ids(v.into_iter(), ctx))
}

fn element_children(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let v: Vec<NodeId> = on_node(a, Vec::new(), |st, id| st.doc.children(id).filter(|&c| st.doc.node(c).is_element()).collect());
    Ok(ids(v.into_iter(), ctx))
}

fn is_connected(_: &JsValue, a: &[JsValue], _: &mut Context) -> JsResult<JsValue> {
    Ok(JsValue::from(on_node(a, false, |st, id| st.doc.is_connected(id))))
}

// ---------------------------------------------------------------------------------------
// Attributes and text

fn get_attr(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let name = str_arg(a, 1, ctx)?.to_ascii_lowercase();
    let v = on_node(a, None, |st, id| st.doc.element(id).and_then(|e| e.attr(&name)).map(str::to_string));
    Ok(v.map_or(JsValue::null(), |v| s(&v)))
}

fn set_attr(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let (name, value) = (str_arg(a, 1, ctx)?, str_arg(a, 2, ctx)?);
    on_node(a, (), |st, id| {
        record_attr(st, id, &name);
        st.doc.set_attr(id, &name, &value);
        st.dirty = true;
    });
    Ok(JsValue::undefined())
}

fn remove_attr(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let name = str_arg(a, 1, ctx)?;
    on_node(a, (), |st, id| {
        if st.doc.element(id).is_some_and(|e| e.attr(&name).is_some()) {
            record_attr(st, id, &name);
        }
        st.doc.remove_attr(id, &name);
        st.dirty = true;
    });
    Ok(JsValue::undefined())
}

// ---------------------------------------------------------------------------------------
// Mutation records (for MutationObserver)

/// One DOM change, in the shape `MutationRecord` needs.
#[derive(Debug, Clone)]
pub struct MutationRecord {
    /// "childList", "attributes" or "characterData".
    pub kind: &'static str,
    pub target: NodeId,
    pub added: Vec<NodeId>,
    pub removed: Vec<NodeId>,
    pub attribute: Option<String>,
    pub old_value: Option<String>,
    pub previous: Option<NodeId>,
    pub next: Option<NodeId>,
    /// The target's inclusive ancestors when the change happened (for `subtree`
    /// observers, even if the target is removed before delivery).
    pub path: Vec<NodeId>,
}

fn record_attr(st: &mut State, id: NodeId, name: &str) {
    if st.observing {
        let old = st.doc.element(id).and_then(|e| e.attr(name)).map(str::to_string);
        st.mutations.push(MutationRecord {
            kind: "attributes",
            target: id,
            added: Vec::new(),
            removed: Vec::new(),
            attribute: Some(name.to_ascii_lowercase()),
            old_value: old,
            previous: None,
            next: None,
            path: path_of(&st.doc, id),
        });
    }
}

fn record_children(
    st: &mut State,
    target: NodeId,
    added: Vec<NodeId>,
    removed: Vec<NodeId>,
    previous: Option<NodeId>,
    next: Option<NodeId>,
) {
    if st.observing && (!added.is_empty() || !removed.is_empty()) {
        let path = path_of(&st.doc, target);
        st.mutations.push(MutationRecord {
            kind: "childList",
            target,
            added,
            removed,
            attribute: None,
            old_value: None,
            previous,
            next,
            path,
        });
    }
}

/// Records replacing all of `id`'s children (textContent / innerHTML).
fn replace_children(st: &mut State, id: NodeId, f: impl FnOnce(&mut State)) {
    let before: Vec<NodeId> = if st.observing { st.doc.children(id).collect() } else { Vec::new() };
    let connected = st.doc.is_connected(id);
    let old: Vec<NodeId> = if connected { st.doc.children(id).collect() } else { Vec::new() };
    f(st);
    for c in old {
        track_connection(st, c, true);
    }
    if connected {
        for c in st.doc.children(id).collect::<Vec<_>>() {
            track_connection(st, c, false);
        }
    }
    if st.observing {
        let after: Vec<NodeId> = st.doc.children(id).collect();
        record_children(st, id, after, before, None, None);
    }
}

/// `takeMutations()` → [[kind, target, [added], [removed], attr, oldValue, prev, next, [path]], …].
fn take_mutations(_: &JsValue, _: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let recs = with(|st| std::mem::take(&mut st.mutations));
    let mut out = Vec::with_capacity(recs.len());
    for r in recs {
        let opt = |v: Option<String>| v.map_or(JsValue::null(), |v| s(&v));
        let row = [
            s(r.kind),
            id_val(Some(r.target)),
            ids(r.added.into_iter(), ctx),
            ids(r.removed.into_iter(), ctx),
            opt(r.attribute),
            opt(r.old_value),
            id_val(r.previous),
            id_val(r.next),
            ids(r.path.into_iter(), ctx),
        ];
        out.push(JsValue::from(JsArray::from_iter(row, ctx)));
    }
    Ok(JsArray::from_iter(out, ctx).into())
}

/// `setObserving(bool)`: whether any observer is registered.
fn set_observing(_: &JsValue, a: &[JsValue], _: &mut Context) -> JsResult<JsValue> {
    let on = a.first().is_some_and(JsValue::to_boolean);
    with(|st| {
        st.observing = on;
        if !on {
            st.mutations.clear();
        }
    });
    Ok(JsValue::undefined())
}

fn attr_names(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let names: Vec<String> = on_node(a, Vec::new(), |st, id| {
        st.doc.element(id).map(|e| e.attrs.iter().map(|x| x.name.to_string()).collect()).unwrap_or_default()
    });
    Ok(JsArray::from_iter(names.iter().map(|n| s(n)), ctx).into())
}

fn text(_: &JsValue, a: &[JsValue], _: &mut Context) -> JsResult<JsValue> {
    let t = on_node(a, String::new(), |st, id| match &st.doc.node(id).data {
        NodeData::Text(t) | NodeData::Comment(t) => t.clone(),
        _ => st.doc.text_content(id),
    });
    Ok(s(&t))
}

fn set_text(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let t = str_arg(a, 1, ctx)?;
    on_node(a, (), |st, id| {
        trace(st, "setText", id);
        if let NodeData::Text(old) | NodeData::Comment(old) = &st.doc.node(id).data {
            if st.observing {
                let old = old.clone();
                st.mutations.push(MutationRecord {
                    kind: "characterData",
                    target: id,
                    added: Vec::new(),
                    removed: Vec::new(),
                    attribute: None,
                    old_value: Some(old),
                    previous: None,
                    next: None,
                    path: path_of(&st.doc, id),
                });
            }
            st.doc.set_text_content(id, &t);
        } else {
            replace_children(st, id, |st| st.doc.set_text_content(id, &t));
        }
        st.dirty = true;
    });
    Ok(JsValue::undefined())
}

fn inner_html(_: &JsValue, a: &[JsValue], _: &mut Context) -> JsResult<JsValue> {
    Ok(s(&on_node(a, String::new(), |st, id| st.doc.serialize(id, false))))
}

fn outer_html(_: &JsValue, a: &[JsValue], _: &mut Context) -> JsResult<JsValue> {
    Ok(s(&on_node(a, String::new(), |st, id| st.doc.serialize(id, true))))
}

fn set_inner_html(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let html = str_arg(a, 1, ctx)?;
    on_node(a, (), |st, id| {
        trace(st, "setInnerHTML", id);
        replace_children(st, id, |st| st.doc.set_inner_html(id, &html));
        st.dirty = true;
        queue_scripts(st, id, true);
    });
    Ok(JsValue::undefined())
}

// ---------------------------------------------------------------------------------------
// Tree mutation

fn create_element(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let tag = str_arg(a, 0, ctx)?;
    Ok(id_val(Some(with(|st| st.doc.create_element(&tag)))))
}

fn create_text(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let t = str_arg(a, 0, ctx)?;
    Ok(id_val(Some(with(|st| st.doc.create_text(&t)))))
}

fn create_comment(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let t = str_arg(a, 0, ctx)?;
    Ok(id_val(Some(with(|st| st.doc.create(NodeData::Comment(t))))))
}

/// `insertBefore(parent, child, ref | -1)` → whether it succeeded.
fn insert_before(_: &JsValue, a: &[JsValue], _: &mut Context) -> JsResult<JsValue> {
    let (Some(parent), Some(child)) = (id_arg(a, 0), id_arg(a, 1)) else { return Ok(JsValue::from(false)) };
    let reference = id_arg(a, 2);
    let ok = with(|st| {
        if !valid(&st.doc, parent) || !valid(&st.doc, child) || reference.is_some_and(|r| !valid(&st.doc, r)) {
            return false;
        }
        if st.doc.is_connected(child) {
            trace(st, "move", child);
        }
        let was_connected = st.doc.is_connected(child);
        let old_parent = st.doc.node(child).parent;
        let old_siblings = (st.doc.node(child).prev_sibling, st.doc.node(child).next_sibling);
        let ok = st.doc.insert_before(parent, child, reference);
        if ok {
            track_connection(st, child, was_connected);
        }
        if ok {
            st.dirty = true;
            if let Some(op) = old_parent {
                record_children(st, op, Vec::new(), vec![child], old_siblings.0, old_siblings.1);
            }
            let (prev, next) = (st.doc.node(child).prev_sibling, st.doc.node(child).next_sibling);
            record_children(st, parent, vec![child], Vec::new(), prev, next);
            queue_scripts(st, child, false);
        }
        ok
    });
    Ok(JsValue::from(ok))
}

/// A script element inserted into the document, for the runtime to start.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum InsertedScript {
    /// An inline classic script: runs at the runtime's next checkpoint.
    Classic { node: NodeId, source: String },
    /// `<script type=module>`, external (`url`) or inline.
    Module { node: NodeId, url: Option<String>, source: String },
}

/// Starts scripts once they're connected: `<script src>` loads through the host, and
/// inline classic and all module scripts are queued for the runtime. Scripts created
/// by `innerHTML` (`by_parser`) don't run inline, as in browsers.
fn queue_scripts(st: &mut State, root: NodeId, by_parser: bool) {
    if by_parser {
        // Parsed inline scripts never run, even if moved into the page later (this
        // also covers `DOMParser` documents, which are parsed detached).
        let parsed: Vec<NodeId> = st
            .doc
            .descendants(root)
            .filter(|&n| st.doc.element(n).is_some_and(|e| &*e.name == "script" && e.attr("src").is_none()))
            .collect();
        st.started_scripts.extend(parsed);
    }
    if !st.doc.is_connected(root) {
        return;
    }
    let candidates: Vec<NodeId> = std::iter::once(root).chain(st.doc.descendants(root)).collect();
    for n in candidates {
        let Some(e) = st.doc.element(n) else { continue };
        if &*e.name != "script" {
            continue;
        }
        let ty = e.attr("type").map(|t| t.trim().to_ascii_lowercase());
        let module = ty.as_deref() == Some("module");
        if !module && (!crate::is_classic_script(ty.as_deref()) || e.attr("nomodule").is_some()) {
            continue;
        }
        let src = e.attr("src").map(|s| s.trim().to_string());
        if (src.is_none() && by_parser) || !st.started_scripts.insert(n) {
            continue;
        }
        let url = src.as_deref().and_then(|s| st.url.join(s).ok()).map(|u| u.to_string());
        match (module, url) {
            (true, url) => {
                let source = if url.is_none() { st.doc.text_content(n) } else { String::new() };
                st.inserted_scripts.push(InsertedScript::Module { node: n, url, source });
            }
            (false, Some(url)) => st.requests.push(HostRequest::LoadScript { node: n, url }),
            (false, None) if src.is_none() => {
                let source = st.doc.text_content(n);
                if !source.trim().is_empty() {
                    st.inserted_scripts.push(InsertedScript::Classic { node: n, source });
                }
            }
            (false, None) => {}
        }
    }
}

fn remove(_: &JsValue, a: &[JsValue], _: &mut Context) -> JsResult<JsValue> {
    on_node(a, (), |st, id| {
        let was_connected = st.doc.is_connected(id);
        trace(st, "remove", id);
        let (parent, prev, next) = (st.doc.node(id).parent, st.doc.node(id).prev_sibling, st.doc.node(id).next_sibling);
        st.doc.detach(id);
        track_connection(st, id, was_connected);
        if let Some(p) = parent {
            record_children(st, p, Vec::new(), vec![id], prev, next);
        }
        st.dirty = true;
    });
    Ok(JsValue::undefined())
}

/// Records custom-element-named elements in `root`'s shadow-including subtree whose
/// connection changed (it was `was_connected` before the mutation).
fn track_connection(st: &mut State, root: NodeId, was_connected: bool) {
    let now = st.doc.is_connected(root);
    if now == was_connected {
        return;
    }
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        if st.doc.element(n).is_some_and(|e| e.name.contains('-')) {
            st.ce_reactions.push((n, now));
        }
        if let Some(r) = st.doc.shadow_root(n) {
            stack.push(r);
        }
        stack.extend(st.doc.children(n));
    }
}

/// `attachShadow(host)` → the shadow root's id (`null` if it can't have one).
fn attach_shadow(_: &JsValue, a: &[JsValue], _: &mut Context) -> JsResult<JsValue> {
    let id = on_node(a, None, |st, host| {
        st.doc.element(host)?;
        if st.doc.shadow_root(host).is_some() || st.doc.shadow_host(host).is_some() {
            return None;
        }
        st.dirty = true;
        Some(st.doc.attach_shadow(host))
    });
    Ok(id_val(id))
}

fn shadow_root_of(_: &JsValue, a: &[JsValue], _: &mut Context) -> JsResult<JsValue> {
    Ok(id_val(on_node(a, None, |st, n| st.doc.shadow_root(n))))
}

fn shadow_host_of(_: &JsValue, a: &[JsValue], _: &mut Context) -> JsResult<JsValue> {
    Ok(id_val(on_node(a, None, |st, n| st.doc.shadow_host(n))))
}

fn assigned_nodes(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let list = on_node(a, Vec::new(), |st, n| st.doc.assigned_nodes(n));
    Ok(ids(list.into_iter(), ctx))
}

fn assigned_slot(_: &JsValue, a: &[JsValue], _: &mut Context) -> JsResult<JsValue> {
    Ok(id_val(on_node(a, None, |st, n| if st.doc.has_shadow_roots() { st.doc.assigned_slot(n) } else { None })))
}

/// `elementsNamed(name, root?)`: elements called `name` (`*`: all) under `root` (default:
/// the document), shadow trees included, in tree order.
fn elements_named(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let name = str_arg(a, 0, ctx)?;
    let root = id_arg(a, 1).unwrap_or(Document::ROOT);
    let list = with(|st| {
        if !valid(&st.doc, root) {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut stack: Vec<NodeId> = st.doc.children(root).collect::<Vec<_>>().into_iter().rev().collect();
        if let Some(r) = st.doc.shadow_root(root) {
            stack.push(r);
        }
        while let Some(n) = stack.pop() {
            if out.len() > st.doc.len() {
                break;
            }
            if st.doc.element(n).is_some_and(|e| name == "*" || *e.name == *name) && st.doc.shadow_host(n).is_none() {
                out.push(n);
            }
            // Template contents are inert: never upgraded, never found.
            if st.doc.element(n).is_some_and(|e| &*e.name == "template") {
                continue;
            }
            stack.extend(st.doc.children(n).collect::<Vec<_>>().into_iter().rev());
            if let Some(r) = st.doc.shadow_root(n) {
                stack.push(r);
            }
        }
        out
    });
    Ok(ids(list.into_iter(), ctx))
}

/// `takeCeReactions()` → [[id, connected], …].
fn take_ce_reactions(_: &JsValue, _: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let list = with(|st| std::mem::take(&mut st.ce_reactions));
    let rows: Vec<JsValue> =
        list.into_iter().map(|(n, c)| JsArray::from_iter([JsValue::from(n.0 as f64), JsValue::from(c)], ctx).into()).collect();
    Ok(JsArray::from_iter(rows, ctx).into())
}

fn clone_node(_: &JsValue, a: &[JsValue], _: &mut Context) -> JsResult<JsValue> {
    let deep = a.get(1).is_some_and(JsValue::to_boolean);
    Ok(id_val(on_node(a, None, |st, id| Some(st.doc.clone_node(id, deep)))))
}

// ---------------------------------------------------------------------------------------
// Queries

/// `qsa(scope, selector, firstOnly)` → array of ids, or `null` for an invalid selector.
fn qsa(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let sel = str_arg(a, 1, ctx)?;
    let first = a.get(2).is_some_and(JsValue::to_boolean);
    let Some(list) = selectors(&sel) else { return Ok(JsValue::null()) };
    let found: Vec<NodeId> = on_node(a, Vec::new(), |st, scope| {
        let doc = &st.doc;
        let it = doc.descendants(scope).filter(|&n| doc.node(n).is_element() && list.iter().any(|s| s.matches_in(doc, &st.estate, n)));
        if first { it.take(1).collect() } else { it.collect() }
    });
    Ok(ids(found.into_iter(), ctx))
}

fn matches(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let sel = str_arg(a, 1, ctx)?;
    let Some(list) = selectors(&sel) else { return Ok(JsValue::null()) };
    Ok(JsValue::from(on_node(a, false, |st, id| list.iter().any(|s| s.matches_in(&st.doc, &st.estate, id)))))
}

fn by_id(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let want = str_arg(a, 0, ctx)?;
    let found =
        with(|st| st.doc.descendants(Document::ROOT).find(|&n| st.doc.element(n).is_some_and(|e| e.id.as_deref() == Some(want.as_str()))));
    Ok(id_val(found))
}

fn doc_el(_: &JsValue, _: &[JsValue], _: &mut Context) -> JsResult<JsValue> {
    Ok(id_val(with(|st| st.doc.document_element())))
}

fn head(_: &JsValue, _: &[JsValue], _: &mut Context) -> JsResult<JsValue> {
    Ok(id_val(with(|st| st.doc.find_element("head"))))
}

fn body(_: &JsValue, _: &[JsValue], _: &mut Context) -> JsResult<JsValue> {
    Ok(id_val(with(|st| st.doc.find_element("body"))))
}

fn title(_: &JsValue, _: &[JsValue], _: &mut Context) -> JsResult<JsValue> {
    Ok(s(&with(|st| st.doc.title().unwrap_or_default())))
}

fn set_title(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let t = str_arg(a, 0, ctx)?;
    with(|st| {
        let el = match st.doc.find_element("title") {
            Some(e) => e,
            None => {
                let e = st.doc.create_element("title");
                if let Some(h) = st.doc.find_element("head") {
                    st.doc.insert_before(h, e, None);
                }
                e
            }
        };
        st.doc.set_text_content(el, &t);
        st.dirty = true;
    });
    Ok(JsValue::undefined())
}

// ---------------------------------------------------------------------------------------
// Window, location, timers, console, network

fn href(_: &JsValue, _: &[JsValue], _: &mut Context) -> JsResult<JsValue> {
    Ok(s(with(|st| st.url.to_string()).as_str()))
}

fn resolve(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let u = str_arg(a, 0, ctx)?;
    Ok(with(|st| st.url.join(&u).map(|u| s(u.as_str())).unwrap_or_else(|_| s(&u))))
}

/// `urlParts(url, base)` → [href, protocol, host, hostname, port, pathname, search, hash, origin]
/// or null for an invalid URL.
pub(crate) fn url_parts(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let input = str_arg(a, 0, ctx)?;
    let base = str_arg(a, 1, ctx)?;
    let parsed = if base.is_empty() { Url::parse(&input) } else { Url::parse(&base).and_then(|b| b.join(&input)) };
    let Ok(u) = parsed else { return Ok(JsValue::null()) };
    let host = u.host_str().unwrap_or("").to_string();
    let port = u.port().map(|p| p.to_string()).unwrap_or_default();
    let full_host = if port.is_empty() { host.clone() } else { format!("{host}:{port}") };
    let parts = [
        u.as_str().to_string(),
        format!("{}:", u.scheme()),
        full_host,
        host,
        port,
        u.path().to_string(),
        u.query().map(|q| format!("?{q}")).unwrap_or_default(),
        u.fragment().map(|f| format!("#{f}")).unwrap_or_default(),
        u.origin().ascii_serialization(),
    ];
    Ok(JsArray::from_iter(parts.iter().map(|p| s(p)), ctx).into())
}

fn navigate(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let u = str_arg(a, 0, ctx)?;
    with(|st| {
        if let Ok(abs) = st.url.join(&u) {
            st.requests.push(HostRequest::Navigate(abs.to_string()));
        }
    });
    Ok(JsValue::undefined())
}

/// `history.pushState`: changes the document URL without navigating.
fn set_url(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let u = str_arg(a, 0, ctx)?;
    with(|st| {
        if let Ok(abs) = st.url.join(&u) {
            // Same-origin only, as in browsers.
            if abs.origin() == st.url.origin() {
                st.url = abs;
            }
        }
    });
    Ok(JsValue::undefined())
}

fn viewport(_: &JsValue, _: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let (w, h) = with(|st| st.viewport);
    Ok(JsArray::from_iter([JsValue::from(w as f64), JsValue::from(h as f64)], ctx).into())
}

/// `rect(id)`: the element's border box `[x, y, w, h]` in page coordinates from the last
/// layout, or `null` if it has no box.
fn rect(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let id = NodeId(a.first().map_or(Ok(0.0), |v| v.to_number(ctx))? as u32);
    match with(|st| st.geometry.get(&id).copied()) {
        Some(r) => Ok(JsArray::from_iter(r.iter().map(|v| JsValue::from(*v as f64)), ctx).into()),
        None => Ok(JsValue::null()),
    }
}

/// `[scrollX, scrollY, pageWidth, pageHeight]`.
fn scroll_state(_: &JsValue, _: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let ((x, y), (w, h)) = with(|st| (st.scroll, st.page_size));
    Ok(JsArray::from_iter([x, y, w, h].map(|v| JsValue::from(v as f64)), ctx).into())
}

/// `scrollTo(x, y)`: asks the browser to scroll the page.
fn scroll_to(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let x = a.first().map_or(Ok(0.0), |v| v.to_number(ctx))? as f32;
    let y = a.get(1).map_or(Ok(0.0), |v| v.to_number(ctx))? as f32;
    let (x, y) = (if x.is_finite() { x.max(0.0) } else { 0.0 }, if y.is_finite() { y.max(0.0) } else { 0.0 });
    with(|st| {
        st.requests.retain(|r| !matches!(r, HostRequest::Scroll { .. }));
        st.requests.push(HostRequest::Scroll { x, y });
        st.scroll = (x, y);
    });
    Ok(JsValue::undefined())
}

/// Local storage per origin: `lsGet(key)`, `lsKeys()`, `lsSet(key, value)` (false when over
/// the quota), `lsRemove(key)`, `lsClear()`. Writes are also sent to the browser.
fn ls_get(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let k = str_arg(a, 0, ctx)?;
    Ok(with(|st| st.local_storage.iter().find(|(ik, _)| *ik == k).map_or(JsValue::null(), |(_, v)| s(v))))
}

fn ls_keys(_: &JsValue, _: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let keys: Vec<JsValue> = with(|st| st.local_storage.iter().map(|(k, _)| s(k)).collect());
    Ok(JsArray::from_iter(keys, ctx).into())
}

/// Quota per origin in UTF-16 code units (the browser enforces the same).
const LOCAL_STORAGE_QUOTA: usize = 5 * 1024 * 1024;

fn ls_set(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let (k, v) = (str_arg(a, 0, ctx)?, str_arg(a, 1, ctx)?);
    let units = |x: &str| x.encode_utf16().count();
    Ok(JsValue::from(with(|st| {
        let pos = st.local_storage.iter().position(|(ik, _)| *ik == k);
        let used: usize = st.local_storage.iter().map(|(a, b)| units(a) + units(b)).sum();
        let freed = pos.map_or(0, |i| units(&st.local_storage[i].0) + units(&st.local_storage[i].1));
        if used - freed + units(&k) + units(&v) > LOCAL_STORAGE_QUOTA {
            return false;
        }
        match pos {
            Some(i) if st.local_storage[i].1 == v => return true,
            Some(i) => st.local_storage[i].1 = v.clone(),
            None => st.local_storage.push((k.clone(), v.clone())),
        }
        if st.local_storage_persists {
            st.requests.push(HostRequest::Storage { key: Some(k), value: Some(v) });
        }
        true
    })))
}

fn ls_remove(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let k = str_arg(a, 0, ctx)?;
    with(|st| {
        if let Some(i) = st.local_storage.iter().position(|(ik, _)| *ik == k) {
            st.local_storage.remove(i);
            if st.local_storage_persists {
                st.requests.push(HostRequest::Storage { key: Some(k), value: None });
            }
        }
    });
    Ok(JsValue::undefined())
}

fn ls_clear(_: &JsValue, _: &[JsValue], _: &mut Context) -> JsResult<JsValue> {
    with(|st| {
        if !st.local_storage.is_empty() {
            st.local_storage.clear();
            if st.local_storage_persists {
                st.requests.push(HostRequest::Storage { key: None, value: None });
            }
        }
    });
    Ok(JsValue::undefined())
}

/// `wsOpen(url, protocols)` → the socket's id.
fn ws_open(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let url = str_arg(a, 0, ctx)?;
    let mut protocols = Vec::new();
    if let Some(list) = a.get(1).and_then(JsValue::as_object) {
        let list = JsArray::from_object(list.clone())?;
        for i in 0..list.length(ctx)? {
            protocols.push(list.get(i, ctx)?.to_string(ctx)?.to_std_string_escaped());
        }
    }
    Ok(JsValue::from(with(|st| {
        let id = st.next_socket;
        st.next_socket += 1;
        st.requests.push(HostRequest::WsOpen { id, url, protocols });
        id
    })))
}

/// `wsSend(id, data)`: a string is a text message, a Uint8Array a binary one.
fn ws_send(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let id = a.first().map_or(Ok(0.0), |v| v.to_number(ctx))? as u32;
    let data = match a.get(1).and_then(JsValue::as_object) {
        Some(o) => WsData::Binary(boa_engine::object::builtins::JsUint8Array::from_object(o.clone())?.to_vec(ctx)?),
        None => WsData::Text(str_arg(a, 1, ctx)?),
    };
    with(|st| st.requests.push(HostRequest::WsSend { id, data }));
    Ok(JsValue::undefined())
}

/// `loadImage(url)`: an `<img>` shows this (absolute) URL; the host fetches it and
/// answers with [`crate::Runtime::image_loaded`].
fn load_image(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let url = str_arg(a, 0, ctx)?;
    if url.len() <= MAX_IMAGE_URL {
        with(|st| st.requests.push(HostRequest::LoadImage { url }));
    }
    Ok(JsValue::undefined())
}

/// `data:` URLs past this length aren't sent to the host.
const MAX_IMAGE_URL: usize = 1 << 20;

/// `wsClose(id, code, reason)` (`code` -1: none).
fn ws_close(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let id = a.first().map_or(Ok(0.0), |v| v.to_number(ctx))? as u32;
    let code = a.get(1).map_or(Ok(-1.0), |v| v.to_number(ctx))?;
    let reason = str_arg(a, 2, ctx)?;
    let code = (0.0..=65535.0).contains(&code).then_some(code as u16);
    with(|st| st.requests.push(HostRequest::WsClose { id, code, reason }));
    Ok(JsValue::undefined())
}

/// `decodeUtf8(bytes)`: a Uint8Array as UTF-8 text (invalid sequences become U+FFFD; a
/// leading byte-order mark is dropped). Fast path for `Response.text()` and friends.
fn decode_utf8(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let Some(obj) = a.first().and_then(JsValue::as_object) else { return Ok(s("")) };
    let bytes = boa_engine::object::builtins::JsUint8Array::from_object(obj.clone())?.to_vec(ctx)?;
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes);
    Ok(s(&String::from_utf8_lossy(bytes)))
}

/// `postMessage(kind, child, data, targetOrigin)`: `kind` is `parent`, `top` or `child` (then
/// `child` is the `<iframe>` element's id); `data` is already serialized.
fn post_message(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let kind = str_arg(a, 0, ctx)?;
    let target = match kind.as_str() {
        "parent" => MessageTarget::Parent,
        "top" => MessageTarget::Top,
        _ => match id_arg(a, 1) {
            Some(n) => MessageTarget::Child(n),
            None => return Ok(JsValue::undefined()),
        },
    };
    let data = str_arg(a, 2, ctx)?;
    let target_origin = str_arg(a, 3, ctx)?;
    with(|st| st.requests.push(HostRequest::PostMessage { target, data, target_origin }));
    Ok(JsValue::undefined())
}

fn match_media(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let q = str_arg(a, 0, ctx)?;
    let (w, h) = with(|st| st.viewport);
    let mc = MediaContext { width: w, height: h, ..Default::default() };
    Ok(JsValue::from(MediaList::parse(&parse_values(&q)).matches(&mc)))
}

/// `cssSupports(property, value)`: whether Oxide's cascade understands the declaration.
fn css_supports(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let p = str_arg(a, 0, ctx)?;
    let v = str_arg(a, 1, ctx)?;
    Ok(JsValue::from(oxide_css::supports(&p, &v)))
}

/// `allCollection(proto)`: an object with `[[IsHTMLDDA]]` (Annex B) for `document.all`:
/// `typeof` gives "undefined", it's falsy and `== null`, yet it isn't `=== undefined`.
fn all_collection(_: &JsValue, a: &[JsValue], _: &mut Context) -> JsResult<JsValue> {
    let proto = a.first().and_then(JsValue::as_object);
    Ok(JsObject::from_proto_and_data(proto, IsHTMLDDA).into())
}

fn now(_: &JsValue, _: &[JsValue], _: &mut Context) -> JsResult<JsValue> {
    Ok(JsValue::from(with(|st| st.start.elapsed().as_secs_f64() * 1000.0)))
}

/// `setTimer(ms, repeat)` → id.
fn set_timer(_: &JsValue, a: &[JsValue], _: &mut Context) -> JsResult<JsValue> {
    let ms = a.first().and_then(JsValue::as_number).filter(|n| n.is_finite()).unwrap_or(0.0).max(0.0);
    let repeat = a.get(1).is_some_and(JsValue::to_boolean);
    let id = with(|st| {
        let id = st.next_timer;
        st.next_timer += 1;
        // Intervals below 4 ms are clamped, as browsers do, so loops can't spin.
        let d = Duration::from_secs_f64(ms / 1000.0);
        let interval = repeat.then(|| d.max(Duration::from_millis(4)));
        st.timers.push(Timer { due: Instant::now() + d, id, interval });
        id
    });
    Ok(JsValue::from(id as f64))
}

fn clear_timer(_: &JsValue, a: &[JsValue], _: &mut Context) -> JsResult<JsValue> {
    if let Some(id) = a.first().and_then(JsValue::as_number) {
        with(|st| st.cancelled.insert(id as u32));
    }
    Ok(JsValue::undefined())
}

// ---------------------------------------------------------------------------------------
// Dedicated workers (see worker.rs)

fn hub() -> Option<std::sync::Arc<crate::worker::Hub>> {
    with(|st| st.workers.clone())
}

/// `workerStart(id, url, source, name, navigatorJson)`: starts a worker. `source` is the
/// script of a `blob:` URL (else null: the worker fetches `url`). False when workers
/// aren't available or too many are running.
fn worker_start(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let id = a.first().and_then(JsValue::as_number).unwrap_or(0.0) as u32;
    let href = str_arg(a, 1, ctx)?;
    let source = match a.get(2) {
        Some(v) if !v.is_null() && !v.is_undefined() => Some(v.to_string(ctx)?.to_std_string_escaped()),
        _ => None,
    };
    let name = str_arg(a, 3, ctx)?;
    let navigator = str_arg(a, 4, ctx)?;
    let (Some(hub), Ok(url)) = (hub(), Url::parse(&href)) else { return Ok(JsValue::from(false)) };
    // Workers run the page's own scripts: same origin, or a blob the page made.
    let page_origin = with(|st| st.url.origin());
    let allowed = url.origin() == page_origin || (url.scheme() == "blob" && source.is_some());
    if !allowed {
        return Ok(JsValue::from(false));
    }
    Ok(JsValue::from(hub.start(id, url, source, name, navigator)))
}

fn worker_post(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let id = a.first().and_then(JsValue::as_number).unwrap_or(0.0) as u32;
    let data = str_arg(a, 1, ctx)?;
    let ports = crate::worker::ids_arg(a, 2, ctx)?;
    if let Some(hub) = hub() {
        hub.page_post(id, data, ports);
    }
    Ok(JsValue::undefined())
}

fn worker_terminate(_: &JsValue, a: &[JsValue], _: &mut Context) -> JsResult<JsValue> {
    let id = a.first().and_then(JsValue::as_number).unwrap_or(0.0) as u32;
    if let Some(hub) = hub() {
        hub.terminate(id);
    }
    Ok(JsValue::undefined())
}

fn port_send(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let port = a.first().and_then(JsValue::as_number).unwrap_or(0.0) as u64;
    let data = str_arg(a, 1, ctx)?;
    let ports = crate::worker::ids_arg(a, 2, ctx)?;
    if let Some(hub) = hub() {
        hub.page_port_send(port, data, ports);
    }
    Ok(JsValue::undefined())
}

/// A process-wide port id owned by the page. Without workers ids are still unique, but
/// nothing can be sent to them (every port stays in this engine).
fn new_port_id(_: &JsValue, _: &[JsValue], _: &mut Context) -> JsResult<JsValue> {
    static LOCAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1 << 40);
    let id = match hub() {
        Some(hub) => hub.page_new_port(),
        None => LOCAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
    };
    Ok(JsValue::from(id as f64))
}

/// `n` bytes (at most 65,536) from the OS's cryptographically secure generator, for
/// `crypto.getRandomValues` (pages and workers).
pub(crate) fn random_bytes(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let n = a.first().and_then(JsValue::as_number).filter(|n| n.is_finite()).unwrap_or(0.0).clamp(0.0, 65536.0) as usize;
    let mut buf = vec![0u8; n];
    getrandom::fill(&mut buf).map_err(|e| boa_engine::JsNativeError::error().with_message(format!("no random source: {e}")))?;
    Ok(JsArray::from_iter(buf.into_iter().map(|b| JsValue::from(b as f64)), ctx).into())
}

fn log(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let level = match str_arg(a, 0, ctx)?.as_str() {
        "warn" => LogLevel::Warn,
        "error" => LogLevel::Error,
        "debug" => LogLevel::Debug,
        _ => LogLevel::Log,
    };
    let msg = str_arg(a, 1, ctx)?;
    with(|st| {
        if st.console.len() < 2000 {
            st.console.push((level, msg));
        }
    });
    Ok(JsValue::undefined())
}

/// A request body from JS: a UTF-8 string, or (`binary`) a "byte string" with one char
/// per byte, as the prelude produces from typed arrays and blobs.
fn body_bytes(v: Option<&JsValue>, binary: bool, ctx: &mut Context) -> JsResult<Option<Vec<u8>>> {
    let Some(v) = v.filter(|v| !v.is_undefined() && !v.is_null()) else { return Ok(None) };
    let s = v.to_string(ctx)?.to_std_string_escaped();
    Ok(Some(if binary { s.chars().map(|c| c as u32 as u8).collect() } else { s.into_bytes() }))
}

/// `fetch(url, method, body, headers[k, v, …], binaryBody, mode, credentials)` → id.
fn fetch(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let url = str_arg(a, 0, ctx)?;
    let method = str_arg(a, 1, ctx)?.to_ascii_uppercase();
    let binary = a.get(4).is_some_and(JsValue::to_boolean);
    let body = body_bytes(a.get(2), binary, ctx)?;
    let mut headers = Vec::new();
    if let Some(arr) = a.get(3).and_then(JsValue::as_object) {
        let len = arr.get(js_string!("length"), ctx)?.to_number(ctx)? as u32;
        let mut i = 0;
        while i + 1 < len {
            let k = arr.get(i, ctx)?.to_string(ctx)?.to_std_string_escaped();
            let v = arr.get(i + 1, ctx)?.to_string(ctx)?.to_std_string_escaped();
            headers.push((k, v));
            i += 2;
        }
    }
    let opt = |i: usize, ctx: &mut Context, default: &str| -> JsResult<String> {
        match a.get(i).filter(|v| !v.is_undefined() && !v.is_null()) {
            Some(v) => Ok(v.to_string(ctx)?.to_std_string_escaped()),
            None => Ok(default.to_string()),
        }
    };
    let mode = opt(5, ctx, "cors")?;
    let credentials = opt(6, ctx, "same-origin")?;
    let id = with(|st| {
        let id = st.next_fetch;
        st.next_fetch += 1;
        let url = st.url.join(&url).map(|u| u.to_string()).unwrap_or(url);
        st.requests.push(HostRequest::Fetch {
            id,
            url,
            method: if method.is_empty() { "GET".into() } else { method },
            body,
            headers,
            mode,
            credentials,
        });
        id
    });
    Ok(JsValue::from(id as f64))
}

/// `submit(url, contentType, body, binary)`: a POST form navigation.
fn submit(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let u = str_arg(a, 0, ctx)?;
    let content_type = str_arg(a, 1, ctx)?;
    let binary = a.get(3).is_some_and(JsValue::to_boolean);
    let body = body_bytes(a.get(2), binary, ctx)?.unwrap_or_default();
    with(|st| {
        if let Ok(abs) = st.url.join(&u) {
            st.requests.push(HostRequest::Submit { url: abs.to_string(), content_type, body });
        }
    });
    Ok(JsValue::undefined())
}

/// `document.cookie` (getter): asks the host, which owns the cookie jar.
fn get_cookie(_: &JsValue, _: &[JsValue], _: &mut Context) -> JsResult<JsValue> {
    Ok(s(&with(|st| st.cookies.as_ref().map(|c| c.get(&st.url)).unwrap_or_default())))
}

/// `document.cookie = "name=value; …"`.
fn set_cookie(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let v = str_arg(a, 0, ctx)?;
    with(|st| {
        if let Some(c) = &st.cookies {
            c.set(&st.url, &v);
        }
    });
    Ok(JsValue::undefined())
}

// ---------------------------------------------------------------------------------------
// Canvas 2D (see `canvas.rs` for the path and paint encodings)

/// `cssColor(text)` → [r, g, b, a] (0–255, alpha 0–1), or `null` if it isn't a colour.
/// `currentcolor` is black (canvases resolve it against their element; good enough).
fn css_color(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let text = str_arg(a, 0, ctx)?;
    let c = match oxide_css::values::color(&parse_values(&text)) {
        Some(oxide_css::values::ColorValue::Rgba(c)) => c,
        Some(oxide_css::values::ColorValue::CurrentColor) => oxide_css::values::Rgba::BLACK,
        None => return Ok(JsValue::null()),
    };
    let v = [c.r as f64, c.g as f64, c.b as f64, c.a as f64 / 255.0].map(JsValue::from);
    Ok(JsArray::from_iter(v, ctx).into())
}

/// A JS array (or typed array) of numbers.
fn nums(v: Option<&JsValue>, ctx: &mut Context) -> JsResult<Vec<f64>> {
    let Some(obj) = v.and_then(JsValue::as_object) else { return Ok(Vec::new()) };
    if let Ok(a) = boa_engine::object::builtins::JsFloat64Array::from_object(obj.clone()) {
        return Ok(a.iter(ctx).collect());
    }
    let a = JsArray::from_object(obj.clone())?;
    let n = a.length(ctx)?.min(1 << 24);
    let mut out = Vec::with_capacity(n as usize);
    for i in 0..n {
        out.push(a.get(i, ctx)?.to_number(ctx)?);
    }
    Ok(out)
}

fn num(a: &[JsValue], i: usize, ctx: &mut Context) -> JsResult<f64> {
    a.get(i).map_or(Ok(0.0), |v| v.to_number(ctx))
}

/// Runs `f` on canvas `a[0]`'s bitmap, if it has one.
fn on_canvas(a: &[JsValue], f: impl FnOnce(&mut crate::canvas::Canvas)) {
    if let Some(n) = id_arg(a, 0) {
        with(|st| {
            if let Some(c) = st.canvases.get_mut(n) {
                f(c);
            }
        });
    }
}

fn cv_reset(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let (w, h) = (num(a, 1, ctx)?.clamp(0.0, 1e6) as u32, num(a, 2, ctx)?.clamp(0.0, 1e6) as u32);
    if let Some(n) = id_arg(a, 0) {
        with(|st| st.canvases.reset(n, w, h));
    }
    Ok(JsValue::undefined())
}

fn cv_fill(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let (p, paint) = (nums(a.get(1), ctx)?, nums(a.get(2), ctx)?);
    let even_odd = a.get(3).is_some_and(JsValue::to_boolean);
    if let (Some(p), Some(paint)) = (crate::canvas::path(&p), crate::canvas::paint(&paint)) {
        on_canvas(a, |c| c.fill(&p, &paint, even_odd));
    }
    Ok(JsValue::undefined())
}

fn cv_stroke(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let (p, paint) = (nums(a.get(1), ctx)?, nums(a.get(2), ctx)?);
    let (width, cap, join, miter) = (num(a, 3, ctx)? as f32, num(a, 4, ctx)? as u8, num(a, 5, ctx)? as u8, num(a, 6, ctx)? as f32);
    let dashes: Vec<f32> = nums(a.get(7), ctx)?.into_iter().map(|d| d as f32).collect();
    let offset = num(a, 8, ctx)? as f32;
    if let (Some(p), Some(paint)) = (crate::canvas::path(&p), crate::canvas::paint(&paint)) {
        on_canvas(a, |c| c.stroke(&p, &paint, width, cap, join, miter, &dashes, offset));
    }
    Ok(JsValue::undefined())
}

fn cv_clear(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    if let Some(p) = crate::canvas::path(&nums(a.get(1), ctx)?) {
        on_canvas(a, |c| c.clear(&p));
    }
    Ok(JsValue::undefined())
}

fn cv_clip(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let even_odd = a.get(2).is_some_and(JsValue::to_boolean);
    if let Some(p) = crate::canvas::path(&nums(a.get(1), ctx)?) {
        on_canvas(a, |c| c.clip(&p, even_odd));
    }
    Ok(JsValue::undefined())
}

fn cv_save(_: &JsValue, a: &[JsValue], _: &mut Context) -> JsResult<JsValue> {
    on_canvas(a, |c| c.save());
    Ok(JsValue::undefined())
}

fn cv_restore(_: &JsValue, a: &[JsValue], _: &mut Context) -> JsResult<JsValue> {
    on_canvas(a, |c| c.restore());
    Ok(JsValue::undefined())
}

/// `cvText(id, text, x, y, font, align, baseline, maxWidth, transform, paint, stroke, lineWidth)`.
fn cv_text(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let text = str_arg(a, 1, ctx)?;
    let (x, y) = (num(a, 2, ctx)? as f32, num(a, 3, ctx)? as f32);
    let Some(font) = crate::canvas::parse_font(&str_arg(a, 4, ctx)?) else { return Ok(JsValue::undefined()) };
    let (align, baseline) = (num(a, 5, ctx)? as u8, num(a, 6, ctx)? as u8);
    let max = num(a, 7, ctx)?;
    let xf = nums(a.get(8), ctx)?;
    let Ok(xf) = <[f64; 6]>::try_from(xf.as_slice()) else { return Ok(JsValue::undefined()) };
    let paint = nums(a.get(9), ctx)?;
    let stroke = a.get(10).is_some_and(JsValue::to_boolean);
    let width = num(a, 11, ctx)? as f32;
    let max = (max > 0.0 && max.is_finite()).then_some(max as f32);
    let path = crate::canvas::text_path(&font, &text, x, y, align, baseline, max, xf.map(|v| v as f32));
    if let (Some(p), Some(paint)) = (path, crate::canvas::paint(&paint)) {
        on_canvas(a, |c| if stroke { c.stroke(&p, &paint, width, 0, 0, 10.0, &[], 0.0) } else { c.fill(&p, &paint, false) });
    }
    Ok(JsValue::undefined())
}

/// `cvMeasure(font, text)` → [width, ascent, descent].
fn cv_measure(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let font =
        crate::canvas::parse_font(&str_arg(a, 0, ctx)?).unwrap_or_else(|| crate::canvas::parse_font("10px sans-serif").expect("valid"));
    let (w, asc, desc) = crate::canvas::measure(&font, &str_arg(a, 1, ctx)?);
    Ok(JsArray::from_iter([w, asc, desc].map(|v| JsValue::from(v as f64)), ctx).into())
}

/// `cvGet(id, x, y, w, h)` → Uint8Array of un-premultiplied RGBA.
fn cv_get(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let (x, y) = (num(a, 1, ctx)? as i64, num(a, 2, ctx)? as i64);
    let (w, h) = (num(a, 3, ctx)?.clamp(0.0, 16384.0) as u32, num(a, 4, ctx)?.clamp(0.0, 16384.0) as u32);
    if (w as u64) * (h as u64) > crate::canvas::MAX_PIXELS {
        return Err(boa_engine::JsNativeError::range().with_message("getImageData: area too large").into());
    }
    let mut out = vec![0u8; (w as usize) * (h as usize) * 4];
    on_canvas(a, |c| out = c.read(x, y, w, h));
    Ok(boa_engine::object::builtins::JsUint8Array::from_iter(out, ctx)?.into())
}

/// `cvPut(id, rgba, w, h, x, y)`.
fn cv_put(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let Some(obj) = a.get(1).and_then(JsValue::as_object) else { return Ok(JsValue::undefined()) };
    let data = boa_engine::object::builtins::JsUint8Array::from_object(obj.clone())?.to_vec(ctx)?;
    let (w, h) = (num(a, 2, ctx)?.max(0.0) as u32, num(a, 3, ctx)?.max(0.0) as u32);
    let (x, y) = (num(a, 4, ctx)? as i64, num(a, 5, ctx)? as i64);
    on_canvas(a, |c| c.write(&data, w, h, x, y));
    Ok(JsValue::undefined())
}

/// `cvDraw(dst, src, [sx, sy, sw, sh], [dx, dy, dw, dh], transform, alpha, blend)`.
fn cv_draw(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let Some(src) = id_arg(a, 1) else { return Ok(JsValue::undefined()) };
    let f4 = |v: Vec<f64>| <[f64; 4]>::try_from(v.as_slice()).ok().map(|a| a.map(|x| x as f32));
    let (Some(s), Some(d)) = (f4(nums(a.get(2), ctx)?), f4(nums(a.get(3), ctx)?)) else { return Ok(JsValue::undefined()) };
    let Ok(xf) = <[f64; 6]>::try_from(nums(a.get(4), ctx)?.as_slice()) else { return Ok(JsValue::undefined()) };
    let (alpha, blend) = (num(a, 5, ctx)? as f32, num(a, 6, ctx)? as usize);
    let Some(pixmap) = with(|st| st.canvases.get_mut(src).map(|c| c.snapshot())) else { return Ok(JsValue::undefined()) };
    on_canvas(a, |c| c.draw(&pixmap, s, d, xf.map(|v| v as f32), alpha, blend));
    Ok(JsValue::undefined())
}

/// `cvPng(id)` → the bitmap as PNG bytes (empty without a bitmap).
fn cv_png(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let mut png = Vec::new();
    on_canvas(a, |c| png = c.png().unwrap_or_default());
    Ok(boa_engine::object::builtins::JsUint8Array::from_iter(png, ctx)?.into())
}

/// Registers every primitive on a global `__oxide` object.
pub(crate) fn register(ctx: &mut Context) -> JsResult<()> {
    let table: &[(&str, boa_engine::native_function::NativeFunctionPointer, usize)] = &[
        ("nodeType", node_type, 1),
        ("nodeName", node_name, 1),
        ("parent", parent, 1),
        ("firstChild", first_child, 1),
        ("lastChild", last_child, 1),
        ("next", next_sibling, 1),
        ("prev", prev_sibling, 1),
        ("childNodes", child_nodes, 1),
        ("children", element_children, 1),
        ("isConnected", is_connected, 1),
        ("getAttr", get_attr, 2),
        ("setAttr", set_attr, 3),
        ("removeAttr", remove_attr, 2),
        ("attrNames", attr_names, 1),
        ("text", text, 1),
        ("setText", set_text, 2),
        ("innerHTML", inner_html, 1),
        ("outerHTML", outer_html, 1),
        ("setInnerHTML", set_inner_html, 2),
        ("createElement", create_element, 1),
        ("createText", create_text, 1),
        ("createComment", create_comment, 1),
        ("insertBefore", insert_before, 3),
        ("remove", remove, 1),
        ("attachShadow", attach_shadow, 1),
        ("shadowRoot", shadow_root_of, 1),
        ("shadowHost", shadow_host_of, 1),
        ("assignedNodes", assigned_nodes, 1),
        ("assignedSlot", assigned_slot, 1),
        ("takeCeReactions", take_ce_reactions, 0),
        ("elementsNamed", elements_named, 2),
        ("cloneNode", clone_node, 2),
        ("mediaCanPlay", media_can_play, 1),
        ("mediaTypeSupported", media_type_supported, 1),
        ("mediaCmd", media_cmd, 5),
        ("setFullscreen", set_fullscreen, 2),
        ("qsa", qsa, 3),
        ("matches", matches, 2),
        ("byId", by_id, 1),
        ("docEl", doc_el, 0),
        ("head", head, 0),
        ("body", body, 0),
        ("title", title, 0),
        ("setTitle", set_title, 1),
        ("href", href, 0),
        ("resolve", resolve, 1),
        ("urlParts", url_parts, 2),
        ("navigate", navigate, 1),
        ("setUrl", set_url, 1),
        ("viewport", viewport, 0),
        ("rect", rect, 1),
        ("scrollState", scroll_state, 0),
        ("scrollTo", scroll_to, 2),
        ("postMessage", post_message, 4),
        ("decodeUtf8", decode_utf8, 1),
        ("lsGet", ls_get, 1),
        ("lsKeys", ls_keys, 0),
        ("lsSet", ls_set, 2),
        ("lsRemove", ls_remove, 1),
        ("lsClear", ls_clear, 0),
        ("wsOpen", ws_open, 2),
        ("wsSend", ws_send, 2),
        ("wsClose", ws_close, 3),
        ("loadImage", load_image, 1),
        ("cvReset", cv_reset, 3),
        ("cvFill", cv_fill, 4),
        ("cvStroke", cv_stroke, 9),
        ("cvClear", cv_clear, 2),
        ("cvClip", cv_clip, 3),
        ("cvSave", cv_save, 1),
        ("cvRestore", cv_restore, 1),
        ("cvText", cv_text, 12),
        ("cvMeasure", cv_measure, 2),
        ("cvGet", cv_get, 5),
        ("cvPut", cv_put, 6),
        ("cvDraw", cv_draw, 7),
        ("cvPng", cv_png, 1),
        ("cssColor", css_color, 1),
        ("matchMedia", match_media, 1),
        ("cssSupports", css_supports, 2),
        ("allCollection", all_collection, 1),
        ("now", now, 0),
        ("setTimer", set_timer, 2),
        ("clearTimer", clear_timer, 1),
        ("log", log, 2),
        ("randomBytes", random_bytes, 1),
        ("workerStart", worker_start, 5),
        ("workerPost", worker_post, 3),
        ("workerTerminate", worker_terminate, 1),
        ("portSend", port_send, 3),
        ("newPortId", new_port_id, 0),
        ("fetch", fetch, 7),
        ("submit", submit, 4),
        ("takeMutations", take_mutations, 0),
        ("setObserving", set_observing, 1),
        ("getCookie", get_cookie, 0),
        ("setCookie", set_cookie, 1),
        ("focused", focused, 0),
        ("setFocus", set_focus_native, 2),
        ("takeChanged", take_changed, 1),
        ("getValue", get_value, 1),
        ("setValue", set_value, 2),
        ("caret", caret, 0),
        ("setCaret", set_caret, 2),
        ("selectionRange", selection_range, 0),
        ("isTextField", is_text_field, 1),
        ("isFocusable", is_focusable, 1),
        ("hovered", hovered, 0),
    ];
    let mut obj = ObjectInitializer::new(ctx);
    for (name, f, len) in table {
        obj.function(NativeFunction::from_fn_ptr(*f), JsString::from(*name), *len);
    }
    let obj = obj.build();
    ctx.register_global_property(js_string!("__oxide"), obj, boa_engine::property::Attribute::all())?;
    Ok(())
}

/// `OXIDE_TRACE_DOM=1`: logs destructive DOM operations (debugging aid).
fn trace(st: &State, op: &str, id: NodeId) {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ON.get_or_init(|| std::env::var_os("OXIDE_TRACE_DOM").is_some()) {
        return;
    }
    let desc = match st.doc.element(id) {
        Some(e) => format!(
            "<{}{}{}> children={}",
            e.name,
            e.id.as_ref().map(|i| format!("#{i}")).unwrap_or_default(),
            e.classes.first().map(|c| format!(".{c}")).unwrap_or_default(),
            st.doc.children(id).count()
        ),
        None => format!("{:?}", st.doc.node(id).data).chars().take(40).collect(),
    };
    eprintln!("[dom] {op} {desc} connected={}", st.doc.is_connected(id));
}

// ---------------------------------------------------------------------------------------
// Focus and form values

impl State {
    /// Moves focus (no events: the prelude dispatches them). Focusing a text field puts
    /// the caret at the end of its value.
    pub fn set_focus(&mut self, node: Option<NodeId>, visible: bool) {
        if self.form.focus == node && self.estate.focus_visible == visible {
            return;
        }
        self.form.focus = node;
        self.estate.focus = node;
        self.estate.focus_visible = visible && node.is_some();
        self.focus_value = node.filter(|&n| oxide_html::form::is_text_field(&self.doc, n)).map(|n| self.form.value(&self.doc, n));
        self.form.caret = self.focus_value.as_ref().map_or(0, |v| v.chars().count());
        self.form.anchor = None;
        self.form.preedit = None;
        self.interaction_dirty = true;
    }

    pub fn value(&self, n: NodeId) -> String {
        self.form.value(&self.doc, n)
    }

    pub fn set_value(&mut self, n: NodeId, v: String) {
        if self.form.focus == Some(n) {
            self.form.caret = v.chars().count();
            self.form.anchor = None;
        }
        self.form.values.insert(n, v);
        self.interaction_dirty = true;
    }
}

fn focused(_: &JsValue, _: &[JsValue], _: &mut Context) -> JsResult<JsValue> {
    Ok(id_val(with(|st| st.form.focus)))
}

fn hovered(_: &JsValue, _: &[JsValue], _: &mut Context) -> JsResult<JsValue> {
    Ok(id_val(with(|st| st.estate.hover)))
}

/// `setFocus(id | -1, visible)`.
fn set_focus_native(_: &JsValue, a: &[JsValue], _: &mut Context) -> JsResult<JsValue> {
    let node = id_arg(a, 0);
    let visible = a.get(1).is_some_and(JsValue::to_boolean);
    with(|st| {
        let node = node.filter(|&n| valid(&st.doc, n));
        st.set_focus(node, visible);
    });
    Ok(JsValue::undefined())
}

/// Whether the focused field's value changed since it gained focus (for `change`).
fn take_changed(_: &JsValue, a: &[JsValue], _: &mut Context) -> JsResult<JsValue> {
    Ok(JsValue::from(on_node(a, false, |st, id| st.focus_value.as_ref().is_some_and(|v| *v != st.value(id)))))
}

fn get_value(_: &JsValue, a: &[JsValue], _: &mut Context) -> JsResult<JsValue> {
    Ok(s(&on_node(a, String::new(), |st, id| st.value(id))))
}

fn set_value(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let v = str_arg(a, 1, ctx)?;
    on_node(a, (), |st, id| st.set_value(id, v));
    Ok(JsValue::undefined())
}

fn caret(_: &JsValue, _: &[JsValue], _: &mut Context) -> JsResult<JsValue> {
    Ok(JsValue::from(with(|st| st.form.caret) as f64))
}

/// `selectionRange()` → [start, end] of the focused field (start == end: no selection).
fn selection_range(_: &JsValue, _: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let (a, b) = with(|st| {
        let c = st.form.caret;
        let a = st.form.anchor.unwrap_or(c);
        (a.min(c), a.max(c))
    });
    Ok(JsArray::from_iter([JsValue::from(a as f64), JsValue::from(b as f64)], ctx).into())
}

/// `setCaret(end, start?)`: puts the caret at `end`, selecting from `start` if given.
fn set_caret(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let n = a.first().map(|v| v.to_number(ctx)).transpose()?.unwrap_or(0.0).max(0.0) as usize;
    let start = match a.get(1) {
        Some(v) if !v.is_undefined() && !v.is_null() => Some(v.to_number(ctx)?.max(0.0) as usize),
        _ => None,
    };
    with(|st| {
        let len = st.form.focus.map_or(0, |f| st.value(f).chars().count());
        st.form.caret = n.min(len);
        st.form.anchor = start.map(|s| s.min(len)).filter(|&s| s != n.min(len));
        st.interaction_dirty = true;
    });
    Ok(JsValue::undefined())
}

fn is_text_field(_: &JsValue, a: &[JsValue], _: &mut Context) -> JsResult<JsValue> {
    Ok(JsValue::from(on_node(a, false, |st, id| oxide_html::form::is_text_field(&st.doc, id))))
}

fn is_focusable(_: &JsValue, a: &[JsValue], _: &mut Context) -> JsResult<JsValue> {
    Ok(JsValue::from(on_node(a, false, |st, id| oxide_html::form::is_focusable(&st.doc, id))))
}

fn path_of(doc: &Document, n: NodeId) -> Vec<NodeId> {
    std::iter::once(n).chain(doc.ancestors(n)).collect()
}

/// `mediaCanPlay(type)`: `canPlayType`'s answer.
fn media_can_play(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let ty = str_arg(a, 0, ctx)?;
    let answer = with(|st| oxide_media::mime::can_play_type(&ty, &st.media_caps));
    Ok(JsValue::from(JsString::from(answer.as_str())))
}

/// `mediaTypeSupported(type)`: `MediaSource.isTypeSupported`.
fn media_type_supported(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let ty = str_arg(a, 0, ctx)?;
    Ok(JsValue::from(with(|st| oxide_media::mime::is_type_supported(&ty, &st.media_caps))))
}

/// `mediaCmd(op, a, b, c, d)`: queues a media engine command (ids are the prelude's).
fn media_cmd(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    use oxide_media::engine::Command as C;
    let op = str_arg(a, 0, ctx)?;
    let num = |i: usize, ctx: &mut Context| -> JsResult<f64> {
        match a.get(i) {
            Some(v) => v.to_number(ctx),
            None => Ok(f64::NAN),
        }
    };
    let id = |x: f64| if x.is_finite() && x >= 0.0 { x as u32 } else { u32::MAX };
    let x = id(num(1, ctx)?);
    let cmd = match op.as_str() {
        "attach" => C::AttachSource { player: x, node: num(2, ctx)? as u64, ms: id(num(3, ctx)?) },
        "attachUrl" => C::AttachUrl { player: x, node: num(2, ctx)? as u64, url: str_arg(a, 3, ctx)? },
        "detach" => C::Detach { player: x },
        "addSourceBuffer" => C::AddSourceBuffer { ms: x, sb: id(num(2, ctx)?), mime: str_arg(a, 3, ctx)? },
        "removeSourceBuffer" => C::RemoveSourceBuffer { sb: x },
        "append" => {
            let Some(obj) = a.get(2).and_then(JsValue::as_object) else { return Ok(JsValue::undefined()) };
            let data = boa_engine::object::builtins::JsUint8Array::from_object(obj.clone())?.to_vec(ctx)?;
            C::Append { sb: x, data }
        }
        "remove" => C::Remove { sb: x, start: num(2, ctx)?, end: num(3, ctx)? },
        "abort" => C::Abort { sb: x },
        "offset" => C::SetTimestampOffset { sb: x, offset: num(2, ctx)? },
        "window" => C::SetAppendWindow { sb: x, start: num(2, ctx)?, end: num(3, ctx)? },
        "duration" => C::SetDuration { ms: x, duration: num(2, ctx)? },
        "eos" => C::EndOfStream { ms: x },
        "play" => C::Play { player: x },
        "pause" => C::Pause { player: x },
        "seek" => C::Seek { player: x, time: num(2, ctx)? },
        "volume" => C::SetVolume { player: x, volume: num(2, ctx)?, muted: a.get(3).is_some_and(JsValue::to_boolean) },
        "rate" => C::SetRate { player: x, rate: num(2, ctx)? },
        _ => return Ok(JsValue::undefined()),
    };
    with(|st| st.requests.push(HostRequest::Media(cmd)));
    Ok(JsValue::undefined())
}

/// `setFullscreen(id, request)`: the element matching `:fullscreen` (-1: none); with
/// `request`, the browser is asked to show it so.
fn set_fullscreen(_: &JsValue, a: &[JsValue], _: &mut Context) -> JsResult<JsValue> {
    let id = id_arg(a, 0);
    let request = a.get(1).is_some_and(JsValue::to_boolean);
    with(|st| {
        if st.estate.fullscreen != id {
            st.estate.fullscreen = id;
            st.interaction_dirty = true;
        }
        if request {
            st.requests.push(HostRequest::Fullscreen(id));
        }
    });
    Ok(JsValue::undefined())
}
