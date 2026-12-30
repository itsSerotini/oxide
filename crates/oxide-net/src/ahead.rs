//! What is done before anybody asks for it: connections that a page will need
//! ([`crate::NetClient::prepare`]), and responses ([`crate::NetClient::preload`]).

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use http::Uri;
use hyper_rustls::{HttpsConnector, MaybeHttpsStream};
use hyper_util::client::legacy::connect::{Connection, HttpConnector};
use hyper_util::rt::TokioIo;
use parking_lot::Mutex;
use tokio::net::TcpStream;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tower_service::Service;

use crate::client::{Answered, ends};

pub(crate) type Connector = HttpsConnector<HttpConnector>;
type Stream = MaybeHttpsStream<TokioIo<TcpStream>>;
type Error = Box<dyn std::error::Error + Send + Sync>;

/// How long a connection waits for its first request.
const UNUSED: Duration = Duration::from_secs(10);
/// How long a used one may be there, for all this knows.
const IDLE: Duration = Duration::from_secs(60);
/// How many may wait at a time.
const MOST: usize = 16;

struct Waiting {
    since: Instant,
    stream: JoinHandle<Result<Stream, Error>>,
}

/// Connects, or takes a connection that was opened ahead.
#[derive(Clone)]
pub(crate) struct Ahead {
    connector: Connector,
    waiting: Arc<Mutex<HashMap<String, Waiting>>>,
    /// When hosts were last connected to: there may still be a connection.
    known: Arc<Mutex<HashMap<String, Instant>>>,
    /// Takes note of them: if the server ends one before it is used, it is asked again.
    answered: Arc<Answered>,
}

fn place(uri: &Uri) -> String {
    let port = uri.port_u16().unwrap_or(if uri.scheme_str() == Some("http") { 80 } else { 443 });
    format!("{}://{}:{port}", uri.scheme_str().unwrap_or_default(), uri.host().unwrap_or_default().to_ascii_lowercase())
}

impl Ahead {
    pub fn new(connector: Connector, answered: Arc<Answered>) -> Self {
        Self { connector, waiting: Arc::default(), known: Arc::default(), answered }
    }

    /// Opens a connection to the host of `uri`, unless one waits already.
    pub fn open(&self, uri: &Uri) {
        let (mut all, now, at) = (self.waiting.lock(), Instant::now(), place(uri));
        all.retain(|_, w| w.since + UNUSED > now);
        let known = self.known.lock().get(&at).is_some_and(|t| t.elapsed() < IDLE);
        if known || all.len() >= MOST || all.contains_key(&at) {
            return;
        }
        let (connecting, answered) = (self.connector.clone().call(uri.clone()), self.answered.clone());
        let stream = tokio::spawn(async move {
            let stream = connecting.await?;
            let mut about = http::Extensions::new();
            stream.connected().get_extras(&mut about);
            if let Some(e) = ends(&about) {
                answered.add(e);
            }
            Ok(stream)
        });
        all.insert(at.clone(), Waiting { since: now, stream });
        drop(all);
        let waiting = self.waiting.clone();
        tokio::spawn(async move {
            tokio::time::sleep(UNUSED).await;
            let mut all = waiting.lock();
            if all.get(&at).is_some_and(|w| w.since == now) {
                all.remove(&at);
            }
        });
    }
}

impl Service<Uri> for Ahead {
    type Response = Stream;
    type Error = Error;
    type Future = Pin<Box<dyn Future<Output = Result<Stream, Error>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Error>> {
        self.connector.poll_ready(cx)
    }

    fn call(&mut self, uri: Uri) -> Self::Future {
        let at = place(&uri);
        let ready = self.waiting.lock().remove(&at);
        let mut known = self.known.lock();
        known.retain(|_, t| t.elapsed() < IDLE);
        known.insert(at, Instant::now());
        drop(known);
        let mut connector = self.connector.clone();
        Box::pin(async move {
            if let Some(w) = ready
                && let Ok(Ok(stream)) = w.stream.await
            {
                return Ok(stream);
            }
            connector.call(uri).await
        })
    }
}

/// Requests under way that nobody has needed yet, by what the cache has them under.
#[derive(Default, Clone)]
pub(crate) struct Coming(Arc<Mutex<HashMap<String, watch::Receiver<()>>>>);

/// One of them. It is over when this is dropped.
pub(crate) struct OnItsWay {
    of: Coming,
    key: String,
    _over: watch::Sender<()>,
}

impl Coming {
    /// `None` if it is on its way already.
    pub fn begin(&self, key: String) -> Option<OnItsWay> {
        let mut all = self.0.lock();
        if all.contains_key(&key) {
            return None;
        }
        let (over, rx) = watch::channel(());
        all.insert(key.clone(), rx);
        Some(OnItsWay { of: self.clone(), key, _over: over })
    }

    /// Waits for the end of the one under `key`, if there is one.
    pub fn find(&self, key: &str) -> Option<impl Future<Output = ()> + Send + use<>> {
        let mut rx = self.0.lock().get(key)?.clone();
        Some(async move { while rx.changed().await.is_ok() {} })
    }
}

impl Drop for OnItsWay {
    fn drop(&mut self) {
        self.of.0.lock().remove(&self.key);
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

    use super::*;
    use crate::{Asker, Destination, HttpsMode, NetClient, Policy, Request, Url};

    /// How many connections and requests came.
    type Came = Arc<(AtomicUsize, AtomicUsize)>;

    fn server() -> (Url, Came) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap()).parse().unwrap();
        let came = Came::default();
        let counts = came.clone();
        std::thread::spawn(move || {
            for mut c in listener.incoming().flatten() {
                counts.0.fetch_add(1, SeqCst);
                let counts = counts.clone();
                std::thread::spawn(move || {
                    let mut head = Vec::new();
                    let mut b = [0];
                    while c.read(&mut b).is_ok_and(|n| n == 1) {
                        head.push(b[0]);
                        if head.ends_with(b"\r\n\r\n") {
                            counts.1.fetch_add(1, SeqCst);
                            let cache = if head.starts_with(b"GET /secret") { "no-store" } else { "max-age=60" };
                            // (Slowly enough that others ask meanwhile.)
                            std::thread::sleep(Duration::from_millis(100));
                            let _ = write!(c, "HTTP/1.1 200 OK\r\nCache-Control: {cache}\r\nContent-Length: 2\r\n\r\nok");
                            head.clear();
                        }
                    }
                });
            }
        });
        (url, came)
    }

    async fn until(what: &str, done: impl Fn() -> bool) {
        for _ in 0..1500 {
            if done() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("timed out: {what}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_connection_opened_ahead_takes_the_first_request() {
        let (url, came) = server();
        let net = NetClient::new(HttpsMode::Permissive);
        let by = Asker::page(&url);
        net.prepare(&url, &by, true).await;
        net.prepare(&url, &by, true).await;
        until("it is opened", || came.0.load(SeqCst) == 1).await;
        assert_eq!(came.1.load(SeqCst), 0, "nothing is asked");
        let r = net.fetch(Request::subresource(url.clone(), Destination::Fetch, &by), &|_, _| {}).await.unwrap();
        assert_eq!((r.text().as_str(), came.0.load(SeqCst), came.1.load(SeqCst)), ("ok", 1, 1));
        // There is one, so another isn't opened. None is where nobody wants it.
        net.prepare(&url, &by, true).await;
        let (other, untouched) = server();
        net.set_policy(Policy { https: HttpsMode::Permissive, nothing_ahead: true, ..Default::default() });
        net.prepare(&other, &by, true).await;
        net.preload(Request::subresource(other, Destination::Style, &by)).await;
        assert_eq!((came.0.load(SeqCst), untouched.0.load(SeqCst)), (1, 0));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn what_is_on_its_way_is_asked_for_once() {
        let (url, came) = server();
        let net = NetClient::new(HttpsMode::Permissive);
        let ask = |path: &str| Request::subresource(url.join(path).unwrap(), Destination::Script, &Asker::page(&url));
        let ahead = tokio::spawn({
            let (net, req) = (net.clone(), ask("a"));
            async move { net.preload(req).await }
        });
        until("it is asked for", || came.1.load(SeqCst) == 1).await;
        let r = net.fetch(ask("a"), &|_, _| {}).await.unwrap();
        assert_eq!((r.text().as_str(), r.from_cache, came.1.load(SeqCst)), ("ok", true, 1));
        ahead.await.unwrap();
        // What may not be kept has to come again, for the one who wants it.
        net.preload(ask("secret")).await;
        assert!(!net.fetch(ask("secret"), &|_, _| {}).await.unwrap().from_cache);
        assert_eq!(came.1.load(SeqCst), 3);
    }
}
