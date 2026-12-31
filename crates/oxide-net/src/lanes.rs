//! How many requests a server that speaks HTTP/1.1 gets at the same time. Each needs a connection
//! of its own there: a page with fifty files would open fifty at once, and to a firewall that
//! looks like an attack. It drops some without a word, and the page waits for them.

use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use url::Url;

/// As many as other browsers.
const AT_ONCE: usize = 6;
/// So many servers are remembered.
const SERVERS: usize = 256;

/// Whether it is over TLS, its name, and its port.
type Server = (bool, String, u16);

fn server(url: &Url) -> Option<Server> {
    Some((url.scheme() == "https", url.host_str()?.to_string(), url.port_or_known_default()?))
}

/// The servers known to speak HTTP/1.1. (Without TLS all do.)
#[derive(Default)]
pub(crate) struct Lanes(Mutex<HashMap<Server, Arc<Semaphore>>>);

impl Lanes {
    /// How a server answered over TCP.
    pub fn learn(&self, url: &Url, version: http::Version) {
        let Some(server) = server(url).filter(|s| s.0) else { return };
        if version >= http::Version::HTTP_2 {
            self.0.lock().remove(&server);
        } else {
            self.of(server);
        }
    }

    fn of(&self, server: Server) -> Arc<Semaphore> {
        let mut known = self.0.lock();
        if known.len() >= SERVERS && !known.contains_key(&server) {
            known.retain(|_, s| Arc::strong_count(s) > 1);
        }
        known.entry(server).or_insert_with(|| Arc::new(Semaphore::new(AT_ONCE))).clone()
    }

    /// Waits until the server of `url` may be asked. It counts as busy until what is returned is
    /// dropped.
    pub async fn enter(&self, url: &Url, queue: &Queue) -> Option<OwnedSemaphorePermit> {
        let server = server(url)?;
        let lane = if server.0 { self.0.lock().get(&server).cloned()? } else { self.of(server) };
        if let Ok(p) = lane.clone().try_acquire_owned() {
            return Some(p);
        }
        let _waiting = queue.wait();
        lane.acquire_owned().await.ok()
    }
}

/// How long a request has stood in the queue. That isn't the server's fault.
#[derive(Default)]
pub(crate) struct Queue(Mutex<(Duration, Option<Instant>)>);

struct Waiting<'a>(&'a Queue);

impl Queue {
    fn wait(&self) -> Waiting<'_> {
        self.0.lock().1 = Some(Instant::now());
        Waiting(self)
    }

    fn time(&self) -> Duration {
        let (before, since) = *self.0.lock();
        before + since.map_or(Duration::ZERO, |s| s.elapsed())
    }

    /// What comes of `work`, unless it takes longer than `limit` without its time in the queue.
    pub async fn limit<T>(&self, limit: Duration, work: impl Future<Output = T>) -> Option<T> {
        let start = Instant::now();
        tokio::pin!(work);
        loop {
            let left = limit.saturating_add(self.time()).saturating_sub(start.elapsed());
            if left.is_zero() {
                return None;
            }
            // (While it stands in the queue there is always some time left.)
            if let Ok(done) = tokio::time::timeout(left, &mut work).await {
                return Some(done);
            }
        }
    }
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        let mut q = self.0.0.lock();
        if let Some(since) = q.1.take() {
            q.0 += since.elapsed();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{HttpsMode, NetClient, Request};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// A server that takes `pause` for each answer: how many it had to do at most at once, and
    /// how many of `n` requests got their answer.
    async fn ask(n: usize, pause: Duration, patience: Duration) -> (usize, usize) {
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = server.local_addr().unwrap().port();
        let busy = Arc::new(Mutex::new((0, 0)));
        let count = busy.clone();
        tokio::spawn(async move {
            while let Ok((mut c, _)) = server.accept().await {
                let count = count.clone();
                tokio::spawn(async move {
                    let mut buf = [0; 2048];
                    while c.read(&mut buf).await.is_ok_and(|n| n > 0) {
                        {
                            let mut b = count.lock();
                            b.0 += 1;
                            b.1 = b.1.max(b.0);
                        }
                        tokio::time::sleep(pause).await;
                        count.lock().0 -= 1;
                        let _ = c.write_all(b"HTTP/1.1 200 OK\r\nCache-Control: no-store\r\nContent-Length: 2\r\n\r\nok").await;
                    }
                });
            }
        });
        let net = NetClient::new(HttpsMode::Permissive).with_timeout(patience);
        let all: Vec<_> = (0..n)
            .map(|i| {
                let net = net.clone();
                let at = Url::parse(&format!("http://127.0.0.1:{port}/{i}")).unwrap();
                tokio::spawn(async move { net.fetch(Request::document(at), &|_, _| {}).await.is_ok_and(|r| &r.body[..] == b"ok") })
            })
            .collect();
        let mut good = 0;
        for a in all {
            good += usize::from(a.await.unwrap());
        }
        let most = busy.lock().1;
        (most, good)
    }

    #[tokio::test]
    async fn a_server_gets_no_more_than_six_requests_at_once() {
        // The last ones stand in the queue for longer than an answer may take: that is no failure.
        assert_eq!(ask(30, Duration::from_millis(300), Duration::from_millis(900)).await, (6, 30));
        // A slow server still is.
        assert_eq!(ask(3, Duration::from_secs(5), Duration::from_millis(300)).await, (3, 0));
    }

    #[tokio::test]
    async fn only_what_speaks_http1_has_lanes() {
        let (lanes, queue) = (Lanes::default(), Queue::default());
        let at = Url::parse("https://a.test/x").unwrap();
        assert!(lanes.enter(&at, &queue).await.is_none(), "nothing is known yet");
        lanes.learn(&at, http::Version::HTTP_11);
        assert!(lanes.enter(&at, &queue).await.is_some());
        assert!(lanes.enter(&Url::parse("https://a.test:8443/x").unwrap(), &queue).await.is_none(), "another server");
        lanes.learn(&at, http::Version::HTTP_2);
        assert!(lanes.enter(&at, &queue).await.is_none());
    }
}
