//! How long a page takes to begin:
//!
//! ```text
//! cargo build --release -p oxide
//! cargo run --release -p oxide-bench --example starts -- 30
//! ```
//!
//! `runtime`: a page's JavaScript with all its web APIs, in this process. `process`: from
//! asking for a small page until what its first script did is back in the browser, with a
//! process of its own, as in a window. `worker`: from `new Worker` until its first message.
//! Median [10%, 90%] in milliseconds.

use std::sync::Arc;
use std::time::{Duration, Instant};

use oxide_core::loader::{LoadEvent, Loader};
use oxide_core::script::RendererMode;
use oxide_css::media::MediaContext;

#[global_allocator]
static ALLOC: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn show(what: &str, mut times: Vec<f64>) {
    times.sort_by(f64::total_cmp);
    let at = |p: f64| times[((times.len() - 1) as f64 * p).round() as usize];
    println!("{what:<10} {:6.2} [{:.2}, {:.2}]  n={}", at(0.5), at(0.1), at(0.9), times.len());
}

fn ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}

/// Loads `html` until its title is `done`.
fn load(html: &str, nav: u64, loader: &mut Loader) -> f64 {
    let media = MediaContext { width: 1280.0, height: 800.0, ..Default::default() };
    let url = url::Url::parse(&format!("data:text/html,{html}")).expect("a URL");
    let t = Instant::now();
    loader.start(oxide_core::TabId(1), nav, url, media);
    loop {
        for e in loader.drain() {
            match e {
                LoadEvent::Done { result: Err(e), .. } => panic!("{e:?}"),
                LoadEvent::Updated { page, .. } if page.title.as_deref() == Some("done") => return ms(t),
                _ => {}
            }
        }
        assert!(t.elapsed() < Duration::from_secs(20), "the page never got there");
        std::thread::sleep(Duration::from_micros(100));
    }
}

fn main() {
    let runs: usize = std::env::args().nth(1).map_or(30, |n| n.parse().expect("a number"));
    let runtime = || {
        let doc = oxide_html::parse("<p>hello");
        let t = Instant::now();
        let mut rt = oxide_js::Runtime::new(doc, url::Url::parse("https://a.test/").unwrap(), (1280.0, 800.0));
        assert_eq!(rt.eval("document.querySelector('p').textContent").unwrap(), "hello");
        ms(t)
    };
    // The first one starts V8.
    println!("{:<10} {:6.2}", "first", runtime());
    show("runtime", (0..runs).map(|_| runtime()).collect());

    let exe = std::env::current_exe().unwrap().parent().unwrap().with_file_name("oxide.exe");
    let mut loader = Loader::new(oxide_net::HttpsMode::HttpsOnly, Arc::new(|| {})).expect("loader");
    loader.set_renderer(RendererMode::Process { exe });
    let page = "<p>hello<script>document.title='done'</script>";
    load(page, 1, &mut loader);
    show("process", (0..runs).map(|i| load(page, i as u64 + 2, &mut loader)).collect());
    let page = "<script>new Worker(URL.createObjectURL(new Blob(['postMessage(1)']))).onmessage=()=>document.title='done'</script>";
    load(page, 1000, &mut loader);
    show("worker", (0..runs).map(|i| load(page, i as u64 + 1001, &mut loader)).collect());
}
