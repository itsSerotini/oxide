//! The HTTP client: connection pooling and HTTP/2 via hyper, TLS via rustls with the
//! Mozilla root store, HTTPS-Only upgrades, redirects, cache and cookies.

use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::{Bytes, BytesMut};
use http::{HeaderMap, Method, StatusCode, header};
use http_body_util::BodyExt;
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::{HttpConnector, HttpInfo};
use hyper_util::rt::TokioExecutor;
use parking_lot::Mutex;
use url::Url;

use crate::ahead::{Ahead, Coming, Connector};
use crate::cache::HttpCache;
use crate::cookies::{Ask, Asker, CookieJar};
use crate::download::{Download, Fetched, Keep};
use crate::filter::Verdict;
use crate::http3::{Answer, Failed, Http3};
use crate::lanes::{Lanes, Queue};
use crate::preflight::{Allowed, Asked, Preflights};
use crate::second::{Patience, Seconds};
use crate::upload::{Sending, Upload};
use crate::{HttpsMode, NetError};

const MAX_REDIRECTS: usize = 20;
const MAX_BODY: usize = 32 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(30);
/// How long a site may take to answer over HTTPS where HTTP is the other way.
const HTTPS_FIRST_WAIT: Duration = Duration::from_secs(6);
/// How long a server is left alone that ended a new connection without an answer.
const RESET_PAUSE: Duration = Duration::from_millis(250);
/// An HTTP/2 connection that says nothing for so long while it is waited for is asked whether
/// it is still there, and given up if that isn't answered either: some go silent on the way.
const SILENCE: (Duration, Duration) = (Duration::from_secs(3), Duration::from_secs(5));
/// More than are ever open at once.
const KNOWN_CONNECTIONS: usize = 1024;
const CACHE_BUDGET: usize = 64 * 1024 * 1024;
const DISK_CACHE_BUDGET: u64 = 256 * 1024 * 1024;
pub const USER_AGENT: &str =
    concat!("Mozilla/5.0 (Windows NT 10.0; Win64; x64) Oxide/", env!("CARGO_PKG_VERSION"), " (+https://oxide.techtini.dev)");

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

/// What a request has to do with the cache (Fetch's "cache mode").
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CacheUse {
    /// What is fresh is taken from it.
    #[default]
    Default,
    /// Nothing to do.
    NoStore,
    /// It only gets the response.
    Reload,
    /// The server is asked whether it still holds.
    NoCache,
    /// What there is, however old.
    Force,
    /// The same, and nothing else.
    Only,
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
    /// How much of its address it tells.
    pub referrer: crate::Referrer,
    pub method: Method,
    pub body: Option<Upload>,
    /// Extra request headers (from scripts or forms). Headers the browser controls
    /// (`Cookie`, `Host`, `Content-Length`…) are ignored here.
    pub headers: Vec<(String, String)>,
    /// Headers Oxide itself sets (`Origin`, CORS preflight headers); never from pages.
    pub browser_headers: Vec<(String, String)>,
    /// Send and store cookies (false for cross-origin script requests).
    pub credentials: bool,
    /// Follow redirects (else the response is the redirect itself).
    pub follow: bool,
    pub cache: CacheUse,
    /// The addresses that led here, if the one who asks follows redirects itself.
    pub way: Vec<Url>,
}

impl Request {
    pub fn document(url: Url) -> Self {
        Self {
            url,
            destination: Destination::Document,
            top_level: None,
            asked_by: None,
            document: None,
            referrer: Default::default(),
            method: Method::GET,
            body: None,
            headers: Vec::new(),
            browser_headers: Vec::new(),
            credentials: true,
            follow: true,
            cache: CacheUse::Default,
            way: Vec::new(),
        }
    }

    pub fn subresource(url: Url, destination: Destination, asker: &Asker) -> Self {
        Self {
            url,
            destination,
            top_level: Some(asker.top.clone()),
            asked_by: Some(asker.site.clone()),
            document: Some(asker.document.clone()),
            referrer: asker.referrer,
            method: Method::GET,
            body: None,
            headers: Vec::new(),
            browser_headers: Vec::new(),
            credentials: true,
            follow: true,
            cache: CacheUse::Default,
            way: Vec::new(),
        }
    }

    /// Sets the method and body (e.g. a POST form or `fetch` with a body).
    pub fn with_body(mut self, method: Method, body: Option<Upload>, content_type: Option<&str>) -> Self {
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

/// Takes a little more than the largest body, and no more.
struct LimitedBody(Vec<u8>);

impl std::io::Write for LimitedBody {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        if self.0.len() > MAX_BODY {
            return Err(std::io::Error::other("too large"));
        }
        self.0.extend_from_slice(b);
        Ok(b.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Undoes `Content-Encoding` (gzip, deflate, br, zstd). Unknown encodings are left as-is.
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
        "zstd" => {
            let mut z = crate::zstd::Zstd::new(LimitedBody(out));
            let done = z.push(&body).and_then(|()| z.finish());
            out = z.to.0;
            done.map(|()| 0).or_else(|e| if out.len() > MAX_BODY { Ok(0) } else { Err(e) })
        }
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
    /// The cache has it now.
    pub kept: bool,
    pub redirects: usize,
    /// The addresses asked before, that redirected here.
    pub way: Vec<Url>,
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
            kept: false,
            redirects: 0,
            way: Vec::new(),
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
    pub blocked: Option<crate::filter::BlockedBy>,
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
    /// Never without HTTPS, whatever the user wants of pages.
    secure: Option<bool>,
    /// It asks before anybody needs the answer, and so waits for nobody who does.
    early: bool,
}

/// Both ends of connections.
#[derive(Default)]
pub(crate) struct Answered(Mutex<VecDeque<(SocketAddr, SocketAddr)>>);

impl Answered {
    pub fn add(&self, ends: (SocketAddr, SocketAddr)) {
        let mut known = self.0.lock();
        if !known.contains(&ends) {
            known.push_back(ends);
        }
        if known.len() > KNOWN_CONNECTIONS {
            known.pop_front();
        }
    }

    fn has(&self, ends: (SocketAddr, SocketAddr)) -> bool {
        self.0.lock().contains(&ends)
    }
}

/// Both ends of the connection these are about.
pub(crate) fn ends(e: &http::Extensions) -> Option<(SocketAddr, SocketAddr)> {
    e.get::<HttpInfo>().map(|i| (i.local_addr(), i.remote_addr()))
}

struct Inner {
    client: Client<Ahead, Sending>,
    /// Keeps no connection, so each request has a new one.
    fresh: Client<Connector, Sending>,
    /// Both ends of the connections that answered last.
    answered: Arc<Answered>,
    /// Connections nobody has used yet.
    ahead: Ahead,
    lanes: Lanes,
    patience: Patience,
    seconds: Seconds,
    http3: Arc<Http3>,
    /// What is on its way to the cache before anybody needs it.
    coming: Coming,
    cache: Mutex<HttpCache>,
    preflights: Mutex<Preflights>,
    cookies: Mutex<CookieJar>,
    policy: parking_lot::RwLock<Arc<Policy>>,
}

/// Which cookies are taken and sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CookiePolicy {
    /// All. Those of other sites are kept apart, page by page.
    #[default]
    All,
    /// None of sites other than the page's.
    NoThirdParty,
    None,
}

/// What the user wants of every request, and may change at any time.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Policy {
    pub https: HttpsMode,
    pub cookies: CookiePolicy,
    pub autoplay: Autoplay,
    pub notifications: Permit,
    /// Reading it.
    pub clipboard: Permit,
    /// Servers that offer HTTP/3 aren't asked over it.
    pub no_http3: bool,
    /// Nothing is done before a page needs it.
    pub nothing_ahead: bool,
    /// Those the user reads, the best first (none: Oxide's own).
    pub languages: Vec<String>,
    /// Sites whose pages are treated otherwise ([`crate::cookies::site_of`]).
    pub sites: HashMap<String, SitePolicy>,
}

/// What differs for a site's pages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SitePolicy {
    pub https: Option<HttpsMode>,
    pub cookies: Option<CookiePolicy>,
    pub autoplay: Option<Autoplay>,
    pub notifications: Option<Permit>,
    pub clipboard: Option<Permit>,
}

/// What sound and video a page may start before the user does something in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Autoplay {
    #[default]
    Allow,
    /// Without its sound.
    Muted,
    Block,
}

/// What the user has said to something sites ask for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Permit {
    /// Nothing: a page that wants it has the user asked.
    #[default]
    Ask,
    Allow,
    Block,
}

impl Policy {
    fn https_for(&self, page: &Url) -> HttpsMode {
        self.sites.get(&crate::cookies::site_of(page)).and_then(|s| s.https).unwrap_or(self.https)
    }

    /// What pages of `page`'s site may do with notifications and the clipboard.
    pub fn permits_for(&self, page: &Url) -> (Permit, Permit) {
        let own = self.sites.get(&crate::cookies::site_of(page));
        let of = |site: Option<Permit>, all| site.unwrap_or(all);
        (of(own.and_then(|s| s.notifications), self.notifications), of(own.and_then(|s| s.clipboard), self.clipboard))
    }

    pub fn autoplay_for(&self, page: &Url) -> Autoplay {
        self.sites.get(&crate::cookies::site_of(page)).and_then(|s| s.autoplay).unwrap_or(self.autoplay)
    }

    /// Whether pages of the origin of `url` may keep something, on the page `top`.
    pub fn keeps_data(&self, url: &Url, top: &Url) -> bool {
        let of = |u| self.sites.get(&crate::cookies::site_of(u)).and_then(|s| s.cookies);
        of(url) != Some(CookiePolicy::None) && of(top).unwrap_or(self.cookies) != CookiePolicy::None
    }

    /// Whether what `url` is asked for on the page `top` may go with cookies, and set some.
    fn takes_cookies(&self, url: &Url, top: &Url) -> bool {
        let (page, own) = (crate::cookies::site_of(top), crate::cookies::site_of(url));
        // A site that may have none has none on other sites' pages either.
        if self.sites.get(&own).is_some_and(|s| s.cookies == Some(CookiePolicy::None)) {
            return false;
        }
        match self.sites.get(&page).and_then(|s| s.cookies).unwrap_or(self.cookies) {
            CookiePolicy::All => true,
            CookiePolicy::NoThirdParty => own == page,
            CookiePolicy::None => false,
        }
    }
}

/// `en-US,en;q=0.9,pt;q=0.8` for languages, the best first.
pub fn accept_language<'a>(languages: impl IntoIterator<Item = &'a str>) -> String {
    let mut out = String::new();
    for (i, l) in languages.into_iter().take(9).enumerate() {
        if i == 0 {
            out.push_str(l);
        } else {
            out.push_str(&format!(",{l};q=0.{}", 10 - i));
        }
    }
    out
}

impl NetClient {
    /// Must be called inside a Tokio runtime.
    pub fn new(mode: HttpsMode) -> Self {
        Self::with_storage(mode, None)
    }

    /// Like [`NetClient::new`]; with `profile`, cookies persist in `profile/cookies.db`
    /// and the HTTP cache gets a disk tier in `profile/Cache/http.db`.
    pub fn with_storage(mode: HttpsMode, profile: Option<&std::path::Path>) -> Self {
        let mozilla = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
        Self::trusting(mode, profile, mozilla)
    }

    /// Trusts servers with a certificate of `roots`.
    pub(crate) fn trusting(mode: HttpsMode, profile: Option<&std::path::Path>, roots: rustls::RootCertStore) -> Self {
        let tls = rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()
            .expect("the provider supports the default TLS versions")
            .with_root_certificates(roots.clone())
            .with_no_client_auth();
        let mut http = HttpConnector::new();
        http.enforce_http(false);
        http.set_nodelay(true);
        http.set_connect_timeout(Some(Duration::from_secs(10)));
        let https = hyper_rustls::HttpsConnectorBuilder::new()
            .with_tls_config(tls)
            .https_or_http()
            .enable_http1()
            .enable_http2()
            .wrap_connector(http);
        let answered = Arc::new(Answered::default());
        let ahead = Ahead::new(https.clone(), answered.clone());
        let client = shared(SILENCE).build(ahead.clone());
        let fresh = Client::builder(TokioExecutor::new()).pool_max_idle_per_host(0).build(https);
        Self {
            inner: Arc::new(Inner {
                client,
                fresh,
                answered,
                ahead,
                lanes: Lanes::default(),
                patience: Patience::default(),
                seconds: Seconds::default(),
                http3: Arc::new(Http3::new(roots)),
                coming: Coming::default(),
                cache: Mutex::new(match profile {
                    Some(dir) => HttpCache::with_disk(CACHE_BUDGET, &dir.join("Cache").join("http.db"), DISK_CACHE_BUDGET),
                    None => HttpCache::new(CACHE_BUDGET),
                }),
                preflights: Mutex::default(),
                cookies: Mutex::new(profile.map_or_else(CookieJar::default, |dir| CookieJar::open(&dir.join("cookies.db")))),
                policy: parking_lot::RwLock::new(Arc::new(Policy { https: mode, ..Policy::default() })),
            }),
            observer: None,
            filters: None,
            timeout: TIMEOUT,
            secure: None,
            early: false,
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

    /// The same client, but every address on the way is asked over HTTPS.
    pub fn always_secure(&self) -> Self {
        Self { secure: Some(true), ..self.clone() }
    }

    /// The same client, asking every address the way it says, whatever the user wants for
    /// sites. Only for servers on this computer, which have no certificates.
    pub fn as_written(&self) -> Self {
        Self { secure: Some(false), ..self.clone() }
    }

    /// Tells the observer of a WebSocket that wasn't opened.
    pub(crate) fn report_blocked(&self, url: &Url, by: crate::filter::BlockedBy) {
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
                blocked: Some(by),
            });
        }
    }

    pub fn filters(&self) -> Option<&crate::filter::Filters> {
        self.filters.as_ref()
    }

    /// What of the ad blocker stops a request, if anything. `top` is the page the user is on: without
    /// one, the request is for the page itself, or the browser's own. `document` asks.
    pub(crate) async fn judged(
        &self,
        url: &Url,
        destination: Destination,
        (top, document): (Option<&Url>, Option<&Url>),
        method: &Method,
    ) -> Verdict {
        match (&self.filters, top) {
            (Some(f), Some(top)) => f.judge(url, destination, Some((top, document.unwrap_or(top))), method.as_str()).await,
            (Some(f), None) if destination == Destination::Document => f.judge(url, destination, None, method.as_str()).await,
            _ => Verdict::Passes,
        }
    }

    pub fn https_mode(&self) -> HttpsMode {
        self.inner.policy.read().https
    }

    pub fn policy(&self) -> Arc<Policy> {
        self.inner.policy.read().clone()
    }

    /// What every request from now on is made by, of all clones of this client.
    pub fn set_policy(&self, policy: Policy) {
        self.inner.http3.switch(!policy.no_http3);
        *self.inner.policy.write() = Arc::new(policy);
    }

    pub fn cookie_count(&self) -> usize {
        self.inner.cookies.lock().len()
    }

    /// Does something with the HTTP cache.
    pub fn with_cache<R>(&self, f: impl FnOnce(&mut HttpCache) -> R) -> R {
        f(&mut self.inner.cache.lock())
    }

    /// Finds the address of a host that is about to be asked for something, and connects to it
    /// if `connect`. As for a request: over HTTPS, and not if the ad blocker is against it.
    /// Nothing is sent but what every connection begins with.
    pub async fn prepare(&self, url: &Url, by: &Asker, connect: bool) {
        if self.policy().nothing_ahead {
            return;
        }
        let Ok(url) = self.upgrade(url.clone(), Some(&by.top)).and_then(|u| u.join("/").map_err(|e| NetError::InvalidUrl(e.to_string())))
        else {
            return;
        };
        let judged = self.judged(&url, Destination::Fetch, (Some(&by.top), Some(&by.document)), &Method::GET).await;
        let (Verdict::Passes, Some(host), Ok(uri)) = (judged, url.host_str(), url.as_str().parse::<http::Uri>()) else { return };
        if connect && !self.inner.http3.has(&uri) {
            self.inner.ahead.open(&uri);
        } else if !connect {
            let _ = tokio::net::lookup_host((host.trim_matches(['[', ']']), url.port_or_known_default().unwrap_or(443))).await;
        }
    }

    /// Gets what a page is about to ask for into the cache. What may not be kept isn't taken.
    pub async fn preload(&self, req: Request) {
        if self.policy().nothing_ahead {
            return;
        }
        let Ok(url) = self.upgrade(req.url.clone(), req.top_level.as_ref()) else { return };
        let Some(_on_its_way) = self.inner.coming.begin(cache_key(&url)) else { return };
        let me = Self { early: true, ..self.clone() };
        let Ok(mut r) = me.open(req).await else { return };
        while r.head.kept && !r.head.from_cache && matches!(r.chunk().await, Ok(Some(_))) {}
    }

    /// Clears the HTTP cache (memory and disk).
    pub fn clear_cache(&self) {
        self.inner.cache.lock().clear();
        self.inner.http3.forget();
        self.inner.preflights.lock().clear();
    }

    /// What the server answered when it was asked the same not long ago.
    pub fn preflight(&self, asked: &Asked) -> Option<Allowed> {
        self.inner.preflights.lock().get(asked, Instant::now())
    }

    /// Keeps a server's answer as long as its `Access-Control-Max-Age` (`age`) wants.
    pub fn keep_preflight(&self, asked: Asked, allowed: Allowed, age: Option<&str>) {
        self.inner.preflights.lock().keep(asked, allowed, age, Instant::now());
    }

    pub fn forget_preflight(&self, asked: &Asked) {
        self.inner.preflights.lock().forget(asked);
    }

    /// Clears what the HTTP cache stored at or after `since` (memory and disk).
    pub fn clear_cache_since(&self, since: std::time::SystemTime) {
        self.inner.cache.lock().clear_since(since);
        self.inner.preflights.lock().clear();
    }

    /// Another window has cleared the HTTP cache: this one forgets what it has of it in memory.
    pub fn cache_was_cleared(&self) {
        self.inner.cache.lock().forget();
        self.inner.preflights.lock().clear();
    }

    /// Another window has deleted the cookies, or those set at or after `since`: this one
    /// forgets them, too.
    pub fn cookies_were_cleared(&self, since: Option<std::time::SystemTime>) {
        self.inner.cookies.lock().forget(since);
    }

    /// Removes every cookie (memory and disk).
    pub fn clear_cookies(&self) {
        self.inner.cookies.lock().clear();
    }

    /// Removes the cookies that were set at or after `since` (memory and disk).
    pub fn clear_cookies_since(&self, since: std::time::SystemTime) {
        self.inner.cookies.lock().clear_since(since);
    }

    /// Removes a site's cookies, and those others have within its pages. `elsewhere`: another
    /// window has done so on the disk.
    pub fn clear_cookies_of(&self, site: &str, elsewhere: bool) {
        let mut jar = self.inner.cookies.lock();
        if elsewhere { jar.forget_site(site) } else { jar.clear_site(site) }
    }

    /// `document.cookie` for the document `by` at `url`.
    pub fn document_cookie(&self, url: &Url, by: &Asker) -> String {
        if !self.policy().takes_cookies(url, &by.top) {
            return String::new();
        }
        self.inner.cookies.lock().script_cookies(url, by)
    }

    /// `document.cookie = value` on the document `by` at `url`.
    pub fn set_document_cookie(&self, url: &Url, by: &Asker, value: &str) {
        if self.policy().takes_cookies(url, &by.top) {
            self.inner.cookies.lock().set_from_script(url, by, value);
        }
    }

    /// The `Cookie` header for a request of `by` to `url`.
    pub(crate) fn cookie_header(&self, url: &Url, by: &Asker) -> Option<String> {
        if !self.policy().takes_cookies(url, &by.top) {
            return None;
        }
        self.inner.cookies.lock().header_for(url, &by.top, by.ask(url))
    }

    /// Stores a `Set-Cookie` header of the response to one.
    pub(crate) fn store_cookie(&self, url: &Url, by: &Asker, header: &str) {
        if self.policy().takes_cookies(url, &by.top) {
            self.inner.cookies.lock().set_from_header(url, &by.top, by.ask(url), header);
        }
    }

    /// Whether requests to `url` on the page `top` (`None`: it is the page) are made over
    /// HTTPS whatever they say. All those of a secure page are.
    pub fn is_upgraded(&self, url: &Url, top: Option<&Url>) -> bool {
        if let Some(always) = self.secure {
            return always;
        }
        let policy = self.policy();
        let Some(top) = top else { return policy.https_for(url) != HttpsMode::Permissive };
        // What the user wants for that very site goes first.
        let own = policy.sites.get(&crate::cookies::site_of(url)).and_then(|s| s.https);
        top.scheme() == "https"
            || match own.unwrap_or_else(|| policy.https_for(top)) {
                HttpsMode::HttpsOnly => true,
                HttpsMode::Permissive => false,
                // The page itself had to do without.
                HttpsMode::HttpsFirst => top.scheme() != "http",
            }
    }

    /// Applies the HTTPS policy to a URL before it hits the network.
    pub fn upgrade(&self, mut url: Url, top: Option<&Url>) -> Result<Url, NetError> {
        let mode = if self.is_upgraded(&url, top) { HttpsMode::HttpsOnly } else { HttpsMode::Permissive };
        match url.scheme() {
            "https" => Ok(url),
            "http" => match mode {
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

    /// Sends a request to `url`: over HTTP/3 if there is a connection of that kind, else over TCP.
    async fn send(&self, url: &Url, req: http::Request<Sending>) -> Result<http::Response<Answer>, NetError> {
        let again = req.method().is_safe().then(|| req.clone());
        let mut bad = None;
        let req = match (self.inner.http3.send(req).await, again) {
            // (Some servers offer HTTP/3 and then take no request that comes over it.)
            (Ok(r), Some(again)) if matches!(r.status().as_u16(), 400 | 421) => {
                bad = Some(r);
                again
            }
            (Ok(r), _) => return Ok(r),
            (Err(Failed::Unsent(req)), _) => *req,
            (Err(Failed::Lost(e)), _) => return Err(e),
        };
        let asked = req.uri().clone();
        let r = match (self.send_tcp(req).await, bad) {
            (Ok(r), Some(bad)) if r.status() != bad.status() => {
                tracing::debug!(%url, "refused over HTTP/3 only: it rests for this host");
                self.inner.http3.refuses(&asked);
                r
            }
            (_, Some(bad)) => return Ok(bad),
            (r, None) => r.map_err(|e| classify(url, e))?,
        };
        self.inner.lanes.learn(url, r.version());
        if let Some((_, address)) = ends(r.extensions()) {
            self.inner.http3.learn(&asked, r.headers(), address);
        }
        Ok(r.map(Answer::Tcp))
    }

    /// Sends a request over TCP. A server may end a connection it has kept just as it is used again,
    /// and a busy one now and then resets a new one: what changes nothing is then asked for once more,
    /// on another one.
    async fn send_tcp(
        &self,
        req: http::Request<Sending>,
    ) -> Result<http::Response<hyper::body::Incoming>, hyper_util::client::legacy::Error> {
        let again = req.method().is_safe().then(|| req.clone());
        let ask = async |req| {
            let r = self.inner.client.request(req).await?;
            if let Some(c) = ends(r.extensions()) {
                self.inner.answered.add(c);
            }
            Ok(r)
        };
        let e = match ask(req).await {
            Ok(r) => return Ok(r),
            Err(e) => e,
        };
        if let Some(again) = &again
            && went_silent(&e)
        {
            tracing::debug!(url = %again.uri(), "a connection went silent: asking again");
            return ask(again.clone()).await;
        }
        let (Some(again), Some(c)) = (again.filter(|_| has_ended(&e)), e.connect_info()) else { return Err(e) };
        let mut about = http::Extensions::new();
        c.get_extras(&mut about);
        let kept = ends(&about).is_some_and(|c| self.inner.answered.has(c));
        tracing::debug!(url = %again.uri(), error = %e, kept, "a connection had ended: asking again");
        if !kept {
            // (It has too much to do, perhaps.)
            tokio::time::sleep(RESET_PAUSE).await;
        }
        // (All requests of an HTTP/2 connection end with it, and share the next one. Others may
        // find more connections that have ended.)
        if c.is_negotiated_h2() { ask(again).await } else { self.inner.fresh.request(again).await }
    }

    /// What `first` answers, or what `spare` does on a new connection, sent once `first`
    /// has said nothing for a while. Neither waits for a lane: the silent ones may hold all.
    async fn or_again(
        &self,
        url: &Url,
        first: impl Future<Output = Result<http::Response<Answer>, NetError>>,
        spare: Option<http::Request<Sending>>,
        spared: &mut bool,
    ) -> Result<http::Response<Answer>, NetError> {
        tokio::pin!(first);
        let Some(spare) = spare else { return first.await };
        if let Ok(answer) = tokio::time::timeout(self.inner.patience.headers, &mut first).await {
            return answer;
        }
        // (Others of the server may have both turns just now.)
        let _turn = loop {
            if let Some(turn) = self.inner.seconds.take(url) {
                break turn;
            }
            if let Ok(answer) = tokio::time::timeout(self.inner.patience.headers, &mut first).await {
                return answer;
            }
        };
        tracing::debug!(%url, "no answer yet: asking again, on a new connection");
        *spared = true;
        let second = self.inner.fresh.request(spare);
        tokio::pin!(second);
        // An error page from it doesn't stand for what the first may still bring.
        let brings = |s: StatusCode| s.is_success() || s.is_redirection();
        tokio::select! {
            answer = &mut first => match answer {
                Ok(r) => Ok(r),
                Err(e) => match tokio::time::timeout(self.inner.patience.headers, second).await {
                    Ok(Ok(r)) => Ok(r.map(Answer::Tcp)),
                    _ => Err(e),
                },
            },
            other = &mut second => match other {
                Ok(r) if brings(r.status()) => Ok(r.map(Answer::Tcp)),
                Ok(r) => first.await.or_else(|_| Ok(r.map(Answer::Tcp))),
                Err(_) => first.await,
            },
        }
    }

    /// The whole answer to `req` on a connection of its own, or `None`.
    async fn whole_again(&self, req: http::Request<Sending>, _turn: crate::second::Turn<'_>) -> Option<(http::response::Parts, Bytes)> {
        let (parts, mut body) = self.inner.fresh.request(req).await.ok()?.into_parts();
        let mut buf = BytesMut::new();
        while let Some(frame) = body.frame().await {
            if let Some(data) = frame.ok()?.data_ref() {
                buf.extend_from_slice(data);
                if buf.len() > MAX_BODY {
                    return None;
                }
            }
        }
        // (A file to save is another matter than what it was asked as.)
        (!parts.headers.contains_key(header::CONTENT_DISPOSITION)).then(|| (parts, buf.freeze()))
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
        self.fetch_reported(req, progress, is_file, false).await
    }

    /// A response whose body is taken as it comes ([`Download::chunk`]). As with
    /// [`Self::fetch`] it is decoded, and cached once all of it was taken.
    pub async fn open(&self, req: Request) -> Result<Download, NetError> {
        match self.fetch_reported(req, &|_, _| {}, &|_| true, true).await? {
            Fetched::File(d) => Ok(d),
            Fetched::Page(r) => Ok(Download::whole(r)),
        }
    }

    async fn fetch_reported(
        &self,
        req: Request,
        progress: Progress<'_>,
        is_file: &(dyn Fn(&Response) -> bool + Send + Sync),
        parts_wanted: bool,
    ) -> Result<Fetched, NetError> {
        let asked = self.observer.as_ref().map(|_| (req.method.to_string(), req.url.to_string(), req.destination, Instant::now()));
        let blocked = Mutex::new(None);
        // What is sent takes its time.
        let wait = self.timeout.saturating_add(req.body.as_ref().map_or(Duration::ZERO, Upload::time));
        let queue = Queue::default();
        let work = self.fetch_inner(req, progress, is_file, parts_wanted, &blocked, &queue);
        let mut result = queue.limit(wait, work).await.unwrap_or(Err(NetError::Timeout));
        if let (Some(observer), Some((method, url, destination, started))) = (&self.observer, asked) {
            let ok = result.as_ref().ok().map(|r| match r {
                Fetched::Page(r) => r,
                Fetched::File(d) => &d.head,
            });
            let record = NetRecord {
                method,
                url: ok.map_or(url, |r| r.url.to_string()),
                destination,
                status: ok.map(|r| r.status.as_u16()),
                bytes: ok.map_or(0, |r| r.body.len()),
                started,
                elapsed: started.elapsed(),
                from_cache: ok.is_some_and(|r| r.from_cache),
                error: result.as_ref().err().map(ToString::to_string),
                blocked: blocked.into_inner(),
            };
            match &mut result {
                // It isn't over yet.
                Ok(Fetched::File(d)) if parts_wanted => d.report_to(observer.clone(), record),
                _ => observer(record),
            }
        }
        result
    }

    async fn fetch_inner(
        &self,
        req: Request,
        progress: Progress<'_>,
        is_file: &(dyn Fn(&Response) -> bool + Send + Sync),
        parts_wanted: bool,
        blocked: &Mutex<Option<crate::filter::BlockedBy>>,
        queue: &Queue,
    ) -> Result<Fetched, NetError> {
        let whole = |r: Response| if parts_wanted || is_file(&r) { Fetched::File(Download::whole(r)) } else { Fetched::Page(r) };
        let start = Instant::now();
        let mut url = self.upgrade(req.url.clone(), req.top_level.as_ref())?;
        // Requests we upgraded ourselves: a failure means the site lacks HTTPS.
        let mut upgraded = url.scheme() != req.url.scheme();
        let mut redirects = 0;
        let mut method = req.method.clone();
        let mut body_bytes = req.body.clone();
        let mut extra = req.headers.clone();
        let mut way = req.way.clone();
        // A page of a site without HTTPS, where the user wants it only if there is one: the
        // address to ask again without. (Once: it may answer by leading back.)
        let mut plain: Option<Url> = None;
        let mut fell_back = false;
        // Whether it was asked again because a connection ended in the middle of the answer.
        let mut repeated = false;
        // Whether its one second request has been sent (see `second.rs`).
        let mut spared = false;
        if upgraded {
            plain = Some(req.url.clone());
        }
        'ask: loop {
            // Each address on the way, or a redirect would lead past it.
            match self.judged(&url, req.destination, (req.top_level.as_ref(), req.document.as_ref()), &method).await {
                Verdict::Passes => {}
                Verdict::Without(shorter) => url = shorter,
                Verdict::Blocked(by) => {
                    tracing::debug!(%url, list = %by.list, "blocked");
                    *blocked.lock() = Some(by);
                    return Err(NetError::Blocked);
                }
            }
            let by = req.asked_by.clone();
            let page = req.top_level.is_none() && method.is_safe();
            let (top, ask) = match req.top_level.clone() {
                Some(top) => {
                    let ask = Asker { site: by.unwrap_or_default(), ..Asker::page(&top) }.ask(&url);
                    (top, ask)
                }
                None => (url.clone(), Ask::for_tab(by.as_deref(), &url, !method.is_safe())),
            };
            let ask = ask.led_by(&way, &url, page);
            let key = cache_key(&url);
            // The request's headers, built before the cache lookup so `Vary` can see them.
            let mut outgoing = http::HeaderMap::new();
            outgoing.insert(header::USER_AGENT, http::HeaderValue::from_static(USER_AGENT));
            outgoing.insert(header::ACCEPT, http::HeaderValue::from_static(req.destination.accept()));
            let policy = self.policy();
            let languages =
                http::HeaderValue::from_str(&accept_language(policy.languages.iter().map(String::as_str))).ok().filter(|v| !v.is_empty());
            outgoing.insert(header::ACCEPT_LANGUAGE, languages.unwrap_or(http::HeaderValue::from_static("en-US,en;q=0.9")));
            let cookies = req.credentials && policy.takes_cookies(&url, &top);
            outgoing.insert(header::ACCEPT_ENCODING, http::HeaderValue::from_static("gzip, deflate, br, zstd"));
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
            if let Some(from) = req.document.as_ref().and_then(|d| req.referrer.header(d, &url))
                && let Ok(value) = http::HeaderValue::from_str(&from)
            {
                outgoing.insert(header::REFERER, value);
            }
            let is_range = outgoing.contains_key(header::RANGE);
            if is_range || req.destination == Destination::Download {
                // Byte ranges must match uncompressed file offsets, and aren't keyed in the cache.
                outgoing.insert(header::ACCEPT_ENCODING, http::HeaderValue::from_static("identity"));
            }
            if cookies
                && let Some(c) = self.inner.cookies.lock().header_for(&url, &top, ask)
                && let Ok(value) = http::HeaderValue::from_str(&c)
            {
                outgoing.insert(header::COOKIE, value);
            }
            match req.cache {
                CacheUse::NoStore | CacheUse::Reload => {
                    for name in [header::PRAGMA, header::CACHE_CONTROL] {
                        outgoing.entry(name).or_insert(http::HeaderValue::from_static("no-cache"));
                    }
                }
                CacheUse::NoCache => {
                    outgoing.entry(header::CACHE_CONTROL).or_insert(http::HeaderValue::from_static("max-age=0"));
                }
                CacheUse::Default | CacheUse::Force | CacheUse::Only => {}
            }
            // Only non-range GET is cached; other methods and byte-range requests hit the network.
            let looks = method == Method::GET && !is_range && !matches!(req.cache, CacheUse::NoStore | CacheUse::Reload);
            // What was asked for ahead is waited for, or it would come twice.
            if looks
                && !self.early
                && req.cache == CacheUse::Default
                && let Some(coming) = self.inner.coming.find(&key)
            {
                coming.await;
            }
            let cached = if looks { self.inner.cache.lock().get_for(&key, &outgoing) } else { None };
            let any_age = matches!(req.cache, CacheUse::Force | CacheUse::Only);
            if cached.is_none() && req.cache == CacheUse::Only {
                return Err(NetError::Http("it isn't in the cache".into()));
            }
            if let Some(c) = &cached
                && (any_age
                    || c.is_fresh(Instant::now())
                        && req.cache == CacheUse::Default
                        // Then only the server's word counts (RFC 9111 §5.2.1.4).
                        && outgoing.get(header::CACHE_CONTROL).is_none_or(|v| v != "no-cache"))
            {
                progress(c.body.len() as u64, Some(c.body.len() as u64));
                return Ok(whole(Response {
                    url,
                    status: StatusCode::from_u16(c.status).unwrap_or(StatusCode::OK),
                    headers: c.headers.clone(),
                    body: c.body.clone(),
                    from_cache: true,
                    kept: true,
                    redirects,
                    way: way.clone(),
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
            let http_req = builder.body(body_bytes.clone().unwrap_or_default().send()).map_err(|e| NetError::InvalidUrl(e.to_string()))?;
            // (Kept until the answer is here. One that is taken bit by bit holds up nobody.)
            let _lane = self.inner.lanes.enter(&url, queue).await;
            // Whether a second request may be sent where this one is silent.
            let spares = method == Method::GET
                && !is_range
                && !parts_wanted
                && matches!(req.destination, Destination::Document | Destination::Style | Destination::Script);
            let again = http_req.clone();
            let asked = self.send(&url, http_req);
            // A site without HTTPS may not even say so: it has less time where there is another way.
            let first = plain.is_some()
                && self.secure != Some(true)
                && !fell_back
                && req.top_level.is_none()
                && method.is_safe()
                && policy.https_for(&url) == HttpsMode::HttpsFirst;
            let answer = if first {
                match tokio::time::timeout(HTTPS_FIRST_WAIT, asked).await {
                    Ok(a) => a,
                    Err(_) => Err(NetError::Timeout),
                }
            } else {
                // A style sheet or a script the server says nothing about is asked for again.
                let spare =
                    (spares && !spared && matches!(req.destination, Destination::Style | Destination::Script)).then(|| again.clone());
                self.or_again(&url, asked, spare, &mut spared).await
            };
            let resp = match answer {
                Ok(r) => r,
                Err(NetError::Connect(_) | NetError::Tls(_) | NetError::Http(_) | NetError::Timeout) if upgraded && first => {
                    tracing::info!(%url, "no HTTPS: asking without");
                    (fell_back, upgraded) = (true, false);
                    url = plain.take().unwrap_or(url);
                    continue;
                }
                Err(NetError::Connect(_) | NetError::Tls(_) | NetError::Http(_)) if upgraded => {
                    return Err(NetError::HttpsOnly(url.host_str().unwrap_or_default().to_string()));
                }
                Err(e) => return Err(e),
            };
            let (mut parts, mut body) = resp.into_parts();

            for v in parts.headers.get_all(header::SET_COOKIE).iter().filter(|_| cookies) {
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
                    way.push(url.clone());
                    // 303 always, and 301/302 for POST, continue as a body-less GET
                    // (Fetch §4.4); 307/308 keep the method and body.
                    let s = parts.status.as_u16();
                    if s == 303 && method != Method::HEAD || (matches!(s, 301 | 302) && method == Method::POST) {
                        method = Method::GET;
                        body_bytes = None;
                        extra.retain(|(k, _)| !k.to_ascii_lowercase().starts_with("content-"));
                    }
                    // (A site that has just shown that it has no HTTPS isn't asked for it again.)
                    let same = fell_back && next.host_str() == url.host_str() && next.scheme() == "http";
                    upgraded = next.scheme() == "http" && !same && self.is_upgraded(&next, req.top_level.as_ref());
                    plain = upgraded.then(|| next.clone());
                    // Another site may have it, or may not.
                    fell_back = same;
                    url = if same { next } else { self.upgrade(next, req.top_level.as_ref())? };
                    continue;
                }
            }

            if parts.status == StatusCode::NOT_MODIFIED
                && let Some(c) = cached
            {
                self.inner.cache.lock().refresh_for(&key, &parts.headers, &outgoing);
                progress(c.body.len() as u64, Some(c.body.len() as u64));
                return Ok(whole(Response {
                    url,
                    status: StatusCode::OK,
                    headers: c.headers,
                    body: c.body,
                    from_cache: true,
                    kept: true,
                    redirects,
                    way: way.clone(),
                    version: parts.version,
                    elapsed: start.elapsed(),
                }));
            }

            let mut head = Response {
                url: url.clone(),
                status: parts.status,
                headers: parts.headers.clone(),
                body: Bytes::new(),
                from_cache: false,
                kept: false,
                redirects,
                way: way.clone(),
                version: parts.version,
                elapsed: start.elapsed(),
            };
            let keeps = method == Method::GET && !is_range && !redirect && req.cache != CacheUse::NoStore;
            if parts_wanted {
                let keeps = keeps && crate::cache::may_keep(parts.status.as_u16(), &parts.headers, &outgoing).is_some();
                head.kept = keeps;
                let keep = keeps.then(|| {
                    let (inner, status) = (self.inner.clone(), parts.status.as_u16());
                    let keep = move |headers: &HeaderMap, body: &Bytes| {
                        inner.cache.lock().store_for(&key, status, headers, body, &outgoing);
                    };
                    Box::new(keep) as Keep
                });
                return Ok(Fetched::File(Download::in_parts(head, body, keep)));
            }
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
            // The second request, once the first has gone silent, and what it brought.
            let mut instead = None;
            type Whole<'a> = std::pin::Pin<Box<dyn Future<Output = Option<(http::response::Parts, Bytes)>> + Send + 'a>>;
            let mut second: Option<Whole<'_>> = None;
            // A second answer that may be another page than the first, which is kept waiting.
            let mut held: Option<(http::response::Parts, Bytes)> = None;
            // (What a first answer set would be mixed up with what a second one sets.)
            let may_spare = spares && !parts.headers.contains_key(header::SET_COOKIE);
            loop {
                let frame = if let Some(coming) = &mut second {
                    tokio::select! {
                        frame = body.frame() => frame,
                        whole = coming => {
                            second = None;
                            let Some((head, bytes)) = whole.filter(|(head, _)| same_answer(&parts, head)) else { continue };
                            // A page may be a link that works once: what doesn't begin as the
                            // first did counts only if the first says nothing more for long.
                            if req.destination != Destination::Document || surely_the_same(&parts, &head, &buf, &bytes) {
                                instead = Some((head, bytes));
                                break;
                            }
                            held = Some((head, bytes));
                            continue;
                        }
                    }
                } else if held.is_some() {
                    match tokio::time::timeout(self.inner.patience.body * 4, body.frame()).await {
                        Ok(frame) => frame,
                        Err(_) => {
                            instead = held.take();
                            break;
                        }
                    }
                } else if may_spare && !spared {
                    match tokio::time::timeout(self.inner.patience.body, body.frame()).await {
                        Ok(frame) => frame,
                        Err(_) => {
                            // (No turn: it is tried again after another silence.)
                            if let Some(turn) = self.inner.seconds.take(&url) {
                                tracing::debug!(%url, "silent in the middle: asking again, on a new connection");
                                spared = true;
                                second = Some(Box::pin(self.whole_again(again.clone(), turn)) as Whole<'_>);
                            }
                            continue;
                        }
                    }
                } else {
                    body.frame().await
                };
                let Some(frame) = frame else { break };
                let frame = match frame {
                    Ok(f) => f,
                    Err(e) => {
                        // (Not for long: it may be as dead as the first.)
                        if let Some(coming) = second.take()
                            && let Ok(Some((head, bytes))) = tokio::time::timeout(self.inner.patience.body, coming).await
                            && same_answer(&parts, &head)
                        {
                            held = Some((head, bytes));
                        }
                        if held.is_some() {
                            instead = held.take();
                            break;
                        }
                        // Nobody has seen any of it yet.
                        if method.is_safe() && !repeated {
                            tracing::debug!(%url, error = %e, "a connection ended in the middle: asking again");
                            repeated = true;
                            continue 'ask;
                        }
                        return Err(e);
                    }
                };
                if let Some(data) = frame.data_ref() {
                    buf.extend_from_slice(data);
                    if buf.len() > MAX_BODY {
                        return Err(NetError::BodyTooLarge);
                    }
                    progress(buf.len() as u64, total);
                }
            }
            drop(second);
            let mut body = match instead {
                // Always the whole of one, never two halves put together.
                Some((head, bytes)) => {
                    for v in head.headers.get_all(header::SET_COOKIE).iter().filter(|_| cookies) {
                        if let Ok(s) = v.to_str() {
                            self.inner.cookies.lock().set_from_header(&url, &top, ask, s);
                        }
                    }
                    parts = head;
                    progress(bytes.len() as u64, Some(bytes.len() as u64));
                    bytes
                }
                None => buf.freeze(),
            };
            // Decode (possibly stacked) content codings, last applied first.
            if let Some(enc) = parts.headers.get(header::CONTENT_ENCODING).and_then(|v| v.to_str().ok()).map(str::to_string) {
                for coding in enc.split(',').rev() {
                    body = decode_body(coding, body)?;
                }
                parts.headers.remove(header::CONTENT_ENCODING);
                parts.headers.remove(header::CONTENT_LENGTH);
            }
            let kept = keeps && self.inner.cache.lock().store_for(&key, parts.status.as_u16(), &parts.headers, &body, &outgoing);
            tracing::debug!(
                url = %url,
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
                kept,
                redirects,
                way: way.clone(),
                version: parts.version,
                elapsed: start.elapsed(),
            }));
        }
    }
}

/// Whether a second answer is surely the page whose beginning `begun` is: it has its strong
/// `ETag`, or it is as long and begins with what has come of the first.
fn surely_the_same(first: &http::response::Parts, second: &http::response::Parts, begun: &[u8], whole: &[u8]) -> bool {
    let same = |name| first.headers.get(&name).filter(|v| second.headers.get(&name) == Some(*v));
    same(header::ETAG).is_some_and(|tag| !tag.as_bytes().starts_with(b"W/"))
        || !begun.is_empty() && same(header::CONTENT_LENGTH).is_some() && whole.starts_with(begun)
}

/// Whether a second answer can stand for the first.
fn same_answer(first: &http::response::Parts, second: &http::response::Parts) -> bool {
    let same = |name| first.headers.get(&name) == second.headers.get(&name);
    first.status == second.status && same(header::CONTENT_TYPE) && same(header::CONTENT_ENCODING)
}

fn cache_key(url: &Url) -> String {
    let mut u = url.clone();
    u.set_fragment(None);
    u.into()
}

/// A client that keeps its connections for the requests that follow.
fn shared(silence: (Duration, Duration)) -> hyper_util::client::legacy::Builder {
    let mut b = Client::builder(TokioExecutor::new());
    b.timer(hyper_util::rt::TokioTimer::new()).http2_keep_alive_interval(silence.0).http2_keep_alive_timeout(silence.1);
    b.pool_idle_timeout(Duration::from_secs(90)).pool_max_idle_per_host(8);
    b
}

/// Whether a connection was given up because it didn't answer (`SILENCE`).
fn went_silent(e: &hyper_util::client::legacy::Error) -> bool {
    std::error::Error::source(e).and_then(|s| s.downcast_ref::<hyper::Error>()).is_some_and(hyper::Error::is_timeout)
}

/// Whether a request failed because its connection ended, not for what was said on it.
fn has_ended(e: &hyper_util::client::legacy::Error) -> bool {
    let e = std::error::Error::source(e).and_then(|s| s.downcast_ref::<hyper::Error>());
    e.is_some_and(|e| !e.is_parse() && !e.is_user() && !e.is_timeout())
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
        let z = ruzstd::encoding::compress_to_vec(&text[..], ruzstd::encoding::CompressionLevel::Fastest);
        assert_eq!(&decode_body("zstd", Bytes::from(z)).unwrap()[..], &text[..]);
        assert!(decode_body("zstd", Bytes::from_static(b"not zstd")).is_err());
        // More than a body may be, in some kilobytes.
        let mut many = vec![0x28, 0xb5, 0x2f, 0xfd, 0, 13 << 3];
        (0..1000).for_each(|_| many.extend([2, 0, 16, 0]));
        assert!(matches!(decode_body("zstd", Bytes::from(many)), Err(NetError::BodyTooLarge)));
    }

    /// All, a page and a site of their own: which of them counts.
    #[tokio::test]
    async fn https_goes_by_the_page_and_by_the_site() {
        let u = |s: &str| Url::parse(s).unwrap();
        let of = |https, site: &str, own| Policy {
            https,
            sites: [(site.to_string(), SitePolicy { https: Some(own), ..Default::default() })].into(),
            ..Default::default()
        };
        let net = NetClient::new(HttpsMode::HttpsOnly);
        let (old, bank) = (u("http://old.test/"), u("http://www.bank.test/a"));
        assert!(net.is_upgraded(&bank, None) && net.is_upgraded(&bank, Some(&old)));
        net.set_policy(of(HttpsMode::HttpsOnly, "old.test", HttpsMode::Permissive));
        assert!(!net.is_upgraded(&old, None) && !net.is_upgraded(&bank, Some(&old)) && net.is_upgraded(&bank, None));
        assert!(net.is_upgraded(&old, Some(&u("https://a.test/"))), "never on a secure page");
        net.set_policy(of(HttpsMode::Permissive, "bank.test", HttpsMode::HttpsOnly));
        assert!(net.is_upgraded(&bank, Some(&old)) && !net.is_upgraded(&u("http://x.test/"), Some(&old)));
        net.set_policy(of(HttpsMode::HttpsFirst, "bank.test", HttpsMode::HttpsOnly));
        assert!(!net.is_upgraded(&u("http://old.test/a.css"), Some(&old)), "a page without HTTPS has its files");
        assert!(net.is_upgraded(&bank, Some(&old)) && net.is_upgraded(&old, None));
    }

    /// A site without cookies has none on others' pages, and a page without them has none at all.
    #[test]
    fn a_block_of_either_site_counts() {
        let u = |s: &str| Url::parse(s).unwrap();
        let (news, tracker) = (u("https://www.news.test/"), u("https://t.tracker.test/x"));
        let of = |site: &str, c| Policy {
            sites: [(site.to_string(), SitePolicy { cookies: Some(c), ..Default::default() })].into(),
            ..Default::default()
        };
        assert!(Policy::default().takes_cookies(&tracker, &news));
        let p = of("tracker.test", CookiePolicy::None);
        assert!(!p.takes_cookies(&tracker, &news) && !p.takes_cookies(&tracker, &tracker) && p.takes_cookies(&news, &news));
        let p = of("news.test", CookiePolicy::None);
        assert!(!p.takes_cookies(&tracker, &news) && !p.takes_cookies(&news, &news) && p.takes_cookies(&tracker, &tracker));
        let p = Policy { cookies: CookiePolicy::None, ..of("tracker.test", CookiePolicy::All) };
        assert!(!p.takes_cookies(&tracker, &news), "what a site may on its own pages it may not on others'");
    }

    /// A site gets its `SameSite` cookies only if no other site was asked on the way.
    #[tokio::test]
    async fn redirects_over_other_sites_take_no_strict_cookies() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = server.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut c, _)) = server.accept().await {
                tokio::spawn(async move {
                    let mut buf = [0; 2048];
                    let n = c.read(&mut buf).await.unwrap_or(0);
                    let asked = String::from_utf8_lossy(&buf[..n]).to_lowercase();
                    // `/to/localhost/to/127.0.0.1/end` goes that way; the end says what cookies came.
                    let path = asked.split(' ').nth(1).unwrap_or_default().to_string();
                    let answer = match path.strip_prefix("/to/").and_then(|p| p.split_once('/')) {
                        Some((host, rest)) => format!(
                            "HTTP/1.1 302 x\r\nLocation: http://{host}:{port}/{rest}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        ),
                        None => {
                            let got = asked.lines().find_map(|l| l.strip_prefix("cookie: ")).unwrap_or("none");
                            format!(
                                "HTTP/1.1 200 OK\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{got}",
                                got.len()
                            )
                        }
                    };
                    let _ = c.write_all(answer.as_bytes()).await;
                });
            }
        });
        let net = NetClient::new(HttpsMode::Permissive);
        let at = |path: &str| Url::parse(&format!("http://127.0.0.1:{port}/{path}")).unwrap();
        let page = Asker::page(&at(""));
        for c in ["strict=1; SameSite=Strict; Path=/", "lax=1; SameSite=Lax; Path=/", "unsaid=1; Path=/"] {
            net.store_cookie(&at(""), &page, c);
        }
        let get = async |r: Request| net.fetch(r, &|_, _| {}).await.unwrap().text();
        let part = |path: &str| Request::subresource(at(path), Destination::Image, &page);
        let all = "strict=1; lax=1; unsaid=1";
        for (path, tab, img) in
            [("end", all, all), ("to/127.0.0.1/end", all, all), ("to/localhost/to/127.0.0.1/end", "lax=1; unsaid=1", "unsaid=1")]
        {
            assert_eq!(get(Request::document(at(path))).await, tab, "{path}");
            assert_eq!(get(part(path)).await, img, "{path}");
        }
        // One who follows redirects itself says which way it came.
        let mut r = part("end");
        r.way = vec![Url::parse("http://localhost/").unwrap()];
        assert_eq!(get(r).await, "unsaid=1");
    }

    /// Without HTTPS a page comes all the same, also from the next server it leads to.
    #[tokio::test]
    async fn https_first_does_without() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = server.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut c, _)) = server.accept().await {
                tokio::spawn(async move {
                    let mut buf = [0; 2048];
                    let n = c.read(&mut buf).await.unwrap_or(0);
                    let at = String::from_utf8_lossy(&buf[..n]).into_owned();
                    let answer = if at.starts_with("GET /go") {
                        format!("HTTP/1.1 302 x\r\nLocation: http://localhost:{port}/end\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    } else {
                        "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok".into()
                    };
                    let _ = c.write_all(answer.as_bytes()).await;
                });
            }
        });
        let net = NetClient::new(HttpsMode::HttpsFirst);
        let url = Url::parse(&format!("http://127.0.0.1:{port}/go")).unwrap();
        let r = net.fetch(Request::document(url), &|_, _| {}).await.unwrap();
        assert_eq!((r.url.scheme(), r.url.path(), &r.body[..]), ("http", "/end", &b"ok"[..]));
        // What has to be secure doesn't do without, on no hop.
        let url = Url::parse(&format!("http://127.0.0.1:{port}/end")).unwrap();
        for mode in [HttpsMode::HttpsFirst, HttpsMode::Permissive] {
            let net = NetClient::new(mode).always_secure();
            assert!(net.is_upgraded(&url, None) && net.fetch(Request::document(url.clone()), &|_, _| {}).await.is_err());
        }
    }

    /// What scripts fetch: in parts as they come, without its coding, and into the cache once
    /// all of it was taken.
    #[tokio::test]
    async fn responses_can_be_taken_in_parts() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = server.local_addr().unwrap().port();
        let asked = Arc::new(Mutex::new(Vec::new()));
        let log = asked.clone();
        let go = Arc::new(tokio::sync::Notify::new());
        let next = go.clone();
        tokio::spawn(async move {
            while let Ok((mut c, _)) = server.accept().await {
                let (log, next) = (log.clone(), next.clone());
                tokio::spawn(async move {
                    let mut buf = [0; 2048];
                    let got = c.read(&mut buf).await.unwrap_or(0);
                    let head = String::from_utf8_lossy(&buf[..got]).to_ascii_lowercase();
                    let line = head.split(" http").next().unwrap_or_default().to_string();
                    log.lock().push(format!("{line}{}", if head.contains("if-none-match") { " again" } else { "" }));
                    if head.contains("if-none-match") {
                        let _ = c.write_all(b"HTTP/1.1 304 Same\r\nConnection: close\r\n\r\n").await;
                        return;
                    }
                    let (more, parts) = if line.ends_with("/gz") {
                        let mut z = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
                        std::io::Write::write_all(&mut z, b"one two").unwrap();
                        let z = z.finish().unwrap();
                        ("Content-Encoding: gzip\r\n", [z[..9].to_vec(), z[9..].to_vec()])
                    } else {
                        ("", [b"one ".to_vec(), b"two".to_vec()])
                    };
                    let length = parts[0].len() + parts[1].len();
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nCache-Control: max-age=60\r\nETag: \"1\"\r\nConnection: close\r\n{more}Content-Length: {length}\r\n\r\n"
                    );
                    let _ = c.write_all(head.as_bytes()).await;
                    if line.starts_with("head") {
                        return;
                    }
                    let _ = c.write_all(&parts[0]).await;
                    if line.ends_with("/slow") {
                        next.notified().await;
                    }
                    let _ = c.write_all(&parts[1]).await;
                });
            }
        });
        let net = NetClient::new(HttpsMode::Permissive);
        let at = |path: &str| Request::document(Url::parse(&format!("http://127.0.0.1:{port}/{path}")).unwrap());
        let how = |path: &str, cache| Request { cache, ..at(path) };
        let log = || std::mem::take(&mut *asked.lock());
        let all = async |r: Request| -> Result<String, NetError> {
            let mut d = net.open(r).await?;
            let mut out = Vec::new();
            while let Some(b) = d.chunk().await? {
                out.extend_from_slice(&b);
            }
            Ok(String::from_utf8(out).unwrap())
        };
        // The first part is there before the server has sent the second.
        let mut d = net.open(at("slow")).await.unwrap();
        assert_eq!(d.chunk().await.unwrap().as_deref(), Some(&b"one "[..]));
        // Who stops there has cached nothing.
        drop(d);
        go.notify_one();
        assert!(all(how("slow", CacheUse::Only)).await.is_err());
        go.notify_one();
        assert_eq!(all(at("slow")).await.unwrap(), "one two");
        assert_eq!(all(at("slow")).await.unwrap(), "one two");
        assert_eq!(log(), ["get /slow", "get /slow"], "the last came from the cache");
        assert_eq!(all(at("gz")).await.unwrap(), "one two");
        assert_eq!(&net.fetch(at("gz"), &|_, _| {}).await.unwrap().body[..], b"one two");
        assert_eq!(log().len(), 1);
        // How the cache is used is up to who asks.
        assert_eq!(all(how("gz", CacheUse::NoCache)).await.unwrap(), "one two");
        assert_eq!(log(), ["get /gz again"]);
        for (cache, asks) in [(CacheUse::Reload, 1), (CacheUse::NoStore, 1), (CacheUse::Force, 0), (CacheUse::Only, 0)] {
            assert_eq!(all(how("gz", cache)).await.unwrap(), "one two");
            assert_eq!(log().len(), asks, "{cache:?}");
        }
        assert_eq!(all(how("new", CacheUse::NoStore)).await.unwrap(), "one two");
        assert!(all(how("new", CacheUse::Only)).await.is_err());
        // An answer without a body isn't the file.
        assert_eq!(all(Request { method: Method::HEAD, ..at("head") }).await.unwrap(), "");
        assert!(all(how("head", CacheUse::Only)).await.is_err());
    }

    /// A server that ends the connections it kept as they are used again.
    #[tokio::test]
    async fn a_kept_connection_that_ended_is_no_failure() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = server.local_addr().unwrap().port();
        let asked = Arc::new(Mutex::new(Vec::new()));
        let log = asked.clone();
        tokio::spawn(async move {
            while let Ok((mut c, _)) = server.accept().await {
                let log = log.clone();
                tokio::spawn(async move {
                    for n in 0.. {
                        let mut buf = [0; 2048];
                        let got = c.read(&mut buf).await.unwrap_or(0);
                        if got == 0 {
                            return;
                        }
                        let line = String::from_utf8_lossy(&buf[..got]).split(" HTTP").next().unwrap_or_default().to_string();
                        log.lock().push(line.clone());
                        // It has read the request, and says nothing.
                        if n > 0 || line.ends_with("/never") {
                            return;
                        }
                        let _ = c.write_all(b"HTTP/1.1 200 OK\r\nCache-Control: no-store\r\nContent-Length: 2\r\n\r\nok").await;
                    }
                });
            }
        });
        let net = NetClient::new(HttpsMode::Permissive);
        let at = |path: &str| Request::document(Url::parse(&format!("http://127.0.0.1:{port}/{path}")).unwrap());
        let ask = async |r: Request| {
            let ok = net.fetch(r, &|_, _| {}).await.is_ok_and(|r| &r.body[..] == b"ok");
            // The connection goes back to the others.
            tokio::time::sleep(Duration::from_millis(50)).await;
            (ok, std::mem::take(&mut *asked.lock()).len())
        };
        let post = |path: &str| at(path).with_body(Method::POST, Some(Bytes::from_static(b"x").into()), Some("text/plain"));
        assert_eq!(ask(at("a")).await, (true, 1));
        assert_eq!(ask(at("b")).await, (true, 2), "asked again");
        assert_eq!(ask(at("c")).await, (true, 1), "the one that ended isn't used");
        assert_eq!(ask(post("d")).await, (false, 1), "what may change something is never sent twice");
        assert_eq!(ask(at("never")).await, (false, 2), "a new connection has that excuse once");
        assert_eq!(ask(post("never")).await, (false, 1));
    }

    /// Over HTTP/1.1 nothing asks a connection whether it lives: a second request does.
    #[tokio::test]
    async fn a_request_a_server_is_silent_about_is_sent_a_second_time() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = server.local_addr().unwrap().port();
        let asked = Arc::new(Mutex::new(HashMap::<String, usize>::new()));
        let log = asked.clone();
        tokio::spawn(async move {
            while let Ok((mut c, _)) = server.accept().await {
                let log = log.clone();
                tokio::spawn(async move {
                    let mut buf = [0; 2048];
                    let got = c.read(&mut buf).await.unwrap_or(0);
                    let line = String::from_utf8_lossy(&buf[..got]).split(" HTTP").next().unwrap_or_default().to_string();
                    let path = line.split(' ').nth(1).unwrap_or_default().to_string();
                    let n = {
                        let mut log = log.lock();
                        let n = log.entry(path.clone()).or_default();
                        *n += 1;
                        *n
                    };
                    let head = b"HTTP/1.1 200 OK\r\nCache-Control: no-store\r\nConnection: close\r\nContent-Length: 4\r\n\r\n";
                    let quiet = tokio::time::sleep(Duration::from_secs(30));
                    match (path.as_str(), n) {
                        ("/never", _) | ("/quiet" | "/page" | "/busy", 1) => {
                            if path == "/busy" {
                                tokio::time::sleep(Duration::from_millis(900)).await;
                                let _ = c.write_all(head).await;
                                let _ = c.write_all(b"full").await;
                            } else {
                                quiet.await;
                            }
                        }
                        // The second is told to go away.
                        ("/busy", _) => {
                            let _ = c.write_all(b"HTTP/1.1 503 No\r\nConnection: close\r\nContent-Length: 0\r\n\r\n").await;
                        }
                        // Only headers, and the rest after a while.
                        ("/headers", 1) => {
                            let _ = c.write_all(head).await;
                            tokio::time::sleep(Duration::from_millis(900)).await;
                            let _ = c.write_all(b"late").await;
                        }
                        // Another page than the one that was being sent.
                        ("/other", 1) => {
                            let _ = c.write_all(head).await;
                            let _ = c.write_all(b"ha").await;
                            tokio::time::sleep(Duration::from_millis(900)).await;
                            let _ = c.write_all(b"lf").await;
                        }
                        ("/half", 1) => {
                            let _ = c.write_all(head).await;
                            let _ = c.write_all(b"ha").await;
                            quiet.await;
                        }
                        ("/broken", 1) => {
                            let _ = c.write_all(head).await;
                            let _ = c.write_all(b"br").await;
                        }
                        ("/slow", _) => {
                            let _ = c.write_all(head).await;
                            for part in [b"s", b"l", b"o", b"w"] {
                                tokio::time::sleep(Duration::from_millis(100)).await;
                                let _ = c.write_all(part).await;
                            }
                        }
                        _ => {
                            let _ = c.write_all(head).await;
                            let _ = c.write_all(b"full").await;
                        }
                    }
                });
            }
        });
        let mut net = NetClient::new(HttpsMode::Permissive);
        let short = Duration::from_millis(400);
        Arc::get_mut(&mut net.inner).unwrap().patience = Patience { body: short, headers: short };
        net.timeout = Duration::from_secs(3);
        let url = |path: &str| Url::parse(&format!("http://127.0.0.1:{port}{path}")).unwrap();
        let document = |path: &str| Request::document(url(path));
        let style = |path: &str| Request::subresource(url(path), Destination::Style, &Asker::page(&url("/")));
        let ask = async |r: Request| {
            let path = r.url.path().to_string();
            let body = net.fetch(r, &|_, _| {}).await.ok().map(|r| String::from_utf8_lossy(&r.body).into_owned());
            let n = asked.lock().remove(&path).unwrap_or_default();
            (body, n)
        };
        let full = Some("full".to_string());
        assert_eq!(ask(document("/half")).await, (full.clone(), 2), "in the middle of the body");
        assert_eq!(ask(document("/slow")).await, (Some("slow".into()), 1), "one that is slow lives");
        assert_eq!(ask(document("/broken")).await, (full.clone(), 2), "a body that broke off");
        assert_eq!(ask(style("/quiet")).await, (full.clone(), 2), "a style sheet nothing came of");
        assert_eq!(ask(document("/page")).await, (None, 1), "a page may be a link that works once");
        assert_eq!(ask(style("/busy")).await, (full.clone(), 2), "the second's refusal doesn't count");
        assert_eq!(ask(document("/other")).await, (Some("half".into()), 2), "another page doesn't replace the first");
        assert_eq!(ask(document("/headers")).await, (Some("late".into()), 2), "nor one whose beginning isn't known");
        let post = document("/half").with_body(Method::POST, Some(Bytes::from_static(b"x").into()), Some("text/plain"));
        assert_eq!(ask(post).await, (None, 1), "what may change something is never sent twice");
        assert_eq!(ask(style("/never")).await, (None, 2), "no third");
    }

    /// A server whose first HTTP/2 connection goes silent: with the network cable cut, so to
    /// speak, before the answer or in the middle of it.
    #[tokio::test]
    async fn a_silent_connection_is_given_up_and_its_page_asked_for_again() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        const HEADERS: &[u8] = &[0, 0, 1, 1, 4, 0, 0, 0, 1, 0x88]; // (`:status: 200`)
        let ask = async |method: Method, says_something: bool| {
            let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = server.local_addr().unwrap().port();
            let connections = Arc::new(Mutex::new(0));
            let count = connections.clone();
            let task = tokio::spawn(async move {
                let mut open = Vec::new();
                while let Ok((mut c, _)) = server.accept().await {
                    let first = std::mem::replace(&mut *count.lock(), 1) == 0;
                    if !first {
                        *count.lock() = 2;
                    }
                    let mut head = [0; 9];
                    let mut preface = [0; 24];
                    c.read_exact(&mut preface).await.unwrap();
                    c.write_all(&[0, 0, 0, 4, 0, 0, 0, 0, 0]).await.unwrap();
                    // Until its request is there (frame type 1).
                    loop {
                        c.read_exact(&mut head).await.unwrap();
                        let mut rest = vec![0; usize::from(head[1]) << 8 | usize::from(head[2])];
                        c.read_exact(&mut rest).await.unwrap();
                        if head[3] == 1 {
                            break;
                        }
                    }
                    if !first || says_something {
                        c.write_all(HEADERS).await.unwrap();
                        c.write_all(&[0, 0, 2, 0, u8::from(!first), 0, 0, 0, 1, b'o', b'k']).await.unwrap();
                    }
                    open.push(c);
                }
            });
            let mut net = NetClient::new(HttpsMode::Permissive);
            let https = hyper_rustls::HttpsConnectorBuilder::new()
                .with_provider_and_webpki_roots(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
                .unwrap()
                .https_or_http()
                .enable_http1()
                .build();
            let second = Duration::from_secs(1);
            Arc::get_mut(&mut net.inner).unwrap().client =
                shared((second, second)).http2_only(true).build(Ahead::new(https, Arc::default()));
            let mut req = Request::document(Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap());
            if method == Method::POST {
                req = req.with_body(method, Some(Bytes::from_static(b"x").into()), Some("text/plain"));
            }
            let ok = net.fetch(req, &|_, _| {}).await.is_ok_and(|r| &r.body[..] == b"ok");
            task.abort();
            let n = *connections.lock();
            (ok, n)
        };
        assert_eq!(ask(Method::GET, true).await, (true, 2), "in the middle");
        assert_eq!(ask(Method::GET, false).await, (true, 2), "before the answer");
        assert_eq!(ask(Method::POST, false).await, (false, 1), "what may change something is never sent twice");
        assert_eq!(ask(Method::POST, true).await, (false, 1));
    }

    #[test]
    fn servers_hear_only_of_pictures_that_can_be_shown() {
        assert!(Destination::Image.accept().starts_with("image/avif,"));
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
