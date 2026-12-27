//! What sites keep, and what their workers do, through whole pages: served by a small
//! server, run by the real loader, with a profile on the disk.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use oxide_core::TabId;
use oxide_core::loader::{LoadEvent, Loader};
use oxide_css::media::MediaContext;
use oxide_net::{CookiePolicy, HttpsMode};
use url::Url;

/// A folder that goes with the test.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!("oxide-keeps-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Serves `files` (path, type, text), and:
/// - `/slow`: three parts, each a while after the last;
/// - `/endless`: parts until the other end goes. How many bytes it took is counted.
struct Server {
    base: Url,
    taken: Arc<AtomicUsize>,
}

fn serve(files: &'static [(&'static str, &'static str, &'static str)]) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
    let taken = Arc::new(AtomicUsize::new(0));
    let count = taken.clone();
    std::thread::spawn(move || {
        for s in listener.incoming().flatten() {
            let count = count.clone();
            std::thread::spawn(move || answer(s, files, &count));
        }
    });
    Server { base, taken }
}

fn answer(mut s: TcpStream, files: &[(&str, &str, &str)], taken: &AtomicUsize) -> Option<()> {
    let mut lines = BufReader::new(s.try_clone().ok()?).lines();
    let first = lines.next()?.ok()?;
    let mut length = 0;
    while let Some(Ok(l)) = lines.next()
        && !l.is_empty()
    {
        if let Some(n) = l.to_ascii_lowercase().strip_prefix("content-length:") {
            length = n.trim().parse().unwrap_or(0);
        }
    }
    let _ = length;
    let path = first.split(' ').nth(1)?.split('?').next()?.to_string();
    let mut chunk = |b: &[u8]| {
        let part = [format!("{:x}\r\n", b.len()).as_bytes(), b, b"\r\n"].concat();
        s.write_all(&part).and_then(|()| s.flush()).ok()
    };
    let head = |mime: &str| format!("HTTP/1.1 200 OK\r\ncontent-type: {mime}\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n");
    match path.as_str() {
        "/slow" => {
            // (The head goes by itself.)
            s.write_all(head("text/plain").as_bytes()).ok()?;
            let mut chunk = |b: &[u8]| s.write_all(&[format!("{:x}\r\n", b.len()).as_bytes(), b, b"\r\n"].concat()).ok();
            for part in ["one ", "two ", "three"] {
                std::thread::sleep(Duration::from_millis(150));
                chunk(part.as_bytes())?;
            }
            chunk(b"")
        }
        "/endless" => {
            s.write_all(head("text/plain").as_bytes()).ok()?;
            let part = vec![b'x'; 64 << 10];
            loop {
                s.write_all(&[format!("{:x}\r\n", part.len()).as_bytes(), &part[..], b"\r\n"].concat()).ok()?;
                taken.fetch_add(part.len(), Ordering::SeqCst);
            }
        }
        // Sends whoever asks to the address that follows.
        path if path.starts_with("/to/") => {
            let to = &path[4..];
            s.write_all(format!("HTTP/1.1 302 Found\r\nlocation: {to}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n").as_bytes()).ok()
        }
        // More than a page gets before it takes some of it.
        "/much" => {
            let head = "HTTP/1.1 200 OK\r\ncontent-type: text/plain\r\ncontent-length: 20000000\r\nconnection: close\r\n\r\n";
            s.write_all(head.as_bytes()).and_then(|()| s.write_all(&vec![b'x'; 20_000_000])).ok()
        }
        path => {
            let Some((_, mime, text)) = files.iter().find(|(p, ..)| *p == path) else {
                return s.write_all(b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n").ok();
            };
            let _ = &mut chunk;
            let head = format!("HTTP/1.1 200 OK\r\ncontent-type: {mime}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n", text.len());
            s.write_all(head.as_bytes()).and_then(|()| s.write_all(text.as_bytes())).ok()
        }
    }
}

const LIB: &str = "
    const done = (x) => { document.title = 'done:' + x; };
    const fail = (e) => done('failed: ' + (e && e.name) + ' ' + (e && e.message));
    addEventListener('unhandledrejection', (e) => fail(e.reason));
    addEventListener('error', (e) => { if (!window.quiet) done('error: ' + e.message); });
    const ask = (r) => new Promise((a, b) => { r.onsuccess = () => a(r.result); r.onerror = () => b(r.error); });
    const over = (t) => new Promise((a, b) => { t.oncomplete = () => a(); t.onabort = () => b(t.error); });
    const open = (name, version, make) => { const r = indexedDB.open(name, version); r.onupgradeneeded = (e) => make?.(r.result, e); return ask(r); };
";

struct Window {
    loader: Loader,
    nav: u64,
}

impl Window {
    fn new(profile: Option<&Scratch>) -> Self {
        let loader = Loader::with_profile(HttpsMode::Permissive, Arc::new(|| {}), profile.map(|p| p.0.as_path())).unwrap();
        Self { loader, nav: 0 }
    }

    fn go(&mut self, url: Url) {
        self.nav += 1;
        self.loader.start(TabId(1), self.nav, url, MediaContext::default());
    }

    /// The page's title once it is `done`.
    fn hear(&mut self) -> String {
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            for e in self.loader.drain() {
                match e {
                    LoadEvent::Updated { nav, page, .. } if nav == self.nav => {
                        if let Some(t) = page.title.as_deref().and_then(|t| t.strip_prefix("done:")) {
                            return t.to_string();
                        }
                    }
                    LoadEvent::Done { result: Err(e), .. } => panic!("no page: {e}"),
                    LoadEvent::Crashed { reason, .. } => panic!("crashed: {reason}"),
                    _ => {}
                }
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("the page wasn't done in time");
    }

    fn run(&mut self, s: &Server, path: &str) -> String {
        self.go(s.base.join(path).unwrap());
        self.hear()
    }
}

macro_rules! page {
    ($path:literal, $($script:tt)*) => {
        ($path, "text/html", concat!("<!doctype html><script src=/lib.js></script><script>", $($script)*, "</script>"))
    };
}
const LIB_JS: (&str, &str, &str) = ("/lib.js", "text/javascript", LIB);

#[test]
fn databases_outlive_the_page_and_the_browser() {
    const FILES: &[(&str, &str, &str)] = &[
        LIB_JS,
        page!(
            "/write",
            "(async () => {
                const db = await open('notes', 2, (db, e) => {
                    const s = db.createObjectStore('notes', { keyPath: 'id', autoIncrement: true });
                    s.createIndex('tag', 'tags', { multiEntry: true });
                    s.createIndex('title', 'title', { unique: true });
                });
                const t = db.transaction('notes', 'readwrite'), s = t.objectStore('notes');
                s.add({ title: 'a', tags: ['x', 'y'], at: new Date(5), body: new Blob(['héllo'], { type: 'text/plain' }), n: new Uint16Array([1, 2, 3]) });
                s.add({ title: 'b', tags: ['y'], map: new Map([[1, { deep: [undefined, NaN, 10n] }]]) });
                await over(t);
                // The same title twice: nothing of the transaction stays.
                const u = db.transaction('notes', 'readwrite');
                u.objectStore('notes').put({ title: 'c', tags: [] });
                u.objectStore('notes').add({ title: 'a', tags: [] });
                done(await over(u).then(() => 'committed', (e) => e.name));
            })().catch(fail);"
        ),
        page!(
            "/read",
            "(async () => {
                const db = await open('notes'), out = [db.version, [...db.objectStoreNames]];
                const s = db.transaction('notes').objectStore('notes');
                const all = await ask(s.getAll());
                out.push(all.length, all[0].id, all[0].at.getTime(), await all[0].body.text(), all[0].body.type, all[0].n.join('-'));
                out.push(Number.isNaN(all[1].map.get(1).deep[1]), typeof all[1].map.get(1).deep[2]);
                out.push(await ask(s.index('tag').count('y')), (await ask(s.index('title').getAllKeys(IDBKeyRange.lowerBound('b')))).join());
                const seen = [];
                await new Promise((ok) => { s.index('tag').openCursor(null, 'prev').onsuccess = (e) => {
                    const c = e.target.result; if (!c) return ok(); seen.push(c.key + c.primaryKey); c.continue(); }; });
                out.push(seen.join('+'), JSON.stringify(await indexedDB.databases()));
                const { usage, quota } = await navigator.storage.estimate();
                out.push(usage > 0 && quota > usage);
                done(out.join('|'));
            })().catch(fail);"
        ),
        page!("/names", "indexedDB.databases().then((l) => done(l.length + '/' + localStorage.length)).catch(fail)"),
        page!("/local", "localStorage.a = 1; done('ok')"),
    ];
    let (server, profile) = (serve(FILES), Scratch::new());
    let want = "2|notes|2|1|5|héllo|text/plain|1-2-3|true|bigint|2|2|y2+y1+x1|[{\"name\":\"notes\",\"version\":2}]|true";
    let mut w = Window::new(Some(&profile));
    assert_eq!(w.run(&server, "/write"), "ConstraintError");
    assert_eq!(w.run(&server, "/read"), want);
    // Another window has the same.
    let mut other = Window::new(Some(&profile));
    assert_eq!(other.run(&server, "/read"), want);
    drop((w, other));
    let mut w = Window::new(Some(&profile));
    assert_eq!(w.run(&server, "/read"), want);
    assert_eq!(w.run(&server, "/local"), "ok");
    assert_eq!(w.run(&server, "/names"), "1/1");
    // And nothing is left once it is cleared, on the disk either.
    w.loader.clear_site_data();
    assert_eq!(w.run(&server, "/names"), "0/0");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let dir = std::fs::read_dir(profile.0.join("Site Data")).unwrap();
        let left: Vec<String> = dir.map(|f| f.unwrap().file_name().into_string().unwrap()).filter(|n| !n.starts_with("index.db")).collect();
        if left.is_empty() {
            break;
        }
        assert!(Instant::now() < deadline, "{left:?}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn transactions_live_as_long_as_they_have_requests() {
    const FILES: &[(&str, &str, &str)] = &[
        LIB_JS,
        page!(
            "/",
            "(async () => {
                const log = [];
                const db = await open('t', 1, (db) => { db.createObjectStore('s'); });
                const t = db.transaction('s', 'readwrite'), s = t.objectStore('s');
                t.oncomplete = () => log.push('complete');
                await ask(s.put(1, 'a'));
                await Promise.resolve();
                await ask(s.put(2, 'b'));
                log.push('still');
                await new Promise((r) => setTimeout(r, 30));
                try { s.put(3, 'c'); } catch (e) { log.push(e.name); }
                // Later ones wait for those before them, and see what they did.
                const one = db.transaction('s', 'readwrite'), two = db.transaction('s');
                one.objectStore('s').put('new', 'a');
                log.push(await ask(two.objectStore('s').get('a')));
                // A handler that throws ends its transaction, an error that is handled doesn't.
                const three = db.transaction('s', 'readwrite');
                const r = three.objectStore('s').add(0, 'a');
                r.onerror = (e) => { log.push(e.target.error.name); e.preventDefault(); three.objectStore('s').put(0, 'd'); };
                await over(three);
                const four = db.transaction('s', 'readwrite');
                window.quiet = true;
                four.objectStore('s').put(9, 'a').onsuccess = () => { throw new Error('no'); };
                log.push(await over(four).then(() => 'kept', (e) => e.name));
                const end = db.transaction('s');
                log.push(JSON.stringify(await ask(end.objectStore('s').getAll())));
                // Another version closes this one, which hears of it.
                db.onversionchange = (e) => { log.push(e.oldVersion + '>' + e.newVersion); db.close(); };
                const next = await open('t', 3, (db, e) => { e.target.transaction.objectStore('s').name = 'z'; db.createObjectStore('y'); });
                log.push([...next.objectStoreNames].join());
                next.close();
                log.push(await ask(indexedDB.deleteDatabase('t')) === undefined);
                done(log.join('|'));
            })().catch(fail);"
        ),
    ];
    let mut w = Window::new(None);
    assert_eq!(
        w.run(&serve(FILES), "/"),
        "still|complete|TransactionInactiveError|new|ConstraintError|AbortError|[\"new\",2,0]|1>3|y,z|true"
    );
}

const WORKER: &str = "
    const ask = (r) => new Promise((a, b) => { r.onsuccess = () => a(r.result); r.onerror = () => b(r.error); });
    onmessage = async ({ data }) => {
        const out = [];
        try {
            const res = await fetch('/data.json');
            out.push(res.status, (await res.json()).n);
            const x = new XMLHttpRequest();
            x.open('GET', '/data.json', false);
            x.send();
            out.push(x.status, x.responseText.length);
            x.open('GET', '/data.json');
            x.responseType = 'json';
            out.push(await new Promise((ok) => { x.onload = () => ok(x.response.n); x.send(); }));
            const r = indexedDB.open('w', 1);
            r.onupgradeneeded = () => r.result.createObjectStore('s');
            const db = await ask(r);
            await ask(db.transaction('s', 'readwrite').objectStore('s').put(data, 'buffer'));
            const got = await ask(db.transaction('s').objectStore('s').get('buffer'));
            out.push(got.byteLength);
            postMessage({ out: out.join(), back: data }, [data]);
            out.push(data.byteLength);
            postMessage({ out: out.join() });
        } catch (e) { postMessage({ out: 'failed ' + e.name + ': ' + e.message + ' after ' + out }); }
    };
";

#[test]
fn workers_load_and_keep_data() {
    const FILES: &[(&str, &str, &str)] = &[
        LIB_JS,
        ("/w.js", "text/javascript", WORKER),
        ("/data.json", "application/json", "{\"n\": 41}"),
        ("/m/main.js", "text/javascript", "import { n } from './part.js'; import('./late.js').then((m) => postMessage(n + m.default + typeof importScripts + location.pathname));"),
        ("/m/part.js", "text/javascript", "const r = await fetch('/data.json'); export const n = (await r.json()).n;"),
        ("/m/late.js", "text/javascript", "export default 'late'"),
        page!(
            "/",
            "(async () => {
                const w = new Worker('/w.js'), b = new ArrayBuffer(3e6), log = [];
                const got = new Promise((ok) => { w.onmessage = (e) => { log.push(e.data.out, e.data.back?.byteLength); if (log.length === 4) ok(); }; });
                w.postMessage(b, [b]);
                log.unshift();
                const moved = b.byteLength;
                await got;
                const m = new Worker('/m/main.js', { type: 'module' });
                log.push(await new Promise((ok, no) => { m.onmessage = (e) => ok(e.data); m.onerror = no; }));
                const bad = new Worker('/m/none.js', { type: 'module' });
                log.push(await new Promise((ok) => { bad.onerror = (e) => ok(e.type); }));
                const db = await open('w');
                log.push((await ask(db.transaction('s').objectStore('s').get('buffer'))).byteLength);
                done(moved + '|' + log.join('|'));
            })().catch(fail);"
        ),
    ];
    let mut w = Window::new(None);
    assert_eq!(
        w.run(&serve(FILES), "/"),
        "0|200,41,200,9,41,3000000|3000000|200,41,200,9,41,3000000,0||41latefunction/m/main.js|error|3000000"
    );
}

#[test]
fn responses_come_in_parts_and_no_faster_than_they_are_used() {
    const FILES: &[(&str, &str, &str)] = &[
        LIB_JS,
        page!(
            "/",
            "(async () => {
                const parts = [], t = performance.now();
                const res = await fetch('/slow');
                const head = performance.now() - t;
                for await (const p of res.body) parts.push(new TextDecoder().decode(p));
                const all = performance.now() - t;
                const c = new AbortController();
                const endless = await fetch('/endless', { signal: c.signal });
                await new Promise((r) => setTimeout(r, 700));
                const r = endless.body.getReader();
                const first = (await r.read()).value.length > 0;
                c.abort();
                const e = await r.read().catch((e) => e.name);
                done([parts.join('+'), all - head > 250, first, e].join('|'));
            })().catch(fail);"
        ),
    ];
    let (mut w, s) = (Window::new(None), serve(FILES));
    assert_eq!(w.run(&s, "/"), "one +two +three|true|true|AbortError");
    let taken = s.taken.load(Ordering::SeqCst);
    assert!(taken < 24 << 20, "{taken} bytes went to a page that didn't take them");
    std::thread::sleep(Duration::from_millis(100));
    assert!(s.taken.load(Ordering::SeqCst) <= taken + (1 << 20), "it goes on after the page is done with it");
}

#[test]
fn caches_keep_responses() {
    const FILES: &[(&str, &str, &str)] = &[
        LIB_JS,
        ("/data.json", "application/json", "{\"n\": 41}"),
        ("/w.js", "text/javascript", "caches.open('v1').then(async (c) => postMessage((await (await c.match('/made')).text()) + (await caches.keys())))"),
        page!(
            "/",
            "(async () => {
                const c = await caches.open('v1'), out = [];
                await c.add('/data.json?a=1');
                await c.put('/made', new Response('by hand', { status: 201, headers: { 'x-a': 'b' } }));
                await c.put('/made', new Response('again'));
                out.push((await c.keys()).map((r) => new URL(r.url).pathname).join());
                const m = await caches.match('/data.json?a=1');
                out.push(m.status, (await m.json()).n, m.type, await c.match('/data.json') === undefined, !!(await c.match('/data.json', { ignoreSearch: true })));
                out.push(await c.add('/missing').catch((e) => e.name), await c.delete('/data.json?a=1'), (await c.matchAll()).length);
                out.push(await caches.has('v1'), await caches.has('v2'), JSON.stringify(await indexedDB.databases()));
                const w = new Worker('/w.js');
                out.push(await new Promise((ok) => { w.onmessage = (e) => ok(e.data); }));
                out.push(await caches.delete('v1'), (await caches.keys()).length);
                done(out.join('|'));
            })().catch(fail);"
        ),
    ];
    let mut w = Window::new(None);
    assert_eq!(w.run(&serve(FILES), "/"), "/data.json,/made|200|41|basic|true|true|TypeError|true|1|true|false|[]|againv1|true|0");
}

/// "Block all cookies" goes for everything a site could be known by.
#[test]
fn who_may_have_no_cookies_keeps_nothing() {
    const FILES: &[(&str, &str, &str)] = &[
        LIB_JS,
        ("/w.js", "text/javascript", "try { indexedDB.open('x'); postMessage('opens'); } catch (e) { postMessage(e.name); }"),
        page!(
            "/",
            "(async () => {
                const out = [], no = (f) => { try { f(); return 'may'; } catch (e) { return e.name; } };
                out.push(no(() => localStorage.length), no(() => indexedDB.open('x')), await caches.open('x').then(() => 'may', (e) => e.name));
                sessionStorage.a = 1;
                const w = new Worker('/w.js');
                out.push(sessionStorage.a, await new Promise((ok) => { w.onmessage = (e) => ok(e.data); }));
                done(out.join('|'));
            })().catch(fail);"
        ),
    ];
    let (mut w, s) = (Window::new(None), serve(FILES));
    w.loader.set_policy(oxide_net::Policy { https: HttpsMode::Permissive, cookies: CookiePolicy::None, ..Default::default() });
    assert_eq!(w.run(&s, "/"), "SecurityError|SecurityError|SecurityError|1|SecurityError");
    w.loader.set_policy(oxide_net::Policy { https: HttpsMode::Permissive, ..Default::default() });
    assert_eq!(w.run(&s, "/"), "may|may|may|1|opens");
}

/// A server that sends back what it gets. Its port.
fn echo() -> u16 {
    use futures_util::{SinkExt, StreamExt};
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async move {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            tx.send(listener.local_addr().unwrap().port()).unwrap();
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
    });
    rx.recv().unwrap()
}

#[test]
fn sockets_tell_what_waits_in_pages_and_workers() {
    const FILES: &[(&str, &str, &str)] = &[
        LIB_JS,
        (
            "/talk.js",
            "text/javascript",
            "self.talk = (port) => new Promise((ok) => {
                const ws = new WebSocket('ws://127.0.0.1:' + port + '/'), out = [ws.bufferedAmount];
                ws.binaryType = 'arraybuffer';
                ws.onopen = () => {
                    ws.send('h\\u00e9');
                    out.push(ws.bufferedAmount);
                    ws.send(new Uint8Array(500000));
                    out.push(ws.bufferedAmount);
                };
                ws.onmessage = (e) => {
                    out.push(typeof e.data === 'string' ? e.data : e.data.byteLength);
                    // All of it has left: what was sent last is back.
                    if (typeof e.data !== 'string') { out.push(ws.bufferedAmount); ws.close(); }
                };
                ws.onclose = (e) => { ws.send('late'); ok(out.concat(e.code, ws.bufferedAmount).join()); };
             });",
        ),
        ("/w.js", "text/javascript", "importScripts('/talk.js'); onmessage = (e) => talk(e.data).then(postMessage);"),
        (
            "/",
            "text/html",
            "<!doctype html><script src=/lib.js></script><script src=/talk.js></script><script>
                (async () => {
                    const port = location.search.slice(1), w = new Worker('/w.js');
                    const there = new Promise((a, b) => { w.onmessage = (e) => a(e.data); w.onerror = (e) => b(new Error(e.message)); });
                    w.postMessage(port);
                    done(await talk(port) + ' ' + await there);
                })().catch(fail);
             </script>",
        ),
    ];
    let (mut w, s) = (Window::new(None), serve(FILES));
    let each = "0,3,500003,h\u{e9},500000,0,1005,4";
    assert_eq!(w.run(&s, &format!("/?{}", echo())), format!("{each} {each}"));
}

/// Two windows of one profile, each with a loader of its own.
#[test]
fn windows_share_what_a_site_keeps_and_lose_it_together() {
    const FILES: &[(&str, &str, &str)] = &[
        LIB_JS,
        page!(
            "/holds",
            "(async () => {
                const db = await open('d', 1, (db) => db.createObjectStore('s').put('from the first', 1));
                document.title = 'holds';
                db.onversionchange = (e) => { db.close(); done('let go for ' + e.newVersion); };
            })().catch(fail);"
        ),
        page!(
            "/takes",
            "(async () => {
                const db = await open('d', 2, (db) => db.createObjectStore('t'));
                done(await ask(db.transaction('s').objectStore('s').get(1)));
            })().catch(fail);"
        ),
        page!(
            "/stays",
            "(async () => {
                localStorage.a = 1;
                await (await caches.open('c')).put('/x', new Response('kept'));
                const db = await open('d');
                document.title = 'stays ' + db.version;
                db.onclose = async () => done('closed ' + (await indexedDB.databases()).length + ' ' + (await caches.keys()).length + ' ' + localStorage.length);
            })().catch(fail);"
        ),
    ];
    let (home, s) = (Scratch::new(), serve(FILES));
    let (mut a, mut b) = (Window::new(Some(&home)), Window::new(Some(&home)));
    let titled = |w: &mut Window, title: &str| {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let is = |e| matches!(e, LoadEvent::Updated { nav, page, .. } if nav == w.nav && page.title.as_deref() == Some(title));
            if w.loader.drain().into_iter().any(is) {
                return;
            }
            assert!(Instant::now() < deadline, "no {title}");
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    a.go(s.base.join("/holds").unwrap());
    titled(&mut a, "holds");
    assert_eq!(b.run(&s, "/takes"), "from the first");
    assert_eq!(a.hear(), "let go for 2");
    a.go(s.base.join("/stays").unwrap());
    titled(&mut a, "stays 2");
    // Another site's data isn't touched.
    b.loader.clear_site("example.com");
    a.loader.site_was_cleared("example.com");
    b.loader.clear_site("127.0.0.1");
    a.loader.site_was_cleared("127.0.0.1");
    assert_eq!(a.hear(), "closed 0 0 0");
}

/// Responses nobody reads don't keep the page from asking for more.
#[test]
fn unread_responses_block_nothing() {
    const FILES: &[(&str, &str, &str)] = &[
        LIB_JS,
        ("/small", "text/plain", "small"),
        page!(
            "/",
            "(async () => {
                window.kept = [];
                for (let i = 0; i < 40; i++) fetch('/much').then((r) => kept.push(r));
                done(await (await fetch('/small')).text());
            })().catch(fail);"
        ),
    ];
    let mut w = Window::new(None);
    assert_eq!(w.run(&serve(FILES), "/"), "small");
}

/// A worker has the page's origin, so its script is from there, wherever a server sends it.
#[test]
fn a_worker_begins_with_a_script_of_its_own_site() {
    const FILES: &[(&str, &str, &str)] = &[
        LIB_JS,
        ("/w.js", "text/javascript", "postMessage('runs')"),
        ("/late.js", "text/javascript", "addEventListener('unhandledrejection', (e) => postMessage(e.reason)); Promise.reject('no one hears');"),
        ("/text", "text/plain", "postMessage('runs')"),
        page!(
            "/",
            "(async () => {
                const other = location.search.slice(1), out = [];
                for (const type of ['classic', 'module'])
                    for (const url of ['/to//w.js', '/to/' + other + 'w.js', '/text', '/late.js']) {
                        const w = new Worker(url, { type });
                        out.push(await new Promise((ok) => { w.onmessage = (e) => ok(e.data); w.onerror = (e) => { e.preventDefault?.(); ok('refused'); }; }));
                    }
                done(out.join());
            })().catch(fail);"
        ),
    ];
    let (mut w, s, other) = (Window::new(None), serve(FILES), serve(FILES));
    let each = "runs,refused,refused,no one hears";
    assert_eq!(w.run(&s, &format!("/?{}", other.base)), format!("{each},{each}"));
}

#[test]
fn databases_do_what_the_standard_says_at_the_edges() {
    const FILES: &[(&str, &str, &str)] = &[
        LIB_JS,
        page!(
            "/",
            "(async () => {
                const out = [];
                // Closed while it is made.
                out.push(await open('a', 1, (db) => { db.createObjectStore('s', { keyPath: 'id', autoIncrement: true }); db.close(); }).then(() => 'open', (e) => e.name));
                const db = await open('a', 2), one = db.transaction('s', 'readwrite').objectStore('s');
                // `undefined` is no key: the store makes one up.
                await ask(one.add({ id: undefined, a: 1 }));
                out.push(JSON.stringify(await ask(db.transaction('s').objectStore('s').getAll())));
                // A handler that takes long is still one task.
                const t = db.transaction('s', 'readwrite'), s = t.objectStore('s');
                const other = new Promise((ok) => {
                    s.get(1).onsuccess = () => {
                        setTimeout(() => { try { s.put({ a: 2 }); ok('active'); } catch (e) { ok(e.name); } }, 0);
                        const until = performance.now() + 40;
                        while (performance.now() < until);
                        s.get(1); s.get(1); s.get(1);
                    };
                });
                out.push(await other);
                const r = new Response('text'), { body } = r;
                out.push(await r.text(), body.locked);
                const reader = new ReadableStream().getReader();
                reader.releaseLock();
                out.push(await reader.closed.catch((e) => e.name));
                done(out.join('|'));
            })().catch(fail);"
        ),
    ];
    let mut w = Window::new(None);
    assert_eq!(w.run(&serve(FILES), "/"), "AbortError|[{\"id\":1,\"a\":1}]|TransactionInactiveError|text|true|TypeError");
}
