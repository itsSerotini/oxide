//! Dedicated workers end to end inside one process: real worker threads, scripts served
//! from memory, events pumped into the page like the renderer's loop does.

use std::collections::HashMap;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use url::Url;

use crate::{LogLevel, Runtime, WorkerEvent, WorkerHost};

struct TestHost {
    scripts: HashMap<String, String>,
    events: Mutex<Sender<WorkerEvent>>,
    logs: Mutex<Vec<(LogLevel, String)>>,
}

impl WorkerHost for TestHost {
    fn load_script(&self, url: &Url) -> Result<String, String> {
        self.scripts.get(url.as_str()).cloned().ok_or_else(|| "HTTP 404".to_string())
    }

    fn to_page(&self, event: WorkerEvent) {
        let _ = self.events.lock().unwrap().send(event);
    }

    fn log(&self, level: LogLevel, msg: String) {
        self.logs.lock().unwrap().push((level, msg));
    }
}

struct Page {
    rt: Runtime,
    events: Receiver<WorkerEvent>,
    host: Arc<TestHost>,
}

fn page(scripts: &[(&str, &str)]) -> Page {
    let (tx, events) = channel();
    let host = Arc::new(TestHost {
        scripts: scripts.iter().map(|(u, s)| (u.to_string(), s.to_string())).collect(),
        events: Mutex::new(tx),
        logs: Mutex::default(),
    });
    let mut rt =
        Runtime::new(oxide_html::parse("<body></body>"), Url::parse("https://example.test/app/page.html").unwrap(), (800.0, 600.0));
    rt.set_worker_host(host.clone());
    Page { rt, events, host }
}

impl Page {
    fn run(&mut self, src: &str) {
        self.rt.run_script(None, src, "test");
        let errors: Vec<_> = self.rt.take_console().into_iter().filter(|(l, _)| *l == LogLevel::Error).collect();
        assert!(errors.is_empty(), "uncaught: {errors:?}");
    }

    /// Runs the page's loop (worker events and timers) until `expr` is true.
    fn until(&mut self, expr: &str) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if self.rt.eval(expr).unwrap() == "true" {
                return;
            }
            if let Ok(e) = self.events.recv_timeout(Duration::from_millis(5)) {
                self.rt.worker_event(e);
            }
            self.rt.run_timers(Instant::now());
        }
        let logs = self.host.logs.lock().unwrap().clone();
        panic!("timed out waiting for `{expr}`; worker logs: {logs:?}; page console: {:?}", self.rt.take_console());
    }
}

#[test]
fn messages_go_both_ways_as_structured_clones() {
    let worker = r#"
        onmessage = (e) => {
            const d = e.data;
            postMessage({
                kind: typeof d,
                map: d.m instanceof Map && d.m.get('k'),
                set: d.s instanceof Set && d.s.has(3),
                date: d.when instanceof Date && d.when.getTime(),
                bytes: d.bytes instanceof Uint8Array ? Array.from(d.bytes) : null,
                cycle: d.self === d,
                nan: Number.isNaN(d.nan),
                negZero: Object.is(d.z, -0),
                undef: 'u' in d && d.u === undefined,
                big: typeof d.big === 'bigint' && d.big === 12345678901234567890n,
                err: d.err instanceof RangeError && d.err.message,
                blob: d.blob instanceof Blob && d.blob.size,
                scope: typeof window + ',' + typeof document + ',' + (self instanceof DedicatedWorkerGlobalScope),
                loc: location.pathname,
                reply: new Uint16Array([1, 65535]),
            });
        };
    "#;
    let mut p = page(&[("https://example.test/app/w.js", worker)]);
    p.run(
        r#"
        window.got = null;
        const w = new Worker('w.js');
        w.onmessage = (e) => { got = e.data; };
        const d = { m: new Map([['k', 'v']]), s: new Set([1, 3]), when: new Date(1000), bytes: new Uint8Array([1, 2, 255]),
                    nan: NaN, z: -0, u: undefined, big: 12345678901234567890n, err: new RangeError('r'), blob: new Blob(['abc']) };
        d.self = d;
        w.postMessage(d);
    "#,
    );
    p.until("got !== null");
    let checks = [
        ("got.kind", "object"),
        ("got.map", "v"),
        ("got.set", "true"),
        ("got.date", "1000"),
        ("got.bytes.join()", "1,2,255"),
        ("got.cycle", "true"),
        ("got.nan", "true"),
        ("got.negZero", "true"),
        ("got.undef", "true"),
        ("got.big", "true"),
        ("got.err", "r"),
        ("got.blob", "3"),
        ("got.scope", "undefined,undefined,true"),
        ("got.loc", "/app/w.js"),
        ("got.reply instanceof Uint16Array && got.reply[1]", "65535"),
    ];
    for (expr, want) in checks {
        assert_eq!(p.rt.eval(expr).unwrap(), want, "{expr}");
    }
}

#[test]
fn import_scripts_runs_cross_origin_classic_scripts() {
    // reCAPTCHA's worker is one line: importScripts() of its bundle on gstatic.com.
    let mut p = page(&[
        ("https://example.test/app/w.js", "importScripts('https://cdn.example.org/lib.js'); postMessage(lib(20));"),
        ("https://cdn.example.org/lib.js", "function lib(x) { return x + 1; }"),
        ("https://example.test/app/bad.js", "try { importScripts('missing.js'); } catch (e) { postMessage(e.name); }"),
    ]);
    p.run("window.a = null; window.b = null; new Worker('w.js').onmessage = (e) => { a = e.data; }; new Worker('bad.js').onmessage = (e) => { b = e.data; };");
    p.until("a !== null && b !== null");
    assert_eq!(p.rt.eval("a + ':' + b").unwrap(), "21:NetworkError");
}

#[test]
fn a_port_transferred_from_a_worker_carries_a_conversation() {
    // reCAPTCHA's handshake: the worker makes a channel, transfers one end with
    // postMessage("recaptcha-setup", [port2]) and both sides talk over the ports.
    let worker = r#"
        const ch = new MessageChannel();
        ch.port1.onmessage = (e) => ch.port1.postMessage('pong:' + e.data);
        postMessage('setup', [ch.port2]);
    "#;
    let mut p = page(&[("https://example.test/app/w.js", worker)]);
    p.run(
        r#"
        window.reply = null; window.setup = null;
        new Worker('w.js').addEventListener('message', (e) => {
            setup = e.data + ':' + e.ports.length + ':' + (e.ports[0] instanceof MessagePort);
            const port = e.ports[0];
            port.onmessage = (m) => { reply = m.data; };
            port.postMessage('ping');
        });
    "#,
    );
    p.until("reply !== null");
    assert_eq!(p.rt.eval("setup + ' ' + reply").unwrap(), "setup:1:true pong:ping");
}

#[test]
fn a_port_transferred_to_a_worker_reaches_it() {
    let worker = "onmessage = (e) => { e.ports[0].postMessage('via port: ' + e.data); };";
    let mut p = page(&[("https://example.test/app/w.js", worker)]);
    p.run(
        r#"
        window.got = null;
        const ch = new MessageChannel();
        ch.port1.onmessage = (e) => { got = e.data; };
        new Worker('w.js').postMessage('hi', [ch.port2]);
    "#,
    );
    p.until("got !== null");
    assert_eq!(p.rt.eval("got").unwrap(), "via port: hi");
}

#[test]
fn blob_workers_timers_and_close() {
    let mut p = page(&[]);
    p.run(
        r#"
        window.got = [];
        const src = "setTimeout(() => {}, 1e30); setTimeout(() => {}, 2 ** 31 - 1); let n = 0; const t = setInterval(() => { postMessage(++n); if (n === 3) { clearInterval(t); setTimeout(() => { postMessage('done'); close(); postMessage('after close is still sent'); }, 5); } }, 1);";
        const w = new Worker(URL.createObjectURL(new Blob([src], { type: 'text/javascript' })));
        w.onmessage = (e) => got.push(e.data);
    "#,
    );
    p.until("got.length >= 5");
    assert_eq!(p.rt.eval("got.join()").unwrap(), "1,2,3,done,after close is still sent");
}

#[test]
fn errors_reach_the_worker_object() {
    let mut p = page(&[
        ("https://example.test/app/throws.js", "setTimeout(() => { throw new TypeError('boom'); }, 0);"),
        (
            "https://example.test/app/handled.js",
            "self.onerror = () => true; setTimeout(() => { throw new Error('quiet'); }, 0); setTimeout(() => postMessage('alive'), 10);",
        ),
    ]);
    p.run(
        r#"
        window.err = null; window.loadErr = null; window.alive = null; window.leaked = false;
        const w = new Worker('throws.js');
        w.onerror = (e) => { err = (e instanceof ErrorEvent) + ':' + e.message; e.preventDefault(); };
        new Worker('missing.js').onerror = (e) => { loadErr = e.type + ':' + (e instanceof ErrorEvent); };
        const h = new Worker('handled.js');
        h.onerror = () => { leaked = true; };
        h.onmessage = (e) => { alive = e.data; };
    "#,
    );
    p.until("err !== null && loadErr !== null && alive !== null");
    assert_eq!(p.rt.eval("err").unwrap(), "true:TypeError: boom");
    assert_eq!(p.rt.eval("loadErr").unwrap(), "error:false");
    assert_eq!(p.rt.eval("leaked").unwrap(), "false");
}

/// Errors say where they are, in the worker and at the page.
#[test]
fn errors_say_where_they_are() {
    let mut p = page(&[
        (
            "https://example.test/app/own.js",
            "onerror = (m, f, l, c, e) => { postMessage([f.split('/').pop(), l, e]); };\n\n  throw 'thrown';",
        ),
        ("https://example.test/app/lib.js", "\n\n\nnull.x;"),
        ("https://example.test/app/imports.js", "importScripts('lib.js');"),
        ("https://example.test/app/later.js", "setTimeout(() => {\n throw new Error('later'); });"),
    ]);
    p.run(
        "window.said = {};
         const place = (n) => (e) => { said[n] = [e.filename.split('/').pop(), e.lineno, String(e)].join(); e.preventDefault(); };
         const own = new Worker('own.js');
         own.onmessage = (e) => { said.own = e.data.join(); };
         new Worker('imports.js').onerror = place('imports');
         new Worker('later.js').onerror = place('later');
         try { own.postMessage(); } catch (e) { said.none = e.name; }",
    );
    p.until("Object.keys(said).length === 4");
    assert_eq!(
        p.rt.eval("[said.own, said.imports, said.later, said.none, own].join(' | ')").unwrap(),
        "own.js,3,thrown | lib.js,4,[object ErrorEvent] | later.js,2,[object ErrorEvent] | TypeError | [object Worker]"
    );
}

#[test]
fn terminate_stops_a_worker_and_cross_origin_scripts_are_refused() {
    let mut p = page(&[("https://example.test/app/tick.js", "setInterval(() => postMessage(1), 1);")]);
    p.run(
        r#"
        window.n = 0;
        window.w = new Worker('tick.js');
        w.onmessage = () => { n++; };
        window.refused = (() => { try { new Worker('https://evil.example/w.js'); return 'no'; } catch (e) { return e.name; } })();
        window.moduleRefused = (() => { try { new Worker('tick.js', { type: "shared" }); return 'no'; } catch (e) { return e.name; } })();
    "#,
    );
    p.until("n >= 2");
    p.run("w.terminate(); window.atTerminate = n;");
    let until = Instant::now() + Duration::from_millis(100);
    while Instant::now() < until {
        if let Ok(e) = p.events.recv_timeout(Duration::from_millis(5)) {
            p.rt.worker_event(e);
        }
    }
    assert_eq!(p.rt.eval("n === atTerminate").unwrap(), "true");
    assert_eq!(p.rt.eval("refused + ':' + moduleRefused").unwrap(), "SecurityError:TypeError");
}

#[test]
fn structured_clone_on_the_page() {
    let mut p = page(&[]);
    p.run("window.o = { a: [1, { b: new Map([[1, new Set(['x'])]]) }], d: new Date(5) }; o.a.push(o); window.c = structuredClone(o);");
    assert_eq!(p.rt.eval("c !== o && c.a[2] === c && c.a[1].b.get(1).has('x') && c.d.getTime() === 5").unwrap(), "true");
    assert_eq!(
        p.rt.eval("(() => { try { structuredClone(() => 1); return 'no'; } catch (e) { return e.name; } })()").unwrap(),
        "DataCloneError"
    );
    // Typed arrays sharing a buffer still share it in the clone.
    p.run("window.buf = new ArrayBuffer(8); window.pair = structuredClone([new Uint8Array(buf), new Uint32Array(buf, 4, 1)]); pair[0][4] = 7;");
    assert_eq!(p.rt.eval("pair[1][0]").unwrap(), "7");
}
