//! Criterion benchmarks for Oxide's HTML parsing, CSS parsing, cascade/style resolution,
//! incremental hover/subtree restyling, and layout pipeline on generated small and large pages.

use std::hint::black_box;

/// The allocator the browser ships with (`crates/oxide/src/main.rs`).
#[global_allocator]
static ALLOC: mimalloc::MiMalloc = mimalloc::MiMalloc;

use criterion::{BatchSize, BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use oxide_bench::{page_css, page_html};
use oxide_css::{ElementState, Restyler, StyleContext, Styles, Stylesheet, compute_styles, parse_stylesheet};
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
            let hover = StyleContext { state: ElementState { hover: Some(f.link_id), ..ElementState::NONE }, ..ctx };
            let changed = |change: &dyn Fn(&mut Document)| {
                let mut doc = f.doc.clone();
                change(&mut doc);
                doc
            };
            let card = f.doc.children(f.main_id).filter(|&n| f.doc.element(n).is_some()).nth(20).expect("cards");
            // The small changes a page's scripts make.
            let cases = [
                ("hover", f.doc.clone(), hover),
                ("class", changed(&|d| d.set_attr(card, "class", "card card-3 picked")), ctx),
                ("style", changed(&|d| d.set_attr(card, "style", "width: 200px")), ctx),
                ("inherited", changed(&|d| d.set_attr(card, "style", "color: red")), ctx),
                ("text", changed(&|d| d.set_text_content(f.link_id, "x")), ctx),
                ("insert", changed(&|d| d.set_inner_html(card, "<h2 class=title><a href=/watch>x</a></h2>")), ctx),
            ];
            for (name, doc, ctx) in cases {
                let mut restyler = Restyler::default();
                restyler.restyle(&f.doc, &f.styles, &doc, &[&f.sheet], &ctx);
                group.bench_function(BenchmarkId::new(name, f.label), |b| {
                    b.iter(|| restyler.restyle(black_box(&f.doc), black_box(&f.styles), black_box(&doc), &[&f.sheet], &ctx));
                });
            }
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
        // Again after a word changed in the middle.
        let mut group = c.benchmark_group("relayout");
        for f in &fixtures {
            let texts: Vec<_> = f.doc.descendants(oxide_html::Document::ROOT).filter(|n| f.doc.node(*n).text().is_some()).collect();
            let mut doc = f.doc.clone();
            let form = oxide_html::FormState::default();
            let (mut known, mut n) = (oxide_layout::Layouter::default(), 0);
            group.bench_function(BenchmarkId::from_parameter(f.label), |b| {
                b.iter(|| {
                    n += 1;
                    doc.set_data(texts[texts.len() / 2], &format!("word {n}"));
                    known.layout(&doc, &f.styles, &form, 1280.0, 800.0, &mut FixedMeasurer, &|_| None)
                });
            });
        }
        group.finish();
    }
}

criterion_group!(benches, bench_pipeline);
criterion_main!(benches);
