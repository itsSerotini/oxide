//! How long frames take while a big page scrolls, on the GPU but without a window:
//!
//! ```text
//! cargo build --release -p oxide
//! cargo run --release -p oxide-bench --example scroll -- https://en.wikipedia.org/wiki/Rust 10
//! ```
//!
//! Without a URL, on a generated page of 1000 cards. Each frame scrolls on by a wheel's
//! worth; its time counts until the GPU is done. With `--compare`, every tenth frame is
//! also painted from nothing, and the pictures have to be the same. With `--moving`, boxes
//! of the page are animated instead: a few and then many by `transform` and `opacity`, and
//! one by its width, which takes a layout per step. With `--parts`, on a generated page,
//! three lists beside each other scroll at once, each its own way.

use std::sync::Arc;
use std::time::{Duration, Instant};

use oxide_core::TabId;
use oxide_core::loader::{LoadEvent, Loader};
use oxide_core::page::Page;
use oxide_core::script::{HostMsg, RendererMode};
use oxide_css::media::MediaContext;
use oxide_gfx::{Color, Offscreen, Rect, Scene};
use oxide_layout::{DisplayList, Scrolled};
use oxide_ui::ui::{Input, Ui, UiState};
use oxide_ui::webview;

#[global_allocator]
static ALLOC: mimalloc::MiMalloc = mimalloc::MiMalloc;

const TAB: TabId = TabId(1);

fn load(url: &str, seconds: f64, media: MediaContext) -> Arc<Page> {
    let mut loader = Loader::new(oxide_net::HttpsMode::HttpsOnly, Arc::new(|| {})).expect("loader");
    let exe = std::env::current_exe().unwrap().parent().unwrap().with_file_name("oxide.exe");
    loader.set_renderer(RendererMode::Process { exe });
    let mut layouter = webview::PageLayouter::default();
    loader.start(TAB, 1, url::Url::parse(url).unwrap(), media);
    let start = Instant::now();
    let mut page = None;
    while start.elapsed().as_secs_f64() < seconds {
        for e in loader.drain() {
            let p = match e {
                LoadEvent::Done { result, .. } => result.expect("page"),
                LoadEvent::Updated { page, .. } => page,
                _ => continue,
            };
            let (list, _) = layouter.lay_out(TAB, &p, media.width, media.height, 0.0);
            loader.send(
                TAB,
                HostMsg::Layout {
                    revision: list.revision,
                    pictures: list.pictures,
                    geometry: list.geometry,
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

/// Cards with rounded corners, shadows, gradients, text and a header that stays.
fn generated() -> Arc<Page> {
    let mut html = String::from(
        "<!DOCTYPE html><style>body{margin:0;font:15px sans-serif;background:%23f4f4f6}\
         header{position:sticky;top:0;background:white;border-bottom:1px solid %23ccc;padding:12px;z-index:2}\
         .grid{display:flex;flex-wrap:wrap;gap:12px;padding:12px}\
         .card{width:290px;background:white;border:1px solid %23ddd;border-radius:10px;box-shadow:0 2px 8px rgba(0,0,0,.15);padding:12px}\
         .pic{height:120px;border-radius:8px;background:linear-gradient(45deg,%23d96b43,%23336699)}</style>\
         <header>Header <a href='/'>Home</a></header><div class=grid>",
    );
    for i in 0..1000 {
        html.push_str(&format!(
            "<div class=card><div class=pic></div><h3>Card number {i}</h3><p>Some words about it, with <b>bold</b> and <i>slanted</i> \
             ones, and <a href='/{i}'>a link</a> to more. It takes a few lines to say it all, as pages do.</p></div>"
        ));
    }
    let url = url::Url::parse(&format!("data:text/html,{html}")).unwrap();
    Arc::new(oxide_core::page::load_blocking(url, MediaContext { width: 1280.0, height: 800.0, ..Default::default() }).unwrap())
}

/// Three lists that scroll on their own, with something above and over them.
fn parts() -> Arc<Page> {
    let mut html = String::from(
        "<!DOCTYPE html><style>body{margin:0;font:15px sans-serif;background:%23f4f4f6}header{padding:12px;background:white}\
         .l{position:absolute;top:50px;bottom:10px;width:400px;overflow:auto;background:white}\
         p{margin:8px;padding:8px;border:1px solid %23ccc;border-radius:8px}\
         .over{position:absolute;left:300px;top:300px;width:300px;height:60px;border-radius:30px;background:rgba(200,80,40,.6)}</style>\
         <header>Header</header>",
    );
    for l in 0..3 {
        html.push_str(&format!("<div class=l style='left:{}px'>", 10 + l * 420));
        (0..400).for_each(|i| html.push_str(&format!("<p>Row {i} of list {l}, with <b>bold</b> words and <a href='/{i}'>a link</a></p>")));
        html.push_str("</div>");
    }
    html.push_str("<div class=over></div>");
    let url = url::Url::parse(&format!("data:text/html,{html}")).unwrap();
    Arc::new(oxide_core::page::load_blocking(url, MediaContext { width: 1280.0, height: 800.0, ..Default::default() }).unwrap())
}

struct View {
    /// How far the page's own lists are scrolled.
    inner: f32,
    gfx: Offscreen,
    painted: Vec<f64>,
    scene: Scene,
    state: UiState,
    selection: webview::TextSelection,
    size: (f32, f32),
}

impl View {
    /// Paints one frame: the time to build the scene, to record it, and to the end.
    fn frame(&mut self, page: &Page, list: &DisplayList, scroll: f32) -> [f64; 3] {
        let start = Instant::now();
        let input = Input::default();
        let theme = oxide_ui::tokens::Theme::new(oxide_ui::tokens::ThemeMode::Light);
        let mut ui = Ui::new(&mut self.scene, &mut self.gfx.text, theme, &input, &mut self.state, start);
        ui.begin_page(0);
        let inner = self.inner;
        let of = |n: oxide_html::NodeId| (0.0, (inner * (1 + n.0 % 3) as f32).round());
        let s = Scrolled { page: (0.0, scroll), viewport: self.size, of: &of };
        let frame = Rect::new(0.0, 0.0, self.size.0, self.size.1);
        webview::paint(&mut ui, TAB, page, list, frame, &s, &mut Vec::new(), &mut Vec::new(), &mut self.selection, None);
        ui.finish();
        let built = start.elapsed().as_secs_f64() * 1000.0;
        let stats = self.gfx.render(&self.scene, Color::WHITE);
        self.painted.push(stats.painted as f64);
        [built, stats.encode_ms as f64, start.elapsed().as_secs_f64() * 1000.0]
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).filter(|a| !a.starts_with("--")).collect();
    let run = move || {
        let size: (f32, f32) = match args.get(2).and_then(|s| s.split_once('x')) {
            Some((w, h)) => (w.parse().unwrap(), h.parse().unwrap()),
            None => (1280.0, 800.0),
        };
        let media = MediaContext { width: size.0, height: size.1, ..Default::default() };
        let page = match args.first() {
            Some(url) => load(url, args.get(1).and_then(|s| s.parse().ok()).unwrap_or(10.0), media),
            None if std::env::args().any(|a| a == "--parts") => parts(),
            None => generated(),
        };
        if std::env::args().any(|a| a == "--moving") {
            moving(&page, size);
        } else {
            measure(&page, size);
        }
    };
    std::thread::Builder::new().stack_size(oxide_css::style::STACK_SIZE).spawn(run).unwrap().join().unwrap();
}

fn moving(page: &Page, size: (f32, f32)) {
    use oxide_css::animate::{Part, Restyled, ScriptEffect, Timeline, Timing, clock};
    let mut v = view(size);
    let mut layouter = webview::PageLayouter::default();
    let list = webview::lay_out(&mut v.gfx.text, page, size.0, size.1, 0.0).0;
    webview::register_fonts(&mut v.gfx.text, page);
    let boxes: Vec<_> =
        list.geometry.boxes.iter().chain(&list.geometry.hits).filter(|r| (60.0..700.0).contains(&r.rect.w) && r.rect.h > 20.0).collect();
    println!("{:.60} · {} items · {}×{} on {}", page.url, list.items.len(), size.0, size.1, v.gfx.adapter);
    let shift = ("transform:translateX(0px);opacity:1", "transform:translateX(80px);opacity:0.4");
    let cases =
        [("3 boxes, transform", 3, shift), ("1000 boxes, transform", 1000, shift), ("1 box, width", 1, ("width:100px", "width:300px"))];
    for (name, count, (from, to)) in cases {
        let mut nodes: Vec<_> = boxes.iter().map(|b| b.node).collect();
        nodes.dedup();
        let effect = |(id, node)| ScriptEffect {
            id,
            node,
            part: Part::Element,
            timing: Timing { duration: 3.0, iterations: f64::INFINITY, ..Default::default() },
            time: 0.0,
            paused: false,
            rate: 1.0,
            frames: vec![(0.0, from.to_string(), Default::default()), (1.0, to.to_string(), Default::default())],
        };
        let scripts = Some((0..).zip(nodes.into_iter().take(count)).map(effect).collect());
        let mut t = Timeline::default();
        let start = clock();
        t.restyled(start, Restyled { old: None, new: &page.styles, doc: &page.document, seen: &[], scripts });
        let page = Page { animations: t.animations().clone(), ..page.clone() };
        let mut list = layouter.lay_out(TAB, &page, size.0, size.1, start).0;
        let (mut frames, mut layouts) = (Vec::new(), Vec::new());
        v.painted.clear();
        v.frame(&page, &list, 0.0);
        let mut then = start;
        while clock() < start + 3.0 {
            let now = clock();
            if page.animations.moved_on(then, now, |_| true) {
                let t = Instant::now();
                list = layouter.lay_out(TAB, &page, size.0, size.1, now).0;
                layouts.push(t.elapsed().as_secs_f64() * 1000.0);
                then = now;
            }
            frames.push(v.frame(&page, &list, 0.0)[2]);
        }
        let of = |all: &mut Vec<f64>, p: f64| {
            all.sort_by(f64::total_cmp);
            all.get(((all.len().max(1) - 1) as f64 * p) as usize).copied().unwrap_or(0.0)
        };
        let painted = v.painted.iter().sum::<f64>() / v.painted.len() as f64 * 100.0;
        println!(
            "{name:22} {painted:3.0}% painted  frame {:5.2} ms (median), {:5.2} (99%)  layout {:5.2} (median), {:5.2} (99%)",
            of(&mut frames, 0.5),
            of(&mut frames, 0.99),
            of(&mut layouts, 0.5),
            of(&mut layouts, 0.99)
        );
    }
}

fn view(size: (f32, f32)) -> View {
    let software = std::env::args().any(|a| a == "--software");
    let gfx = pollster::block_on(Offscreen::new(size.0 as u32, size.1 as u32, 1.0, software)).expect("a GPU");
    View { inner: 0.0, gfx, painted: Vec::new(), scene: Scene::default(), state: UiState::default(), selection: Default::default(), size }
}

fn measure(page: &Page, size: (f32, f32)) {
    let mut v = view(size);
    let compare = std::env::args().any(|a| a == "--compare");
    let parts = std::env::args().any(|a| a == "--parts");
    let list = webview::lay_out(&mut v.gfx.text, page, size.0, size.1, 0.0).0;
    webview::register_fonts(&mut v.gfx.text, page);
    println!("{:.60} · {} items · {} px high · {}×{} on {}", page.url, list.items.len(), list.height, size.0, size.1, v.gfx.adapter);
    let first = v.frame(page, &list, 0.0);
    if let Some(file) = std::env::var_os("OXIDE_SCROLL_PICTURE") {
        v.frame(page, &list, 1000.0);
        let picture = image::RgbaImage::from_raw(size.0 as u32, size.1 as u32, v.gfx.pixels().unwrap()).unwrap();
        picture.save_with_format(file, image::ImageFormat::Png).unwrap();
    }
    println!("first frame: build {:.2}, record {:.2}, done {:.2} ms", first[0], first[1], first[2]);
    // Text shapes once per word: the second time down is what scrolling around costs.
    for pass in ["down, first time", "down again"] {
        let mut times: [Vec<f64>; 3] = Default::default();
        let max = (list.height - size.1).max(1.0);
        let steps = if v.gfx.adapter.contains("Basic Render") { 100 } else { 400 };
        v.painted.clear();
        for i in 0..steps {
            // Smooth scrolling goes in steps of a few px.
            let mut scroll = (i as f32 * 29.0) % max;
            if parts {
                (v.inner, scroll) = (i as f32 * 5.0, 0.0);
            }
            for (all, t) in times.iter_mut().zip(v.frame(page, &list, scroll.round())) {
                all.push(t);
            }
            if compare && i % 10 == 9 {
                let kept = v.gfx.pixels().unwrap();
                v.gfx.forget();
                v.frame(page, &list, scroll.round());
                let new = v.gfx.pixels().unwrap();
                let wrong = kept.iter().zip(&new).filter(|(a, b)| a.abs_diff(**b) > 2).count();
                assert_eq!(wrong, 0, "values that differ at {scroll}");
            }
        }
        let painted = v.painted.iter().sum::<f64>() / v.painted.len() as f64 * 100.0;
        let mut of = |i: usize, p: f64| {
            times[i].sort_by(f64::total_cmp);
            times[i][((times[i].len() - 1) as f64 * p) as usize]
        };
        println!(
            "{pass:16} {painted:3.0}% painted  build {:5.2}  record {:5.2}  done {:5.2} ms (median); done {:5.2} (95%), {:5.2} (99%), {:5.2} (most)",
            of(0, 0.5),
            of(1, 0.5),
            of(2, 0.5),
            of(2, 0.95),
            of(2, 0.99),
            of(2, 1.0)
        );
    }
}
