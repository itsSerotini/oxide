//! A tab without a window: loads a test page, runs its frames, and tells scripts the layout.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use oxide_core::TabId;
use oxide_core::frames::FrameTree;
use oxide_core::loader::{LoadEvent, Loader};
use oxide_core::page::Page;
use oxide_core::script::{HostMsg, PointerAsk, RendererMode};
use oxide_css::media::MediaContext;
use oxide_html::NodeId;
use url::Url;

use crate::expect::Outcome;
use crate::server::Server;

const TAB: TabId = TabId(1);
/// What WPT's own runs use.
const VIEWPORT: (f32, f32) = (800.0, 600.0);
/// The harness ends a test after 10 s, or 60 s if the test asks for more; it can't if the
/// page hangs.
const LIMITS: (Duration, Duration) = (Duration::from_secs(15), Duration::from_secs(70));

pub struct Browser {
    root: PathBuf,
    server: Server,
    layouter: oxide_ui::webview::PageLayouter,
    /// The sizes of `<iframe>`s.
    embeds: HashMap<(TabId, NodeId), (f32, f32)>,
}

/// A tab's or frame's document that has been laid out.
type LaidOut = HashMap<TabId, (*const Page, MediaContext)>;

impl Browser {
    pub fn new(root: PathBuf) -> Self {
        let server = Server::start(root.clone()).expect("a local port");
        Self { root, server, layouter: Default::default(), embeds: HashMap::new() }
    }

    pub fn run(&mut self, path: &str) -> Outcome {
        self.server.next_test();
        let file = path.split('?').next().unwrap_or(path);
        let file = crate::server::script_of(file).map_or(file.to_string(), |(js, _)| js);
        let source = std::fs::read(self.root.join(file)).unwrap_or_default();
        let source = String::from_utf8_lossy(&source);
        let long = source.lines().any(|l| l.contains("timeout") && l.contains("long") && (l.contains("<meta") || l.starts_with("//")));
        let deadline = Instant::now() + if long { LIMITS.1 } else { LIMITS.0 };

        // A loader each: nothing (cookies, storage, cache) is left from the test before.
        let Ok(mut loader) = Loader::new(oxide_net::HttpsMode::Permissive, Arc::new(|| {})) else { return Outcome::lost("CRASH") };
        let Ok(exe) = std::env::current_exe() else { return Outcome::lost("CRASH") };
        loader.set_renderer(RendererMode::Process { exe });
        let Ok(mut url) = Url::parse(&format!("http://127.0.0.1:{}/{path}", self.server.port)) else { return Outcome::lost("CRASH") };
        let media = MediaContext { width: VIEWPORT.0, height: VIEWPORT.1, ..Default::default() };
        let mut nav = 1;
        loader.start(TAB, nav, url.clone(), media);
        let (mut page, mut frames): (Option<Arc<Page>>, _) = (None, FrameTree::default());
        let mut done = LaidOut::new();
        while Instant::now() < deadline {
            if let Ok(report) = self.server.reports.try_recv() {
                return Outcome::from_report(&report);
            }
            let mut quiet = true;
            for ev in loader.drain() {
                quiet = false;
                // A picture's size counts in the layout (of that page, not of the one before).
                if let LoadEvent::ImagesUpdated { tab, nav: n } = &ev
                    && if *tab == TAB { *n == nav } else { frames.all().any(|f| f.id == *tab && f.nav == *n) }
                {
                    done.remove(tab);
                }
                let current = page.clone().map(|p| (nav, p));
                let page_of = move |t: TabId| current.clone().filter(|_| t == TAB);
                let Some(ev) = frames.dispatch(ev, &mut loader, &page_of) else { continue };
                match ev {
                    // (At once: how long a smooth scroll takes is the browser's to choose.)
                    LoadEvent::ScrollTo { tab, x, y, smooth: true, .. } => {
                        loader.send(tab, HostMsg::Scroll(x, y));
                    }
                    LoadEvent::Pointer { tab, ask: PointerAsk::ScrollElement { node, x, y, smooth: true, .. }, .. } => {
                        loader.send(tab, HostMsg::ElementScroll(node, x, y));
                    }
                    LoadEvent::Done { nav: n, result: Ok(p), .. } | LoadEvent::Updated { nav: n, page: p, .. } if n == nav => {
                        frames.sync(TAB, nav, &p, &mut loader);
                        url = p.url.clone();
                        page = Some(p);
                    }
                    LoadEvent::Done { nav: n, result: Err(_), .. } if n == nav => return Outcome::lost("CRASH"),
                    LoadEvent::Crashed { tab: TAB, .. } | LoadEvent::Hung { tab: TAB, .. } => return Outcome::lost("CRASH"),
                    LoadEvent::Navigate { nav: n, url: to, post, .. } if n == nav => {
                        let Ok(to) = url.join(&to) else { continue };
                        nav += 1;
                        let by = page.take().map(|p| p.site());
                        frames.retain_tabs(|_| false, &mut loader);
                        loader.start_with(TAB, nav, to, post, by, media);
                    }
                    _ => {}
                }
            }
            if let Some(p) = &page {
                self.lay_out(&loader, TAB, p, media, &mut done);
                for f in frames.all() {
                    if let Some(p) = f.page() {
                        let (width, height) = self.embeds.get(&(f.parent, f.node)).copied().unwrap_or((300.0, 150.0));
                        self.lay_out(&loader, f.id, p, MediaContext { width, height, ..media }, &mut done);
                    }
                }
            }
            if quiet {
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        Outcome::lost("TIMEOUT")
    }

    /// Lays a new snapshot out and tells the page, as the window does.
    fn lay_out(&mut self, loader: &Loader, tab: TabId, page: &Arc<Page>, media: MediaContext, done: &mut LaidOut) {
        let now = (Arc::as_ptr(page), media);
        if done.insert(tab, now) == Some(now) {
            return;
        }
        if (page.media.width, page.media.height) != (media.width, media.height) {
            loader.set_viewport(tab, media);
        }
        let (list, _) = self.layouter.lay_out(tab, page, media.width, media.height, oxide_css::animate::clock());
        self.embeds.retain(|(t, _), _| *t != tab);
        for item in &list.items {
            if let oxide_layout::PaintItem::Image { rect, node, .. } = item
                && page.document.element(*node).is_some_and(|e| &*e.name == "iframe")
            {
                self.embeds.insert((tab, *node), (rect.w.round(), rect.h.round()));
            }
        }
        loader.send(
            tab,
            HostMsg::Layout {
                revision: list.revision,
                pictures: list.pictures,
                geometry: list.geometry.clone(),
                width: list.width,
                height: list.height,
            },
        );
    }
}
