//! For whom a password is: scheme, host and port, as the browser knows them.

use std::fmt;

use serde::{Deserialize, Serialize};
use url::Url;

/// The origin of a page or of an entry. Only of pages that have one: `http` and `https`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Origin {
    https: bool,
    host: String,
    port: u16,
}

impl Origin {
    pub fn of(url: &Url) -> Option<Self> {
        let https = match url.scheme() {
            "https" => true,
            "http" => false,
            _ => return None,
        };
        let host = url.host_str().filter(|h| !h.is_empty())?.to_string();
        Some(Self { https, host, port: url.port_or_known_default()? })
    }

    /// Of what a user types or a file has: `example.com` is one with `https`.
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim();
        if s.len() > 8192 {
            return None;
        }
        // (`mailto:a@b` and `android://…` aren't addresses of pages; `host:8080` is one.)
        let url = match s.contains("://") {
            true => Url::parse(s).ok()?,
            false => Url::parse(&format!("https://{s}")).ok()?,
        };
        Self::of(&url)
    }

    pub fn host(&self) -> &str {
        &self.host
    }

    pub fn is_https(&self) -> bool {
        self.https
    }

    /// Whether what goes to it can't be read on the way.
    pub fn is_secure(&self) -> bool {
        self.https || self.is_here()
    }

    /// Whether it is this computer.
    fn is_here(&self) -> bool {
        let h = self.host.as_str();
        h == "localhost" || h.ends_with(".localhost") || h == "[::1]" || h.parse::<std::net::Ipv4Addr>().is_ok_and(|a| a.is_loopback())
    }

    /// The site it is of.
    pub fn site(&self) -> String {
        oxide_net::cookies::site_of_host(&self.host)
    }

    /// Whether an entry for `self` may be offered on `page`. The origin is the same one, or the
    /// page is the secure one of a host that had none as the password was kept. `wide`: any
    /// secure page of the same site will do, which the user has asked for.
    pub fn is_for(&self, page: &Origin, wide: bool) -> bool {
        self == page
            || !self.https && self.port == 80 && page.https && page.port == 443 && self.host == page.host
            || wide && page.https && self.site() == page.site()
    }
}

impl fmt::Display for Origin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (scheme, usual) = if self.https { ("https", 443) } else { ("http", 80) };
        write!(f, "{scheme}://{}", self.host)?;
        if self.port == usual { Ok(()) } else { write!(f, ":{}", self.port) }
    }
}

impl From<Origin> for String {
    fn from(o: Origin) -> Self {
        o.to_string()
    }
}

impl TryFrom<String> for Origin {
    type Error = &'static str;

    fn try_from(s: String) -> Result<Self, Self::Error> {
        Self::parse(&s).ok_or("no origin")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn o(s: &str) -> Origin {
        Origin::parse(s).unwrap()
    }

    #[test]
    fn origins_are_read_and_written_alike() {
        for (from, to) in [
            ("https://a.test/login?x", "https://a.test"),
            ("A.test", "https://a.test"),
            ("a.test:8443/x", "https://a.test:8443"),
            ("http://127.0.0.1:80", "http://127.0.0.1"),
            ("http://[::1]:9/", "http://[::1]:9"),
        ] {
            assert_eq!(o(from).to_string(), to);
            assert_eq!(o(to), o(from));
        }
        for none in ["", "android://x@com.app/", "javascript://a", "file:///c:/x", "https://", "a b"] {
            assert_eq!(Origin::parse(none), None, "{none}");
        }
    }

    #[test]
    fn an_entry_is_for_its_origin_alone() {
        let page = o("https://www.shop.test");
        assert!(page.is_for(&page, false));
        assert!(o("http://www.shop.test").is_for(&page, false), "the site has got a secure connection since");
        for other in ["https://shop.test", "https://www.shop.test:444", "http://www.shop.test:8080", "https://www.shop.test.evil.test"] {
            assert!(!o(other).is_for(&page, false), "{other}");
        }
        assert!(!page.is_for(&o("http://www.shop.test"), false), "never the other way");
        assert!(o("https://shop.test").is_for(&page, true));
        assert!(!o("https://shop.test").is_for(&o("http://www.shop.test"), true));
        assert!(!o("https://a.github.io").is_for(&o("https://b.github.io"), true), "those are two sites");
        assert!(!o("https://10.0.0.1").is_for(&o("https://10.0.0.2"), true));
    }

    #[test]
    fn only_this_computer_is_safe_without_https() {
        assert!(o("http://localhost:3000").is_secure() && o("http://127.0.0.1").is_secure() && o("https://a.test").is_secure());
        assert!(!o("http://a.test").is_secure() && !o("http://192.168.1.1").is_secure() && !o("http://localhost.a.test").is_secure());
    }
}
