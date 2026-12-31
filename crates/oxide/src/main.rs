// Release builds are GUI-subsystem binaries on Windows: no console window.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use tracing_subscriber::EnvFilter;

/// mimalloc instead of the system heap, in the browser and in renderers (the same
/// executable): parsing, style and layout run 25-45% faster with it. (V8 has its own.)
#[global_allocator]
static ALLOC: mimalloc::MiMalloc = mimalloc::MiMalloc;

unsafe extern "C" {
    fn mi_option_set(option: std::ffi::c_int, value: std::ffi::c_long);
}
/// `mi_option_page_commit_on_demand`: the crate has no name for it (a test holds the number to
/// the version in use).
const COMMIT_ON_DEMAND: std::ffi::c_int = 40;

/// Has the heap ask Windows for memory as it fills, not for whole pages of up to 4 MB for
/// every size and thread: 50 to 120 MB less for a page.
fn thrifty_heap() {
    // SAFETY: a plain setter of the allocator that is linked in.
    unsafe { mi_option_set(COMMIT_ON_DEMAND, 1) };
}

const USAGE: &str = "usage: oxide [--private] [--devtools] [<url>...] | oxide --open-link <url> | oxide --dump <url> [--js] [--width <px>] [--lines <n>] [--click <selector>] [--eval <js>]... [--wait <ms>]... [--type <text>]... [--settle <ms>] [--timeout <s>] [--no-follow] [--net] [--height <px>] [--resize <w>x<h>] [--profile <dir>] [--filters <dir>]";
/// Marks a `--wait` among the evals (they run in order).
const WAIT: &str = "\u{0}wait ";
const RESIZE: &str = "\u{0}resize ";
const TYPE: &str = "\u{0}type ";

fn main() -> anyhow::Result<()> {
    thrifty_heap();
    // Logs are written without `log_internal_errors`: whoever started Oxide may have taken its
    // output and be gone, and telling of it on the error output, gone too, ends the thread.
    //
    // A renderer process (started by the browser): its own minimal entry point.
    // So is one that compiles a script.
    let entry: Option<fn() -> i32> = match std::env::args().nth(1).as_deref() {
        Some("--renderer") => Some(oxide_core::renderer::main),
        Some("--compile") => Some(oxide_core::code::main),
        _ => None,
    };
    if let Some(entry) = entry {
        tracing_subscriber::fmt()
            .with_env_filter(EnvFilter::try_from_env("OXIDE_LOG").unwrap_or_else(|_| EnvFilter::new("warn")))
            .with_writer(std::io::stderr)
            .with_target(false)
            .log_internal_errors(false)
            .init();
        std::process::exit(entry());
    }
    // The setup program asks a new version whether it runs here, before a user sees it.
    if std::env::args_os().nth(1).is_some_and(|a| a == "--self-test") {
        return self_test();
    }
    // A private window: nothing it does is told to a log, and neither is what its pages do.
    // (An address from another program never opens one.)
    let private = std::env::args_os().nth(1).is_none_or(|a| a != "--open-link") && std::env::args_os().skip(1).any(|a| a == "--private");
    if private {
        oxide_core::windows::leave_no_reports();
    }
    tracing_subscriber::fmt()
        .with_env_filter(if private {
            EnvFilter::new("off")
        } else {
            EnvFilter::try_from_env("OXIDE_LOG").unwrap_or_else(|_| EnvFilter::new("info,wgpu_core=warn,wgpu_hal=warn,naga=warn"))
        })
        .with_target(false)
        .log_internal_errors(false)
        .init();

    // Windows starts it so for a link in another program. What follows is from anywhere: it is
    // one address of the web or nothing, and never an option.
    if std::env::args_os().nth(1).is_some_and(|a| a == "--open-link") {
        return match link_of(std::env::args_os().skip(2)) {
            Some(link) => window(oxide_ui::Opening { link: Some(link), ..Default::default() }),
            None => anyhow::bail!("only an address of the web can be opened"),
        };
    }

    let mut args: Vec<String> = std::env::args().skip(1).collect();
    // A window of last time, which another one opens.
    if let [option, id] = &args[..]
        && option == "--window"
    {
        return window(oxide_ui::Opening { again: Some(id.parse()?), ..Default::default() });
    }
    let devtools = args.iter().any(|a| a == "--devtools");
    args.retain(|a| a != "--devtools" && a != "--private");
    if !args.iter().any(|a| a.starts_with("--") || a == "-h") {
        return window(oxide_ui::Opening { typed: args, devtools, private, ..Default::default() });
    }
    anyhow::ensure!(!private, "--private is for a window\n{USAGE}");
    let mut url = None;
    let mut opts = DumpOptions::default();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--dump" => url = it.next().cloned(),
            "--js" => opts.js = true,
            "--click" => {
                opts.click = it.next().cloned();
                opts.js = true;
            }
            "--eval" => {
                opts.eval.extend(it.next().cloned());
                opts.js = true;
            }
            // Between evals: let the page run for this many milliseconds.
            "--wait" => opts.eval.extend(it.next().map(|ms| format!("{WAIT}{ms}"))),
            // Between evals: keys go to the focused element, 60 ms apart (`\n` is Enter).
            "--type" => opts.eval.extend(it.next().map(|s| format!("{TYPE}{s}"))),
            "--width" => opts.width = it.next().and_then(|w| w.parse().ok()).unwrap_or(opts.width),
            "--height" => opts.height = it.next().and_then(|h| h.parse().ok()),
            // Between evals too: the window changes size.
            "--resize" if !opts.eval.is_empty() => opts.eval.extend(it.next().map(|s| format!("{RESIZE}{s}"))),
            "--resize" => {
                opts.resize = it.next().and_then(|s| s.split_once('x').and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?))))
            }
            "--lines" => opts.lines = it.next().and_then(|n| n.parse().ok()).unwrap_or(opts.lines),
            "--settle" => opts.settle_ms = it.next().and_then(|n| n.parse().ok()).unwrap_or(opts.settle_ms),
            "--timeout" => opts.timeout_s = it.next().and_then(|n| n.parse().ok()).unwrap_or(opts.timeout_s),
            "--no-follow" => opts.follow = false,
            "--net" => opts.net = true,
            // Cookies and storage of a browser profile (nothing is kept without one).
            "--filters" => opts.filters = it.next().map(std::path::PathBuf::from),
            "--profile" => opts.profile = it.next().map(std::path::PathBuf::from),
            "-h" | "--help" => {
                println!("{USAGE}");
                return Ok(());
            }
            other => anyhow::bail!("unknown argument `{other}`\n{USAGE}"),
        }
    }
    let Some(url) = url else { anyhow::bail!(USAGE) };
    anyhow::ensure!(opts.js || opts.filters.is_none(), "--filters needs --js");
    // Laying a deep page out takes more stack than a main thread has everywhere.
    let run = move || dump(&url, &opts);
    let thread = std::thread::Builder::new().name("oxide-dump".into()).stack_size(oxide_css::style::STACK_SIZE).spawn(run)?;
    thread.join().map_err(|_| anyhow::anyhow!("Oxide couldn't process this page"))?
}

/// Opens a window, after a new version was put in place if one is ready.
fn window(opening: oxide_ui::Opening) -> anyhow::Result<()> {
    use oxide_setup::start;
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let profile = oxide_core::profile::Profile::default_dir();
    if start::begin(&args, opening.again.is_none(), profile.as_deref()) == start::Start::Leave {
        return Ok(());
    }
    oxide_net::schema::keep_copies(start::on_trial());
    oxide_ui::run_with_options(opening)?;
    anyhow::ensure!(!start::on_trial() || !oxide_net::schema::failed_on_trial(), "this version can't use the profile that is there");
    start::end();
    Ok(())
}

/// Whether this program can show a page here: its process and its script engine start, and
/// what they make can be laid out. Opens no window and touches no profile.
fn self_test() -> anyhow::Result<()> {
    let url = url::Url::parse("data:text/html,<p id=a>no</p><script>a.textContent=[6,7].reduce((x,y)=>x*y)</script>")?;
    let media = oxide_css::media::MediaContext { width: 800.0, height: 600.0, ..Default::default() };
    // (Waits for what the script writes, not for a time: on a busy computer it comes late, and
    // a version that fails this is taken back. The setup program gives up after a minute.)
    let page = load_with_scripts(url, media, &DumpOptions { until: Some("42"), timeout_s: 45, ..Default::default() })?;
    let mut text = oxide_gfx::TextSystem::new();
    let mut m = oxide_ui::webview::PageMeasurer::new(&mut text);
    let (list, _) = oxide_layout::layout_document(&page.document, &page.styles, 800.0, 600.0, &mut m, &|_| None);
    anyhow::ensure!(page.dump(100).contains("42") && list.height > 0.0, "a page doesn't come out right");
    oxide_core::profile::Profile::in_memory()?;
    Ok(())
}

/// The one address another program gave. More than one argument means that the address broke
/// out of its quotes.
fn link_of(mut args: impl Iterator<Item = std::ffi::OsString>) -> Option<url::Url> {
    let link = args.next()?.into_string().ok()?;
    args.next().is_none().then(|| oxide_core::windows::link_from_outside(&link)).flatten()
}

/// `--dump` settings.
struct DumpOptions {
    width: f32,
    /// Viewport height (default: 0.625 × width).
    height: Option<f32>,
    /// A new viewport size sent once the page has loaded, as a window does when it
    /// learns its real size.
    resize: Option<(f32, f32)>,
    profile: Option<std::path::PathBuf>,
    lines: usize,
    js: bool,
    click: Option<String>,
    /// Expressions evaluated in the page after it settles; their values are printed.
    eval: Vec<String>,
    /// Block ads with the lists in this folder (it is filled if it is empty).
    filters: Option<std::path::PathBuf>,
    /// How long the page must stay unchanged to count as settled.
    settle_ms: u64,
    /// Settled is a page that shows this text, and no other.
    until: Option<&'static str>,
    /// Overall time limit for loading (all navigations together).
    timeout_s: u64,
    /// Follow navigations the page's scripts ask for, as a tab would.
    follow: bool,
    /// List the requests the page made (as DevTools' Network panel does).
    net: bool,
}

impl Default for DumpOptions {
    fn default() -> Self {
        Self {
            width: 1280.0,
            height: None,
            resize: None,
            profile: None,
            filters: None,
            lines: 200,
            js: false,
            click: None,
            eval: Vec::new(),
            settle_ms: 1500,
            until: None,
            timeout_s: 30,
            follow: true,
            net: false,
        }
    }
}

/// Most script navigations `--dump` follows before it stops at the current page.
const MAX_FOLLOWED_NAVIGATIONS: usize = 5;

/// Loads through the real loader and script thread; returns the page after scripts
/// settle (no DOM snapshot for `settle`). Script navigations are followed like a tab
/// follows them (same loader, so the same cookie jar), up to a limit.
fn load_with_scripts(
    url: url::Url,
    mut media: oxide_css::media::MediaContext,
    opts: &DumpOptions,
) -> anyhow::Result<std::sync::Arc<oxide_core::page::Page>> {
    use oxide_core::loader::{LoadEvent, Loader};
    use std::time::{Duration, Instant};
    let mut loader = Loader::with_profile(oxide_net::HttpsMode::HttpsOnly, std::sync::Arc::new(|| {}), opts.profile.as_deref())?;
    loader.set_renderer(oxide_core::script::RendererMode::default_for_app());
    if let Some(dir) = &opts.filters {
        let filters = loader.start_filters(dir.clone(), |_| {});
        let until = Instant::now() + Duration::from_secs(30);
        while Instant::now() < until && (filters.status().updating) {
            std::thread::sleep(Duration::from_millis(5));
        }
        println!("filters: {:?}", filters.status());
    }
    let tab = oxide_core::TabId(1);
    let mut nav = 1;
    loader.start(tab, nav, url, media);
    let mut page: Option<std::sync::Arc<oxide_core::page::Page>> = None;
    let mut frames = oxide_core::frames::FrameTree::without_frames();
    let mut followed = 0;
    let mut resize = opts.resize;
    let deadline = Instant::now() + Duration::from_secs(opts.timeout_s);
    let settle = Duration::from_millis(opts.settle_ms);
    // Like a window, lay each snapshot out and tell the page its geometry (scripts
    // that size things from it, such as grids, need it).
    let mut text = oxide_gfx::TextSystem::new();
    let mut laid_out = None;
    let mut last_change = Instant::now();
    'load: while Instant::now() < deadline {
        for e in loader.drain() {
            match e {
                LoadEvent::Done { nav: n, result, .. } if n == nav => {
                    page = Some(result?);
                    if let Some((w, h)) = resize.take() {
                        media = oxide_css::media::MediaContext { width: w, height: h, ..media };
                        loader.set_viewport(tab, media);
                    }
                    last_change = Instant::now();
                }
                LoadEvent::Updated { nav: n, page: p, .. } if n == nav => {
                    page = Some(p);
                    last_change = Instant::now();
                }
                LoadEvent::Navigate { nav: n, url, post, .. } if n == nav => {
                    println!("script navigation requested: {url}");
                    let base = page.as_ref().map(|p| p.url.clone());
                    let target = match &base {
                        Some(b) => b.join(&url).ok(),
                        None => url::Url::parse(&url).ok(),
                    };
                    if opts.follow
                        && followed < MAX_FOLLOWED_NAVIGATIONS
                        && let Some(target) = target
                    {
                        followed += 1;
                        nav += 1;
                        let by = page.take().map(|p| p.site());
                        last_change = Instant::now();
                        loader.start_with(tab, nav, target, post, by, media);
                        continue 'load;
                    }
                }
                _ => {}
            }
        }
        if let Some(p) = &page {
            frames.sync(tab, nav, p, &mut loader);
            tell_geometry(&loader, tab, p, &media, &mut text, &mut laid_out);
        }
        let settled = |p: &oxide_core::page::Page| match opts.until {
            Some(text) => p.dump(opts.lines).contains(text),
            None => last_change.elapsed() > settle && loader.host(tab).is_none_or(|h| h.scripts_ran()),
        };
        if page.as_ref().is_some_and(|p| settled(p)) {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let mut page = page.ok_or_else(|| anyhow::anyhow!("timed out"))?;
    if let Some(log) = loader.devtools_log(tab) {
        for e in log.lock().console.iter().filter(|e| e.level == oxide_core::devtools::LogLevel::Error) {
            println!("console error: {}", e.text);
        }
    }
    if opts.net
        && let Some(log) = loader.devtools_log(tab)
    {
        for r in &log.lock().network {
            let status = r.status.map_or_else(|| r.error.clone().unwrap_or_default(), |s| s.to_string());
            println!("net {} {status} {}B {:?} {}", r.method, r.bytes, r.elapsed, r.url);
        }
    }
    for src in &opts.eval {
        let typed: Option<Vec<char>> = src.strip_prefix(TYPE).map(|t| t.replace("\\n", "\n").chars().collect());
        let wait = src.strip_prefix(WAIT).map(|ms| ms.parse().unwrap_or(0));
        if let Some(ms) = wait.or(typed.as_ref().map(|t| 60 * t.len() as u64)) {
            let started = Instant::now();
            let until = started + Duration::from_millis(ms);
            let mut keys = typed.iter().flatten().enumerate().peekable();
            while Instant::now() < until {
                while let Some((_, c)) = keys.next_if(|(i, _)| started.elapsed() >= Duration::from_millis(60 * *i as u64)) {
                    let key = if *c == '\n' { "Enter".to_string() } else { c.to_string() };
                    let text = Some(if *c == '\n' { "\r".to_string() } else { key.clone() });
                    let key = oxide_core::script::KeyInput { key, code: String::new(), text, mods: Default::default(), repeat: false };
                    for down in [true, false] {
                        loader.send(tab, oxide_core::script::HostMsg::Key { down, key: key.clone() });
                    }
                }
                for e in loader.drain() {
                    if let LoadEvent::Updated { nav: n, page: p, .. } = e
                        && n == nav
                    {
                        page = p;
                    }
                }
                tell_geometry(&loader, tab, &page, &media, &mut text, &mut laid_out);
                std::thread::sleep(Duration::from_millis(20));
            }
            println!("{} {ms} ms", if typed.is_some() { "typed for" } else { "waited" });
            continue;
        }
        if let Some(size) = src.strip_prefix(RESIZE) {
            if let Some((w, h)) = size.split_once('x').and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?))) {
                media = oxide_css::media::MediaContext { width: w, height: h, ..media };
                loader.set_viewport(tab, media);
                println!("resized to {size}");
            }
            continue;
        }
        let Some(log) = loader.devtools_log(tab) else { break };
        if !loader.eval(tab, src) {
            println!("eval: the page has no live script host");
            break;
        }
        let until = Instant::now() + Duration::from_secs(90);
        let mut answer = None;
        while answer.is_none() && Instant::now() < until {
            // Snapshots published meanwhile replace the page that gets printed.
            for e in loader.drain() {
                if let LoadEvent::Updated { nav: n, page: p, .. } = e
                    && n == nav
                {
                    page = p;
                }
            }
            tell_geometry(&loader, tab, &page, &media, &mut text, &mut laid_out);
            // The answer is the first result after this input (the console is a ring, so
            // positions aren't stable).
            answer = {
                let console = &log.lock().console;
                let input = console.iter().rposition(|e| e.source == oxide_core::devtools::ConsoleSource::Input && e.text == *src);
                console
                    .iter()
                    .skip(input.map_or(usize::MAX, |i| i + 1))
                    .find(|e| e.source == oxide_core::devtools::ConsoleSource::Result)
                    .map(|e| format!("{}{}", if e.level == oxide_core::devtools::LogLevel::Error { "error: " } else { "" }, e.text))
            };
            std::thread::sleep(Duration::from_millis(20));
        }
        println!("eval {src}\n  => {}", answer.unwrap_or_else(|| "(no answer)".into()));
    }
    let click = opts.click.as_deref();
    // `--click <selector>`: click the first match and report what the page does.
    if let Some(sel) = click {
        let list =
            oxide_css::selector::parse_list(&oxide_css::parser::parse_values(sel)).ok_or_else(|| anyhow::anyhow!("invalid selector"))?;
        let doc = &page.document;
        let node = doc
            .descendants(oxide_html::Document::ROOT)
            .find(|&n| doc.element(n).is_some() && list.iter().any(|s| s.matches(doc, n)))
            .ok_or_else(|| anyhow::anyhow!("no element matches {sel}"))?;
        println!("clicking {sel} ({node:?}); page thread: {}", loader.has_host(tab));
        loader.send(tab, oxide_core::script::HostMsg::Click(node));
        let until = Instant::now() + Duration::from_secs(3);
        while Instant::now() < until {
            for e in loader.drain() {
                match e {
                    LoadEvent::Navigate { url, .. } => println!("-> navigate {url}"),
                    LoadEvent::Updated { .. } => println!("-> DOM updated"),
                    _ => {}
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    Ok(page)
}

/// Fetches, parses and styles a page without opening a window.
fn dump(input: &str, opts: &DumpOptions) -> anyhow::Result<()> {
    // Headless: media plays silently (its clock runs on wall time).
    oxide_core::media::AUDIO_OUTPUT.store(false, std::sync::atomic::Ordering::Relaxed);
    let (width, lines, js, click) = (opts.width, opts.lines, opts.js, opts.click.as_deref());
    let url = url::Url::parse(&oxide_core::resolve_input(input))?;
    let media = oxide_css::media::MediaContext { width, height: opts.height.unwrap_or(width * 0.625), ..Default::default() };
    let page = if js { load_with_scripts(url, media, opts)? } else { std::sync::Arc::new(oxide_core::page::load_blocking(url, media)?) };
    let s = &page.stats;
    println!("{} {} {}", page.http_version, page.status, page.url);
    println!("title:  {}", page.title.as_deref().unwrap_or("(none)"));
    println!(
        "bytes:  {} KiB document, {} KiB CSS ({} sheets, {} failed){}",
        s.bytes / 1024,
        s.subresource_bytes / 1024,
        s.stylesheets,
        s.stylesheet_failures,
        if s.from_cache { ", cached" } else { "" }
    );
    println!("tree:   {} nodes, {} elements, {} style rules, {} selector matches", s.nodes, s.elements, s.style_rules, s.selectors_matched);
    println!("time:   fetch {:?} · parse {:?} · css {:?} · style {:?} · total {:?}", s.fetch, s.parse, s.subresources, s.style, s.total);
    // Layout with the real font stack (CPU only). The second run shows warm-cache cost.
    let mut text = oxide_gfx::TextSystem::new();
    for pass in ["cold", "warm"] {
        let t = std::time::Instant::now();
        let mut m = oxide_ui::webview::PageMeasurer::new(&mut text);
        let (list, ls) = oxide_layout::layout_document(&page.document, &page.styles, width, media.height, &mut m, &|_| None);
        println!(
            "layout: {pass}: {:?} ({} boxes, {} paint items, page {}x{}, {} links)",
            t.elapsed(),
            ls.boxes,
            ls.paint_items,
            list.width,
            list.height.round(),
            list.links.len()
        );
        // With --click: report what the pointer would actually hit at the target's centre.
        if let (Some(sel), "warm") = (click, pass) {
            let doc = &page.document;
            let parsed = oxide_css::selector::parse_list(&oxide_css::parser::parse_values(sel)).unwrap_or_default();
            let target =
                doc.descendants(oxide_html::Document::ROOT).find(|&n| doc.element(n).is_some() && parsed.iter().any(|s| s.matches(doc, n)));
            if let Some(r) = target.and_then(|t| list.geometry.box_of(t, &oxide_layout::Scrolled::NOT)) {
                let (x, y) = (r.x + r.w / 2.0, r.y + r.h / 2.0);
                let hit = list.hit_at(x, y);
                let describe = |n: oxide_html::NodeId| {
                    doc.element(n).map_or("?".to_string(), |e| {
                        format!(
                            "<{}{}{}>",
                            e.name,
                            e.id.as_ref().map(|i| format!("#{i}")).unwrap_or_default(),
                            e.classes.iter().map(|c| format!(".{c}")).collect::<String>()
                        )
                    })
                };
                println!("hit test at ({x:.0}, {y:.0}): {:?} {}", hit, hit.map(describe).unwrap_or_default());
                if let Some(h) = hit {
                    let chain: Vec<String> = doc.ancestors(h).take(6).map(describe).collect();
                    println!("  ancestors: {}", chain.join(" < "));
                }
            }
        }
    }
    println!();
    print!("{}", page.dump(lines));
    Ok(())
}

/// Lays a new snapshot (or window width) out and tells the page its geometry.
fn tell_geometry(
    loader: &oxide_core::loader::Loader,
    tab: oxide_core::TabId,
    page: &std::sync::Arc<oxide_core::page::Page>,
    media: &oxide_css::media::MediaContext,
    text: &mut oxide_gfx::TextSystem,
    laid_out: &mut Option<(*const oxide_core::page::Page, f32, f32, u64)>,
) {
    let now = Some((std::sync::Arc::as_ptr(page), media.width, media.height, page.fonts.version()));
    if *laid_out == now {
        return;
    }
    *laid_out = now;
    let coming = oxide_ui::webview::register_fonts(text, page);
    let mut m = oxide_ui::webview::PageMeasurer::new(text);
    let (mut list, _) = oxide_layout::layout_document(&page.document, &page.styles, media.width, media.height, &mut m, &|_| None);
    let geometry = std::sync::Arc::make_mut(&mut list.geometry);
    m.note_fonts(&mut geometry.fonts);
    geometry.fonts_coming = coming;
    let msg = oxide_core::script::HostMsg::Layout {
        revision: list.revision,
        pictures: u64::MAX,
        geometry: list.geometry.clone(),
        width: list.width,
        height: list.height,
    };
    loader.send(tab, msg);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The options around it have the values the allocator gives them: the number is still right.
    #[test]
    fn the_heap_option_is_the_one_meant() {
        unsafe extern "C" {
            fn mi_option_get(option: std::ffi::c_int) -> std::ffi::c_long;
        }
        // SAFETY: a plain getter of the allocator that is linked in.
        let get = |o| unsafe { mi_option_get(COMMIT_ON_DEMAND + o) };
        // Full pages kept, candidates, address bits (3 before it is the page map), itself, and
        // the pages taken back from the same and from other threads.
        assert_eq!([get(-4), get(-3), get(-2), get(1), get(2)], [2, 4, 0, -1, 32]);
        thrifty_heap();
        assert_eq!(get(0), 1);
    }

    #[test]
    fn a_link_brings_no_options() {
        let of = |args: &[&str]| link_of(args.iter().map(Into::into)).map(String::from);
        assert_eq!(of(&["https://example.com/a?b"]).as_deref(), Some("https://example.com/a?b"));
        for bad in [
            &[][..],
            &["--renderer"],
            &["--dump", "https://example.com/"],
            &["https://example.com/", "--renderer"],
            &["https://example.com/", "https://example.org/"],
            &["oxide://settings"],
            &["file:///C:/Windows/win.ini"],
        ] {
            assert_eq!(of(bad), None, "{bad:?}");
        }
    }
}
