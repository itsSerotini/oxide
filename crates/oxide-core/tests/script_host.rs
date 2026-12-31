//! End-to-end: load `data:` pages through the real loader and script thread.

use std::sync::Arc;
use std::time::{Duration, Instant};

use oxide_core::TabId;
use oxide_core::loader::{LoadEvent, Loader};
use oxide_core::origin::Principal;
use oxide_core::page::Page;
use oxide_core::script::HostMsg;
use oxide_css::media::MediaContext;
use oxide_html::{Document, NodeId};
use oxide_net::HttpsMode;
use url::Url;

fn data_url(html: &str) -> Url {
    let enc: String = html.bytes().map(|b| if b.is_ascii_alphanumeric() { (b as char).to_string() } else { format!("%{b:02X}") }).collect();
    Url::parse(&format!("data:text/html,{enc}")).unwrap()
}

thread_local! {
    /// Events drained but not yet matched: a later `wait` may want them.
    static UNSEEN: std::cell::RefCell<std::collections::VecDeque<LoadEvent>> = Default::default();
}

/// Waits for an event matching `pick`. Events drained along the way that don't match
/// are kept for later calls, so two updates arriving together are both seen.
fn wait<T>(loader: &mut Loader, mut pick: impl FnMut(&LoadEvent) -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        let found = UNSEEN.with(|q| {
            let mut q = q.borrow_mut();
            q.extend(loader.drain());
            let i = q.iter().position(|e| pick(e).is_some())?;
            let e = q.remove(i)?;
            pick(&e)
        });
        if let Some(v) = found {
            return v;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("timed out waiting for loader event");
}

fn load(html: &str) -> (Loader, TabId, Arc<Page>) {
    let mut loader = Loader::new(HttpsMode::HttpsOnly, Arc::new(|| {})).unwrap();
    let tab = TabId(1);
    loader.start(tab, 1, data_url(html), MediaContext::default());
    let page = wait(&mut loader, |e| match e {
        LoadEvent::Done { result: Ok(p), .. } => Some(p.clone()),
        LoadEvent::Done { result: Err(e), .. } => panic!("load failed: {e}"),
        _ => None,
    });
    (loader, tab, page)
}

fn updated(loader: &mut Loader) -> Arc<Page> {
    wait(loader, |e| match e {
        LoadEvent::Updated { page, .. } => Some(page.clone()),
        _ => None,
    })
}

fn by_id(doc: &Document, id: &str) -> NodeId {
    doc.descendants(Document::ROOT).find(|&n| doc.element(n).is_some_and(|e| e.id.as_deref() == Some(id))).unwrap()
}

#[test]
fn scripts_mutate_the_dom_and_snapshots_are_restyled() {
    let (mut loader, _tab, page) = load(
        "<title>before</title><style>.on { color: rgb(255, 0, 0) }</style>
         <p id=p>hello</p>
         <script>
           document.title = 'after';
           const p = document.getElementById('p');
           p.textContent = 'changed';
           p.className = 'on';
         </script>",
    );
    assert_eq!(page.title.as_deref(), Some("before"), "the first paint doesn't wait for scripts");
    let snap = updated(&mut loader);
    assert_eq!(snap.title.as_deref(), Some("after"));
    let p = by_id(&snap.document, "p");
    assert_eq!(snap.document.text_content(p), "changed");
    assert_eq!(snap.styles.get(p).unwrap().color, oxide_css::values::Rgba::rgb(0xff0000));
    assert!(Arc::ptr_eq(&snap.images, &page.images), "snapshots share the image store");
}

#[test]
fn clicks_run_handlers_then_follow_links() {
    let (mut loader, tab, page) = load(
        "<a id=a href='https://example.test/next'>go</a>
         <script>
           document.getElementById('a').addEventListener('click', () => { document.title = 'clicked'; });
         </script>",
    );
    let a = by_id(&page.document, "a");
    assert!(loader.send(tab, HostMsg::Click(a)));
    let url = wait(&mut loader, |e| match e {
        LoadEvent::Navigate { url, .. } => Some(url.clone()),
        _ => None,
    });
    assert_eq!(url, "https://example.test/next");
}

#[test]
fn timers_keep_running_after_load() {
    let (mut loader, _tab, _page) = load(
        "<p id=t>0</p><script>
           let n = 0;
           const iv = setInterval(() => { document.getElementById('t').textContent = String(++n); if (n === 3) clearInterval(iv); }, 5);
         </script>",
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut last = String::new();
    while last != "3" && Instant::now() < deadline {
        let snap = updated(&mut loader);
        last = snap.document.text_content(by_id(&snap.document, "t"));
    }
    assert_eq!(last, "3");
}

/// A page that is ready just as the user goes on has no place in the tab any more: what is
/// typed or said to the next one mustn't reach it.
#[test]
fn a_page_that_comes_too_late_gets_no_tab() {
    let mut loader = Loader::new(HttpsMode::HttpsOnly, Arc::new(|| {})).unwrap();
    let tab = TabId(1);
    loader.start(tab, 1, data_url("<p>first</p>"), MediaContext::default());
    // (It is done, and nobody has looked yet.)
    std::thread::sleep(Duration::from_millis(500));
    loader.start(tab, 2, data_url("<p>second</p>"), MediaContext::default());
    loader.drain();
    assert_ne!(loader.host(tab).map(|h| h.nav()), Some(1));
}

#[test]
fn pages_without_scripts_still_get_a_page_thread() {
    let (loader, tab, _page) = load("<p>static</p>");
    // Interaction (hover, focus, typing, form submission) runs there too.
    assert!(loader.has_host(tab));
}

#[test]
fn hover_restyles_without_cloning_the_dom_and_typing_updates_values() {
    use oxide_core::script::{KeyInput, Modifiers};
    let (mut loader, tab, page) = load(
        "<style>a:hover { color: rgb(255, 0, 0) } p:hover { color: rgb(0, 0, 255) }</style>
         <a id=a href='https://example.test/x'>link</a><p id=p>text</p>
         <form action='https://example.test/search'><input id=q name=q></form>",
    );
    let doc = &page.document;
    let (a, q) = (by_id(doc, "a"), by_id(doc, "q"));
    assert!(loader.send(tab, HostMsg::PointerMove(Some(a))));
    let snap = updated(&mut loader);
    assert_eq!(snap.styles.get(a).unwrap().color, oxide_css::values::Rgba::rgb(0xff0000));
    assert!(Arc::ptr_eq(&snap.document, &page.document), "hover reuses the document");

    // Click into the field and type; Enter submits the GET form.
    loader.send(tab, HostMsg::PointerDown(Some(q), 0));
    loader.send(tab, HostMsg::PointerUp(Some(q), 0));
    loader.send(tab, HostMsg::Click(q));
    for c in ["h", "i"] {
        let key = KeyInput { key: c.into(), text: Some(c.into()), ..Default::default() };
        loader.send(tab, HostMsg::Key { down: true, key });
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut value = String::new();
    while value != "hi" && Instant::now() < deadline {
        let snap = updated(&mut loader);
        value = snap.form.values.get(&q).cloned().unwrap_or_default();
        assert_eq!(snap.form.focus, Some(q));
    }
    assert_eq!(value, "hi");
    let enter = KeyInput { key: "Enter".into(), mods: Modifiers::default(), ..Default::default() };
    loader.send(tab, HostMsg::Key { down: true, key: enter });
    let url = wait(&mut loader, |e| match e {
        LoadEvent::Navigate { url, .. } => Some(url.clone()),
        _ => None,
    });
    assert_eq!(url, "https://example.test/search?q=hi");
}

/// Polls the tab's DevTools log until `done` holds.
fn wait_log(loader: &mut Loader, tab: TabId, mut done: impl FnMut(&oxide_core::devtools::TabLog) -> bool) {
    let log = loader.devtools_log(tab).expect("every loading tab has a log");
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        UNSEEN.with(|q| q.borrow_mut().extend(loader.drain()));
        if done(&log.lock()) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("timed out; console: {:?}", log.lock().console);
}

#[test]
fn devtools_log_collects_console_output_eval_results_and_requests() {
    use oxide_core::devtools::ConsoleSource;
    use oxide_js::LogLevel;
    // The image is on a reserved name that never resolves: its request is logged as failed.
    let (mut loader, tab, _page) = load(
        "<p id=p>hi</p><img src='https://devtools-test.invalid/x.png'><script>console.log('hello', 1 + 1); console.error('bad')</script>",
    );
    wait_log(&mut loader, tab, |l| l.console.len() >= 2 && !l.network.is_empty());
    {
        let log = loader.devtools_log(tab).unwrap();
        let log = log.lock();
        assert_eq!(log.console[0].text, "hello 2");
        assert_eq!((log.console[1].level, log.console[1].source), (LogLevel::Error, ConsoleSource::Page));
        let img = &log.network[0];
        assert!(img.url.contains("devtools-test.invalid"), "{img:?}");
        assert_eq!((img.status, img.error.is_some()), (None, true), "{img:?}");
    }
    // The console evaluates in the page.
    assert!(loader.eval(tab, "document.getElementById('p').textContent = 'changed'; 6 * 7"));
    wait_log(&mut loader, tab, |l| l.console.iter().any(|e| e.source == ConsoleSource::Result));
    let log = loader.devtools_log(tab).unwrap();
    let entries: Vec<_> = log.lock().console.iter().map(|e| (e.source, e.text.clone())).collect();
    assert!(entries.contains(&(ConsoleSource::Input, "document.getElementById('p').textContent = 'changed'; 6 * 7".into())));
    assert!(entries.contains(&(ConsoleSource::Result, "42".into())), "{entries:?}");
    assert!(loader.eval(tab, "document.getElementById('p').textContent"));
    wait_log(&mut loader, tab, |l| l.console.back().is_some_and(|e| e.source == ConsoleSource::Result && e.text == "\"changed\""));
    // Errors come back as errors.
    assert!(loader.eval(tab, "nope()"));
    wait_log(&mut loader, tab, |l| l.console.iter().any(|e| e.source == ConsoleSource::Result && e.level == LogLevel::Error));
    // A new navigation starts a fresh log.
    loader.start(tab, 2, data_url("<p>two</p>"), MediaContext::default());
    assert!(loader.devtools_log(tab).unwrap().lock().console.is_empty());
}

#[test]
fn media_queries_and_viewport_units_follow_the_viewport() {
    use oxide_css::values::Rgba;
    let (mut loader, tab, page) = load(
        "<style>@media (max-width: 500px) { #a { color: rgb(255, 0, 0) } } #w { width: 50vw }</style>
         <style media='(max-width: 500px)'>#b { color: rgb(0, 0, 255) }</style>
         <p id=a>a</p><p id=b>b</p><div id=w>w</div>",
    );
    let (a, b, w) = (by_id(&page.document, "a"), by_id(&page.document, "b"), by_id(&page.document, "w"));
    let wide = page.media;
    assert!(wide.width > 500.0);
    assert_eq!(page.styles.get(a).unwrap().color, Rgba::rgb(0x000000));
    assert_eq!(page.styles.get(b).unwrap().color, Rgba::rgb(0x000000), "the media=… sheet is kept but doesn't apply");

    loader.set_viewport(tab, MediaContext { width: 400.0, height: 300.0, ..wide });
    let narrow = updated(&mut loader);
    assert_eq!(narrow.media.width, 400.0);
    assert_eq!(narrow.styles.get(a).unwrap().color, Rgba::rgb(0xff0000), "@media now matches");
    assert_eq!(narrow.styles.get(b).unwrap().color, Rgba::rgb(0x0000ff), "and so does the sheet's media");
    assert_eq!(narrow.styles.get(w).unwrap().width.to_string(), "200px", "vw follows the width");
    assert!(Arc::ptr_eq(&narrow.document, &page.document), "a resize doesn't touch the DOM");

    // Back to wide: everything reverts.
    loader.set_viewport(tab, wide);
    let back = updated(&mut loader);
    assert_eq!(back.styles.get(a).unwrap().color, Rgba::rgb(0x000000));
    assert_eq!(back.styles.get(w).unwrap().width.to_string(), format!("{}px", wide.width / 2.0));
}

#[test]
fn components_follow_the_viewport() {
    use oxide_css::values::Rgba;
    let shadow = |style: &str, inside: &str| {
        format!("<div id=h><template shadowrootmode=open><style>{style}</style>{inside}</template></div><p>x</p>")
    };
    let inner = |page: &Page| {
        let host = by_id(&page.document, "h");
        let root = page.document.shadow_root(host).expect("a shadow root");
        page.document.descendants(root).find(|&n| page.document.element(n).is_some_and(|e| &*e.name == "b")).unwrap()
    };
    let narrow = |html: &str| {
        let (mut loader, tab, page) = load(html);
        assert!(page.media.width > 500.0);
        loader.set_viewport(tab, MediaContext { width: 400.0, height: 300.0, ..page.media });
        updated(&mut loader)
    };
    let page = narrow(&shadow("@media (max-width: 500px) { b { color: rgb(255, 0, 0) } }", "<b>b</b>"));
    assert_eq!(page.styles.get(inner(&page)).unwrap().color, Rgba::rgb(0xff0000), "a component's media query");
    let page = narrow(&shadow("b { display: block; width: 50vw }", "<b>b</b>"));
    assert_eq!(page.styles.get(inner(&page)).unwrap().width.to_string(), "200px", "a component's viewport units");
    let page = narrow(&shadow("", "<b style='display: block; width: 50vw'>b</b>"));
    assert_eq!(page.styles.get(inner(&page)).unwrap().width.to_string(), "200px", "also in a style attribute");
}

#[test]
fn a_page_hears_of_its_new_size_before_its_layout() {
    let (mut loader, tab, page) = load(
        "<script>const log = []; for (const e of ['resize', 'scroll']) addEventListener(e, () => { log.push(e); document.title = log });
         matchMedia('(max-width: 500px)').onchange = () => log.push('media')</script>",
    );
    for (width, y, events) in [(400.0, 10.0, "resize,media,scroll"), (600.0, 20.0, "resize,media,scroll,resize,media,scroll")] {
        loader.set_viewport(tab, MediaContext { width, ..page.media });
        // `resize` waits for the layout. Did that come first, it would come much later.
        let geometry = Arc::new(oxide_layout::Geometry::default());
        loader.send(tab, HostMsg::Layout { revision: page.document.revision, pictures: u64::MAX, geometry, width, height: 1000.0 });
        loader.send(tab, HostMsg::Scroll(0.0, y));
        let title = wait(&mut loader, |e| match e {
            LoadEvent::Updated { page, .. } => page.title.clone().filter(|t| t.split(',').count() >= events.split(',').count()),
            _ => None,
        });
        assert_eq!(title, events);
    }
}

#[test]
fn resizing_a_page_that_doesnt_depend_on_the_viewport_restyles_nothing() {
    let (mut loader, tab, page) = load("<style>p { color: red; width: 50% }</style><p>x</p>");
    loader.set_viewport(tab, MediaContext { width: 333.0, height: 222.0, ..page.media });
    std::thread::sleep(Duration::from_millis(400));
    let updates = loader.drain().into_iter().filter(|e| matches!(e, LoadEvent::Updated { .. })).count();
    assert_eq!(updates, 0, "no media query or viewport unit changed");
}

#[test]
fn pages_see_layout_geometry_and_can_scroll_the_window() {
    let (mut loader, tab, page) =
        load("<div id=box>box</div><script>addEventListener('scroll', () => document.title = 'scrolled ' + scrollY)</script>");
    let b = by_id(&page.document, "box");
    let rect = oxide_layout::Rect::new(8.0, 900.0, 120.0, 40.0);
    let hit = oxide_layout::geometry::Region { rect, node: b, space: None, kind: oxide_layout::geometry::RegionKind::Box };
    let geometry = Arc::new(oxide_layout::Geometry { hits: vec![hit], ..Default::default() });
    loader.send(tab, HostMsg::Layout { revision: u64::MAX, pictures: u64::MAX, geometry, width: 1024.0, height: 2000.0 });
    loader.send(tab, HostMsg::Scroll(0.0, 100.0));
    wait(&mut loader, |e| match e {
        LoadEvent::Updated { page, .. } if page.title.as_deref() == Some("scrolled 100") => Some(()),
        _ => None,
    });
    // The page reads real geometry and asks the browser to scroll.
    loader.eval(
        tab,
        "const r = document.getElementById('box').getBoundingClientRect(); document.title = r.top + ',' + r.width; scrollTo(0, 850)",
    );
    let (y, nav) = wait(&mut loader, |e| match e {
        LoadEvent::ScrollTo { y, nav, .. } => Some((*y, *nav)),
        _ => None,
    });
    assert_eq!((y, nav), (850.0, 1));
    wait(&mut loader, |e| match e {
        LoadEvent::Updated { page, .. } if page.title.as_deref() == Some("800,120") => Some(()),
        _ => None,
    });
}

#[test]
fn elements_scroll_and_the_wheel_waits_for_the_page() {
    use oxide_core::script::PointerAsk;
    let (mut loader, tab, page) = load(
        "<div id=box></div><script>
           const box = document.getElementById('box');
           box.addEventListener('scroll', () => document.title = 'at ' + box.scrollTop);
           box.addEventListener('wheel', (e) => { if (e.deltaY > 0) e.preventDefault(); });
         </script>",
    );
    let b = by_id(&page.document, "box");
    let ask = |loader: &mut Loader, want: &dyn Fn(&PointerAsk) -> bool| {
        wait(loader, |e| match e {
            LoadEvent::Pointer { ask, nav: 1, .. } if want(ask) => Some(ask.clone()),
            _ => None,
        })
    };
    assert_eq!(ask(&mut loader, &|a| matches!(a, PointerAsk::WheelListeners(_))), PointerAsk::WheelListeners(vec![b]));
    let rect = oxide_layout::Rect::new(0.0, 0.0, 100.0, 50.0);
    let space = oxide_layout::geometry::Space {
        round: [0.0; 4],
        node: Some(b),
        kind: oxide_layout::geometry::SpaceKind::Scroll { user: (true, true) },
        clip: rect,
        max: (0.0, 200.0),
        scale: (1.0, 1.0),
        parent: None,
    };
    let hit = oxide_layout::geometry::Region { rect, node: b, space: None, kind: oxide_layout::geometry::RegionKind::Box };
    let geometry = Arc::new(oxide_layout::Geometry { hits: vec![hit], spaces: vec![space], ..Default::default() });
    loader.send(tab, HostMsg::Layout { revision: u64::MAX, pictures: u64::MAX, geometry, width: 1024.0, height: 700.0 });
    // The user scrolls, then a script does. Elements the page doesn't have are ignored.
    loader.send(tab, HostMsg::ElementScroll(oxide_html::NodeId(999_999), 0.0, 5.0));
    loader.send(tab, HostMsg::ElementScroll(b, 0.0, 30.0));
    wait(&mut loader, |e| match e {
        LoadEvent::Updated { page, .. } if page.title.as_deref() == Some("at 30") => Some(()),
        _ => None,
    });
    loader.eval(tab, "box.scrollTop = 120");
    let asked = ask(&mut loader, &|a| matches!(a, PointerAsk::ScrollElement { .. }));
    assert!(matches!(asked, PointerAsk::ScrollElement { node, y: 120.0, .. } if node == b), "{asked:?}");
    for (id, dy) in [(1, 48.0), (2, -48.0)] {
        loader.send(tab, HostMsg::Wheel { node: Some(b), delta: (0.0, dy), mods: Default::default(), id: Some(id) });
        let answer = ask(&mut loader, &|a| matches!(a, PointerAsk::WheelDone { .. }));
        assert_eq!(answer, PointerAsk::WheelDone { id, scroll: dy < 0.0 });
    }
}

#[test]
fn module_scripts_run_before_dom_content_loaded() {
    let (mut loader, _tab, _page) = load(
        "<title>t</title>
         <script>window.log = []; document.addEventListener('DOMContentLoaded', () => { log.push('dcl'); document.title = log.join(); });</script>
         <script type=module>
           import { v } from 'data:text/javascript,export const v = 7';
           log.push('inline' + v);
         </script>
         <script type=module src=\"data:text/javascript,log.push('external')\"></script>
         <script nomodule>log.push('nomodule')</script>
         <script>log.push('classic')</script>",
    );
    let snap = wait(&mut loader, |e| match e {
        LoadEvent::Updated { page, .. } if page.title.as_deref() != Some("t") => Some(page.clone()),
        _ => None,
    });
    assert_eq!(snap.title.as_deref(), Some("classic,inline7,external,dcl"));
}

#[test]
fn dynamic_import_loads_through_the_broker() {
    let (mut loader, _tab, _page) = load(
        "<title>t</title>
         <script>import('data:text/javascript,export default 9').then(m => { document.title = 'got' + m.default; });</script>",
    );
    let snap = wait(&mut loader, |e| match e {
        LoadEvent::Updated { page, .. } if page.title.as_deref() != Some("t") => Some(page.clone()),
        _ => None,
    });
    assert_eq!(snap.title.as_deref(), Some("got9"));
}

/// Runs a tab with its frames the way the UI does: frame events go through the tree,
/// a tab page that arrives or changes syncs its frames. Returns once `done` accepts
/// the tab's page, or panics after 10 s.
fn run_frames(
    loader: &mut Loader,
    frames: &mut oxide_core::frames::FrameTree,
    tab: TabId,
    page: Arc<Page>,
    mut done: impl FnMut(&Page, &oxide_core::frames::FrameTree) -> bool,
) -> Arc<Page> {
    let mut current = page;
    frames.sync(tab, 1, &current, loader);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if done(&current, frames) {
            return current;
        }
        assert!(Instant::now() < deadline, "timed out; frames: {:?}", frames.all().map(|f| (&f.load, f.node)).collect::<Vec<_>>());
        for ev in loader.drain() {
            let tab_page = current.clone();
            let page_of = move |t: TabId| (t == tab).then(|| (1, tab_page.clone()));
            if let Some(LoadEvent::Updated { tab: t, page, .. }) = frames.dispatch(ev, loader, &page_of)
                && t == tab
            {
                current = page;
                frames.sync(tab, 1, &current, loader);
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn iframes_load_in_their_own_context_and_talk_through_post_message() {
    let (mut loader, tab, page) = load(
        r#"<title>t</title>
         <script>
           window.got = [];
           addEventListener('message', (e) => {
             got.push(e.data + '@' + e.origin + (e.source === document.getElementById('f').contentWindow ? ':child' : ':?'));
             if (e.data === 'hello') e.source.postMessage('ping', '*');
             document.title = got.join(' ');
           });
         </script>
         <iframe id=f srcdoc="<script>
             parent.postMessage('hello', '*');
             parent.postMessage('secret', 'https://example.com');
             addEventListener('message', (e) => { if (e.source === parent) parent.postMessage(e.data + 'pong', '*'); });
           </script>"></iframe>"#,
    );
    let mut frames = oxide_core::frames::FrameTree::default();
    let done = run_frames(&mut loader, &mut frames, tab, page, |p, _| p.title.as_deref() == Some("hello@null:child pingpong@null:child"));
    let f = by_id(&done.document, "f");
    let frame = frames.frame_at(tab, 1, f).expect("the iframe has a frame");
    assert!(oxide_core::frames::is_frame(frame.id));
    assert!(frame.page().is_some_and(|p| p.url.as_str() == "about:srcdoc"));
    assert!(loader.is_attached(frame.id), "an inline document is its page's");
}

/// Serves `pages` (path, HTML) over plain HTTP and returns the server's origin.
fn serve(pages: Vec<(&'static str, String)>) -> String {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut c in listener.incoming().flatten() {
            let mut head = Vec::new();
            let mut buf = [0; 1024];
            while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                match c.read(&mut buf) {
                    Ok(n) if n > 0 => head.extend_from_slice(&buf[..n]),
                    _ => break,
                }
            }
            let head = String::from_utf8_lossy(&head);
            let path = head.split(' ').nth(1).unwrap_or_default();
            let (status, body) = pages.iter().find(|(p, _)| *p == path).map_or(("404 Not Found", ""), |(_, b)| ("200 OK", b));
            let _ = write!(
                c,
                "HTTP/1.1 {status}\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    origin
}

/// A server whose pages `answer` makes from its port, the path and the `Cookie` header: the
/// reply's own headers, and the body. Returns the port.
fn serve_with(answer: impl Fn(u16, &str, &str) -> (String, String) + Send + Sync + 'static) -> u16 {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let answer = Arc::new(answer);
    std::thread::spawn(move || {
        for mut c in listener.incoming().flatten() {
            let answer = answer.clone();
            std::thread::spawn(move || {
                let (mut head, mut buf) = (Vec::new(), [0; 1024]);
                while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                    match c.read(&mut buf) {
                        Ok(n) if n > 0 => head.extend_from_slice(&buf[..n]),
                        _ => return,
                    }
                }
                let head = String::from_utf8_lossy(&head).into_owned();
                let cookie = head.lines().find_map(|l| l.strip_prefix("cookie: ")).unwrap_or_default();
                let (headers, body) = answer(port, head.split(' ').nth(1).unwrap_or_default(), cookie);
                let len = body.len();
                let status = if headers.starts_with("Location: ") { "302 Found" } else { "200 OK" };
                let _ = write!(
                    c,
                    "HTTP/1.1 {status}\r\nContent-Type: text/html\r\nContent-Length: {len}\r\nConnection: close\r\n{headers}\r\n{body}"
                );
            });
        }
    });
    port
}

/// What another site's frame asks of the site around it comes without that site's cookies,
/// however it asks, and so do other sites' forms.
#[test]
fn only_a_site_itself_sends_its_same_site_cookies() {
    type Log = Arc<std::sync::Mutex<std::collections::BTreeMap<String, String>>>;
    let log = Log::default();
    let seen = log.clone();
    let port = serve_with(move |port, path, cookie| {
        seen.lock().unwrap().insert(path.into(), cookie.into());
        // Two sites on one server: 127.0.0.1 has the cookies, localhost the advertisement.
        let site = |s: &str| s.replace("BANK", &format!("http://127.0.0.1:{port}")).replace("ADS", &format!("http://localhost:{port}"));
        let body = match path {
            "/" => site("<img src=/own-img><iframe src=/own-frame></iframe><iframe src=ADS/ad></iframe><iframe src=ADS/ad-goes></iframe>"),
            "/own-frame" => "<img src=/own-frame-img><script>fetch('/own-frame-fetch')</script>".into(),
            "/ad" => site(
                "<img src=BANK/ad-img><iframe src=BANK/ad-frame></iframe>
                 <script>fetch('BANK/ad-fetch', { mode: 'no-cors', credentials: 'include' })</script>",
            ),
            "/ad-frame" => "<img src=/ad-frame-img><script>fetch('/ad-frame-fetch?' + document.cookie)</script>".into(),
            // Once it is the bank's, it is a frame like any other of it.
            "/ad-goes" => site("<script>location = 'BANK/gone-to'</script>"),
            "/gone-to" => "<img src=/gone-to-img>".into(),
            _ => String::new(),
        };
        let set = "Set-Cookie: strict=1; SameSite=Strict; Path=/\r\nSet-Cookie: lax=1; SameSite=Lax; Path=/\r\n";
        (if path == "/" { set.into() } else { String::new() }, body)
    });
    let bank = Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap();
    let mut loader = Loader::new(HttpsMode::Permissive, Arc::new(|| {})).unwrap();
    loader.start(TabId(1), 1, bank.clone(), MediaContext::default());
    let page = wait(&mut loader, |e| match e {
        LoadEvent::Done { result, .. } => Some(result.clone().expect("the page loads")),
        _ => None,
    });
    let own = ["/own-img", "/own-frame", "/own-frame-img", "/own-frame-fetch", "/gone-to-img"];
    let others = ["/ad-img", "/ad-frame", "/ad-frame-img", "/ad-frame-fetch?", "/ad-fetch", "/gone-to"];
    let mut frames = oxide_core::frames::FrameTree::default();
    run_frames(&mut loader, &mut frames, TabId(1), page, |_, _| {
        let log = log.lock().unwrap();
        own.iter().chain(&others).all(|p| log.contains_key(*p))
    });
    let sent = |path: &str| log.lock().unwrap().get(path).cloned().unwrap_or_else(|| "never asked".into());
    for p in own {
        assert_eq!(sent(p), "strict=1; lax=1", "{p}");
    }
    for p in others {
        assert_eq!(sent(p), "", "{p}");
    }

    // The same for whole pages.
    let form = || Some(oxide_core::PostBody { content_type: "text/plain".into(), body: b"to=me".to_vec().into() });
    let ads = || Some("localhost".to_string());
    for (path, post, by, cookies) in [
        ("/typed", None, None, "strict=1; lax=1"),
        ("/own-form", form(), Some("127.0.0.1".to_string()), "strict=1; lax=1"),
        ("/ad-link", None, ads(), "lax=1"),
        ("/ad-form", form(), ads(), ""),
    ] {
        loader.start_with(TabId(2), 1, bank.join(path).unwrap(), post, by, MediaContext::default());
        wait(&mut loader, |e| matches!(e, LoadEvent::Done { tab: TabId(2), .. }).then_some(()));
        assert_eq!(sent(path), cookies, "{path}");
    }
}

/// A page's `load` comes after that of its frames, whichever way they end up.
#[test]
fn load_waits_for_the_frames() {
    let log =
        "<script>const log = []; const saw = (m) => { log.push(m); document.title = log.join(' ') }; onload = () => saw('page');</script>";
    let port = serve_with(move |port, path, _| {
        if path == "/slow" || path == "/far" {
            std::thread::sleep(Duration::from_millis(700));
        }
        let body = match path {
            "/" => format!(
                r#"{log}<iframe onload="saw(contentDocument.title)" src=/slow></iframe>
                 <iframe onload="saw('far')" src=http://localhost:{port}/far></iframe>
                 <iframe onload="saw('gone')" src=http://127.0.0.1:1/></iframe><iframe></iframe>
                 <iframe loading=lazy src=/never></iframe>"#
            ),
            "/slow" => "<title>slow</title>".into(),
            _ => String::new(),
        };
        (String::new(), body)
    });
    let mut loader = Loader::new(HttpsMode::Permissive, Arc::new(|| {})).unwrap();
    loader.start(TabId(1), 1, Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap(), MediaContext::default());
    let page = wait(&mut loader, |e| match e {
        LoadEvent::Done { result, .. } => Some(result.clone().expect("the page loads")),
        _ => None,
    });
    let mut frames = oxide_core::frames::FrameTree::default();
    let page = run_frames(&mut loader, &mut frames, TabId(1), page, |p, _| p.title.as_deref().is_some_and(|t| t.ends_with("page")));
    let title = page.title.clone().unwrap();
    let mut before: Vec<&str> = title.split(' ').collect();
    assert_eq!(before.pop(), Some("page"));
    before.sort();
    assert_eq!(before, ["far", "gone", "slow"], "{title}");

    // Frames that are left out hold nothing up.
    let (mut loader, tab, page) = load(&format!("{log}<iframe src=https://site.example/></iframe>"));
    let mut frames = oxide_core::frames::FrameTree::without_frames();
    let started = Instant::now();
    run_frames(&mut loader, &mut frames, tab, page, |p, _| p.title.as_deref() == Some("page"));
    assert!(started.elapsed() < Duration::from_secs(8) && frames.all().count() == 0);
}

/// Loads `url` as a tab and runs it and its frames until its title is `title`.
fn run_until_title(url: &str, title: &str) -> (Loader, oxide_core::frames::FrameTree, Arc<Page>) {
    let mut loader = Loader::new(HttpsMode::Permissive, Arc::new(|| {})).unwrap();
    let tab = TabId(1);
    loader.start(tab, 1, Url::parse(url).unwrap(), MediaContext::default());
    let page = wait(&mut loader, |e| match e {
        LoadEvent::Done { result, .. } => Some(result.clone().expect("the page loads")),
        _ => None,
    });
    let mut frames = oxide_core::frames::FrameTree::default();
    let mut last = String::new();
    let done = run_frames(&mut loader, &mut frames, tab, page, |p, _| {
        let now = p.title.clone().unwrap_or_default();
        if now != last {
            eprintln!("title: {now}");
            last = now;
        }
        last == title
    });
    (loader, frames, done)
}

#[test]
fn same_origin_frames_share_a_renderer_and_reach_each_other() {
    let origin = serve(vec![
        (
            "/",
            "<title>t</title><script>
               addEventListener('message', (e) => {
                 const w = f.contentWindow, d = f.contentDocument;
                 document.title = [e.data, e.source === w, e.origin === location.origin, d.title, w.answer(), w.kept === window.kept,
                   d.cookie === document.cookie, w.localStorage.getItem('k'), w === window.early].join();
               });
             </script><iframe src=/child></iframe>
             <script>
               window.f = document.querySelector('iframe'); window.kept = {}; window.early = f.contentWindow;
               localStorage.setItem('k', 'v'); document.cookie = 'a=1';
             </script>"
                .into(),
        ),
        (
            "/child",
            "<title>child</title><script>
               window.answer = () => 42; window.kept = parent.kept;
               onload = () => parent.postMessage(parent.document.title + (frameElement === parent.f) + (top === parent), '*');
             </script>"
                .into(),
        ),
    ]);
    let (loader, frames, _) = run_until_title(&origin, "ttruetrue,true,true,child,42,true,true,v,true");
    assert!(frames.all().all(|f| loader.is_attached(f.id)));
}

#[test]
fn other_origins_and_sandboxed_frames_stay_closed() {
    // Tries everything a frame could use of its parent, and tells it what worked.
    let probe = "<title>secret</title><script>
        const out = [];
        const no = (n, g) => { try { const v = g(); if (v != null) out.push('GOT ' + n); } catch (e) { if (e.name !== 'SecurityError') out.push(n + ' ' + e); } };
        no('document', () => parent.document); no('location', () => parent.location.href); no('global', () => parent.token);
        no('top', () => top.document); no('frame', () => frameElement); no('realm', () => parent.__oxide_realm);
        no('constructor', () => parent.constructor.constructor('return this')().token);
        let up = 0; for (let w = window; w !== top && up < 9; w = w.parent) up++;
        if (up !== 1) out.push('top is ' + up + ' up');
        parent.postMessage('frame:' + (out.join(';') || 'nothing') + ':' + origin.replace(/:[0-9]+$/, ''), '*');
      </script>";
    let other = serve(vec![("/", probe.into())]);
    let origin = serve(vec![
        ("/child", probe.into()),
        (
            "/",
            format!(
                "<title>t</title><script>
                   window.token = 'x'; const got = [];
                   addEventListener('message', (e) => {{
                     const w = e.source, out = []; let f = null;
                     for (const g of document.querySelectorAll('iframe')) if (g.contentWindow === w) f = g;
                     const no = (n, g) => {{ try {{ const v = g(); if (v != null) out.push('GOT ' + n); }} catch (e) {{ if (e.name !== 'SecurityError') out.push(n + ' ' + e); }} }};
                     no('document', () => w.document); no('contentDocument', () => f.contentDocument); no('location', () => w.location.href);
                     no('out', () => w.out); no('eval', () => w.eval); no('realm', () => w.__oxide_realm);
                     got.push(f.id + '-' + (out.join(';') || 'nothing') + '-' + e.data);
                     document.title = got.sort().join(' ');
                   }});
                 </script>
                 <iframe id=a src='{other}/'></iframe><iframe id=b sandbox=allow-scripts src=/child></iframe>
                 <iframe id=c sandbox=allow-scripts srcdoc=\"{inline}\"></iframe><iframe id=d sandbox=allow-same-origin src=/child></iframe>",
                inline = probe.replace('"', "&quot;"),
            )
            .replace("\\\"", "\""),
        ),
    ]);
    let want = "a-nothing-frame:nothing:http://127.0.0.1 b-nothing-frame:nothing:null c-nothing-frame:nothing:null";
    let (loader, frames, page) = run_until_title(&origin, want);
    let attached = |id: &str| loader.is_attached(frames.frame_at(TabId(1), 1, by_id(&page.document, id)).unwrap().id);
    assert_eq!(["a", "b", "c", "d"].map(attached), [false, false, false, true]);
}

/// A `sandbox` attribute set on a frame counts from its next navigation on, also when the
/// browser hasn't seen the attribute yet.
#[test]
fn a_frame_sandboxed_later_is_closed_when_it_navigates() {
    // A page that takes the browser long to style, so that the navigation overtakes it.
    let filler = "<p><b>x</b></p>".repeat(3000);
    let origin = serve(vec![
        ("/one", "one".into()),
        (
            "/two",
            "<script>let r; try { r = parent.token || 'nothing'; } catch (e) { r = e.name; } parent.postMessage(r + ' ' + origin, '*');</script>"
                .into(),
        ),
        (
            "/",
            format!(
                "<title>t</title><iframe src=/one></iframe><script>
                   window.token = 'x';
                   const f = document.querySelector('iframe');
                   addEventListener('message', (e) => {{ document.title = e.data; }});
                   f.onload = () => {{ f.onload = null; f.setAttribute('sandbox', 'allow-scripts'); f.contentWindow.location = '/two'; }};
                 </script>{filler}"
            ),
        ),
    ]);
    let (loader, frames, _) = run_until_title(&origin, "nothing null");
    assert!(frames.all().all(|f| !loader.is_attached(f.id)));
}

/// The content of a `srcdoc` belongs to the page that wrote it: another one the frame went
/// to doesn't get it by going back.
#[test]
fn another_origin_cant_load_a_frames_srcdoc() {
    let probe = "parent.postMessage(origin.replace(/:[0-9]+$/, '') + ' has ' + document.body.textContent.slice(0, 6), '*');";
    let other = serve(vec![(
        "/",
        "<script>parent.postMessage('away', '*'); location = 'about:srcdoc'; setTimeout(() => parent.postMessage('still away', '*'), 500);</script>"
            .into(),
    )]);
    let origin = serve(vec![(
        "/",
        format!(
            "<title>t</title><script>
               const got = [];
               addEventListener('message', (e) => {{
                 got.push(e.data);
                 // It may reload itself, once.
                 if (got.length === 1) f.contentWindow.location.reload();
                 if (got.length === 2) f.contentWindow.location = '{other}/';
                 document.title = got.join();
               }});
             </script><iframe srcdoc=\"secret<script>{probe}</script>\"></iframe><script>window.f = document.querySelector('iframe');</script>"
        ),
    )]);
    run_until_title(&origin, "http://127.0.0.1 has secret,http://127.0.0.1 has secret,away,still away");
}

#[test]
fn a_frame_may_change_origin_and_come_back() {
    let other =
        serve(vec![("/", "<script>onmessage = (e) => { location.href = e.data; }; parent.postMessage('away', '*')</script>".into())]);
    let origin = serve(vec![
        ("/child", "<title>home</title><script>onload = () => parent.postMessage('home', '*')</script>".into()),
        (
            "/",
            format!(
                "<title>t</title><script>
                   const got = [];
                   addEventListener('message', (e) => {{
                     let title; try {{ title = f.contentWindow.document.title; }} catch (x) {{ title = x.name; }}
                     got.push(e.data + '=' + title + (e.source === f.contentWindow));
                     if (got.length === 1) f.src = '{other}/';
                     if (got.length === 2) f.contentWindow.postMessage(location.origin + '/child', '*');
                     document.title = got.join(' ');
                   }});
                 </script><iframe src=/child></iframe><script>window.f = document.querySelector('iframe');</script>"
            ),
        ),
    ]);
    run_until_title(&origin, "home=hometrue away=SecurityErrortrue home=hometrue");
}

#[test]
fn removing_an_iframe_closes_its_frame_and_onload_fires() {
    let (mut loader, tab, page) = load(
        "<title>t</title><iframe id=f srcdoc='<p>child</p>'></iframe>
         <script>document.getElementById('f').onload = () => { document.getElementById('f').remove(); document.title = 'loaded'; };</script>",
    );
    let mut frames = oxide_core::frames::FrameTree::default();
    run_frames(&mut loader, &mut frames, tab, page, |p, f| p.title.as_deref() == Some("loaded") && f.all().count() == 0);
}

#[test]
fn local_storage_is_shared_by_an_origins_pages_and_announced() {
    use oxide_core::script::{RendererMode, spawn};
    use oxide_core::storage::{LocalStorage, StorageKey};
    let (_loader, _tab, page) = load(
        "<title>t</title><script>
           window.addEventListener('storage', (e) => { document.title = 'heard ' + e.key + '=' + e.newValue; });
           document.title = 'start ' + localStorage.getItem('k');
           if (location.hash === '#writer') localStorage.setItem('k', 'v2');
         </script>",
    );
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
    let net = {
        let _g = rt.enter();
        oxide_net::NetClient::new(HttpsMode::HttpsOnly)
    };
    let storage = LocalStorage::open(None);
    let origin = Url::parse("https://a.test/").unwrap();
    let key = StorageKey::for_page(&origin, &origin).unwrap();
    storage.apply(&key, oxide_core::storage::StorageOp::Set("k".into(), "v1".into()), 0, "setup");
    let (tx, rx) = std::sync::mpsc::channel();
    let start = |tab: u64, url: &str| {
        let p = Arc::new(Page {
            url: Url::parse(url).unwrap(),
            principal: Principal::of(&Url::parse(url).unwrap()),
            asker: oxide_net::Asker::page(&Url::parse(url).unwrap()),
            ..(*page).clone()
        });
        spawn(
            p,
            TabId(tab),
            1,
            tx.clone(),
            Arc::new(|| {}),
            net.clone(),
            rt.handle().clone(),
            &RendererMode::Thread,
            None,
            Default::default(),
            None,
            storage.clone(),
            &oxide_core::sitedata::SiteData::open(None),
            None,
            None,
            None,
        )
        .unwrap()
    };
    let titles = |want: &[(u64, &str)]| {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut seen: std::collections::HashMap<u64, String> = Default::default();
        while !want.iter().all(|(t, w)| seen.get(t).map(String::as_str) == Some(*w)) {
            assert!(Instant::now() < deadline, "timed out: {seen:?}");
            if let Ok((LoadEvent::Updated { tab, page, .. }, _)) = rx.recv_timeout(Duration::from_millis(50)) {
                seen.insert(tab.0, page.title.clone().unwrap_or_default());
            }
        }
    };
    let _reader = start(1, "https://a.test/r");
    titles(&[(1, "start v1")]);
    let _writer = start(2, "https://a.test/w#writer");
    titles(&[(2, "start v1"), (1, "heard k=v2")]);
    assert_eq!(storage.items(&key), [("k".to_string(), "v2".to_string())], "the write reached the store");
    let _other = start(3, "https://b.test/");
    titles(&[(3, "start null")]);
}

#[test]
fn websockets_run_through_the_broker() {
    use futures_util::{SinkExt, StreamExt};
    use oxide_core::script::{RendererMode, spawn};
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let listener = rt.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
    let addr = listener.local_addr().unwrap();
    // An echo server (the `load` helper's own renderer connects too, and fails: its
    // client is HTTPS-only).
    rt.spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            tokio::spawn(async move {
                let Ok(mut ws) = tokio_tungstenite::accept_async(tcp).await else { return };
                while let Some(Ok(m)) = ws.next().await {
                    if (m.is_text() || m.is_binary()) && ws.send(m).await.is_err() {
                        return;
                    }
                }
            });
        }
    });
    let (_loader, _tab, page) = load(&format!(
        "<title>t</title><script>
           const ws = new WebSocket('ws://{addr}/echo');
           ws.binaryType = 'arraybuffer';
           const got = [];
           ws.onopen = () => {{ ws.send('ping'); ws.send(new Uint8Array([0, 200, 255])); }};
           ws.onmessage = (e) => {{
             got.push(typeof e.data === 'string' ? e.data : new Uint8Array(e.data).join(','));
             if (got.length === 2) {{ document.title = got.join('|'); ws.close(); }}
           }};
           ws.onclose = (e) => {{ document.title += ' closed ' + e.code; }};
         </script>"
    ));
    let net = {
        let _g = rt.enter();
        oxide_net::NetClient::new(HttpsMode::Permissive)
    };
    let (tx, rx) = std::sync::mpsc::channel();
    let url = Url::parse(&format!("http://{addr}/page")).unwrap();
    let p = Arc::new(Page { url: url.clone(), principal: Principal::of(&url), asker: oxide_net::Asker::page(&url), ..(*page).clone() });
    let storage = oxide_core::storage::LocalStorage::open(None);
    let _h = spawn(
        p,
        TabId(1),
        1,
        tx,
        Arc::new(|| {}),
        net,
        rt.handle().clone(),
        &RendererMode::Thread,
        None,
        Default::default(),
        None,
        storage,
        &oxide_core::sitedata::SiteData::open(None),
        None,
        None,
        None,
    )
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        assert!(Instant::now() < deadline, "timed out");
        match rx.recv_timeout(Duration::from_millis(50)) {
            // close() without a code: the echoed close frame has none either (1005).
            Ok((LoadEvent::Updated { page, .. }, _)) if page.title.as_deref() == Some("ping|0,200,255 closed 1005") => break,
            _ => {}
        }
    }
}

#[test]
fn a_canvas_created_and_drawn_by_a_script_reaches_the_browser() {
    // The canvas is newer than any document the browser has seen when its first frame
    // is drawn: the renderer must send the DOM first (and the browser must never index
    // its document with a node id it doesn't have).
    let (mut loader, _tab, _page) = load(
        "<body><script>
           const c = document.createElement('canvas'); c.id = 'c'; c.width = 8; c.height = 4;
           document.body.append(c);
           c.getContext('2d').fillRect(0, 0, 8, 4);
         </script>",
    );
    let page = wait(&mut loader, |e| match e {
        LoadEvent::Updated { page, .. }
            if page
                .document
                .descendants(Document::ROOT)
                .any(|n| page.document.element(n).is_some_and(|e| e.id.as_deref() == Some("c"))) =>
        {
            Some(page.clone())
        }
        _ => None,
    });
    let key = oxide_core::image::canvas_key(by_id(&page.document, "c"));
    let img = wait(&mut loader, |e| match e {
        LoadEvent::ImagesUpdated { .. } => page.images.get(&key),
        _ => None,
    });
    assert_eq!((img.raster_width, img.raster_height), (8, 4));
}

#[test]
fn images_a_script_adds_are_fetched_and_report_load_and_error() {
    // Scripts' images used to never load: no pixels, no `load` (YouTube's thumbnails stay
    // hidden until theirs fires) and `naturalWidth` 0.
    let (mut loader, _tab, _page) = load(
        "<body><script>
           const seen = [];
           const done = () => { if (seen.length === 2) document.title = seen.sort().join(' '); };
           const ok = document.createElement('img');
           ok.onload = () => { seen.push('load:' + ok.naturalWidth + 'x' + ok.naturalHeight); done(); };
           ok.src = 'data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==';
           document.body.append(ok);
           const bad = new Image();
           bad.onerror = () => { seen.push('error'); done(); };
           bad.src = 'data:image/png;base64,AAAA';
         </script>",
    );
    let title = wait(&mut loader, |e| match e {
        LoadEvent::Updated { page, .. } => page.title.clone().filter(|t| !t.is_empty()),
        _ => None,
    });
    assert_eq!(title, "error load:1x1");
}

/// What a picture's canvas lets the page read goes by where the picture really came from.
#[test]
fn canvases_are_shut_by_where_their_pictures_came_from() {
    const SVG: &str = "<svg xmlns='http://www.w3.org/2000/svg' width='4' height='4'><rect width='4' height='4' fill='red'/></svg>";
    let port = serve_with(move |port, path, _| {
        // Two origins on one server.
        let site = |s: &str| s.replace("OWN", &format!("http://127.0.0.1:{port}")).replace("FAR", &format!("http://localhost:{port}"));
        let to = |s: &str| (format!("Location: {}\r\n", site(s)), String::new());
        match path {
            "/" => (
                String::new(),
                site(
                    r#"<title>-</title><iframe id=f src=/frame></iframe><script>
                    const all = {
                      own: ['OWN/a.svg'], far: ['FAR/a.svg'], data: ['data:image/svg+xml,SVG'], dataCors: ['data:image/svg+xml,SVG', ''],
                      out: ['OWN/to-far'], back: ['OWN/to-far-and-back'], through: ['FAR/to-own'], ownWay: ['OWN/to-own'],
                      refused: ['FAR/a.svg', ''], allowed: ['FAR/open.svg', ''], allowedNotAsked: ['FAR/open.svg'], set: [null, null, 'FAR/a.svg 1x'],
                    };
                    const draw = (img) => {
                      const c = document.createElement('canvas'); c.width = c.height = 2;
                      const x = c.getContext('2d'); x.drawImage(img, 0, 0);
                      try { return x.getImageData(0, 0, 1, 1).data.join('.') } catch (e) { return e.name }
                    };
                    const one = ([src, cors, set]) => new Promise((done) => {
                      const i = new Image();
                      if (cors != null) i.crossOrigin = cors;
                      i.onload = () => done(draw(i)); i.onerror = () => done('error');
                      if (set) i.srcset = set; else i.src = src;
                    });
                    onload = async () => {
                      const out = [];
                      for (const [k, v] of Object.entries(all)) out.push(k + ':' + await one(v));
                      // Another window's canvas and picture.
                      const d = f.contentDocument;
                      d.getElementById('c').getContext('2d').drawImage(d.getElementById('p'), 0, 0);
                      out.push('frameCanvas:' + draw(d.getElementById('c')), 'framePicture:' + draw(d.getElementById('p')), 'frameOwn:' + draw(d.getElementById('o')));
                      const b = await f.contentWindow.createImageBitmap(d.getElementById('p'));
                      out.push('frameBitmap:' + draw(b));
                      document.title = 'done ' + out.join(' ');
                    };</script>"#,
                )
                .replace("SVG", &url::form_urlencoded::byte_serialize(SVG.as_bytes()).collect::<String>().replace('+', "%20")),
            ),
            "/frame" => (
                String::new(),
                site("<canvas id=c width=2 height=2></canvas><img id=p src=FAR/a.svg><img id=o src=OWN/a.svg>"),
            ),
            "/a.svg" => (String::new(), SVG.into()),
            "/open.svg" => ("Access-Control-Allow-Origin: *\r\n".into(), SVG.into()),
            "/to-far" => to("FAR/a.svg"),
            "/to-far-and-back" => to("FAR/to-own"),
            "/to-own" => to("OWN/a.svg"),
            _ => (String::new(), String::new()),
        }
    });
    let red = "255.0.0.255";
    let want = [
        ("own", red),
        ("far", "SecurityError"),
        ("data", red),
        ("dataCors", red),
        ("out", "SecurityError"),
        ("back", "SecurityError"),
        ("through", "SecurityError"),
        ("ownWay", red),
        ("refused", "error"),
        ("allowed", red),
        ("allowedNotAsked", "SecurityError"),
        ("set", "SecurityError"),
        ("frameCanvas", "SecurityError"),
        ("framePicture", "SecurityError"),
        ("frameOwn", red),
        ("frameBitmap", "SecurityError"),
    ];
    let want: Vec<String> = want.iter().map(|(k, v)| format!("{k}:{v}")).collect();
    run_until_title(&format!("http://127.0.0.1:{port}/"), &format!("done {}", want.join(" ")));
}

#[test]
fn css_transition_and_animation_events_fire_after_restyles() {
    // YouTube's guide waited forever for `transitionend`.
    let html = r#"<style>
        @keyframes pop { to { opacity: 1 } }
        #box { transition: opacity 40ms 10ms }
        #box.on { opacity: 0; animation: pop 30ms 2 }
        #plain.on { opacity: 0 }
    </style>
    <div id=box></div><div id=plain></div><p id=log></p>
    <script>
        const log = [];
        const box = document.getElementById('box');
        for (const t of ['transitionrun', 'transitionstart', 'transitionend', 'animationstart', 'animationend'])
            document.addEventListener(t, (e) => {
                log.push(e.type + ':' + (e.propertyName || e.animationName) + ':' + e.elapsedTime.toFixed(2) + ':' + e.target.id + ':' + (e instanceof (e.type.startsWith('transition') ? TransitionEvent : AnimationEvent)));
                document.getElementById('log').textContent = log.join(' ');
            });
        setTimeout(() => { box.className = 'on'; document.getElementById('plain').className = 'on'; }, 0);
    </script>"#;
    let (mut loader, _tab, _) = load(html);
    let text = wait(&mut loader, |e| match e {
        LoadEvent::Updated { page, .. } => {
            let t = page.document.text_content(by_id(&page.document, "log"));
            t.contains("animationend").then_some(t)
        }
        _ => None,
    });
    assert_eq!(
        text,
        "transitionrun:opacity:0.00:box:true animationstart:pop:0.00:box:true transitionstart:opacity:0.00:box:true \
         transitionend:opacity:0.04:box:true animationend:pop:0.06:box:true"
    );
}

/// The page's process and the browser agree about what moves, however it was started.
#[test]
fn pages_see_and_show_values_that_move() {
    let html = r#"<style>
        #a { transition: width 200ms linear; width: 0 } #a.on { width: 100px }
        @keyframes k { from { height: 0 } to { height: 80px } }
    </style><div id=a></div><div id=b></div><p id=log></p>
    <script>
        const [a, b, log] = ['a', 'b', 'log'].map((i) => document.getElementById(i));
        const width = () => parseFloat(getComputedStyle(a).width);
        let last = -1, steps = 0, back = 0;
        setTimeout(() => {
            b.animate({ opacity: [0, 1] }, { duration: 300 }).finished.then(() => { log.textContent += ' finished'; });
            a.className = 'on';
            const look = () => {
                const w = width();
                if (w < last) back++; else if (w > last && w > 0 && w < 100) steps++;
                last = w;
                if (w < 100) setTimeout(look, 10);
            };
            look();
        }, 50);
        a.addEventListener('transitionend', () => { log.textContent += ` ended:${width()}:${steps > 3}:${back}`; });
    </script>"#;
    let (mut loader, _tab, page) = load(html);
    let (a, b) = (by_id(&page.document, "a"), by_id(&page.document, "b"));
    let (mut animated, mut most) = ([false; 2], 0);
    let page = wait(&mut loader, |e| match e {
        LoadEvent::Updated { page, .. } => {
            let targets: Vec<_> = page.animations.targets().map(|t| t.node).collect();
            animated = [animated[0] | targets.contains(&a), animated[1] | targets.contains(&b)];
            most = most.max(targets.len());
            let t = page.document.text_content(by_id(&page.document, "log"));
            (t.contains("ended") && t.contains("finished") && page.animations.is_empty()).then(|| page.clone())
        }
        _ => None,
    });
    assert_eq!((animated, most), ([true; 2], 2));
    let log = page.document.text_content(by_id(&page.document, "log"));
    assert!(log.contains("ended:100:true:0"), "{log}");
}

/// Styles scripts add count (they used to be ignored): `<style>` text, `insertRule`,
/// adopted sheets and stylesheet links, whose `load` event fires.
#[test]
fn stylesheets_added_by_scripts_restyle_the_page() {
    let (mut loader, _tab, _page) = load(
        "<p id=a>a</p><p id=b>b</p><p id=c>c</p><p id=d>d</p>
         <script>
           const s = document.createElement('style');
           s.textContent = '#a { color: rgb(1, 0, 0) }';
           document.head.append(s);
           s.sheet.insertRule('#b { color: rgb(2, 0, 0) }');
           const sheet = new CSSStyleSheet();
           sheet.replaceSync('#c { color: rgb(3, 0, 0) }');
           document.adoptedStyleSheets.push(sheet);
           const l = document.createElement('link');
           l.rel = 'stylesheet';
           l.href = 'data:text/css,%23d%7Bcolor%3Argb(4%2C0%2C0)%7D';
           l.onload = () => { document.title = 'loaded ' + getComputedStyle(document.getElementById('d')).color; };
           document.head.append(l);
         </script>",
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let snap = updated(&mut loader);
        let reds = ["a", "b", "c", "d"].map(|id| snap.styles.get(by_id(&snap.document, id)).unwrap().color.r);
        if reds == [1, 2, 3, 4] && snap.title.as_deref() == Some("loaded rgb(4, 0, 0)") {
            break;
        }
        assert!(Instant::now() < deadline, "{reds:?} {:?}", snap.title);
    }
}

#[test]
fn a_video_file_opened_as_a_page_gets_a_player() {
    use std::io::{Read as _, Write as _};
    // Only headers ever arrive: the page mustn't wait for the file itself.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        let mut open = Vec::new();
        for tcp in listener.incoming() {
            let mut tcp = tcp.unwrap();
            let _ = tcp.read(&mut [0; 4096]);
            let _ = tcp.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nContent-Length: 900000000\r\n\r\n");
            open.push(tcp);
        }
    });
    let mut loader = Loader::new(HttpsMode::Permissive, Arc::new(|| {})).unwrap();
    let url = Url::parse(&format!("http://{addr}/a%20film.mp4?x=1&y=2")).unwrap();
    loader.start(TabId(1), 1, url.clone(), MediaContext::default());
    let page = wait(&mut loader, |e| match e {
        LoadEvent::Done { result, .. } => Some(result.clone().expect("a page")),
        _ => None,
    });
    assert_eq!(page.title.as_deref(), Some("a film.mp4"));
    let video = page.document.find_element("video").and_then(|v| page.document.element(v)).expect("a player");
    assert_eq!(video.attr("src"), Some(url.as_str()));
}

#[test]
fn clicks_and_muting_count_for_a_tab_and_its_frames() {
    let mut browser = oxide_core::Browser::with_demo_session();
    let (one, two) = (browser.open_tab("https://a.test/"), browser.open_tab("https://b.test/"));
    let (mut loader, _, page) = load("<title>t</title><iframe srcdoc='<p>child</p>'></iframe>");
    let (_other_loader, _, other) = load("<p>x</p>");
    browser.tab_mut(one).unwrap().load = oxide_core::LoadState::Loaded(page.clone());
    browser.tab_mut(two).unwrap().load = oxide_core::LoadState::Loaded(other.clone());
    let mut frames = oxide_core::frames::FrameTree::default();
    run_frames(&mut loader, &mut frames, one, page.clone(), |_, f| f.all().any(|f| f.page().is_some()));
    let child = frames.all().find_map(|f| f.page().cloned()).unwrap();
    // A click in the frame is one in the page around it, and not the other way round.
    let id = frames.all().next().unwrap().id;
    assert!(frames.within(id, one) && frames.within(one, one));
    assert!(!frames.within(one, id) && !frames.within(id, two) && !frames.within(two, one));
    for muted in [true, false] {
        browser.switch_workspace(0);
        browser.tab_mut(one).unwrap().muted = muted;
        // Another workspace shown changes nothing.
        for shown in [0, 1] {
            browser.switch_workspace(shown);
            browser.apply_mute(&frames);
            assert_eq!([&page, &child, &other].map(|p| p.players.is_muted()), [muted, muted, false]);
        }
    }
    // Which tabs play sound is found out from their pages.
    browser.switch_workspace(0);
    browser.tab_mut(one).unwrap().audible = true;
    assert!(browser.hear(&frames) && !browser.tab_any(one).unwrap().audible, "nothing plays");
    assert!(!browser.hear(&frames), "and nothing is new");
}

/// Links with `download`, and what a page makes itself; a sandboxed frame saves nothing.
#[test]
fn pages_ask_to_save_files() {
    let body = "<a id=own href='/data?x=1' download='my list.csv'>own</a>
        <a id=other href='https://other.example/a.zip' download=mine.txt>other</a>
        <a id=made download='made.txt'>made</a>
        <a id=data href='data:text/csv;base64,YSxi' download>data</a>
        <a id=plain href='data:text/plain,a%20b%23c' download='p.txt'>plain</a>
        <a id=local href='file:///C:/Windows/win.ini' download>local</a>
        <img id=pic src='/pic.png'><p id=p>text</p><a id=held href='/held'>held</a>
        <script>
          document.getElementById('made').href = URL.createObjectURL(new Blob(['h\u{e9}llo'], { type: 'text/plain' }));
          document.getElementById('held').addEventListener('contextmenu', (e) => e.preventDefault());
        </script>";
    let port = serve_with(move |_, path, _| match path {
        "/" => (String::new(), format!("<meta charset=utf-8>{body}")),
        _ => Default::default(),
    });
    let mut loader = Loader::new(HttpsMode::Permissive, Arc::new(|| {})).unwrap();
    let tab = TabId(1);
    let url = Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap();
    loader.start(tab, 1, url.clone(), MediaContext::default());
    let page = wait(&mut loader, |e| match e {
        LoadEvent::Done { result, .. } => Some(result.clone().unwrap()),
        _ => None,
    });
    updated(&mut loader);
    let node = |id: &str| by_id(&page.document, id);
    let click = |l: &Loader, id: &str| assert!(l.send(tab, HostMsg::Click(node(id))));

    click(&loader, "own");
    let (u, n) = wait(&mut loader, |e| match e {
        LoadEvent::Download { url, name, .. } => Some((url.clone(), name.clone())),
        _ => None,
    });
    assert_eq!((u, n.as_str()), (url.join("/data?x=1").unwrap(), "my list.csv"));
    // Another origin's file isn't named by this page.
    click(&loader, "other");
    let to = wait(&mut loader, |e| match e {
        LoadEvent::Navigate { url, .. } => Some(url.clone()),
        LoadEvent::Download { .. } => panic!("not this page's"),
        _ => None,
    });
    assert_eq!(to, "https://other.example/a.zip");
    click(&loader, "local");
    let made =
        [("made", "made.txt", "text/plain", "h\u{e9}llo"), ("data", "", "text/csv", "a,b"), ("plain", "p.txt", "text/plain", "a b#c")];
    for (id, name, mime, text) in made {
        click(&loader, id);
        let got = wait(&mut loader, |e| match e {
            LoadEvent::SaveData { name, mime, data, .. } => Some((name.clone(), mime.clone(), data.clone())),
            LoadEvent::Navigate { url, .. } | LoadEvent::OpenTab { url, .. } => panic!("to {url}"),
            LoadEvent::Download { url, .. } => panic!("saves {url}"),
            _ => None,
        });
        assert_eq!((got.0.as_str(), got.1.as_str(), got.2), (name, mime, text.as_bytes().to_vec()), "{id}");
    }

    // The menu of a page, a link and a picture; none where the page has its own.
    let right = |l: &Loader, id: &str| {
        l.send(tab, HostMsg::PointerDown(Some(node(id)), 2));
        l.send(tab, HostMsg::PointerUp(Some(node(id)), 2));
    };
    right(&loader, "held");
    for (id, link, image) in [("p", None, None), ("own", Some("/data?x=1"), None), ("pic", None, Some("/pic.png"))] {
        right(&loader, id);
        let got = wait(&mut loader, |e| match e {
            LoadEvent::Menu { link, image, .. } => Some((link.clone(), image.clone())),
            _ => None,
        });
        assert_eq!(got, (link.map(|l| url.join(l).unwrap()), image.map(|i| url.join(i).unwrap())), "{id}");
    }
}

/// A frame led to a file goes on with the page it has; the page around it still loads.
#[test]
fn a_frame_that_meets_a_file_stays_as_it_is() {
    let port = serve_with(|_, path, _| match path {
        "/" => (
            String::new(),
            "<title>t</title><script>onload = () => { document.title = 'loaded' }</script>
             <iframe id=empty src='/file'></iframe><iframe id=full src='/page'></iframe>
             <iframe id=boxed sandbox='allow-scripts' src='/file'></iframe>"
                .into(),
        ),
        "/page" => (String::new(), "<p id=here>x</p><script>setTimeout(() => { location.href = '/slow' }, 1000)</script>".into()),
        // Long enough to be seen on its way.
        p => {
            std::thread::sleep(Duration::from_millis(if p == "/slow" { 150 } else { 0 }));
            ("Content-Disposition: attachment\r\n".into(), "x".into())
        }
    });
    let (mut loader, mut frames, page) = run_until_title(&format!("http://127.0.0.1:{port}/"), "loaded");
    let tab = TabId(1);
    let of = |f: &oxide_core::frames::FrameTree, id: &str| f.frame_at(tab, 1, by_id(&page.document, id)).unwrap().id;
    let (full, boxed) = (of(&frames, "full"), of(&frames, "boxed"));
    assert!(!frames.get(boxed).unwrap().may_download());
    let nav = frames.get(full).unwrap().nav;
    let mut left = false;
    run_frames(&mut loader, &mut frames, tab, page.clone(), |_, f| {
        let f = f.get(full).unwrap();
        left |= f.nav != nav;
        left && f.nav == nav
    });
    let f = frames.get(full).unwrap();
    assert!(f.page().is_some_and(|p| p.document.descendants(Document::ROOT).any(|n| p.document.text_content(n) == "x")));
    assert!(loader.is_attached(full) || loader.has_host(full), "its scripts go on");
}

/// A server of scripts that come after a while, or never (`u64::MAX`). `None`: not found.
fn serve_late(files: &'static [(&'static str, u64, Option<&'static str>)]) -> String {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut c in listener.incoming().flatten() {
            std::thread::spawn(move || {
                let (mut head, mut buf) = (Vec::new(), [0; 1024]);
                while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                    match c.read(&mut buf) {
                        Ok(n) if n > 0 => head.extend_from_slice(&buf[..n]),
                        _ => return,
                    }
                }
                let head = String::from_utf8_lossy(&head);
                let path = head.split(' ').nth(1).unwrap_or_default();
                let found = files.iter().find(|f| f.0 == path);
                if let Some(&(_, wait, _)) = found {
                    std::thread::sleep(Duration::from_millis(wait.min(60_000)));
                }
                let kind = if path.ends_with(".js") { "text/javascript" } else { "text/html" };
                let (status, body) = found.and_then(|f| f.2).map_or(("404 Not Found", ""), |b| ("200 OK", b));
                let len = body.len();
                let _ = write!(c, "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n{body}");
            });
        }
    });
    origin
}

#[test]
fn scripts_that_come_late_hold_up_those_behind_them_and_not_the_page() {
    let origin = serve_late(&[
        (
            "/",
            0,
            Some(
                "<head><script src=/a.js></script></head><body><script>document.title += 'b'</script>\
                 <script src=/d.js defer></script><script type=module src=/m.js></script>\
                 <script src=/gone.js></script><script src=/c.js></script><script>document.title += 'e'</script>",
            ),
        ),
        ("/a.js", 200, Some("document.title = 'a'")),
        ("/c.js", 1500, Some("document.title += 'c'")),
        ("/d.js", 0, Some("document.title += 'd'")),
        ("/m.js", 0, Some("document.title += 'm'")),
    ]);
    let mut loader = Loader::new(HttpsMode::Permissive, Arc::new(|| {})).unwrap();
    let tab = TabId(1);
    loader.start(tab, 1, Url::parse(&origin).unwrap(), MediaContext::default());
    let page = wait(&mut loader, |e| match e {
        LoadEvent::Done { result, .. } => Some(result.clone().expect("the page loads")),
        _ => None,
    });
    // Shown before the slow one in the body had come, and after the one in `<head>`.
    let here = |name: &str| page.scripts.iter().find(|s| s.name.ends_with(name)).map(|s| s.source.is_some());
    assert_eq!((here("/a.js"), here("/c.js")), (Some(true), Some(false)));
    let mut frames = oxide_core::frames::FrameTree::default();
    run_frames(&mut loader, &mut frames, tab, page, |p, _| p.title.as_deref() == Some("abcedm"));
    loader.cancel(TabId(1));
}

#[test]
fn a_script_that_never_comes_doesnt_keep_the_page_away() {
    let origin = serve_late(&[
        (
            "/",
            0,
            Some(
                "<head><script src=/never.js defer></script></head><body><p>here</p><script>\
                 addEventListener('DOMContentLoaded', () => document.title = 'ready'); document.title = 'shown'</script>",
            ),
        ),
        ("/never.js", u64::MAX, Some("")),
    ]);
    let started = Instant::now();
    let (mut loader, _, page) = run_until_title(&origin, "shown");
    assert!(started.elapsed() < Duration::from_secs(8));
    assert_eq!(page.title.as_deref(), Some("shown"));
    loader.cancel(TabId(1));
}

#[test]
fn the_user_agent_scripts_see_is_what_requests_begin_with() {
    let (mut loader, _, page) = load(
        "<script>
           const from = URL.createObjectURL(new Blob(['postMessage(navigator.userAgent)']));
           new Worker(from).onmessage = e => document.title = navigator.userAgent + '|' + e.data;
         </script>",
    );
    let page = if page.title.is_some() {
        page
    } else {
        loop {
            let next = updated(&mut loader);
            if next.title.is_some() {
                break next;
            }
        }
    };
    let title = page.title.as_deref().unwrap();
    let (page_says, worker_says) = title.split_once('|').unwrap();
    assert_eq!(page_says, worker_says);
    assert!(oxide_net::USER_AGENT.starts_with(page_says), "{page_says}");
}

#[test]
fn a_script_still_coming_is_the_parsers_wherever_the_page_moves_it() {
    let origin = serve_late(&[
        (
            "/",
            0,
            Some(
                "<body><div id=x><script src=/slow.js></script><script>document.title += 'u'</script></div>\
                 <script async src=/move.js></script>",
            ),
        ),
        ("/slow.js", 1500, Some("document.title += 's'")),
        ("/move.js", 100, Some("document.body.appendChild(document.getElementById('x')); document.write('<p id=written></p>')")),
    ]);
    let (mut loader, _, page) = run_until_title(&origin, "su");
    assert!(page.document.descendants(Document::ROOT).all(|n| page.document.element(n).is_none_or(|e| e.id.as_deref() != Some("written"))));
    loader.cancel(TabId(1));
}
