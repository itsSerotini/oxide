//! Iframes: nested browsing contexts.
//!
//! Each `<iframe>` gets its own [`Frame`]: a document loaded and run like a tab's, with
//! its own broker and its own id from a range tabs never use ([`is_frame`]). The loader, the layout cache and
//! the UI's scroll state are keyed by that id, so a frame reuses the tab machinery;
//! only [`FrameTree`] knows where each frame sits.
//!
//! - **Placement:** frames are keyed by their parent (a tab or a frame), the parent's
//!   navigation, and the `<iframe>` element. [`FrameTree::sync`] runs whenever a parent
//!   page arrives or changes: new iframes start loading, iframes whose `src` changed
//!   navigate, and frames whose element is gone are closed with their descendants.
//! - **Processes:** a frame of its parent's origin runs in the parent's renderer, where
//!   their scripts reach each other. Every other frame has its own (sandboxed) process.
//!   The loader decides, from the document that arrived ([`crate::loader::Loader::drain`]).
//! - **Partitioning:** a frame's requests and cookies are partitioned by the tab's
//!   site (`Page::asker`), never by the frame's own.
//! - **Navigation:** a frame that navigates (a link, `location`) loads in place.
//! - **Messages:** `postMessage` between frames goes through the browser
//!   ([`FrameTree::route_message`]), which checks the target origin and tells the
//!   receiver the sender's real origin; a renderer can't claim another one.

use std::collections::HashMap;
use std::sync::Arc;

use oxide_css::media::MediaContext;
use oxide_html::{Document, NodeId};
use oxide_js::{MessageSource, MessageTarget};
use url::Url;

use crate::loader::{LoadEvent, Loader};
use crate::origin::{Principal, Sandbox};
use crate::page::{Page, PageError};
use crate::script::HostMsg;
use crate::{PostBody, TabId};

/// Frame ids start here; tab ids stay far below.
pub const FRAME_ID_BASE: u64 = 1 << 48;

/// Nesting limit (a page framing itself must not recurse forever).
pub const MAX_DEPTH: u8 = 4;

/// Frames per document at most.
pub const MAX_FRAMES_PER_PAGE: usize = 16;

/// Frames per tab at most, whichever documents they are in.
const MAX_FRAMES_PER_TAB: usize = 128;

/// Tabs that pages have a hold on, at most.
const MAX_OPENED: usize = 256;

/// Tells a page, if it is still there, that a tab it opened is gone.
pub fn tell_page(loader: &Loader, (tab, nav): (TabId, u64), window: u32) {
    if let Some(h) = loader.host(tab).filter(|h| h.nav() == nav && window != 0) {
        h.send(HostMsg::WindowClosed(window));
    }
}

/// Whether `id` names a frame rather than a tab.
pub fn is_frame(id: TabId) -> bool {
    id.0 >= FRAME_ID_BASE
}

/// Where a frame is: an entry of the document in it.
#[derive(Debug, Clone, PartialEq)]
pub struct FramePlace {
    pub url: String,
    pub nav: u64,
    pub entry: u32,
    asked_by: String,
    state: Option<crate::HeldState>,
}

impl FramePlace {
    #[cfg(test)]
    pub fn test(url: &str, nav: u64, entry: u32) -> Self {
        Self { url: url.into(), nav, entry, asked_by: String::new(), state: None }
    }

    pub fn is(&self, other: &Self) -> bool {
        (self.nav, self.entry) == (other.nav, other.entry)
    }

    /// How much its `history.state` takes.
    pub(crate) fn held(&self) -> usize {
        self.state.as_ref().map_or(0, |s| s.json.len())
    }

    pub(crate) fn forget_state(&mut self) {
        self.state = None;
    }
}

/// A step in a tab's history that one of its frames took.
#[derive(Debug, Clone, PartialEq)]
pub struct FrameStep {
    pub frame: TabId,
    pub from: FramePlace,
    pub to: FramePlace,
}

/// What a frame does to its tab's history ([`crate::Browser::frame_changed`]).
#[derive(Debug, Clone, PartialEq)]
pub enum FrameChange {
    Step(FrameStep),
    /// What it shows is in the place of what it showed.
    Replace {
        frame: TabId,
        old: FramePlace,
        new: FramePlace,
    },
    /// The page in it went to another entry of its own.
    At {
        frame: TabId,
        at: FramePlace,
    },
    /// `history.go()` past its own entries.
    Go {
        frame: TabId,
        by: i32,
    },
}

/// Changes that wait for the window, which takes them after every event.
const MAX_CHANGES: usize = 1000;
/// Entries of its own that a frame's document may have.
const MAX_ENTRIES: usize = 100;

#[derive(Debug, Clone)]
pub enum FrameLoad {
    Loading,
    Loaded(Arc<Page>),
    Failed(PageError),
}

#[derive(Debug, Clone)]
pub struct Frame {
    pub id: TabId,
    /// The tab or frame whose document holds the `<iframe>`.
    pub parent: TabId,
    /// The parent's navigation the `<iframe>` belongs to.
    pub parent_nav: u64,
    /// The `<iframe>` element in the parent's document.
    pub node: NodeId,
    /// Who asks for what the document around it needs.
    pub around: oxide_net::Asker,
    /// The tab at the top of the tree.
    pub root: TabId,
    /// What the element asks for.
    src: Source,
    /// What its document was loaded with.
    sandbox: Sandbox,
    /// What the element asks for now, which counts from the next navigation on.
    next_sandbox: Sandbox,
    pub nav: u64,
    pub load: FrameLoad,
    /// The document it showed when its load began, and that one's navigation: it is back if
    /// the load turns out to be a file.
    before: Option<(u64, Arc<Page>)>,
    /// Where it is, and the entries its document has made.
    at: FramePlace,
    own: Vec<FramePlace>,
    /// Its load is a step from there.
    step_from: Option<FramePlace>,
    /// The site that asked for its load.
    asked_by: String,
    depth: u8,
}

impl Frame {
    fn begin(&mut self, nav: u64) {
        if let FrameLoad::Loaded(p) = &self.load {
            self.before = Some((self.nav, p.clone()));
        }
        self.nav = nav;
        self.load = FrameLoad::Loading;
    }

    /// Whether what is loaded in it may be a file to save.
    pub fn may_download(&self) -> bool {
        !self.sandbox.no_downloads
    }

    pub fn page(&self) -> Option<&Arc<Page>> {
        match &self.load {
            FrameLoad::Loaded(p) => Some(p),
            _ => None,
        }
    }
}

/// Every frame of every tab.
#[derive(Default)]
pub struct FrameTree {
    frames: HashMap<TabId, Frame>,
    /// (parent, parent navigation, iframe element) → frame.
    by_element: HashMap<(TabId, u64, NodeId), TabId>,
    /// Elements that show nothing, as there would be too many frames (their page knows).
    refused: std::collections::HashSet<(TabId, u64, NodeId)>,
    /// Nothing is shown in any.
    none: bool,
    next_id: u64,
    next_nav: u64,
    /// Frames whose load a page around them began, and that page.
    started: Vec<(TabId, TabId)>,
    opened: Vec<Opened>,
    changes: Vec<(TabId, FrameChange)>,
}

/// A tab that a page opened, and has a hold on.
struct Opened {
    /// The page: its tab or frame, and that one's navigation.
    by: (TabId, u64),
    origin: Principal,
    /// What the page calls it.
    window: u32,
    name: String,
    tab: TabId,
}

/// Finds a tab's navigation and page.
pub type PageOf<'a> = &'a dyn Fn(TabId) -> Option<(u64, Arc<Page>)>;

/// What an `<iframe>` element asks to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    /// `src` resolved; `about:srcdoc` or `about:blank` without one.
    pub url: Url,
    /// The `srcdoc` attribute.
    pub html: Option<String>,
}

/// What an `<iframe>` element asks to show. A `src` nothing can be loaded from
/// (`javascript:`, …) leaves the blank document it starts with.
pub fn iframe_source(doc: &Document, node: NodeId, base: &Url) -> Option<Source> {
    let about = |page: &str| Url::parse(page).expect("a valid URL");
    let e = doc.element(node)?;
    if let Some(html) = e.attr("srcdoc") {
        return Some(Source { url: about("about:srcdoc"), html: Some(html.to_string()) });
    }
    let src = e.attr("src").map(str::trim).filter(|s| !s.is_empty());
    let url = src.and_then(|s| base.join(s).ok()).filter(|u| matches!(u.scheme(), "http" | "https" | "data"));
    Some(Source { url: url.unwrap_or_else(|| about("about:blank")), html: None })
}

impl FrameTree {
    /// For pages that are read without their frames.
    pub fn without_frames() -> Self {
        Self { none: true, ..Self::default() }
    }

    pub fn get(&self, id: TabId) -> Option<&Frame> {
        self.frames.get(&id)
    }

    /// The frame an `<iframe>` element of `parent` (at its navigation `nav`) shows.
    pub fn frame_at(&self, parent: TabId, nav: u64, node: NodeId) -> Option<&Frame> {
        self.by_element.get(&(parent, nav, node)).and_then(|id| self.frames.get(id))
    }

    /// Every frame, for tests and DevTools.
    pub fn all(&self) -> impl Iterator<Item = &Frame> {
        self.frames.values()
    }

    fn depth_of(&self, id: TabId) -> u8 {
        self.frames.get(&id).map_or(0, |f| f.depth)
    }

    /// Whether `frame` is `of` or a frame inside it, however deep.
    pub fn within(&self, frame: TabId, of: TabId) -> bool {
        let mut at = Some(frame);
        while let Some(id) = at {
            if id == of {
                return true;
            }
            at = self.frames.get(&id).map(|f| f.parent);
        }
        false
    }

    /// The frames that [`Self::sync`] began to load since the last call, each with the page
    /// that wanted it.
    pub fn take_started(&mut self) -> Vec<(TabId, TabId)> {
        std::mem::take(&mut self.started)
    }

    /// The tab a frame is in; a tab is its own.
    pub fn root_of(&self, id: TabId) -> TabId {
        self.frames.get(&id).map_or(id, |f| f.root)
    }

    /// What frames did to their tabs' histories since the last call.
    pub fn take_changes(&mut self) -> Vec<(TabId, FrameChange)> {
        std::mem::take(&mut self.changes)
    }

    fn changed(&mut self, root: TabId, change: FrameChange) {
        if self.changes.len() < MAX_CHANGES {
            self.changes.push((root, change));
        }
    }

    /// Whether a frame may take the page around it elsewhere, as far as its sandbox goes.
    pub fn may_leave(&self, id: TabId) -> bool {
        self.frames.get(&id).is_some_and(|f| !f.sandbox.no_top)
    }

    /// The document of `id` is there, as load `nav`: a step, or in place of what was.
    fn arrived(&mut self, id: TabId, nav: u64, url: Option<&Url>) {
        let Some(f) = self.frames.get_mut(&id) else { return };
        let url = url.map_or_else(|| f.at.url.clone(), |u| u.to_string());
        let state = f.at.state.clone().filter(|_| f.step_from.is_none() && f.at.url == url);
        let new = FramePlace { url, nav, entry: 0, asked_by: f.asked_by.clone(), state };
        let old = std::mem::replace(&mut f.at, new.clone());
        f.own = vec![new.clone()];
        let change = match f.step_from.take() {
            Some(from) => FrameChange::Step(FrameStep { frame: id, from, to: new }),
            None => FrameChange::Replace { frame: id, old, new },
        };
        let root = f.root;
        self.changed(root, change);
    }

    /// The document of a frame did something to its own entries.
    fn own_history(&mut self, id: TabId, change: oxide_js::HistoryChange) {
        use oxide_js::HistoryChange as C;
        let Some(root) = self.frames.get(&id).map(|f| f.root) else { return };
        // (What says something of an entry that isn't there costs others nothing.)
        if let C::Replace { entry, .. } = &change
            && !self.frames[&id].own.iter().any(|p| p.entry == *entry)
        {
            return;
        }
        // What the frames of a tab keep of it together: their oldest go first, and what is too
        // much then is only in the page itself.
        let (more, instead) = match &change {
            C::Push { state, .. } => (state.as_ref().map_or(0, String::len), None),
            C::Replace { state, entry, .. } => (state.as_ref().map_or(0, String::len), Some(*entry)),
            _ => (0, None),
        };
        let mut all = more;
        if more > 0 {
            if let Some(f) = self.frames.get_mut(&id) {
                f.own.iter_mut().filter(|p| Some(p.entry) == instead).for_each(FramePlace::forget_state);
            }
            let held = |f: &Frame| f.own.iter().map(FramePlace::held).sum::<usize>();
            all += self.frames.values().filter(|f| f.root == root).map(held).sum::<usize>();
        }
        // Its own go before those of others.
        let mut theirs: Vec<&mut Frame> = Vec::new();
        if all > crate::MAX_STATES {
            theirs = self.frames.values_mut().filter(|f| f.root == root).collect();
            theirs.sort_by_key(|f| f.id != id);
        }
        for f in theirs {
            for p in f.own.iter_mut() {
                if all <= crate::MAX_STATES {
                    break;
                }
                all -= p.held();
                p.forget_state();
                if f.at.is(p) {
                    f.at.forget_state();
                }
            }
        }
        let keep = all <= crate::MAX_STATES;
        let Some(f) = self.frames.get_mut(&id) else { return };
        let (nav, asked_by) = (f.nav, f.asked_by.clone());
        let place = |f: &Frame, url: String, entry, state: Option<String>| {
            let state = state.filter(|_| keep);
            let state = crate::HeldState::of(f.page(), &url, state);
            FramePlace { url, nav, entry, asked_by: asked_by.clone(), state }
        };
        let change = match change {
            C::Push { url, entry, state } => {
                let to = place(f, url, entry, state);
                if f.own.len() >= MAX_ENTRIES {
                    f.own.remove(0);
                }
                f.own.push(to.clone());
                let from = std::mem::replace(&mut f.at, to.clone());
                FrameChange::Step(FrameStep { frame: id, from, to })
            }
            C::Replace { url, entry, state } => {
                let new = place(f, url, entry, state);
                let Some(own) = f.own.iter_mut().find(|p| p.is(&new)) else { return };
                let old = std::mem::replace(own, new.clone());
                if f.at.is(&new) {
                    f.at = new.clone();
                }
                FrameChange::Replace { frame: id, old, new }
            }
            C::At(entry) => {
                let Some(at) = f.own.iter().find(|p| p.entry == entry).cloned() else { return };
                f.at = at.clone();
                FrameChange::At { frame: id, at }
            }
            C::Go(by) => FrameChange::Go { frame: id, by },
        };
        self.changed(root, change);
    }

    /// A step in the tab's history takes a frame to `place`: its document goes there itself,
    /// or the one that was there is loaded again.
    pub fn go_to(&mut self, id: TabId, place: FramePlace, loader: &mut Loader, page_of: PageOf) {
        let Some(f) = self.frames.get(&id) else { return };
        if f.nav == place.nav && f.page().is_some() {
            loader.send(id, HostMsg::Traverse(place.entry));
            self.frames.get_mut(&id).expect("checked").at = place;
            return;
        }
        let Some((_, page)) = self.page_at(f.parent, page_of).filter(|(nav, _)| *nav == f.parent_nav) else { return };
        let Ok(url) = Url::parse(&place.url) else { return };
        // What only its element or another page can say is not asked for by its address alone.
        let first = url == f.src.url;
        if !matches!(url.scheme(), "http" | "https" | "data") && !first {
            return;
        }
        self.next_nav += 1;
        let nav = self.next_nav;
        let f = self.frames.get_mut(&id).expect("checked");
        f.begin(nav);
        f.step_from = None;
        f.sandbox = f.next_sandbox;
        f.asked_by = place.asked_by.clone();
        let load = crate::page::FrameLoad {
            around: f.around.clone(),
            depth: f.depth,
            asked_by: place.asked_by.clone(),
            creator: (page.principal.clone(), page.base.clone()),
            sandbox: f.sandbox,
            html: f.src.html.clone().filter(|_| first),
        };
        let state = place.state.clone();
        f.at = place;
        let media = MediaContext { width: 300.0, height: 150.0, ..page.media };
        loader.start_frame(id, nav, url, None, load, (f.parent, f.node), media);
        loader.with_state(id, nav, state);
    }

    /// Brings `parent`'s frames in line with its page: starts loads for new iframes,
    /// navigates ones whose source changed and closes ones that are gone.
    pub fn sync(&mut self, parent: TabId, parent_nav: u64, page: &Page, loader: &mut Loader) {
        let depth = self.depth_of(parent) + 1;
        let doc = &page.document;
        let iframes = doc.descendants_and_shadows(Document::ROOT).filter(|&n| doc.element(n).is_some_and(|e| &*e.name == "iframe"));
        let mut wanted: Vec<(NodeId, Source)> =
            iframes.take(MAX_FRAMES_PER_PAGE).filter_map(|n| Some((n, iframe_source(doc, n, &page.base)?))).collect();
        self.refused.retain(|&(p, nav, _)| p != parent || nav == parent_nav);
        if depth > MAX_DEPTH || self.none {
            for (node, _) in wanted.drain(..) {
                self.refuse(parent, parent_nav, node, loader);
            }
        }
        // Close frames of this parent that are gone, or belong to an older navigation.
        let stale: Vec<TabId> = self
            .frames
            .values()
            .filter(|f| f.parent == parent && (f.parent_nav != parent_nav || !wanted.iter().any(|(n, _)| *n == f.node)))
            .map(|f| f.id)
            .collect();
        for id in stale {
            self.close(id, loader);
        }
        // Its size as far as its styles say, until it is laid out: scripts in it measure.
        let media = |node: NodeId| {
            let style = page.styles.get(node);
            let px = |v: oxide_css::values::LengthPercentageAuto, or: f32| v.lp().filter(|l| l.percent == 0.0).map_or(or, |l| l.px);
            let size = |v: Option<oxide_css::values::LengthPercentageAuto>, or: f32| v.map_or(or, |v| px(v, or));
            MediaContext { width: size(style.map(|s| s.width), 300.0), height: size(style.map(|s| s.height), 150.0), ..page.media }
        };
        let root = self.root_of(parent);
        let outer = self.frames.get(&parent).map(|f| f.sandbox).unwrap_or_default();
        let sandbox_of = |node: NodeId| Sandbox::parse(page.document.element(node).and_then(|e| e.attr("sandbox"))).within(outer);
        let load = |node: NodeId, source: &Source| crate::page::FrameLoad {
            around: page.asker.clone(),
            depth,
            asked_by: page.asker.site.clone(),
            creator: (page.principal.clone(), page.base.clone()),
            sandbox: sandbox_of(node),
            html: source.html.clone(),
        };
        for (node, src) in wanted {
            match self.by_element.get(&(parent, parent_nav, node)).copied() {
                Some(id) => {
                    let f = self.frames.get_mut(&id).expect("indexed frames exist");
                    f.next_sandbox = sandbox_of(node);
                    if f.src != src {
                        f.src = src.clone();
                        self.next_nav += 1;
                        f.begin(self.next_nav);
                        let load = load(node, &src);
                        f.sandbox = load.sandbox;
                        f.step_from = None;
                        f.asked_by = load.asked_by.clone();
                        loader.start_frame(id, f.nav, src.url, None, load, (parent, node), media(node));
                        self.note_started(id, parent);
                    }
                }
                None => {
                    if self.frames.values().filter(|f| f.root == root).count() >= MAX_FRAMES_PER_TAB {
                        self.refuse(parent, parent_nav, node, loader);
                        continue;
                    }
                    self.next_id += 1;
                    self.next_nav += 1;
                    let id = TabId(FRAME_ID_BASE + self.next_id);
                    let nav = self.next_nav;
                    tracing::debug!(frame = id.0, src = %src.url, "frame load");
                    let load = load(node, &src);
                    let (sandbox, asked_by) = (load.sandbox, load.asked_by.clone());
                    let at = FramePlace { url: src.url.to_string(), nav, entry: 0, asked_by: asked_by.clone(), state: None };
                    loader.start_frame(id, nav, src.url.clone(), None, load, (parent, node), media(node));
                    let load = FrameLoad::Loading;
                    self.frames.insert(
                        id,
                        Frame {
                            id,
                            parent,
                            parent_nav,
                            node,
                            root,
                            around: page.asker.clone(),
                            src,
                            sandbox,
                            next_sandbox: sandbox,
                            nav,
                            load,
                            before: None,
                            own: vec![at.clone()],
                            at,
                            step_from: None,
                            asked_by,
                            depth,
                        },
                    );
                    self.by_element.insert((parent, parent_nav, node), id);
                    self.note_started(id, parent);
                }
            }
        }
    }

    fn note_started(&mut self, id: TabId, by: TabId) {
        // Not everyone asks: there is one for each frame at most.
        self.started.retain(|s| s.0 != id);
        self.started.push((id, by));
    }

    /// Leaves an element as it is, and tells its page, whose `load` waits for its frames.
    fn refuse(&mut self, parent: TabId, nav: u64, node: NodeId, loader: &Loader) {
        if !self.refused.contains(&(parent, nav, node)) && loader.send(parent, HostMsg::FrameLoaded { node, remote: false }) {
            self.refused.insert((parent, nav, node));
        }
    }

    /// Closes a frame and its descendants (stopping their loads and renderers).
    pub fn close(&mut self, id: TabId, loader: &mut Loader) {
        let children: Vec<TabId> = self.frames.values().filter(|f| f.parent == id).map(|f| f.id).collect();
        for c in children {
            self.close(c, loader);
        }
        if let Some(f) = self.frames.remove(&id) {
            self.by_element.remove(&(f.parent, f.parent_nav, f.node));
            self.started.retain(|s| s.0 != id);
            loader.cancel(id);
            self.refused.retain(|&(p, ..)| p != id);
        }
    }

    /// Closes every frame whose tab is no longer live.
    pub fn retain_tabs(&mut self, live: impl Fn(TabId) -> bool, loader: &mut Loader) {
        let dead: Vec<TabId> = self.frames.values().filter(|f| !is_frame(f.parent) && !live(f.parent)).map(|f| f.id).collect();
        for id in dead {
            self.close(id, loader);
        }
        self.refused.retain(|&(p, ..)| is_frame(p) || live(p));
    }

    /// Loads `url` in a frame (a link or script in it navigated).
    pub fn navigate(&mut self, id: TabId, url: Url, loader: &mut Loader) {
        self.navigate_within(id, url, None, Sandbox::default(), None, false, loader);
    }

    /// The page of `by` shows `url` in a frame that isn't its own (see [`Self::may_lead`]).
    pub fn navigate_by(&mut self, id: TabId, url: Url, post: Option<PostBody>, (by, page): (TabId, &Page), loader: &mut Loader) {
        self.navigate_within(id, url, post, Sandbox::default(), Some(page), false, loader);
        self.note_started(id, by);
    }

    /// The page at `id`, a frame or a tab.
    fn page_at(&self, id: TabId, page_of: PageOf) -> Option<(u64, Arc<Page>)> {
        match self.frames.get(&id) {
            Some(f) => f.page().map(|p| (f.nav, p.clone())),
            None => page_of(id),
        }
    }

    /// Whether the page of `from` may show something else in `to`, a frame or tab of the same
    /// tree, and if so whether that takes something the user did: what is in it, what is in
    /// pages of its origin, and the tab itself.
    pub fn may_lead(&self, from: TabId, to: TabId, page_of: PageOf) -> Option<bool> {
        if self.within(to, from) {
            return Some(false);
        }
        let top = !is_frame(to);
        let kept = self.frames.get(&from).is_some_and(|f| if top { f.sandbox.no_top } else { f.sandbox.on });
        if self.root_of(from) != self.root_of(to) || kept {
            return None;
        }
        let (_, page) = self.page_at(from, page_of)?;
        let mut at = Some(to);
        while let Some(id) = at {
            if self.page_at(id, page_of).is_some_and(|(_, p)| p.principal.same(&page.principal)) {
                return Some(false);
            }
            at = self.frames.get(&id).map(|f| f.parent);
        }
        top.then_some(true)
    }

    /// Whether a page may open tabs at all.
    pub fn may_open_tabs(&self, id: TabId) -> bool {
        self.frames.get(&id).is_none_or(|f| !f.sandbox.no_popups)
    }

    /// The window the page of `from` means by `name`, with what [`Self::may_lead`] says.
    pub fn named(&self, from: TabId, name: &str, page_of: PageOf) -> Option<(TabId, bool)> {
        let lead = |to: TabId| self.may_lead(from, to, page_of).map(|act| (to, act));
        if name.eq_ignore_ascii_case("_top") {
            return lead(self.root_of(from));
        }
        if name.eq_ignore_ascii_case("_parent") {
            return lead(self.frames.get(&from).map_or(from, |f| f.parent));
        }
        let root = self.root_of(from);
        let is = |f: &&Frame| {
            f.root == root
                && self
                    .page_at(f.parent, page_of)
                    .is_some_and(|(nav, p)| nav == f.parent_nav && p.document.element(f.node).is_some_and(|e| e.attr("name") == Some(name)))
        };
        let mut frames: Vec<&Frame> = self.frames.values().filter(is).collect();
        // Its own come first.
        frames.sort_by_key(|f| (!self.within(f.id, from), f.depth, f.id.0));
        if let Some(found) = frames.iter().find_map(|f| lead(f.id)) {
            return Some(found);
        }
        let (_, page) = self.page_at(from, page_of).filter(|_| self.may_open_tabs(from))?;
        let mine = |o: &&Opened| o.name == name && self.root_of(o.by.0) == root && o.origin.same(&page.principal);
        self.opened.iter().rev().find(mine).map(|o| (o.tab, false))
    }

    /// The page `by` has opened `tab`, and calls it `window` and `name`.
    pub fn link(&mut self, by: (TabId, u64), page: &Page, window: u32, name: &str, tab: TabId, loader: &mut Loader) {
        if self.opened.iter().any(|o| o.tab == tab && o.by == by) {
            return;
        }
        if self.opened.len() >= MAX_OPENED {
            let old = self.opened.remove(0);
            tell_page(loader, old.by, old.window);
            self.orphan(old.tab, loader);
        }
        self.opened.push(Opened { by, origin: page.principal.clone(), window, name: name.into(), tab });
        loader.opened.entry(tab).or_insert_with(|| name.into());
    }

    /// The user takes the tab elsewhere by themselves: what comes there has nothing to do
    /// with the page that opened it, nor with the tabs that its pages have opened.
    pub fn unlink(&mut self, tab: TabId, loader: &mut Loader) {
        let frames = &self.frames;
        let of = |t: TabId| std::iter::successors(Some(t), |t| frames.get(t).map(|f| f.parent)).last() == Some(tab);
        let gone: Vec<Opened> = self.opened.extract_if(.., |o| o.tab == tab || of(o.by.0)).collect();
        for o in gone {
            tell_page(loader, o.by, o.window);
            self.orphan(o.tab, loader);
        }
    }

    /// Whoever opened the tab is gone, unless there is another.
    fn orphan(&self, tab: TabId, loader: &mut Loader) {
        if !self.opened.iter().any(|o| o.tab == tab) {
            loader.opened.remove(&tab);
            loader.send(tab, HostMsg::WindowClosed(0));
        }
    }

    /// Tells pages which of the tabs they opened, or that opened them, are no longer there.
    pub fn retain_windows(&mut self, there: impl Fn(TabId) -> bool, loader: &mut Loader) {
        let frames = &self.frames;
        let gone = |t: TabId| if is_frame(t) { !frames.contains_key(&t) } else { !there(t) };
        let lost: Vec<Opened> = self.opened.extract_if(.., |o| gone(o.tab) || gone(o.by.0)).collect();
        for o in lost {
            tell_page(loader, o.by, o.window);
            self.orphan(o.tab, loader);
        }
        loader.opened.retain(|t, _| there(*t));
    }

    /// The tab or frame a page means by `target`, as far as it is a tab it has to do with:
    /// one it opened, or the one that opened it.
    pub fn window(&self, from: (TabId, u64), target: MessageTarget) -> Option<TabId> {
        match target {
            MessageTarget::Window(w) => self.opened.iter().find(|o| o.by == from && o.window == w).map(|o| o.tab),
            MessageTarget::Opener => self.opened.iter().find(|o| o.tab == from.0).map(|o| o.by.0),
            MessageTarget::Child(node) => self.by_element.get(&(from.0, from.1, node)).copied(),
            MessageTarget::Top => Some(self.root_of(from.0)),
            MessageTarget::Parent => Some(self.frames.get(&from.0).map_or(from.0, |f| f.parent)),
            MessageTarget::Above(n) => Some(self.above(from.0, n).0),
            MessageTarget::Own => Some(from.0),
        }
    }

    /// The window `steps` above a frame, or the tab if there are fewer; and the element that
    /// shows, in its document, what the frame is or is in.
    fn above(&self, frame: TabId, steps: u32) -> (TabId, Option<NodeId>) {
        let (mut at, mut via) = (frame, None);
        for _ in 0..steps {
            let Some(f) = self.frames.get(&at) else { break };
            (at, via) = (f.parent, Some(f.node));
        }
        (at, via)
    }

    /// `sandbox`: what the renderer says the element has, which may be newer than the page
    /// known here. It can only take more away.
    /// `by`: the page that asks, if it isn't the one in the frame. `replace`: it is no step.
    #[allow(clippy::too_many_arguments)]
    fn navigate_within(
        &mut self,
        id: TabId,
        url: Url,
        post: Option<PostBody>,
        sandbox: Sandbox,
        by: Option<&Page>,
        replace: bool,
        loader: &mut Loader,
    ) {
        let Some(f) = self.frames.get_mut(&id) else { return };
        let own = f.page().cloned();
        let Some(page) = by.or(own.as_deref()) else { return };
        // A `srcdoc` document may reload itself. Any other page, which can be of another
        // origin, must not get its content.
        let html = f.src.html.clone().filter(|_| by.is_none() && url.as_str() == "about:srcdoc" && page.url.as_str() == "about:srcdoc");
        if !matches!(url.scheme(), "http" | "https" | "data") && url.as_str() != "about:blank" && html.is_none() {
            return;
        }
        self.next_nav += 1;
        f.begin(self.next_nav);
        // (The empty document a frame starts with is no place to go back to.)
        let empty = f.at.url == "about:blank" && f.at.entry == 0;
        if !replace && !empty && f.step_from.is_none() {
            f.step_from = Some(f.at.clone());
        }
        f.asked_by = page.asker.site.clone();
        // (Loading it again.)
        let state = f.at.state.clone().filter(|_| replace && post.is_none());
        f.sandbox = sandbox.within(f.next_sandbox);
        let media = MediaContext { width: 300.0, height: 150.0, ..page.media };
        let load = crate::page::FrameLoad {
            around: f.around.clone(),
            depth: f.depth,
            // The document in it asks (or another), not the one around it.
            asked_by: page.asker.site.clone(),
            creator: (page.principal.clone(), page.base.clone()),
            sandbox: f.sandbox,
            html,
        };
        loader.start_frame(id, f.nav, url, post, load, (f.parent, f.node), media);
        loader.with_state(id, f.nav, state);
    }

    /// Applies a loader event if it's about a frame. Events for tabs (and frame scroll
    /// requests, which the UI applies) are returned untouched. `parent_msg` collects
    /// messages for parents: a frame finished loading (`load` at its element).
    pub fn apply(&mut self, ev: LoadEvent, loader: &mut Loader) -> Option<LoadEvent> {
        let (tab, nav) = match &ev {
            LoadEvent::Progress { tab, nav, .. }
            | LoadEvent::Done { tab, nav, .. }
            | LoadEvent::ImagesUpdated { tab, nav }
            | LoadEvent::Updated { tab, nav, .. }
            | LoadEvent::Navigate { tab, nav, .. }
            | LoadEvent::History { tab, nav, .. }
            | LoadEvent::OpenTab { tab, nav, .. }
            | LoadEvent::External { tab, nav, .. }
            | LoadEvent::TellWindow { tab, nav, .. }
            | LoadEvent::Download { tab, nav, .. }
            | LoadEvent::SaveData { tab, nav, .. }
            | LoadEvent::Menu { tab, nav, .. }
            | LoadEvent::Crashed { tab, nav, .. }
            | LoadEvent::Unresponsive { tab, nav, .. }
            | LoadEvent::ScrollTo { tab, nav, .. }
            | LoadEvent::Pointer { tab, nav, .. }
            | LoadEvent::Hung { tab, nav, .. }
            | LoadEvent::PostMessage { tab, nav, .. }
            | LoadEvent::Copy { tab, nav, .. }
            | LoadEvent::OpenPicker { tab, nav, .. }
            | LoadEvent::Complain { tab, nav, .. }
            | LoadEvent::Site { tab, nav, .. }
            | LoadEvent::Fullscreen { tab, nav, .. } => (*tab, *nav),
        };
        if !is_frame(tab) {
            return Some(ev);
        }
        let current = self.frames.get(&tab).is_some_and(|f| f.nav == nav);
        if !current {
            return None;
        }
        match ev {
            LoadEvent::Done { result, .. } => {
                let f = self.frames.get_mut(&tab).expect("checked");
                let (parent, node) = (f.parent, f.node);
                let before = f.before.take();
                match result {
                    // It goes on as it was, or stays empty. The page around it hears of
                    // no load, as elsewhere, but its own `load` must not wait.
                    Err(PageError::File(file)) => {
                        f.step_from = None;
                        let first = before.is_none();
                        match before {
                            Some((nav, page)) => (f.nav, f.load) = (nav, FrameLoad::Loaded(page)),
                            None => f.load = FrameLoad::Failed(PageError::File(file)),
                        }
                        if first {
                            loader.send(parent, HostMsg::FrameLoaded { node, remote: true });
                        }
                    }
                    Ok(page) => {
                        f.load = FrameLoad::Loaded(page.clone());
                        loader.send(parent, HostMsg::FrameLoaded { node, remote: !loader.is_attached(tab) });
                        self.arrived(tab, nav, Some(&page.url));
                        self.sync(tab, nav, &page, loader);
                    }
                    Err(e) => {
                        f.load = FrameLoad::Failed(e);
                        loader.send(parent, HostMsg::FrameLoaded { node, remote: true });
                        self.arrived(tab, nav, None);
                    }
                }
                None
            }
            LoadEvent::Updated { page, .. } => {
                let f = self.frames.get_mut(&tab).expect("checked");
                f.load = FrameLoad::Loaded(page.clone());
                self.sync(tab, nav, &page, loader);
                None
            }
            LoadEvent::Navigate { url, post, sandbox, replace, .. } => {
                let base = self.frames.get(&tab).and_then(|f| f.page().map(|p| p.url.clone()));
                if let Some(u) = base.and_then(|b| b.join(&url).ok()).or_else(|| Url::parse(&url).ok()) {
                    let sandbox = sandbox.map_or_else(Sandbox::default, |s| Sandbox::parse(Some(&s)));
                    self.navigate_within(tab, u, post, sandbox, None, replace, loader);
                }
                None
            }
            LoadEvent::Crashed { reason, .. } => {
                if let Some(f) = self.frames.get_mut(&tab) {
                    f.load = FrameLoad::Failed(PageError::Crashed(reason));
                }
                None
            }
            LoadEvent::Hung { .. } => {
                if let Some(f) = self.frames.get_mut(&tab) {
                    f.load = FrameLoad::Failed(PageError::Stopped("This frame stopped responding".into()));
                }
                None
            }
            // The UI scrolls frames like tabs; messages are routed with the tab's.
            // Fullscreen requests from frames are refused by the UI (no frame fullscreen yet).
            e @ (LoadEvent::ScrollTo { .. }
            | LoadEvent::Pointer { .. }
            | LoadEvent::PostMessage { .. }
            | LoadEvent::Copy { .. }
            | LoadEvent::OpenPicker { .. }
            | LoadEvent::Complain { .. }
            | LoadEvent::Site { .. }
            | LoadEvent::OpenTab { .. }
            | LoadEvent::TellWindow { .. }
            | LoadEvent::External { .. }
            | LoadEvent::Download { .. }
            | LoadEvent::SaveData { .. }
            | LoadEvent::Menu { .. }
            | LoadEvent::Fullscreen { .. }) => Some(e),
            LoadEvent::History { change, .. } => {
                self.own_history(tab, change);
                None
            }
            LoadEvent::Progress { .. } | LoadEvent::ImagesUpdated { .. } | LoadEvent::Unresponsive { .. } => None,
        }
    }

    /// Handles a loader event for the UI: frame events update the tree, messages are
    /// delivered, and what's left (tab events, scroll requests of current pages) is
    /// returned. `page_of` gives a tab's navigation and page.
    pub fn dispatch(
        &mut self,
        ev: LoadEvent,
        loader: &mut Loader,
        page_of: &dyn Fn(TabId) -> Option<(u64, Arc<Page>)>,
    ) -> Option<LoadEvent> {
        let ev = self.apply(ev, loader)?;
        match ev {
            LoadEvent::PostMessage { tab, nav, target, data, target_origin } => {
                if let Some((dest, msg)) = self.route_message(tab, nav, target, data, &target_origin, page_of) {
                    loader.send(dest, msg);
                }
                None
            }
            e => Some(e),
        }
    }

    /// Where a `postMessage` from `sender` goes: the receiving tab or frame and the
    /// message for it, carrying the sender's real origin. `None` if the target doesn't
    /// exist, isn't loaded, or doesn't match `target_origin`. `page_of` finds a tab's
    /// page (frames' pages are known here).
    pub fn route_message(
        &self,
        sender: TabId,
        sender_nav: u64,
        target: MessageTarget,
        data: String,
        target_origin: &str,
        page_of: &dyn Fn(TabId) -> Option<(u64, Arc<Page>)>,
    ) -> Option<(TabId, HostMsg)> {
        let page = |id: TabId| self.page_at(id, page_of);
        let (nav, sender_page) = page(sender)?;
        if nav != sender_nav {
            return None;
        }
        // The receiver, and the sender as the receiver sees it.
        let (dest, source) = match target {
            MessageTarget::Parent | MessageTarget::Top | MessageTarget::Above(_) => {
                let steps = match target {
                    MessageTarget::Parent => 1,
                    MessageTarget::Above(n) => n,
                    _ => u32::MAX,
                };
                let (to, via) = self.above(sender, steps);
                (to, via.map_or(MessageSource::Above, MessageSource::Child))
            }
            MessageTarget::Child(node) => (self.by_element.get(&(sender, nav, node)).copied()?, MessageSource::Above),
            MessageTarget::Window(_) => (self.window((sender, nav), target)?, MessageSource::Opener),
            MessageTarget::Opener => {
                let o = self.opened.iter().find(|o| o.tab == sender)?;
                // Another page may be there by now, which knows nothing of this one.
                let known = page(o.by.0).is_some_and(|(nav, _)| nav == o.by.1);
                (o.by.0, MessageSource::Window(if known { o.window } else { 0 }))
            }
            MessageTarget::Own => return None,
        };
        let (_, dest_page) = page(dest)?;
        let origin = sender_page.principal.to_string();
        let allowed = match target_origin {
            "*" => true,
            "/" => sender_page.principal.same(&dest_page.principal),
            o => Url::parse(o).is_ok_and(|u| dest_page.principal.has(&u)),
        };
        allowed.then_some((dest, HostMsg::Message { data, origin, source }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Frames can't fill the browser's memory with what they keep of `history.state`.
    #[test]
    fn states_of_frames_are_bounded() {
        let mut tree = FrameTree::default();
        let url = Url::parse("data:text/html,x").unwrap();
        let page = Arc::new(crate::page::load_blocking(url.clone(), MediaContext::default()).unwrap());
        let at = FramePlace::test("https://f.test/", 5, 0);
        for id in (0..20).map(|n| TabId(FRAME_ID_BASE + n)) {
            let frame = Frame {
                id,
                parent: TabId(1),
                parent_nav: 1,
                node: NodeId(1),
                root: TabId(1),
                around: page.asker.clone(),
                src: Source { url: url.clone(), html: None },
                sandbox: Sandbox::default(),
                next_sandbox: Sandbox::default(),
                nav: 5,
                load: FrameLoad::Loaded(page.clone()),
                before: None,
                own: vec![at.clone()],
                at: at.clone(),
                step_from: None,
                asked_by: String::new(),
                depth: 1,
            };
            tree.frames.insert(id, frame);
        }
        for n in 0..60 {
            for id in 0..20 {
                let state = Some("x".repeat(1 << 20));
                let push = oxide_js::HistoryChange::Push { url: "https://f.test/".into(), entry: n, state };
                tree.own_history(TabId(FRAME_ID_BASE + id), push);
            }
        }
        let held: usize = tree.frames.values().flat_map(|f| &f.own).map(FramePlace::held).sum();
        assert!((1..=crate::MAX_STATES).contains(&held), "{held}");
    }

    #[test]
    fn iframe_sources() {
        let doc = oxide_html::parse(
            r#"<iframe id=a src="b.html"></iframe><iframe id=b></iframe><iframe id=c srcdoc="<p>x"></iframe><iframe id=d src="javascript:void 0"></iframe>"#,
        );
        let base = Url::parse("https://example.test/dir/page.html").unwrap();
        let src = |id: &str| {
            let n = doc.descendants(Document::ROOT).find(|&n| doc.element(n).is_some_and(|e| e.id.as_deref() == Some(id))).unwrap();
            iframe_source(&doc, n, &base).map(|s| (s.url.to_string(), s.html)).unwrap()
        };
        assert_eq!(src("a"), ("https://example.test/dir/b.html".into(), None));
        assert_eq!(src("b"), ("about:blank".into(), None));
        assert_eq!(src("c"), ("about:srcdoc".into(), Some("<p>x".into())));
        assert_eq!(src("d"), ("about:blank".into(), None), "javascript: URLs load nothing");
        assert!(is_frame(TabId(FRAME_ID_BASE + 1)) && !is_frame(TabId(7)));
    }
}
