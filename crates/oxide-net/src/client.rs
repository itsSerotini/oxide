//! The HTTP client: connection pooling and HTTP/2 via hyper, TLS via rustls with the
//! Mozilla root store, HTTPS-Only upgrades, redirects, cache and cookies.

use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::{Bytes, BytesMut};
use http::{HeaderMap, Method, StatusCode, header};
use http_body_util::{BodyExt, Empty};
use hyper_rustls::HttpsConnector;
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;
use parking_lot::Mutex;
use url::Url;

use crate::cache::HttpCache;
use crate::cookies::CookieJar;
use crate::{HttpsMode, NetError};

const MAX_REDIRECTS: usize = 20;
const MAX_BODY: usize = 32 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(30);
const CACHE_BUDGET: usize = 64 * 1024 * 1024;
pub const USER_AGENT: &str = concat!(
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) Oxide/",
    env!("CARGO_PKG_VERSION"),
    " (+https://github.com/oxide-browser)"
);

/// What a request is for; drives `Accept` and cookie policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Destination {
    Document,
    Style,
    Image,
    Script,
}

impl Destination {
    fn accept(self) -> &'static str {
        match self {
            Destination::Document => "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
            Destination::Style => "text/css,*/*;q=0.1",
            Destination::Image => "image/avif,image/webp,image/png,image/svg+xml,image/*;q=0.8,*/*;q=0.5",
            Destination::Script => "*/*",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Request {
    pub url: Url,
    pub destination: Destination,
    /// The page the user is on; keys the cookie partition. Defaults to `url`.
    pub top_level: Option<Url>,
}

impl Request {
    pub fn document(url: Url) -> Self {
        Self { url, destination: Destination::Document, top_level: None }
    }

    pub fn subresource(url: Url, destination: Destination, top_level: &Url) -> Self {
        Self { url, destination, top_level: Some(top_level.clone()) }
    }
}

#[derive(Debug, Clone)]
pub struct Response {
    /// Final URL after redirects.
    pub url: Url,
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Bytes,
    pub from_cache: bool,
    pub redirects: usize,
    pub version: http::Version,
    pub elapsed: Duration,
}

impl Response {
    /// A response that didn't come from the network (`data:` URLs, internal pages).
    pub fn synthetic(url: Url, content_type: &str, body: Vec<u8>) -> Self {
        let mut headers = HeaderMap::new();
        if let Ok(v) = http::HeaderValue::from_str(content_type) {
            headers.insert(header::CONTENT_TYPE, v);
        }
        Response {
            url,
            status: StatusCode::OK,
            headers,
            body: Bytes::from(body),
            from_cache: false,
            redirects: 0,
            version: http::Version::HTTP_11,
            elapsed: Duration::ZERO,
        }
    }

    pub fn content_type(&self) -> Option<&str> {
        self.headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok())
    }

    pub fn is_html(&self) -> bool {
        self.content_type().is_none_or(|ct| {
            let ct = ct.to_ascii_lowercase();
            ct.starts_with("text/html") || ct.starts_with("application/xhtml")
        })
    }

    /// Body decoded to text using the HTML sniffing order.
    pub fn text(&self) -> String {
        crate::charset::decode(&self.body, self.content_type(), self.is_html()).0
    }
}

/// Download progress: bytes so far and the total if `Content-Length` was sent.
pub type Progress<'a> = &'a (dyn Fn(u64, Option<u64>) + Send + Sync);

#[derive(Clone)]
pub struct NetClient {
    inner: Arc<Inner>,
}

struct Inner {
    client: Client<HttpsConnector<HttpConnector>, Empty<Bytes>>,
    cache: Mutex<HttpCache>,
    cookies: Mutex<CookieJar>,
    mode: HttpsMode,
}

impl NetClient {
    /// Must be called inside a Tokio runtime.
    pub fn new(mode: HttpsMode) -> Self {
        let mut http = HttpConnector::new();
        http.enforce_http(false);
        http.set_nodelay(true);
        http.set_connect_timeout(Some(Duration::from_secs(10)));
        let https = hyper_rustls::HttpsConnectorBuilder::new()
            .with_provider_and_webpki_roots(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
            .expect("ring provider supports the default TLS versions")
            .https_or_http()
            .enable_http1()
            .enable_http2()
            .wrap_connector(http);
        let client = Client::builder(TokioExecutor::new())
            .pool_idle_timeout(Duration::from_secs(90))
            .pool_max_idle_per_host(8)
            .build(https);
        Self {
            inner: Arc::new(Inner {
                client,
                cache: Mutex::new(HttpCache::new(CACHE_BUDGET)),
                cookies: Mutex::new(CookieJar::default()),
                mode,
            }),
        }
    }

    pub fn https_mode(&self) -> HttpsMode {
        self.inner.mode
    }

    pub fn cookie_count(&self) -> usize {
        self.inner.cookies.lock().len()
    }

    /// Applies the HTTPS policy to a URL before it hits the network.
    pub fn upgrade(&self, mut url: Url) -> Result<Url, NetError> {
        match url.scheme() {
            "https" => Ok(url),
            "http" => match self.inner.mode {
                HttpsMode::Permissive => Ok(url),
                HttpsMode::HttpsOnly | HttpsMode::HttpsFirst => {
                    url.set_scheme("https").map_err(|_| NetError::InvalidUrl(url.to_string()))?;
                    if url.port() == Some(80) {
                        let _ = url.set_port(None);
                    }
                    Ok(url)
                }
            },
            other => Err(NetError::UnsupportedScheme(other.to_string())),
        }
    }

    /// GET with redirects, cache, cookies and an overall timeout.
    pub async fn fetch(&self, req: Request, progress: Progress<'_>) -> Result<Response, NetError> {
        match tokio::time::timeout(TIMEOUT, self.fetch_inner(req, progress)).await {
            Ok(r) => r,
            Err(_) => Err(NetError::Timeout),
        }
    }

    async fn fetch_inner(&self, req: Request, progress: Progress<'_>) -> Result<Response, NetError> {
        let start = Instant::now();
        let mut url = self.upgrade(req.url.clone())?;
        // Requests we upgraded ourselves: a failure means the site lacks HTTPS.
        let mut upgraded = url.scheme() != req.url.scheme();
        let mut redirects = 0;
        loop {
            let top = req.top_level.clone().unwrap_or_else(|| url.clone());
            let key = cache_key(&url);
            let cached = self.inner.cache.lock().get(&key);
            if let Some(c) = &cached
                && c.is_fresh(Instant::now()) {
                    progress(c.body.len() as u64, Some(c.body.len() as u64));
                    return Ok(Response {
                        url,
                        status: StatusCode::from_u16(c.status).unwrap_or(StatusCode::OK),
                        headers: c.headers.clone(),
                        body: c.body.clone(),
                        from_cache: true,
                        redirects,
                        version: http::Version::HTTP_11,
                        elapsed: start.elapsed(),
                    });
                }

            let mut builder = http::Request::builder()
                .method(Method::GET)
                .uri(url.as_str())
                .header(header::USER_AGENT, USER_AGENT)
                .header(header::ACCEPT, req.destination.accept())
                .header(header::ACCEPT_LANGUAGE, "en-US,en;q=0.9");
            if let Some(c) = self.inner.cookies.lock().header_for(&url, &top) {
                builder = builder.header(header::COOKIE, c);
            }
            if let Some(c) = cached.as_ref().filter(|c| c.has_validators()) {
                if let Some(etag) = &c.etag {
                    builder = builder.header(header::IF_NONE_MATCH, etag);
                }
                if let Some(lm) = &c.last_modified {
                    builder = builder.header(header::IF_MODIFIED_SINCE, lm);
                }
            }
            let http_req = builder.body(Empty::new()).map_err(|e| NetError::InvalidUrl(e.to_string()))?;
            let resp = self.inner.client.request(http_req).await.map_err(|e| match classify(&url, e) {
                NetError::Connect(_) | NetError::Tls(_) | NetError::Http(_) if upgraded => {
                    NetError::HttpsOnly(url.host_str().unwrap_or_default().to_string())
                }
                e => e,
            })?;
            let (parts, mut body) = resp.into_parts();

            for v in parts.headers.get_all(header::SET_COOKIE) {
                if let Ok(s) = v.to_str() {
                    self.inner.cookies.lock().set_from_header(&url, &top, s);
                }
            }

            if parts.status.is_redirection() && parts.status != StatusCode::NOT_MODIFIED {
                let loc = parts.headers.get(header::LOCATION).and_then(|v| v.to_str().ok());
                if let Some(loc) = loc {
                    redirects += 1;
                    if redirects > MAX_REDIRECTS {
                        return Err(NetError::TooManyRedirects);
                    }
                    let next = url.join(loc).map_err(|_| NetError::InvalidUrl(loc.to_string()))?;
                    tracing::debug!(from = %url, to = %next, status = %parts.status, "redirect");
                    upgraded = next.scheme() == "http" && self.inner.mode != HttpsMode::Permissive;
                    url = self.upgrade(next)?;
                    continue;
                }
            }

            if parts.status == StatusCode::NOT_MODIFIED
                && let Some(c) = cached {
                    self.inner.cache.lock().refresh(&key, &parts.headers);
                    progress(c.body.len() as u64, Some(c.body.len() as u64));
                    return Ok(Response {
                        url,
                        status: StatusCode::OK,
                        headers: c.headers,
                        body: c.body,
                        from_cache: true,
                        redirects,
                        version: parts.version,
                        elapsed: start.elapsed(),
                    });
                }

            let total = parts
                .headers
                .get(header::CONTENT_LENGTH)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.parse::<u64>().ok());
            let mut buf = BytesMut::with_capacity(total.unwrap_or(16 * 1024).min(MAX_BODY as u64) as usize);
            while let Some(frame) = body.frame().await {
                let frame = frame.map_err(|e| NetError::Http(e.to_string()))?;
                if let Some(data) = frame.data_ref() {
                    buf.extend_from_slice(data);
                    if buf.len() > MAX_BODY {
                        return Err(NetError::BodyTooLarge);
                    }
                    progress(buf.len() as u64, total);
                }
            }
            let body = buf.freeze();
            self.inner.cache.lock().store(&key, parts.status.as_u16(), &parts.headers, &body);
            tracing::debug!(
                status = %parts.status,
                version = ?parts.version,
                bytes = body.len(),
                ms = start.elapsed().as_millis() as u64,
                "fetched"
            );
            return Ok(Response {
                url,
                status: parts.status,
                headers: parts.headers,
                body,
                from_cache: false,
                redirects,
                version: parts.version,
                elapsed: start.elapsed(),
            });
        }
    }
}

fn cache_key(url: &Url) -> String {
    let mut u = url.clone();
    u.set_fragment(None);
    u.into()
}

/// Turns a hyper error into something a user-facing error page can explain.
fn classify(url: &Url, e: hyper_util::client::legacy::Error) -> NetError {
    use std::error::Error as _;
    let mut msg = e.to_string();
    let mut src = e.source();
    while let Some(s) = src {
        msg.push_str(": ");
        msg.push_str(&s.to_string());
        src = s.source();
    }
    let lower = msg.to_ascii_lowercase();
    let host = url.host_str().unwrap_or_default().to_string();
    if lower.contains("dns") || lower.contains("no such host") || lower.contains("failed to lookup") {
        NetError::Dns(host)
    } else if lower.contains("certificate") || lower.contains("tls") || lower.contains("handshake") {
        NetError::Tls(msg)
    } else if e.is_connect() {
        NetError::Connect(msg)
    } else {
        NetError::Http(msg)
    }
}
