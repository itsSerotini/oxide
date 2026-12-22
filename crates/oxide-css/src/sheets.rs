//! A document's stylesheets: which it has, in cascade order, and their parsed rules.
//!
//! [`SheetStore`] keeps every sheet a page has loaded, so a new snapshot of the document
//! only parses the CSS that is new. The browser styles pages from it; the renderer keeps
//! its own to answer `getComputedStyle`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use oxide_html::{Document, NodeId};
use url::Url;

use crate::media::{MediaContext, MediaList};
use crate::parser::{ComponentValue, Rule, Stylesheet, parse_stylesheet, parse_values};
use crate::tokenizer::Token;

/// Style elements and links one document may have (more are ignored).
const MAX_SHEETS: usize = 2048;

/// One file of a loaded stylesheet: the sheet itself, or something it `@import`s.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SheetPart {
    /// The URL its relative URLs resolve against (after redirects).
    pub base: String,
    pub text: String,
    /// The `@import` conditions that led to it.
    pub media: Vec<String>,
}

/// A loaded stylesheet URL.
#[derive(Debug, Clone, Default)]
struct Loaded {
    parts: Arc<Vec<SheetPart>>,
    sheets: Vec<Stylesheet>,
}

/// Where a stylesheet comes from, with the media conditions it applies under (kept, so a
/// resize can re-evaluate them).
enum Source {
    Inline(String),
    Link(Url),
}

type InlineKey = (String, String);

#[derive(Debug, Default)]
pub struct SheetStore {
    /// By absolute URL; `None`: it failed to load.
    links: Mutex<HashMap<String, Option<Loaded>>>,
    /// Inline sheets of the latest document, by base URL and text.
    inline: Mutex<HashMap<InlineKey, Stylesheet>>,
}

/// A document's sheets, as far as they have loaded.
#[derive(Debug, Default)]
pub struct Assembled {
    /// In cascade order.
    pub sheets: Vec<Stylesheet>,
    /// URLs the document needs that the store hasn't settled.
    pub missing: Vec<Url>,
}

/// The URL relative URLs in the document resolve against.
pub fn base_url(doc: &Document, url: &Url) -> Url {
    doc.find_element("base")
        .and_then(|b| doc.element(b)?.attr("href").map(str::to_string))
        .and_then(|h| url.join(&h).ok())
        .unwrap_or_else(|| url.clone())
}

/// Whether a media list could match on a screen of some size: sheets that can't
/// (`media=print`) aren't needed to show the page; the rest are kept with their condition.
pub fn could_match(list: &MediaList, ctx: &MediaContext) -> bool {
    let sizes = [(ctx.width, ctx.height), (320.0, 568.0), (3840.0, 2160.0)];
    sizes.iter().any(|&(width, height)| list.matches(&MediaContext { width, height, ..*ctx }))
}

/// An element's `media` attribute as conditions (`None`: it can never match).
fn media_conditions(media: Option<&str>, ctx: &MediaContext) -> Option<Vec<MediaList>> {
    match media.map(|m| MediaList::parse(&parse_values(m))) {
        None => Some(Vec::new()),
        Some(list) if could_match(&list, ctx) => Some(vec![list]),
        Some(_) => None,
    }
}

/// The stylesheet URL of a `<link rel=stylesheet>` (`None` for other elements, alternate
/// sheets and disabled ones).
pub fn link_sheet_url(doc: &Document, link: NodeId, base: &Url) -> Option<Url> {
    let e = doc.element(link).filter(|e| &*e.name == "link")?;
    let rel = e.attr("rel")?.to_ascii_lowercase();
    let has = |k: &str| rel.split_ascii_whitespace().any(|r| r == k);
    if !has("stylesheet") || has("alternate") || e.attr("disabled").is_some() {
        return None;
    }
    base.join(e.attr("href").filter(|h| !h.trim().is_empty())?.trim()).ok()
}

/// The text rules of `doc` come from, in document order.
fn sources(doc: &Document, base: &Url, media: &MediaContext) -> Vec<(Source, Vec<MediaList>)> {
    let mut out = Vec::new();
    for n in doc.descendants(Document::ROOT) {
        let Some(e) = doc.element(n) else { continue };
        let source = match &*e.name {
            "style" => Source::Inline(doc.style_text(n).into_owned()),
            "link" => match link_sheet_url(doc, n, base) {
                Some(_) if doc.changed_sheet(n).is_some() => Source::Inline(doc.changed_sheet(n).unwrap_or_default().to_string()),
                Some(u) => Source::Link(u),
                None => continue,
            },
            _ => continue,
        };
        if let Some(cond) = media_conditions(e.attr("media"), media) {
            out.push((source, cond));
        }
        if out.len() >= MAX_SHEETS {
            break;
        }
    }
    out.extend(doc.adopted_sheets(Document::ROOT).take(MAX_SHEETS).map(|css| (Source::Inline(css.to_string()), Vec::new())));
    out
}

fn with_conditions(sheet: &Stylesheet, extra: &[MediaList]) -> Stylesheet {
    let mut s = sheet.clone();
    s.conditions.extend_from_slice(extra);
    s
}

impl SheetStore {
    /// Whether `url` has loaded (`Some(true)`), failed, or isn't settled (`None`).
    pub fn outcome(&self, url: &str) -> Option<bool> {
        self.links.lock().unwrap_or_else(|e| e.into_inner()).get(url).map(Option::is_some)
    }

    /// The files of a loaded sheet: what it `@import`s, then itself.
    pub fn parts(&self, url: &str) -> Option<Arc<Vec<SheetPart>>> {
        self.links.lock().unwrap_or_else(|e| e.into_inner()).get(url)?.as_ref().map(|l| l.parts.clone())
    }

    /// Settles `url`: its files in cascade order, or `None` if it failed.
    pub fn insert(&self, url: &str, parts: Option<Vec<SheetPart>>) {
        let loaded = parts.map(|parts| {
            let sheets = parts
                .iter()
                .map(|p| {
                    let mut s = parse_stylesheet(&p.text);
                    if let Ok(base) = Url::parse(&p.base) {
                        absolutize(&mut s, &base);
                    }
                    s.conditions = p.media.iter().map(|m| MediaList::parse(&parse_values(m))).collect();
                    s
                })
                .collect();
            Loaded { parts: Arc::new(parts), sheets }
        });
        self.links.lock().unwrap_or_else(|e| e.into_inner()).insert(url.to_string(), loaded);
    }

    /// The sheets of `doc` (loaded from `url`), parsing inline ones that are new.
    pub fn assemble(&self, doc: &Document, url: &Url, media: &MediaContext) -> Assembled {
        let base = base_url(doc, url);
        let links = self.links.lock().unwrap_or_else(|e| e.into_inner());
        let mut inline = self.inline.lock().unwrap_or_else(|e| e.into_inner());
        let mut kept: HashMap<InlineKey, Stylesheet> = HashMap::new();
        let mut out = Assembled::default();
        let link = |u: Url, cond: &[MediaList], out: &mut Assembled| match links.get(u.as_str()) {
            Some(Some(l)) => out.sheets.extend(l.sheets.iter().map(|s| with_conditions(s, cond))),
            Some(None) => {}
            None if out.missing.contains(&u) => {}
            None => out.missing.push(u),
        };
        for (source, cond) in sources(doc, &base, media) {
            match source {
                Source::Link(u) => link(u, &cond, &mut out),
                Source::Inline(css) => {
                    let key = (base.to_string(), css);
                    let sheet = match kept.get(&key).cloned().or_else(|| inline.remove(&key)) {
                        Some(s) => s,
                        None => {
                            let mut s = parse_stylesheet(&key.1);
                            absolutize(&mut s, &base);
                            s
                        }
                    };
                    for (u, m) in sheet.imports().filter(|(_, m)| could_match(m, media)) {
                        if let Ok(u) = base.join(u) {
                            let mut cond = cond.clone();
                            cond.push(m.clone());
                            link(u, &cond, &mut out);
                        }
                    }
                    out.sheets.push(with_conditions(&sheet, &cond));
                    kept.insert(key, sheet);
                }
            }
        }
        *inline = kept;
        out
    }
}

/// Whether two sheet lists are the same rules under the same conditions.
pub fn same_sheets(a: &[Stylesheet], b: &[Stylesheet]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| Arc::ptr_eq(&a.rules, &b.rules) && a.conditions == b.conditions)
}

/// Resolves every `url()` in a stylesheet against the sheet's own URL (CSS Values §4.5),
/// so later lookups don't need to know which sheet a value came from.
pub fn absolutize(sheet: &mut Stylesheet, base: &Url) {
    fn values(v: &mut [ComponentValue], base: &Url) {
        for c in v {
            match c {
                ComponentValue::Token(Token::Url(u)) => {
                    if let Ok(a) = base.join(u) {
                        *u = a.to_string();
                    }
                }
                ComponentValue::Function { name, args } if name == "url" => {
                    for a in args.iter_mut() {
                        if let ComponentValue::Token(Token::String(u)) = a
                            && let Ok(abs) = base.join(u)
                        {
                            *u = abs.to_string();
                        }
                    }
                }
                ComponentValue::Function { args, .. } => values(args, base),
                ComponentValue::Block { contents, .. } => values(contents, base),
                _ => {}
            }
        }
    }
    fn rules(rs: &mut [Rule], base: &Url) {
        for r in rs {
            match r {
                Rule::Style(s) => {
                    for d in &mut s.declarations {
                        values(&mut d.value, base);
                    }
                }
                Rule::Media { rules: inner, .. } => rules(inner, base),
                Rule::FontFace(decls) => {
                    for d in decls {
                        values(&mut d.value, base);
                    }
                }
                Rule::Import { .. } | Rule::Keyframes(_) => {}
            }
        }
    }
    rules(Arc::<Vec<Rule>>::make_mut(&mut sheet.rules), base);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(base: &str, text: &str, media: &[&str]) -> SheetPart {
        SheetPart { base: base.into(), text: text.into(), media: media.iter().map(|m| m.to_string()).collect() }
    }

    #[test]
    fn assembles_in_order_and_reports_what_is_missing() {
        let url = Url::parse("https://a.test/x/").unwrap();
        let ctx = MediaContext::default();
        let mut doc = oxide_html::parse(
            "<style>a{}</style><link rel=stylesheet href=s.css media='(min-width: 1px)'><link rel=stylesheet href=p.css media=print>
             <style>@import 'i.css'; b{}</style><link rel='alternate stylesheet' href=alt.css><link rel=stylesheet href=s.css>",
        );
        let store = SheetStore::default();
        let a = store.assemble(&doc, &url, &ctx);
        assert_eq!(a.missing.iter().map(Url::as_str).collect::<Vec<_>>(), ["https://a.test/x/s.css", "https://a.test/x/i.css"]);
        assert_eq!(a.sheets.len(), 2);
        store.insert(
            "https://a.test/x/s.css",
            Some(vec![part("https://b.test/", "i{}", &["screen and (max-width: 9px)"]), part("https://b.test/", "s{}", &[])]),
        );
        store.insert("https://a.test/x/i.css", None);
        let b = store.assemble(&doc, &url, &ctx);
        assert!(b.missing.is_empty());
        assert_eq!(b.sheets.len(), 6, "s.css twice, with its import");
        assert!(!b.sheets[1].applies(&ctx), "the import's own condition holds");
        assert!(Arc::ptr_eq(&a.sheets[0].rules, &b.sheets[0].rules), "unchanged CSS isn't parsed again");
        // Adopted sheets come last; unchanged lists compare equal.
        assert!(same_sheets(&b.sheets, &store.assemble(&doc, &url, &ctx).sheets));
        doc.set_constructed_sheet(1, "z{} y{}");
        doc.set_adopted_sheets(Document::ROOT, vec![1]);
        let c = store.assemble(&doc, &url, &ctx);
        assert_eq!(c.sheets.last().unwrap().style_rule_count(), 2);
        assert!(!same_sheets(&b.sheets, &c.sheets));
    }
}
