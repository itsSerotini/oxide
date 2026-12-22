//! Deterministic fixture generators for Oxide's benchmark suite.
//!
//! HTML documents, CSS stylesheets, and bundler-shaped JavaScript programs are generated
//! procedurally from fixed seeds so benchmarks require no saved web pages, produce identical
//! inputs across runs, and execute completely offline.

use std::fmt::Write as _;

/// Minimal deterministic xorshift64 PRNG so fixtures need no external `rand` dependency.
struct Rng(u64);

impl Rng {
    const fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn range(&mut self, bound: usize) -> usize {
        (self.next_u64() % (bound as u64)) as usize
    }

    fn pick<'a>(&mut self, items: &'a [&'a str]) -> &'a str {
        items[self.range(items.len())]
    }
}

const WORDS: &[&str] = &[
    "lorem",
    "ipsum",
    "dolor",
    "sit",
    "amet",
    "consectetur",
    "adipiscing",
    "elit",
    "sed",
    "do",
    "eiusmod",
    "tempor",
    "incididunt",
    "ut",
    "labore",
    "et",
    "dolore",
    "magna",
    "aliqua",
    "enim",
    "ad",
    "minim",
    "veniam",
    "quis",
    "nostrud",
    "exercitation",
    "ullamco",
    "laboris",
    "nisi",
    "aliquip",
    "ex",
    "ea",
    "commodo",
    "consequat",
    "duis",
    "aute",
    "irure",
    "reprehenderit",
    "voluptate",
    "velit",
    "esse",
    "cillum",
    "fugiat",
    "nulla",
    "pariatur",
    "render",
    "layout",
    "engine",
    "frame",
    "stream",
    "video",
    "shader",
    "cache",
    "parser",
    "style",
    "cascade",
    "signal",
    "network",
    "packet",
    "thread",
    "worker",
    "module",
    "bundle",
    "script",
];

const CHANNELS: &[&str] = &[
    "Systems Weekly",
    "Rust Foundry",
    "Browser Lab",
    "Graphics Core",
    "Packet Stream",
    "Kernel Notes",
    "Layout Guild",
    "Bytecode FM",
    "Pixel Forge",
    "Compiler Corner",
];

const NAV_ITEMS: &[(&str, &str)] = &[
    ("/home", "Home"),
    ("/trending", "Trending"),
    ("/subscriptions", "Subscriptions"),
    ("/news", "News"),
    ("/tech", "Technology"),
    ("/science", "Science"),
    ("/gaming", "Gaming"),
    ("/music", "Music"),
    ("/live", "Live"),
    ("/library", "Library"),
];

const DISPLAYS: &[&str] = &["block", "inline-block", "flex"];

/// Generates a deterministic news/video-site-like ASCII HTML document with `articles` cards.
///
/// Includes a navigation header, a `<main class="grid">` of `<article>` cards with images,
/// headings, metadata, inline-formatted descriptions, periodic bullet lists, and a footer table.
pub fn page_html(articles: usize) -> String {
    let mut rng = Rng::new(0x517c_c1b7_2722_0a95);
    let mut out = String::with_capacity(2048 + articles * 640);

    out.push_str(
        "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n<title>Oxide Media Feed</title>\n</head>\n<body>\n<header>\n<nav>\n",
    );
    for (href, label) in NAV_ITEMS {
        let _ = writeln!(out, "<a class=\"nav-link\" href=\"{href}\">{label}</a>");
    }
    out.push_str("</nav>\n</header>\n<main class=\"grid\">\n");

    for n in 0..articles {
        let variant = n % 7;
        let _ = writeln!(out, "<article class=\"card card-{variant}\">");
        let alt_a = rng.pick(WORDS);
        let alt_b = rng.pick(WORDS);
        let _ = writeln!(out, "<img src=\"/thumb/{n}.jpg\" width=\"320\" height=\"180\" alt=\"{alt_a} {alt_b} thumbnail\">");

        let title_words = 4 + rng.range(5);
        let _ = write!(out, "<h2 class=\"title\"><a href=\"/watch?v={n}\">");
        for w in 0..title_words {
            if w > 0 {
                out.push(' ');
            }
            out.push_str(rng.pick(WORDS));
        }
        out.push_str("</a></h2>\n");

        let channel = rng.pick(CHANNELS);
        let views = 1 + rng.range(950);
        let days = 1 + rng.range(30);
        let _ = writeln!(
            out,
            "<div class=\"meta\"><span class=\"channel\">{channel}</span> <span class=\"views\">{views}K views</span> <span class=\"age\">{days} days ago</span></div>"
        );

        let desc_words = 20 + rng.range(41);
        out.push_str("<p class=\"desc\">");
        for w in 0..desc_words {
            if w > 0 {
                out.push(' ');
            }
            let word = rng.pick(WORDS);
            if w == 5 {
                let _ = write!(out, "<b>{word}</b>");
            } else if w == 12 {
                let _ = write!(out, "<em>{word}</em>");
            } else {
                out.push_str(word);
            }
        }
        out.push_str("</p>\n");

        if (n + 1).is_multiple_of(5) {
            out.push_str("<ul>");
            for item in 0..3 {
                let a = rng.pick(WORDS);
                let b = rng.pick(WORDS);
                let _ = write!(out, "<li>{a} {b} {item}</li>");
            }
            out.push_str("</ul>\n");
        }

        out.push_str("</article>\n");
    }

    out.push_str("</main>\n<footer>\n<table>\n");
    for row in 0..5 {
        out.push_str("<tr>");
        for col in 0..4 {
            let word = rng.pick(WORDS);
            let _ = write!(out, "<td>r{row}c{col} {word}</td>");
        }
        out.push_str("</tr>\n");
    }
    out.push_str("</table>\n</footer>\n</body>\n</html>\n");
    out
}

/// Generates a deterministic CSS stylesheet with a fixed base layout block followed by `rules`
/// generated rules covering class, compound, descendant, child, attribute, pseudo-class,
/// pseudo-element, ID, and `@media` selectors.
pub fn page_css(rules: usize) -> String {
    let mut rng = Rng::new(0x9e37_79b9_7f4a_7c15);
    let mut out = String::with_capacity(1024 + rules * 120);

    out.push_str(
        "html, body { margin: 0; padding: 0; font-family: sans-serif; font-size: 14px; color: #111111; }\n\
         .grid { display: flex; flex-wrap: wrap; }\n\
         .card { width: 320px; margin: 8px; padding: 4px; border: 1px solid #ddd; border-radius: 8px; }\n\
         .title a { color: #0f0f0f; text-decoration: none; }\n\
         .meta { color: #606060; font-size: 12px; }\n\
         a:hover { text-decoration: underline; }\n\
         @media (max-width: 600px) { .card { width: 100%; } }\n",
    );

    for i in 0..rules {
        let wrapped = (i + 1).is_multiple_of(50);
        if wrapped {
            let min_w = 480 + rng.range(960);
            let _ = write!(out, "@media (min-width: {min_w}px) {{ ");
        }

        let variant = i % 7;
        let kind = i % 9;
        let is_before = kind == 7;
        match kind {
            0 => {
                let _ = write!(out, ".c{i}");
            }
            1 => {
                if i.is_multiple_of(2) {
                    let _ = write!(out, "div.card-{variant} .meta span");
                } else {
                    let _ = write!(out, "article.card-{variant} .meta span");
                }
            }
            2 => match i % 3 {
                0 => out.push_str("main .card .desc b"),
                1 => out.push_str("body main .card .meta span"),
                _ => {
                    let _ = write!(out, "body .grid .card-{variant} .title a");
                }
            },
            3 => match i % 3 {
                0 => out.push_str(".grid > article > .meta"),
                1 => out.push_str("header > nav > a"),
                _ => out.push_str("article > ul > li"),
            },
            4 => {
                if i.is_multiple_of(2) {
                    out.push_str("a[href^=\"/watch\"]");
                } else {
                    out.push_str("[href^=\"/watch\"]");
                }
            }
            5 => {
                if i.is_multiple_of(2) {
                    let _ = write!(out, ".card-{variant} a:hover");
                } else {
                    out.push_str(".nav-link:hover");
                }
            }
            6 => {
                if i.is_multiple_of(2) {
                    out.push_str(".card:nth-child(2n+1)");
                } else {
                    out.push_str("li:nth-child(2n+1)");
                }
            }
            7 => {
                let _ = write!(out, ".card-{variant}::before");
            }
            _ => {
                let id_num = rng.range(500);
                let _ = write!(out, "#x{id_num}");
            }
        }

        out.push_str(" { ");
        if is_before {
            out.push_str("content: \"\"; ");
        }

        let decl_count = 2 + rng.range(5);
        for _ in 0..decl_count {
            match rng.range(10) {
                0 => {
                    let c = (rng.next_u64() & 0x00ff_ffff) as u32;
                    let _ = write!(out, "color: #{c:06x}; ");
                }
                1 => {
                    let c = (rng.next_u64() & 0x00ff_ffff) as u32;
                    let _ = write!(out, "background-color: #{c:06x}; ");
                }
                2 => {
                    let n = rng.range(24);
                    let _ = write!(out, "margin: {n}px; ");
                }
                3 => {
                    let a = rng.range(16);
                    let b = rng.range(24);
                    let _ = write!(out, "padding: {a}px {b}px; ");
                }
                4 => {
                    let n = 10 + rng.range(18);
                    let _ = write!(out, "font-size: {n}px; ");
                }
                5 => {
                    let d = rng.pick(DISPLAYS);
                    let _ = write!(out, "display: {d}; ");
                }
                6 => {
                    let n = 10 + rng.range(91);
                    let _ = write!(out, "width: {n}%; ");
                }
                7 => {
                    let n = 1 + rng.range(9);
                    let _ = write!(out, "line-height: 1.{n}; ");
                }
                8 => {
                    let c = (rng.next_u64() & 0x00ff_ffff) as u32;
                    let _ = write!(out, "border: 1px solid #{c:06x}; ");
                }
                _ => {
                    let n = 1 + rng.range(9);
                    let _ = write!(out, "opacity: 0.{n}; ");
                }
            }
        }

        if wrapped {
            out.push_str("} }\n");
        } else {
            out.push_str("}\n");
        }
    }

    out
}

/// Generates a deterministic bundler-shaped ES2020 JavaScript program wrapped in a single IIFE.
///
/// Defines `functions` function declarations, top-level `var` bindings, a base class with
/// subclasses every 25 functions, and a runner that invokes every 7th function directly, via
/// `Function.prototype.apply`, and with spread arguments, returning a numeric checksum.
pub fn js_bundle(functions: usize) -> String {
    let mut rng = Rng::new(0xd1b5_4a32_d192_ed03);
    let mut out = String::with_capacity(1024 + functions * 260);

    out.push_str(
        "(function () {\n\
         \"use strict\";\n\
         function helper(o) { return Object.keys(o).length; }\n\
         function acc(r) { return Array.isArray(r) ? r[0] + r[1] : r; }\n\
         class Base { constructor() { this.b = 1; } }\n",
    );

    for i in 0..functions {
        if i.is_multiple_of(10) {
            out.push_str("var ");
            for v in 0..10 {
                if v > 0 {
                    out.push_str(", ");
                }
                let val = 1 + rng.range(997);
                let _ = write!(out, "v{i}_{v} = {val}");
            }
            out.push_str(";\n");
        }

        if i.is_multiple_of(25) {
            let init = 1 + rng.range(31);
            let _ = writeln!(
                out,
                "class C{i} extends Base {{ constructor() {{ super(); this.v = {init}; }} m(x) {{ return this.v + x + this.b; }} }}"
            );
        }

        let add = 1 + rng.range(7);
        let mul = 2 + rng.range(5);
        let inc = 1 + rng.range(4);
        let tag = rng.range(97);
        let _ = writeln!(
            out,
            "function f{i}(a, b) {{ var x = a + {add}; var y = b * {mul}; var o = {{ k: x, v: y, s: \"str{tag}_\" + x }}; for (var i = 0; i < 3; i++) {{ o.k += i; }} if (o.k > y) {{ return [o.k, o.v].map(function (z) {{ return z + {inc}; }}); }} return o.s.length + helper(o); }}"
        );
    }

    out.push_str("var fns = [");
    let mut first = true;
    for i in (0..functions).step_by(7) {
        if !first {
            out.push_str(", ");
        }
        first = false;
        let _ = write!(out, "f{i}");
    }
    out.push_str("];\nvar ctors = [");
    first = true;
    for i in (0..functions).step_by(25) {
        if !first {
            out.push_str(", ");
        }
        first = false;
        let _ = write!(out, "C{i}");
    }
    out.push_str("];\nvar checksum = 0;\n");

    if functions > 0 {
        out.push_str("checksum += v0_0;\n");
    }
    if functions > 1 {
        out.push_str("checksum += acc(f1.apply(null, [1, 2]));\n");
        out.push_str("checksum += acc(f1(...[3, 4]));\n");
    }

    out.push_str(
        "for (var rep = 0; rep < 3; rep++) {\n\
         for (var k = 0; k < fns.length; k++) {\n\
         var fn = fns[k];\n\
         checksum += acc(fn(k + rep, k + 1));\n\
         var args = [k + 2, rep + 1];\n\
         checksum += acc(fn.apply(null, args));\n\
         checksum += acc(fn(...args));\n\
         }\n\
         for (var c = 0; c < ctors.length; c++) {\n\
         var inst = new ctors[c]();\n\
         checksum += inst.m(c + rep);\n\
         }\n\
         }\n\
         return checksum;\n\
         })();\n",
    );

    out
}

/// An empty page to run scripts in.
pub fn page() -> oxide_js::Runtime {
    let url = "https://bench.test/".parse().expect("a valid URL");
    oxide_js::Runtime::new(oxide_html::parse("<body></body>"), url, (1280.0, 800.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn html_has_expected_articles() {
        let html = page_html(10);
        assert_eq!(html.matches("<article").count(), 10);
        assert!(html.is_ascii());
    }

    #[test]
    fn css_has_media_queries() {
        let css = page_css(100);
        assert!(css.contains("@media"));
        assert!(css.is_ascii());
    }

    #[test]
    fn js_bundle_is_deterministic() {
        assert_eq!(js_bundle(50), js_bundle(50));
    }

    #[test]
    fn js_bundle_evaluates_to_number() {
        let src = js_bundle(200);
        let value = page().eval(&src).unwrap();
        assert!(value.parse::<f64>().is_ok(), "{value}");
    }
}
