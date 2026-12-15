//! Cookie jar with full partitioning: every cookie is keyed by the top-level site it was
//! set under, so a third party sees a different jar on every site (no cross-site tracking).
//! Honours `Domain`, `Path`, `Secure`, `HttpOnly`, `SameSite` and `Max-Age`.

use std::time::{Duration, Instant};

use cookie::{Cookie, SameSite};
use url::Url;

#[derive(Debug, Clone)]
pub struct StoredCookie {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub host_only: bool,
    pub path: String,
    pub secure: bool,
    pub http_only: bool,
    pub same_site: SameSite,
    pub expires: Option<Instant>,
    /// Top-level site the cookie belongs to.
    pub partition: String,
}

#[derive(Debug, Default)]
pub struct CookieJar {
    cookies: Vec<StoredCookie>,
}

/// The registrable-ish site of a URL. Without a public-suffix list (Phase 5) this is the
/// last two labels, which is right for the common `example.com` / `www.example.com` case.
pub fn site_of(url: &Url) -> String {
    let host = url.host_str().unwrap_or_default();
    if host.parse::<std::net::IpAddr>().is_ok() {
        return host.to_string();
    }
    let labels: Vec<&str> = host.split('.').collect();
    let n = labels.len();
    if n <= 2 { host.to_string() } else { labels[n - 2..].join(".") }
}

fn default_path(url: &Url) -> String {
    let p = url.path();
    match p.rfind('/') {
        Some(0) | None => "/".into(),
        Some(i) => p[..i].into(),
    }
}

fn domain_matches(host: &str, domain: &str) -> bool {
    host == domain || (host.ends_with(domain) && host[..host.len() - domain.len()].ends_with('.'))
}

fn path_matches(req: &str, cookie: &str) -> bool {
    req == cookie
        || (req.starts_with(cookie) && (cookie.ends_with('/') || req[cookie.len()..].starts_with('/')))
}

impl CookieJar {
    /// Stores a `Set-Cookie` header received for `url` while browsing `top_level`.
    pub fn set_from_header(&mut self, url: &Url, top_level: &Url, header: &str) {
        let Ok(c) = Cookie::parse(header.to_string()) else { return };
        let host = url.host_str().unwrap_or_default().to_ascii_lowercase();
        let (domain, host_only) = match c.domain() {
            Some(d) => {
                let d = d.trim_start_matches('.').to_ascii_lowercase();
                // Reject cookies for unrelated domains and for bare TLDs.
                if !domain_matches(&host, &d) || !d.contains('.') {
                    return;
                }
                (d, false)
            }
            None => (host.clone(), true),
        };
        let secure = c.secure().unwrap_or(false);
        if secure && url.scheme() != "https" {
            return;
        }
        let expires = c.max_age().map(|age| {
            let secs = age.whole_seconds();
            if secs <= 0 { Instant::now() } else { Instant::now() + Duration::from_secs(secs as u64) }
        });
        let stored = StoredCookie {
            name: c.name().to_string(),
            value: c.value().to_string(),
            domain,
            host_only,
            path: c.path().map_or_else(|| default_path(url), str::to_string),
            secure,
            http_only: c.http_only().unwrap_or(false),
            same_site: c.same_site().unwrap_or(SameSite::Lax),
            expires,
            partition: site_of(top_level),
        };
        self.cookies.retain(|o| {
            !(o.name == stored.name && o.domain == stored.domain && o.path == stored.path && o.partition == stored.partition)
        });
        if stored.expires.is_none_or(|e| e > Instant::now()) {
            self.cookies.push(stored);
        }
    }

    /// The `Cookie` header value for a request to `url` made while browsing `top_level`.
    pub fn header_for(&mut self, url: &Url, top_level: &Url) -> Option<String> {
        let now = Instant::now();
        self.cookies.retain(|c| c.expires.is_none_or(|e| e > now));
        let host = url.host_str().unwrap_or_default().to_ascii_lowercase();
        let partition = site_of(top_level);
        let cross_site = site_of(url) != partition;
        let mut out = String::new();
        for c in &self.cookies {
            let host_ok = if c.host_only { host == c.domain } else { domain_matches(&host, &c.domain) };
            let ok = c.partition == partition
                && host_ok
                && path_matches(url.path(), &c.path)
                && (!c.secure || url.scheme() == "https")
                && !(cross_site && c.same_site != SameSite::None);
            if ok {
                if !out.is_empty() {
                    out.push_str("; ");
                }
                out.push_str(&c.name);
                out.push('=');
                out.push_str(&c.value);
            }
        }
        (!out.is_empty()).then_some(out)
    }

    pub fn len(&self) -> usize {
        self.cookies.len()
    }

    pub fn is_empty(&self) -> bool {
        self.cookies.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn domain_and_path_matching() {
        let mut jar = CookieJar::default();
        let page = u("https://www.example.com/a/b");
        jar.set_from_header(&page, &page, "sid=1; Domain=example.com; Path=/");
        jar.set_from_header(&page, &page, "local=2");
        assert_eq!(jar.header_for(&u("https://api.example.com/x"), &page).as_deref(), Some("sid=1"));
        assert_eq!(jar.header_for(&u("https://www.example.com/a/c"), &page).as_deref(), Some("sid=1; local=2"));
        assert_eq!(jar.header_for(&u("https://www.example.com/z"), &page).as_deref(), Some("sid=1"));
    }

    #[test]
    fn rejects_foreign_domains_and_insecure_secure_cookies() {
        let mut jar = CookieJar::default();
        let page = u("https://example.com/");
        jar.set_from_header(&page, &page, "x=1; Domain=evil.com");
        jar.set_from_header(&u("http://example.com/"), &page, "y=1; Secure");
        assert!(jar.is_empty());
    }

    #[test]
    fn partitioned_by_top_level_site() {
        let mut jar = CookieJar::default();
        let tracker = u("https://tracker.net/pixel");
        jar.set_from_header(&tracker, &u("https://news.com/"), "id=42; SameSite=None; Secure");
        assert!(jar.header_for(&tracker, &u("https://news.com/")).is_some());
        assert!(jar.header_for(&tracker, &u("https://shop.com/")).is_none());
    }

    #[test]
    fn max_age_zero_deletes() {
        let mut jar = CookieJar::default();
        let page = u("https://example.com/");
        jar.set_from_header(&page, &page, "a=1");
        jar.set_from_header(&page, &page, "a=1; Max-Age=0");
        assert!(jar.is_empty());
    }
}
