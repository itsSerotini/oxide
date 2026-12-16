//! Native primitives exposed to the prelude as `__oxide.*`.
//!
//! Everything works on node ids (numbers; `null` for none) and strings, which keeps
//! the Rust/JS boundary small. The DOM itself lives in a thread-local [`State`]: one
//! runtime per thread, matching one script thread per tab.

use std::cell::RefCell;
use std::collections::BinaryHeap;
use std::time::{Duration, Instant};

use boa_engine::object::ObjectInitializer;
use boa_engine::object::builtins::JsArray;
use boa_engine::{Context, JsResult, JsString, JsValue, NativeFunction, js_string};
use oxide_css::media::{MediaContext, MediaList};
use oxide_css::parser::parse_values;
use oxide_css::selector::{Selector, parse_list};
use oxide_css::ElementState;
use oxide_html::{Document, FormState, NodeData, NodeId};
use url::Url;

/// Something the runtime needs its host to do.
#[derive(Debug, Clone, PartialEq)]
pub enum HostRequest {
    /// Navigate the tab (a link click, `location.href = …`).
    Navigate(String),
    /// `fetch()` / XHR: answer with [`crate::Runtime::complete_fetch`].
    Fetch { id: u32, url: String, method: String, body: Option<String> },
    /// A `<script src>` was inserted: answer with [`crate::Runtime::run_loaded_script`].
    LoadScript { node: NodeId, url: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
    /// Hover/active/focus state for `:hover` etc. (`estate.focus` mirrors `form.focus`).
    pub estate: ElementState,
    /// Typed values, focus and caret.
    pub form: FormState,
    /// The focused field's value when it gained focus (for `change` on blur).
    pub focus_value: Option<String>,
    /// Element state or form values changed since the last publish.
    pub interaction_dirty: bool,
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
            estate: ElementState::default(),
            form: FormState::default(),
            focus_value: None,
            interaction_dirty: false,
        })
    });
}

pub(crate) fn uninstall() {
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
        st.doc.set_attr(id, &name, &value);
        st.dirty = true;
    });
    Ok(JsValue::undefined())
}

fn remove_attr(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let name = str_arg(a, 1, ctx)?;
    on_node(a, (), |st, id| {
        st.doc.remove_attr(id, &name);
        st.dirty = true;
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
        st.doc.set_text_content(id, &t);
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
        st.doc.set_inner_html(id, &html);
        st.dirty = true;
        queue_scripts(st, id);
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
        let ok = st.doc.insert_before(parent, child, reference);
        if ok {
            st.dirty = true;
            queue_scripts(st, child);
        }
        ok
    });
    Ok(JsValue::from(ok))
}

/// Dynamically inserted `<script src>` elements load once they're connected.
fn queue_scripts(st: &mut State, root: NodeId) {
    if !st.doc.is_connected(root) {
        return;
    }
    let candidates: Vec<NodeId> = std::iter::once(root).chain(st.doc.descendants(root)).collect();
    for n in candidates {
        let Some(e) = st.doc.element(n) else { continue };
        if &*e.name != "script" {
            continue;
        }
        let Some(src) = e.attr("src").map(str::to_string) else { continue };
        if !crate::is_classic_script(e.attr("type")) || !st.started_scripts.insert(n) {
            continue;
        }
        if let Ok(u) = st.url.join(src.trim()) {
            st.requests.push(HostRequest::LoadScript { node: n, url: u.to_string() });
        }
    }
}

fn remove(_: &JsValue, a: &[JsValue], _: &mut Context) -> JsResult<JsValue> {
    on_node(a, (), |st, id| {
        trace(st, "remove", id);
        st.doc.detach(id);
        st.dirty = true;
    });
    Ok(JsValue::undefined())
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
    let found = with(|st| {
        st.doc.descendants(Document::ROOT).find(|&n| st.doc.element(n).is_some_and(|e| e.id.as_deref() == Some(want.as_str())))
    });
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
fn url_parts(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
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

fn match_media(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let q = str_arg(a, 0, ctx)?;
    let (w, h) = with(|st| st.viewport);
    let mc = MediaContext { width: w, height: h, ..Default::default() };
    Ok(JsValue::from(MediaList::parse(&parse_values(&q)).matches(&mc)))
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

/// `fetch(url, method, body)` → request id; the host answers via `__oxide_fetchDone`.
fn fetch(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let url = str_arg(a, 0, ctx)?;
    let method = str_arg(a, 1, ctx)?.to_ascii_uppercase();
    let body = a.get(2).filter(|v| !v.is_undefined() && !v.is_null()).map(|v| v.to_string(ctx)).transpose()?;
    let id = with(|st| {
        let id = st.next_fetch;
        st.next_fetch += 1;
        let url = st.url.join(&url).map(|u| u.to_string()).unwrap_or(url);
        st.requests.push(HostRequest::Fetch {
            id,
            url,
            method: if method.is_empty() { "GET".into() } else { method },
            body: body.map(|b| b.to_std_string_escaped()),
        });
        id
    });
    Ok(JsValue::from(id as f64))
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
        ("cloneNode", clone_node, 2),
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
        ("matchMedia", match_media, 1),
        ("now", now, 0),
        ("setTimer", set_timer, 2),
        ("clearTimer", clear_timer, 1),
        ("log", log, 2),
        ("fetch", fetch, 3),
        ("focused", focused, 0),
        ("setFocus", set_focus_native, 2),
        ("takeChanged", take_changed, 1),
        ("getValue", get_value, 1),
        ("setValue", set_value, 2),
        ("caret", caret, 0),
        ("setCaret", set_caret, 1),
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
        self.interaction_dirty = true;
    }

    pub fn value(&self, n: NodeId) -> String {
        self.form.value(&self.doc, n)
    }

    pub fn set_value(&mut self, n: NodeId, v: String) {
        if self.form.focus == Some(n) {
            self.form.caret = v.chars().count();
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

fn set_caret(_: &JsValue, a: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let n = a.first().map(|v| v.to_number(ctx)).transpose()?.unwrap_or(0.0).max(0.0) as usize;
    with(|st| {
        let len = st.form.focus.map_or(0, |f| st.value(f).chars().count());
        st.form.caret = n.min(len);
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
