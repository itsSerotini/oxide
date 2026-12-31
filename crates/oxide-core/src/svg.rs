//! Inline `<svg>`: each rendered SVG element is serialised from the DOM as an SVG
//! document and drawn by the page's process ([`crate::picture`]) into the page's [`ImageStore`] under
//! [`key`]. Layout treats `<svg>` as a replaced element painted by node, so the UI
//! draws the bitmap in the box layout gave it.
//!
//! The HTML parser lowercases names, but SVG's are case-sensitive (`viewBox`,
//! `linearGradient`); the serialiser restores them with the HTML spec's
//! foreign-content tables. `currentColor` resolves to the element's computed `color`, and
//! what style sheets say of an element (`oxide-css/src/style/svg.rs`) goes before its
//! attributes. What it refers to elsewhere in the page (`<use href="#sign">`) comes along.

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock};

use oxide_css::values::LengthPercentageAuto as LPA;
use oxide_css::{ComputedStyle, Styles};
use oxide_html::{Document, NodeData, NodeId, svg_names};

use resvg::usvg::{self, roxmltree};

use crate::image::ImageStore;

/// The image-store key of an inline `<svg>` element's bitmap.
pub fn key(node: NodeId) -> String {
    format!("oxide-svg:{}", node.0)
}

/// What was last rasterised for each `<svg>` (a hash of its markup), so unchanged
/// SVGs aren't drawn again.
#[derive(Default)]
pub struct SvgCache {
    drawn: HashMap<NodeId, u64>,
    /// Those whose styles don't say how large they are in px, and have no viewBox to be scaled
    /// by: as large as the last layout made them.
    by_layout: HashMap<NodeId, Option<(f32, f32)>>,
}

impl SvgCache {
    /// Takes the sizes of a layout. Returns whether some are other ones.
    pub fn are_as_large_as(&mut self, geometry: &oxide_layout::Geometry) -> bool {
        let mut changed = false;
        if !self.by_layout.is_empty() {
            for r in geometry.hits.iter().chain(&geometry.boxes).filter(|r| r.kind == oxide_layout::geometry::RegionKind::Box) {
                if let Some(size) = self.by_layout.get_mut(&r.node) {
                    let new = Some((r.rect.w.round(), r.rect.h.round())).filter(|(w, h)| *w > 0.0 && *h > 0.0);
                    changed |= new.is_some() && new != *size;
                    *size = new.or(*size);
                }
            }
        }
        changed
    }
}

/// Most inline SVGs rasterised per page update (a page could hold thousands).
const MAX_SVGS: usize = 2000;
/// Deepest nesting of elements in an SVG that is drawn.
const MAX_DEPTH: usize = 500;
/// Largest SVG source.
const MAX_BYTES: usize = 32 << 20;
/// Most elements an SVG may stand for ([`expanded`]).
const MAX_EXPANDED: usize = 1_000_000;

/// Rasterises the document's outermost `<svg>` elements whose markup changed since
/// `cache` last saw them. `drawn` is called when a bitmap is there.
pub fn rasterize_inline(
    doc: &Document,
    styles: &Styles,
    images: &Arc<ImageStore>,
    cache: &mut SvgCache,
    drawn: &Arc<dyn Fn() + Send + Sync>,
) {
    let mut seen = 0;
    let mut by_layout = HashMap::new();
    let mut ids = Ids::default();
    let mut stack = vec![Document::ROOT];
    while let Some(n) = stack.pop() {
        let is_svg = doc.element(n).is_some_and(|e| &*e.name == "svg");
        if is_svg {
            seen += 1;
            if seen > MAX_SVGS {
                break;
            }
            let mut laid = None;
            if doc.element(n).is_some_and(|e| e.attr("viewbox").and_then(view_box).is_none()) && styles.get(n).and_then(own_size).is_none()
            {
                laid = cache.by_layout.get(&n).copied().flatten();
                by_layout.insert(n, laid);
            }
            let markup = markup(doc, n, styles, laid, &mut ids);
            let mut h = std::collections::hash_map::DefaultHasher::new();
            markup.hash(&mut h);
            let hash = h.finish();
            if cache.drawn.get(&n) != Some(&hash) {
                cache.drawn.insert(n, hash);
                // At twice the size it has, for sharp screens, and at least 48 px.
                let shown = styles.get(n).and_then(own_size).or(laid).map(|(w, h)| w.max(h));
                let px = shown.or(intrinsic_px(doc, n)).map_or(48, |s| (s * 2.0).clamp(48.0, 2048.0) as u32);
                images.draw(key(n), markup, px, drawn.clone());
            }
            // Nested <svg>s are part of this one's markup.
            continue;
        }
        // (Components have their signs in shadow trees.)
        let kids: Vec<NodeId> = doc.children(n).chain(doc.shadow_root(n)).collect();
        stack.extend(kids.into_iter().rev());
    }
    images.by_layout.store(!by_layout.is_empty(), Ordering::Relaxed);
    cache.by_layout = by_layout;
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

/// The size its style gives an `<svg>`, if that is both ways in px.
fn own_size(s: &ComputedStyle) -> Option<(f32, f32)> {
    let px = |l: LPA| l.lp().filter(|l| l.percent == 0.0 && l.px > 0.0).map(|l| l.px);
    Some((px(s.width)?, px(s.height)?))
}

/// The elements of a document by id (found when an SVG refers to something outside it).
#[derive(Default)]
pub struct Ids(Option<HashMap<String, NodeId>>);

impl Ids {
    fn get(&mut self, doc: &Document, id: &str) -> Option<NodeId> {
        let all = self.0.get_or_insert_with(|| {
            let mut all = HashMap::new();
            // (Those in shadow trees too: signs are only in the tree that uses them.)
            let roots = std::iter::once(Document::ROOT).chain(doc.shadow_hosts().filter_map(|h| doc.shadow_root(h)));
            for n in roots.flat_map(|r| doc.descendants(r)) {
                if let Some(id) = doc.element(n).and_then(|e| e.id.as_deref()) {
                    all.entry(id.to_string()).or_insert(n);
                }
            }
            all
        });
        all.get(id).copied()
    }
}

/// The `<svg>` at `n` as a standalone SVG document. The root gets the SVG namespace and
/// what it inherits from the page: the computed `color`, for `currentColor`, and `fill` and
/// the like from the elements around it (often `currentColor` on a wrapper). A root with a
/// viewBox is drawn at the viewBox's size. `laid`: how large it is, if its style doesn't say.
pub fn markup(doc: &Document, n: NodeId, styles: &Styles, laid: Option<(f32, f32)>, ids: &mut Ids) -> String {
    let mut w = Writer { laid, doc, styles, out: String::with_capacity(512), here: HashSet::new(), refers: Vec::new(), target: n };
    w.node(n, 0);
    // What it refers to that is elsewhere, and what that refers to.
    let mut elsewhere = String::new();
    let mut copied = 0;
    while let Some(id) = w.refers.pop() {
        if w.here.contains(&id) || copied == MAX_ELSEWHERE || elsewhere.len() + w.out.len() > MAX_BYTES {
            continue;
        }
        copied += 1;
        w.here.insert(id.clone());
        let Some(target) = ids.get(doc, &id) else { continue };
        // (One that is around it would have it in itself.)
        if doc.ancestors(n).any(|a| a == target) {
            continue;
        }
        let whole = std::mem::take(&mut w.out);
        w.target = target;
        w.node(target, 1);
        elsewhere += &std::mem::replace(&mut w.out, whole);
    }
    if !elsewhere.is_empty() {
        let end = w.out.len() - "</svg>".len();
        w.out.insert_str(end, &format!("<defs>{elsewhere}</defs>"));
    }
    w.out
}

/// Most elements elsewhere in the page that one SVG takes along.
const MAX_ELSEWHERE: usize = 200;

/// What `s` says about letters, where that isn't what those around it say.
fn lettering(s: &ComputedStyle, around: Option<&ComputedStyle>) -> Vec<(&'static str, String)> {
    let mut all = Vec::new();
    if around.is_none_or(|a| a.font_family != s.font_family) {
        let named = |f: &String| if f.contains([' ', ',']) { format!("'{}'", f.replace('\'', "")) } else { f.clone() };
        all.push(("font-family", s.font_family.iter().map(named).collect::<Vec<_>>().join(",")));
    }
    if around.is_none_or(|a| a.font_size != s.font_size) {
        all.push(("font-size", s.font_size.to_string()));
    }
    if around.is_none_or(|a| a.font_weight != s.font_weight) {
        all.push(("font-weight", s.font_weight.to_string()));
    }
    if around.is_none_or(|a| a.font_style != s.font_style) {
        all.push(("font-style", if s.font_style == oxide_css::style::FontStyle::Normal { "normal" } else { "italic" }.into()));
    }
    if around.map_or(s.letter_spacing != 0.0, |a| a.letter_spacing != s.letter_spacing) {
        all.push(("letter-spacing", s.letter_spacing.to_string()));
    }
    all
}

struct Writer<'a> {
    laid: Option<(f32, f32)>,
    doc: &'a Document,
    styles: &'a Styles,
    out: String,
    /// The ids in what is written, and those it refers to.
    here: HashSet<String>,
    refers: Vec<String>,
    /// The one all this is about: it is there whether it is shown or not.
    target: NodeId,
}

impl Writer<'_> {
    /// What style sheets give `n`, by the names of attributes. For a root, also what it
    /// inherits from the page around it.
    fn declared(&self, n: NodeId, root: bool) -> Vec<(&'static str, String)> {
        let of = |n: NodeId| self.styles.get(n).and_then(|s| s.svg.as_deref());
        let mut all: Vec<(&'static str, Option<String>)> =
            of(n).into_iter().flatten().map(|(k, v)| (*k, v.as_deref().map(str::to_string))).collect();
        if root {
            let own = |k: &str| self.doc.element(n).is_some_and(|e| e.attr(k).is_some());
            for a in self.doc.ancestors(n) {
                for (k, v) in of(a).into_iter().flatten().filter(|d| oxide_css::style::svg::is_inherited(d.0)) {
                    if !own(k) && !all.iter().any(|d| d.0 == *k && d.1.is_some()) {
                        all.push((k, v.as_deref().map(str::to_string)));
                    }
                }
            }
        }
        all.into_iter().filter_map(|(k, v)| Some((k, v?))).collect()
    }

    fn attr(&mut self, name: &str, value: &str) {
        self.refers.extend(names(value).take(100).map(str::to_string));
        self.out.push(' ');
        self.out.push_str(name);
        self.out.push_str("=\"");
        // (The library knows the word only as SVG writes it; CSS and pages also write it small.)
        let value = if value.trim().eq_ignore_ascii_case("currentcolor") { "currentColor" } else { value };
        escape(value, true, &mut self.out);
        self.out.push('"');
    }

    fn node(&mut self, n: NodeId, depth: usize) {
        let root = depth == 0;
        let doc = self.doc;
        let e = match &doc.node(n).data {
            NodeData::Text(t) => return escape(t, false, &mut self.out),
            NodeData::Element(e) => e,
            _ => return,
        };
        let style = self.styles.get(n);
        if &*e.name == "script" || n != self.target && style.is_some_and(|s| s.display == oxide_css::style::Display::None) {
            return;
        }
        if let Some(id) = &e.id {
            self.here.insert(id.to_string());
        }
        let name = svg_names::tag(&e.name);
        if name.contains(':') || !is_name(name) {
            return;
        }
        self.out.push('<');
        self.out.push_str(name);
        let mut declared = self.declared(n, root);
        let around = doc.parent_element(n).and_then(|p| self.styles.get(p));
        if let Some(s) = style {
            if s.opacity < 1.0 && !root {
                declared.push(("opacity", s.opacity.to_string()));
            }
            if !root && around.is_some_and(|a| a.visibility != s.visibility) {
                declared.push(("visibility", s.visibility.as_str().into()));
            }
        }
        // How its text looks, for what isn't said in attributes.
        if let Some(s) = style
            && (root && doc.descendants(n).any(|t| doc.element(t).is_some_and(|e| &*e.name == "text"))
                || matches!(&*e.name, "text" | "tspan" | "textpath"))
        {
            let said = |k: &str| root && e.attr(k).is_some();
            declared.extend(lettering(s, around.filter(|_| !root)).into_iter().filter(|(k, _)| !said(k)));
        }
        let vb = root.then(|| e.attr("viewbox").and_then(view_box)).flatten();
        // Without a viewBox it is as large as its box is.
        let size = style.filter(|_| root && vb.is_none()).and_then(own_size).or(self.laid.filter(|_| root));
        for a in &e.attrs {
            let an = svg_names::attribute(&a.name);
            if root && an == "xmlns" || an == "color" && style.is_some() || !is_name(an) || declared.iter().any(|d| d.0 == an) {
                continue;
            }
            // The bitmap is the viewBox, whatever the root's own size: [`fit`] places it in
            // the CSS box. A relative size without a viewBox means nothing here.
            if root && (an == "width" || an == "height") && (a.value.contains('%') || vb.is_some() || size.is_some()) {
                continue;
            }
            // (One that comes to nothing.)
            if an != "style" && a.value.contains("var(") {
                continue;
            }
            if an == "style" && !declared.is_empty() {
                // What was declared is there already, worked out.
                let known = |d: &&str| {
                    let name = d.split(':').next().unwrap_or("").trim();
                    !d.contains("var(") && !declared.iter().any(|k| k.0.eq_ignore_ascii_case(name))
                };
                let rest = a.value.split(';').filter(known).collect::<Vec<_>>().join(";");
                self.attr("style", &rest);
                continue;
            }
            self.attr(an, &a.value);
        }
        if root {
            self.out.push_str(" xmlns=\"http://www.w3.org/2000/svg\" xmlns:xlink=\"http://www.w3.org/1999/xlink\"");
            if let Some((w, h)) = size {
                self.out.push_str(&format!(" width=\"{w}\" height=\"{h}\""));
            }
        }
        if let Some(s) = style
            && (root || around.is_some_and(|a| a.color != s.color))
        {
            let c = s.color;
            self.out.push_str(&format!(" color=\"rgba({},{},{},{})\"", c.r, c.g, c.b, f32::from(c.a) / 255.0));
        }
        for (k, v) in &declared {
            self.attr(k, v);
        }
        self.out.push('>');
        if depth < MAX_DEPTH {
            doc.children(n).for_each(|c| self.node(c, depth + 1));
        }
        self.out.push_str("</");
        self.out.push_str(name);
        self.out.push('>');
    }
}

/// Whether an element or an attribute can be called `name` in the XML that is written. Pages
/// have more than that: `@click`, `:class`, and prefixes of drawing programs that stand for
/// nothing here (one of these, and there would be no picture at all).
fn is_name(name: &str) -> bool {
    let local = name.strip_prefix("xlink:").or_else(|| name.strip_prefix("xml:")).unwrap_or(name);
    local.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && local.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

/// The SVG for an address that ends in `#name`: many signs share a file whose styles show
/// only the `:target`, a pseudo-class the library doesn't know. `None`: it is as it was.
pub(crate) fn with_target(bytes: &[u8], name: &str) -> Option<Vec<u8>> {
    let plain = !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || "-_.".contains(c));
    let text = std::str::from_utf8(bytes).ok().filter(|t| plain && t.contains(":target"))?;
    Some(text.replace(":target", &format!("[id='{name}']")).into_bytes())
}

/// Whether an SVG file says how large it is, not only what shape it has.
pub(crate) fn has_size(bytes: &[u8]) -> bool {
    let text = std::str::from_utf8(&bytes[..bytes.len().min(64 << 10)]).unwrap_or_default();
    let Some(tag) = text.split_once("<svg").and_then(|(_, rest)| rest.split('>').next()) else { return true };
    let says = |name: &str| {
        let value = tag.split(name).skip(1).find_map(|v| v.trim_start().strip_prefix('='));
        value.is_some_and(|v| !v.trim_start().trim_start_matches(['"', '\'']).split(['"', '\'']).next().unwrap_or_default().contains('%'))
    };
    [" width", " height", "\nwidth", "\nheight", "\twidth", "\theight"].iter().any(|n| says(n)) || !tag.contains("viewBox")
}

/// Parses an SVG. `None` if it is no valid one, or one made to exhaust the browser:
/// elements in each other thousands deep, or a few that refer to each other so that they
/// stand for millions.
///
/// Pictures inside it come from `data:` addresses only: the library would open any file
/// or network share an `<image>` names, if the sandbox let it.
pub(crate) fn tree(bytes: &[u8]) -> Option<usvg::Tree> {
    tree_within(bytes, MAX_EXPANDED, true)
}

/// `room`: how many elements it may stand for. `pictures`: whether SVGs inside it are drawn.
fn tree_within(bytes: &[u8], room: usize, pictures: bool) -> Option<usvg::Tree> {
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
    let refers = References { ids, styled: styled(&doc)?, room };
    let (size, _) = expanded(doc.root(), &refers, &mut HashMap::new(), 0)?;
    // Each element could be one more copy of a picture.
    let each = room / size.max(1);
    let image_href = usvg::ImageHrefResolver {
        resolve_data: Box::new(move |mime, data, _, _| match mime {
            "image/svg+xml" | "text/plain" if pictures => tree_within(&data, each, false).map(usvg::ImageKind::SVG),
            _ => None,
        }),
        resolve_string: Box::new(|_, _, _| None),
    };
    let font = &Lettering { asked: AtomicUsize::new(0) };
    usvg::Tree::from_xmltree(&doc, &usvg::Options::default(), &usvg::Resolvers { image_href, font }).ok()
}

/// The fonts of the system, read when an SVG has text for the first time.
static SYSTEM: LazyLock<usvg::FontdbResolver> = LazyLock::new(usvg::FontdbResolver::system);

/// How often an SVG may ask which other font has a letter: all are looked through each time.
const MAX_ASKED: usize = 200;

/// The fonts of the text in one SVG.
struct Lettering {
    asked: AtomicUsize,
}

impl usvg::FontResolver for Lettering {
    fn select_font(&self, font: &usvg::Font) -> Option<usvg::FontKey> {
        SYSTEM.select_font(font)
    }

    fn select_fallback(&self, c: char, font: &usvg::Font, used: &[usvg::FontKey]) -> Option<usvg::FontKey> {
        (self.asked.fetch_add(1, Ordering::Relaxed) < MAX_ASKED).then(|| SYSTEM.select_fallback(c, font, used)).flatten()
    }

    fn load(&self, key: usvg::FontKey) -> Option<usvg::FontData> {
        SYSTEM.load(key)
    }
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

/// What the elements of an SVG refer to.
struct References<'a, 'i> {
    ids: HashMap<&'a str, roxmltree::Node<'a, 'i>>,
    /// By element: the values its `<style>` sheets give it that refer to something.
    styled: HashMap<roxmltree::NodeId, Vec<&'a str>>,
    room: usize,
}

/// An element, for the style sheet parser `usvg` uses.
struct Styled<'a, 'i>(roxmltree::Node<'a, 'i>);

impl simplecss::Element for Styled<'_, '_> {
    fn parent_element(&self) -> Option<Self> {
        self.0.parent_element().map(Styled)
    }
    fn prev_sibling_element(&self) -> Option<Self> {
        self.0.prev_sibling_element().map(Styled)
    }
    fn has_local_name(&self, name: &str) -> bool {
        self.0.tag_name().name() == name
    }
    fn attribute_matches(&self, name: &str, operator: simplecss::AttributeOperator<'_>) -> bool {
        self.0.attribute(name).is_some_and(|v| operator.matches(v))
    }
    fn pseudo_class_matches(&self, class: simplecss::PseudoClass<'_>) -> bool {
        matches!(class, simplecss::PseudoClass::FirstChild) && self.prev_sibling_element().is_none()
    }
}

/// [`References::styled`]. `None`: too much to look through.
fn styled<'a>(doc: &'a roxmltree::Document<'_>) -> Option<HashMap<roxmltree::NodeId, Vec<&'a str>>> {
    let mut sheet = simplecss::StyleSheet::new();
    for n in doc.descendants().filter(|n| n.tag_name().name() == "style") {
        sheet.parse_more(n.text().unwrap_or(""));
    }
    sheet.rules.retain(|r| r.declarations.iter().any(|d| d.value.contains("url(")));
    let mut out: HashMap<_, Vec<_>> = HashMap::new();
    if sheet.rules.is_empty() {
        return Some(out);
    }
    let elements = doc.descendants().filter(|n| n.is_element());
    if elements.clone().count().saturating_mul(sheet.rules.len()) > 20 * MAX_EXPANDED {
        return None;
    }
    for n in elements {
        for r in sheet.rules.iter().filter(|r| r.selector.matches(&Styled(n))) {
            out.entry(n.id()).or_default().extend(r.declarations.iter().map(|d| d.value).filter(|v| v.contains("url(")));
        }
    }
    Some(out)
}

/// The names an attribute's or a property's value refers to: `#name`, and every `url(#name)`.
fn names(value: &str) -> impl Iterator<Item = &str> {
    let end = |s: &'_ str| s.find(['"', '\'', ')', ' ']).unwrap_or(s.len());
    let whole = value.trim().strip_prefix('#').map(|id| &id[..end(id)]);
    let urls = value.split("url(").skip(1).filter_map(move |r| {
        let id = r.trim_start_matches(|c: char| c == '"' || c == '\'' || c.is_whitespace()).strip_prefix('#')?;
        Some(&id[..end(id)])
    });
    whole.into_iter().chain(urls)
}

/// How many elements `n` stands for, with what it refers to (`<use>`, patterns, masks)
/// counted wherever it does, and how deep they nest. `None`: too many, or too deep.
fn expanded<'a, 'i>(
    n: roxmltree::Node<'a, 'i>,
    refers: &References<'a, 'i>,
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
    let styled = refers.styled.get(&n.id()).into_iter().flatten().copied();
    let referred = n.attributes().map(|a| a.value()).chain(styled).flat_map(names).filter_map(|id| refers.ids.get(id)).copied();
    let (mut size, mut levels) = (1usize, 0);
    for c in n.children().filter(|c| c.is_element()).chain(referred) {
        let (s, l) = expanded(c, refers, known, depth + 1)?;
        size += s;
        levels = levels.max(l);
        if size > refers.room {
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
            // (XML can't have these at all.)
            '\0'..'\t' | '\x0b' | '\x0c' | '\x0e'..' ' | '\u{fffe}' | '\u{ffff}' => {}
            c => out.push(c),
        }
    }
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
    fn what_xml_has_no_names_for_is_left_out() {
        // LinkedIn's logo says `xmlns:xlink` itself; twice is an error.
        let (doc, n) = svg_doc(
            "<svg viewBox='0 0 9 9' xmlns='http://www.w3.org/2000/svg' xmlns:xlink='http://www.w3.org/1999/xlink' @click='x' :class='y' [z]=1>\
             <sodipodi:view></sodipodi:view><g sketch:type='MSPage' color='red'><path xml:space='preserve' d='M0 0h9v9z'/></g></svg>",
        );
        let styles = oxide_css::compute_styles(&doc, &[], &oxide_css::StyleContext::default());
        let m = markup(&doc, n, &styles, None, &mut Ids::default());
        assert!(m.contains("<path xml:space=\"preserve\"") && !m.contains("sketch") && !m.contains("view>"), "{m}");
        assert!(tree(m.as_bytes()).is_some(), "{m}");
    }

    #[test]
    fn markup_restores_svg_case_and_drops_relative_root_size() {
        let (doc, n) = svg_doc(
            r#"<svg viewBox="0 0 24 24" width="100%" height="100%" style="display:block"><defs><linearGradient id="g" gradientUnits="userSpaceOnUse"><stop offset="0"/></linearGradient></defs><path d="M0 0h24v24z" fill="currentColor"/><script>x</script></svg>"#,
        );
        let sheet = oxide_css::parse_stylesheet("svg { color: red }");
        let styles = oxide_css::compute_styles(&doc, &[&sheet], &oxide_css::StyleContext::default());
        let m = markup(&doc, n, &styles, None, &mut Ids::default());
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
        let styles = oxide_css::compute_styles(&doc, &[], &oxide_css::StyleContext::default());
        assert!(!markup(&doc, n, &styles, None, &mut Ids::default()).contains("width"));
    }

    #[test]
    fn inline_svgs_rasterise_once_per_markup_with_current_color() {
        let html = r#"<body style="color: rgb(0, 0, 255)"><svg viewBox="0 0 10 10"><rect width="10" height="10" fill="currentcolor"/></svg></body>"#;
        let doc = oxide_html::parse(html);
        let styles = oxide_css::compute_styles(&doc, &[], &oxide_css::StyleContext::default());
        let images = crate::image::tests::with_process();
        let mut cache = SvgCache::default();
        let (tx, rx) = std::sync::mpsc::channel();
        let drawn: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            let _ = tx.send(());
        });
        rasterize_inline(&doc, &styles, &images, &mut cache, &drawn);
        rx.recv().unwrap();
        let n = doc.find_element("svg").unwrap();
        let img = images.get(&key(n)).expect("rasterised");
        // 10×10 at the 48 px minimum; the middle pixel is the inherited colour.
        assert_eq!((img.raster_width, img.raster_height), (48, 48));
        let mid = ((24 * 48 + 24) * 4) as usize;
        assert_eq!(&img.pixels[mid..mid + 4], &[0, 0, 255, 255]);
        // Unchanged markup isn't drawn again.
        rasterize_inline(&doc, &styles, &images, &mut cache, &drawn);
        assert!(rx.recv_timeout(std::time::Duration::from_millis(100)).is_err());
    }

    #[test]
    fn css_fill_on_a_wrapper_colours_the_icon() {
        // YouTube's icons: <div style="fill: currentcolor"><svg><path d=…/></svg></div>, no
        // fill attribute anywhere. They painted black.
        let html = r#"<body style="color: rgb(170, 170, 170)"><div style="fill: currentcolor"><svg viewBox="0 0 10 10"><rect width="10" height="10"/></svg></div><svg id=own viewBox="0 0 10 10" fill="red" style="fill: blue"><rect width="10" height="10"/></svg></body>"#;
        let doc = oxide_html::parse(html);
        let styles = oxide_css::compute_styles(&doc, &[], &oxide_css::StyleContext::default());
        let images = crate::image::tests::with_process();
        let (tx, rx) = std::sync::mpsc::channel();
        let drawn: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            let _ = tx.send(());
        });
        rasterize_inline(&doc, &styles, &images, &mut SvgCache::default(), &drawn);
        rx.recv().and_then(|()| rx.recv()).unwrap();
        let n = doc.find_element("svg").unwrap();
        let img = images.get(&key(n)).expect("rasterised");
        let mid = ((24 * 48 + 24) * 4) as usize;
        assert_eq!(&img.pixels[mid..mid + 4], &[170, 170, 170, 255]);
    }

    #[test]
    fn signs_in_components_are_drawn() {
        let mut doc = oxide_html::parse("<div><b></b></div>");
        let host = doc.find_element("div").unwrap();
        let root = doc.attach_shadow(host);
        let svg = doc.create_element("svg");
        doc.append(root, svg);
        let styles = oxide_css::compute_styles(&doc, &[], &oxide_css::StyleContext::default());
        let mut cache = SvgCache::default();
        rasterize_inline(&doc, &styles, &Arc::new(ImageStore::default()), &mut cache, &(Arc::new(|| {}) as Arc<_>));
        assert!(cache.drawn.contains_key(&svg));
        let b = doc.find_element("b").unwrap();
        let all: Vec<_> = doc.descendants_and_shadows(Document::ROOT).filter(|n| [host, svg, b].contains(n)).collect();
        assert_eq!(all, [host, svg, b]);
    }

    fn drawn_as(css: &str, html: &str) -> String {
        let doc = oxide_html::parse(html);
        let sheet = oxide_css::parse_stylesheet(css);
        let styles = oxide_css::compute_styles(&doc, &[&sheet], &oxide_css::StyleContext::default());
        let all = doc.descendants(Document::ROOT);
        let n = all.filter(|&n| doc.element(n).is_some_and(|e| &*e.name == "svg")).last().unwrap();
        markup(&doc, n, &styles, None, &mut Ids::default())
    }

    #[test]
    fn one_without_a_size_is_as_large_as_it_was_laid_out() {
        let (doc, n) = svg_doc("<svg style='width:100%;height:50%'><rect width='100%' height='9'/></svg>");
        let styles = oxide_css::compute_styles(&doc, &[], &oxide_css::StyleContext::default());
        let images = Arc::new(ImageStore::default());
        let mut cache = SvgCache::default();
        rasterize_inline(&doc, &styles, &images, &mut cache, &(Arc::new(|| {}) as Arc<_>));
        assert!(images.by_layout.load(Ordering::Relaxed));
        let rect = oxide_layout::Rect::new(3.0, 4.0, 82.2, 38.0);
        let region = oxide_layout::geometry::Region { rect, node: n, space: None, kind: oxide_layout::geometry::RegionKind::Box };
        let geometry = oxide_layout::Geometry { hits: vec![region], ..Default::default() };
        assert!(cache.are_as_large_as(&geometry) && !cache.are_as_large_as(&geometry), "it is news once");
        let m = markup(&doc, n, &styles, cache.by_layout[&n], &mut Ids::default());
        assert!(m.starts_with("<svg width=\"82\" height=\"38\"") || m.contains(" width=\"82\" height=\"38\""), "{m}");
    }

    #[test]
    fn text_has_the_letters_of_its_style() {
        let css = "svg { font: bold 20px Arial, 'Two Words' } .i { font-style: italic; font-size: 9px }";
        let m = drawn_as(css, "<svg font-size=8><text>a<tspan class=i>b</tspan></text><text font-weight=400>c</text></svg>");
        let root = m.split('>').next().unwrap();
        assert!(root.contains("font-family=\"Arial,'Two Words'\" font-weight=\"700\""), "{m}");
        assert_eq!(root.matches("font-size").count(), 1, "{m}");
        assert!(m.contains("<tspan class=\"i\" font-size=\"9\" font-style=\"italic\">") && m.contains("<text font-weight=\"400\">"), "{m}");
        assert!(!drawn_as(css, "<svg><path /></svg>").contains("font"), "only where there is text");
    }

    #[test]
    fn style_sheets_go_before_attributes() {
        let css = "div { fill: red; stroke: blue } .a { fill: none; stroke: currentColor; stroke-width: 2px; color: lime }
                   #own { fill: blue } .no { display: none } .half { opacity: .5 }";
        let m = drawn_as(
            css,
            "<div><svg id=own viewBox='0 0 9 9' fill=red stroke=green><path class=a fill=red d=M0,0 /><g class=no></g><g class=half /></svg></div>",
        );
        assert!(m.starts_with("<svg id=\"own\" viewBox=\"0 0 9 9\" stroke=\"green\"") && m.contains("fill=\"rgba(0,0,255,1)\""), "{m}");
        let path = "<path class=\"a\" d=\"M0,0\" color=\"rgba(0,255,0,1)\" fill=\"none\" stroke=\"currentColor\" stroke-width=\"2\">";
        assert!(m.contains(path) && !m.contains("\"no\"") && m.contains("<g class=\"half\" opacity=\"0.5\">"), "{m}");
        let m = drawn_as(css, "<div><svg><path style='--c: red; fill: var(--c); clip-rule: evenodd' /></svg></div>");
        let v = drawn_as(css, "<div style='--c: red'><svg><path fill='var(--c)' stroke='var(--none)' /></svg></div>");
        assert!(v.contains("<path fill=\"rgba(255,0,0,1)\">"), "{v}");
        assert!(m.contains("fill=\"rgba(255,0,0,1)\"") && m.contains("stroke=\"rgba(0,0,255,1)\"") && !m.contains("var("), "{m}");
    }

    #[test]
    fn what_it_refers_to_elsewhere_comes_along() {
        let signs = "<svg style='display:none'><symbol id=sign viewBox='0 0 9 9'><path fill='url(#g)' d=M0,0 /></symbol>
                     <linearGradient id=g><stop/></linearGradient><path id=other /></svg>";
        let m = drawn_as("svg { width: 20px; height: 20px }", &format!("{signs}<svg><use href='#sign'/><use href='#none'/></svg>"));
        assert!(m.contains(" width=\"20\" height=\"20\""), "as large as its box: {m}");
        assert!(m.ends_with("</linearGradient></defs></svg>") && m.contains("<defs><symbol id=\"sign\"") && !m.contains("other"), "{m}");
        // One that has itself in it.
        let m = drawn_as("", "<div id=around><svg><use href='#around'/></svg></div>");
        assert!(!m.contains("defs"), "{m}");
    }

    /// An SVG of 50 by 50 with `defs` (style sheets too) and `body`.
    fn drawn(defs: &str, body: &str) -> Option<crate::picture::Picture> {
        let s = format!("<svg xmlns='http://www.w3.org/2000/svg' width='50' height='50'><defs>{defs}</defs>{body}</svg>");
        crate::picture::decode(&Arc::new(crate::ipc::Blob(s.into_bytes())), crate::picture::PictureKind::SvgAt(50))
    }

    fn red(img: &crate::picture::Picture) -> bool {
        img.pixels.0.chunks(4).any(|p| p[0] > 200 && p[1] < 50)
    }

    #[test]
    fn an_address_can_name_the_part_to_show() {
        let svg = "<svg xmlns='http://www.w3.org/2000/svg' width='50' height='50'><style><![CDATA[svg>[id]{display:none}svg>[id]:target{display:inline}]]></style>\
                   <path id='a-1' fill='blue' d='M0 0h50v50z'/><g id='b'><path fill='red' d='M0 0h50v50z'/></g></svg>";
        let shown = |name: &str| {
            let bytes = with_target(svg.as_bytes(), name).unwrap_or(svg.into());
            crate::picture::decode(&Arc::new(crate::ipc::Blob(bytes)), crate::picture::PictureKind::SvgAt(50)).unwrap()
        };
        assert!(red(&shown("b")));
        assert!(!red(&shown("a-1")) && shown("a-1").pixels.0.iter().any(|p| *p > 200));
        for none in ["", "c", "b']{} [id"] {
            assert!(shown(none).pixels.0.iter().all(|p| *p == 0), "{none}");
        }
    }

    /// Patterns that each paint with the one before, twice.
    #[test]
    fn references_of_every_kind_are_counted() {
        let make = |levels: usize, refers: &dyn Fn(usize) -> String, rule: &dyn Fn(usize) -> String| {
            let mut defs = String::new();
            for i in 0..levels {
                let by = if i == 0 { "fill='red'".into() } else { refers(i - 1) };
                defs += &format!(
                    "<pattern id='p{i}' width='9' height='9' patternUnits='userSpaceOnUse'><rect class='c{i}' width='5' height='5' {by}/></pattern>"
                );
            }
            let css: String = (1..levels).map(rule).collect();
            drawn(&format!("<style>{css}</style>{defs}"), &format!("<rect width='50' height='50' fill='url(#p{})'/>", levels - 1))
        };
        let none = |_: usize| String::new();
        let kinds = |levels| {
            [
                make(levels, &|i| format!("fill='url(#p{i})' stroke='url(#p{i})'"), &none),
                make(levels, &|i| format!("style='fill:url(#p{i});stroke:url( \"#p{i}\")'"), &none),
                make(levels, &none, &|i| format!("pattern > .c{i} {{ fill: url(#p{0}); stroke: url(#p{0}) }}", i - 1)),
            ]
        };
        for (i, img) in kinds(4).iter().enumerate() {
            assert!(img.as_ref().is_some_and(red), "{i} is drawn");
        }
        for (i, img) in kinds(40).iter().enumerate() {
            assert!(img.is_none(), "{i} is refused");
        }
    }

    /// A page's process has no way to them either, but may share its memory with others: a page must not have it open what it names.
    #[test]
    fn pictures_in_a_picture_never_come_from_the_disk() {
        let svg = "<svg xmlns='http://www.w3.org/2000/svg' width='50' height='50'><rect width='50' height='50' fill='red'/></svg>";
        let file = std::env::temp_dir().join(format!("oxide-svg-test-{}.svg", std::process::id()));
        std::fs::write(&file, svg).unwrap();
        let image = |href: &str| drawn("", &format!("<image href='{href}' width='50' height='50'/>")).unwrap();
        let path = file.display().to_string();
        let shown =
            [image(&path), image(&path.replace('\\', "/")), image(url::Url::from_file_path(&file).unwrap().as_str())].map(|i| red(&i));
        let _ = std::fs::remove_file(&file);
        assert_eq!(shown, [false; 3]);
        let data = |s: &str| format!("data:image/svg+xml,{}", s.bytes().map(|b| format!("%{b:02X}")).collect::<String>());
        assert!(red(&image(&data(svg))));
        // One in another in another, and one that stands for more than there is room for.
        let around = |href: &str| {
            format!("<svg xmlns='http://www.w3.org/2000/svg' width='50' height='50'><image href='{href}' width='50' height='50'/></svg>")
        };
        assert!(!red(&image(&data(&around(&data(svg))))));
        let copies: String = (1..30).map(|i| format!("<g id='g{i}'><use href='#g{0}'/><use href='#g{0}'/></g>", i - 1)).collect();
        let many = format!(
            "<svg xmlns='http://www.w3.org/2000/svg' width='50' height='50'><rect id='g0' width='50' height='50' fill='red'/>{copies}</svg>"
        );
        assert!(!red(&image(&data(&many))));
    }
}
