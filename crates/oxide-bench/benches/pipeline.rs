//! Criterion benchmarks for Oxide's HTML parsing, CSS parsing, cascade/style resolution,
//! incremental hover/subtree restyling, and layout pipeline on generated small and large pages.

use std::hint::black_box;

/// The allocator the browser ships with (`crates/oxide/src/main.rs`).
#[global_allocator]
static ALLOC: mimalloc::MiMalloc = mimalloc::MiMalloc;

use criterion::{BatchSize, BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use oxide_bench::{page_css, page_html};
use oxide_css::{ElementState, StyleContext, Styles, Stylesheet, compute_styles, parse_stylesheet, restyle_for_state, restyle_subtrees};
use oxide_html::{Document, NodeId};
use oxide_layout::{FixedMeasurer, layout_document};

struct Fixture {
    label: &'static str,
    large: bool,
    html: String,
    css: String,
    doc: Document,
    sheet: Stylesheet,
    styles: Styles,
    link_id: NodeId,
    main_id: NodeId,
}

impl Fixture {
    fn new(label: &'static str, large: bool, articles: usize, rules: usize) -> Self {
        let html = page_html(articles);
        let css = page_css(rules);
        let doc = oxide_html::parse(&html);
        let sheet = parse_stylesheet(&css);
        let ctx = StyleContext::default();
        let styles = compute_styles(&doc, &[&sheet], &ctx);
        let link_id = find_link(&doc);
        let main_id = find_element(&doc, "main");
        Self { label, large, html, css, doc, sheet, styles, link_id, main_id }
    }
}

fn find_element(doc: &Document, tag: &str) -> NodeId {
    (0..doc.len() as u32)
        .map(NodeId)
        .find(|&id| doc.element(id).is_some_and(|e| &*e.name == tag))
        .expect("fixture missing expected element")
}

fn find_link(doc: &Document) -> NodeId {
    (0..doc.len() as u32)
        .map(NodeId)
        .find(|&id| doc.element(id).is_some_and(|e| &*e.name == "a" && e.attr("href").is_some_and(|h| h.starts_with("/watch"))))
        .unwrap_or_else(|| find_element(doc, "a"))
}

fn build_fixtures() -> [Fixture; 2] {
    [Fixture::new("small", false, 50, 200), Fixture::new("large", true, 1000, 3000)]
}

fn bench_pipeline(c: &mut Criterion) {
    let fixtures = build_fixtures();

    {
        let mut group = c.benchmark_group("html_parse");
        for f in &fixtures {
            if f.large {
                group.sample_size(10);
            }
            group.throughput(Throughput::Bytes(f.html.len() as u64));
            group.bench_with_input(BenchmarkId::from_parameter(f.label), f.html.as_str(), |b, html| {
                b.iter(|| oxide_html::parse(black_box(html)));
            });
        }
        group.finish();
    }

    {
        let mut group = c.benchmark_group("css_parse");
        for f in &fixtures {
            if f.large {
                group.sample_size(10);
            }
            group.throughput(Throughput::Bytes(f.css.len() as u64));
            group.bench_with_input(BenchmarkId::from_parameter(f.label), f.css.as_str(), |b, css| {
                b.iter(|| parse_stylesheet(black_box(css)));
            });
        }
        group.finish();
    }

    {
        let mut group = c.benchmark_group("style");
        let ctx = StyleContext::default();
        for f in &fixtures {
            if f.large {
                group.sample_size(10);
            }
            group.throughput(Throughput::Elements(f.doc.len() as u64));
            group.bench_with_input(BenchmarkId::from_parameter(f.label), f, |b, f| {
                b.iter(|| compute_styles(black_box(&f.doc), black_box(&[&f.sheet]), black_box(&ctx)));
            });
        }
        group.finish();
    }

    {
        let mut group = c.benchmark_group("restyle");
        let ctx = StyleContext::default();
        for f in &fixtures {
            if f.large {
                group.sample_size(10);
            }
            let ctx_hover = StyleContext { state: ElementState { hover: Some(f.link_id), ..ElementState::NONE }, ..ctx };
            group.bench_with_input(BenchmarkId::new("hover", f.label), f, |b, f| {
                b.iter_batched(
                    || f.styles.clone(),
                    |mut styles| {
                        let count = restyle_for_state(black_box(&f.doc), black_box(&[&f.sheet]), black_box(&ctx_hover), &mut styles);
                        black_box((count, styles))
                    },
                    BatchSize::SmallInput,
                );
            });
            group.bench_with_input(BenchmarkId::new("subtrees", f.label), f, |b, f| {
                b.iter_batched(
                    || f.styles.clone(),
                    |mut styles| {
                        let count = restyle_subtrees(
                            black_box(&f.doc),
                            black_box(&[&f.sheet]),
                            black_box(&ctx),
                            &mut styles,
                            black_box(&[f.main_id]),
                        );
                        black_box((count, styles))
                    },
                    BatchSize::SmallInput,
                );
            });
        }
        group.finish();
    }

    {
        let mut group = c.benchmark_group("layout");
        for f in &fixtures {
            if f.large {
                group.sample_size(10);
            }
            group.throughput(Throughput::Elements(f.doc.len() as u64));
            group.bench_with_input(BenchmarkId::from_parameter(f.label), f, |b, f| {
                b.iter(|| layout_document(black_box(&f.doc), black_box(&f.styles), 1280.0, 800.0, &mut FixedMeasurer, &|_| None));
            });
        }
        group.finish();
    }
}

criterion_group!(benches, bench_pipeline);
criterion_main!(benches);
