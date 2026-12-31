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

/// The hints of a document whose base URL is `base`, in its order.
pub(crate) fn hints(doc: &Document, base: &Url, media: &oxide_css::media::MediaContext) -> Vec<Hint> {
    let (mut out, mut connections, mut files) = (Vec::new(), 0, 0);
    for n in doc.descendants(Document::ROOT) {
        let Some(e) = doc.element(n).filter(|e| &*e.name == "link") else { continue };
        let (Some(rel), Some(href)) = (e.attr("rel"), e.attr("href").map(str::trim).filter(|h| !h.is_empty())) else { continue };
        let Some(url) = base.join(href).ok().filter(|u| matches!(u.scheme(), "http" | "https") && u.has_host()) else { continue };
        if !oxide_css::sheets::applies(e.attr("media"), media) {
            continue;
        }
        let is = |word: &str| rel.split_ascii_whitespace().any(|r| r.eq_ignore_ascii_case(word));
        let cors = e.attr("crossorigin").is_some();
        let hint = if is("preload") {
            // (Only what is then asked for in the same way: anything else would come twice.)
            match e.attr("as").unwrap_or_default().trim().to_ascii_lowercase().as_str() {
                "script" => Hint::Get(url, Destination::Script),
                "style" => Hint::Get(url, Destination::Style),
                "font" => Hint::Get(url, Destination::Font),
                // One of several is chosen once the page is laid out.
                "image" if !cors && e.attr("imagesrcset").is_none() && e.attr("referrerpolicy").is_none() => {
                    Hint::Get(url, Destination::Image)
                }
                _ => continue,
            }
        } else if is("modulepreload") {
            Hint::Module(url)
        } else if is("preconnect") {
            Hint::Connect(url)
        } else if is("dns-prefetch") {
            Hint::Name(url)
        } else {
            continue;
        };
        let (count, most) = match hint {
            Hint::Name(_) | Hint::Connect(_) => (&mut connections, CONNECTIONS),
            Hint::Get(..) | Hint::Module(_) => (&mut files, FILES),
        };
        if *count < most && !out.contains(&hint) {
            *count += 1;
            out.push(hint);
        }
    }
    out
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
        assert_eq!(hints(&doc, &base, &Default::default()), expected);
        let many: String =
            (0..100).map(|i| format!("<link rel=preconnect href=https://h{i}.example><link rel=preload as=style href={i}>")).collect();
        assert_eq!(hints(&oxide_html::parse(&many), &base, &Default::default()).len(), CONNECTIONS + FILES);
    }
}
