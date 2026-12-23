//! The HTTP client: connection pooling and HTTP/2 via hyper, TLS via rustls with the
//! Mozilla root store, HTTPS-Only upgrades, redirects, cache and cookies.

use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::{Bytes, BytesMut};
use http::{HeaderMap, Method, StatusCode, header};
use http_body_util::{BodyExt, Full};
use hyper_rustls::HttpsConnector;
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;
use parking_lot::Mutex;
use url::Url;

use crate::cache::HttpCache;
use crate::cookies::{Ask, Asker, CookieJar};
use crate::download::{Download, Fetched};
use crate::{HttpsMode, NetError};

const MAX_REDIRECTS: usize = 20;
const MAX_BODY: usize = 32 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(30);
const CACHE_BUDGET: usize = 64 * 1024 * 1024;
const DISK_CACHE_BUDGET: u64 = 256 * 1024 * 1024;
pub const USER_AGENT: &str =
    concat!("Mozilla/5.0 (Windows NT 10.0; Win64; x64) Oxide/", env!("CARGO_PKG_VERSION"), " (+https://github.com/oxide-browser)");

/// What a request is for; drives `Accept` and cookie policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Destination {
    Document,
    Style,
    Image,
    /// `fetch`, `XMLHttpRequest` and the like.
    Fetch,
    Font,
    Script,
    Media,
    /// A WebSocket.
    Socket,
    /// A file the user saves.
    Download,
}

impl Destination {
    fn accept(self) -> &'static str {
        match self {
            Destination::Document => "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
            Destination::Style => "text/css,*/*;q=0.1",
            Destination::Image => "image/avif,image/webp,image/png,image/svg+xml,image/*;q=0.8,*/*;q=0.5",
            _ => "*/*",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Request {
    pub url: Url,
    pub destination: Destination,
    /// The page the user is on; keys the cookie partition. Defaults to `url`.
    pub top_level: Option<Url>,
    /// The site that asks, as [`Asker::site`] has it; `None` if the user does.
    pub asked_by: Option<String>,
    /// The document that asks, as [`Asker::document`] has it.
    pub document: Option<Url>,
    pub method: Method,
    pub body: Option<Bytes>,
    /// Extra request headers (from scripts or forms). Headers the browser controls
    /// (`Cookie`, `Host`, `Content-Length`…) are ignored here.
    pub headers: Vec<(String, String)>,
    /// Headers Oxide itself sets (`Origin`, CORS preflight headers); never from pages.
    pub browser_headers: Vec<(String, String)>,
    /// Send and store cookies (false for cross-origin script requests).
    pub credentials: bool,
    /// Follow redirects (else the response is the redirect itself).
    pub follow: bool,
}

impl Request {
    pub fn document(url: Url) -> Self {
        Self {
            url,
            destination: Destination::Document,
            top_level: None,
            asked_by: None,
            document: None,
            method: Method::GET,
            body: None,
            headers: Vec::new(),
            browser_headers: Vec::new(),
            credentials: true,
            follow: true,
        }
    }

    pub fn subresource(url: Url, destination: Destination, asker: &Asker) -> Self {
        Self {
            url,
            destination,
            top_level: Some(asker.top.clone()),
            asked_by: Some(asker.site.clone()),
            document: Some(asker.document.clone()),
            method: Method::GET,
            body: None,
            headers: Vec::new(),
            browser_headers: Vec::new(),
            credentials: true,
            follow: true,
        }
    }

    /// Sets the method and body (e.g. a POST form or `fetch` with a body).
    pub fn with_body(mut self, method: Method, body: Option<Bytes>, content_type: Option<&str>) -> Self {
        self.method = method;
        self.body = body;
        if let Some(ct) = content_type {
            self.headers.retain(|(k, _)| !k.eq_ignore_ascii_case("content-type"));
            self.headers.push(("content-type".into(), ct.into()));
        }
        self
    }
}

/// Request headers a page may not set (Fetch §4.6 "forbidden request-header").
fn forbidden_header(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    matches!(
        n.as_str(),
        "accept-charset"
            | "accept-encoding"
            | "access-control-request-headers"
            | "access-control-request-method"
            | "connection"
            | "content-length"
            | "cookie"
            | "cookie2"
            | "date"
            | "dnt"
            | "expect"
            | "host"
            | "keep-alive"
            | "origin"
            | "referer"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
            | "user-agent"
            | "via"
    ) || n.starts_with("proxy-")
        || n.starts_with("sec-")
}

/// Undoes `Content-Encoding` (gzip, deflate, br). Unknown encodings are left as-is.
fn decode_body(encoding: &str, body: Bytes) -> Result<Bytes, NetError> {
    use std::io::Read;
    let mut out = Vec::with_capacity(body.len() * 4);
    let r = match encoding.trim().to_ascii_lowercase().as_str() {
        "gzip" | "x-gzip" => flate2::read::MultiGzDecoder::new(&body[..]).take(MAX_BODY as u64 + 1).read_to_end(&mut out),
        // "deflate" is zlib-wrapped by the spec, but some servers send raw deflate.
        "deflate" => flate2::read::ZlibDecoder::new(&body[..]).take(MAX_BODY as u64 + 1).read_to_end(&mut out).or_else(|_| {
            out.clear();
            flate2::read::DeflateDecoder::new(&body[..]).take(MAX_BODY as u64 + 1).read_to_end(&mut out)
        }),
        "br" => brotli_decompressor::Decompressor::new(&body[..], 64 * 1024).take(MAX_BODY as u64 + 1).read_to_end(&mut out),
        "identity" | "" => return Ok(body),
        _ => return Ok(body),
    };
    r.map_err(|e| NetError::Http(format!("{encoding} decoding failed: {e}")))?;
    if out.len() > MAX_BODY {
        return Err(NetError::BodyTooLarge);
    }
    Ok(Bytes::from(out))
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

/// One finished request, as DevTools' network log shows it.
#[derive(Debug, Clone)]
pub struct NetRecord {
    pub method: String,
    /// The final URL (after redirects) when the request succeeded, else the one asked for.
    pub url: String,
    pub destination: Destination,
    pub status: Option<u16>,
    pub bytes: usize,
    pub started: Instant,
    pub elapsed: Duration,
    pub from_cache: bool,
    pub error: Option<String>,
    /// The ad blocker stopped it.
    pub blocked: bool,
}

/// Receives a [`NetRecord`] for every request made through a client that has it.
pub type NetObserver = Arc<dyn Fn(NetRecord) + Send + Sync>;

#[derive(Clone)]
pub struct NetClient {
    inner: Arc<Inner>,
    /// Per-tab request log (DevTools); clones made with [`NetClient::with_observer`].
    observer: Option<NetObserver>,
    filters: Option<crate::filter::Filters>,
    timeout: Duration,
}

struct Inner {
    client: Client<HttpsConnector<HttpConnector>, Full<Bytes>>,
    cache: Mutex<HttpCache>,
    cookies: Mutex<CookieJar>,
    mode: HttpsMode,
}

impl NetClient {
    /// Must be called inside a Tokio runtime.
    pub fn new(mode: HttpsMode) -> Self {
        Self::with_storage(mode, None)
    }

    /// Like [`NetClient::new`]; with `profile`, cookies persist in `profile/cookies.db`
    /// and the HTTP cache gets a disk tier in `profile/Cache/http.db`.
    pub fn with_storage(mode: HttpsMode, profile: Option<&std::path::Path>) -> Self {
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
        let client =
            Client::builder(TokioExecutor::new()).pool_idle_timeout(Duration::from_secs(90)).pool_max_idle_per_host(8).build(https);
        Self {
            inner: Arc::new(Inner {
                client,
                cache: Mutex::new(match profile {
                    Some(dir) => HttpCache::with_disk(CACHE_BUDGET, &dir.join("Cache").join("http.db"), DISK_CACHE_BUDGET),
                    None => HttpCache::new(CACHE_BUDGET),
                }),
                cookies: Mutex::new(profile.map_or_else(CookieJar::default, |dir| CookieJar::open(&dir.join("cookies.db")))),
                mode,
            }),
            observer: None,
            filters: None,
            timeout: TIMEOUT,
        }
    }

    /// The same client (connections, cache, cookies), reporting every request it makes
    /// to `observer`.
    pub fn with_observer(&self, observer: NetObserver) -> Self {
        Self { observer: Some(observer), ..self.clone() }
    }

    /// The same client, with an ad blocker that every request of a page passes.
    pub fn with_filters(&self, filters: crate::filter::Filters) -> Self {
        Self { filters: Some(filters), ..self.clone() }
    }

    /// The same client, more patient, or less: how long a whole request may take.
    pub fn with_timeout(&self, timeout: Duration) -> Self {
        Self { timeout, ..self.clone() }
    }

    /// Tells the observer of a WebSocket that wasn't opened.
    pub(crate) fn report_blocked(&self, url: &Url) {
        if let Some(observer) = &self.observer {
            observer(NetRecord {
                method: "GET".into(),
                url: url.to_string(),
                destination: Destination::Socket,
                status: None,
                bytes: 0,
                started: Instant::now(),
                elapsed: Duration::ZERO,
                from_cache: false,
                error: Some(NetError::Blocked.to_string()),
                blocked: true,
            });
        }
    }

    pub fn filters(&self) -> Option<&crate::filter::Filters> {
        self.filters.as_ref()
    }

    /// Whether the ad blocker stops a request. `top` is the page the user is on: without
    /// one, the request is for the page itself, or the browser's own. `document` asks.
    pub(crate) async fn is_blocked(
        &self,
        url: &Url,
        destination: Destination,
        (top, document): (Option<&Url>, Option<&Url>),
        method: &Method,
    ) -> bool {
        match (&self.filters, top) {
            (Some(f), Some(top)) => f.blocks(url, destination, top, document.unwrap_or(top), method.as_str()).await,
            _ => false,
        }
    }

    pub fn https_mode(&self) -> HttpsMode {
        self.inner.mode
    }

    pub fn cookie_count(&self) -> usize {
        self.inner.cookies.lock().len()
    }

    /// Clears the HTTP cache (memory and disk).
    pub fn clear_cache(&self) {
        self.inner.cache.lock().clear();
    }

    /// Clears what the HTTP cache stored at or after `since` (memory and disk).
    pub fn clear_cache_since(&self, since: std::time::SystemTime) {
        self.inner.cache.lock().clear_since(since);
    }

    /// Removes every cookie (memory and disk).
    pub fn clear_cookies(&self) {
        self.inner.cookies.lock().clear();
    }

    /// `document.cookie` for the document `by` at `url`.
    pub fn document_cookie(&self, url: &Url, by: &Asker) -> String {
        self.inner.cookies.lock().script_cookies(url, by)
    }

    /// `document.cookie = value` on the document `by` at `url`.
    pub fn set_document_cookie(&self, url: &Url, by: &Asker, value: &str) {
        self.inner.cookies.lock().set_from_script(url, by, value);
    }

    /// The `Cookie` header for a request of `by` to `url`.
    pub(crate) fn cookie_header(&self, url: &Url, by: &Asker) -> Option<String> {
        self.inner.cookies.lock().header_for(url, &by.top, by.ask(url))
    }

    /// Stores a `Set-Cookie` header of the response to one.
    pub(crate) fn store_cookie(&self, url: &Url, by: &Asker, header: &str) {
        self.inner.cookies.lock().set_from_header(url, &by.top, by.ask(url), header);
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

    /// A request with redirects, cache (GET only), cookies, decompression and an
    /// overall timeout.
    pub async fn fetch(&self, req: Request, progress: Progress<'_>) -> Result<Response, NetError> {
        match self.fetch_or_open(req, progress, &|_| false).await? {
            Fetched::Page(r) => Ok(r),
            Fetched::File(_) => Err(NetError::Http("unexpected file".into())),
        }
    }

    /// Starts to get a file that is saved, not shown.
    pub async fn download(&self, req: Request) -> Result<Download, NetError> {
        match self.fetch_or_open(req, &|_, _| {}, &|_| true).await? {
            Fetched::File(d) => Ok(d),
            Fetched::Page(_) => Err(NetError::Http("no file".into())),
        }
    }

    /// Like [`NetClient::fetch`], unless `is_file` says of the response's headers that it is
    /// a file to save: its body stays where it is until it is asked for.
    pub async fn fetch_or_open(
        &self,
        req: Request,
        progress: Progress<'_>,
        is_file: &(dyn Fn(&Response) -> bool + Send + Sync),
    ) -> Result<Fetched, NetError> {
        let asked = self.observer.as_ref().map(|_| (req.method.to_string(), req.url.to_string(), req.destination, Instant::now()));
        let result = match tokio::time::timeout(self.timeout, self.fetch_inner(req, progress, is_file)).await {
            Ok(r) => r,
            Err(_) => Err(NetError::Timeout),
        };
        if let (Some(observer), Some((method, url, destination, started))) = (&self.observer, asked) {
            let ok = result.as_ref().ok().map(|r| match r {
                Fetched::Page(r) => r,
                Fetched::File(d) => &d.head,
            });
            observer(NetRecord {
                method,
                url: ok.map_or(url, |r| r.url.to_string()),
                destination,
                status: ok.map(|r| r.status.as_u16()),
                bytes: ok.map_or(0, |r| r.body.len()),
                started,
                elapsed: started.elapsed(),
                from_cache: ok.is_some_and(|r| r.from_cache),
                error: result.as_ref().err().map(ToString::to_string),
                blocked: matches!(result, Err(NetError::Blocked)),
            });
        }
        result
    }

    async fn fetch_inner(
        &self,
        req: Request,
        progress: Progress<'_>,
        is_file: &(dyn Fn(&Response) -> bool + Send + Sync),
    ) -> Result<Fetched, NetError> {
        let whole = |r: Response| if is_file(&r) { Fetched::File(Download::whole(r)) } else { Fetched::Page(r) };
        let start = Instant::now();
        let mut url = self.upgrade(req.url.clone())?;
        // Requests we upgraded ourselves: a failure means the site lacks HTTPS.
        let mut upgraded = url.scheme() != req.url.scheme();
        let mut redirects = 0;
        let mut method = req.method.clone();
        let mut body_bytes = req.body.clone();
        let mut extra = req.headers.clone();
        loop {
            // Each address on the way, or a redirect would lead past it.
            if self.is_blocked(&url, req.destination, (req.top_level.as_ref(), req.document.as_ref()), &method).await {
                tracing::debug!(%url, "blocked");
                return Err(NetError::Blocked);
            }
            let by = req.asked_by.clone();
            let (top, ask) = match req.top_level.clone() {
                Some(top) => {
                    let ask = Asker { site: by.unwrap_or_default(), ..Asker::page(&top) }.ask(&url);
                    (top, ask)
                }
                None => (url.clone(), Ask::for_tab(by.as_deref(), &url, !method.is_safe())),
            };
            let key = cache_key(&url);
            // The request's headers, built before the cache lookup so `Vary` can see them.
            let mut outgoing = http::HeaderMap::new();
            outgoing.insert(header::USER_AGENT, http::HeaderValue::from_static(USER_AGENT));
            outgoing.insert(header::ACCEPT, http::HeaderValue::from_static(req.destination.accept()));
            outgoing.insert(header::ACCEPT_LANGUAGE, http::HeaderValue::from_static("en-US,en;q=0.9"));
            outgoing.insert(header::ACCEPT_ENCODING, http::HeaderValue::from_static("gzip, deflate, br"));
            for (k, v) in &extra {
                let Ok(value) = http::HeaderValue::from_str(v) else { continue };
                if k.eq_ignore_ascii_case("accept") {
                    // A page-set Accept replaces the destination default.
                    outgoing.insert(header::ACCEPT, value);
                } else if !forbidden_header(k)
                    && let Ok(name) = http::HeaderName::from_bytes(k.as_bytes())
                {
                    outgoing.append(name, value);
                }
            }
            for (k, v) in &req.browser_headers {
                if let (Ok(name), Ok(value)) = (http::HeaderName::from_bytes(k.as_bytes()), http::HeaderValue::from_str(v)) {
                    outgoing.append(name, value);
                }
            }
            let is_range = outgoing.contains_key(header::RANGE);
            if is_range || req.destination == Destination::Download {
                // Byte ranges must match uncompressed file offsets, and aren't keyed in the cache.
                outgoing.insert(header::ACCEPT_ENCODING, http::HeaderValue::from_static("identity"));
            }
            if req.credentials
                && let Some(c) = self.inner.cookies.lock().header_for(&url, &top, ask)
                && let Ok(value) = http::HeaderValue::from_str(&c)
            {
                outgoing.insert(header::COOKIE, value);
            }
            // Only non-range GET is cached; other methods and byte-range requests hit the network.
            let cached = if method == Method::GET && !is_range { self.inner.cache.lock().get_for(&key, &outgoing) } else { None };
            if let Some(c) = &cached
                && c.is_fresh(Instant::now())
                // Then only the server's word counts (RFC 9111 §5.2.1.4).
                && outgoing.get(header::CACHE_CONTROL).is_none_or(|v| v != "no-cache")
            {
                progress(c.body.len() as u64, Some(c.body.len() as u64));
                return Ok(whole(Response {
                    url,
                    status: StatusCode::from_u16(c.status).unwrap_or(StatusCode::OK),
                    headers: c.headers.clone(),
                    body: c.body.clone(),
                    from_cache: true,
                    redirects,
                    version: http::Version::HTTP_11,
                    elapsed: start.elapsed(),
                }));
            }

            let mut builder = http::Request::builder().method(method.clone()).uri(url.as_str());
            if let Some(h) = builder.headers_mut() {
                *h = outgoing.clone();
            }
            if let Some(c) = cached.as_ref().filter(|c| c.has_validators()) {
                if let Some(etag) = &c.etag {
                    builder = builder.header(header::IF_NONE_MATCH, etag);
                }
                if let Some(lm) = &c.last_modified {
                    builder = builder.header(header::IF_MODIFIED_SINCE, lm);
                }
            }
            let http_req =
                builder.body(Full::new(body_bytes.clone().unwrap_or_default())).map_err(|e| NetError::InvalidUrl(e.to_string()))?;
            let resp = self.inner.client.request(http_req).await.map_err(|e| match classify(&url, e) {
                NetError::Connect(_) | NetError::Tls(_) | NetError::Http(_) if upgraded => {
                    NetError::HttpsOnly(url.host_str().unwrap_or_default().to_string())
                }
                e => e,
            })?;
            let (parts, mut body) = resp.into_parts();

            for v in parts.headers.get_all(header::SET_COOKIE).iter().filter(|_| req.credentials) {
                if let Ok(s) = v.to_str() {
                    self.inner.cookies.lock().set_from_header(&url, &top, ask, s);
                }
            }

            let redirect = parts.status.is_redirection() && parts.status != StatusCode::NOT_MODIFIED;
            if redirect && req.follow {
                let loc = parts.headers.get(header::LOCATION).and_then(|v| v.to_str().ok());
                if let Some(loc) = loc {
                    redirects += 1;
                    if redirects > MAX_REDIRECTS {
                        return Err(NetError::TooManyRedirects);
                    }
                    let next = url.join(loc).map_err(|_| NetError::InvalidUrl(loc.to_string()))?;
                    tracing::debug!(from = %url, to = %next, status = %parts.status, "redirect");
                    // 303 always, and 301/302 for POST, continue as a body-less GET
                    // (Fetch §4.4); 307/308 keep the method and body.
                    let s = parts.status.as_u16();
                    if s == 303 && method != Method::HEAD || (matches!(s, 301 | 302) && method == Method::POST) {
                        method = Method::GET;
                        body_bytes = None;
                        extra.retain(|(k, _)| !k.to_ascii_lowercase().starts_with("content-"));
                    }
                    upgraded = next.scheme() == "http" && self.inner.mode != HttpsMode::Permissive;
                    url = self.upgrade(next)?;
                    continue;
                }
            }

            if parts.status == StatusCode::NOT_MODIFIED
                && let Some(c) = cached
            {
                self.inner.cache.lock().refresh(&key, &parts.headers);
                progress(c.body.len() as u64, Some(c.body.len() as u64));
                return Ok(whole(Response {
                    url,
                    status: StatusCode::OK,
                    headers: c.headers,
                    body: c.body,
                    from_cache: true,
                    redirects,
                    version: parts.version,
                    elapsed: start.elapsed(),
                }));
            }

            let head = Response {
                url: url.clone(),
                status: parts.status,
                headers: parts.headers.clone(),
                body: Bytes::new(),
                from_cache: false,
                redirects,
                version: parts.version,
                elapsed: start.elapsed(),
            };
            if is_file(&head) {
                return Ok(Fetched::File(Download::live(head, body)));
            }
            // A video or audio file opened as a page: its player fetches the parts it
            // needs, so the headers are all there is to read here.
            let mime = parts.headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("").trim().to_ascii_lowercase();
            if req.destination == Destination::Document
                && parts.status.is_success()
                && (mime.starts_with("video/") || mime.starts_with("audio/"))
            {
                return Ok(Fetched::Page(head));
            }

            let total = parts.headers.get(header::CONTENT_LENGTH).and_then(|v| v.to_str().ok()).and_then(|v| v.parse::<u64>().ok());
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
            let mut parts = parts;
            let mut body = buf.freeze();
            // Decode (possibly stacked) content codings, last applied first.
            if let Some(enc) = parts.headers.get(header::CONTENT_ENCODING).and_then(|v| v.to_str().ok()).map(str::to_string) {
                for coding in enc.split(',').rev() {
                    body = decode_body(coding, body)?;
                }
                parts.headers.remove(header::CONTENT_ENCODING);
                parts.headers.remove(header::CONTENT_LENGTH);
            }
            if method == Method::GET && !is_range && !redirect {
                self.inner.cache.lock().store_for(&key, parts.status.as_u16(), &parts.headers, &body, &outgoing);
            }
            tracing::debug!(
                status = %parts.status,
                version = ?parts.version,
                bytes = body.len(),
                ms = start.elapsed().as_millis() as u64,
                "fetched"
            );
            return Ok(Fetched::Page(Response {
                url,
                status: parts.status,
                headers: parts.headers,
                body,
                from_cache: false,
                redirects,
                version: parts.version,
                elapsed: start.elapsed(),
            }));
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

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    #[test]
    fn content_codings_decode() {
        let text = b"hello hello hello compressed world".repeat(20);
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gz.write_all(&text).unwrap();
        let gz = gz.finish().unwrap();
        assert_eq!(&decode_body("gzip", Bytes::from(gz)).unwrap()[..], &text[..]);
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        z.write_all(&text).unwrap();
        assert_eq!(&decode_body("deflate", Bytes::from(z.finish().unwrap())).unwrap()[..], &text[..]);
        let mut raw = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
        raw.write_all(&text).unwrap();
        assert_eq!(&decode_body("deflate", Bytes::from(raw.finish().unwrap())).unwrap()[..], &text[..], "raw deflate fallback");
        // A tiny brotli stream for "hello" (generated with `brotli -c`).
        let br: &[u8] = &[0x0b, 0x02, 0x80, 0x68, 0x65, 0x6c, 0x6c, 0x6f, 0x03];
        assert_eq!(&decode_body("br", Bytes::from_static(br)).unwrap()[..], b"hello");
        assert!(decode_body("gzip", Bytes::from_static(b"not gzip")).is_err());
    }

    #[test]
    fn pages_cannot_set_browser_controlled_headers() {
        for h in ["Cookie", "host", "Content-Length", "Sec-Fetch-Site", "Proxy-Authorization", "Origin"] {
            assert!(forbidden_header(h), "{h}");
        }
        for h in ["Content-Type", "X-Requested-With", "Authorization", "Accept"] {
            assert!(!forbidden_header(h), "{h}");
        }
    }
}
