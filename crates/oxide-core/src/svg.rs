//! Inline `<svg>`: each rendered SVG element is serialised from the DOM as an SVG
//! document and rasterised with `resvg` into the page's [`ImageStore`] under
//! [`key`]. Layout treats `<svg>` as a replaced element painted by node, so the UI
//! draws the bitmap in the box layout gave it.
//!
//! The HTML parser lowercases names, but SVG's are case-sensitive (`viewBox`,
//! `linearGradient`); the serialiser restores them with the HTML spec's
//! foreign-content tables. `currentColor` resolves to the element's computed `color`.
//! CSS `fill`/`stroke` aren't in the cascade yet: only presentation attributes count.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use oxide_css::Styles;
use oxide_html::{Document, NodeData, NodeId};

use resvg::usvg::{self, roxmltree};

use crate::image::{ImageStore, rasterize_svg};

/// The image-store key of an inline `<svg>` element's bitmap.
pub fn key(node: NodeId) -> String {
    format!("oxide-svg:{}", node.0)
}

/// What was last rasterised for each `<svg>` (a hash of its markup), so unchanged
/// SVGs aren't drawn again.
pub type SvgCache = HashMap<NodeId, u64>;

/// Most inline SVGs rasterised per page update (a page could hold thousands).
const MAX_SVGS: usize = 2000;
/// Deepest nesting of elements in an SVG that is drawn.
const MAX_DEPTH: usize = 500;
/// Largest SVG source.
const MAX_BYTES: usize = 32 << 20;
/// Most elements an SVG may stand for ([`expanded`]).
const MAX_EXPANDED: usize = 1_000_000;

/// Rasterises the document's outermost `<svg>` elements whose markup changed since
/// `cache` last saw them. Returns whether any bitmap changed.
pub fn rasterize_inline(doc: &Document, styles: &Styles, images: &ImageStore, cache: &mut SvgCache) -> bool {
    let mut changed = false;
    let mut seen = 0;
    let mut stack = vec![Document::ROOT];
    while let Some(n) = stack.pop() {
        let is_svg = doc.element(n).is_some_and(|e| &*e.name == "svg");
        if is_svg {
            seen += 1;
            if seen > MAX_SVGS {
                break;
            }
            let style = styles.get(n);
            let color = style.map(|s| s.color);
            let fill = style.map_or(oxide_css::style::Fill::Initial, |s| s.fill);
            let markup = markup(doc, n, color.map(|c| (c.r, c.g, c.b, c.a)), fill);
            let mut h = std::collections::hash_map::DefaultHasher::new();
            markup.hash(&mut h);
            let hash = h.finish();
            if cache.get(&n) != Some(&hash) {
                cache.insert(n, hash);
                // Icons are drawn small: rasterise at twice the SVG's size, at least 48 px.
                let px = intrinsic_px(doc, n).map_or(48, |s| (s * 2.0).clamp(48.0, 1024.0) as u32);
                if let Some(img) = rasterize_svg(markup.as_bytes(), px) {
                    images.insert_quiet(key(n), Arc::new(img));
                    changed = true;
                }
            }
            // Nested <svg>s are part of this one's markup.
            continue;
        }
        let kids: Vec<NodeId> = doc.children(n).collect();
        stack.extend(kids.into_iter().rev());
    }
    changed
}

/// The longer side of an `<svg>`'s own size (`width`/`height` in px, else its viewBox).
fn intrinsic_px(doc: &Document, n: NodeId) -> Option<f32> {
    let e = doc.element(n)?;
    let num = |a: &str| e.attr(a).and_then(|v| v.trim().trim_end_matches("px").parse::<f32>().ok());
    if let (Some(w), Some(h)) = (num("width"), num("height")) {
        return Some(w.max(h));
    }
    let vb = view_box(e.attr("viewbox")?)?;
    Some(vb.2.max(vb.3))
}

fn view_box(v: &str) -> Option<(f32, f32, f32, f32)> {
    let n: Vec<f32> = v.split(|c: char| c == ',' || c.is_whitespace()).filter(|s| !s.is_empty()).filter_map(|s| s.parse().ok()).collect();
    match n[..] {
        [x, y, w, h] if w > 0.0 && h > 0.0 => Some((x, y, w, h)),
        _ => None,
    }
}

/// Where the bitmap of the `<svg>` at `n` (`iw`×`ih` CSS px) goes in the element's
/// `w`×`h` box: `(x, y, width, height)`, which may reach outside it (clip to the box).
/// `preserveAspectRatio` decides, `xMidYMid meet` by default; without a viewBox the
/// drawing isn't scaled at all.
pub fn fit(doc: &Document, n: NodeId, (iw, ih): (f32, f32), (w, h): (f32, f32)) -> (f32, f32, f32, f32) {
    let attr = |a: &str| doc.element(n).and_then(|e| e.attr(a));
    if attr("viewbox").and_then(view_box).is_none() {
        return (0.0, 0.0, iw, ih);
    }
    let par = attr("preserveaspectratio").unwrap_or("");
    let mut words = par.split_ascii_whitespace();
    let align = words.next().unwrap_or("xMidYMid");
    if align == "none" || iw <= 0.0 || ih <= 0.0 {
        return (0.0, 0.0, w, h);
    }
    let (kx, ky) = (w / iw, h / ih);
    let k = if words.next() == Some("slice") { kx.max(ky) } else { kx.min(ky) };
    let at = |min: &str, max: &str, free: f32| {
        if align.contains(min) {
            0.0
        } else if align.contains(max) {
            free
        } else {
            free * 0.5
        }
    };
    (at("xMin", "xMax", w - iw * k), at("YMin", "YMax", h - ih * k), iw * k, ih * k)
}

/// The `<svg>` at `n` as a standalone SVG document. The root gets the SVG namespace
/// and, for `currentColor`, the element's computed `color`. Its CSS `fill` (inherited, often
/// `currentColor` on a wrapper) becomes the root's `fill`, unless the root has its own. A root with
/// a viewBox is drawn at the viewBox's size.
pub fn markup(doc: &Document, n: NodeId, color: Option<(u8, u8, u8, u8)>, fill: oxide_css::style::Fill) -> String {
    let mut out = String::with_capacity(512);
    write_node(doc, n, 0, color, fill, &mut out);
    out
}

fn write_node(doc: &Document, n: NodeId, depth: usize, color: Option<(u8, u8, u8, u8)>, fill: oxide_css::style::Fill, out: &mut String) {
    let root = depth == 0;
    match &doc.node(n).data {
        NodeData::Text(t) => escape(t, false, out),
        NodeData::Element(e) => {
            if &*e.name == "script" {
                return;
            }
            let name = svg_tag(&e.name);
            out.push('<');
            out.push_str(name);
            let vb = root.then(|| e.attr("viewbox").and_then(view_box)).flatten();
            for a in &e.attrs {
                let an = svg_attr(&a.name);
                if root && (an == "xmlns" || an == "color") {
                    continue;
                }
                // The bitmap is the viewBox, whatever the root's own size: [`fit`] places it in
                // the CSS box. A relative size without a viewBox means nothing here.
                if root && (an == "width" || an == "height") && (a.value.contains('%') || vb.is_some()) {
                    continue;
                }
                out.push(' ');
                out.push_str(an);
                out.push_str("=\"");
                escape(&a.value, true, out);
                out.push('"');
            }
            if root {
                out.push_str(" xmlns=\"http://www.w3.org/2000/svg\" xmlns:xlink=\"http://www.w3.org/1999/xlink\"");
                if let Some((r, g, b, a)) = color {
                    out.push_str(&format!(" color=\"rgba({r},{g},{b},{})\"", a as f32 / 255.0));
                }
                if e.attr("fill").is_none() {
                    use oxide_css::style::Fill;
                    use oxide_css::values::ColorValue;
                    match fill {
                        Fill::Initial => {}
                        Fill::None => out.push_str(" fill=\"none\""),
                        Fill::Color(ColorValue::CurrentColor) => out.push_str(" fill=\"currentColor\""),
                        Fill::Color(ColorValue::Rgba(c)) => {
                            out.push_str(&format!(" fill=\"rgba({},{},{},{})\"", c.r, c.g, c.b, c.a as f32 / 255.0));
                        }
                    }
                }
            }
            out.push('>');
            if depth < MAX_DEPTH {
                doc.children(n).for_each(|c| write_node(doc, c, depth + 1, color, fill, out));
            }
            out.push_str("</");
            out.push_str(name);
            out.push('>');
        }
        _ => {}
    }
}

/// Parses an SVG. `None` if it is no valid one, or one made to exhaust the browser:
/// elements in each other thousands deep, or a few that refer to each other so that they
/// stand for millions.
pub(crate) fn tree(bytes: &[u8]) -> Option<usvg::Tree> {
    use std::io::Read;
    let mut unpacked = Vec::new();
    let bytes = if bytes.starts_with(&[0x1f, 0x8b]) {
        flate2::read::GzDecoder::new(bytes).take(MAX_BYTES as u64 + 1).read_to_end(&mut unpacked).ok()?;
        &unpacked
    } else {
        bytes
    };
    let text = std::str::from_utf8(bytes).ok().filter(|t| t.len() <= MAX_BYTES)?;
    if xml_depth(text)? > MAX_DEPTH {
        return None;
    }
    let options = roxmltree::ParsingOptions { allow_dtd: true, nodes_limit: MAX_EXPANDED as u32, ..Default::default() };
    let doc = roxmltree::Document::parse_with_options(text, options).ok()?;
    let ids = doc.descendants().filter_map(|n| Some((n.attribute("id")?, n))).collect();
    expanded(doc.root(), &ids, &mut HashMap::new(), 0)?;
    usvg::Tree::from_xmltree(&doc, &usvg::Options::default(), &usvg::Resolvers::default()).ok()
}

/// How deep the elements of an XML document nest, without parsing it for real (parsers
/// recurse). `None` if an entity of it stands for more markup or other entities.
fn xml_depth(text: &str) -> Option<usize> {
    let (mut depth, mut deepest) = (0usize, 0);
    let mut rest = text;
    while let Some(at) = rest.find('<') {
        rest = &rest[at + 1..];
        let after = |end: &str| rest.find(end).map_or("", |i| &rest[i + end.len()..]);
        if rest.starts_with("!--") {
            rest = after("-->");
        } else if rest.starts_with("![CDATA[") {
            rest = after("]]>");
        } else if rest.starts_with("!ENTITY") {
            let open = rest.find(['"', '\''])?;
            let value = &rest[open + 1..];
            let end = value.find(rest[open..].chars().next()?)?;
            if value[..end].contains(['<', '&', '%']) {
                return None;
            }
            rest = &value[end + 1..];
        } else if rest.starts_with('/') {
            depth = depth.saturating_sub(1);
        } else if !rest.starts_with(['!', '?']) {
            // To the end of the tag: a quoted value may hold a `>`.
            let mut quote = None;
            let mut last = ' ';
            let end = rest.find(|c: char| {
                match quote {
                    Some(q) if c == q => quote = None,
                    Some(_) => {}
                    None if c == '"' || c == '\'' => quote = Some(c),
                    None if c == '>' => return true,
                    None => last = c,
                }
                false
            })?;
            deepest = deepest.max(depth + 1);
            depth += usize::from(last != '/');
            rest = &rest[end..];
        }
    }
    Some(deepest)
}

/// How many elements `n` stands for, with what it refers to (`<use>`, patterns, masks)
/// counted wherever it does, and how deep they nest. `None`: too many, or too deep.
fn expanded<'a, 'i>(
    n: roxmltree::Node<'a, 'i>,
    ids: &HashMap<&'a str, roxmltree::Node<'a, 'i>>,
    known: &mut HashMap<roxmltree::NodeId, (usize, usize)>,
    depth: usize,
) -> Option<(usize, usize)> {
    if let Some(k) = known.get(&n.id()) {
        return (depth + k.1 <= 2 * MAX_DEPTH).then_some(*k);
    }
    if depth > 2 * MAX_DEPTH {
        return None;
    }
    // One that refers to itself is counted once: usvg leaves such references out.
    known.insert(n.id(), (1, 1));
    let named = |v: &'a str| {
        let id = v
            .trim()
            .strip_prefix('#')
            .or_else(|| v.split_once("url(").and_then(|(_, r)| r.trim_start_matches(['"', '\'', ' ']).strip_prefix('#')));
        id.and_then(|id| ids.get(id.split(['"', '\'', ')', ' ']).next()?))
    };
    let referred = n.attributes().filter_map(|a| named(a.value())).copied();
    let (mut size, mut levels) = (1usize, 0);
    for c in n.children().filter(|c| c.is_element()).chain(referred) {
        let (s, l) = expanded(c, ids, known, depth + 1)?;
        size += s;
        levels = levels.max(l);
        if size > MAX_EXPANDED {
            return None;
        }
    }
    known.insert(n.id(), (size, levels + 1));
    Some((size, levels + 1))
}

fn escape(s: &str, attr: bool, out: &mut String) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' if attr => out.push_str("&quot;"),
            c => out.push(c),
        }
    }
}

/// SVG element names the HTML parser lowercased (HTML spec, "adjust SVG tag names").
fn svg_tag(lower: &str) -> &str {
    const NAMES: &[&str] = &[
        "altGlyph",
        "altGlyphDef",
        "altGlyphItem",
        "animateColor",
        "animateMotion",
        "animateTransform",
        "clipPath",
        "feBlend",
        "feColorMatrix",
        "feComponentTransfer",
        "feComposite",
        "feConvolveMatrix",
        "feDiffuseLighting",
        "feDisplacementMap",
        "feDistantLight",
        "feDropShadow",
        "feFlood",
        "feFuncA",
        "feFuncB",
        "feFuncG",
        "feFuncR",
        "feGaussianBlur",
        "feImage",
        "feMerge",
        "feMergeNode",
        "feMorphology",
        "feOffset",
        "fePointLight",
        "feSpecularLighting",
        "feSpotLight",
        "feTile",
        "feTurbulence",
        "foreignObject",
        "glyphRef",
        "linearGradient",
        "radialGradient",
        "textPath",
    ];
    NAMES.iter().copied().find(|n| n.eq_ignore_ascii_case(lower)).unwrap_or(lower)
}

/// SVG attribute names the HTML parser lowercased (HTML spec, "adjust SVG attributes").
fn svg_attr(lower: &str) -> &str {
    const NAMES: &[&str] = &[
        "attributeName",
        "attributeType",
        "baseFrequency",
        "baseProfile",
        "calcMode",
        "clipPathUnits",
        "diffuseConstant",
        "edgeMode",
        "filterUnits",
        "glyphRef",
        "gradientTransform",
        "gradientUnits",
        "kernelMatrix",
        "kernelUnitLength",
        "keyPoints",
        "keySplines",
        "keyTimes",
        "lengthAdjust",
        "limitingConeAngle",
        "markerHeight",
        "markerUnits",
        "markerWidth",
        "maskContentUnits",
        "maskUnits",
        "numOctaves",
        "pathLength",
        "patternContentUnits",
        "patternTransform",
        "patternUnits",
        "pointsAtX",
        "pointsAtY",
        "pointsAtZ",
        "preserveAlpha",
        "preserveAspectRatio",
        "primitiveUnits",
        "refX",
        "refY",
        "repeatCount",
        "repeatDur",
        "requiredExtensions",
        "requiredFeatures",
        "specularConstant",
        "specularExponent",
        "spreadMethod",
        "startOffset",
        "stdDeviation",
        "stitchTiles",
        "surfaceScale",
        "systemLanguage",
        "tableValues",
        "targetX",
        "targetY",
        "textLength",
        "viewBox",
        "viewTarget",
        "xChannelSelector",
        "yChannelSelector",
        "zoomAndPan",
    ];
    NAMES.iter().copied().find(|n| n.eq_ignore_ascii_case(lower)).unwrap_or(lower)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn svg_doc(html: &str) -> (Document, NodeId) {
        let doc = oxide_html::parse(html);
        let n = doc.find_element("svg").unwrap();
        (doc, n)
    }

    #[test]
    fn markup_restores_svg_case_and_drops_relative_root_size() {
        let (doc, n) = svg_doc(
            r#"<svg viewBox="0 0 24 24" width="100%" height="100%" style="display:block"><defs><linearGradient id="g" gradientUnits="userSpaceOnUse"><stop offset="0"/></linearGradient></defs><path d="M0 0h24v24z" fill="currentColor"/><script>x</script></svg>"#,
        );
        let m = markup(&doc, n, Some((255, 0, 0, 255)), oxide_css::style::Fill::Initial);
        assert_eq!(
            m,
            "<svg viewBox=\"0 0 24 24\" style=\"display:block\" xmlns=\"http://www.w3.org/2000/svg\" \
             xmlns:xlink=\"http://www.w3.org/1999/xlink\" color=\"rgba(255,0,0,1)\"><defs><linearGradient id=\"g\" \
             gradientUnits=\"userSpaceOnUse\"><stop offset=\"0\"></stop></linearGradient></defs><path d=\"M0 0h24v24z\" \
             fill=\"currentColor\"></path></svg>"
        );
    }

    #[test]
    fn drawings_keep_their_ratio_in_the_box() {
        // YouTube's verified badge: a 24×24 icon in a flex item shrunk to 12×24.
        let at = |attrs: &str, size, bounds| {
            let (doc, n) = svg_doc(&format!("<svg {attrs}><path d='M0 0h1v1z'/></svg>"));
            fit(&doc, n, size, bounds)
        };
        let vb = "viewBox='0 0 24 24'";
        let (icon, tall) = ((24.0, 24.0), (12.0, 24.0));
        assert_eq!(at(vb, icon, tall), (0.0, 6.0, 12.0, 12.0));
        assert_eq!(at(&format!("{vb} preserveAspectRatio='xMidYMin'"), icon, tall), (0.0, 0.0, 12.0, 12.0));
        assert_eq!(at(&format!("{vb} preserveAspectRatio='xMaxYMid slice'"), icon, tall), (-12.0, 0.0, 24.0, 24.0));
        assert_eq!(at(&format!("{vb} preserveAspectRatio='none'"), icon, tall), (0.0, 0.0, 12.0, 24.0));
        assert_eq!(at("width=24 height=24", icon, tall), (0.0, 0.0, 24.0, 24.0), "no viewBox: not scaled");
        // The bitmap is the viewBox even when the root's own size has another shape.
        let (doc, n) = svg_doc("<svg viewBox='0 0 10 20' width=40 height=10></svg>");
        assert!(!markup(&doc, n, None, oxide_css::style::Fill::Initial).contains("width"));
    }

    #[test]
    fn inline_svgs_rasterise_once_per_markup_with_current_color() {
        let html = r#"<body style="color: rgb(0, 0, 255)"><svg viewBox="0 0 10 10"><rect width="10" height="10" fill="currentColor"/></svg></body>"#;
        let doc = oxide_html::parse(html);
        let styles = oxide_css::compute_styles(&doc, &[], &oxide_css::StyleContext::default());
        let images = ImageStore::default();
        let mut cache = SvgCache::new();
        assert!(rasterize_inline(&doc, &styles, &images, &mut cache));
        let n = doc.find_element("svg").unwrap();
        let img = images.get(&key(n)).expect("rasterised");
        // 10×10 at the 48 px minimum; the middle pixel is the inherited colour.
        assert_eq!((img.raster_width, img.raster_height), (48, 48));
        let mid = ((24 * 48 + 24) * 4) as usize;
        assert_eq!(&img.pixels[mid..mid + 4], &[0, 0, 255, 255]);
        // Unchanged markup isn't drawn again.
        assert!(!rasterize_inline(&doc, &styles, &images, &mut cache));
    }

    #[test]
    fn css_fill_on_a_wrapper_colours_the_icon() {
        // YouTube's icons: <div style="fill: currentcolor"><svg><path d=…/></svg></div>, no
        // fill attribute anywhere. They painted black.
        let html = r#"<body style="color: rgb(170, 170, 170)"><div style="fill: currentcolor"><svg viewBox="0 0 10 10"><rect width="10" height="10"/></svg></div><svg id=own viewBox="0 0 10 10" fill="red" style="fill: blue"><rect width="10" height="10"/></svg></body>"#;
        let doc = oxide_html::parse(html);
        let styles = oxide_css::compute_styles(&doc, &[], &oxide_css::StyleContext::default());
        let images = ImageStore::default();
        assert!(rasterize_inline(&doc, &styles, &images, &mut SvgCache::new()));
        let n = doc.find_element("svg").unwrap();
        let img = images.get(&key(n)).expect("rasterised");
        let mid = ((24 * 48 + 24) * 4) as usize;
        assert_eq!(&img.pixels[mid..mid + 4], &[170, 170, 170, 255]);
        // The root's own fill attribute is kept (CSS on the root itself isn't applied yet).
        let own = doc.descendants(Document::ROOT).find(|&d| doc.element(d).is_some_and(|e| e.id.as_deref() == Some("own"))).unwrap();
        assert!(markup(&doc, own, None, styles.get(own).unwrap().fill).contains("fill=\"red\""));
    }
}
