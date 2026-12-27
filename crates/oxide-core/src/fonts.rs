//! Web fonts (`@font-face`): collected from a page's stylesheets, fetched after the page
//! is shown (like images), decoded to plain TrueType/OpenType and kept in the page's
//! [`FontStore`]. The UI registers them with its text systems under their CSS family
//! name; layouts are redone when they arrive.

use std::io::Read;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::page::Page;
use oxide_css::{Declaration, Rule, Stylesheet};
use oxide_net::NetClient;

/// Fonts fetched per page, and the largest one accepted.
pub(crate) const MAX_FONTS: usize = 32;
const MAX_FONT_BYTES: usize = 8 * 1024 * 1024;

/// A decoded web font, ready for a font database.
#[derive(Debug)]
pub struct WebFont {
    /// The CSS family name pages refer to it by.
    pub family: String,
    /// TrueType or OpenType data.
    pub data: Arc<Vec<u8>>,
}

/// A page's web fonts; shared by its script snapshots like the image store.
#[derive(Debug, Default)]
pub struct FontStore {
    fonts: parking_lot::Mutex<Vec<Arc<WebFont>>>,
    version: AtomicU64,
}

impl FontStore {
    pub fn push(&self, font: WebFont) {
        self.fonts.lock().push(Arc::new(font));
        self.version.fetch_add(1, Ordering::Release);
    }

    pub fn all(&self) -> Vec<Arc<WebFont>> {
        self.fonts.lock().clone()
    }

    /// Bumped whenever a font arrives (part of the layout cache key).
    pub fn version(&self) -> u64 {
        self.version.load(Ordering::Acquire)
    }
}

/// One `@font-face` rule: the family and the first source Oxide can use.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FontFace {
    pub family: String,
    pub url: String,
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

/// The `@font-face` rules in `sheets` (inside `@media` too), in order, deduplicated.
pub fn font_faces(sheets: &[Stylesheet]) -> Vec<FontFace> {
    fn walk(rules: &[Rule], out: &mut Vec<FontFace>) {
        for r in rules {
            match r {
                Rule::FontFace(decls) => {
                    let family = declaration(decls, "font-family").and_then(|d| {
                        d.value.iter().find_map(|c| match c {
                            oxide_css::parser::ComponentValue::Token(oxide_css::tokenizer::Token::String(s)) => Some(s.trim().to_string()),
                            c => c.ident().map(str::to_string),
                        })
                    });
                    let url = declaration(decls, "src").and_then(pick_source);
                    if let (Some(family), Some(url)) = (family, url) {
                        let face = FontFace { family, url };
                        if !out.contains(&face) {
                            out.push(face);
                        }
                    }
                }
                Rule::Media { rules, .. } => walk(rules, out),
                _ => {}
            }
        }
    }
    let mut out = Vec::new();
    for s in sheets {
        walk(&s.rules, &mut out);
    }
    out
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
    // sfnt header, table records, then 4-byte aligned tables.
    let mut out = Vec::new();
    let entry = (num as f32).log2().floor() as u16;
    let search = 16u16 << entry;
    out.extend(flavor.to_be_bytes());
    out.extend((num as u16).to_be_bytes());
    out.extend(search.to_be_bytes());
    out.extend(entry.to_be_bytes());
    out.extend((num as u16 * 16 - search).to_be_bytes());
    let mut offset = 12 + 16 * num;
    for (tag, sum, data) in &tables {
        out.extend(tag);
        out.extend(sum.to_be_bytes());
        out.extend((offset as u32).to_be_bytes());
        out.extend((data.len() as u32).to_be_bytes());
        offset += data.len().div_ceil(4) * 4;
    }
    for (_, _, data) in &tables {
        out.extend(data);
        out.resize(out.len().div_ceil(4) * 4, 0);
    }
    Some(out)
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
        b"wOF2" => woff2_patched::convert_woff2_to_ttf(&mut &data[..]).ok().filter(|v| v.len() <= 4 * MAX_FONT_BYTES),
        b"wOFF" => woff1_to_sfnt(data),
        [0, 1, 0, 0] | b"OTTO" | b"true" => Some(data.to_vec()),
        _ => None,
    }
}

/// Fetches and decodes the page's web fonts into `page.fonts`, calling `notify` after
/// each one so the UI can lay the page out again.
pub async fn load_fonts(net: &NetClient, page: Arc<Page>, notify: Arc<dyn Fn() + Send + Sync>) {
    load_faces(net, &page, font_faces(&page.sheets), &*notify).await
}

/// Fetches and decodes `faces` into `page.fonts`, calling `notify` after each one.
pub(crate) async fn load_faces(net: &NetClient, page: &Page, faces: Vec<FontFace>, notify: &(dyn Fn() + Send + Sync)) {
    let mut set = tokio::task::JoinSet::new();
    for face in faces.into_iter().take(MAX_FONTS) {
        let Ok(url) = page.base.join(&face.url) else { continue };
        let (net, asker, images) = (net.clone(), page.asker.clone(), page.images.clone());
        set.spawn(async move {
            let resp = crate::page::fetch_style_resource(&net, &url, oxide_net::Destination::Font, &asker).await.ok()?;
            if !resp.status.is_success() {
                return None;
            }
            let body = resp.body;
            if body.len() > MAX_FONT_BYTES {
                return None;
            }
            let data = if is_plain(&body) { body.to_vec() } else { images.font(body.to_vec()).await? };
            tracing::debug!(family = %face.family, url = %url.as_str().get(..200).unwrap_or(url.as_str()), bytes = data.len(), "web font loaded");
            Some(WebFont { family: face.family, data: Arc::new(data) })
        });
    }
    while let Some(r) = set.join_next().await {
        if let Ok(Some(font)) = r {
            page.fonts.push(font);
            notify();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn font_faces_pick_a_usable_source() {
        let s = oxide_css::parse_stylesheet(
            "@font-face { font-family: 'Brand Sans'; src: url(a.eot?#iefix) format('embedded-opentype'), url(a.woff2) format('woff2'), url(a.woff) format('woff') }
             @media screen { @font-face { font-family: Mono; src: local(Mono), url(m.ttf) } }
             @font-face { font-family: Nope; src: url(x.svg) format('svg') }
             @font-face { font-family: Inline; src: url(x.eot), url(data:font/woff2;base64,AAAA) }
             p { font-family: 'Brand Sans' }",
        );
        let faces = font_faces(&[s]);
        assert_eq!(
            faces.iter().map(|f| format!("{} {}", f.family, f.url)).collect::<Vec<_>>(),
            ["Brand Sans a.woff2", "Mono m.ttf", "Inline data:font/woff2;base64,AAAA"]
        );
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
