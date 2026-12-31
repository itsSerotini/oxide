//! What a page's `<link>`s say it will need: hosts to connect to (`preconnect`,
//! `dns-prefetch`) and files to get early (`preload`, `modulepreload`).
//!
//! They get nothing a request of the page wouldn't: the same address rules, ad blocker, cookies
//! and partitions count. So a site learns no more from them than from an `<img>`.

use oxide_html::Document;
use oxide_net::{Asker, Destination, NetClient, Request};
use url::Url;

/// More than this isn't done for one page.
const CONNECTIONS: usize = 8;
const FILES: usize = 24;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Hint {
    Name(Url),
    Connect(Url),
    Get(Url, Destination),
    /// A module script, which is asked for in CORS mode.
    Module(Url),
}

/// What a `<link>`, or one of a `Link` header, says of an address.
#[derive(Default)]
struct Said {
    rel: String,
    what: String,
    cors: bool,
    media: Option<String>,
    /// It has attributes that make the request another one than can be made now.
    choosy: bool,
}

/// The hints of a page, as they are found: those of its header first, then those of the
/// document, to the same limits together.
#[derive(Debug, Default)]
pub(crate) struct Hints {
    all: Vec<Hint>,
    connections: usize,
    files: usize,
}

impl Hints {
    /// Takes in what was said of `href`, and returns the hint if it is a new one to follow.
    fn take(&mut self, said: &Said, href: &str, base: &Url, media: &oxide_css::media::MediaContext) -> Option<Hint> {
        let url = base.join(href).ok().filter(|u| matches!(u.scheme(), "http" | "https") && u.has_host())?;
        if !oxide_css::sheets::applies(said.media.as_deref(), media) {
            return None;
        }
        let is = |word: &str| said.rel.split_ascii_whitespace().any(|r| r.eq_ignore_ascii_case(word));
        let hint = if is("preload") {
            // (Only what is then asked for in the same way: anything else would come twice.)
            match said.what.trim().to_ascii_lowercase().as_str() {
                "script" => Hint::Get(url, Destination::Script),
                "style" => Hint::Get(url, Destination::Style),
                "font" => Hint::Get(url, Destination::Font),
                // One of several is chosen once the page is laid out.
                "image" if !said.cors && !said.choosy => Hint::Get(url, Destination::Image),
                _ => return None,
            }
        } else if is("modulepreload") {
            Hint::Module(url)
        } else if is("preconnect") {
            Hint::Connect(url)
        } else if is("dns-prefetch") {
            Hint::Name(url)
        } else {
            return None;
        };
        let (count, most) = match hint {
            Hint::Name(_) | Hint::Connect(_) => (&mut self.connections, CONNECTIONS),
            Hint::Get(..) | Hint::Module(_) => (&mut self.files, FILES),
        };
        (*count < most && !self.all.contains(&hint)).then(|| {
            *count += 1;
            self.all.push(hint.clone());
            hint
        })
    }

    /// The new hints of a document whose base URL is `base`, in its order.
    pub(crate) fn of_document(&mut self, doc: &Document, base: &Url, media: &oxide_css::media::MediaContext) -> Vec<Hint> {
        let mut out = Vec::new();
        for n in doc.descendants(Document::ROOT) {
            let Some(e) = doc.element(n).filter(|e| &*e.name == "link") else { continue };
            let (Some(rel), Some(href)) = (e.attr("rel"), e.attr("href").map(str::trim).filter(|h| !h.is_empty())) else { continue };
            let said = Said {
                rel: rel.to_string(),
                what: e.attr("as").unwrap_or_default().to_string(),
                cors: e.attr("crossorigin").is_some(),
                media: e.attr("media").map(str::to_string),
                choosy: e.attr("imagesrcset").is_some() || e.attr("referrerpolicy").is_some(),
            };
            out.extend(self.take(&said, href, base, media));
        }
        out
    }

    /// The hints of one `Link` header of the answer from `base`.
    pub(crate) fn of_header(&mut self, header: &str, base: &Url, media: &oxide_css::media::MediaContext) -> Vec<Hint> {
        links(header).filter_map(|(href, said)| self.take(&said, href, base, media)).collect()
    }
}

/// The links of a `Link` header: `<address>; name=value; …`, with commas between them.
fn links(header: &str) -> impl Iterator<Item = (&str, Said)> {
    // (A server says few; more than this aren't read.)
    const LONGEST: usize = 16 << 10;
    let mut rest = if header.len() <= LONGEST { header } else { "" };
    std::iter::from_fn(move || {
        let start = rest.find('<')?;
        let (href, mut after) = rest[start + 1..].split_once('>')?;
        let mut said = Said::default();
        loop {
            after = after.trim_start();
            let Some(params) = after.strip_prefix(';') else { break };
            let params = params.trim_start();
            let end = params.find(['=', ';', ',']).unwrap_or(params.len());
            let (name, mut tail) = (params[..end].trim().to_ascii_lowercase(), &params[end..]);
            let mut value = "";
            if let Some(v) = tail.strip_prefix('=') {
                let v = v.trim_start();
                (value, tail) = match v.strip_prefix('"') {
                    Some(quoted) => quoted.split_once('"').unwrap_or((quoted, "")),
                    None => v.split_at(v.find([';', ',']).unwrap_or(v.len())),
                };
            }
            match name.as_str() {
                "rel" => said.rel = value.trim().to_string(),
                "as" => said.what = value.trim().to_string(),
                "crossorigin" => said.cors = true,
                "media" => said.media = Some(value.to_string()),
                "imagesrcset" | "referrerpolicy" => said.choosy = true,
                _ => {}
            }
            after = tail;
        }
        // To the next one, past the comma.
        rest = after.find(',').map_or("", |at| &after[at + 1..]);
        Some((href.trim(), said))
    })
}

/// Does what they say, beside the rest of the page's load.
pub(crate) fn follow(net: &NetClient, hints: Vec<Hint>, page: &Url, asker: &Asker) {
    for hint in hints {
        let (net, page, asker) = (net.clone(), page.clone(), asker.clone());
        tokio::spawn(async move {
            match hint {
                Hint::Name(u) => net.prepare(&u, &asker, false).await,
                Hint::Connect(u) => net.prepare(&u, &asker, true).await,
                Hint::Get(u, what) => net.preload(Request::subresource(u, what, &asker)).await,
                Hint::Module(u) => net.preload(crate::script::module_request(u, &page, &asker)).await,
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_say_what_is_needed() {
        let doc = oxide_html::parse(
            "<link rel=preconnect href=https://a.example/x crossorigin><link rel='DNS-Prefetch' href=//b.example>
             <link rel=preload as=script href=s.js><link rel=preload as=script href=s.js><link rel=preload as=font crossorigin href=f.woff2>
             <link rel=preload as=style media=print href=p.css><link rel=preload as=image imagesrcset='a 1x, b 2x' href=a>
             <link rel=preload as=image referrerpolicy=no-referrer href=i>
             <link rel=preload as=fetch href=d.json><link rel=preload as=script href='data:text/javascript,1'><link rel=preconnect href='file:///c:/x'>
             <link rel=modulepreload href=m.js><link rel=preconnect><link rel=stylesheet href=s.css>",
        );
        let base = Url::parse("https://site.example/dir/").unwrap();
        let u = |s: &str| base.join(s).unwrap();
        let expected = [
            Hint::Connect(u("https://a.example/x")),
            Hint::Name(u("https://b.example/")),
            Hint::Get(u("s.js"), Destination::Script),
            Hint::Get(u("f.woff2"), Destination::Font),
            Hint::Module(u("m.js")),
        ];
        assert_eq!(Hints::default().of_document(&doc, &base, &Default::default()), expected);
        let many: String =
            (0..100).map(|i| format!("<link rel=preconnect href=https://h{i}.example><link rel=preload as=style href={i}>")).collect();
        assert_eq!(Hints::default().of_document(&oxide_html::parse(&many), &base, &Default::default()).len(), CONNECTIONS + FILES);
    }

    #[test]
    fn a_link_header_says_the_same() {
        let base = Url::parse("https://a.example/p/").unwrap();
        let header = "<s.css>; rel=preload; as=style, <https://b.example>; rel=\"preconnect\"; title=\"x, <y>\",\
            <a,b.js>; rel=preload; as=script; crossorigin, <n.png>; rel=preload; as=image; imagesrcset=\"a 1x\",\
            <javascript:1>; rel=preload; as=script, <>; rel=next, <broken; rel=preload";
        let mut hints = Hints::default();
        let found = hints.of_header(header, &base, &Default::default());
        let url = |u: &str| base.join(u).unwrap();
        let expected = [
            Hint::Get(url("s.css"), Destination::Style),
            Hint::Connect(url("https://b.example")),
            Hint::Get(url("a,b.js"), Destination::Script),
        ];
        assert_eq!(found, expected);
        // The document's are the new ones, to the same limits.
        let doc = oxide_html::parse("<link rel=preload as=style href=s.css><link rel=preload as=style href=t.css>");
        assert_eq!(hints.of_document(&doc, &base, &Default::default()), [Hint::Get(url("t.css"), Destination::Style)]);
        for odd in ["", "<", ">", ";;;,,,", "<a>;", "<a>; rel=", "<a>; =; rel=\"", "é<é>é; é=é"] {
            let _ = Hints::default().of_header(odd, &base, &Default::default());
        }
    }
}
