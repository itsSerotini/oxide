//! HTTP/3: the same requests over QUIC (UDP), for servers that offer it.
//!
//! A server says so in a response that came over TCP (`Alt-Svc: h3=":443"`, RFC 7838). A
//! connection is then opened beside the others, and requests move to it once it stands. So a
//! network that lets no UDP through costs nothing: nobody waits for it. Only where one stood
//! before is a new one given [`HEAD_START`].
//!
//! Offers count only for the host and port that made them, at the address that made them: a
//! page can't send Oxide anywhere this way that it couldn't already. They are in memory only.
//! Certificates are checked as for every other connection.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use bytes::{Buf, Bytes};
use http::HeaderMap;
use http_body_util::BodyExt;
use hyper::body::{Body, Frame, Incoming};
use parking_lot::Mutex;
use tokio::sync::watch;

use crate::NetError;
use crate::upload::Sending;

/// How long a request waits for a new connection before it goes over TCP.
const HEAD_START: Duration = Duration::from_millis(150);
/// How long the network may take to answer the first packet.
const HANDSHAKE: Duration = Duration::from_secs(5);
/// A connection has ended if nothing comes in this time, though it is asked now and then.
/// (Soon enough to ask for a page again whose answer stopped on the way.)
const SILENCE: Duration = Duration::from_secs(12);
const ASK: Duration = Duration::from_secs(4);
/// One without requests is closed after so long.
const UNUSED: Duration = Duration::from_secs(60);
/// Nothing at all came for this long since a request went out: it is sent again over TCP.
const LOST: Duration = Duration::from_secs(3);
/// How long a host isn't asked again over UDP after it failed, the first time and at most.
const REST: (Duration, Duration) = (Duration::from_secs(5 * 60), Duration::from_secs(60 * 60));
/// So many hosts failed and none answered: it is the network that lets no UDP through.
const BLOCKED: u32 = 4;
/// Offers count at most this long, however long the server says.
const MOST_AGE: Duration = Duration::from_secs(24 * 60 * 60);
/// Hosts that are remembered.
const HOSTS: usize = 256;
/// The most the headers of a response may be.
const MAX_HEADERS: u64 = 256 << 10;

type Requests = h3::client::SendRequest<h3_quinn::OpenStreams, Bytes>;

/// A connection that stands.
#[derive(Clone)]
struct Line {
    quic: quinn::Connection,
    requests: Requests,
    /// The server takes no more requests on it.
    over: Arc<AtomicBool>,
    /// When it was last used; held by the bodies that are still coming.
    used: Arc<Mutex<Instant>>,
}

impl Line {
    fn usable(&self) -> bool {
        self.quic.close_reason().is_none() && !self.over.load(Ordering::Relaxed)
    }

    fn heard(&self) -> u64 {
        self.quic.stats().udp_rx.datagrams
    }
}

#[derive(Clone)]
enum State {
    Opening,
    Open(Line),
    Failed,
}

struct Host {
    address: SocketAddr,
    until: Instant,
    line: Option<watch::Receiver<State>>,
    /// The last connection stood.
    worked: bool,
    /// How often it failed in a row, and when it may be tried again.
    failed: u32,
    rests_until: Option<Instant>,
}

#[derive(Default)]
struct Known {
    hosts: HashMap<(String, u16), Host>,
    /// Hosts that failed in a row, while none answered.
    failed: u32,
    rests_until: Option<Instant>,
}

pub(crate) struct Http3 {
    on: AtomicBool,
    known: Mutex<Known>,
    tls: rustls::ClientConfig,
    endpoints: Mutex<HashMap<bool, quinn::Endpoint>>,
}

/// Why a request got no answer this way.
pub(crate) enum Failed {
    /// It can go another way. (It comes back, unless it was sent already.)
    Unsent(Box<http::Request<Sending>>),
    /// It was sent, and nobody knows what became of it.
    Lost(NetError),
}

/// What an `Alt-Svc` header offers.
#[derive(Debug, PartialEq, Eq)]
enum Offer {
    /// HTTP/3 at the same host and port, for so long.
    Same(Duration),
    /// All earlier offers are void.
    Clear,
    Nothing,
}

/// Reads `Alt-Svc` (RFC 7838 §3): of a list of offers only one of the same host at `port`
/// counts.
fn offer(value: &str, port: u16) -> Offer {
    if value.trim().eq_ignore_ascii_case("clear") {
        return Offer::Clear;
    }
    for one in value.split(',') {
        let mut parts = one.split(';').map(str::trim);
        let Some(("h3", at)) = parts.next().and_then(|p| p.split_once('=')) else { continue };
        let at = at.trim_matches('"');
        if at.strip_prefix(':').and_then(|p| p.parse::<u16>().ok()) != Some(port) {
            continue;
        }
        let age = parts.filter_map(|p| p.split_once('=')).find(|(k, _)| k.eq_ignore_ascii_case("ma"));
        let age = age.map_or(Some(MOST_AGE.as_secs()), |(_, v)| v.trim_matches('"').parse().ok());
        return match age {
            Some(0) | None => Offer::Nothing,
            Some(s) => Offer::Same(Duration::from_secs(s).min(MOST_AGE)),
        };
    }
    Offer::Nothing
}

fn key(url: &http::Uri) -> Option<(String, u16)> {
    (url.scheme_str() == Some("https")).then_some(())?;
    // (A name and a password in an address go to nobody this way.)
    url.authority().filter(|a| !a.as_str().contains('@'))?;
    Some((url.host()?.to_ascii_lowercase(), url.port_u16().unwrap_or(443)))
}

impl Http3 {
    pub fn new(roots: rustls::RootCertStore) -> Self {
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let mut tls = rustls::ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .expect("the provider has TLS 1.3")
            .with_root_certificates(roots)
            .with_no_client_auth();
        tls.alpn_protocols = vec![b"h3".to_vec()];
        Self { on: AtomicBool::new(true), known: Mutex::default(), tls, endpoints: Mutex::default() }
    }

    /// Whether the user wants it.
    pub fn switch(&self, on: bool) {
        self.on.store(on, Ordering::Relaxed);
        if !on {
            self.forget();
        }
    }

    /// Hears the headers of a response that came over TCP from `address`.
    pub fn learn(self: &Arc<Self>, url: &http::Uri, headers: &HeaderMap, address: SocketAddr) {
        if !self.on.load(Ordering::Relaxed) {
            return;
        }
        let Some(key) = key(url) else { return };
        let Some(value) = headers.get(http::header::ALT_SVC).and_then(|v| v.to_str().ok()) else { return };
        match offer(value, key.1) {
            Offer::Nothing => {}
            Offer::Clear => drop(self.known.lock().hosts.remove(&key)),
            Offer::Same(age) => {
                let until = Instant::now() + age;
                let mut known = self.known.lock();
                let new = !known.hosts.contains_key(&key);
                if new && known.hosts.len() >= HOSTS {
                    let oldest = known.hosts.iter().min_by_key(|(_, h)| h.until).map(|(k, _)| k.clone());
                    oldest.map(|k| known.hosts.remove(&k));
                }
                let host = known.hosts.entry(key.clone()).or_insert(Host {
                    address,
                    until,
                    line: None,
                    worked: false,
                    failed: 0,
                    rests_until: None,
                });
                (host.address, host.until) = (SocketAddr::new(address.ip(), key.1), until);
                if new {
                    self.line(&mut known, &key);
                }
            }
        }
    }

    /// The connection to `key`, which is opened if there is none; `None` if there is no offer.
    fn line(self: &Arc<Self>, known: &mut Known, key: &(String, u16)) -> Option<watch::Receiver<State>> {
        let now = Instant::now();
        if known.rests_until.is_some_and(|t| t > now) {
            return None;
        }
        let host = known.hosts.get_mut(key)?;
        if host.until <= now {
            known.hosts.remove(key);
            return None;
        }
        if host.rests_until.is_some_and(|t| t > now) {
            return None;
        }
        if let Some(line) = &host.line {
            let good = match &*line.borrow() {
                State::Opening => true,
                State::Open(l) => l.usable(),
                State::Failed => false,
            };
            if good {
                return Some(line.clone());
            }
        }
        let (tx, rx) = watch::channel(State::Opening);
        host.line = Some(rx.clone());
        let (me, key, address) = (self.clone(), key.clone(), host.address);
        tokio::spawn(async move {
            let opened = tokio::time::timeout(HANDSHAKE, me.open(&key.0, address)).await;
            match opened {
                Ok(Ok(line)) => {
                    tracing::debug!(host = %key.0, ms = now.elapsed().as_millis() as u64, "HTTP/3");
                    let mut known = me.known.lock();
                    known.failed = 0;
                    known.hosts.entry(key).and_modify(|h| (h.failed, h.worked) = (0, true));
                    drop(known);
                    let _ = tx.send(State::Open(line));
                }
                e => {
                    let why = e.map_or_else(|_| "no answer".to_string(), |r| r.err().unwrap_or_default());
                    tracing::debug!(host = %key.0, why, "no HTTP/3");
                    me.failed(&key);
                    let _ = tx.send(State::Failed);
                }
            }
        });
        Some(rx)
    }

    /// The host at `key` isn't there over UDP.
    fn failed(&self, key: &(String, u16)) {
        let now = Instant::now();
        let rest = |n: u32| now + REST.0.saturating_mul(1 << n.min(10)).min(REST.1);
        let mut known = self.known.lock();
        known.failed += 1;
        if known.failed >= BLOCKED {
            known.rests_until = Some(rest(known.failed - BLOCKED));
        }
        if let Some(h) = known.hosts.get_mut(key) {
            (h.line, h.worked) = (None, false);
            h.rests_until = Some(rest(h.failed));
            h.failed += 1;
        }
    }

    /// The host of `url` takes no requests this way, whatever it offers.
    pub fn refuses(&self, url: &http::Uri) {
        let Some(key) = key(url) else { return };
        if let Some(h) = self.known.lock().hosts.get_mut(&key) {
            (h.line, h.worked) = (None, false);
            h.rests_until = Some(Instant::now() + REST.1);
        }
    }

    fn endpoint(&self, v6: bool) -> Result<quinn::Endpoint, String> {
        let mut all = self.endpoints.lock();
        if let Some(e) = all.get(&v6) {
            return Ok(e.clone());
        }
        let any: SocketAddr = if v6 { "[::]:0" } else { "0.0.0.0:0" }.parse().expect("an address");
        let mut e = quinn::Endpoint::client(any).map_err(|e| e.to_string())?;
        let tls = quinn::crypto::rustls::QuicClientConfig::try_from(self.tls.clone()).map_err(|e| e.to_string())?;
        let mut config = quinn::ClientConfig::new(Arc::new(tls));
        let mut transport = quinn::TransportConfig::default();
        transport.max_idle_timeout(Some(SILENCE.try_into().expect("a short time"))).keep_alive_interval(Some(ASK));
        // The server opens its control streams, and nothing else.
        transport.max_concurrent_bidi_streams(0u32.into());
        transport.stream_receive_window((8u32 << 20).into()).receive_window((24u32 << 20).into());
        config.transport_config(Arc::new(transport));
        e.set_default_client_config(config);
        all.insert(v6, e.clone());
        Ok(e)
    }

    async fn open(&self, host: &str, address: SocketAddr) -> Result<Line, String> {
        let name = host.trim_start_matches('[').trim_end_matches(']');
        let quic = self.endpoint(address.is_ipv6())?.connect(address, name).map_err(|e| e.to_string())?;
        let quic = quic.await.map_err(|e| e.to_string())?;
        let made = h3::client::builder().max_field_section_size(MAX_HEADERS).build(h3_quinn::Connection::new(quic.clone())).await;
        let (mut driver, requests) = made.map_err(|e| e.to_string())?;
        let over = Arc::new(AtomicBool::new(false));
        let used = Arc::new(Mutex::new(Instant::now()));
        let (ended, last) = (over.clone(), used.clone());
        let held = quic.clone();
        // (While this runs the connection is served. It ends with it.)
        tokio::spawn(async move {
            let closed = std::future::poll_fn(|cx| driver.poll_close(cx));
            let unused = async {
                // (Held here and in what is known of the host. Whoever else has it uses it.)
                while Arc::strong_count(&last) > 2 || last.lock().elapsed() < UNUSED {
                    tokio::time::sleep(UNUSED / 4).await;
                }
            };
            tokio::select! {
                why = closed => tracing::trace!(%why, "an HTTP/3 connection ended"),
                () = unused => {}
            }
            ended.store(true, Ordering::Relaxed);
            held.close(h3::error::Code::H3_NO_ERROR.value().try_into().unwrap_or_default(), b"");
        });
        Ok(Line { quic, requests, over, used })
    }

    /// The connection to `key`, if there is one or soon will be.
    async fn ready(self: &Arc<Self>, key: &(String, u16)) -> Option<Line> {
        let (mut line, worked) = {
            let mut known = self.known.lock();
            (self.line(&mut known, key)?, known.hosts.get(key).is_some_and(|h| h.worked))
        };
        let wait = if worked { HEAD_START } else { Duration::ZERO };
        let state = tokio::time::timeout(wait, line.wait_for(|s| !matches!(s, State::Opening))).await;
        match &*state.ok()?.ok()? {
            State::Open(line) => {
                *line.used.lock() = Instant::now();
                Some(line.clone())
            }
            _ => None,
        }
    }

    /// Whether a request to `url` would go over a connection that stands.
    pub fn has(&self, url: &http::Uri) -> bool {
        let known = self.known.lock();
        let line = key(url).and_then(|k| known.hosts.get(&k)?.line.clone());
        line.is_some_and(|l| matches!(&*l.borrow(), State::Open(l) if l.usable()))
    }

    /// Forgets all offers.
    pub fn forget(&self) {
        self.known.lock().hosts.clear();
    }

    /// Sends `req` over HTTP/3, if its host has a connection or soon has one.
    pub async fn send(self: &Arc<Self>, req: http::Request<Sending>) -> Result<http::Response<Answer>, Failed> {
        let key = key(req.uri()).filter(|_| self.on.load(Ordering::Relaxed));
        let Some(key) = key else { return Err(Failed::Unsent(req.into())) };
        match self.ready(&key).await {
            Some(line) => self.exchange(line, &key, req).await,
            None => Err(Failed::Unsent(req.into())),
        }
    }

    async fn exchange(&self, mut line: Line, key: &(String, u16), req: http::Request<Sending>) -> Result<http::Response<Answer>, Failed> {
        let safe = req.method().is_safe().then(|| req.clone());
        let lost = |why: String| match safe.clone() {
            Some(req) => Failed::Unsent(req.into()),
            None => Failed::Lost(NetError::Http(why)),
        };
        let (head, body) = req.into_parts();
        let mut plain = http::Request::from_parts(head, ());
        *plain.version_mut() = http::Version::HTTP_3;
        // (The end of the stream would tell, but servers like to know first.)
        let sends = !plain.method().is_safe();
        if let Some(n) = body.size_hint().exact().filter(|n| *n > 0 || sends) {
            plain.headers_mut().insert(http::header::CONTENT_LENGTH, n.into());
        }
        let again = plain.clone();
        let stream = match line.requests.send_request(plain).await {
            Ok(s) => s,
            // Nothing of it has left.
            Err(e) => {
                tracing::debug!(error = %e, "an HTTP/3 connection had ended");
                let (head, ()) = again.into_parts();
                return Err(Failed::Unsent(http::Request::from_parts(head, body).into()));
            }
        };
        let heard = line.heard();
        let (mut send, mut receive) = stream.split();
        if body.is_end_stream() {
            send.finish().await.map_err(|e| lost(e.to_string()))?;
        } else {
            // The server may answer before it has all.
            tokio::spawn(async move {
                let mut body = body;
                while let Some(frame) = body.frame().await {
                    let Ok(frame) = frame else {
                        send.stop_stream(h3::error::Code::H3_REQUEST_CANCELLED);
                        return;
                    };
                    if let Ok(data) = frame.into_data()
                        && send.send_data(data).await.is_err()
                    {
                        return;
                    }
                }
                let _ = send.finish().await;
            });
        }
        let bodiless = again.method() == http::Method::HEAD;
        let answer = {
            let answer = async {
                loop {
                    match receive.recv_response().await {
                        // (Something to go on with before the answer.)
                        Ok(r) if r.status().is_informational() => {}
                        r => return r,
                    }
                }
            };
            tokio::pin!(answer);
            match tokio::time::timeout(LOST, &mut answer).await {
                Ok(a) => a,
                Err(_) if safe.is_some() && line.heard() == heard => {
                    // Not one packet: the network has changed, or takes no more of this.
                    line.quic.close(0u32.into(), b"");
                    self.failed(key);
                    return Err(lost("the connection was lost".into()));
                }
                Err(_) => answer.await,
            }
        };
        let answer = answer.map_err(|e| lost(e.to_string()))?;
        let bodiless = bodiless || matches!(answer.status().as_u16(), 204 | 304);
        let announced = answer.headers().get(http::header::CONTENT_LENGTH).filter(|_| !bodiless);
        let left = announced.and_then(|v| v.to_str().ok()?.parse().ok());
        Ok(answer.map(|()| Answer::Quic(Box::new(Stream { receive, left, _line: line }))))
    }
}

type Receive = h3::client::RequestStream<h3_quinn::RecvStream, Bytes>;

pub(crate) struct Stream {
    receive: Receive,
    /// What is still to come of it, if the server said how much there is.
    left: Option<u64>,
    /// A connection ends when nobody can ask on it any more.
    _line: Line,
}

/// The body of a response, however it comes.
pub(crate) enum Answer {
    Tcp(Incoming),
    Quic(Box<Stream>),
}

impl Body for Answer {
    type Data = Bytes;
    type Error = NetError;

    fn poll_frame(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, NetError>>> {
        match self.get_mut() {
            Answer::Tcp(b) => Pin::new(b).poll_frame(cx).map_err(|e| NetError::Http(e.to_string())),
            // (What may come after the body is of no interest.)
            Answer::Quic(s) => s.receive.poll_recv_data(cx).map(|r| match r {
                Ok(Some(mut b)) => {
                    let b = b.copy_to_bytes(b.remaining());
                    match &mut s.left {
                        Some(n) if *n < b.len() as u64 => Some(Err(NetError::Http("more came than was announced".into()))),
                        n => {
                            *n = n.map(|n| n - b.len() as u64);
                            Some(Ok(Frame::data(b)))
                        }
                    }
                }
                Ok(None) if s.left.is_some_and(|n| n > 0) => Some(Err(NetError::Http("the connection ended too soon".into()))),
                Ok(None) => None,
                Err(e) => Some(Err(NetError::Http(e.to_string()))),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offers_are_of_the_same_host_and_port() {
        let hour = Duration::from_secs(3600);
        assert_eq!(offer(r#"h3=":443"; ma=3600, h3-29=":443"; ma=3600"#, 443), Offer::Same(hour));
        assert_eq!(offer(r#"h2=":443", h3=":443";persist=1;ma=3600"#, 443), Offer::Same(hour));
        assert_eq!(offer(r#"h3=":443""#, 443), Offer::Same(MOST_AGE));
        assert_eq!(offer(r#"h3=":443"; ma=99999999999"#, 443), Offer::Same(MOST_AGE));
        assert_eq!(offer("clear", 443), Offer::Clear);
        for other in [
            r#"h3="other.example:443""#,
            r#"h3="192.168.1.1:443""#,
            r#"h3=":8443""#,
            r#"h3=":443"; ma=0"#,
            r#"h3=":443"; ma=x"#,
            r#"h3-29=":443""#,
            "h3",
            "h3=",
            "",
            ";;,,=",
            r#"h3=":99999""#,
        ] {
            assert_eq!(offer(other, 443), Offer::Nothing, "{other}");
        }
        let takes = |u: &str| key(&u.parse().unwrap()).is_some();
        assert!(takes("https://a.example/") && !takes("http://a.example/") && !takes("https://me:word@a.example/"));
    }

    const CA: &[u8] = include_bytes!("testdata/test-ca.der");
    const CERTIFICATE: &[u8] = include_bytes!("testdata/localhost.der");
    const KEY: &[u8] = include_bytes!("testdata/localhost.key.der");

    fn roots() -> rustls::RootCertStore {
        let mut roots = rustls::RootCertStore::empty();
        roots.add(CA.to_vec().into()).unwrap();
        roots
    }

    fn server_tls(alpn: &[u8]) -> rustls::ServerConfig {
        let key = rustls::pki_types::PrivateKeyDer::Pkcs8(KEY.to_vec().into());
        let mut tls = rustls::ServerConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![CERTIFICATE.to_vec().into()], key)
            .unwrap();
        tls.alpn_protocols = vec![alpn.to_vec()];
        tls
    }

    /// An HTTP/1.1 server whose answers offer HTTP/3 at the same port.
    async fn tcp_server() -> u16 {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let tls = tokio_rustls::TlsAcceptor::from(Arc::new(server_tls(b"http/1.1")));
        tokio::spawn(async move {
            while let Ok((c, _)) = listener.accept().await {
                let tls = tls.clone();
                tokio::spawn(async move {
                    let Ok(mut c) = tls.accept(c).await else { return };
                    let mut head = Vec::new();
                    while !head.ends_with(b"\r\n\r\n") {
                        match c.read_u8().await {
                            Ok(b) => head.push(b),
                            Err(_) => return,
                        }
                    }
                    let status = if head.starts_with(b"GET /worse") { "400 Bad Request" } else { "200 OK" };
                    let answer = format!(
                        "HTTP/1.1 {status}\r\nAlt-Svc: h3=\":{port}\"; ma=60\r\nCache-Control: no-store\r\nContent-Length: 3\r\nConnection: close\r\n\r\ntcp"
                    );
                    let _ = c.write_all(answer.as_bytes()).await;
                    let _ = c.shutdown().await;
                });
            }
        });
        port
    }

    /// An HTTP/3 server at `port`, which treats each address in its own way.
    fn quic_server(port: u16) -> quinn::Endpoint {
        let tls = quinn::crypto::rustls::QuicServerConfig::try_from(server_tls(b"h3")).unwrap();
        let config = quinn::ServerConfig::with_crypto(Arc::new(tls));
        let endpoint = quinn::Endpoint::server(config, SocketAddr::from(([127, 0, 0, 1], port))).unwrap();
        let server = endpoint.clone();
        tokio::spawn(async move {
            while let Some(c) = server.accept().await {
                tokio::spawn(async move {
                    let Ok(c) = c.await else { return };
                    let mut h3 = h3::server::Connection::<_, Bytes>::new(h3_quinn::Connection::new(c)).await.unwrap();
                    while let Ok(Some(r)) = h3.accept().await {
                        tokio::spawn(async move {
                            let Ok((req, mut s)) = r.resolve_request().await else { return };
                            let answer = |status: u16| http::Response::builder().status(status).header("cache-control", "no-store");
                            let path = req.uri().path().to_string();
                            match &*path {
                                "/echo" => {
                                    let mut all = Vec::new();
                                    while let Ok(Some(mut b)) = s.recv_data().await {
                                        all.extend_from_slice(&b.copy_to_bytes(b.remaining()));
                                    }
                                    let length = req.headers().get("content-length").cloned().unwrap();
                                    s.send_response(answer(200).header("x-length", length).body(()).unwrap()).await.unwrap();
                                    s.send_data(all.into()).await.unwrap();
                                }
                                "/hint" => {
                                    s.send_response(answer(103).body(()).unwrap()).await.unwrap();
                                    s.send_response(answer(200).header("set-cookie", "a=b").body(()).unwrap()).await.unwrap();
                                    s.send_data("hinted".into()).await.unwrap();
                                }
                                "/short" | "/long" => {
                                    let n = if path == "/short" { 100 } else { 2 };
                                    s.send_response(answer(200).header("content-length", n).body(()).unwrap()).await.unwrap();
                                    s.send_data("quic".into()).await.unwrap();
                                }
                                "/cut" => {
                                    s.send_response(answer(200).body(()).unwrap()).await.unwrap();
                                    s.send_data("quic".into()).await.unwrap();
                                    s.stop_stream(h3::error::Code::H3_INTERNAL_ERROR);
                                    return;
                                }
                                "/bad" | "/worse" => {
                                    s.send_response(answer(400).body(()).unwrap()).await.unwrap();
                                }
                                "/refused" => {
                                    s.stop_stream(h3::error::Code::H3_REQUEST_REJECTED);
                                    return;
                                }
                                _ => {
                                    s.send_response(answer(200).body(()).unwrap()).await.unwrap();
                                    s.send_data("quic".into()).await.unwrap();
                                }
                            }
                            let _ = s.finish().await;
                        });
                    }
                });
            }
        });
        endpoint
    }

    use crate::{HttpsMode, Method, NetClient, Request};

    fn client() -> NetClient {
        NetClient::trusting(HttpsMode::HttpsOnly, None, roots())
    }

    fn to(port: u16, path: &str) -> Request {
        Request::document(format!("https://localhost:{port}{path}").parse().unwrap())
    }

    async fn text(net: &NetClient, req: Request) -> Result<String, NetError> {
        Ok(net.fetch(req, &|_, _| {}).await?.text())
    }

    /// Asks until the answer comes over HTTP/3.
    async fn moves_over(net: &NetClient, port: u16) {
        let moved = async {
            while text(net, to(port, "/")).await.unwrap() != "quic" {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(30), moved).await.expect("HTTP/3 is used");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn requests_move_to_http3() {
        let port = tcp_server().await;
        let _quic = quic_server(port);
        let net = client();
        // Only a server that has offered it is asked this way.
        assert_eq!(text(&net, to(port, "/")).await.unwrap(), "tcp");
        moves_over(&net, port).await;
        let r = net.fetch(to(port, "/hint"), &|_, _| {}).await.unwrap();
        assert_eq!((r.version, r.text().as_str(), net.cookie_count()), (http::Version::HTTP_3, "hinted", 1));
        let sent = "x".repeat(300_000);
        let r =
            net.fetch(to(port, "/echo").with_body(Method::POST, Some(sent.clone().into_bytes().into()), None), &|_, _| {}).await.unwrap();
        assert!(r.text() == sent && r.headers["x-length"] == "300000");
        // A body that isn't as long as announced, or is cut off, is no answer.
        for path in ["/short", "/long"] {
            assert!(text(&net, to(port, path)).await.is_err(), "{path}");
        }
        // (If it ended before anything was seen of it, it is asked for again.)
        assert!(text(&net, to(port, "/cut")).await.map_or(true, |t| t == "tcp"));
        // What the server didn't look at goes over TCP.
        assert_eq!(text(&net, to(port, "/refused")).await.unwrap(), "tcp");
        assert_eq!(text(&net, to(port, "/")).await.unwrap(), "quic");
        // A request that is bad either way says nothing about HTTP/3.
        assert_eq!(net.fetch(to(port, "/worse"), &|_, _| {}).await.unwrap().status, 400);
        assert_eq!(text(&net, to(port, "/")).await.unwrap(), "quic");
        // One that is only bad this way does: some servers offer what they can't do.
        assert_eq!(text(&net, to(port, "/bad")).await.unwrap(), "tcp");
        assert_eq!(text(&net, to(port, "/")).await.unwrap(), "tcp");
        let net = client();
        moves_over(&net, port).await;
        net.set_policy(crate::Policy { no_http3: true, ..Default::default() });
        assert_eq!(text(&net, to(port, "/")).await.unwrap(), "tcp");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn without_udp_pages_load_as_before() {
        let (refused, dropped) = (tcp_server().await, tcp_server().await);
        // Nobody is at the first port, and at the second somebody who never answers.
        let _silent = std::net::UdpSocket::bind(("127.0.0.1", dropped)).unwrap();
        let net = client();
        for _ in 0..5 {
            assert_eq!(text(&net, to(refused, "/")).await.unwrap(), "tcp");
            assert_eq!(text(&net, to(dropped, "/")).await.unwrap(), "tcp");
        }
    }

    #[test]
    fn a_connection_that_falls_silent_is_given_up() {
        let runtime = || tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        let (server, ours) = (runtime(), runtime());
        ours.block_on(async {
            let port = tcp_server().await;
            let quic = server.spawn(async move { quic_server(port) }).await.unwrap();
            let net = client();
            moves_over(&net, port).await;
            // It is gone without a word.
            std::mem::forget(quic);
            server.shutdown_background();
            assert_eq!(text(&net, to(port, "/")).await.unwrap(), "tcp");
            assert_eq!(text(&net, to(port, "/")).await.unwrap(), "tcp");
        });
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_certificate_nobody_vouches_for_is_refused() {
        let port = tcp_server().await;
        let _quic = quic_server(port);
        let at: http::Uri = format!("https://localhost:{port}/").parse().unwrap();
        let mut offers = HeaderMap::new();
        offers.insert(http::header::ALT_SVC, format!("h3=\":{port}\"").parse().unwrap());
        for (roots, trusted) in [(roots(), true), (rustls::RootCertStore::empty(), false)] {
            let h = Arc::new(Http3::new(roots));
            h.learn(&at, &offers, SocketAddr::from(([127, 0, 0, 1], port)));
            let mut line = h.known.lock().hosts.values().next().unwrap().line.clone();
            let state = line.as_mut().unwrap().wait_for(|s| !matches!(s, State::Opening)).await.unwrap().clone();
            assert_eq!((matches!(state, State::Open(_)), h.has(&at)), (trusted, trusted));
        }
    }
}
