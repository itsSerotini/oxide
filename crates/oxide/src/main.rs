// Release builds are GUI-subsystem binaries on Windows: no console window.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use tracing_subscriber::EnvFilter;

const USAGE: &str = "usage: oxide [<url>...] | oxide --dump <url> [--width <px>] [--lines <n>]";

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_env("OXIDE_LOG")
                .unwrap_or_else(|_| EnvFilter::new("info,wgpu_core=warn,wgpu_hal=warn,naga=warn")),
        )
        .with_target(false)
        .init();

    let args: Vec<String> = std::env::args().skip(1).collect();
    if !args.iter().any(|a| a.starts_with("--") || a == "-h") {
        return oxide_ui::run_with(args);
    }
    let mut url = None;
    let mut width = 1280.0;
    let mut lines = 200;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--dump" => url = it.next().cloned(),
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
    dump(&url, width, lines)
}

/// Fetches, parses and styles a page without opening a window.
fn dump(input: &str, width: f32, lines: usize) -> anyhow::Result<()> {
    let url = url::Url::parse(&oxide_core::resolve_input(input))?;
    let media = oxide_css::media::MediaContext { width, height: width * 0.625, ..Default::default() };
    let page = oxide_core::page::load_blocking(url, media)?;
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
    println!(
        "tree:   {} nodes, {} elements, {} style rules, {} selector matches",
        s.nodes, s.elements, s.style_rules, s.selectors_matched
    );
    println!(
        "time:   fetch {:?} · parse {:?} · css {:?} · style {:?} · total {:?}",
        s.fetch, s.parse, s.subresources, s.style, s.total
    );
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
    }
    println!();
    print!("{}", page.dump(lines));
    Ok(())
}
