//! What a small change costs on a real page, step by step:
//!
//! ```text
//! cargo build --release -p oxide
//! cargo run --release -p oxide-bench --example changes -- https://en.wikipedia.org/wiki/Rust 12
//! ```
//!
//! Loads the page with its scripts, as a window would, for the given number of seconds.
//! Then it applies small changes to the document, one after another, and times what the
//! browser does for each: styles, layout, and the document's trip between the processes.

use std::sync::Arc;
use std::time::{Duration, Instant};

use oxide_core::loader::{LoadEvent, Loader};
use oxide_core::page::Page;
use oxide_core::script::{HostMsg, RendererMode};
use oxide_css::media::MediaContext;
use oxide_css::{Restyler, StyleContext, Stylesheet, compute_styles};
use oxide_html::{Document, NodeId};

#[global_allocator]
static ALLOC: mimalloc::MiMalloc = mimalloc::MiMalloc;

const RUNS: usize = 15;

/// The median of a few runs, in milliseconds.
fn median(mut f: impl FnMut()) -> f64 {
    let mut times: Vec<f64> = (0..RUNS)
        .map(|_| {
            let t = Instant::now();
            f();
            t.elapsed().as_secs_f64() * 1000.0
        })
        .collect();
    times.sort_by(f64::total_cmp);
    times[RUNS / 2]
}

fn load(url: &str, seconds: f64) -> Arc<Page> {
    let media = MediaContext { width: 1280.0, height: 800.0, ..Default::default() };
    let mut loader = Loader::new(oxide_net::HttpsMode::HttpsOnly, Arc::new(|| {})).expect("loader");
    let exe = std::env::current_exe().unwrap().parent().unwrap().with_file_name("oxide.exe");
    loader.set_renderer(RendererMode::Process { exe });
    let tab = oxide_core::TabId(1);
    let mut text = oxide_gfx::TextSystem::new();
    loader.start(tab, 1, url::Url::parse(url).unwrap(), media);
    let start = Instant::now();
    let mut page = None;
    while start.elapsed().as_secs_f64() < seconds {
        let mut newest = None;
        for e in loader.drain() {
            match e {
                LoadEvent::Done { result, .. } => newest = Some(result.expect("page")),
                LoadEvent::Updated { page, .. } => newest = Some(page),
                _ => {}
            }
        }
        if let Some(p) = newest {
            let (list, _) = oxide_ui::webview::lay_out(&mut text, &p, media.width, media.height, 0.0);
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
            page = Some(p);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    page.expect("the page loaded")
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let url = args.first().expect("usage: changes <url> [seconds]");
    let seconds = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(12.0);
    let run = {
        let url = url.clone();
        move || measure(&load(&url, seconds))
    };
    std::thread::Builder::new().stack_size(oxide_css::style::STACK_SIZE).spawn(run).unwrap().join().unwrap();
}

fn measure(page: &Page) {
    let doc = &page.document;
    let sheets: Vec<&Stylesheet> = page.sheets.iter().collect();
    let ctx = StyleContext { media: page.media, state: page.styles.state };
    let (w, h) = (page.media.width, page.media.height);
    let styles = compute_styles(doc, &sheets, &ctx);
    println!(
        "{} · {} nodes · {} styled · {} sheets, {} rules",
        page.url,
        doc.len(),
        styles.element_count(),
        sheets.len(),
        styles.rules_indexed
    );
    println!("cascade, whole page   {:7.2} ms", median(|| drop(compute_styles(doc, &sheets, &ctx))));

    let mut text = oxide_gfx::TextSystem::new();
    let mut measurer = oxide_ui::webview::PageMeasurer::new(&mut text);
    let sizes = |of: oxide_layout::boxes::Pictured<'_>| {
        let oxide_layout::boxes::Pictured::Node(n) = of else { return None };
        let c = page.sources.shown(n, &page.images)?;
        let i = page.images.get(&c.key)?;
        Some((i.width / c.density, i.height / c.density))
    };
    let mut stats = Default::default();
    let mut boxes = Vec::new();
    let whole = median(|| {
        stats = oxide_layout::layout_document(doc, &styles, w, h, &mut measurer, &sizes).1;
        boxes.push((stats.box_time, stats.layout_time, stats.flatten_time));
    });
    let mid = |f: fn(&(Duration, Duration, Duration)) -> Duration| {
        let mut v: Vec<f64> = boxes.iter().map(|b| f(b).as_secs_f64() * 1000.0).collect();
        v.sort_by(f64::total_cmp);
        v[v.len() / 2]
    };
    println!(
        "layout, whole page    {whole:7.2} ms ({:.2} making boxes, {:.2} layout, {:.2} display list; {} boxes, {} items)",
        mid(|b| b.0),
        mid(|b| b.1),
        mid(|b| b.2),
        stats.boxes,
        stats.paint_items
    );
    let bytes = postcard::to_allocvec(&**doc).unwrap();
    println!("document to bytes     {:7.2} ms ({} KiB)", median(|| drop(postcard::to_allocvec(&**doc).unwrap())), bytes.len() / 1024);
    println!("bytes to document     {:7.2} ms", median(|| drop(postcard::from_bytes::<Document>(&bytes).unwrap())));
    println!("checking a document   {:7.2} ms", median(|| doc.validate().unwrap()));
    println!("comparing documents   {:7.2} ms", {
        let other = (**doc).clone();
        median(|| assert!(other.changes_since(doc).is_some()))
    });

    // An element in the middle of what's on the first screens, with text in it.
    let list = oxide_layout::layout_document(doc, &styles, w, h, &mut measurer, &sizes).0;
    let shown = |n: &NodeId| {
        let on = list.geometry.box_of(*n, &oxide_layout::Scrolled::NOT);
        on.is_some_and(|r| r.w > 40.0 && r.h > 10.0 && r.h < 200.0 && r.y > 100.0 && r.y < 1600.0)
    };
    let has_text = |n: &NodeId| doc.children(*n).any(|c| doc.node(c).text().is_some_and(|t| t.trim().len() > 5));
    let all: Vec<NodeId> = doc.descendants(Document::ROOT).filter(|n| doc.element(*n).is_some() && shown(n) && has_text(n)).collect();
    let el = all[all.len() / 2];
    let e = doc.element(el).unwrap();
    println!("changing <{} class={:?}>, {} levels deep", e.name, e.attr("class").unwrap_or(""), doc.ancestors(el).count());
    let words = doc.children(el).find(|c| doc.node(*c).text().is_some_and(|t| t.trim().len() > 5)).unwrap();
    let class = format!("{} oxide-x", e.attr("class").unwrap_or(""));
    type Change<'a> = (&'a str, Box<dyn Fn(&mut Document) + 'a>);
    let changes: Vec<Change> = vec![
        ("a class", Box::new(|d| d.set_attr(el, "class", &class))),
        ("text", Box::new(|d| d.set_data(words, "Another text than there was before"))),
        ("a colour", Box::new(|d| d.set_attr(el, "style", "color: red"))),
        ("a size", Box::new(|d| d.set_attr(el, "style", "height: 77px"))),
        ("opacity", Box::new(|d| d.set_attr(el, "style", "opacity: 0.5"))),
        (
            "a new element",
            Box::new(|d| {
                let n = d.create_element("div");
                d.set_text_content(n, "New here");
                d.insert_before(doc.node(el).parent.unwrap(), n, Some(el));
            }),
        ),
        (
            "a colour of the body",
            Box::new(|d| {
                let body = d.find_element("body").unwrap();
                d.set_attr(body, "style", "color: red");
            }),
        ),
    ];
    for (name, change) in &changes {
        let mut new = (**doc).clone();
        change(&mut new);
        let mut known = oxide_layout::Layouter::default();
        let form = oxide_html::FormState::default();
        known.layout(doc, &styles, &form, w, h, &mut measurer, &sizes);
        let mut restyler = Restyler::default();
        let mut out = restyler.restyle(doc, &styles, &new, &sheets, &ctx);
        let time = median(|| out = restyler.restyle(doc, &styles, &new, &sheets, &ctx));
        // From the page before to the changed one and back: half of it is one change.
        let mut parts = [0.0; 3];
        let laid = median(|| {
            for (d, s) in [(&new, &out), (&**doc, &styles)] {
                let stats = known.layout(d, s, &form, w, h, &mut measurer, &sizes).1;
                for (p, t) in parts.iter_mut().zip([stats.box_time, stats.layout_time, stats.flatten_time]) {
                    *p += t.as_secs_f64() * 1000.0 / (2 * RUNS) as f64;
                }
            }
        }) / 2.0;
        println!(
            "{name:22}style {time:6.2} ms ({} styles differ), layout {laid:6.2} ms ({:.2} + {:.2} + {:.2})",
            restyler.changed, parts[0], parts[1], parts[2]
        );
    }
}
