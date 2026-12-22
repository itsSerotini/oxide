//! What a page can't do to the browser: run for ever, take all the memory, or keep a
//! worker alive. And what the engine itself brings: WebAssembly and `Intl`.

use std::sync::Arc;
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use url::Url;

use crate::engine::{Engine, Options};
use crate::{LogLevel, Runtime, WorkerEvent, WorkerHost};

fn page() -> Runtime {
    Runtime::new(oxide_html::parse("<body></body>"), Url::parse("https://example.test/").unwrap(), (800.0, 600.0))
}

fn run(rt: &mut Runtime, src: &str) {
    rt.run_script(None, src, "test");
    let errors: Vec<_> = rt.take_console().into_iter().filter(|(l, _)| *l == LogLevel::Error).collect();
    assert!(errors.is_empty(), "uncaught: {errors:?}");
}

/// Runs the page's loop until `expr` is true, sleeping like the renderer does: until a
/// deadline or a wake-up.
fn until(rt: &mut Runtime, expr: &str) {
    let (tx, rx) = channel();
    let tx = std::sync::Mutex::new(tx);
    rt.wake_with(Arc::new(move || {
        let _ = tx.lock().unwrap().send(());
    }));
    let end = Instant::now() + Duration::from_secs(10);
    while rt.eval(expr).unwrap() != "true" {
        assert!(Instant::now() < end, "timed out waiting for `{expr}`: {:?}", rt.take_console());
        let until = rt.next_deadline().unwrap_or(end).min(end);
        let _ = rx.recv_timeout(until.saturating_duration_since(Instant::now()));
        rt.run_timers(Instant::now());
    }
}

#[test]
fn running_out_of_memory_stops_the_engine_and_nothing_else() {
    let mut other = Engine::new(Options::default());
    let mut e = Engine::new(Options { heap_limit: Some(64 << 20), ..Options::default() });
    assert!(!e.out_of_memory());
    let hog = "let kept = []; try { for (;;) kept.push(new Array(1000).fill({})); } catch (e) { globalThis.caught = true; }";
    assert!(e.eval_to_display(hog).is_err(), "the page can't catch it");
    assert!(e.out_of_memory());
    // The page is over: later scripts don't run.
    assert!(e.eval_to_display("1 + 1").is_err());
    assert!(!other.out_of_memory());
    assert_eq!(other.eval_to_display("1 + 1").unwrap(), "2");
}

#[test]
fn the_time_limit_stops_every_kind_of_loop() {
    // The optimising compiler must keep a check in each of these.
    for src in [
        "for (;;) {}",
        "for (;;) { globalThis.k = new Array(1000); }",
        "function f() { for (;;) { globalThis.k = new Array(1000).fill({}); } } f();",
        "for (;;) { for (let i = 0; i < 100; i++) globalThis.k = i; }",
        "for (;;) { [3, 1, 2].sort(); }",
        "/^(a+)+$/.exec('a'.repeat(100) + 'b')",
    ] {
        let mut e = Engine::new(Options { budget: Duration::from_millis(300), ..Options::default() });
        let start = Instant::now();
        let error = e.eval_to_display(src).unwrap_err();
        assert!(error.contains("too long"), "{src}: {error}");
        assert!(start.elapsed() < Duration::from_secs(3), "{src}");
        assert_eq!(e.eval_to_display("1 + 1").unwrap(), "2", "the next script runs");
    }
}

#[test]
fn an_engine_can_be_stopped_from_another_thread() {
    let (tx, rx) = channel();
    let script = std::thread::spawn(move || {
        let mut e = Engine::new(Options::default());
        tx.send(e.stopper()).unwrap();
        e.eval_to_display("for (;;) { try { for (;;) {} } catch {} finally { continue; } }").is_err()
    });
    let stopper = rx.recv().unwrap();
    std::thread::sleep(Duration::from_millis(50));
    let asked = Instant::now();
    stopper.stop();
    assert!(script.join().unwrap(), "the script ended with an error");
    assert!(asked.elapsed() < Duration::from_secs(5));
}

struct Host;
impl WorkerHost for Host {
    fn load_script(&self, _: &Url) -> Result<String, String> {
        Err("HTTP 404".into())
    }
    fn to_page(&self, _: WorkerEvent) {}
    fn log(&self, _: LogLevel, _: String) {}
}

#[test]
fn workers_stuck_in_a_loop_end_with_their_page() {
    let host = Arc::new(Host);
    let mut rt = page();
    rt.set_worker_host(host.clone());
    run(&mut rt, "for (let i = 0; i < 3; i++) new Worker(URL.createObjectURL(new Blob(['for (;;) {}'])));");
    std::thread::sleep(Duration::from_millis(100));
    drop(rt);
    // The worker threads hold the host until they end.
    let asked = Instant::now();
    while Arc::strong_count(&host) > 1 {
        assert!(asked.elapsed() < Duration::from_secs(5), "{} workers still run", Arc::strong_count(&host) - 1);
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn endless_recursion_is_a_range_error() {
    let mut rt = page();
    run(&mut rt, "function f() { return f() + 1; } try { f(); } catch (e) { window.error = e.name; }");
    assert_eq!(rt.eval("error").unwrap(), "RangeError");
}

#[test]
fn webassembly_compiles_and_runs() {
    let mut rt = page();
    // (module (func (export "add") (param i32 i32) (result i32) local.get 0 local.get 1 i32.add))
    run(
        &mut rt,
        "const bytes = new Uint8Array([0,97,115,109,1,0,0,0, 1,7,1,96,2,127,127,1,127, 3,2,1,0, 7,7,1,3,97,100,100,0,0, 10,9,1,7,0,32,0,32,1,106,11]);
         window.sync = new WebAssembly.Instance(new WebAssembly.Module(bytes)).exports.add(2, 3);
         window.log = [];
         WebAssembly.instantiate(bytes).then((r) => log.push(r.instance.exports.add(20, 22)));
         WebAssembly.instantiate(new Uint8Array(8)).catch((e) => log.push(e.name));",
    );
    assert_eq!(rt.eval("sync").unwrap(), "5");
    // Compiled on another thread: the page's loop is woken for the result.
    until(&mut rt, "log.length === 2");
    assert_eq!(rt.eval("log.sort().join()").unwrap(), "42,CompileError");
}

#[test]
fn webassembly_streams_from_a_response() {
    let mut rt = page();
    run(
        &mut rt,
        "const bytes = new Uint8Array([0,97,115,109,1,0,0,0]);
         const res = (type, status = 200) => new Response(bytes, { status, headers: { 'content-type': type } });
         window.log = [];
         const name = (e) => log.push(e.name);
         WebAssembly.instantiateStreaming(Promise.resolve(res('application/wasm'))).then((r) => log.push(r.instance instanceof WebAssembly.Instance));
         WebAssembly.compileStreaming(res('application/wasm')).then((m) => log.push(m instanceof WebAssembly.Module));
         WebAssembly.compileStreaming(res('text/html')).catch(name);
         WebAssembly.compileStreaming(res('application/wasm', 404)).catch(name);",
    );
    until(&mut rt, "log.length === 4");
    assert_eq!(rt.eval("log.sort().join()").unwrap(), "TypeError,TypeError,true,true");
}

#[test]
fn intl_formats_for_the_pages_language() {
    let mut rt = page();
    let mut show = |src: &str| rt.eval(src).unwrap();
    assert_eq!(show("(1234567.891).toLocaleString()"), "1,234,567.891");
    assert_eq!(show("new Intl.NumberFormat('pt-BR', { style: 'currency', currency: 'BRL' }).format(1234.5)"), "R$\u{a0}1.234,50");
    assert_eq!(show("new Date(0).toLocaleDateString('en-US', { timeZone: 'UTC', dateStyle: 'long' })"), "January 1, 1970");
    assert_eq!(show("new Intl.PluralRules('en', { type: 'ordinal' }).select(22)"), "two");
    assert_eq!(show("Intl.DateTimeFormat().resolvedOptions().locale === navigator.language"), "true");
    assert_eq!(show("['z', 'ä', 'a'].sort(new Intl.Collator('de').compare).join('')"), "aäz");
}
