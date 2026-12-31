//! Networking & security.
//!
//! - [`NetClient`]: HTTP/1.1, HTTP/2 (ALPN) and HTTP/3 over rustls with the Mozilla root store,
//!   pooled connections, redirects, HTTPS-Only upgrades, a memory [`cache`] and a
//!   partitioned [`cookies`] jar.
//! - [`charset`]: HTML encoding sniffing.
//! - [`filter`]: the ad blocker, which every request passes.
//! - [`resume`]: going on with a file that came only in part.

mod ahead;
pub mod cache;
pub mod charset;
mod client;
pub mod cookies;
mod download;
pub mod filter;
mod http3;
mod lanes;
pub mod preflight;
mod referrer;
pub mod resume;
pub mod schema;
mod second;
pub mod upload;
pub mod websocket;
mod zstd;

pub use client::{
    Autoplay, CacheUse, CookiePolicy, Destination, NetClient, NetObserver, NetRecord, Permit, Policy, Progress, Request, Response,
    SitePolicy, USER_AGENT, accept_language,
};
pub use cookies::Asker;
pub use download::{Download, Fetched};
pub use http::{HeaderName, Method};
pub use referrer::Referrer;
pub use url::Url;

/// How the network stack treats plain `http://` navigations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HttpsMode {
    /// Upgrade every request to HTTPS and refuse to fall back. The Oxide default.
    #[default]
    HttpsOnly,
    /// Try HTTPS first; a page of a site that has none is loaded without.
    HttpsFirst,
    /// Load what the page asks for.
    Permissive,
}

/// Words as they stand in the query of an address.
pub fn form_encode(words: &str) -> String {
    url::form_urlencoded::byte_serialize(words.as_bytes()).collect()
}

/// Security state of a loaded document, as shown in the omnibox.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecurityState {
    Secure,
    Insecure,
    /// Browser-internal pages (`oxide://`).
    Internal,
}

/// Classifies a URL string by scheme.
pub fn security_state_for(url: &str) -> SecurityState {
    if url.starts_with("oxide://") {
        SecurityState::Internal
    } else if url.starts_with("https://") {
        SecurityState::Secure
    } else {
        SecurityState::Insecure
    }
}

#[derive(Debug, Clone, thiserror::Error, PartialEq, Eq)]
pub enum NetError {
    #[error("invalid URL: {0}")]
    InvalidUrl(String),
    #[error("unsupported scheme `{0}`")]
    UnsupportedScheme(String),
    #[error("couldn't find the server `{0}`")]
    Dns(String),
    #[error("couldn't connect: {0}")]
    Connect(String),
    #[error("secure connection failed: {0}")]
    Tls(String),
    #[error("`{0}` doesn't offer a secure connection, and HTTPS-Only mode never falls back to unencrypted HTTP")]
    HttpsOnly(String),
    #[error("too many redirects")]
    TooManyRedirects,
    #[error("the server took too long to respond")]
    Timeout,
    #[error("response too large")]
    BodyTooLarge,
    #[error("HTTP error: {0}")]
    Http(String),
    #[error("the ad blocker stopped this request")]
    Blocked,
}

impl NetError {
    /// A short title for an error page.
    pub fn title(&self) -> &'static str {
        match self {
            NetError::InvalidUrl(_) | NetError::UnsupportedScheme(_) => "Can't open this address",
            NetError::Dns(_) => "Site not found",
            NetError::Connect(_) => "Can't reach this site",
            NetError::Tls(_) => "Secure connection failed",
            NetError::HttpsOnly(_) => "No secure version of this site",
            NetError::TooManyRedirects => "Redirect loop",
            NetError::Timeout => "Connection timed out",
            NetError::BodyTooLarge => "Page too large",
            NetError::Http(_) => "Network error",
            NetError::Blocked => "Blocked",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_schemes() {
        assert_eq!(security_state_for("https://example.com"), SecurityState::Secure);
        assert_eq!(security_state_for("http://example.com"), SecurityState::Insecure);
        assert_eq!(security_state_for("oxide://tokens"), SecurityState::Internal);
    }

    #[tokio::test]
    async fn https_only_upgrades_http() {
        let c = NetClient::new(HttpsMode::HttpsOnly);
        let u = c.upgrade(Url::parse("http://example.com:80/a").unwrap(), None).unwrap();
        assert_eq!(u.as_str(), "https://example.com/a");
        assert!(matches!(c.upgrade(Url::parse("ftp://x.org").unwrap(), None), Err(NetError::UnsupportedScheme(_))));
    }

    /// Hits the real network; run with `cargo test -p oxide-net -- --ignored`.
    #[tokio::test]
    #[ignore]
    async fn fetches_example_com_over_https() {
        let c = NetClient::new(HttpsMode::HttpsOnly);
        let r = c.fetch(Request::document(Url::parse("http://example.com/").unwrap()), &|_, _| {}).await.unwrap();
        assert_eq!(r.url.scheme(), "https");
        assert!(r.status.is_success());
        assert!(r.text().contains("Example Domain"));
    }
}
