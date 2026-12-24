//! Pages made to exhaust the browser process: each may lose its own tab, nothing else.
//!
//! Everything here runs in this process, which plays the browser, except the pages'
//! scripts. A stack overflow or an abort ends the whole test run.

use std::collections::HashMap;
use std::sync::{Arc, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, Instant};

use oxide_core::TabId;
use oxide_core::loader::{LoadEvent, Loader};
use oxide_core::page::Page;
use oxide_core::script::RendererMode;
use oxide_css::media::MediaContext;
use oxide_html::Document;
use oxide_layout::DisplayList;
use oxide_ui::webview::{CachedLayout, LayoutWorker, layout_for};
use url::Url;

const TIMEOUT: Duration = Duration::from_secs(90);

/// The tests here run side by side. Those that take gigabytes run alone: together they can
/// need more memory than a computer has free.
static MEMORY: RwLock<()> = RwLock::new(());

/// Held as long as a test runs. (One that failed is no reason for others to.)
enum Turn {
    Shared(#[allow(dead_code)] RwLockReadGuard<'static, ()>),
    Alone(#[allow(dead_code)] RwLockWriteGuard<'static, ()>),
}

/// A browser with one tab, laid out as the window does it.
struct Tab {
    loader: Loader,
    worker: LayoutWorker,
    layouts: HashMap<TabId, CachedLayout>,
    text: oxide_gfx::TextSystem,
    /// Dropped last, after the loader has ended the page's process.
    _turn: Turn,
}

/// How a page ended up.
#[derive(Debug)]
enum End {
    Shown(Arc<Page>, Arc<DisplayList>),
    /// Its tab shows the crash page, or an error.
    Lost(String),
}

impl Tab {
    fn new() -> Self {
        Self::with(Turn::Shared(MEMORY.read().unwrap_or_else(PoisonError::into_inner)))
    }

    fn with(turn: Turn) -> Self {
        let mut loader = Loader::new(oxide_net::HttpsMode::HttpsOnly, Arc::new(|| {})).unwrap();
        loader.set_renderer(RendererMode::Process { exe: env!("CARGO_BIN_EXE_oxide").into() });
        Self {
            loader,
            worker: LayoutWorker::spawn(Arc::new(|| {})),
            layouts: HashMap::new(),
            text: oxide_gfx::TextSystem::new(),
            _turn: turn,
        }
    }

    /// Loads `html` and lays out what it is once its title is `title` (or as loaded).
    fn show(&mut self, nav: u64, html: &str, title: Option<&str>) -> End {
        let tab = TabId(1);
        let enc: String =
            html.bytes().map(|b| if b.is_ascii_alphanumeric() { (b as char).to_string() } else { format!("%{b:02X}") }).collect();
        self.loader.start(tab, nav, Url::parse(&format!("data:text/html,{enc}")).unwrap(), MediaContext::default());
        let deadline = Instant::now() + TIMEOUT;
        let mut page: Option<Arc<Page>> = None;
        while Instant::now() < deadline {
            for e in self.loader.drain() {
                match e {
                    LoadEvent::Done { nav: n, result: Ok(p), .. } | LoadEvent::Updated { nav: n, page: p, .. } if n == nav => {
                        page = Some(p)
                    }
                    LoadEvent::Done { nav: n, result: Err(e), .. } if n == nav => return End::Lost(e.to_string()),
                    LoadEvent::Crashed { nav: n, reason, .. } if n == nav => return End::Lost(reason),
                    _ => {}
                }
            }
            if let Some(p) = page.as_ref().filter(|p| title.is_none() || p.title.as_deref() == title) {
                self.worker.collect(&mut self.layouts);
                if !self.worker.take_failed().is_empty() {
                    return End::Lost("layout".into());
                }
                let revision = p.document.revision;
                if let Some(list) = layout_for(
                    &mut self.layouts,
                    Some(&mut self.worker),
                    tab,
                    nav,
                    p,
                    800.0,
                    600.0,
                    &mut self.text,
                    oxide_css::animate::clock(),
                ) && list.revision == revision
                {
                    return End::Shown(p.clone(), list);
                }
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("no end to {:.80}: title {:?}", html, page.map(|p| p.title.clone()));
    }

    /// The tab still loads and shows ordinary pages.
    fn still_works(&mut self, nav: u64) {
        let End::Shown(page, list) = self.show(nav, "<title>fine</title><p>all is well</p>", Some("fine")) else { panic!("lost") };
        assert!(page.document.text_content(Document::ROOT).contains("all is well"));
        assert!(!list.items.is_empty());
    }
}

/// Shows each page, and an ordinary one after it. The pages of `shown` must come out.
fn survive(pages: &[(&str, String, Option<&str>)]) {
    survive_in(Tab::new(), pages);
}

fn survive_in(mut tab: Tab, pages: &[(&str, String, Option<&str>)]) {
    for (i, (name, html, title)) in pages.iter().enumerate() {
        let started = Instant::now();
        let end = tab.show(2 * i as u64 + 1, html, *title);
        let how = match &end {
            End::Shown(p, l) => format!("shown: {} nodes, {} items", p.document.len(), l.items.len()),
            End::Lost(reason) => format!("lost: {reason}"),
        };
        println!("{name}: {how}, {:?}", started.elapsed());
        drop(end);
        tab.still_works(2 * i as u64 + 2);
    }
}

/// Says that the page got past its scripts. A script of its own: one that takes longer than
/// `oxide_js::SCRIPT_BUDGET`, as they can on a busy computer, is stopped where it is.
const DONE: &str = "<script>document.title = 'done'</script>";

fn style(css: String) -> String {
    format!("<style>{css}</style><p class=a>text</p>")
}

#[test]
fn deep_markup() {
    let nest = |tag: &str, n: usize| format!("<title>x</title>{}deep", format!("<{tag}>").repeat(n));
    survive(&[
        ("1,000 divs", nest("div", 1000), None),
        ("100,000 divs", nest("div", 100_000), None),
        ("spans", nest("span", 50_000), None),
        ("bold", nest("b", 50_000), None),
        ("bold with ends in between", "<b><p></b>".repeat(5000), None),
        ("tables", nest("table><tr><td", 3000), None),
        ("lists", nest("ul><li", 10_000), None),
        ("flex", format!("<style>div {{ display: flex; flex-direction: column; min-height: 1px }}</style>{}", nest("div", 5000)), None),
        ("grid", format!("<style>div {{ display: grid }}</style>{}", nest("div", 5000)), None),
        ("inline-block", format!("<style>div {{ display: inline-block }}</style>{}", nest("div", 5000)), None),
        ("positioned", format!("<style>div {{ position: absolute; transform: scale(1.1) }}</style>{}", nest("div", 5000)), None),
        ("a block in inlines", nest("span", 400) + "<div>block</div>", None),
        ("svg", format!("<svg>{}</svg>", "<g>".repeat(100_000)), None),
        ("templates", nest("template", 20_000), None),
        ("end tags without names", "</>".repeat(500_000), None),
    ]);
}

#[test]
fn deep_styles() {
    let nest = |open: &str, middle: &str, n: usize| format!("{}{middle}{}", open.repeat(n), ")".repeat(n));
    let has = "<style>p { color: red }</style><p>x</p>";
    survive(&[
        ("calc()", style(format!("p {{ width: {} }}", nest("calc(", "1px", 100_000))), None),
        ("var()", style(format!("p {{ width: {} }}", nest("var(--x,", "1px", 100_000))), None),
        ("var() chain", style((0..20_000).map(|i| format!("p {{ --v{i}: var(--v{}) }}", i + 1)).collect()), None),
        (
            "var() billions",
            style(format!(
                ":root {{ --v0: x; {} }}",
                (1..60).map(|i| format!("--v{i}: var(--v{0}) var(--v{0});", i - 1)).collect::<String>()
            )),
            None,
        ),
        (":is()", style(format!("{} {{ color: red }}", nest(":is(", "p", 100_000))), None),
        (":not()", style(format!("{} {{ color: red }}", nest(":not(", "p", 100_000))), None),
        (":has()", style(format!("{} {{ color: red }}", nest(":has(", "p", 100_000))), None),
        (":has(:is())", style(format!("{} {{ color: red }}", nest(":has(:is(", "p", 1000))) + has, None),
        ("brackets", style(format!("p {{ x: {} }}", "[({".repeat(100_000))), None),
        ("blocks", style("a {".repeat(100_000)), None),
        ("@media", style("@media all {".repeat(100_000)), None),
        ("compounds", style(format!("{} {{ color: red }}", "p > ".repeat(100_000) + "p")), None),
        ("backtracking", format!("<style>{} {{ color: red }}</style>{}", ".a ".repeat(40) + ".b .a", "<div class=a>".repeat(400)), None),
        (
            "custom properties at every level",
            format!("<style>div {{ {} }}</style>{}", (0..40).map(|i| format!("--p{i}: {i};")).collect::<String>(), "<div>".repeat(1000)),
            None,
        ),
    ]);
}

#[test]
fn deep_trees_from_scripts() {
    let script = |s: &str| format!("<title>x</title><div id=r></div><script>const r = document.getElementById('r'); {s}</script>{DONE}");
    let append = |n: usize| {
        script(&format!(
            "let at = document.createElement('div'); const top = at; for (let i = 0; i < {n}; i++) {{ const d = document.createElement('div'); at.appendChild(d); at = d }} at.textContent = 'deep'; r.appendChild(top)"
        ))
    };
    let done = Some("done");
    survive(&[
        ("appendChild 1,000", append(1000), done),
        ("appendChild 20,000", append(20_000), done),
        ("innerHTML", script("r.innerHTML = '<div>'.repeat(100000)"), done),
        (
            "outerHTML of a deep tree",
            script(
                "let at = r; for (let i = 0; i < 50000; i++) { const d = document.createElement('div'); at.appendChild(d); at = d } window.s = r.outerHTML.length; const c = r.cloneNode(true)",
            ),
            done,
        ),
        (
            "shadow roots",
            script(
                "let at = r; for (let i = 0; i < 5000; i++) { const s = at.attachShadow({ mode: 'open' }); const d = document.createElement('div'); s.appendChild(d); at = d } at.textContent = 'deep'",
            ),
            done,
        ),
        (
            "document.write",
            "<title>x</title><script>document.write('<div>'.repeat(100000) + 'deep'); document.title = 'done'</script>".into(),
            done,
        ),
        (
            "a deep svg",
            script(
                "const ns = 'http://www.w3.org/2000/svg'; const s = document.createElementNS(ns, 'svg'); let at = s; for (let i = 0; i < 20000; i++) { const g = document.createElementNS(ns, 'g'); at.appendChild(g); at = g } r.appendChild(s)",
            ),
            done,
        ),
    ]);
}

#[test]
fn sizes_and_counts_that_explode() {
    let cells = |attrs: &str| format!("<table>{}</table>", format!("<tr>{}</tr>", format!("<td {attrs}>x</td>").repeat(20)).repeat(400));
    let boxes = |css: &str, n: usize| format!("<style>{css}</style><div class=c>{}</div>", "<div>x</div>".repeat(n));
    survive(&[
        ("infinite flex-grow", boxes(".c { display: flex; flex-direction: column; height: 100px } .c > * { flex-grow: 1e999; flex-basis: 1e999px }", 50), None),
        ("infinite widths", boxes(".c { display: flex; width: calc(1e999px * 1e999) } .c > * { min-width: calc(1e999px - 1e999px); max-width: calc(0 * 1e999px) }", 50), None),
        ("grid lines", boxes(".c { display: grid } .c > * { grid-area: 1 / 1 / 2147483647 / 2147483647 }", 200), None),
        ("grid spans", boxes(".c { display: grid; grid-template-columns: repeat(1000, repeat(1000, 1px)) } .c > * { grid-column: span 2147483647; grid-row: 2147483647 }", 200), None),
        ("grid of many tracks", boxes(&format!(".c {{ display: grid; grid-template-columns: {} }}", "repeat(1000, 1px) ".repeat(1000)), 200), None),
        ("spans of cells", cells("colspan=1000 rowspan=65534"), None),
        ("floats", boxes(".c > * { float: left; width: 1px; height: 1px } .c > :nth-child(3n) { float: right; width: 70% }", 5000), None),
        ("one long word", format!("<p style='width: 1px; overflow-wrap: anywhere'>{}</p>", "w".repeat(200_000)), None),
        ("sizes of images", "<img width=1e38 height=1e-38><img width=nan><svg viewBox='0 0 1e38 1e-38' width=1e38><rect width=1 height=1 /></svg><svg width=inf viewBox='nan nan nan nan'></svg>".into(), None),
        (
            "spaces around spaces",
            format!(
                "<style>div {{ position: absolute; overflow: hidden; transform: scale(1.001); width: 9px; height: 9px }} i {{ position: absolute; z-index: -1; transform: scale(2) }}</style>{}{}",
                "<div>".repeat(500),
                "<i>x</i>".repeat(20_000)
            ),
            None,
        ),
        ("font sizes", format!("<style>i {{ font-size: 100em }}</style>{}x", "<i>".repeat(100)), None),
        ("animations", style("p { animation: a 1e999s 1e999s 1e999; transition: all 1e38s -1e38s } @keyframes a { to { opacity: 0 } }".into()), None),
        ("an svg that stands for billions", format!("<svg><g id=g0><rect width=1 height=1 /></g>{}<use href='#g30' /></svg>", (1..=30).map(|i| format!("<g id=g{i}>{}</g>", format!("<use href='#g{}' />", i - 1).repeat(10))).collect::<String>()), None),
    ]);
}

/// Pages that send more than anyone could take, or run out of memory. Alone: see [`MEMORY`].
#[test]
fn floods() {
    let run = |s: &str| format!("<title>x</title><p>x</p><script>{s}</script>{DONE}");
    let done = Some("done");
    // 2000 elements like that (`NAMES`: 100 animations, `OFFSETS`: 1000 frames, `--c`:
    // thousands of shadows).
    let many = |css: &str| {
        let list = |n: usize, of: &dyn Fn(usize) -> String| (0..n).map(of).collect::<Vec<_>>().join(",");
        let css =
            css.replace("NAMES", &list(100, &|_| "k 9s".into())).replace("OFFSETS", &list(1000, &|i| format!("{}%", i as f64 / 10.0)));
        let (a, c) = (list(100, &|_| "0 0".into()), list(40, &|_| "var(--a)".into()));
        let html = format!("<title>x</title><style>html {{ --a: {a}; --c: {c} }} {css}</style>{}", "<div></div>".repeat(2000));
        // (The browser gets to that after the animations.)
        html + "<script>onload = () => { document.title = 'done' }</script>"
    };
    let alone = Tab::with(Turn::Alone(MEMORY.write().unwrap_or_else(PoisonError::into_inner)));
    survive_in(
        alone,
        &[
            ("history", run("for (let i = 0; i < 20000; i++) history.pushState(null, '', '#' + i)"), done),
            ("console", run("for (let i = 0; i < 300; i++) console.log('x'.repeat(1e6))"), done),
            ("messages", run("for (let i = 0; i < 200; i++) parent.postMessage('x'.repeat(1e7), '*')"), done),
            ("requests", run("for (let i = 0; i < 20000; i++) fetch('data:,' + i)"), done),
            (
                "cookies and storage",
                run(
                    "for (let i = 0; i < 2000; i++) { try { document.cookie = i + '=1; Max-Age=9223372036854775807'; localStorage[i] = i } catch {} }",
                ),
                done,
            ),
            (
                "animations",
                run("const all = []; for (let i = 0; i < 20000; i++) { const p = document.createElement('p'); document.body.append(p); all.push(p.animate({ width: ['0px', '1e38px'], opacity: [0, 1e300] }, { duration: 1e300, iterations: 1e300, delay: -1e300 * (i % 2) })) } for (const a of all) { try { a.reverse() } catch {} a.playbackRate = 1e-300 }"),
                done,
            ),
            (
                "keyframes",
                run("const p = document.querySelector('p'), f = Array.from({ length: 5000 }, (_, i) => ({ width: i + 'px', color: 'x'.repeat(5000) })); for (let i = 0; i < 100; i++) p.animate(f, { duration: 0.001, iterations: Infinity })"),
                done,
            ),
            (
                "transitions",
                "<title>x</title><style>* { transition: all 9s; animation: a 1ms infinite } @keyframes a { to { all: unset; width: 1e38px; transform: scale(1e38) } }</style><script>for (let i = 0; i < 20000; i++) document.body.append(document.createElement('p')); let n = 0; const go = () => { document.body.style.fontSize = n++ + 'px'; document.body.offsetWidth; if (n < 20) setTimeout(go); else document.title = 'done' }; go()</script>".to_string(),
                done,
            ),
            ("animations beyond the limit", many("div { animation: NAMES } @keyframes k { OFFSETS { width: 1px } }"), done),
            ("long values in keyframes", many("div { animation: k 9s } @keyframes k { OFFSETS { box-shadow: var(--c) } }"), done),
            (
                "long values in script animations",
                run("document.documentElement.style.cssText = '--a: 0 0' + ', 0 0'.repeat(99) + '; --c: var(--a)' + ', var(--a)'.repeat(39); const p = document.querySelector('p'), f = Array.from({ length: 1000 }, () => ({ boxShadow: 'var(--c)' })); for (let i = 0; i < 100; i++) p.animate(f, 1e6)"),
                done,
            ),
            ("extreme times", run("const a = document.querySelector('p').animate({ opacity: [0, 1] }, { duration: 1e12 }); a.currentTime = 1e12; a.playbackRate = 1e9; try { a.currentTime = 1e12 } catch {}"), done),
            ("scrollers", format!("<title>done</title><style>i {{ display: block; height: 9px; overflow: hidden }}</style>{}", "<i>x</i>".repeat(20_000)), done),
            ("documents", run("for (let i = 0; i < 200; i++) document.body.append(document.createElement('iframe'))"), done),
            ("memory in arrays", run("const all = []; for (;;) all.push(new Array(1e6).fill(1.5))"), done),
            (
                "memory in strings",
                run("let s = 'abc'; const all = []; for (;;) { s = s + s.slice(0, 1e6) + all.length; all.push([...s.slice(0, 1e6)]) }"),
                done,
            ),
            ("memory in buffers", run("const all = []; try { for (;;) all.push(new Uint8Array(1e8).fill(1)) } catch {}"), done),
        ],
    );
}

/// As deep as elements are shown, in the layouts that take most of the stack.
#[test]
fn deepest_layouts() {
    let page = |css: &str| {
        let make = "let at = document.body; for (let i = 0; i < 1100; i++) { const d = document.createElement('div'); d.append('x'); at.appendChild(d); at = d }";
        format!("<title>x</title><style>div {{ {css} }}</style><body><script>{make}; document.title = 'done'</script>")
    };
    let kinds = [
        "display: flex",
        "display: flex; flex-direction: column; min-height: 1px; height: 100%",
        "display: grid; height: 100%",
        "display: inline-block",
        "display: inline-flex",
        "display: table",
        "display: table-cell",
        "float: left",
        "position: absolute; transform: scale(1.001)",
        "position: relative; overflow: hidden; opacity: 0.99; z-index: 1",
        "display: inline",
        "display: contents",
    ];
    survive(&kinds.map(|css| (css, page(css), Some("done"))));
}

/// The limits don't get in the way of pages that are deep but normal.
#[test]
fn deep_ordinary_pages_are_shown_whole() {
    let mut tab = Tab::new();
    let html = format!("<title>x</title>{}<p>at the bottom</p>{}<p>after it</p>", "<div>".repeat(400), "</div>".repeat(400));
    let End::Shown(page, list) = tab.show(1, &html, None) else { panic!("lost") };
    assert_eq!(
        page.document.descendants(Document::ROOT).filter(|&n| page.document.element(n).is_some_and(|e| &*e.name == "div")).count(),
        400
    );
    let text: String = list
        .items
        .iter()
        .filter_map(|i| if let oxide_layout::PaintItem::Text { text, .. } = i { Some(text.as_str()) } else { None })
        .collect::<Vec<_>>()
        .join(" ");
    assert!(text.contains("at the bottom") && text.contains("after it"), "{text}");
}

/// A long selector inside a long selector: matching goes as deep as all of them together.
#[test]
fn long_selectors_in_each_other() {
    let page = |wrap: &str, levels: usize, compounds: usize| {
        let more = " + i".repeat(compounds - 1);
        let selector = (0..levels).fold(format!("i{more}"), |s, _| format!("{wrap}({s}){more}"));
        format!("<title>x</title><style>{selector} {{ color: red }}</style><p>{}</p>", "<i></i>".repeat((levels + 1) * compounds + 10))
    };
    survive(&[
        ("20 of 100", page(":is", 20, 100), None),
        ("60 of 400", page(":is", 60, 400), None),
        ("90 of 500, :not(:not())", page(":not(:not", 40, 500).replace(") +", ")) +"), None),
    ]);
}
