//! Whose a document is: what the same-origin policy compares.
//!
//! The browser works this out from what it loaded, never from what a renderer says, and
//! every check on a renderer's requests (cookies, storage, CORS, messages, sharing a
//! process) goes through a [`Principal`] rather than a page's URL. The two differ for
//! `about:blank` and `srcdoc` documents, which belong to whoever made them, and for
//! sandboxed ones, which belong to nobody.

use std::sync::atomic::{AtomicU64, Ordering};

use url::Url;

/// A document's origin.
#[derive(Debug, Clone)]
pub struct Principal {
    /// The URL that names the origin; `data:,` for an opaque one.
    url: Url,
    /// Tells opaque origins apart (0: not opaque).
    opaque: u64,
}

impl Principal {
    /// The origin of a document at `url` (a new opaque one for `data:` and the like).
    pub fn of(url: &Url) -> Self {
        if url.origin().is_tuple() { Self { url: url.clone(), opaque: 0 } } else { Self::opaque() }
    }

    /// An origin that is no other's.
    pub fn opaque() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self { url: Url::parse("data:,").expect("a valid URL"), opaque: NEXT.fetch_add(1, Ordering::Relaxed) }
    }

    /// Whether two documents may use each other.
    pub fn same(&self, other: &Self) -> bool {
        self.opaque == other.opaque && (self.opaque != 0 || self.url.origin() == other.url.origin())
    }

    /// Whether `url` is of this origin (nothing is of an opaque one).
    pub fn has(&self, url: &Url) -> bool {
        self.opaque == 0 && self.url.origin() == url.origin()
    }

    /// The URL that names the origin, unless it's opaque.
    pub fn named_by(&self) -> Option<&Url> {
        (self.opaque == 0).then_some(&self.url)
    }

    /// The site it is of (empty: none).
    pub fn site(&self) -> String {
        self.named_by().map(oxide_net::cookies::site_of).unwrap_or_default()
    }

    /// A URL of the origin, for requests: an opaque one is no server's.
    pub fn url(&self) -> &Url {
        &self.url
    }
}

/// As `Origin` headers and `MessageEvent.origin` have it (`null`: opaque).
impl std::fmt::Display for Principal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.url.origin().ascii_serialization())
    }
}

/// What an `<iframe sandbox>` takes away from the documents in it (and from those they
/// frame in turn). Other restrictions of the attribute aren't enforced.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Sandbox {
    /// No `allow-same-origin`: every document gets an opaque origin.
    pub opaque: bool,
    /// No `allow-scripts`.
    pub no_scripts: bool,
    /// No `allow-downloads`.
    pub no_downloads: bool,
    /// There is one: it leads no frame but itself and those inside it.
    pub on: bool,
    /// No `allow-popups`.
    pub no_popups: bool,
    /// No `allow-top-navigation` (with or without `-by-user-activation`: it always takes that).
    pub no_top: bool,
}

impl Sandbox {
    /// From the attribute's value.
    pub fn parse(value: Option<&str>) -> Self {
        let Some(v) = value else { return Self::default() };
        let allows = |k: &str| v.split_ascii_whitespace().any(|t| t.eq_ignore_ascii_case(k));
        Self {
            on: true,
            opaque: !allows("allow-same-origin"),
            no_scripts: !allows("allow-scripts"),
            no_downloads: !allows("allow-downloads"),
            no_popups: !allows("allow-popups"),
            no_top: !allows("allow-top-navigation") && !allows("allow-top-navigation-by-user-activation"),
        }
    }

    pub fn within(self, outer: Self) -> Self {
        Self {
            opaque: self.opaque || outer.opaque,
            no_scripts: self.no_scripts || outer.no_scripts,
            no_downloads: self.no_downloads || outer.no_downloads,
            on: self.on || outer.on,
            no_popups: self.no_popups || outer.no_popups,
            no_top: self.no_top || outer.no_top,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origins() {
        let of = |u: &str| Principal::of(&Url::parse(u).unwrap());
        let a = of("https://a.test/x");
        assert!(a.same(&of("https://a.test/y?z")) && a.has(&Url::parse("https://a.test:443/").unwrap()));
        for other in ["http://a.test/", "https://a.test:8443/", "https://b.a.test/", "data:,x"] {
            assert!(!a.same(&of(other)), "{other}");
        }
        let o = of("data:text/html,x");
        assert!(o.same(&o.clone()), "a frame that inherits an opaque origin has the same one");
        assert!(!o.same(&of("data:text/html,x")) && !o.has(&Url::parse("data:text/html,x").unwrap()) && o.named_by().is_none());
        assert_eq!((a.to_string(), o.to_string()), ("https://a.test".into(), "null".into()));
    }

    #[test]
    fn sandboxes() {
        assert_eq!(Sandbox::parse(None), Sandbox::default());
        assert_eq!(
            Sandbox::parse(Some("")),
            Sandbox { on: true, opaque: true, no_scripts: true, no_downloads: true, no_popups: true, no_top: true }
        );
        assert_eq!(
            Sandbox::parse(Some("Allow-Scripts allow-same-origin allow-downloads allow-popups allow-top-navigation")),
            Sandbox { on: true, ..Sandbox::default() }
        );
        let inner = Sandbox::parse(None).within(Sandbox::parse(Some("allow-scripts")));
        assert_eq!(
            inner,
            Sandbox { on: true, opaque: true, no_scripts: false, no_downloads: true, no_popups: true, no_top: true },
            "frames inside are as sandboxed"
        );
    }
}
