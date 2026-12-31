//! Web fonts (`@font-face`): collected from a page's stylesheets, fetched after the page
//! is shown if its text needs them, decoded to plain TrueType/OpenType and kept in the page's
//! [`FontStore`]. The UI registers them with its text systems under their CSS family
//! name; layouts are redone when they arrive.

use std::io::Read;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::page::Page;
use oxide_css::media::MediaContext;
use oxide_css::{Declaration, Styles, Stylesheet};
use oxide_html::{Document, NodeId};
use oxide_net::NetClient;

/// Fonts fetched per page, and the largest one accepted.
pub(crate) const MAX_FONTS: usize = 64;
const MAX_FONT_BYTES: usize = 8 * 1024 * 1024;

/// A decoded web font, ready for a font database.
#[derive(Debug)]
pub struct WebFont {
    /// What pages say it is.
    pub face: FontFace,
    /// TrueType or OpenType data.
    pub data: Arc<Vec<u8>>,
}

/// A page's web fonts; shared by its script snapshots like the image store.
#[derive(Debug, Default)]
pub struct FontStore {
    fonts: parking_lot::Mutex<Vec<Arc<WebFont>>>,
    version: AtomicU64,
    /// What was fetched, by the page loader or for its scripts.
    wanted: parking_lot::Mutex<Wanted>,
    /// What the page declares now, the weakest first.
    declared: parking_lot::Mutex<Arc<Vec<FontFace>>>,
    /// How many are on their way.
    coming: AtomicU64,
}

impl FontStore {
    /// The faces that `page` needs now and that weren't given before. They count as coming
    /// until [`load_faces`] is done with them: call this before anyone hears of `page`.
    pub(crate) fn want(&self, page: &Page) -> Vec<FontFace> {
        self.want_of((&page.document, &page.styles, &page.sheets), &page.media)
    }

    fn want_of(&self, page: (&Document, &Styles, &Arc<Vec<Stylesheet>>), media: &MediaContext) -> Vec<FontFace> {
        let mut wanted = self.wanted.lock();
        let faces = wanted.next(page, media);
        let before = std::mem::replace(&mut *self.declared.lock(), wanted.declared.clone());
        if before != wanted.declared {
            self.version.fetch_add(1, Ordering::Release);
        }
        self.coming.fetch_add(faces.len() as u64, Ordering::AcqRel);
        faces
    }

    /// One that was coming is there, or can't be had.
    fn came(&self, font: Option<WebFont>) {
        self.fonts.lock().extend(font.map(Arc::new));
        // (In this order: a layout that still saw one coming is of an older version.)
        self.coming.fetch_sub(1, Ordering::AcqRel);
        self.version.fetch_add(1, Ordering::Release);
    }

    /// Whether some are on their way. (Ask before [`FontStore::all`]: what comes in between is
    /// in it, then.)
    pub fn are_coming(&self) -> bool {
        self.coming.load(Ordering::Acquire) > 0
    }

    /// Those the page declares now, in that order and not in the one they came in: of two for
    /// the same text the later one counts.
    pub fn all(&self) -> Vec<Arc<WebFont>> {
        let declared = self.declared.lock().clone();
        let place = |f: &Arc<WebFont>| declared.iter().position(|d| *d == f.face);
        let mut fonts: Vec<_> = self.fonts.lock().iter().filter_map(|f| Some((place(f)?, f.clone()))).collect();
        fonts.sort_by_key(|f| f.0);
        fonts.into_iter().map(|f| f.1).collect()
    }

    /// Bumped whenever a font arrives or fails to (part of the layout cache key).
    pub fn version(&self) -> u64 {
        self.version.load(Ordering::Acquire)
    }
}

/// One `@font-face` rule: the family and the first source Oxide can use.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FontFace {
    pub family: String,
    pub url: String,
    /// The lightest and the heaviest it has.
    pub weight: Option<(u16, u16)>,
    pub italic: bool,
    /// The characters it is for (`unicode-range`); none: all it has.
    pub ranges: Vec<(u32, u32)>,
}

fn declaration<'a>(decls: &'a [Declaration], name: &str) -> Option<&'a Declaration> {
    decls.iter().rev().find(|d| d.name == name)
}

/// The `src` entry to fetch: the first `url()` in a format we can decode (WOFF2, WOFF,
/// TrueType, OpenType), judged by `format()` or else by the file extension.
fn pick_source(src: &Declaration) -> Option<String> {
    use oxide_css::parser::ComponentValue as CV;
    use oxide_css::tokenizer::Token;
    for group in src.value.split(|c| matches!(c, CV::Token(Token::Comma))) {
        let mut url = None;
        let mut format = None;
        for c in group {
            match c {
                CV::Token(Token::Url(u)) => url = Some(u.clone()),
                CV::Function { name, args } if name.eq_ignore_ascii_case("url") => {
                    url = args.iter().find_map(|a| match a {
                        CV::Token(Token::String(s)) => Some(s.clone()),
                        _ => None,
                    })
                }
                CV::Function { name, args } if name.eq_ignore_ascii_case("format") => {
                    format = args.iter().find_map(|a| match a {
                        CV::Token(Token::String(s) | Token::Ident(s)) => Some(s.to_ascii_lowercase()),
                        _ => None,
                    })
                }
                _ => {}
            }
        }
        let Some(url) = url else { continue };
        let ok = match format.as_deref() {
            Some(f) => matches!(f, "woff2" | "woff" | "truetype" | "opentype" | "woff2-variations" | "truetype-variations"),
            None => {
                let path = url.split(['?', '#']).next().unwrap_or("").to_ascii_lowercase();
                ![".svg", ".eot"].iter().any(|e| path.ends_with(e))
            }
        };
        if ok {
            return Some(url);
        }
    }
    None
}

/// The `@font-face` rules in `sheets` that apply, the weakest first, each once.
pub fn font_faces(sheets: &[Stylesheet], media: &MediaContext) -> Vec<FontFace> {
    let mut out: Vec<FontFace> = Vec::new();
    for decls in &oxide_css::style::font_faces(sheets, media) {
        let family = declaration(decls, "font-family").and_then(|d| {
            let quoted = d.value.iter().find_map(|c| match c {
                oxide_css::parser::ComponentValue::Token(oxide_css::tokenizer::Token::String(s)) => Some(s.trim().to_string()),
                _ => None,
            });
            // (Without quotes a name may be of several words.)
            let words = || d.value.iter().filter_map(|c| c.ident()).collect::<Vec<_>>().join(" ");
            quoted.or_else(|| Some(words()).filter(|w| !w.is_empty()))
        });
        let url = declaration(decls, "src").and_then(pick_source);
        if let (Some(family), Some(url)) = (family, url) {
            let italic = declaration(decls, "font-style")
                .and_then(|d| d.value.iter().find_map(|c| c.ident()))
                .is_some_and(|i| i.eq_ignore_ascii_case("italic") || i.eq_ignore_ascii_case("oblique"));
            let ranges = declaration(decls, "unicode-range").map_or(Vec::new(), |d| match &d.value[..] {
                [oxide_css::parser::ComponentValue::Token(oxide_css::tokenizer::Token::Ranges(r))] => ranges(r),
                _ => Vec::new(),
            });
            let face = FontFace { family, url, weight: weights(declaration(decls, "font-weight")), italic, ranges };
            // (Said twice, the stronger one counts.)
            out.retain(|f| *f != face);
            out.push(face);
        }
    }
    out
}

/// What a page's text needs of its fonts: families, weights and slants, and for which characters.
#[derive(Default)]
struct Uses {
    of: std::collections::HashMap<(usize, u16, bool), Use>,
}

struct Use {
    families: Arc<Vec<String>>,
    ascii: u128,
    others: std::collections::HashSet<char>,
}

impl Uses {
    /// What the page shows. (Text that isn't shown needs no font, but asking the parent is enough.)
    fn of(doc: &Document, styles: &Styles) -> Self {
        let mut uses = Self::default();
        for i in 0..doc.len() {
            let n = NodeId(i as u32);
            let node = doc.node(n);
            if let Some(text) = node.text() {
                if let Some(style) = node.parent.and_then(|p| styles.get(p)) {
                    uses.add(style, text);
                }
            } else if let Some(e) = node.element() {
                for style in [styles.before(n), styles.after(n)].into_iter().flatten() {
                    for part in style.content.iter().flat_map(|c| c.iter()) {
                        match part {
                            oxide_css::counters::Part::Text(t) => uses.add(style, t),
                            oxide_css::counters::Part::Image(_) => {}
                            oxide_css::counters::Part::Counter { .. } => uses.add(style, "1"),
                        }
                    }
                }
                if matches!(&*e.name, "input" | "textarea" | "select")
                    && let Some(style) = styles.get(n)
                {
                    uses.add(style, "a");
                    uses.add(style, e.attr("placeholder").unwrap_or_default());
                    uses.add(style, e.attr("value").unwrap_or_default());
                }
            }
        }
        uses
    }

    fn add(&mut self, style: &oxide_css::ComputedStyle, text: &str) {
        if style.display == oxide_css::style::Display::None || text.trim_ascii().is_empty() {
            return;
        }
        // Children have the very list of their parent, so its address stands for it.
        let key = (Arc::as_ptr(&style.font_family) as usize, style.font_weight, style.font_style != oxide_css::style::FontStyle::Normal);
        let of = self.of.entry(key).or_insert_with(|| Use { families: style.font_family.clone(), ascii: 0, others: Default::default() });
        for c in text.chars() {
            match c as u32 {
                c @ 0..128 => of.ascii |= 1 << c,
                _ => {
                    of.others.insert(c);
                }
            }
        }
        // `text-transform` may ask for the other case.
        const UPPER: u128 = 0x07ff_fffe << 64;
        of.ascii |= (of.ascii >> 32) & UPPER | (of.ascii & UPPER) << 32;
    }
}

impl Use {
    fn meets(&self, ranges: &[(u32, u32)]) -> bool {
        ranges.is_empty()
            || ranges.iter().any(|&(a, b)| {
                (a..=b.min(127)).any(|c| self.ascii >> c & 1 == 1)
                    || (b > 127 && self.others.iter().any(|&c| (a..=b).contains(&(c as u32))))
            })
    }
}

/// How far a font for the weights `have` is from `want`, in the order CSS looks for one.
fn weight_distance(have: (u16, u16), want: u16) -> u32 {
    let nearest = want.clamp(have.0, have.1);
    let off = u32::from(nearest.abs_diff(want));
    let good = match want {
        400..=500 => nearest > want && nearest <= 500,
        ..400 => nearest < want,
        501.. => nearest > want,
    };
    match () {
        _ if off == 0 || good => off,
        _ if (400..=500).contains(&want) && nearest > want => 2000 + off,
        _ => 1000 + off,
    }
}

/// The fonts that a page declares and its text needs, each given once.
#[derive(Debug, Default)]
pub(crate) struct Wanted {
    given: std::collections::HashSet<FontFace>,
    /// What these stylesheets declare.
    sheets: Option<(Arc<Vec<Stylesheet>>, MediaContext)>,
    declared: Arc<Vec<FontFace>>,
}

impl Wanted {
    fn next(&mut self, (doc, styles, sheets): (&Document, &Styles, &Arc<Vec<Stylesheet>>), media: &MediaContext) -> Vec<FontFace> {
        if !self.sheets.as_ref().is_some_and(|(s, m)| Arc::ptr_eq(s, sheets) && m == media) {
            self.declared = Arc::new(font_faces(sheets, media));
            self.sheets = Some((sheets.clone(), *media));
        }
        if self.given.len() >= MAX_FONTS || self.declared.iter().all(|f| self.given.contains(f)) {
            return Vec::new();
        }
        let mut out = Vec::new();
        for (&(_, weight, italic), of) in &Uses::of(doc, styles).of {
            for family in of.families.iter() {
                let far = |f: &FontFace| (f.italic != italic, weight_distance(f.weight.unwrap_or((400, 400)), weight));
                let named = || self.declared.iter().filter(|f| f.family.eq_ignore_ascii_case(family));
                let Some(best) = named().map(far).min() else { continue };
                for f in named().filter(|f| far(f) == best && of.meets(&f.ranges)) {
                    if self.given.len() < MAX_FONTS && !self.given.contains(f) {
                        self.given.insert(f.clone());
                        out.push(f.clone());
                    }
                }
            }
        }
        // In the order of the rules: which of two comes first shouldn't depend on chance.
        out.sort_by_key(|f| self.declared.iter().position(|d| d == f));
        out
    }
}

/// `unicode-range` as pairs of the first and the last character.
fn ranges(text: &str) -> Vec<(u32, u32)> {
    text.split(',')
        .filter_map(|r| {
            let r = r.trim().strip_prefix(['u', 'U'])?.strip_prefix('+')?;
            let hex = |s: &str| u32::from_str_radix(s, 16).ok();
            let (a, b) = match r.split_once('-') {
                Some((a, b)) => (hex(a)?, hex(b)?),
                None => (hex(&r.replace('?', "0"))?, hex(&r.replace('?', "F"))?),
            };
            (a <= b).then_some((a, b.min(0x10_ffff)))
        })
        .collect()
}

/// `font-weight` of a rule: one, or the first and the last that the font has. `None`: all
/// that turn out to be in the file.
fn weights(d: Option<&Declaration>) -> Option<(u16, u16)> {
    use oxide_css::parser::ComponentValue as CV;
    use oxide_css::tokenizer::Token;
    let d = d.filter(|d| !d.value.iter().filter_map(|c| c.ident()).any(|i| i.eq_ignore_ascii_case("auto")))?;
    let mut all = d.value.iter().filter_map(|c| match c {
        CV::Token(Token::Number(n)) => Some(n.clamp(1.0, 1000.0) as u16),
        c if c.ident().is_some_and(|i| i.eq_ignore_ascii_case("bold")) => Some(700),
        _ => None,
    });
    let a = all.next().unwrap_or(400);
    let b = all.next().unwrap_or(a);
    Some((a.min(b), a.max(b)))
}

fn be16(d: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(d.get(at..at + 2)?.try_into().ok()?))
}

fn be32(d: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(d.get(at..at + 4)?.try_into().ok()?))
}

/// WOFF 1.0 → sfnt: each table is stored zlib-compressed (or raw if that wasn't smaller).
fn woff1_to_sfnt(d: &[u8]) -> Option<Vec<u8>> {
    let flavor = be32(d, 4)?;
    let num = be16(d, 12)? as usize;
    if num == 0 || num > 512 {
        return None;
    }
    let mut tables: Vec<([u8; 4], u32, Vec<u8>)> = Vec::with_capacity(num);
    let mut total = 0;
    for i in 0..num {
        let e = 44 + i * 20;
        let tag: [u8; 4] = d.get(e..e + 4)?.try_into().ok()?;
        let (off, comp, orig, sum) = (be32(d, e + 4)? as usize, be32(d, e + 8)? as usize, be32(d, e + 12)? as usize, be32(d, e + 16)?);
        total += orig;
        if total > 4 * MAX_FONT_BYTES || comp > orig {
            return None;
        }
        let raw = d.get(off..off.checked_add(comp)?)?;
        let data = if comp < orig {
            let mut out = Vec::with_capacity(orig);
            flate2::read::ZlibDecoder::new(raw).take(orig as u64).read_to_end(&mut out).ok()?;
            (out.len() == orig).then_some(out)?
        } else {
            raw.to_vec()
        };
        tables.push((tag, sum, data));
    }
    Some(sfnt(flavor, &tables))
}

/// A TrueType or OpenType file of tables with their sums: header, records, then the tables,
/// each at a multiple of four.
pub(crate) fn sfnt(flavor: u32, tables: &[([u8; 4], u32, Vec<u8>)]) -> Vec<u8> {
    let num = tables.len().max(1);
    let mut out = Vec::new();
    let entry = (num as f32).log2().floor() as u16;
    let search = 16u16 << entry;
    out.extend(flavor.to_be_bytes());
    out.extend((num as u16).to_be_bytes());
    out.extend(search.to_be_bytes());
    out.extend(entry.to_be_bytes());
    out.extend((num as u16 * 16 - search).to_be_bytes());
    let mut offset = 12 + 16 * num;
    for (tag, sum, data) in tables {
        out.extend(tag);
        out.extend(sum.to_be_bytes());
        out.extend((offset as u32).to_be_bytes());
        out.extend((data.len() as u32).to_be_bytes());
        offset += data.len().div_ceil(4) * 4;
    }
    for (_, _, data) in tables {
        out.extend(data);
        out.resize(out.len().div_ceil(4) * 4, 0);
    }
    out
}

/// Whether it looks like a TrueType or OpenType file of a size that is taken.
pub(crate) fn is_plain(data: &[u8]) -> bool {
    data.len() <= 4 * MAX_FONT_BYTES && matches!(data.get(..4), Some([0, 1, 0, 0] | b"OTTO" | b"true"))
}

/// Decodes WOFF2, WOFF or passes TrueType/OpenType through. `None` for anything else.
/// (In the page's process: [`crate::picture`].)
pub fn decode(data: &[u8]) -> Option<Vec<u8>> {
    if data.len() > MAX_FONT_BYTES {
        return None;
    }
    match data.get(..4)? {
        b"wOF2" => crate::woff2::decode(data, 4 * MAX_FONT_BYTES),
        b"wOFF" => woff1_to_sfnt(data),
        [0, 1, 0, 0] | b"OTTO" | b"true" => Some(data.to_vec()),
        _ => None,
    }
}

/// Fetches and decodes `faces` into `page.fonts`, calling `notify` after each one.
pub async fn load_faces(net: &NetClient, page: &Page, faces: Vec<FontFace>, notify: &(dyn Fn() + Send + Sync)) {
    let mut set = tokio::task::JoinSet::new();
    for face in faces {
        let url = page.base.join(&face.url);
        let (net, asker, images) = (net.clone(), page.asker.clone(), page.images.clone());
        set.spawn(async move {
            let url = url.ok()?;
            let resp = crate::page::fetch_style_resource(&net, &url, oxide_net::Destination::Font, &asker).await.ok()?;
            if !resp.status.is_success() {
                return None;
            }
            let body = resp.body;
            if body.len() > MAX_FONT_BYTES {
                return None;
            }
            let data = if is_plain(&body) { body.to_vec() } else { images.font(body.to_vec()).await? };
            tracing::debug!(family = %face.family, weight = ?face.weight, url = %url.as_str().get(..200).unwrap_or(url.as_str()), bytes = data.len(), "web font loaded");
            Some(WebFont { face, data: Arc::new(data) })
        });
    }
    while let Some(r) = set.join_next().await {
        page.fonts.came(r.ok().flatten());
        notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn font_faces_pick_a_usable_source() {
        let s = oxide_css::parse_stylesheet(
            "@font-face { font-family: 'Brand Sans'; src: url(a.eot?#iefix) format('embedded-opentype'), url(a.woff2) format('woff2'), url(a.woff) format('woff') }
             @media screen { @font-face { font-family: Mono  Two; src: local(Mono), url(m.ttf) } }
             @font-face { font-family: Nope; src: url(x.svg) format('svg') }
             @font-face { font-family: Inline; src: url(x.eot), url(data:font/woff2;base64,AAAA) }
             p { font-family: 'Brand Sans' }",
        );
        let faces = font_faces(&[s], &MediaContext::default());
        assert_eq!(
            faces.iter().map(|f| format!("{} {}", f.family, f.url)).collect::<Vec<_>>(),
            ["Brand Sans a.woff2", "Mono Two m.ttf", "Inline data:font/woff2;base64,AAAA"]
        );
    }

    #[test]
    fn font_faces_say_what_they_are_for() {
        let s = oxide_css::parse_stylesheet(
            "@font-face { font-family: A; src: url(a); font-weight: 100 900; font-style: oblique 10deg; unicode-range: U+0-7F, u+4??, U+1F600 }
             @font-face { font-family: B; src: url(b); font-weight: bold }",
        );
        let f = font_faces(&[s], &MediaContext::default());
        assert_eq!((f[0].weight, f[0].italic), (Some((100, 900)), true));
        assert_eq!(f[0].ranges, [(0, 0x7f), (0x400, 0x4ff), (0x1f600, 0x1f600)]);
        let unsaid = oxide_css::parse_stylesheet("@font-face { font-family: C; src: url(c) }");
        assert_eq!(font_faces(&[unsaid], &MediaContext::default())[0].weight, None, "all that are in the file");
        assert_eq!((f[1].weight, f[1].italic, f[1].ranges.len()), (Some((700, 700)), false, 0));
    }

    #[test]
    fn only_fonts_that_text_needs_are_wanted() {
        let sheet = oxide_css::parse_stylesheet(
            "@font-face { font-family: T; src: url(latin); unicode-range: U+0-FF }
             @font-face { font-family: T; src: url(greek); unicode-range: U+370-3FF }
             @font-face { font-family: T; src: url(bold); font-weight: 700; unicode-range: U+0-FF }
             @font-face { font-family: Signs; src: url(signs) }
             @font-face { font-family: Unused; src: url(unused) }
             i::before { content: '\\e900'; font-family: Signs; font-style: normal }
             body { font-family: T }",
        );
        let doc = oxide_html::parse("<body>Hello<i></i>");
        let styles = oxide_css::compute_styles(&doc, &[&sheet], &oxide_css::StyleContext::default());
        let sheets = Arc::new(vec![sheet]);
        let wanted = FontStore::default();
        let screen = MediaContext::default();
        let urls = |w: Vec<FontFace>| w.into_iter().map(|f| f.url).collect::<Vec<_>>();
        assert_eq!(urls(wanted.want_of((&doc, &styles, &sheets), &screen)), ["latin", "signs"]);
        assert!(wanted.want_of((&doc, &styles, &sheets), &screen).is_empty(), "each once");
        // No weight is as light as asked for: the usual one is nearest.
        assert_eq!(weight_distance((400, 400), 300).min(weight_distance((700, 700), 300)), weight_distance((400, 400), 300));
        assert!(weight_distance((500, 500), 400) < weight_distance((300, 300), 400));
        assert!(weight_distance((300, 300), 400) < weight_distance((600, 600), 400));
        assert_eq!(weight_distance((100, 900), 640), 0);
    }

    #[test]
    fn of_two_fonts_the_stronger_rule_counts() {
        let doc = oxide_html::parse("<body>Hello");
        let store = FontStore::default();
        let now = |css: &str| {
            let sheet = oxide_css::parse_stylesheet(css);
            let styles = oxide_css::compute_styles(&doc, &[&sheet], &oxide_css::StyleContext::default());
            let faces = store.want_of((&doc, &styles, &Arc::new(vec![sheet])), &MediaContext::default());
            let coming = store.are_coming();
            for face in faces.into_iter().rev() {
                store.came(Some(WebFont { face, data: Default::default() }));
            }
            (coming, store.all().iter().map(|f| f.face.url.clone()).collect::<Vec<_>>().join(" "))
        };
        const TWO: &str = "@layer a { @font-face { font-family: T; src: url(1) } } @layer b { @font-face { font-family: T; src: url(2) } }";
        let body = "body { font-family: T }";
        assert_eq!(now(&format!("{TWO} {body}")), (true, "1 2".into()), "not in the order they came in");
        assert_eq!(now(&format!("@layer b; {TWO} {body}")), (false, "2 1".into()), "b is the weaker layer now");
        assert_eq!(now(&format!("{TWO} @font-face {{ font-family: T; src: url(1) }} {body}")), (false, "2 1".into()));
        assert_eq!(now(&format!("@layer a {{ @font-face {{ font-family: T; src: url(1) }} }} {body}")), (false, "1".into()));
        assert_eq!(now(&format!("@media print {{ @font-face {{ font-family: T; src: url(3) }} }} {body}")), (false, String::new()));
        // One that can't be had isn't waited for.
        let sheet = oxide_css::parse_stylesheet("@font-face { font-family: T; src: url(4) } body { font-family: T }");
        let styles = oxide_css::compute_styles(&doc, &[&sheet], &oxide_css::StyleContext::default());
        assert_eq!(store.want_of((&doc, &styles, &Arc::new(vec![sheet])), &MediaContext::default()).len(), 1);
        let version = store.version();
        store.came(None);
        assert!(!store.are_coming() && store.version() > version);
    }

    /// A minimal sfnt with two tables, wrapped as WOFF (one table compressed).
    #[test]
    fn woff1_unwraps_to_sfnt() {
        let head = vec![7u8; 54];
        let name = b"oxide-test-name-table".to_vec();
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        std::io::Write::write_all(&mut z, &head).unwrap();
        let head_z = z.finish().unwrap();
        let mut woff = Vec::new();
        woff.extend(b"wOFF");
        woff.extend(0x0001_0000u32.to_be_bytes());
        woff.extend(0u32.to_be_bytes()); // length (unchecked)
        woff.extend(2u16.to_be_bytes());
        woff.resize(44, 0);
        let off0 = 44 + 2 * 20;
        let off1 = off0 + head_z.len();
        for (tag, off, comp, orig) in [(b"head", off0, head_z.len(), head.len()), (b"name", off1, name.len(), name.len())] {
            woff.extend(tag);
            woff.extend((off as u32).to_be_bytes());
            woff.extend((comp as u32).to_be_bytes());
            woff.extend((orig as u32).to_be_bytes());
            woff.extend(0u32.to_be_bytes());
        }
        woff.extend(&head_z);
        woff.extend(&name);
        let sfnt = decode(&woff).expect("decodes");
        assert_eq!(&sfnt[..4], &[0, 1, 0, 0]);
        assert_eq!(be16(&sfnt, 4), Some(2));
        let first = be32(&sfnt, 12 + 8).unwrap() as usize;
        assert_eq!(&sfnt[first..first + 54], &head[..], "the compressed table is inflated");
        // Garbage and truncated input are refused, not trusted.
        assert!(decode(b"wOFFgarbage").is_none());
        assert!(decode(&woff[..60]).is_none());
        assert!(decode(b"GIF89a").is_none());
    }
}
