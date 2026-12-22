//! `engine-bench <case> …`: one measurement in one process, for one engine. The same
//! source is built three times (boa, v8, quickjs); `run.ps1` interleaves the runs.
//!
//! Output: `key value` lines. Every case ends with the process's peak memory.

use std::time::{Duration, Instant};

use boa_engine::{Context, Script, Source};
use oxide_html::Document;
use oxide_js::{Runtime, ScriptEngine};
use url::Url;

mod direct;
mod features;
mod page;

/// The allocator the browser ships with.
#[global_allocator]
static ALLOC: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// `oxide-bench`'s own workloads, read from its source so both stay the same.
const OXIDE_BENCH: &str = include_str!("../../../crates/oxide-bench/benches/js.rs");
const JOBS: &str = include_str!("youtube_jobs.js");

pub fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

fn workloads() -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut rest = OXIDE_BENCH;
    while let Some((before, after)) = rest.split_once("_JS: &str = r#\"") {
        let name = before.rsplit(' ').next().unwrap_or_default();
        let (src, tail) = after.split_once("\"#;").expect("raw string end");
        out.push((name.to_ascii_lowercase(), src.to_string()));
        rest = tail;
    }
    assert_eq!(out.len(), 7, "oxide-bench's workloads");
    out
}

#[cfg(not(feature = "boa"))]
fn full_gc() {
    boa_engine::eng::full_gc();
}
#[cfg(feature = "boa")]
fn full_gc() {
    boa_gc::force_collect();
}

fn gc_report() {
    #[cfg(feature = "v8")]
    {
        let (n, total, max) = boa_engine::eng::gc_pauses();
        println!("gc_pauses {n}\ngc_total_ms {total:.2}\ngc_max_ms {max:.2}");
    }
    let t = Instant::now();
    full_gc();
    println!("full_gc_ms {:.2}", ms(t.elapsed()));
    #[cfg(not(feature = "boa"))]
    println!("heap_mb {:.1}", boa_engine::eng::heap_bytes() as f64 / 1048576.0);
}

fn peak_memory() {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    // SAFETY: a plain struct filled for this process.
    let c = unsafe {
        let mut c: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
        c.cb = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb);
        c
    };
    println!("peak_ws_mb {:.1}\npeak_commit_mb {:.1}", c.PeakWorkingSetSize as f64 / 1048576.0, c.PeakPagefileUsage as f64 / 1048576.0);
}

fn context() -> Context {
    let mut ctx = Context::default();
    // As `Runtime::new` sets them.
    ctx.runtime_limits_mut().set_recursion_limit(4096);
    ctx.runtime_limits_mut().set_stack_size_limit(oxide_js::VALUE_STACK_LIMIT);
    ctx
}

fn runtime(html: &str) -> Runtime {
    Runtime::new(oxide_html::parse(html), Url::parse("https://www.youtube.com/results?search_query=rust").unwrap(), (1280.0, 800.0))
}

/// One-shot runs in new contexts (as `oxide-bench` does), then repeated runs in one.
fn work(only: Option<&str>) {
    for (name, src) in workloads() {
        if only.is_some_and(|o| o != name) {
            continue;
        }
        let mut check = String::new();
        let mut one = |ctx: &mut Context, src: &str| {
            let t = Instant::now();
            let v = ctx.eval(Source::from_bytes(src)).unwrap_or_else(|e| panic!("{name}: {e}"));
            let d = ms(t.elapsed());
            check = v.display().to_string();
            d
        };
        let mut cold: Vec<f64> = (0..5).map(|_| one(&mut context(), &src)).collect();
        // Repeated in one context, inside a function so `const`s don't clash.
        let mut ctx = context();
        let body = src.trim().strip_prefix("\"use strict\";").expect("strict").strip_suffix("sum;").expect("ends with its result");
        ctx.eval(Source::from_bytes(&format!("globalThis.__w = function () {{ \"use strict\"; {body} return sum; }};"))).expect("wrap");
        let mut warm: Vec<f64> = (0..10).map(|_| one(&mut ctx, "__w()")).skip(3).collect();
        println!("{name}_cold_ms {:.3}\n{name}_warm_ms {:.3}\n{name}_check {check}", median(&mut cold), median(&mut warm));
    }
}

fn bundle_synthetic() {
    let src = oxide_bench::js_bundle(2000);
    let mut ctx = context();
    let t = Instant::now();
    let s = Script::parse(Source::from_bytes(&src), None, &mut ctx).expect("parse");
    s.codeblock(&mut ctx).expect("compile");
    let compiled = t.elapsed();
    s.evaluate(&mut ctx).expect("run");
    println!("synthetic_compile_ms {:.2}\nsynthetic_total_ms {:.2}", ms(compiled), ms(t.elapsed()));
}

/// The YouTube-shaped jobs, for a given number of rounds (40 components each).
fn jobs(rounds: u32) {
    let mut ctx = context();
    ctx.eval(Source::from_bytes(JOBS)).expect("jobs");
    let t = Instant::now();
    let mut first = 0.0;
    let mut slowest: f64 = 0.0;
    for i in 0..rounds {
        let r = Instant::now();
        ctx.eval(Source::from_bytes("__runJobs(1)")).expect("run");
        ctx.run_jobs().expect("jobs");
        let d = ms(r.elapsed());
        slowest = slowest.max(d);
        if i == 0 {
            first = d;
        }
    }
    println!("jobs_total_ms {:.2}\njobs_first_round_ms {first:.3}\njobs_slowest_round_ms {slowest:.3}", ms(t.elapsed()));
    let h = ctx.eval(Source::from_bytes("[__jobs.hash, __jobs.jobs, __jobs.renders].join()")).expect("hash");
    println!("check {}", h.display());
    gc_report();
}

/// Time to create an engine, and a page (`Runtime::new`: natives, messaging.js and
/// prelude.js, unmodified), each on a new thread as tabs, iframes and workers are.
fn startup() {
    fn on_thread(f: impl FnOnce() -> f64 + Send + 'static) -> f64 {
        std::thread::Builder::new().stack_size(16 << 20).spawn(f).unwrap().join().unwrap()
    }
    let page = || {
        on_thread(|| {
            let t = Instant::now();
            let r = runtime("<!DOCTYPE html><body><p>x</p></body>");
            let d = ms(t.elapsed());
            drop(r);
            d
        })
    };
    let bare = || {
        on_thread(|| {
            let t = Instant::now();
            let c = Context::default();
            let d = ms(t.elapsed());
            drop(c);
            d
        })
    };
    println!("page_first_ms {:.2}", page());
    let mut p: Vec<f64> = (0..15).map(|_| page()).collect();
    let mut b: Vec<f64> = (0..15).map(|_| bare()).collect();
    println!("page_ms {:.2}\nbare_ms {:.2}", median(&mut p), median(&mut b));
}

/// Memory of `n` live idle pages, each on its thread.
fn idle_pages(n: usize) {
    let (tx, rx) = std::sync::mpsc::channel();
    for _ in 0..n {
        let tx = tx.clone();
        std::thread::Builder::new()
            .stack_size(16 << 20)
            .spawn(move || {
                let r = runtime("<!DOCTYPE html><body><p>x</p></body>");
                tx.send(()).unwrap();
                std::thread::sleep(Duration::from_secs(3600));
                drop(r);
            })
            .unwrap();
    }
    for _ in 0..n {
        rx.recv().unwrap();
    }
}

/// Oxide's DOM through its real natives and prelude: ns per operation.
fn dom() {
    let mut r = runtime("<!DOCTYPE html><body><div id=a class='x y' title=hello data-k=v><p>one</p><p>two</p></div></body>");
    let cases = [
        ("get_attribute", 50_000, "el.getAttribute('title')"),
        ("set_attribute", 50_000, "el.setAttribute('title', 'v' + (i & 7))"),
        ("id_getter", 50_000, "el.id"),
        ("class_name_set", 50_000, "el.className = (i & 1) ? 'a b' : 'c'"),
        ("first_child", 50_000, "el.firstChild"),
        ("text_content", 20_000, "el.textContent"),
        ("class_list_toggle", 10_000, "el.classList.toggle('z')"),
        ("query_selector", 10_000, "document.querySelector('#a p')"),
        (
            "create_append_remove",
            5_000,
            "{ const e = document.createElement('span'); e.setAttribute('k', 'v'); el.appendChild(e); el.removeChild(e); }",
        ),
        ("dispatch_event", 5_000, "el.dispatchEvent(new Event('ping', { bubbles: true }))"),
    ];
    for (name, n, op) in cases {
        let src = format!(
            "(function () {{ const el = document.getElementById('a'); let x; const t = performance.now();
             for (let i = 0; i < {n}; i++) {{ {} }} globalThis.__x = x; return (performance.now() - t) * 1e6 / {n}; }})()",
            if op.starts_with('{') { op.to_string() } else { format!("x = {op};") }
        );
        let mut v: Vec<f64> = (0..3).map(|_| r.eval(&src).unwrap_or_else(|e| panic!("{name}: {e}")).parse().unwrap()).collect();
        println!("dom_{name}_ns {:.1}", median(&mut v));
    }
}

/// Loads a script file alone: compile, then run, in a bare context and in a page.
fn file(path: &str, page: Option<&str>) {
    let src = std::fs::read_to_string(path).expect("script file");
    println!("script_mb {:.2}", src.len() as f64 / 1048576.0);
    let Some(html) = page else {
        let mut ctx = context();
        let t = Instant::now();
        let s = match Script::parse(Source::from_bytes(&src), None, &mut ctx) {
            Ok(s) => s,
            Err(e) => return println!("syntax_error {e}"),
        };
        let parsed = t.elapsed();
        s.codeblock(&mut ctx).expect("compile");
        let compiled = t.elapsed();
        println!("parse_ms {:.1}\ncompile_ms {:.1}\nparse_compile_ms {:.1}", ms(parsed), ms(compiled - parsed), ms(compiled));
        let r = s.evaluate(&mut ctx);
        println!("run_ms {:.1}\ntotal_ms {:.1}", ms(t.elapsed() - compiled), ms(t.elapsed()));
        println!("ended {}", r.map_or_else(|e| format!("threw {e}").replace('\n', " | "), |_| "completed".into()));
        return gc_report();
    };
    // In a page: the document's own scripts in order (external ones from `ext/<n>.js`
    // beside the page, see fetch.ps1), then the bundle.
    let ext = std::path::Path::new(html).with_file_name("ext");
    let html = std::fs::read_to_string(html).expect("page file");
    let doc = oxide_html::parse(&html);
    let mut external = 0;
    let mut scripts: Vec<String> = Vec::new();
    for n in doc.descendants(Document::ROOT) {
        let Some(e) = doc.element(n).filter(|e| &*e.name == "script") else { continue };
        if e.attr("src").is_some() {
            scripts.push(std::fs::read_to_string(ext.join(format!("{external}.js"))).unwrap_or_default());
            external += 1;
        } else if oxide_js::is_classic_script(e.attr("type")) {
            scripts.push(doc.text_content(n));
        }
    }
    let mut r = runtime(&html);
    let errors = |r: &mut Runtime, what: &str| {
        for (l, m) in r.take_console() {
            if matches!(l, oxide_js::LogLevel::Error) {
                println!("error {what}: {}", m.replace('\n', " | ").chars().take(300).collect::<String>());
            }
        }
    };
    let t = Instant::now();
    for s in &scripts {
        r.run_script(None, s, "page");
    }
    println!("page_scripts {} ({external} external)\npage_scripts_ms {:.1}", scripts.len(), ms(t.elapsed()));
    errors(&mut r, "page");
    let t = Instant::now();
    r.run_script(None, &src, "bundle");
    println!("bundle_ms {:.1}", ms(t.elapsed()));
    errors(&mut r, "bundle");
    let mut timers = 0;
    let t = Instant::now();
    r.lifecycle("interactive");
    r.lifecycle("complete");
    // Timers run as they fall due, without the network's answers.
    while t.elapsed() < Duration::from_secs(5) {
        let Some(d) = r.next_deadline() else { break };
        std::thread::sleep(d.saturating_duration_since(Instant::now()).min(Duration::from_millis(50)));
        timers += r.run_timers(Instant::now());
    }
    println!("timers_run {timers}");
    errors(&mut r, "later");
    let defined = r.eval("String(document.querySelectorAll('*').length) + ' elements, ' + ['ytcfg','yt','ytInitialData','Polymer','ytd-app'].map(k => k + ':' + (k.includes('-') ? !!customElements.get(k) : typeof window[k])).join(' ')");
    println!("state {}", defined.unwrap_or_else(|e| e));
    gc_report();
}

pub fn median(v: &mut [f64]) -> f64 {
    v.sort_by(f64::total_cmp);
    v[v.len() / 2]
}

fn run() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let arg = |i: usize| a.get(i).map(String::as_str);
    match arg(0) {
        Some("work") => {
            work(arg(1));
            bundle_synthetic();
        }
        Some("jobs") => jobs(arg(1).and_then(|n| n.parse().ok()).unwrap_or(200)),
        Some("startup") => startup(),
        Some("idle") => idle_pages(arg(1).and_then(|n| n.parse().ok()).unwrap_or(1)),
        Some("dom") => dom(),
        Some("host") => direct::host_calls(),
        Some("file") => file(arg(1).expect("path"), arg(2)),
        Some("features") => features::run(),
        Some("page") => page::load(arg(1).expect("url"), arg(2).expect("selector"), arg(3).and_then(|n| n.parse().ok()).unwrap_or(1)),
        _ => {
            eprintln!(
                "usage: engine-bench work [name] | jobs [rounds] | startup | idle [pages] | dom | host | file <script.js> [page.html] | features | page <url> <selector> <count>"
            );
            std::process::exit(2);
        }
    }
    peak_memory();
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_env("OXIDE_LOG").unwrap_or_else(|_| "warn".into()))
        .with_writer(std::io::stderr)
        .init();
    // The page thread's stack size in the browser.
    let ok = std::thread::Builder::new().stack_size(16 << 20).spawn(run).unwrap().join().is_ok();
    // Skips engine teardown at exit, as a renderer process does.
    std::process::exit(if ok { 0 } else { 1 });
}
