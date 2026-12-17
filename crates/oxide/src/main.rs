// Release builds are GUI-subsystem binaries on Windows: no console window.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use tracing_subscriber::EnvFilter;

const USAGE: &str = "usage: oxide [--devtools] [<url>...] | oxide --dump <url> [--js] [--width <px>] [--lines <n>]";

fn main() -> anyhow::Result<()> {
    // A renderer process (started by the browser): its own minimal entry point.
    if std::env::args().nth(1).as_deref() == Some("--renderer") {
        tracing_subscriber::fmt()
            .with_env_filter(EnvFilter::try_from_env("OXIDE_LOG").unwrap_or_else(|_| EnvFilter::new("warn")))
            .with_writer(std::io::stderr)
            .with_target(false)
            .init();
        std::process::exit(oxide_core::renderer::main());
    }
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_env("OXIDE_LOG").unwrap_or_else(|_| EnvFilter::new("info,wgpu_core=warn,wgpu_hal=warn,naga=warn")),
        )
        .with_target(false)
        .init();

    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let devtools = args.iter().any(|a| a == "--devtools");
    args.retain(|a| a != "--devtools");
    if !args.iter().any(|a| a.starts_with("--") || a == "-h") {
        return oxide_ui::run_with_options(args, devtools);
    }
    let mut url = None;
    let mut width = 1280.0;
    let mut lines = 200;
    let mut js = false;
    let mut click: Option<String> = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--dump" => url = it.next().cloned(),
            "--js" => js = true,
            "--click" => {
                click = it.next().cloned();
                js = true;
            }
            "--width" => width = it.next().and_then(|w| w.parse().ok()).unwrap_or(width),
            "--lines" => lines = it.next().and_then(|n| n.parse().ok()).unwrap_or(lines),
            "-h" | "--help" => {
                println!("{USAGE}");
                return Ok(());
            }
            other => anyhow::bail!("unknown argument `{other}`\n{USAGE}"),
        }
    }
    let Some(url) = url else { anyhow::bail!(USAGE) };
    dump(&url, width, lines, js, click.as_deref())
}

/// Loads through the real loader and script thread; returns the page after scripts
/// settle (no DOM snapshot for `settle`).
fn load_with_scripts(
    url: url::Url,
    media: oxide_css::media::MediaContext,
    click: Option<&str>,
) -> anyhow::Result<std::sync::Arc<oxide_core::page::Page>> {
    use oxide_core::loader::{LoadEvent, Loader};
    use std::time::{Duration, Instant};
    let mut loader = Loader::new(oxide_net::HttpsMode::HttpsOnly, std::sync::Arc::new(|| {}))?;
    loader.set_renderer(oxide_core::script::RendererMode::default_for_app());
    let tab = oxide_core::TabId(1);
    loader.start(tab, 1, url, media);
    let mut page = None;
    let deadline = Instant::now() + Duration::from_secs(30);
    let settle = Duration::from_millis(1500);
    let mut last_change = Instant::now();
    while Instant::now() < deadline {
        for e in loader.drain() {
            match e {
                LoadEvent::Done { result, .. } => {
                    page = Some(result?);
                    last_change = Instant::now();
                }
                LoadEvent::Updated { page: p, .. } => {
                    page = Some(p);
                    last_change = Instant::now();
                }
                LoadEvent::Navigate { url, .. } => println!("script navigation requested: {url}"),
                _ => {}
            }
        }
        if page.is_some() && last_change.elapsed() > settle {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let page = page.ok_or_else(|| anyhow::anyhow!("timed out"))?;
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
fn dump(input: &str, width: f32, lines: usize, js: bool, click: Option<&str>) -> anyhow::Result<()> {
    let url = url::Url::parse(&oxide_core::resolve_input(input))?;
    let media = oxide_css::media::MediaContext { width, height: width * 0.625, ..Default::default() };
    let page = if js { load_with_scripts(url, media, click)? } else { std::sync::Arc::new(oxide_core::page::load_blocking(url, media)?) };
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
        let (list, ls) = oxide_layout::layout_document(&page.document, &page.styles, width, width * 0.625, &mut m, &|_| None);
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
            if let Some((r, _)) = target.and_then(|t| list.hits.iter().find(|(_, n)| *n == t)) {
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
