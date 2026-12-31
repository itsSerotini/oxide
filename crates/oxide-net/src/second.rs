//! A second request for one that a server has gone silent about. A connection can die without
//! saying so, and over HTTP/1.1 nothing asks whether it lives: a page would wait for it until
//! its whole time is up. The first request stays, and whichever answers counts.

use std::collections::HashMap;
use std::time::Duration;

use parking_lot::Mutex;
use url::Url;

/// How long a silence is before another is sent.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Patience {
    /// In the middle of a body.
    pub body: Duration,
    /// Before the headers, of a style sheet or a script: a document may be a link that works
    /// once, and a server that is only slow would use it up.
    pub headers: Duration,
}

impl Default for Patience {
    fn default() -> Self {
        Self { body: Duration::from_millis(2500), headers: Duration::from_secs(4) }
    }
}

/// How many second requests a server has under way at most.
const AT_ONCE: u8 = 2;

#[derive(Default)]
pub(crate) struct Seconds(Mutex<HashMap<String, u8>>);

/// One of a server's second requests, until it is dropped.
pub(crate) struct Turn<'a> {
    of: &'a Seconds,
    server: String,
}

impl Seconds {
    pub fn take(&self, url: &Url) -> Option<Turn<'_>> {
        let server = format!("{}:{}", url.host_str()?, url.port_or_known_default()?);
        let mut under_way = self.0.lock();
        let n = under_way.entry(server.clone()).or_default();
        if *n >= AT_ONCE {
            return None;
        }
        *n += 1;
        Some(Turn { of: self, server })
    }
}

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        let mut under_way = self.of.0.lock();
        if let Some(n) = under_way.get_mut(&self.server) {
            *n -= 1;
            if *n == 0 {
                under_way.remove(&self.server);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_server_has_only_so_many() {
        let all = Seconds::default();
        let url = Url::parse("http://a.test/x").unwrap();
        let (a, b) = (all.take(&url), all.take(&url));
        assert!(a.is_some() && b.is_some() && all.take(&url).is_none());
        assert!(all.take(&Url::parse("http://b.test/").unwrap()).is_some());
        drop(a);
        assert!(all.take(&url).is_some());
    }
}
