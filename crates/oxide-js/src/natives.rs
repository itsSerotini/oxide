//! Native primitives exposed to the prelude as `__oxide.*`.
//!
//! Everything works on node ids (numbers; `null` for none) and strings, which keeps
//! the Rust/JS boundary small. The DOM itself lives in a thread-local [`State`]: one
//! runtime per thread, matching one script thread per tab.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BinaryHeap, HashSet};
use std::rc::Rc;
use std::time::{Duration, Instant};

use oxide_css::ElementState;
use oxide_css::media::MediaList;
use oxide_css::parser::parse_values;
use oxide_css::selector::{Selector, parse_list};
use oxide_html::{Document, FormState, NodeData, NodeId};
use url::Url;

use crate::engine::{Call, Error, Native, Result, Value};
use crate::forms::{self, BodyPart};

/// What a page does to the tab's session history. A document numbers its own entries,
/// from 0 for the one it was loaded into.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum HistoryChange {
    /// `pushState`, or a link to a fragment of the page: a new entry after the current one.
    /// `state` is its `history.state`, serialized (`None`: null, or too much of it).
    Push { url: String, entry: u32, state: Option<String> },
    /// `replaceState`: this entry's address and state are now others.
    Replace { url: String, entry: u32, state: Option<String> },
    /// The page went to another entry of its own.
    At(u32),
    /// `history.go()` to an entry that isn't this document's.
    Go(i32),
}

impl HistoryChange {
    /// Whether it loads another document.
    pub fn is_go(&self) -> bool {
        matches!(self, Self::Go(_))
    }
}

/// Something the runtime needs its host to do.
#[derive(Debug, Clone, PartialEq)]
pub enum HostRequest {
    /// Navigate the tab (a link click, `location.href = …`).
    Navigate(String),
    /// The same, in place of the current history entry (`location.replace()`, a reload).
    Replace(String),
    /// Show something in another window (a link or form with a `target`, `window.open()`).
    OpenTab(OpenTab),
    /// Something else for another window.
    TellWindow {
        target: MessageTarget,
        ask: WindowAsk,
    },
    /// Save what is at this address of the page's origin (a link with `download`).
    Download {
        url: String,
        name: String,
    },
    /// Save something the page made (a `blob:` or `data:` link with `download`).
    SaveData {
        name: String,
        mime: String,
        data: Vec<u8>,
    },
    /// A secondary click the page did nothing about, on a link or a picture.
    Menu {
        link: Option<String>,
        image: Option<String>,
    },
    /// The page moved in, or changed, the tab's session history.
    History(HistoryChange),
    /// Navigate with a POST body (a `method=post` form submission).
    Submit {
        url: String,
        content_type: String,
        body: Vec<BodyPart>,
    },
    /// `fetch()` / XHR: answered by [`crate::HostAnswer::Fetch`]s. `mode` and
    /// `credentials` are the Fetch API's (`cors`/`no-cors`/`same-origin`,
    /// `omit`/`same-origin`/`include`), as are `redirect` (`follow`/`error`/`manual`) and
    /// `cache`; the host enforces CORS.
    Fetch {
        id: u32,
        url: String,
        method: String,
        body: Option<Vec<BodyPart>>,
        headers: Vec<(String, String)>,
        mode: String,
        credentials: String,
        redirect: String,
        cache: String,
    },
    /// So many bytes of a response's body have been used.
    FetchTook {
        id: u32,
        bytes: u64,
    },
    FetchAbort {
        id: u32,
    },
    /// Something for the databases of its site: see [`crate::HostAnswer::Idb`].
    Idb(crate::idb::IdbAsk),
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
    /// Show the picker of this control: a list of options, files, colours or dates.
    OpenPicker(NodeId),
    /// Say at this field what is wrong with it.
    Complain {
        node: NodeId,
        text: String,
    },
    /// A `localStorage` change to persist: (`None` key: `clear()`; `None` value: removal).
    Storage {
        key: Option<String>,
        value: Option<String>,
    },
    /// `new WebSocket(url, protocols)`: see [`crate::HostAnswer`].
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
    /// A `<link>` wants this stylesheet: load it if it hasn't been, and answer with
    /// [`crate::Runtime::sheet_loaded`].
    LoadSheet {
        url: String,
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
        smooth: bool,
    },
    /// A script scrolled an element (`scrollTop = …`), in the document of `revision`.
    ScrollElement {
        node: NodeId,
        x: f32,
        y: f32,
        revision: u64,
        smooth: bool,
    },
    /// The elements (or the document) whose `wheel` listeners can cancel scrolling.
    WheelListeners(Vec<NodeId>),
    /// `mousedown` was cancelled, or a drag started: the press selects no text.
    PressTaken,
    /// A script selected something, or it moved.
    Select(Option<crate::Ends>),
    /// A media element, MediaSource or SourceBuffer call for the renderer's media engine.
    Media(oxide_media::engine::Command),
    /// Something that takes a click, or the user's yes.
    Site(crate::permits::SiteAsk),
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

/// What to show in another window, and in which.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct OpenTab {
    pub url: String,
    /// The name of a frame or tab, `_parent` or `_top`; empty: a new tab.
    pub target: String,
    /// What the document calls the window, should it be a new tab (0: it keeps no hold on it).
    pub window: u32,
    /// The type and body of a form.
    pub post: Option<(String, Vec<BodyPart>)>,
}

/// What a page may want of a window that isn't its own.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum WindowAsk {
    Close,
    Focus,
    /// Go to this address.
    Go(String),
}

/// Where a message comes from, seen from the window that gets it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum MessageSource {
    /// The parent, or an ancestor.
    Above,
    /// The frame an `<iframe>` element shows.
    Child(NodeId),
    /// A tab the document has opened, by the number it gave it (0: one it doesn't know).
    Window(u32),
    /// The page that opened this tab.
    Opener,
}

/// Which window a cross-window `postMessage` is for, seen from the sender.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum MessageTarget {
    /// `window.parent` (the window itself when it isn't framed).
    Parent,
    /// `window.top`.
    Top,
    /// The one so many above it: `parent.parent` is the second.
    Above(u32),
    /// The window an `<iframe>` element of this document shows.
    Child(NodeId),
    /// A tab the document has opened, by the number it gave it ([`OpenTab::window`]).
    Window(u32),
    /// The page that opened this tab.
    Opener,
    /// The window itself.
    Own,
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
    /// What the user wants of pages, for media queries (its size is `viewport`).
    pub prefers: oxide_css::media::MediaContext,
    pub wants: crate::Wants,
    /// The user has done something in the page.
    pub activated: bool,
    /// When they last did.
    pub acted: Option<Instant>,
    /// See [`crate::Runtime::set_rows`].
    pub rows: Option<(NodeId, Vec<crate::FieldRow>)>,
    /// Where the caret was put by Up or Down in a text field, and where it would rather be (px).
    pub goal: Option<(NodeId, usize, f32)>,
    pub motion: crate::motion::Motion,
    pub dirty: bool,
    /// Counts changes to the document, and to what decides its stylesheets.
    pub generation: u64,
    pub sheet_generation: u64,
    /// How many of the generations only changed an attribute.
    pub attribute_changes: u64,
    /// Every id and `name` seen on an element, and how many nodes were looked at (see
    /// [`named_element`]).
    pub names_seen: (usize, HashSet<String>),
    /// The URL the document was loaded from (`url` changes with `pushState`).
    pub loaded_from: Url,
    pub styles: crate::css::Styles,
    pub requests: Vec<HostRequest>,
    pub console: Vec<(LogLevel, String)>,
    timers: BinaryHeap<Timer>,
    cancelled: HashSet<u32>,
    next_timer: u32,
    next_ask: u32,
    /// `idb.js` has events to fire.
    pub idb_due: bool,
    /// It has transactions made in this task.
    pub idb_fresh: bool,
    pub(crate) start: Instant,
    /// Script elements already executed or requested (so re-insertion doesn't rerun).
    started_scripts: HashSet<NodeId>,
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
    /// `<canvas>` bitmaps.
    pub canvases: crate::canvas::Canvases,
    /// What they have to draw with.
    /// Scripts asked for, which `load` waits for, and those of them that run in the order
    /// they were put in (`script.async = false`), with what came for them.
    pub scripts_out: HashSet<NodeId>,
    in_order: HashSet<NodeId>,
    script_line: std::collections::VecDeque<(NodeId, Option<LoadedScript>)>,
    /// Images asked for that `load` waits for.
    pub images_out: HashSet<String>,
    /// When the last image came, and the version of the pictures a layout with it knows,
    /// if there was none since.
    pub image_came: Option<(Instant, u64)>,
    /// The newest version of the pictures that a layout knew.
    pub pictures_laid: u64,
    pub picture_source: Option<std::sync::Arc<dyn crate::PictureSource>>,
    drawn_pictures: crate::canvas::Pictures,
    bitmaps: crate::canvas::Owner,
    /// Hover/active/focus state for `:hover` etc. (`estate.focus` mirrors `form.focus`).
    pub estate: ElementState,
    /// Typed values, focus and caret.
    pub form: FormState,
    /// Fields whose value the user edited last (length limits only bind those).
    pub typed: HashSet<NodeId>,
    /// The focused field's value when it gained focus (for `change` on blur).
    pub focus_value: Option<String>,
    /// Counts changes of the values, and the generation and count `:invalid` is right for.
    pub values_changed: u64,
    pub judged: Option<(u64, u64)>,
    /// Element state or form values changed since the last publish.
    pub interaction_dirty: bool,
    /// The browser's cookie jar, for `document.cookie` (none in tests: always empty).
    pub cookies: Option<std::sync::Arc<dyn CookieStore>>,
    /// Some `MutationObserver` is observing: record DOM changes.
    pub observing: bool,
    pub mutations: Vec<MutationRecord>,
    pub slots: SlotChanges,
    pub ranges: crate::ranges::Ranges,
    /// The browser's last layout, and those scripts force in between.
    pub laid: crate::geometry::Laid,
    /// The revision that is of.
    pub laid_revision: u64,
    pub measuring: crate::measure::Measuring,
    /// The page's scroll position, and the elements' that aren't at their start.
    pub scroll: (f32, f32),
    pub element_scroll: std::collections::HashMap<NodeId, crate::geometry::ElementScroll>,
    /// Elements that a script has scrolled smoothly.
    pub gliding: std::collections::HashSet<NodeId>,
    /// Counts changes of the positions and of the viewport.
    pub scroll_epoch: u64,
    /// What `canPlayType` / `isTypeSupported` can answer yes to (none in tests).
    pub media_caps: fn() -> oxide_media::Caps,
    /// Routes messages to and from this page's dedicated workers (none until the host
    /// provides a [`crate::worker::WorkerHost`]: tests without one get no `Worker`s).
    pub workers: Option<std::sync::Arc<crate::worker::Hub>>,
    /// Loads the scripts of workers, and those `document.write` writes.
    pub script_host: Option<std::sync::Arc<dyn crate::worker::WorkerHost>>,
    /// The document's modules.
    pub modules: Rc<crate::modules::Modules>,
    /// The URL that names the document's origin (`None`: an opaque one). `about:` pages
    /// have their creator's.
    pub principal: Option<Url>,
    /// Sandboxed without `allow-scripts`: no script of the document runs.
    pub no_scripts: bool,
    /// The initial document of a frame the browser hasn't heard of yet: the element it's
    /// for, and that element's realm.
    pub initial: Option<(u32, NodeId)>,
    /// The frame is gone, or shows something else: nothing here runs any more.
    pub closed: bool,
    /// What `document.write` has written since the parser last finished.
    pub stream: Option<crate::write::Stream>,
}

// The documents of the thread's page: its own, and those of same-origin frames in it
// (their realms, see `engine/v8/realms.rs`). The current one is apart, where every native
// finds it without a lookup.
thread_local! {
    static STATE: RefCell<Option<Box<State>>> = const { RefCell::new(None) };
    static OTHERS: RefCell<BTreeMap<u32, Box<State>>> = const { RefCell::new(BTreeMap::new()) };
    static CURRENT: Cell<u32> = const { Cell::new(0) };
    /// The last realm's number.
    static LAST: Cell<u32> = const { Cell::new(0) };
    /// Realms nothing refers to any more: their documents can go.
    static GONE: RefCell<Vec<u32>> = const { RefCell::new(Vec::new()) };
}

/// Whether the page has, or had, documents besides its own.
pub(crate) fn many_realms() -> bool {
    LAST.get() != 0
}

/// Makes `realm`'s document the current one. Answers which was.
pub(crate) fn switch(realm: u32) -> u32 {
    let was = CURRENT.get();
    if realm != was
        && let Some(next) = OTHERS.with_borrow_mut(|o| o.remove(&realm))
    {
        CURRENT.set(realm);
        if let Some(s) = STATE.replace(Some(next)) {
            OTHERS.with_borrow_mut(|o| o.insert(was, s));
        }
    }
    was
}

/// The engine collected `realm`.
pub(crate) fn realm_gone(realm: u32) {
    // Threads that end drop their engine after this.
    let _ = GONE.try_with(|g| g.borrow_mut().push(realm));
}

/// The realms whose document `f` picks, in the order they were made.
pub(crate) fn realms_where(f: impl Fn(&State) -> bool) -> Vec<u32> {
    let mut out: Vec<u32> = OTHERS.with_borrow(|o| o.iter().filter(|(_, s)| !s.closed && f(s)).map(|(id, _)| *id).collect());
    if with(|s| !s.closed && f(s)) {
        out.push(CURRENT.get());
        out.sort_unstable();
    }
    out
}

/// When the first timer of any document is due.
pub(crate) fn next_deadline() -> Option<Instant> {
    let others = OTHERS.with_borrow(|o| o.values().filter_map(|s| s.next_deadline()).min());
    with(|s| s.next_deadline()).into_iter().chain(others).min()
}

/// Installs a frame's document as a new realm, with what a same-origin frame shares with
/// the page around it.
pub(crate) fn install_frame(doc: Document, url: Url, viewport: (f32, f32), initial: Option<(u32, NodeId)>) -> u32 {
    let gone = GONE.with_borrow_mut(std::mem::take);
    OTHERS.with_borrow_mut(|o| gone.iter().for_each(|r| drop(o.remove(r))));
    let mut s = State::new(doc, url, viewport);
    s.initial = initial;
    with(|p| {
        s.cookies = p.cookies.clone();
        s.media_caps = p.media_caps;
        s.script_host = p.script_host.clone();
        s.picture_source = p.picture_source.clone();
        s.local_storage = p.local_storage.clone();
        s.loaded_from = p.base();
        s.principal = p.principal.clone();
        (s.prefers, s.wants) = (p.prefers, p.wants.clone());
    });
    let realm = LAST.get() + 1;
    LAST.set(realm);
    OTHERS.with_borrow_mut(|o| o.insert(realm, Box::new(s)));
    realm
}

/// The initial `about:blank` document of `realm`'s `<iframe>` element `node`.
pub(crate) fn install_blank(realm: u32, node: u32) -> Option<u32> {
    /// The browser allows fewer; scripts can make elements it hasn't seen.
    const MAX: usize = 64;
    let node = NodeId(node);
    let was = switch(realm);
    let ok = with(|st| !st.closed && valid(&st.doc, node) && st.doc.is_connected(node));
    let ok = ok && OTHERS.with_borrow(|o| o.values().filter(|s| !s.closed).count()) < MAX;
    // As `oxide_core::origin::Sandbox` reads it. Without `allow-same-origin` the document
    // has an origin of its own, which scripts here can't use.
    let sandbox = if ok { with(|st| st.doc.element(node).and_then(|e| e.attr("sandbox")).map(str::to_ascii_lowercase)) } else { None };
    let allows = |k: &str| sandbox.as_deref().is_none_or(|v| v.split_ascii_whitespace().any(|t| t == k));
    let ok = ok && allows("allow-same-origin");
    let new = ok.then(|| {
        let url = Url::parse("about:blank").expect("a valid URL");
        let new = install_frame(oxide_html::parse(""), url, (300.0, 150.0), Some((realm, node)));
        if !allows("allow-scripts") {
            let was = switch(new);
            with(|st| st.no_scripts = true);
            switch(was);
        }
        new
    });
    switch(was);
    new
}

/// Ends what a realm's document has going.
pub(crate) fn close(realm: u32) {
    let was = switch(realm);
    if CURRENT.get() == realm {
        with(|s| {
            if let Some(hub) = s.workers.take() {
                hub.shutdown();
            }
            s.closed = true;
            s.timers.clear();
            s.requests.clear();
            s.inserted_scripts.clear();
            s.mutations.clear();
            s.slots = Default::default();
            s.observing = false;
            s.console.clear();
            (s.idb_due, s.idb_fresh) = (false, false);
        });
    }
    switch(was);
}

pub(crate) fn install(doc: Document, url: Url, viewport: (f32, f32)) {
    LAST.set(0);
    CURRENT.set(0);
    GONE.take();
    STATE.replace(Some(Box::new(State::new(doc, url, viewport))));
}

impl State {
    fn new(doc: Document, url: Url, viewport: (f32, f32)) -> Self {
        State {
            doc,
            viewport,
            prefers: Default::default(),
            wants: Default::default(),
            activated: false,
            acted: None,
            rows: None,
            goal: None,
            motion: Default::default(),
            dirty: false,
            generation: 0,
            sheet_generation: 0,
            attribute_changes: 0,
            names_seen: Default::default(),
            loaded_from: url.clone(),
            principal: url.origin().is_tuple().then(|| url.clone()),
            url,
            styles: Default::default(),
            requests: Vec::new(),
            console: Vec::new(),
            timers: BinaryHeap::new(),
            cancelled: Default::default(),
            next_timer: 1,
            next_ask: 1,
            idb_due: false,
            idb_fresh: false,
            start: Instant::now(),
            started_scripts: Default::default(),
            inserted_scripts: Vec::new(),
            ce_reactions: Vec::new(),
            local_storage: Vec::new(),
            local_storage_persists: false,
            canvases: Default::default(),
            scripts_out: HashSet::new(),
            in_order: HashSet::new(),
            script_line: Default::default(),
            images_out: HashSet::new(),
            image_came: None,
            pictures_laid: 0,
            picture_source: None,
            drawn_pictures: Default::default(),
            bitmaps: Default::default(),
            estate: ElementState::default(),
            form: FormState::default(),
            typed: Default::default(),
            focus_value: None,
            values_changed: 0,
            judged: None,
            interaction_dirty: false,
            cookies: None,
            observing: false,
            ranges: Default::default(),
            mutations: Vec::new(),
            slots: Default::default(),
            measuring: Default::default(),
            laid: Default::default(),
            laid_revision: 0,
            scroll: (0.0, 0.0),
            element_scroll: Default::default(),
            gliding: Default::default(),
            scroll_epoch: 0,
            media_caps: oxide_media::Caps::default,
            workers: None,
            script_host: None,
            modules: Rc::default(),
            no_scripts: false,
            initial: None,
            closed: false,
            stream: None,
        }
    }
}

pub(crate) fn uninstall() {
    // Workers die with their page.
    let all = OTHERS.take().into_values().chain(STATE.take());
    all.filter_map(|s| s.workers.clone()).for_each(|hub| hub.shutdown());
}

pub(crate) fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    STATE.with_borrow_mut(|s| f(s.as_mut().expect("runtime state is installed on this thread")))
}

impl State {
    /// A number for something asked of the browser.
    pub fn next_ask(&mut self) -> u32 {
        self.next_ask += 1;
        self.next_ask - 1
    }

    /// Whether what the document keeps may stay.
    pub fn may_store(&self) -> bool {
        self.principal.is_some() && !self.wants.no_data
    }

    /// Whether the document has the origin of `url`.
    pub fn same_origin(&self, url: &Url) -> bool {
        self.principal.as_ref().is_some_and(|p| p.origin() == url.origin())
    }

    /// The URL whose cookies the document sees: its own, or for `about:` pages its creator's.
    fn cookie_url<'a>(&'a self, principal: &'a Url) -> &'a Url {
        if self.url.scheme() == "about" { principal } else { &self.url }
    }

    pub fn next_deadline(&self) -> Option<Instant> {
        // (Events of databases wait for nothing but their turn.)
        if self.idb_due { Some(Instant::now()) } else { self.timers.peek().map(|t| t.due) }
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

pub(crate) fn valid(doc: &Document, id: NodeId) -> bool {
    id.index() < doc.len()
}

pub(crate) fn id_arg(c: &Call, i: usize) -> Option<NodeId> {
    c.num(i).filter(|&n| n >= 0.0).map(|n| NodeId(n as u32))
}

fn s(v: &str) -> Value {
    Value::from(v)
}

fn id_val(id: Option<NodeId>) -> Value {
    id.map(|i| i.0).into()
}

pub(crate) fn ids(v: impl IntoIterator<Item = NodeId>) -> Value {
    Value::list(v.into_iter().map(|i| i.0))
}

/// Runs `f` on the node if the id is valid, else returns `default`.
pub(crate) fn on_node<R>(c: &Call, default: R, f: impl FnOnce(&mut State, NodeId) -> R) -> R {
    let Some(id) = id_arg(c, 0) else { return default };
    with(|st| if valid(&st.doc, id) { f(st, id) } else { default })
}

fn selectors(sel: &str) -> Option<Vec<Selector>> {
    parse_list(&parse_values(sel))
}

// ---------------------------------------------------------------------------------------
// Tree reading

fn node_type(c: &mut Call) -> Result<Value> {
    let t = on_node(c, 0, |st, id| match st.doc.node(id).data {
        NodeData::Element(_) => 1,
        NodeData::Text(_) => 3,
        NodeData::Comment(_) => 8,
        NodeData::Document => 9,
        NodeData::Doctype { .. } => 10,
    });
    Ok(Value::from(t))
}

fn node_name(c: &mut Call) -> Result<Value> {
    let n = on_node(c, String::new(), |st, id| match &st.doc.node(id).data {
        NodeData::Element(e) => e.name.to_ascii_uppercase().to_string(),
        NodeData::Text(_) => "#text".into(),
        NodeData::Comment(_) => "#comment".into(),
        NodeData::Document => "#document".into(),
        NodeData::Doctype { name, .. } => name.clone(),
    });
    Ok(s(&n))
}

macro_rules! link_fn {
    ($name:ident, $field:ident) => {
        fn $name(c: &mut Call) -> Result<Value> {
            Ok(id_val(on_node(c, None, |st, id| st.doc.node(id).$field)))
        }
    };
}
link_fn!(parent, parent);
link_fn!(first_child, first_child);
link_fn!(last_child, last_child);
link_fn!(next_sibling, next_sibling);
link_fn!(prev_sibling, prev_sibling);

fn child_nodes(c: &mut Call) -> Result<Value> {
    let v: Vec<NodeId> = on_node(c, Vec::new(), |st, id| st.doc.children(id).collect());
    Ok(ids(v))
}

fn element_children(c: &mut Call) -> Result<Value> {
    let v: Vec<NodeId> = on_node(c, Vec::new(), |st, id| st.doc.children(id).filter(|&c| st.doc.node(c).is_element()).collect());
    Ok(ids(v))
}

fn is_connected(c: &mut Call) -> Result<Value> {
    Ok(Value::from(on_node(c, false, |st, id| st.doc.is_connected(id))))
}

// ---------------------------------------------------------------------------------------
// Attributes and text

fn get_attr(c: &mut Call) -> Result<Value> {
    let name = c.str(1)?.to_ascii_lowercase();
    let v = on_node(c, None, |st, id| st.doc.element(id).and_then(|e| e.attr(&name)).map(str::to_string));
    Ok(v.map_or(Value::Null, |v| s(&v)))
}

fn set_attr(c: &mut Call) -> Result<Value> {
    let (name, value) = (c.str(1)?, c.str(2)?);
    on_node(c, (), |st, id| {
        record_attr(st, id, &name);
        st.mark_restyled(id, &name, Some(&value));
        st.doc.set_attr(id, &name, &value);
        if name.eq_ignore_ascii_case("id") || name.eq_ignore_ascii_case("name") {
            st.names_seen.1.insert(value.clone());
        }
        st.sheet_node_changed(id);
        st.check_link(id);
        st.touch_attribute();
    });
    Ok(Value::Undefined)
}

fn remove_attr(c: &mut Call) -> Result<Value> {
    let name = c.str(1)?;
    on_node(c, (), |st, id| {
        if st.doc.element(id).is_some_and(|e| e.attr(&name).is_some()) {
            record_attr(st, id, &name);
            st.mark_restyled(id, &name, None);
        }
        st.doc.remove_attr(id, &name);
        st.sheet_node_changed(id);
        st.check_link(id);
        st.touch();
    });
    Ok(Value::Undefined)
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

/// What `slotchange` events are about.
#[derive(Debug, Default)]
pub struct SlotChanges {
    /// Hosts whose slots may show something else than they did.
    pub touched: HashSet<NodeId>,
    /// What each slot that has something was last given.
    given: std::collections::HashMap<NodeId, Vec<NodeId>>,
}

/// The children of `n`, or something in its shadow tree, changed.
fn slots_may_change(st: &mut State, n: NodeId) {
    if st.doc.has_shadow_roots() {
        st.slots.touched.extend(st.doc.shadow_root(n).map(|_| n));
        st.slots.touched.extend(st.doc.shadow_host(st.doc.tree_root(n)));
    }
}

/// `takeSlotChanges()` → the slots that were given something else since the last time.
fn take_slot_changes(_: &mut Call) -> Result<Value> {
    let out = with(|st| {
        let mut touched: Vec<NodeId> = std::mem::take(&mut st.slots.touched).into_iter().collect();
        touched.sort();
        let mut out = Vec::new();
        for (slot, nodes) in touched.into_iter().flat_map(|h| st.doc.assignment(h)) {
            if st.slots.given.get(&slot).map_or(&[][..], |g| g) != nodes {
                out.push(slot);
                if nodes.is_empty() { drop(st.slots.given.remove(&slot)) } else { drop(st.slots.given.insert(slot, nodes)) }
            }
        }
        out
    });
    Ok(ids(out))
}

/// `eventParent(id)`: where an event goes next: the slot a node is shown in, or its parent.
fn event_parent(c: &mut Call) -> Result<Value> {
    Ok(id_val(on_node(c, None, |st, n| {
        let slot = if st.doc.has_shadow_roots() { st.doc.assigned_slot(n) } else { None };
        slot.or(st.doc.node(n).parent)
    })))
}

fn record_attr(st: &mut State, id: NodeId, name: &str) {
    if name.eq_ignore_ascii_case("slot") {
        st.slots.touched.extend(st.doc.node(id).parent.filter(|p| st.doc.shadow_root(*p).is_some()));
    } else if name.eq_ignore_ascii_case("name") && st.doc.element(id).is_some_and(|e| &*e.name == "slot") {
        slots_may_change(st, id);
    }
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
    slots_may_change(st, target);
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
    if !st.ranges.is_empty() {
        let State { ranges, doc, .. } = &mut *st;
        ranges.emptied(doc, id);
    }
    f(st);
    for c in old {
        let now = st.doc.is_connected(c);
        track_connection(st, c, true, now);
    }
    if connected {
        for c in st.doc.children(id).collect::<Vec<_>>() {
            track_connection(st, c, false, true);
        }
    }
    slots_may_change(st, id);
    if st.observing {
        let after: Vec<NodeId> = st.doc.children(id).collect();
        record_children(st, id, after, before, None, None);
    }
}

/// `takeMutations()` → [[kind, target, [added], [removed], attr, oldValue, prev, next, [path]], …].
fn take_mutations(_: &mut Call) -> Result<Value> {
    let recs = with(|st| std::mem::take(&mut st.mutations));
    let mut out = Vec::with_capacity(recs.len());
    for r in recs {
        let opt = |v: Option<String>| v.map_or(Value::Null, |v| s(&v));
        let row = [
            s(r.kind),
            id_val(Some(r.target)),
            ids(r.added),
            ids(r.removed),
            opt(r.attribute),
            opt(r.old_value),
            id_val(r.previous),
            id_val(r.next),
            ids(r.path),
        ];
        out.push(Value::list(row));
    }
    Ok(Value::list(out))
}

/// `setObserving(bool)`: whether any observer is registered.
fn set_observing(c: &mut Call) -> Result<Value> {
    let on = c.truthy(0);
    with(|st| {
        st.observing = on;
        if !on {
            st.mutations.clear();
        }
    });
    Ok(Value::Undefined)
}

fn attr_names(c: &mut Call) -> Result<Value> {
    let names: Vec<String> = on_node(c, Vec::new(), |st, id| {
        st.doc.element(id).map(|e| e.attrs.iter().map(|x| st.doc.attribute_name(id, &x.name).to_string()).collect()).unwrap_or_default()
    });
    Ok(Value::list(names.iter().map(|n| s(n))))
}

fn text(c: &mut Call) -> Result<Value> {
    let t = on_node(c, String::new(), |st, id| match &st.doc.node(id).data {
        NodeData::Text(t) | NodeData::Comment(t) => t.clone(),
        _ => st.doc.text_content(id),
    });
    Ok(s(&t))
}

fn set_text(c: &mut Call) -> Result<Value> {
    let t = c.str(1)?;
    on_node(c, (), |st, id| {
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
            let State { ranges, doc, .. } = &mut *st;
            if let NodeData::Text(old) | NodeData::Comment(old) = &doc.node(id).data {
                ranges.text_changes(c, id, old, &t);
            }
            st.doc.set_text_content(id, &t);
        } else {
            replace_children(st, id, |st| st.doc.set_text_content(id, &t));
        }
        st.sheet_node_changed(id);
        st.touch();
        st.mark_grown(id);
    });
    Ok(Value::Undefined)
}

fn inner_html(c: &mut Call) -> Result<Value> {
    Ok(s(&on_node(c, String::new(), |st, id| st.doc.serialize(id, false))))
}

fn outer_html(c: &mut Call) -> Result<Value> {
    Ok(s(&on_node(c, String::new(), |st, id| st.doc.serialize(id, true))))
}

fn set_inner_html(c: &mut Call) -> Result<Value> {
    let html = c.str(1)?;
    on_node(c, (), |st, id| {
        trace(st, "setInnerHTML", id);
        replace_children(st, id, |st| st.doc.set_inner_html(id, &html));
        st.sheet_node_changed(id);
        st.touch();
        st.mark_grown(id);
        let connected = st.doc.is_connected(id);
        queue_scripts(st, id, true, connected);
    });
    Ok(Value::Undefined)
}

// ---------------------------------------------------------------------------------------
// Tree mutation

fn create_element(c: &mut Call) -> Result<Value> {
    let tag = c.str(0)?;
    Ok(id_val(Some(with(|st| st.doc.create_element(&tag)))))
}

fn create_text(c: &mut Call) -> Result<Value> {
    let t = c.str(0)?;
    Ok(id_val(Some(with(|st| st.doc.create_text(&t)))))
}

fn create_comment(c: &mut Call) -> Result<Value> {
    let t = c.str(0)?;
    Ok(id_val(Some(with(|st| st.doc.create(NodeData::Comment(t))))))
}

/// `insertBefore(parent, child, ref | -1)` → whether it succeeded.
fn insert_before(c: &mut Call) -> Result<Value> {
    let (Some(parent), Some(child)) = (id_arg(c, 0), id_arg(c, 1)) else { return Ok(Value::from(false)) };
    let reference = id_arg(c, 2);
    let ok = with(|st| {
        if !valid(&st.doc, parent) || !valid(&st.doc, child) || reference.is_some_and(|r| !valid(&st.doc, r)) {
            return false;
        }
        // Each of these walks up the tree, which scripts can make very deep: once will do.
        let was_connected = st.doc.is_connected(child);
        if was_connected {
            trace(st, "move", child);
        }
        let old_parent = st.doc.node(child).parent;
        let old_siblings = (st.doc.node(child).prev_sibling, st.doc.node(child).next_sibling);
        let old_place =
            old_parent.filter(|&p| st.ranges.touched_by(&st.doc, p, child)).map(|p| (p, crate::ranges::index_of(&st.doc, child)));
        let ok = st.doc.insert_before(parent, child, reference);
        let connected = ok && st.doc.is_connected(child);
        if ok {
            // A move is a removal and an insertion to the custom elements in it.
            if was_connected && connected {
                track_move(st, child);
            }
            track_connection(st, child, was_connected, connected);
        }
        if ok {
            let State { ranges, doc, .. } = &mut *st;
            if let Some((from, index)) = old_place {
                ranges.removed(doc, from, child, index);
            }
            ranges.inserted(doc, parent, child);
            st.sheet_node_changed(parent);
            st.sheet_node_changed(child);
            st.touch();
            st.mark_grown(parent);
            if let Some(op) = old_parent {
                st.mark_grown(op);
                record_children(st, op, Vec::new(), vec![child], old_siblings.0, old_siblings.1);
            }
            let (prev, next) = (st.doc.node(child).prev_sibling, st.doc.node(child).next_sibling);
            record_children(st, parent, vec![child], Vec::new(), prev, next);
            queue_scripts(st, child, false, connected);
        }
        ok
    });
    Ok(Value::from(ok))
}

/// A script element inserted into the document, for the runtime to start.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum InsertedScript {
    /// A script at a `blob:` URL the page made: its text is in the page already.
    Blob { node: NodeId, url: String },
    /// An inline classic script: runs at the runtime's next checkpoint.
    Classic { node: NodeId, source: String },
    /// `<script type=module>`, external (`url`) or inline.
    Module { node: NodeId, url: Option<String>, source: String },
}

/// `inOrder(id, on)`: whether a script runs in the order it was put in (`async = false`).
fn in_order(c: &mut Call) -> Result<Value> {
    let on = c.truthy(1);
    if let Some(n) = id_arg(c, 0) {
        with(|st| if on { st.in_order.insert(n) } else { st.in_order.remove(&n) });
    }
    Ok(Value::Undefined)
}

/// `isOwn(value)`: whether it is a function of the browser's, not of the page's.
fn is_own(c: &mut Call) -> Result<Value> {
    let own = crate::engine::Kind::Page.scripts();
    Ok(Value::Bool(c.is_function_of(0, |name| own.iter().any(|(_, s)| *s == name))))
}

/// Starts scripts once they're connected: `<script src>` loads through the host, and
/// inline classic and all module scripts are queued for the runtime. Scripts created
/// by `innerHTML` (`by_parser`) don't run inline, as in browsers.
fn queue_scripts(st: &mut State, root: NodeId, by_parser: bool, connected: bool) {
    if by_parser {
        // Parsed inline scripts never run, even if moved into the page later (this
        // also covers `DOMParser` documents, which are parsed detached).
        let parsed: Vec<NodeId> = st
            .doc
            .descendants_and_contents(root)
            .filter(|&n| st.doc.element(n).is_some_and(|e| &*e.name == "script" && e.attr("src").is_none()))
            .collect();
        st.started_scripts.extend(parsed);
    }
    if !connected || st.no_scripts || st.closed {
        return;
    }
    let candidates: Vec<NodeId> = std::iter::once(root).chain(st.doc.descendants(root)).collect();
    let base = st.base();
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
        let url = src.as_deref().and_then(|s| base.join(s).ok()).map(|u| u.to_string());
        match (module, url) {
            (true, url) => {
                let source = if url.is_none() { st.doc.text_content(n) } else { String::new() };
                st.inserted_scripts.push(InsertedScript::Module { node: n, url, source });
            }
            (false, Some(url)) if url.starts_with("blob:") => st.inserted_scripts.push(InsertedScript::Blob { node: n, url }),
            (false, Some(url)) => {
                if st.in_order.contains(&n) {
                    st.script_line.push_back((n, None));
                }
                st.scripts_out.insert(n);
                st.requests.push(HostRequest::LoadScript { node: n, url });
            }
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

/// What came for a script: its text and URL.
type LoadedScript = (std::result::Result<crate::Source, String>, String);

/// Whether the parser goes on, and other scripts run, without waiting for this one.
pub fn is_async_script(e: &oxide_html::ElementData) -> bool {
    e.attr("async").is_some() && e.attr("src").is_some_and(|s| !s.trim().is_empty())
}

impl State {
    pub fn start_async_scripts(&mut self) {
        let all: Vec<NodeId> = self
            .doc
            .descendants(Document::ROOT)
            .filter(|&n| self.doc.element(n).is_some_and(|e| &*e.name == "script" && is_async_script(e)))
            .collect();
        for n in all {
            queue_scripts(self, n, false, true);
        }
    }

    /// A script came: those that can run now.
    pub fn script_came(
        &mut self,
        node: NodeId,
        source: std::result::Result<crate::Source, String>,
        url: &str,
    ) -> Vec<(NodeId, std::result::Result<crate::Source, String>, String)> {
        self.scripts_out.remove(&node);
        let url = url.to_owned();
        let Some(place) = self.script_line.iter_mut().find(|(n, came)| *n == node && came.is_none()) else {
            return vec![(node, source, url)];
        };
        place.1 = Some((source, url));
        let mut out = Vec::new();
        while let Some((_, Some(_))) = self.script_line.front() {
            if let Some((n, Some((source, url)))) = self.script_line.pop_front() {
                out.push((n, source, url));
            }
        }
        out
    }

    /// `root` came from [`crate::write`]: what any insertion brings about, except running
    /// its classic scripts, which is up to the writer.
    pub fn added_by_parser(&mut self, root: NodeId) {
        let connected = self.doc.is_connected(root);
        track_connection(self, root, false, connected);
        if let Some(p) = self.doc.node(root).parent {
            self.sheet_node_changed(p);
            self.mark_grown(p);
            let State { ranges, doc, .. } = &mut *self;
            ranges.inserted(doc, p, root);
            let (prev, next) = (self.doc.node(root).prev_sibling, self.doc.node(root).next_sibling);
            record_children(self, p, vec![root], Vec::new(), prev, next);
        }
    }

    /// What `runWritten` is to run: a classic script's text, or its URL. Modules run in
    /// their own time.
    pub fn start_written(&mut self, n: NodeId) -> Option<(String, Option<Url>)> {
        let e = self.doc.element(n)?;
        let ty = e.attr("type").map(|t| t.trim().to_ascii_lowercase());
        if ty.as_deref() == Some("module") {
            let connected = self.doc.is_connected(n);
            queue_scripts(self, n, false, connected);
            return None;
        }
        if self.no_scripts || !crate::is_classic_script(ty.as_deref()) || e.attr("nomodule").is_some() {
            return None;
        }
        let src = e.attr("src").map(|s| s.trim().to_string());
        let url = match src {
            Some(s) => Some(self.base().join(&s).ok()?),
            None => None,
        };
        self.started_scripts.insert(n).then(|| (self.doc.text_content(n), url))
    }

    /// Takes everything out of the document.
    pub fn empty_document(&mut self) {
        replace_children(self, Document::ROOT, |st| st.doc.clear_children(Document::ROOT));
        self.set_focus(None, false);
        self.sheet_generation += 1;
        self.touch();
    }
}

fn remove(c: &mut Call) -> Result<Value> {
    on_node(c, (), |st, id| {
        let was_connected = st.doc.is_connected(id);
        trace(st, "remove", id);
        let (parent, prev, next) = (st.doc.node(id).parent, st.doc.node(id).prev_sibling, st.doc.node(id).next_sibling);
        if let Some(p) = parent {
            st.sheet_node_changed(p);
            st.mark_grown(p);
        }
        if let Some(p) = parent.filter(|&p| st.ranges.touched_by(&st.doc, p, id)) {
            let State { ranges, doc, .. } = &mut *st;
            ranges.removed(doc, p, id, crate::ranges::index_of(doc, id));
        }
        st.doc.detach(id);
        // Without a parent (a shadow root) it stayed where it was.
        track_connection(st, id, was_connected, was_connected && parent.is_none());
        if let Some(p) = parent {
            record_children(st, p, Vec::new(), vec![id], prev, next);
        }
        st.touch();
    });
    Ok(Value::Undefined)
}

/// Records custom-element-named elements in `root`'s shadow-including subtree whose
/// connection changed (it was `was_connected` before the mutation and is `now`).
fn track_connection(st: &mut State, root: NodeId, was_connected: bool, now: bool) {
    if now == was_connected {
        return;
    }
    for n in shadow_including(&st.doc, root) {
        match st.doc.element(n).map(|e| &*e.name) {
            Some(name @ ("style" | "link" | "base")) => {
                if name == "style" && now {
                    // It gets a `load` event.
                    st.ce_reactions.push((n, now));
                }
                st.sheet_generation += 1;
                st.check_link(n);
            }
            Some(name) if name.contains('-') => st.ce_reactions.push((n, now)),
            _ => {}
        }
    }
}

/// Records that the custom elements in `root`'s subtree left the document and came back.
fn track_move(st: &mut State, root: NodeId) {
    let custom: Vec<NodeId> =
        shadow_including(&st.doc, root).into_iter().filter(|&n| st.doc.element(n).is_some_and(|e| e.name.contains('-'))).collect();
    st.ce_reactions.extend(custom.iter().map(|&n| (n, false)));
    st.ce_reactions.extend(custom.iter().map(|&n| (n, true)));
}

/// `root` and its descendants, shadow trees included, in tree order. Template contents
/// are inert, neither connected nor upgraded: they aren't part of it.
fn shadow_including(doc: &Document, root: NodeId) -> Vec<NodeId> {
    let mut out = Vec::new();
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        out.push(n);
        if doc.element(n).is_none_or(|e| &*e.name != "template") {
            let first = stack.len();
            stack.extend(doc.children(n));
            stack[first..].reverse();
        }
        stack.extend(doc.shadow_root(n));
    }
    out
}

/// `attachShadow(host)` → the shadow root's id (`null` if it can't have one).
fn attach_shadow(c: &mut Call) -> Result<Value> {
    let id = on_node(c, None, |st, host| {
        st.doc.element(host)?;
        if st.doc.shadow_host(host).is_some() {
            return None;
        }
        if let Some(r) = st.doc.shadow_root(host) {
            // One the page's HTML declared can be taken over, once, emptied.
            st.doc.element(r)?.attr(oxide_html::DECLARED_SHADOW)?;
            st.touch();
            st.doc.remove_attr(r, oxide_html::DECLARED_SHADOW);
            st.ranges.emptied(&st.doc, r);
            while let Some(c) = st.doc.node(r).first_child {
                st.doc.detach(c);
            }
            return Some(r);
        }
        st.touch();
        Some(st.doc.attach_shadow(host))
    });
    Ok(id_val(id))
}

fn shadow_root_of(c: &mut Call) -> Result<Value> {
    Ok(id_val(on_node(c, None, |st, n| st.doc.shadow_root(n))))
}

fn shadow_host_of(c: &mut Call) -> Result<Value> {
    Ok(id_val(on_node(c, None, |st, n| st.doc.shadow_host(n))))
}

fn assigned_nodes(c: &mut Call) -> Result<Value> {
    let list = on_node(c, Vec::new(), |st, n| st.doc.assigned_nodes(n));
    Ok(ids(list))
}

fn assigned_slot(c: &mut Call) -> Result<Value> {
    Ok(id_val(on_node(c, None, |st, n| if st.doc.has_shadow_roots() { st.doc.assigned_slot(n) } else { None })))
}

/// `elementsNamed(name, root?)`: elements called `name` (`*`: all, `-`: names a custom
/// element can have) under `root` (default: the document), shadow trees included, in
/// tree order.
fn elements_named(c: &mut Call) -> Result<Value> {
    let name = c.str(0)?;
    let root = id_arg(c, 1).unwrap_or(Document::ROOT);
    let matches = |n: &str| match &*name {
        "*" => true,
        "-" => n.contains('-'),
        name => n == name,
    };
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
            if st.doc.element(n).is_some_and(|e| matches(&e.name)) && st.doc.shadow_host(n).is_none() {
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
    Ok(ids(list))
}

/// `takeCeReactions()` → [[id, connected], …].
fn take_ce_reactions(_: &mut Call) -> Result<Value> {
    let list = with(|st| std::mem::take(&mut st.ce_reactions));
    let rows: Vec<Value> = list.into_iter().map(|(n, c)| Value::list([Value::from(n.0), Value::from(c)])).collect();
    Ok(Value::list(rows))
}

fn clone_node(c: &mut Call) -> Result<Value> {
    let deep = c.truthy(1);
    Ok(id_val(on_node(c, None, |st, id| {
        let copy = st.doc.clone_node(id, deep);
        st.doc.copy_checked(id, copy);
        Some(copy)
    })))
}

// ---------------------------------------------------------------------------------------
// Queries

/// `qsa(scope, selector, firstOnly)` → array of ids, or `null` for an invalid selector.
fn qsa(c: &mut Call) -> Result<Value> {
    let sel = c.str(1)?;
    let first = c.truthy(2);
    let Some(list) = selectors(&sel) else { return Ok(Value::Null) };
    let found: Vec<NodeId> = on_node(c, Vec::new(), |st, scope| {
        let doc = &st.doc;
        let state = ElementState { scope: Some(scope).filter(|&s| doc.node(s).is_element()), ..st.estate };
        let it = doc.descendants(scope).filter(|&n| doc.node(n).is_element() && list.iter().any(|s| s.matches_in(doc, &state, n)));
        if first { it.take(1).collect() } else { it.collect() }
    });
    Ok(ids(found))
}

fn matches(c: &mut Call) -> Result<Value> {
    let sel = c.str(1)?;
    let Some(list) = selectors(&sel) else { return Ok(Value::Null) };
    // `closest` asks for ancestors, with the element it began at as `:scope`.
    let scope = id_arg(c, 2);
    Ok(Value::from(on_node(c, false, |st, id| {
        let state = ElementState { scope: scope.or(Some(id)), ..st.estate };
        list.iter().any(|s| s.matches_in(&st.doc, &state, id))
    })))
}

/// `version(tree)`: a number that is another one once the document has changed; `tree`:
/// more of it than an attribute.
fn version(c: &mut Call) -> Result<Value> {
    let tree = c.truthy(0);
    Ok(Value::from(with(|st| if tree { st.generation - st.attribute_changes } else { st.generation }) as f64))
}

/// `laidOut()`: whether the browser has.
fn laid_out(_: &mut Call) -> Result<Value> {
    Ok(with(|st| st.laid.page != (0.0, 0.0)).into())
}

/// `fontsDue(revision?)`: the revision whose layout the page's fonts are waited for (`-1`: they
/// are all there, and text can be measured with them).
fn fonts_due(c: &mut Call) -> Result<Value> {
    let asked = c.num(0);
    Ok(with(|st| {
        let due = asked.unwrap_or_else(|| st.revision_now() as f64);
        let there = st.laid.page != (0.0, 0.0) && st.laid_revision as f64 >= due && !st.laid.geometry.fonts_coming;
        if there { -1.0 } else { due }
    })
    .into())
}

/// `quirks()`: whether the page has no doctype, or an old one.
fn quirks(_: &mut Call) -> Result<Value> {
    Ok(with(|st| !st.doc.has_doctype).into())
}

/// `define(name)`: there is a custom element of this name now.
fn define(c: &mut Call) -> Result<Value> {
    let name = c.str(0)?;
    with(|st| {
        st.doc.define(&name);
        st.touch();
    });
    Ok(Value::Undefined)
}

fn by_id(c: &mut Call) -> Result<Value> {
    let want = c.str(0)?;
    let found =
        with(|st| st.doc.descendants(Document::ROOT).find(|&n| st.doc.element(n).is_some_and(|e| e.id.as_deref() == Some(want.as_str()))));
    Ok(id_val(found))
}

/// `namedElement(name)`: the first element that scripts can use as `window[name]`: any
/// with that `id`, some kinds with that `name`. Pages ask for globals that don't exist all
/// the time, so names that lead nowhere are remembered until the document changes.
fn named_element(c: &mut Call) -> Result<Value> {
    let want = c.str(0)?;
    Ok(id_val(with(|st| {
        // Pages look up globals that don't exist all the time: only a name that some
        // element has had is worth a walk.
        let (looked, seen) = &mut st.names_seen;
        for i in *looked..st.doc.len() {
            if let Some(e) = st.doc.element(NodeId(i as u32)) {
                seen.extend(["id", "name"].iter().filter_map(|a| e.attr(a)).map(str::to_string));
            }
        }
        *looked = st.doc.len();
        if want.is_empty() || !seen.contains(&want) {
            return None;
        }
        st.doc.descendants(Document::ROOT).find(|&n| {
            st.doc.element(n).is_some_and(|e| {
                e.id.as_deref() == Some(want.as_str())
                    || matches!(&*e.name, "embed" | "form" | "iframe" | "img" | "object") && e.attr("name") == Some(want.as_str())
            })
        })
    })))
}

/// `createDoctype(name, publicId, systemId)`
fn create_doctype(c: &mut Call) -> Result<Value> {
    let (name, public_id, system_id) = (c.str(0)?, c.str(1)?, c.str(2)?);
    Ok(id_val(Some(with(|st| st.doc.create(NodeData::Doctype { name, public_id, system_id })))))
}

/// `doctypeId(node, system)`: its public or system ID.
fn doctype_id(c: &mut Call) -> Result<Value> {
    let system = c.truthy(1);
    Ok(s(&on_node(c, String::new(), |st, id| match &st.doc.node(id).data {
        NodeData::Doctype { public_id, system_id, .. } => if system { system_id } else { public_id }.clone(),
        _ => String::new(),
    })))
}

fn doc_el(_: &mut Call) -> Result<Value> {
    Ok(id_val(with(|st| st.doc.document_element())))
}

fn head(_: &mut Call) -> Result<Value> {
    Ok(id_val(with(|st| st.doc.find_element("head"))))
}

fn body(_: &mut Call) -> Result<Value> {
    Ok(id_val(with(|st| st.doc.find_element("body"))))
}

fn title(_: &mut Call) -> Result<Value> {
    Ok(s(&with(|st| st.doc.title().unwrap_or_default())))
}

fn set_title(c: &mut Call) -> Result<Value> {
    let t = c.str(0)?;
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
        st.ranges.emptied(&st.doc, el);
        st.doc.set_text_content(el, &t);
        st.touch();
    });
    Ok(Value::Undefined)
}

// ---------------------------------------------------------------------------------------
// Window, location, timers, console, network

fn href(_: &mut Call) -> Result<Value> {
    Ok(s(with(|st| st.url.to_string()).as_str()))
}

fn resolve(c: &mut Call) -> Result<Value> {
    let u = c.str(0)?;
    Ok(with(|st| st.base().join(&u).map(|u| s(u.as_str())).unwrap_or_else(|_| s(&u))))
}

fn navigate(c: &mut Call) -> Result<Value> {
    let u = c.str(0)?;
    let replace = c.truthy(1);
    with(|st| {
        if let Ok(abs) = st.base().join(&u) {
            let abs = abs.to_string();
            st.requests.push(if replace { HostRequest::Replace(abs) } else { HostRequest::Navigate(abs) });
        }
    });
    Ok(Value::Undefined)
}

/// `openTab(url, target, window, type?, …body)`: see [`OpenTab`].
fn open_tab(c: &mut Call) -> Result<Value> {
    let (u, target) = (c.str(0)?, c.str(1)?);
    let window = c.number(2)?.unwrap_or(0.0) as u32;
    let post = if c.truthy(3) { Some((c.str(3)?, forms::body(c, 4)?.unwrap_or_default())) } else { None };
    with(|st| {
        // (No address: the window as it is, or an empty one.)
        let to = if u.is_empty() { Some(u) } else { st.base().join(&u).ok().map(String::from) };
        if let Some(url) = to {
            st.requests.push(HostRequest::OpenTab(OpenTab { url, target, window, post }));
        }
    });
    Ok(Value::Undefined)
}

/// `download(url, name)`: a link with `download` was followed.
fn download(c: &mut Call) -> Result<Value> {
    let (url, name) = (c.str(0)?, c.str(1)?);
    with(|st| st.requests.push(HostRequest::Download { url, name }));
    Ok(Value::Undefined)
}

/// `saveData(bytes, name, type)`: the same, for what the page made itself.
fn save_data(c: &mut Call) -> Result<Value> {
    let Some(data) = c.bytes(0)? else { return Ok(Value::Undefined) };
    let (name, mime) = (c.str(1)?, c.str(2)?);
    with(|st| st.requests.push(HostRequest::SaveData { name, mime, data }));
    Ok(Value::Undefined)
}

/// `menu(link, image)`: the user asked for a menu there (empty: there is no such thing).
fn menu(c: &mut Call) -> Result<Value> {
    let (link, image) = (c.str(0)?, c.str(1)?);
    let some = |s: String| (!s.is_empty()).then_some(s);
    with(|st| st.requests.push(HostRequest::Menu { link: some(link), image: some(image) }));
    Ok(Value::Undefined)
}

/// Changes the document's URL without navigating. Answers whether it may be that one:
/// same-origin only, and pages without an origin (`data:`) can only change the fragment.
fn set_url(c: &mut Call) -> Result<Value> {
    let u = c.str(0)?;
    Ok(Value::Bool(with(|st| {
        let Ok(abs) = st.base().join(&u) else { return false };
        let ok = may_become(&st.url, &abs);
        if ok && abs != st.url {
            st.url = abs;
            st.interaction_dirty = true;
        }
        ok
    })))
}

/// Whether a document at `now` may give itself the address `new` (`history.pushState`).
pub fn may_become(now: &Url, new: &Url) -> bool {
    let bare = |u: &Url| {
        let mut u = u.clone();
        u.set_fragment(None);
        u
    };
    (now.origin().is_tuple() && now.origin() == new.origin() && now.username() == new.username() && now.password() == new.password())
        || bare(now) == bare(new)
}

/// The longest `history.state` that outlives its document, serialized.
pub const MAX_STATE: usize = 1 << 20;

/// `history(kind, entry, state)`: tells the browser what [`HistoryChange`] happened.
fn history(c: &mut Call) -> Result<Value> {
    let kind = c.str(0)?;
    let n = c.num(1).unwrap_or(0.0);
    let state = c.opt_str(2)?.filter(|s| s.len() <= MAX_STATE);
    with(|st| {
        let (url, entry) = (st.url.to_string(), n as u32);
        st.requests.push(HostRequest::History(match kind.as_str() {
            "push" => HistoryChange::Push { url, entry, state },
            "replace" => HistoryChange::Replace { url, entry, state },
            "at" => HistoryChange::At(entry),
            _ => HistoryChange::Go(n as i32),
        }));
    });
    Ok(Value::Undefined)
}

fn viewport(_: &mut Call) -> Result<Value> {
    let (w, h) = with(|st| st.viewport);
    Ok(Value::list([Value::from(w), Value::from(h)]))
}

/// `wants()`: the languages the user reads, the best first, and what sound and video may do
/// now by themselves (`"block"`, `"muted"` or `""`: anything).
fn wants(_: &mut Call) -> Result<Value> {
    with(|st| {
        let play = match st.wants.autoplay {
            _ if st.activated => "",
            crate::Autoplay::Allow => "",
            crate::Autoplay::Muted => "muted",
            crate::Autoplay::Block => "block",
        };
        Ok(Value::list([Value::from(play)].into_iter().chain(st.wants.read().into_iter().map(Value::from))))
    })
}

/// How many device pixels a CSS pixel is.
fn pixel_ratio(_: &mut Call) -> Result<Value> {
    Ok(Value::from(with(|st| st.prefers.device_pixel_ratio)))
}

/// Local storage per origin: `lsGet(key)`, `lsKeys()`, `lsSet(key, value)` (false when over
/// the quota), `lsRemove(key)`, `lsClear()`. Writes are also sent to the browser.
fn ls_get(c: &mut Call) -> Result<Value> {
    let k = c.str(0)?;
    Ok(with(|st| st.local_storage.iter().find(|(ik, _)| *ik == k).map_or(Value::Null, |(_, v)| s(v))))
}

fn ls_keys(_: &mut Call) -> Result<Value> {
    let keys: Vec<Value> = with(|st| st.local_storage.iter().map(|(k, _)| s(k)).collect());
    Ok(Value::list(keys))
}

/// Quota per origin in UTF-16 code units (the browser enforces the same).
const LOCAL_STORAGE_QUOTA: usize = 5 * 1024 * 1024;

fn ls_set(c: &mut Call) -> Result<Value> {
    let (k, v) = (c.str(0)?, c.str(1)?);
    let units = |x: &str| x.encode_utf16().count();
    Ok(Value::from(with(|st| {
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

fn ls_remove(c: &mut Call) -> Result<Value> {
    let k = c.str(0)?;
    with(|st| {
        if let Some(i) = st.local_storage.iter().position(|(ik, _)| *ik == k) {
            st.local_storage.remove(i);
            if st.local_storage_persists {
                st.requests.push(HostRequest::Storage { key: Some(k), value: None });
            }
        }
    });
    Ok(Value::Undefined)
}

fn ls_clear(_: &mut Call) -> Result<Value> {
    with(|st| {
        if !st.local_storage.is_empty() {
            st.local_storage.clear();
            if st.local_storage_persists {
                st.requests.push(HostRequest::Storage { key: None, value: None });
            }
        }
    });
    Ok(Value::Undefined)
}

/// `imgSource(id)`: what an `<img>` shows, as [`oxide_css::srcset`] chooses it: `[key, url,
/// density]`, or `null`.
fn img_source(c: &mut Call) -> Result<Value> {
    let Some(id) = id_arg(c, 0) else { return Ok(Value::Null) };
    let base = with(|st| st.base());
    let chosen = with(|st| oxide_css::srcset::choose(&st.doc, id, &base, &st.media()));
    Ok(chosen.map_or(Value::Null, |c| Value::list([s(&c.key), s(c.url.as_str()), Value::from(c.density as f64)])))
}

/// `loadImage(key, lazy)`: an `<img>` shows this ([`oxide_css::srcset::Chosen::key`]); the host fetches it and
/// answers with [`crate::Runtime::image_loaded`]. False if the address is too long for it.
fn load_image(c: &mut Call) -> Result<Value> {
    let url = c.str(0)?;
    if url.len() <= MAX_IMAGE_URL {
        let lazy = c.truthy(1);
        with(|st| {
            if !lazy {
                st.images_out.insert(url.clone());
            }
            st.requests.push(HostRequest::LoadImage { url });
        });
        return Ok(Value::Bool(true));
    }
    Ok(Value::Bool(false))
}

/// `data:` URLs past this length aren't sent to the host: no picture comes of them.
const MAX_IMAGE_URL: usize = 32 << 20;

/// `decodeUtf8(bytes)`: a Uint8Array as UTF-8 text (invalid sequences become U+FFFD; a
/// leading byte-order mark is dropped). Fast path for `Response.text()` and friends.
pub(crate) fn decode_utf8(c: &mut Call) -> Result<Value> {
    let bytes = c.bytes(0)?.unwrap_or_default();
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes);
    Ok(s(&String::from_utf8_lossy(bytes)))
}

/// The window that the first two arguments name: `parent`, `top`, `opener`, `own`, `window`
/// or `above` with its number, or `child` with the `<iframe>` element's id.
fn target_arg(c: &mut Call) -> Result<Option<MessageTarget>> {
    Ok(Some(match c.str(0)?.as_str() {
        "parent" => MessageTarget::Parent,
        "top" => MessageTarget::Top,
        "above" => MessageTarget::Above(c.number(1)?.unwrap_or(0.0) as u32),
        "opener" => MessageTarget::Opener,
        "own" => MessageTarget::Own,
        "window" => MessageTarget::Window(c.number(1)?.unwrap_or(0.0) as u32),
        _ => return Ok(id_arg(c, 1).map(MessageTarget::Child)),
    }))
}

/// `tellWindow(kind, which, ask, url)`: see [`WindowAsk`].
fn tell_window(c: &mut Call) -> Result<Value> {
    let Some(target) = target_arg(c)? else { return Ok(Value::Undefined) };
    let ask = match c.str(2)?.as_str() {
        "close" => WindowAsk::Close,
        "focus" => WindowAsk::Focus,
        _ => WindowAsk::Go(c.str(3)?),
    };
    with(|st| st.requests.push(HostRequest::TellWindow { target, ask }));
    Ok(Value::Undefined)
}

/// `postMessage(kind, which, data, targetOrigin)`: `data` is already serialized.
fn post_message(c: &mut Call) -> Result<Value> {
    let Some(target) = target_arg(c)? else { return Ok(Value::Undefined) };
    let data = c.str(2)?;
    let target_origin = c.str(3)?;
    with(|st| st.requests.push(HostRequest::PostMessage { target, data, target_origin }));
    Ok(Value::Undefined)
}

fn match_media(c: &mut Call) -> Result<Value> {
    let q = c.str(0)?;
    let mc = with(|st| st.media());
    Ok(Value::from(MediaList::parse(&parse_values(&q)).matches(&mc)))
}

/// `cssSupports(property, value)`: whether Oxide's cascade understands the declaration, and
/// `cssSupports(condition)`: what `@supports` would answer.
fn css_supports(c: &mut Call) -> Result<Value> {
    let p = c.str(0)?;
    if c.is_nullish(1) {
        return Ok(Value::from(oxide_css::supports::matches_text(&p)));
    }
    let v = c.str(1)?;
    Ok(Value::from(oxide_css::supports(&p, &v)))
}

fn now(_: &mut Call) -> Result<Value> {
    Ok(Value::from(with(|st| st.start.elapsed().as_secs_f64() * 1000.0)))
}

/// How long a timer waits. No clock counts to the largest numbers of a script, and nobody
/// waits for more than some years.
pub(crate) fn timer_delay(ms: f64) -> Duration {
    const MOST: f64 = 1e12;
    if ms.is_finite() { Duration::from_secs_f64(ms.clamp(0.0, MOST) / 1000.0) } else { Duration::ZERO }
}

/// `setTimer(ms, repeat)` → id.
fn set_timer(c: &mut Call) -> Result<Value> {
    let d = timer_delay(c.num(0).unwrap_or(0.0));
    let repeat = c.truthy(1);
    let id = with(|st| {
        let id = st.next_timer;
        st.next_timer += 1;
        // Intervals below 4 ms are clamped, as browsers do, so loops can't spin.
        let interval = repeat.then(|| d.max(Duration::from_millis(4)));
        if st.closed {
            return id;
        }
        st.timers.push(Timer { due: Instant::now() + d, id, interval });
        id
    });
    Ok(Value::from(id))
}

fn clear_timer(c: &mut Call) -> Result<Value> {
    if let Some(id) = c.num(0) {
        with(|st| st.cancelled.insert(id as u32));
    }
    Ok(Value::Undefined)
}

// ---------------------------------------------------------------------------------------
// Dedicated workers (see worker.rs)

fn hub() -> Option<std::sync::Arc<crate::worker::Hub>> {
    with(|st| st.workers.clone())
}

/// `workerStart(id, url, source, name, navigatorJson, module)`: starts a worker. `source` is the
/// script of a `blob:` URL (else null: the worker fetches `url`). False when workers
/// aren't available or too many are running.
fn worker_start(c: &mut Call) -> Result<Value> {
    let id = c.num(0).unwrap_or(0.0) as u32;
    let href = c.str(1)?;
    let source = c.opt_str(2)?;
    let name = c.str(3)?;
    let navigator = c.str(4)?;
    let module = c.truthy(5);
    let (Some(hub), Ok(url)) = (hub(), Url::parse(&href)) else { return Ok(Value::from(false)) };
    // Workers run the page's own scripts: same origin, or a blob the page made.
    let same_origin = with(|st| st.same_origin(&url));
    let allowed = same_origin || (url.scheme() == "blob" && source.is_some());
    if !allowed {
        return Ok(Value::from(false));
    }
    let may_store = with(|st| st.may_store());
    Ok(Value::from(hub.start(crate::worker::Init { id, url, source, name, navigator, module, may_store })))
}

fn worker_post(c: &mut Call) -> Result<Value> {
    let id = c.num(0).unwrap_or(0.0) as u32;
    let data = c.str(1)?;
    let ports = crate::worker::ids_arg(c, 2)?;
    let buffers = c.memories(3)?;
    if let Some(hub) = hub() {
        hub.page_post(id, data, ports, buffers);
    }
    Ok(Value::Undefined)
}

fn worker_terminate(c: &mut Call) -> Result<Value> {
    let id = c.num(0).unwrap_or(0.0) as u32;
    if let Some(hub) = hub() {
        hub.terminate(id);
    }
    Ok(Value::Undefined)
}

fn port_send(c: &mut Call) -> Result<Value> {
    let port = c.num(0).unwrap_or(0.0) as u64;
    let data = c.str(1)?;
    let ports = crate::worker::ids_arg(c, 2)?;
    let buffers = c.memories(3)?;
    if let Some(hub) = hub() {
        hub.page_port_send(port, data, ports, buffers);
    }
    Ok(Value::Undefined)
}

/// A process-wide port id owned by the page. Without workers ids are still unique, but
/// nothing can be sent to them (every port stays in this engine).
fn new_port_id(_: &mut Call) -> Result<Value> {
    static LOCAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1 << 40);
    let id = match hub() {
        Some(hub) => hub.page_new_port(),
        None => LOCAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
    };
    Ok(Value::from(id))
}

/// `n` bytes (at most 65,536) from the OS's cryptographically secure generator, for
/// `crypto.getRandomValues` (pages and workers).
pub(crate) fn random_bytes(c: &mut Call) -> Result<Value> {
    let n = c.num(0).filter(|n| n.is_finite()).unwrap_or(0.0).clamp(0.0, 65536.0) as usize;
    let mut buf = vec![0u8; n];
    getrandom::fill(&mut buf).map_err(|e| Error::Plain(format!("no random source: {e}")))?;
    Ok(Value::list(buf.into_iter().map(Value::from)))
}

fn log(c: &mut Call) -> Result<Value> {
    let level = match c.str(0)?.as_str() {
        "warn" => LogLevel::Warn,
        "error" => LogLevel::Error,
        "debug" => LogLevel::Debug,
        _ => LogLevel::Log,
    };
    let msg = c.str(1)?;
    with(|st| {
        if st.console.len() < 2000 {
            st.console.push((level, msg));
        }
    });
    Ok(Value::Undefined)
}

/// `submit(url, contentType, body, binary, layout)`: a POST form navigation.
fn submit(c: &mut Call) -> Result<Value> {
    let u = c.str(0)?;
    let content_type = c.str(1)?;
    let body = forms::body(c, 2)?.unwrap_or_default();
    with(|st| {
        if let Ok(abs) = st.url.join(&u) {
            st.requests.push(HostRequest::Submit { url: abs.to_string(), content_type, body });
        }
    });
    Ok(Value::Undefined)
}

/// `document.cookie` (getter): asks the host, which owns the cookie jar.
fn get_cookie(_: &mut Call) -> Result<Value> {
    Ok(s(&with(|st| st.cookies.as_ref().zip(st.principal.as_ref()).map(|(c, u)| c.get(st.cookie_url(u))).unwrap_or_default())))
}

/// `document.cookie = "name=value; …"`.
fn set_cookie(c: &mut Call) -> Result<Value> {
    let v = c.str(0)?;
    with(|st| {
        if let (Some(c), Some(u)) = (&st.cookies, &st.principal) {
            c.set(st.cookie_url(u), &v);
        }
    });
    Ok(Value::Undefined)
}

// ---------------------------------------------------------------------------------------
// Canvas 2D (see `canvas.rs` for the path and paint encodings)

/// `cssColor(text)` → [r, g, b, a] (0–255, alpha 0–1), or `null` if it isn't a colour.
/// `currentcolor` is black (canvases resolve it against their element; good enough).
fn css_color(c: &mut Call) -> Result<Value> {
    let text = c.str(0)?;
    let c = match oxide_css::values::color(&parse_values(&text)) {
        Some(oxide_css::values::ColorValue::Rgba(c)) => c,
        Some(oxide_css::values::ColorValue::CurrentColor) => oxide_css::values::Rgba::BLACK,
        None => return Ok(Value::Null),
    };
    let v = [c.r as f64, c.g as f64, c.b as f64, c.a as f64 / 255.0].map(Value::from);
    Ok(Value::list(v))
}

fn num(c: &mut Call, i: usize) -> Result<f64> {
    Ok(c.number(i)?.unwrap_or(0.0))
}

/// Runs `f` on canvas argument 0's bitmap, if it has one.
fn on_canvas(c: &Call, f: impl FnOnce(&mut crate::canvas::Canvas)) {
    if let Some(n) = id_arg(c, 0) {
        with(|st| {
            if let Some(c) = st.canvases.get_mut(n) {
                f(c);
            }
        });
    }
}

fn cv_reset(c: &mut Call) -> Result<Value> {
    let (w, h) = (num(c, 1)?.clamp(0.0, 1e6) as u32, num(c, 2)?.clamp(0.0, 1e6) as u32);
    if let Some(n) = id_arg(c, 0) {
        with(|st| st.canvases.reset(n, w, h));
    }
    Ok(Value::Undefined)
}

/// The shadow in argument `i` (see `canvas.rs`), if there is one.
fn shadow_arg(c: &mut Call, i: usize) -> Result<Option<crate::canvas::Shadow>> {
    Ok(crate::canvas::Shadow::new(&c.nums(i)?))
}

/// `cvFill(id, path, paint, evenOdd, shadow)`.
fn cv_fill(c: &mut Call) -> Result<Value> {
    let (p, paint) = (c.nums(1)?, c.nums(2)?);
    let (even_odd, shadow) = (c.truthy(3), shadow_arg(c, 4)?);
    let bitmap = crate::canvas::paint_bitmap(&paint);
    if let (Some(p), Some(ink)) = (crate::canvas::path(&p), crate::canvas::paint(&paint, bitmap.as_deref())) {
        on_canvas(c, |cv| cv.fill(&p, &ink, even_odd, shadow));
    }
    Ok(Value::Undefined)
}

/// `cvStroke(id, path, paint, width, cap, join, miter, dashes, dashOffset, shadow)`.
fn cv_stroke(c: &mut Call) -> Result<Value> {
    let (p, paint) = (c.nums(1)?, c.nums(2)?);
    let look = (num(c, 3)? as f32, num(c, 4)? as u8, num(c, 5)? as u8, num(c, 6)? as f32);
    let dashes: Vec<f32> = c.nums(7)?.into_iter().map(|d| d as f32).collect();
    let (offset, shadow) = (num(c, 8)? as f32, shadow_arg(c, 9)?);
    let bitmap = crate::canvas::paint_bitmap(&paint);
    if let (Some(p), Some(ink)) = (crate::canvas::path(&p), crate::canvas::paint(&paint, bitmap.as_deref())) {
        on_canvas(c, |cv| cv.stroke(&p, &ink, look, (&dashes, offset), shadow));
    }
    Ok(Value::Undefined)
}

fn cv_clear(c: &mut Call) -> Result<Value> {
    if let Some(p) = crate::canvas::path(&c.nums(1)?) {
        on_canvas(c, |cv| cv.clear(&p));
    }
    Ok(Value::Undefined)
}

fn cv_clip(c: &mut Call) -> Result<Value> {
    let even_odd = c.truthy(2);
    if let Some(p) = crate::canvas::path(&c.nums(1)?) {
        on_canvas(c, |cv| cv.clip(&p, even_odd));
    }
    Ok(Value::Undefined)
}

fn cv_save(c: &mut Call) -> Result<Value> {
    on_canvas(c, |cv| cv.save());
    Ok(Value::Undefined)
}

fn cv_restore(c: &mut Call) -> Result<Value> {
    on_canvas(c, |cv| cv.restore());
    Ok(Value::Undefined)
}

/// `cvText(id, text, x, y, font, align, baseline, maxWidth, transform, paint, stroke, lineWidth, shadow)`.
fn cv_text(c: &mut Call) -> Result<Value> {
    let text = c.str(1)?;
    let (x, y) = (num(c, 2)? as f32, num(c, 3)? as f32);
    let Some(font) = crate::canvas::parse_font(&c.str(4)?) else { return Ok(Value::Undefined) };
    let (align, baseline) = (num(c, 5)? as u8, num(c, 6)? as u8);
    let max = num(c, 7)?;
    let xf = c.nums(8)?;
    let Ok(xf) = <[f64; 6]>::try_from(xf.as_slice()) else { return Ok(Value::Undefined) };
    let paint = c.nums(9)?;
    let stroke = c.truthy(10);
    let (width, shadow) = (num(c, 11)? as f32, shadow_arg(c, 12)?);
    let max = (max > 0.0 && max.is_finite()).then_some(max as f32);
    let path = crate::canvas::text_path(&font, &text, x, y, align, baseline, max, xf.map(|v| v as f32));
    let bitmap = crate::canvas::paint_bitmap(&paint);
    if let (Some(p), Some(ink)) = (path, crate::canvas::paint(&paint, bitmap.as_deref())) {
        on_canvas(
            c,
            |cv| {
                if stroke { cv.stroke(&p, &ink, (width, 0, 0, 10.0), (&[], 0.0), shadow) } else { cv.fill(&p, &ink, false, shadow) }
            },
        );
    }
    Ok(Value::Undefined)
}

/// `cvMeasure(font, text)` → [width, ascent, descent].
fn cv_measure(c: &mut Call) -> Result<Value> {
    let font = crate::canvas::parse_font(&c.str(0)?).unwrap_or_else(|| crate::canvas::parse_font("10px sans-serif").expect("valid"));
    let (w, asc, desc) = crate::canvas::measure(&font, &c.str(1)?);
    Ok(Value::list([w, asc, desc].map(Value::from)))
}

/// A coordinate that sums don't overflow with.
fn place(v: f64) -> i64 {
    v.clamp(-1e9, 1e9) as i64
}

/// `cvGet(id, x, y, w, h)` → Uint8Array of un-premultiplied RGBA; `null` if the page may not
/// read it.
fn cv_get(c: &mut Call) -> Result<Value> {
    let (x, y) = (place(num(c, 1)?), place(num(c, 2)?));
    let (w, h) = (num(c, 3)?.clamp(0.0, 16384.0) as u32, num(c, 4)?.clamp(0.0, 16384.0) as u32);
    if (w as u64) * (h as u64) > crate::canvas::MAX_PIXELS {
        return Err(Error::Range("getImageData: area too large".into()));
    }
    let mut out = None;
    on_canvas(c, |cv| out = Some(cv.read(x, y, w, h)));
    let blank = || Some(vec![0u8; (w as usize) * (h as usize) * 4]);
    Ok(out.unwrap_or_else(blank).map_or(Value::Null, Value::Bytes))
}

/// `cvPut(id, rgba, w, h, x, y)`.
fn cv_put(c: &mut Call) -> Result<Value> {
    let Some(data) = c.bytes(1)? else { return Ok(Value::Undefined) };
    let (w, h) = (num(c, 2)?.max(0.0) as u32, num(c, 3)?.max(0.0) as u32);
    let (x, y) = (place(num(c, 4)?), place(num(c, 5)?));
    on_canvas(c, |cv| cv.write(&data, w, h, x, y));
    Ok(Value::Undefined)
}

/// A bitmap's number, for the call that follows, with its pixels' size and the one it is said
/// to have: `[number, w, h, own w, own h]`.
fn bitmap_value(st: &State, b: std::rc::Rc<crate::canvas::Bitmap>, own: Option<(f32, f32)>) -> Value {
    let (w, h) = b.size();
    let own = own.unwrap_or((w as f32, h as f32));
    let Some((n, _)) = st.bitmaps.hold(b, crate::canvas::Use::Once) else { return Value::Null };
    Value::list([n as f64, w as f64, h as f64, own.0 as f64, own.1 as f64].map(Value::from))
}

/// `cvTake(id)`: what a canvas shows now, as [`bitmap_value`]; `null` without a bitmap.
fn cv_take(c: &mut Call) -> Result<Value> {
    let Some(n) = id_arg(c, 0) else { return Ok(Value::Null) };
    Ok(with(|st| match st.canvases.get_mut(n).map(|c| c.bitmap()) {
        Some(b) => bitmap_value(st, b, None),
        None => Value::Null,
    }))
}

fn pixels_bitmap(p: crate::PicturePixels) -> Option<(std::rc::Rc<crate::canvas::Bitmap>, (f32, f32))> {
    Some((crate::canvas::Bitmap::from_pixels(p.width, p.height, p.pixels, p.clean)?, p.own))
}

/// `cvPicture(key)`: a loaded picture (the key is `imgSource`'s), as [`bitmap_value`].
fn cv_picture(c: &mut Call) -> Result<Value> {
    let key = c.str(0)?;
    if let Some(b) = with(|st| st.drawn_pictures.get(&key)) {
        return Ok(with(|st| bitmap_value(st, b, None)));
    }
    let source = with(|st| st.picture_source.clone());
    let found = source.filter(|_| crate::video_of_key(&key).is_none()).and_then(|s| pixels_bitmap(s.picture(&key)?));
    Ok(found.map_or(Value::Null, |(b, own)| {
        with(|st| {
            st.drawn_pictures.put(key, b.clone());
            bitmap_value(st, b, Some(own))
        })
    }))
}

/// `cvVideo(id)`: what a `<video>` shows now, as [`bitmap_value`].
fn cv_video(c: &mut Call) -> Result<Value> {
    let Some(n) = id_arg(c, 0) else { return Ok(Value::Null) };
    let source = with(|st| st.picture_source.clone());
    let found = source.and_then(|s| pixels_bitmap(s.picture(&crate::video_key(n))?));
    Ok(found.map_or(Value::Null, |(b, own)| with(|st| bitmap_value(st, b, Some(own)))))
}

/// `cvData(rgba, w, h)`: the pixels of an `ImageData`, as [`bitmap_value`].
fn cv_data(c: &mut Call) -> Result<Value> {
    let data = c.bytes(0)?.unwrap_or_default();
    let (w, h) = (num(c, 1)?.clamp(0.0, 1e6) as u32, num(c, 2)?.clamp(0.0, 1e6) as u32);
    Ok(crate::canvas::of_data(&data, w, h).map_or(Value::Null, |b| with(|st| bitmap_value(st, b, None))))
}

/// `cvDecode(bytes)`: a picture's file that the page has, as [`bitmap_value`].
fn cv_decode(c: &mut Call) -> Result<Value> {
    let data = c.bytes(0)?.unwrap_or_default();
    let source = with(|st| st.picture_source.clone());
    let found = source.and_then(|s| pixels_bitmap(s.decode(data)?));
    Ok(found.map_or(Value::Null, |(b, own)| with(|st| bitmap_value(st, b, Some(own)))))
}

/// Number `i` of the arguments as four coordinates.
fn four(c: &mut Call, i: usize) -> Result<Option<[f32; 4]>> {
    Ok(<[f64; 4]>::try_from(c.nums(i)?.as_slice()).ok().map(|a| a.map(|x| x as f32)))
}

fn hold(c: &mut Call, b: std::rc::Rc<crate::canvas::Bitmap>, what: crate::canvas::Use) -> Value {
    let bytes = b.bytes();
    let Some((n, freed)) = with(|st| st.bitmaps.hold(b, what)) else { return Value::Null };
    c.held_outside(bytes as i64 - freed as i64);
    Value::from(n)
}

/// `cvKeep(bitmap, own w, own h, [sx, sy, sw, sh], w, h, flip)`: that part of it as a bitmap
/// of its own, which stays until `cvDrop`. `null` if it is too large.
fn cv_keep(c: &mut Call) -> Result<Value> {
    let Some(src) = crate::canvas::bitmap(num(c, 0)? as u32) else { return Ok(Value::Null) };
    let own = (num(c, 1)? as f32, num(c, 2)? as f32);
    let Some(from) = four(c, 3)? else { return Ok(Value::Null) };
    let (w, h) = (num(c, 4)?, num(c, 5)?);
    if !(w <= 1e6 && h <= 1e6) {
        return Ok(Value::Null);
    }
    let size = (w.max(0.0) as u32, h.max(0.0) as u32);
    let made = crate::canvas::resized(&src, own, from, size, c.truthy(6));
    Ok(made.map_or(Value::Null, |b| hold(c, b, crate::canvas::Use::Kept)))
}

/// `cvPattern(bitmap)`: the same one, to paint with until `cvDrop`.
fn cv_pattern(c: &mut Call) -> Result<Value> {
    let b = crate::canvas::bitmap(num(c, 0)? as u32);
    Ok(b.map_or(Value::Null, |b| hold(c, b, crate::canvas::Use::Pattern)))
}

/// `cvDrop(bitmap, held)`: `held` if it came from `cvKeep` or `cvPattern`.
fn cv_drop(c: &mut Call) -> Result<Value> {
    let held = c.truthy(1);
    let bytes = crate::canvas::forget(num(c, 0)? as u32, held);
    if held {
        c.held_outside(-(bytes as i64));
    }
    Ok(Value::Undefined)
}

/// `cvDraw(dst, bitmap, own w, own h, [sx, sy, sw, sh], [dx, dy, dw, dh], transform, alpha,
/// blend, smooth, shadow)`.
fn cv_draw(c: &mut Call) -> Result<Value> {
    let Some(src) = crate::canvas::bitmap(num(c, 1)? as u32) else { return Ok(Value::Undefined) };
    let own = (num(c, 2)? as f32, num(c, 3)? as f32);
    let (Some(from), Some(to)) = (four(c, 4)?, four(c, 5)?) else { return Ok(Value::Undefined) };
    let place = <[f64; 6]>::try_from(c.nums(6)?.as_slice()).ok().and_then(|m| crate::canvas::matrix(m.map(|v| v as f32)));
    let Some(place) = place else { return Ok(Value::Undefined) };
    let (alpha, blend, smooth) = (num(c, 7)? as f32, num(c, 8)? as usize, c.truthy(9));
    let shadow = shadow_arg(c, 10)?;
    on_canvas(c, |cv| {
        cv.draw(&src, &crate::canvas::Drawn { own, from, to, place, alpha, blend, smooth }, shadow);
    });
    Ok(Value::Undefined)
}

/// `cvPng(id)` → the bitmap as PNG bytes (empty without a bitmap); `null` if the page may not
/// read it.
fn cv_png(c: &mut Call) -> Result<Value> {
    let mut png = Some(Vec::new());
    on_canvas(c, |cv| png = cv.png());
    Ok(png.map_or(Value::Null, Value::Bytes))
}

/// Registers every primitive on a global `__oxide` object.
/// `origin()`: the document's origin as text (`null`: an opaque one).
fn origin(_: &mut Call) -> Result<Value> {
    Ok(s(&with(|st| st.principal.as_ref().map_or("null".into(), |p| p.origin().ascii_serialization()))))
}

/// `sameOrigin(url)`: whether the document has the origin of `url`.
fn same_origin(c: &mut Call) -> Result<Value> {
    let u = c.str(0)?;
    Ok(Value::from(with(|st| Url::parse(&u).is_ok_and(|u| st.same_origin(&u)))))
}

/// `noScripts()`: whether the document's sandbox runs none.
fn no_scripts(_: &mut Call) -> Result<Value> {
    Ok(Value::from(with(|st| st.no_scripts || st.closed)))
}

/// `isClosed()`: whether this is the document of a frame that is gone.
fn is_closed(_: &mut Call) -> Result<Value> {
    Ok(Value::from(with(|st| st.closed)))
}

/// `isInitial()`: whether this is the `about:blank` a frame starts with.
fn is_initial(_: &mut Call) -> Result<Value> {
    Ok(Value::from(with(|st| st.initial.is_some())))
}

/// `takeNode(realm, node)`: copies a detached subtree of another realm's document into
/// this one. Answers each node's old and new number, in tree order.
fn take_node(c: &mut Call) -> Result<Value> {
    let (Some(realm), Some(node)) = (c.num(0), id_arg(c, 1)) else { return Ok(Value::Null) };
    let pairs = OTHERS.with_borrow(|o| {
        let from = &o.get(&(realm as u32))?.doc;
        if !valid(from, node) {
            return None;
        }
        with(|st| {
            let new = st.doc.import(from, node);
            let old = std::iter::once(node).chain(from.descendants_and_contents(node));
            let new: Vec<NodeId> = std::iter::once(new).chain(st.doc.descendants_and_contents(new)).collect();
            // Scripts that ran don't run again.
            let was = &o.get(&(realm as u32))?.started_scripts;
            let pairs: Vec<(NodeId, NodeId)> = old.zip(new).collect();
            st.started_scripts.extend(pairs.iter().filter(|(a, _)| was.contains(a)).map(|(_, b)| *b));
            Some(pairs)
        })
    });
    Ok(pairs.map_or(Value::Null, |p| Value::list(p.into_iter().flat_map(|(a, b)| [a.0, b.0]))))
}

/// `realm()`: this document's number among the page's.
fn realm(_: &mut Call) -> Result<Value> {
    Ok(Value::from(CURRENT.get()))
}

pub(crate) fn natives() -> Vec<(&'static str, Native, usize)> {
    let table: &[(&str, Native, usize)] = &[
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
        ("takeSlotChanges", take_slot_changes, 0),
        ("eventParent", event_parent, 1),
        ("assignedSlot", assigned_slot, 1),
        ("takeCeReactions", take_ce_reactions, 0),
        ("elementsNamed", elements_named, 2),
        ("cloneNode", clone_node, 2),
        ("mediaCanPlay", media_can_play, 1),
        ("mediaTypeSupported", media_type_supported, 1),
        ("mediaCmd", media_cmd, 5),
        ("setFullscreen", set_fullscreen, 2),
        ("setModals", set_modals, 1),
        ("qsa", qsa, 3),
        ("matches", matches, 2),
        ("byId", by_id, 1),
        ("define", define, 1),
        ("laidOut", laid_out, 0),
        ("quirks", quirks, 0),
        ("version", version, 1),
        ("namedElement", named_element, 1),
        ("createDoctype", create_doctype, 3),
        ("doctypeId", doctype_id, 2),
        ("docEl", doc_el, 0),
        ("head", head, 0),
        ("body", body, 0),
        ("title", title, 0),
        ("setTitle", set_title, 1),
        ("href", href, 0),
        ("resolve", resolve, 1),
        ("navigate", navigate, 1),
        ("setUrl", set_url, 1),
        ("history", history, 2),
        ("openTab", open_tab, 3),
        ("tellWindow", tell_window, 4),
        ("download", download, 2),
        ("saveData", save_data, 3),
        ("menu", menu, 2),
        ("viewport", viewport, 0),
        ("wants", wants, 0),
        ("pixelRatio", pixel_ratio, 0),
        ("postMessage", post_message, 4),
        ("lsGet", ls_get, 1),
        ("lsKeys", ls_keys, 0),
        ("lsSet", ls_set, 2),
        ("lsRemove", ls_remove, 1),
        ("lsClear", ls_clear, 0),
        ("imgSource", img_source, 1),
        ("loadImage", load_image, 2),
        ("cvReset", cv_reset, 3),
        ("cvFill", cv_fill, 5),
        ("cvStroke", cv_stroke, 10),
        ("cvClear", cv_clear, 2),
        ("cvClip", cv_clip, 3),
        ("cvSave", cv_save, 1),
        ("cvRestore", cv_restore, 1),
        ("cvText", cv_text, 13),
        ("cvMeasure", cv_measure, 2),
        ("cvGet", cv_get, 5),
        ("cvPut", cv_put, 6),
        ("cvDraw", cv_draw, 11),
        ("cvTake", cv_take, 1),
        ("cvPicture", cv_picture, 1),
        ("cvVideo", cv_video, 1),
        ("cvData", cv_data, 3),
        ("cvDecode", cv_decode, 1),
        ("cvKeep", cv_keep, 7),
        ("cvPattern", cv_pattern, 1),
        ("cvDrop", cv_drop, 2),
        ("cvPng", cv_png, 1),
        ("cssColor", css_color, 1),
        ("matchMedia", match_media, 1),
        ("cssSupports", css_supports, 2),
        ("now", now, 0),
        ("setTimer", set_timer, 2),
        ("clearTimer", clear_timer, 1),
        ("log", log, 2),
        ("randomBytes", random_bytes, 1),
        ("workerStart", worker_start, 6),
        ("workerPost", worker_post, 4),
        ("workerTerminate", worker_terminate, 1),
        ("portSend", port_send, 4),
        ("newPortId", new_port_id, 0),
        ("submit", submit, 5),
        ("inOrder", in_order, 2),
        ("isOwn", is_own, 1),
        ("fontsDue", fonts_due, 1),
        ("takeMutations", take_mutations, 0),
        ("setObserving", set_observing, 1),
        ("getCookie", get_cookie, 0),
        ("setCookie", set_cookie, 1),
        ("focused", focused, 0),
        ("setFocus", set_focus_native, 2),
        ("takeChanged", take_changed, 1),
        ("getValue", get_value, 1),
        ("hasText", has_text, 1),
        ("setValue", set_value, 2),
        ("valueEdited", value_edited, 1),
        ("caret", caret, 0),
        ("setCaret", set_caret, 2),
        ("selectionRange", selection_range, 0),
        ("isTextField", is_text_field, 1),
        ("isFocusable", is_focusable, 1),
        ("hovered", hovered, 0),
        ("origin", origin, 0),
        ("sameOrigin", same_origin, 1),
        ("noScripts", no_scripts, 0),
        ("isClosed", is_closed, 0),
        ("isInitial", is_initial, 0),
        ("takeNode", take_node, 2),
        ("realm", realm, 0),
        ("userAgent", user_agent, 0),
    ];
    [
        table,
        crate::asks::NATIVES,
        crate::geometry::NATIVES,
        crate::css::NATIVES,
        crate::motion::NATIVES,
        crate::ranges::NATIVES,
        crate::text::NATIVES,
        crate::write::NATIVES,
        forms::NATIVES,
        crate::permits::NATIVES,
    ]
    .concat()
}

/// `navigator.userAgent`: what requests say in `User-Agent` (`oxide_net::USER_AGENT`), without
/// the address at its end.
fn user_agent(_: &mut Call) -> Result<Value> {
    Ok(s(concat!("Mozilla/5.0 (Windows NT 10.0; Win64; x64) Oxide/", env!("CARGO_PKG_VERSION"))))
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
        self.typed.remove(&n);
        self.store_value(n, v);
        self.interaction_dirty = true;
        self.mark_grown(n);
    }

    /// Keeps a field's value. Whether there is any can matter to `:placeholder-shown`.
    pub fn store_value(&mut self, n: NodeId, v: String) {
        let changed = self.doc.set_blank(n, v.is_empty());
        self.form.values.insert(n, v);
        self.values_changed += 1;
        if changed && self.doc.element(n).is_some_and(|e| e.attr("placeholder").is_some()) {
            self.touch();
        }
    }
}

fn focused(_: &mut Call) -> Result<Value> {
    Ok(id_val(with(|st| st.form.focus)))
}

fn hovered(_: &mut Call) -> Result<Value> {
    Ok(id_val(with(|st| st.estate.hover)))
}

/// `setFocus(id | -1, visible)`.
fn set_focus_native(c: &mut Call) -> Result<Value> {
    let node = id_arg(c, 0);
    let visible = c.truthy(1);
    with(|st| {
        let node = node.filter(|&n| valid(&st.doc, n));
        st.set_focus(node, visible);
    });
    Ok(Value::Undefined)
}

/// Whether the focused field's value changed since it gained focus (for `change`).
fn take_changed(c: &mut Call) -> Result<Value> {
    Ok(Value::from(on_node(c, false, |st, id| st.focus_value.as_ref().is_some_and(|v| *v != st.value(id)))))
}

fn get_value(c: &mut Call) -> Result<Value> {
    let get = |st: &mut State, id| {
        let text = st.value(id);
        match oxide_html::form::date_format(&st.doc, id) {
            Some(f) => oxide_html::form::date_value(f, &text),
            None => text,
        }
    };
    Ok(s(&on_node(c, String::new(), get)))
}

/// `hasText(id)`: whether a field shows text, be it a value or not (half a date isn't).
fn has_text(c: &mut Call) -> Result<Value> {
    Ok(on_node(c, false, |st, id| !st.value(id).is_empty()).into())
}

fn value_edited(c: &mut Call) -> Result<Value> {
    Ok(on_node(c, false, |st, id| st.typed.contains(&id)).into())
}

fn set_value(c: &mut Call) -> Result<Value> {
    let v = c.str(1)?;
    on_node(c, (), |st, id| {
        let v = oxide_html::form::date_format(&st.doc, id).map_or_else(|| v.clone(), |f| oxide_html::form::date_value(f, &v));
        st.set_value(id, v);
    });
    Ok(Value::Undefined)
}

fn caret(_: &mut Call) -> Result<Value> {
    Ok(Value::from(with(|st| st.form.caret) as f64))
}

/// `selectionRange()` → [start, end] of the focused field (start == end: no selection).
fn selection_range(_: &mut Call) -> Result<Value> {
    let (a, b) = with(|st| {
        let c = st.form.caret;
        let a = st.form.anchor.unwrap_or(c);
        (a.min(c), a.max(c))
    });
    Ok(Value::list([Value::from(a), Value::from(b)]))
}

/// `setCaret(end, start?)`: puts the caret at `end`, selecting from `start` if given.
fn set_caret(c: &mut Call) -> Result<Value> {
    let n = c.number(0)?.unwrap_or(0.0).max(0.0) as usize;
    let start = match c.is_nullish(1) {
        true => None,
        false => c.number(1)?.map(|n| n.max(0.0) as usize),
    };
    with(|st| {
        let len = st.form.focus.map_or(0, |f| st.value(f).chars().count());
        st.form.caret = n.min(len);
        st.form.anchor = start.map(|s| s.min(len)).filter(|&s| s != n.min(len));
        st.interaction_dirty = true;
    });
    Ok(Value::Undefined)
}

fn is_text_field(c: &mut Call) -> Result<Value> {
    Ok(Value::from(on_node(c, false, |st, id| oxide_html::form::is_text_field(&st.doc, id))))
}

fn is_focusable(c: &mut Call) -> Result<Value> {
    Ok(Value::from(on_node(c, false, |st, id| oxide_html::form::is_focusable(&st.doc, id))))
}

fn path_of(doc: &Document, n: NodeId) -> Vec<NodeId> {
    std::iter::once(n).chain(doc.ancestors(n)).collect()
}

/// `mediaCanPlay(type)`: `canPlayType`'s answer.
fn media_can_play(c: &mut Call) -> Result<Value> {
    let ty = c.str(0)?;
    let answer = with(|st| oxide_media::mime::can_play_type(&ty, &(st.media_caps)()));
    Ok(Value::from(answer.as_str()))
}

/// `mediaTypeSupported(type)`: `MediaSource.isTypeSupported`.
fn media_type_supported(c: &mut Call) -> Result<Value> {
    let ty = c.str(0)?;
    Ok(Value::from(with(|st| oxide_media::mime::is_type_supported(&ty, &(st.media_caps)()))))
}

/// `mediaCmd(op, a, b, c, d)`: queues a media engine command (ids are the prelude's).
fn media_cmd(c: &mut Call) -> Result<Value> {
    use oxide_media::engine::Command as C;
    let op = c.str(0)?;
    let mut num = |i: usize| -> Result<f64> { Ok(c.number(i)?.unwrap_or(f64::NAN)) };
    let id = |x: f64| if x.is_finite() && x >= 0.0 { x as u32 } else { u32::MAX };
    let x = id(num(1)?);
    let cmd = match op.as_str() {
        "attach" => C::AttachSource { player: x, node: num(2)? as u64, ms: id(num(3)?) },
        "attachUrl" => C::AttachUrl { player: x, node: num(2)? as u64, url: c.str(3)? },
        "detach" => C::Detach { player: x },
        "addSourceBuffer" => C::AddSourceBuffer { ms: x, sb: id(num(2)?), mime: c.str(3)? },
        "changeType" => C::ChangeType { sb: x, mime: c.str(2)? },
        "removeSourceBuffer" => C::RemoveSourceBuffer { sb: x },
        "append" => {
            let Some(data) = c.bytes(2)? else { return Ok(Value::Undefined) };
            C::Append { sb: x, data }
        }
        "remove" => C::Remove { sb: x, start: num(2)?, end: num(3)? },
        "abort" => C::Abort { sb: x },
        "offset" => C::SetTimestampOffset { sb: x, offset: num(2)? },
        "window" => C::SetAppendWindow { sb: x, start: num(2)?, end: num(3)? },
        "duration" => C::SetDuration { ms: x, duration: num(2)? },
        "eos" => C::EndOfStream { ms: x },
        "play" => C::Play { player: x },
        "pause" => C::Pause { player: x },
        "seek" => C::Seek { player: x, time: num(2)? },
        "volume" => C::SetVolume { player: x, volume: num(2)?, muted: c.truthy(3) },
        "rate" => C::SetRate { player: x, rate: num(2)? },
        _ => return Ok(Value::Undefined),
    };
    with(|st| st.requests.push(HostRequest::Media(cmd)));
    Ok(Value::Undefined)
}

/// `setModals(ids)`: the open modal dialogs, the last one in front.
fn set_modals(c: &mut Call) -> Result<Value> {
    let ids = c.nums(0)?;
    let mut modals = [None; oxide_css::selector::MAX_MODALS];
    // Beyond that many, those furthest back are no longer modal.
    let shown = &ids[ids.len().saturating_sub(modals.len())..];
    for (slot, id) in modals.iter_mut().zip(shown) {
        *slot = Some(NodeId(*id as u32));
    }
    with(|st| {
        if st.estate.modals != modals {
            st.estate.modals = modals;
            st.interaction_dirty = true;
        }
    });
    Ok(Value::Undefined)
}

/// `setFullscreen(id, request)`: the element matching `:fullscreen` (-1: none); with
/// `request`, the browser is asked to show it so.
fn set_fullscreen(c: &mut Call) -> Result<Value> {
    let id = id_arg(c, 0);
    let request = c.truthy(1);
    with(|st| {
        if st.estate.fullscreen != id {
            st.estate.fullscreen = id;
            st.interaction_dirty = true;
        }
        if request {
            st.requests.push(HostRequest::Fullscreen(id));
        }
    });
    Ok(Value::Undefined)
}
