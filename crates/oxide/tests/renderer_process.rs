//! Multi-process mode end to end: pages run in `oxide --renderer` child processes.

use std::sync::Arc;
use std::time::{Duration, Instant};

use oxide_core::TabId;
use oxide_core::loader::{LoadEvent, Loader};
use oxide_core::page::Page;
use oxide_core::script::{HostMsg, RendererMode};
use oxide_core::watchdog::WatchdogConfig;
use oxide_css::media::MediaContext;
use oxide_html::{Document, NodeId};
use url::Url;

/// Held by tests whose watchdog timings assume the machine isn't busy with another
/// CPU-heavy test of this file (they run in parallel otherwise).
static TIMING: std::sync::Mutex<()> = std::sync::Mutex::new(());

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
    let deadline = Instant::now() + Duration::from_secs(20);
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

fn by_id(doc: &Document, id: &str) -> NodeId {
    doc.descendants(Document::ROOT).find(|&n| doc.element(n).is_some_and(|e| e.id.as_deref() == Some(id))).unwrap()
}

fn process_loader() -> Loader {
    let mut loader = Loader::new(oxide_net::HttpsMode::HttpsOnly, Arc::new(|| {})).unwrap();
    loader.set_renderer(RendererMode::Process { exe: env!("CARGO_BIN_EXE_oxide").into() });
    loader
}

/// Watchdog timings short enough for tests (the app uses 2 s / 10 s / 30 s).
fn fast_watchdog() -> WatchdogConfig {
    WatchdogConfig {
        interval: Duration::from_millis(100),
        unresponsive_after: Duration::from_millis(600),
        kill_after: Duration::from_millis(2000),
    }
}

/// Loads a page whose script never yields, and waits until it's reported unresponsive.
fn hung_page(loader: &mut Loader, tab: TabId) -> u32 {
    loader.set_watchdog(fast_watchdog());
    loader.start(tab, 1, data_url("<p>busy</p><script>while (true) {}</script>"), MediaContext::default());
    wait(loader, |e| matches!(e, LoadEvent::Done { result: Ok(_), .. }).then_some(()));
    let pid = loader.renderer_pid(tab).expect("a renderer process");
    wait(loader, |e| matches!(e, LoadEvent::Unresponsive { tab: t, unresponsive: true, .. } if *t == tab).then_some(()));
    pid
}

fn alive(pid: u32) -> bool {
    let out = std::process::Command::new("tasklist").args(["/FI", &format!("PID eq {pid}"), "/NH"]).output().unwrap();
    String::from_utf8_lossy(&out.stdout).contains(&pid.to_string())
}

fn kill(pid: u32) {
    let _ = std::process::Command::new("taskkill").args(["/F", "/PID", &pid.to_string()]).output();
}

#[test]
#[cfg(windows)]
fn pages_run_in_sandboxed_renderer_processes() {
    let mut loader = process_loader();
    let tab = TabId(7);
    loader.start(tab, 1, data_url("<style>p:hover { color: rgb(255, 0, 0) }</style><p id=p>before</p><script>document.getElementById('p').textContent = 'after'</script>"), MediaContext::default());
    let page: Arc<Page> = wait(&mut loader, |e| match e {
        LoadEvent::Done { result: Ok(p), .. } => Some(p.clone()),
        _ => None,
    });
    let pid = loader.renderer_pid(tab).expect("a renderer process");
    assert_ne!(pid, std::process::id());
    // The script's DOM change crosses the process boundary and is restyled here.
    let snap = wait(&mut loader, |e| match e {
        LoadEvent::Updated { page, .. } => Some(page.clone()),
        _ => None,
    });
    let p = by_id(&snap.document, "p");
    assert_eq!(snap.document.text_content(p), "after");
    // Hover: element state goes over IPC, the restyle reuses the document.
    assert!(loader.send(tab, HostMsg::PointerMove(Some(p))));
    let hovered = wait(&mut loader, |e| match e {
        LoadEvent::Updated { page, .. } => Some(page.clone()),
        _ => None,
    });
    assert_eq!(hovered.styles.get(p).unwrap().color, oxide_css::values::Rgba::rgb(0xff0000));
    assert!(Arc::ptr_eq(&hovered.document, &snap.document));
    drop(page);

    // A renderer that dies is reported as a crash, not a hang.
    kill(pid);
    let reason = wait(&mut loader, |e| match e {
        LoadEvent::Crashed { tab: t, reason, .. } if *t == tab => Some(reason.clone()),
        _ => None,
    });
    assert!(reason.contains("exited"), "{reason}");
}

/// Started without its confinement, a renderer takes no page, and nothing is compiled.
#[test]
#[cfg(windows)]
fn an_unconfined_renderer_runs_nothing() {
    use std::process::{Command, Stdio};
    for kind in ["--renderer", "--compile"] {
        let mut c = Command::new(env!("CARGO_BIN_EXE_oxide"))
            .arg(kind)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let _open = c.stdin.take();
        let mut said = Vec::new();
        std::io::Read::read_to_end(&mut c.stdout.take().unwrap(), &mut said).unwrap();
        assert_eq!((c.wait().unwrap().code(), said.len()), (Some(3), 0));
    }
}

/// Runs a page and its frames until its title is `title`.
fn run_until_title(loader: &mut Loader, tab: TabId, html: &str, title: &str) -> (oxide_core::frames::FrameTree, Arc<Page>) {
    loader.start(tab, 1, data_url(html), MediaContext::default());
    let mut page = wait(loader, |e| match e {
        LoadEvent::Done { result: Ok(p), .. } => Some(p.clone()),
        _ => None,
    });
    let mut frames = oxide_core::frames::FrameTree::default();
    frames.sync(tab, 1, &page, loader);
    let deadline = Instant::now() + Duration::from_secs(20);
    while page.title.as_deref() != Some(title) {
        assert!(Instant::now() < deadline, "timed out at {:?}", page.title);
        for ev in loader.drain() {
            let now = page.clone();
            let page_of = move |t: TabId| (t == tab).then(|| (1, now.clone()));
            if let Some(LoadEvent::Updated { tab: t, page: p, .. }) = frames.dispatch(ev, loader, &page_of)
                && t == tab
            {
                page = p;
                frames.sync(tab, 1, &page, loader);
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    (frames, page)
}

/// Frames of the page's origin run in its process, blocking requests included; a frame
/// with an origin of its own gets another process, and can't look into the page.
#[test]
fn only_frames_of_the_same_origin_share_the_process() {
    let mut loader = process_loader();
    let tab = TabId(1);
    let html = "<title>t</title><script>
          window.token = 1; const got = [];
          addEventListener('message', (e) => { got.push(e.data); document.title = got.sort().join(' '); });
        </script>
        <iframe id=a srcdoc=\"<script type=module>
          import { v } from 'data:text/javascript,export const v = 7';
          parent.postMessage('a' + parent.token + v + document.cookie, '*')</script>\"></iframe>
        <iframe id=b sandbox=allow-scripts srcdoc=\"<script>
          let r; try { r = String(parent.token); } catch (e) { r = e.name; }
          parent.postMessage('b' + r, '*')</script>\"></iframe>";
    let (frames, page) = run_until_title(&mut loader, tab, html, "a17 bundefined");
    let frame = |id: &str| frames.frame_at(tab, 1, by_id(&page.document, id)).unwrap().id;
    assert!(loader.is_attached(frame("a")) && loader.renderer_pid(frame("a")).is_none());
    let other = loader.renderer_pid(frame("b")).expect("a process of its own");
    assert_ne!(Some(other), loader.renderer_pid(tab));
}

#[test]
#[cfg(windows)]
fn renderers_die_with_the_browser_and_on_navigation() {
    let mut loader = process_loader();
    let tab = TabId(1);
    loader.start(tab, 1, data_url("<p>one</p>"), MediaContext::default());
    wait(&mut loader, |e| matches!(e, LoadEvent::Done { .. }).then_some(()));
    let first = loader.renderer_pid(tab).unwrap();
    // A new load replaces the renderer.
    loader.start(tab, 2, data_url("<p>two</p>"), MediaContext::default());
    wait(&mut loader, |e| matches!(e, LoadEvent::Done { nav: 2, .. }).then_some(()));
    let second = loader.renderer_pid(tab).unwrap();
    assert_ne!(first, second);
    std::thread::sleep(Duration::from_millis(500));
    assert!(!alive(first), "the replaced renderer was closed");
    // Dropping the browser side kills the rest (job object: kill on close).
    drop(loader);
    std::thread::sleep(Duration::from_millis(500));
    assert!(!alive(second), "renderers don't outlive the browser");
}

#[test]
#[cfg(windows)]
fn a_hung_renderer_is_reported_then_killed() {
    let mut loader = process_loader();
    let tab = TabId(3);
    let pid = hung_page(&mut loader, tab);
    assert!(alive(pid), "only reported so far");
    let by_user = wait(&mut loader, |e| match e {
        LoadEvent::Hung { tab: t, by_user, .. } if *t == tab => Some(*by_user),
        _ => None,
    });
    assert!(!by_user, "stopped by the watchdog");
    assert_eq!(loader.renderer_pid(tab), None, "the loader dropped the renderer");
    std::thread::sleep(Duration::from_millis(500));
    assert!(!alive(pid), "the hung process was killed");
}

#[test]
#[cfg(windows)]
fn the_user_can_wait_for_or_stop_a_hung_page() {
    let mut loader = process_loader();
    let tab = TabId(4);
    let pid = hung_page(&mut loader, tab);
    // Wait: the report is withdrawn and the clocks restart, so it's reported again later.
    loader.wait_for(tab);
    wait(&mut loader, |e| matches!(e, LoadEvent::Unresponsive { unresponsive: false, .. }).then_some(()));
    wait(&mut loader, |e| matches!(e, LoadEvent::Unresponsive { unresponsive: true, .. }).then_some(()));
    // Stop: ended at once, before the watchdog would have.
    loader.stop(tab);
    let by_user = wait(&mut loader, |e| match e {
        LoadEvent::Hung { by_user, .. } => Some(*by_user),
        _ => None,
    });
    assert!(by_user);
    std::thread::sleep(Duration::from_millis(500));
    assert!(!alive(pid));
}

#[test]
#[cfg(windows)]
fn a_page_compiling_a_big_script_is_left_alone() {
    let _serial = TIMING.lock().unwrap_or_else(|e| e.into_inner());
    let mut loader = process_loader();
    loader.set_watchdog(fast_watchdog());
    let tab = TabId(6);
    // A bundle-sized script: parsing and compiling it takes longer than the 600 ms
    // threshold, but the parser always ends, so the page isn't hung. Everything else
    // the page does counts as silence, and has to stay far below the threshold on slow
    // machines too: the code never runs, is slow to compile for its size (5 MB), and
    // isn't in the document, which is copied to the browser.
    let page = r#"<p id=n>0</p><script>
        const code = "if (window.never) {" + "[a]=b;".repeat(800000) + "} document.getElementById('n').textContent = 10;";
        const s = document.createElement("script");
        s.src = URL.createObjectURL(new Blob([code]));
        document.body.append(s);
    </script>"#;
    loader.start(tab, 1, data_url(page), MediaContext::default());
    let (mut loaded, mut ran) = (None, None);
    let until = Instant::now() + Duration::from_secs(60);
    while Instant::now() < until && ran.is_none() {
        for e in loader.drain() {
            assert!(!matches!(e, LoadEvent::Unresponsive { .. } | LoadEvent::Hung { .. }), "false alarm: {e:?}");
            match e {
                LoadEvent::Done { result: Ok(_), .. } => loaded = Some(Instant::now()),
                LoadEvent::Updated { page, .. } if page.document.text_content(by_id(&page.document, "n")) == "10" => {
                    ran = Some(Instant::now());
                }
                _ => {}
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let took = ran.expect("the script ran") - loaded.expect("the page loaded");
    assert!(took > Duration::from_millis(700), "the script must outlast the threshold for this test to mean anything ({took:?})");
}

#[test]
fn workers_run_in_a_sandboxed_renderer() {
    // A blob worker on its own thread of the renderer process, importScripts through
    // the broker (FromPage::LoadScriptSync), and a message back to the page.
    let mut loader = process_loader();
    let tab = TabId(7);
    let page = r#"<p id=n>0</p><script>
        const src = "importScripts('data:text/javascript,self.lib%3D(x)%3D%3Ex*2'); onmessage = (e) => postMessage(lib(e.data) + ':' + crypto.getRandomValues(new Uint8Array(4)).length);";
        const w = new Worker(URL.createObjectURL(new Blob([src])));
        w.onmessage = (e) => { document.getElementById('n').textContent = e.data; };
        w.onerror = (e) => { document.getElementById('n').textContent = 'error: ' + e.message; };
        w.postMessage(21);
    </script>"#;
    loader.start(tab, 1, data_url(page), MediaContext::default());
    let text = wait(&mut loader, |e| match e {
        LoadEvent::Updated { page, .. } => {
            let t = page.document.text_content(by_id(&page.document, "n"));
            (t != "0").then_some(t)
        }
        _ => None,
    });
    assert_eq!(text, "42:4");
}

#[test]
#[cfg(windows)]
fn a_busy_but_live_page_is_left_alone() {
    let _serial = TIMING.lock().unwrap_or_else(|e| e.into_inner());
    let mut loader = process_loader();
    loader.set_watchdog(fast_watchdog());
    let tab = TabId(5);
    // Each timer blocks for 200 ms, well under the 600 ms threshold, then yields.
    let busy = "<p id=n>0</p><script>let n = 0; setInterval(() => { const t = Date.now(); while (Date.now() - t < 200) {} document.getElementById('n').textContent = ++n; }, 10)</script>";
    loader.start(tab, 1, data_url(busy), MediaContext::default());
    wait(&mut loader, |e| matches!(e, LoadEvent::Done { result: Ok(_), .. }).then_some(()));
    let pid = loader.renderer_pid(tab).unwrap();
    let until = Instant::now() + Duration::from_secs(3);
    let mut updates = 0;
    while Instant::now() < until {
        for e in loader.drain() {
            assert!(!matches!(e, LoadEvent::Unresponsive { .. } | LoadEvent::Hung { .. }), "false alarm: {e:?}");
            updates += matches!(e, LoadEvent::Updated { .. }) as u32;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(updates > 3, "the page kept running ({updates} updates)");
    assert!(alive(pid));
}

#[test]
fn modules_load_in_a_renderer_process() {
    let mut loader = process_loader();
    let tab = TabId(1);
    let html = "<title>t</title>
         <script type=module>
           import { v } from 'data:text/javascript,export const v = 7';
           const m = await import('data:text/javascript,export default 9');
           document.title = 'm' + v + m.default;
         </script>";
    loader.start(tab, 1, data_url(html), MediaContext::default());
    let title = wait(&mut loader, |e| match e {
        LoadEvent::Updated { page, .. } if page.title.as_deref() != Some("t") => page.title.clone(),
        _ => None,
    });
    assert_eq!(title, "m79");
}

/// A packed font is unpacked there too, and one that is none does no harm.
#[test]
fn web_fonts_are_unpacked_in_the_sandboxed_renderer() {
    let table = [7u8; 54];
    let mut woff = b"wOFF\0\x01\0\0".to_vec();
    woff.extend([118u32.to_be_bytes(), [0, 1, 0, 0], 84u32.to_be_bytes(), [0; 4], [0; 4], [0; 4], [0; 4], [0; 4], [0; 4]].concat());
    woff.extend([*b"head", 64u32.to_be_bytes(), 54u32.to_be_bytes(), 54u32.to_be_bytes(), [0; 4]].concat());
    woff.extend(table);
    let url = |b: &[u8]| b.iter().map(|b| format!("%{b:02x}")).collect::<String>();
    let html = format!(
        "<style>@font-face {{ font-family: Bad; src: url('data:font/woff2,{}') }} @font-face {{ font-family: Good; src: url('data:font/woff,{}') }}</style><title>t</title><p style='font-family: Bad, Good'>x",
        url(b"wOF2 and then nothing"),
        url(&woff)
    );
    let mut loader = process_loader();
    let tab = TabId(1);
    loader.start(tab, 1, data_url(&html), MediaContext::default());
    let page = wait(&mut loader, |ev| match ev {
        LoadEvent::Done { result: Ok(p), .. } => Some(p.clone()),
        _ => None,
    });
    wait(&mut loader, |_| (!page.fonts.are_coming()).then_some(()));
    let all = page.fonts.all();
    assert_eq!(all.iter().map(|f| &*f.face.family).collect::<Vec<_>>(), ["Good"]);
    assert!(all[0].data.starts_with(&[0, 1, 0, 0]) && all[0].data.windows(54).any(|w| w == table));
}

#[test]
fn canvas_bitmaps_reach_the_browser_from_a_sandboxed_renderer() {
    let mut loader = process_loader();
    let tab = TabId(1);
    let html = "<canvas id=c width=60 height=30></canvas><script>
        const x = document.getElementById('c').getContext('2d');
        x.font = '24px sans-serif'; x.textBaseline = 'top'; x.fillText('Hi', 2, 2);
      </script>";
    loader.start(tab, 1, data_url(html), MediaContext::default());
    let page = wait(&mut loader, |e| match e {
        LoadEvent::Done { result: Ok(p), .. } => Some(p.clone()),
        _ => None,
    });
    let c = by_id(&page.document, "c");
    let key = oxide_core::image::canvas_key(c);
    let img = wait(&mut loader, |e| match e {
        LoadEvent::ImagesUpdated { .. } => page.images.get(&key),
        _ => None,
    });
    assert_eq!((img.raster_width, img.raster_height), (60, 30));
    // Text was drawn from system fonts, read inside the sandbox.
    let inked = img.pixels.chunks(4).filter(|p| p[3] > 0).count();
    assert!(inked > 20, "only {inked} pixels drawn");
}

/// Databases, caches and responses in parts, from pages and module workers in sandboxed
/// processes: two windows of one profile, each with processes of its own.
#[test]
fn what_sites_keep_goes_through_the_browser() {
    use std::io::{BufRead, BufReader, Write};
    const WORKER: &str = "import { KEY } from '/key.js';
        const big = await (await fetch('/big')).arrayBuffer();
        const r = indexedDB.open('d', 1);
        r.onupgradeneeded = () => r.result.createObjectStore('s');
        r.onsuccess = () => {
            const t = r.result.transaction('s', 'readwrite');
            t.objectStore('s').put({ big, from: 'worker' }, KEY);
            t.oncomplete = async () => {
                await (await caches.open('c')).add('/big');
                r.result.close();
                postMessage(big.byteLength);
            };
        };";
    const WRITES: &str = "<!doctype html><title>t</title><script>
        const w = new Worker('/w.js', { type: 'module' });
        w.onmessage = (e) => { document.title = 'wrote ' + e.data; };
        w.onerror = (e) => { document.title = 'error ' + e.message; };
        </script>";
    const READS: &str = "<!doctype html><title>t</title><script>(async () => {
        const r = indexedDB.open('d');
        const db = await new Promise((a, b) => { r.onsuccess = () => a(r.result); r.onerror = () => b(r.error); });
        const g = db.transaction('s').objectStore('s').get('key');
        const v = await new Promise((a) => { g.onsuccess = () => a(g.result); });
        let n = 0;
        const body = (await caches.match('/big')).body.getReader();
        for (let p; !(p = await body.read()).done;) n += p.value.length;
        document.title = ['read', v.from, new Uint8Array(v.big)[2999999], n].join(' ');
        })().catch((e) => { document.title = 'read ' + e; });</script>";
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
    std::thread::spawn(move || {
        for mut s in listener.incoming().flatten() {
            std::thread::spawn(move || {
                let mut lines = BufReader::new(s.try_clone().unwrap()).lines().map_while(Result::ok);
                let path = lines.next().unwrap_or_default().split(' ').nth(1).unwrap_or_default().to_string();
                lines.take_while(|l| !l.is_empty()).for_each(drop);
                let (mime, body): (_, Vec<u8>) = match &*path {
                    "/w.js" => ("text/javascript", WORKER.into()),
                    "/key.js" => ("text/javascript", "export const KEY = 'key';".into()),
                    "/big" => ("application/octet-stream", vec![7; 3_000_000]),
                    "/writes" => ("text/html", WRITES.into()),
                    _ => ("text/html", READS.into()),
                };
                let head =
                    format!("HTTP/1.1 200 OK\r\ncontent-type: {mime}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n", body.len());
                let _ = s.write_all(head.as_bytes()).and_then(|()| s.write_all(&body));
            });
        }
    });
    let home = std::env::temp_dir().join(format!("oxide-kept-{}", std::process::id()));
    std::fs::create_dir_all(&home).unwrap();
    let window = || {
        let mut l = Loader::with_profile(oxide_net::HttpsMode::Permissive, Arc::new(|| {}), Some(&home)).unwrap();
        l.set_renderer(RendererMode::Process { exe: env!("CARGO_BIN_EXE_oxide").into() });
        l
    };
    let title = |l: &mut Loader, path: &str| {
        l.start(TabId(1), 1, base.join(path).unwrap(), MediaContext::default());
        wait(l, |e| match e {
            LoadEvent::Updated { page, .. } => page.title.clone().filter(|t| t != "t"),
            _ => None,
        })
    };
    let (mut a, mut b) = (window(), window());
    assert_eq!(title(&mut a, "/writes"), "wrote 3000000");
    assert_eq!(title(&mut b, "/reads"), "read worker 7 3000000");
    drop((a, b));
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn a_script_that_comes_late_is_run_in_a_renderer_process() {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}/", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut c in listener.incoming().flatten() {
            std::thread::spawn(move || {
                let mut buf = [0; 4096];
                let n = c.read(&mut buf).unwrap_or(0);
                let slow = buf[..n].starts_with(b"GET /slow.js");
                let (kind, body) = if slow {
                    std::thread::sleep(Duration::from_millis(700));
                    ("text/javascript", "document.title += 'late'")
                } else {
                    ("text/html", "<body><script>document.title = 'first '</script><script src=/slow.js></script>")
                };
                let len = body.len();
                let _ = write!(c, "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n{body}");
            });
        }
    });
    let mut loader = Loader::new(oxide_net::HttpsMode::Permissive, Arc::new(|| {})).unwrap();
    loader.set_renderer(RendererMode::Process { exe: env!("CARGO_BIN_EXE_oxide").into() });
    let tab = TabId(1);
    loader.start(tab, 1, Url::parse(&origin).unwrap(), MediaContext::default());
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut title = None;
    while title.as_deref() != Some("firstlate") {
        assert!(Instant::now() < deadline, "timed out at {title:?}");
        for ev in loader.drain() {
            if let LoadEvent::Updated { page, .. } = ev {
                title = page.title.clone();
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}
