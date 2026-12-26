//! Which picture an `<img>` shows: `src`, `srcset` with `sizes`, and the `<source>`s of a
//! `<picture>` (HTML, "images", 4.8.4).
//!
//! The page's process and the browser both ask here, so they come to the same address and
//! nothing is fetched twice. The attributes are the page's: a `srcset` may have millions of
//! candidates, which are read once, front to back, and only the best is kept.

use oxide_html::{Document, NodeId};
use url::Url;

use crate::media::{MediaContext, MediaList};
use crate::parser::{ComponentValue as CV, parse_values};
use crate::tokenizer::Token;
use crate::values::{LengthContext, length_px};

/// The longest `sizes` that is read.
const MAX_SIZES: usize = 64 << 10;

/// Pictures there is a decoder for, as `<source type>` and `Accept` name them.
pub const TYPES: [&str; 12] = [
    "image/avif",
    "image/webp",
    "image/png",
    "image/apng",
    "image/svg+xml",
    "image/jpeg",
    "image/jpg",
    "image/gif",
    "image/bmp",
    "image/x-icon",
    "image/vnd.microsoft.icon",
    "image/x-png",
];

/// What an `<img>` shows.
#[derive(Debug, Clone, PartialEq)]
pub struct Chosen {
    pub url: Url,
    /// Pixels of the picture for one CSS px (its own size is that much smaller).
    pub density: f32,
    /// What the page's pictures are kept by: the address, and how it is asked for.
    pub key: String,
}

/// An address and how it is asked for, as a [`Chosen::key`] has it.
pub struct Source;

impl Source {
    /// `cors`: with `crossorigin`, and whether cookies go to other sites (`use-credentials`).
    pub fn key(url: &Url, cors: Option<bool>) -> String {
        // (An address has no spaces.)
        match cors {
            None => url.to_string(),
            Some(false) => format!("anonymous {url}"),
            Some(true) => format!("use-credentials {url}"),
        }
    }

    pub fn of_key(key: &str) -> Option<(Url, Option<bool>)> {
        let (cors, url) = match key.split_once(' ') {
            Some(("anonymous", u)) => (Some(false), u),
            Some(("use-credentials", u)) => (Some(true), u),
            Some(_) => return None,
            None => (None, key),
        };
        Some((Url::parse(url).ok()?, cors))
    }
}

/// How many pixels a candidate has.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Size {
    Density(f32),
    Width(f32),
}

/// How far into a `<picture>` its `<source>`s are looked for.
const MOST_NODES: usize = 256;

/// The `<source>`s an `<img>` has a choice of: those before it in its `<picture>`, whose
/// first image it is. (More images there would each read all of them again.)
pub fn sources(doc: &Document, img: NodeId) -> Vec<&oxide_html::dom::ElementData> {
    let picture = doc.node(img).parent.filter(|p| doc.element(*p).is_some_and(|e| &*e.name == "picture"));
    let mut found = Vec::new();
    for n in picture.into_iter().flat_map(|p| doc.children(p)).take(MOST_NODES) {
        match doc.element(n) {
            _ if n == img => return found,
            Some(e) if &*e.name == "img" => break,
            Some(e) if &*e.name == "source" => found.push(e),
            _ => {}
        }
    }
    Vec::new()
}

/// The picture of `<img>` (`None`: none, or one with a bad address).
pub fn choose(doc: &Document, img: NodeId, base: &Url, media: &MediaContext) -> Option<Chosen> {
    let e = doc.element(img)?;
    let cors = e.attr("crossorigin").map(|v| v.trim().eq_ignore_ascii_case("use-credentials"));
    let chosen = |url: &str, density: f32| {
        let url = base.join(url).ok()?;
        Some(Chosen { density, key: Source::key(&url, cors), url })
    };
    for s in sources(doc, img) {
        let Some(set) = s.attr("srcset") else { continue };
        let shown = s.attr("media").is_none_or(|m| m.trim().is_empty() || MediaList::parse(&parse_values(m)).matches(media));
        if !shown || !s.attr("type").is_none_or(decodes) {
            continue;
        }
        if let Some((url, density)) = best(set, s.attr("sizes"), None, media) {
            return chosen(url, density);
        }
    }
    let src = e.attr("src").map(str::trim).filter(|s| !s.is_empty());
    let Some(set) = e.attr("srcset") else { return chosen(src?, 1.0) };
    let (url, density) = best(set, e.attr("sizes"), src, media)?;
    chosen(url, density)
}

/// Whether there is a decoder for a type.
fn decodes(ty: &str) -> bool {
    let ty = ty.split(';').next().unwrap_or("").trim();
    ty.is_empty() || TYPES.iter().any(|t| t.eq_ignore_ascii_case(ty))
}

/// The best address of a `srcset`, and its density. `src` counts as one more, where nothing
/// says that it is not for this density.
fn best<'a>(set: &'a str, sizes: Option<&str>, src: Option<&'a str>, media: &MediaContext) -> Option<(&'a str, f32)> {
    let want = if media.device_pixel_ratio > 0.0 { media.device_pixel_ratio } else { 1.0 };
    let mut shown = None;
    let mut found: Option<(&str, f32)> = None;
    let mut take = |url: &'a str, density: f32| {
        let better = found.is_none_or(|(_, d)| if d >= want { density >= want && density < d } else { density > d });
        if better {
            found = Some((url, density));
        }
    };
    let (mut one, mut wide) = (false, false);
    for (url, size) in candidates(set) {
        let density = match size {
            Size::Density(d) => d,
            Size::Width(w) => {
                wide = true;
                w / *shown.get_or_insert_with(|| source_size(sizes, media))
            }
        };
        one |= density == 1.0;
        take(url, density.clamp(1e-4, 1e4));
    }
    if let Some(src) = src.filter(|_| !one && !wide) {
        take(src, 1.0);
    }
    found
}

/// The candidates of a `srcset`, without those that say something impossible.
fn candidates(set: &str) -> impl Iterator<Item = (&str, Size)> {
    let mut rest = set;
    std::iter::from_fn(move || {
        loop {
            rest = rest.trim_start_matches(|c: char| c.is_ascii_whitespace() || c == ',');
            if rest.is_empty() {
                return None;
            }
            let end = rest.find(|c: char| c.is_ascii_whitespace()).unwrap_or(rest.len());
            let url = &rest[..end];
            rest = &rest[end..];
            let alone = url.trim_end_matches(',');
            if alone.len() < url.len() {
                return Some((alone, Size::Density(1.0)));
            }
            // Its descriptors, to the comma that isn't in parentheses.
            let mut inside = false;
            let end = rest.find(|c: char| {
                match c {
                    '(' => inside = true,
                    ')' => inside = false,
                    _ => {}
                }
                c == ',' && !inside
            });
            let (about, after) = end.map_or((rest, ""), |i| (&rest[..i], &rest[i + 1..]));
            rest = after;
            if let Some(size) = descriptors(about) {
                return Some((url, size));
            }
        }
    })
}

fn descriptors(about: &str) -> Option<Size> {
    let (mut size, mut height) = (None, false);
    for d in about.split_ascii_whitespace() {
        let (number, unit) = d.split_at_checked(d.len() - 1)?;
        let whole = || number.bytes().all(|b| b.is_ascii_digit()).then(|| number.parse::<f32>().ok()).flatten().filter(|n| *n > 0.0);
        match unit {
            "w" if size.is_none() => size = Some(Size::Width(whole()?)),
            "x" if size.is_none() => {
                let plain = number.bytes().all(|b| b.is_ascii_digit() || b"+-.eE".contains(&b));
                let n = number.parse::<f32>().ok().filter(|n| plain && n.is_finite() && *n >= 0.0)?;
                size = Some(Size::Density(n));
            }
            "h" if !height => {
                whole()?;
                height = true;
            }
            _ => return None,
        }
    }
    match size {
        Some(Size::Density(_)) | None if height => None,
        size => Some(size.unwrap_or(Size::Density(1.0))),
    }
}

/// How wide `sizes` says the picture is shown (CSS px): the first that applies.
fn source_size(sizes: Option<&str>, media: &MediaContext) -> f32 {
    let ctx = LengthContext {
        font_size: media.font_size,
        root_font_size: media.font_size,
        viewport_width: media.width,
        viewport_height: media.height,
    };
    let values = sizes.filter(|s| s.len() <= MAX_SIZES).map(parse_values).unwrap_or_default();
    let size = values.split(|c| matches!(c, CV::Token(Token::Comma))).find_map(|part| {
        let end = part.iter().rposition(|c| !c.is_ws())?;
        // (A plain 0 is a length here too.)
        let calculated = matches!(part[end], CV::Function { .. });
        let size = length_px(&part[end], &ctx).map(|s| if calculated { s.max(0.0) } else { s }).filter(|s| *s >= 0.0)?;
        let about: Vec<CV> = part[..end].iter().filter(|c| !c.is_ws()).cloned().collect();
        (about.is_empty() || crate::media::condition(&about, media) == Some(true)).then_some(size)
    });
    size.unwrap_or(media.width).max(1e-3)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(width: f32, dpr: f32) -> MediaContext {
        MediaContext { width, device_pixel_ratio: dpr, ..MediaContext::default() }
    }

    /// The name and density of what the first `<img>` shows.
    fn shown(html: &str, media: MediaContext) -> Option<(String, f32)> {
        let doc = oxide_html::parse(html);
        let c = choose(&doc, doc.find_element("img")?, &Url::parse("https://a.test/").unwrap(), &media)?;
        Some((c.url.path()[1..].to_string(), c.density))
    }

    #[test]
    fn sizes_take_conditions_only() {
        for (sizes, want) in [("print 100vw, 1px", "s"), ("not print 100vw, 1px", "s"), ("all 1px", "l"), ("(min-width: 1px) 1px", "s")] {
            let got = shown(&format!("<img srcset='s 50w, l 5000w' sizes='{sizes}'>"), at(800.0, 1.0));
            assert_eq!(got.unwrap().0, want, "{sizes}");
        }
        assert_eq!(shown("<img srcset='s 50w, l 5000w' sizes='min(-100px, 1px)'>", at(800.0, 1.0)).unwrap().0, "s");
        assert_eq!(shown("<img srcset='zero 0x'>", at(800.0, 1.0)).unwrap().0, "zero");
    }

    #[test]
    fn densities() {
        let html = "<img src=one srcset='two 2x, , three 3x,four 4.5x'>";
        for (dpr, want) in [(0.5, ("one", 1.0)), (1.0, ("one", 1.0)), (1.25, ("two", 2.0)), (3.0, ("three", 3.0)), (9.0, ("four", 4.5))] {
            assert_eq!(shown(html, at(800.0, dpr)), Some((want.0.to_string(), want.1)), "{dpr}");
        }
        let name = |html: &str| shown(html, at(800.0, 1.0)).map(|s| s.0);
        // `src` is no candidate where there is one for 1x, or where widths count.
        assert_eq!(name("<img src=one srcset='other'>").as_deref(), Some("other"));
        assert_eq!(name("<img src=one srcset='wide 400w'>").as_deref(), Some("wide"));
        assert_eq!(name("<img srcset='a,b 2x'>").as_deref(), Some("a,b"), "a comma in an address belongs to it");
        assert_eq!(name("<img srcset='a, b 2x'>").as_deref(), Some("a"));
        // What makes no sense isn't there.
        for bad in
            ["a 1y", "a 1x 2x", "a 1w 1x", "a -1x", "a 0w", "a 1.5w", "a nanx", "a infx", "a 1e99x", "a 10h", "a 1x 10h", "a (1x, 2x"]
        {
            assert_eq!(name(&format!("<img srcset='{bad}'>")), None, "{bad}");
            assert_eq!(name(&format!("<img src=one srcset='{bad}'>")).as_deref(), Some("one"), "{bad}");
        }
        assert_eq!(name("<img srcset='a 100w 50h'>").as_deref(), Some("a"));
        assert_eq!(name("<img src=''>"), None);
        assert_eq!(name("<img src=' '>"), None);
    }

    /// Every image of a page would read all that comes before it again.
    #[test]
    fn many_images_and_sources_in_one_picture_end() {
        let html = format!("<picture>{}{}</picture>", "<source media='(width: 0px)' srcset=a>".repeat(5000), "<img src=b>".repeat(5000));
        let doc = oxide_html::parse(&html);
        let (t, base) = (std::time::Instant::now(), Url::parse("https://a.test/").unwrap());
        for n in doc.descendants(Document::ROOT).filter(|n| doc.element(*n).is_some_and(|e| &*e.name == "img")) {
            assert_eq!(choose(&doc, n, &base, &at(800.0, 1.0)).unwrap().url.path(), "/b");
        }
        assert!(t.elapsed().as_secs() < 5, "{:?}", t.elapsed());
        assert_eq!(shown("<picture><source srcset=s><img src=one><img src=two></picture>", at(800.0, 1.0)).unwrap().0, "s");
    }

    #[test]
    fn widths_go_by_what_sizes_says() {
        let html = |sizes: &str| format!("<img srcset='s 320w, m 640w, l 1280w' sizes='{sizes}'>");
        for (sizes, width, dpr, want, density) in [
            ("", 640.0, 1.0, "m", 1.0),
            ("50vw", 640.0, 1.0, "s", 1.0),
            ("50vw", 640.0, 2.0, "m", 2.0),
            ("(max-width: 500px) 100vw, 320px", 640.0, 1.0, "s", 1.0),
            ("(max-width: 700px) 100vw, 320px", 640.0, 1.0, "m", 1.0),
            ("calc(100vw - 320px)", 640.0, 1.0, "s", 1.0),
            ("(min-width: 1px) and (max-width: 9999px) 40em, 1px", 640.0, 1.0, "m", 1.0),
            ("nonsense, 50%, -5px, 320px", 640.0, 1.0, "s", 1.0),
            ("9999px", 640.0, 1.0, "l", 1280.0 / 9999.0),
            ("max(1px, 320px)", 640.0, 1.0, "s", 1.0),
        ] {
            let got = shown(&html(sizes), at(width, dpr)).unwrap();
            assert!(got.0 == want && (got.1 - density).abs() < 1e-3, "{sizes}: {got:?}");
        }
    }

    #[test]
    fn picture_takes_the_first_source_that_fits() {
        let html = "<picture><source srcset=wide media='(min-width: 1000px)'><source type=image/jxl srcset=jxl>\
                    <source><source srcset=''><source type='image/AVIF; x=y' srcset='avif, avif2 2x'><img src=old><source srcset=late></picture>";
        assert_eq!(shown(html, at(1200.0, 1.0)).unwrap().0, "wide");
        assert_eq!(shown(html, at(800.0, 1.0)).unwrap().0, "avif");
        assert_eq!(shown(html, at(800.0, 2.0)).unwrap(), ("avif2".to_string(), 2.0));
        let html = "<picture><source srcset=x media='(min-width: 1000px)'><span><img src=in></span></picture>";
        assert_eq!(shown(html, at(1200.0, 1.0)).unwrap().0, "in", "only a child of the <picture>");
    }

    #[test]
    fn the_key_says_how_it_is_asked_for() {
        let doc = oxide_html::parse("<img src=a crossorigin><img src=a crossorigin=Use-Credentials><img src='a b'>");
        let base = Url::parse("https://a.test/").unwrap();
        let imgs = doc.descendants(Document::ROOT).filter(|n| doc.element(*n).is_some_and(|e| &*e.name == "img"));
        let keys: Vec<String> = imgs.map(|n| choose(&doc, n, &base, &at(800.0, 1.0)).unwrap().key).collect();
        assert_eq!(keys, ["anonymous https://a.test/a", "use-credentials https://a.test/a", "https://a.test/a%20b"]);
        for (key, cors) in keys.iter().zip([Some(false), Some(true), None]) {
            let (url, c) = Source::of_key(key).unwrap();
            assert_eq!((Source::key(&url, c), c), (key.clone(), cors));
        }
        assert!(Source::of_key("other https://a.test/").is_none());
    }

    /// What a page can put in the attributes takes time in proportion, and never fails.
    #[test]
    fn hostile_attributes() {
        let t = std::time::Instant::now();
        let many: String = (0..1_000_000).map(|i| format!("p{i} {i}w,")).collect();
        assert!(shown(&format!("<img srcset='{many}' sizes='1px'>"), at(800.0, 1.0)).is_some());
        let commas = ",".repeat(4 << 20);
        assert_eq!(shown(&format!("<img srcset='{commas}'>"), at(800.0, 1.0)), None);
        let open = "a ".to_string() + &"(".repeat(4 << 20);
        assert_eq!(shown(&format!("<img srcset='{open}'>"), at(800.0, 1.0)), None);
        for deep in ["(", "calc(", "not (", "min(1px,", "(1px)"] {
            for n in [100, 5_000, 100_000] {
                let sizes = deep.repeat(n);
                let got = shown(&format!("<img srcset='a 10w' sizes='{sizes}'>"), at(800.0, 1.0)).unwrap();
                assert!(got.1 > 0.0 && got.1.is_finite());
            }
        }
        for sizes in ["1e99px", "calc(1px / 0)", "0", "calc(-1 * 1e38px * 1e38)", "calc(0 * 1e99px)"] {
            let got =
                shown(&format!("<img srcset='a 10w, b 999999999999999999999999999999999999999999w' sizes='{sizes}'>"), at(800.0, f32::NAN));
            assert!(got.is_some_and(|g| g.1.is_finite() && g.1 > 0.0), "{sizes}");
        }
        assert!(t.elapsed().as_secs() < 20, "{:?}", t.elapsed());
    }
}
