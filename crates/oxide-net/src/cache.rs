//! In-memory HTTP cache (a pragmatic subset of RFC 9111).
//!
//! Stores successful GET responses unless `no-store`; serves them while fresh per
//! `max-age`; revalidates stale or `no-cache` entries with `If-None-Match` /
//! `If-Modified-Since`. Evicts least-recently-used entries past a byte budget.
//! A disk tier keyed the same way follows with persistence in Phase 5.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use bytes::Bytes;
use http::HeaderMap;

#[derive(Debug, Clone)]
pub struct CacheEntry {
    pub status: u16,
    pub headers: HeaderMap,
    pub body: Bytes,
    pub stored_at: Instant,
    pub max_age: Option<Duration>,
    pub no_cache: bool,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    last_used: u64,
}

impl CacheEntry {
    pub fn is_fresh(&self, now: Instant) -> bool {
        !self.no_cache && self.max_age.is_some_and(|age| now.saturating_duration_since(self.stored_at) < age)
    }

    pub fn has_validators(&self) -> bool {
        self.etag.is_some() || self.last_modified.is_some()
    }
}

/// Parsed `Cache-Control` directives we act on.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct CacheControl {
    pub no_store: bool,
    pub no_cache: bool,
    pub max_age: Option<u64>,
}

impl CacheControl {
    pub fn parse(value: &str) -> Self {
        let mut cc = CacheControl::default();
        for d in value.split(',') {
            let d = d.trim();
            let (k, v) = d.split_once('=').map_or((d, None), |(k, v)| (k.trim(), Some(v.trim().trim_matches('"'))));
            match k.to_ascii_lowercase().as_str() {
                "no-store" => cc.no_store = true,
                "no-cache" => cc.no_cache = true,
                "private" => {} // a browser cache is a private cache
                "max-age" => cc.max_age = v.and_then(|v| v.parse().ok()),
                _ => {}
            }
        }
        cc
    }
}

pub struct HttpCache {
    entries: HashMap<String, CacheEntry>,
    bytes: usize,
    budget: usize,
    clock: u64,
}

impl HttpCache {
    pub fn new(budget: usize) -> Self {
        Self { entries: HashMap::new(), bytes: 0, budget, clock: 0 }
    }

    pub fn get(&mut self, url: &str) -> Option<CacheEntry> {
        self.clock += 1;
        let clock = self.clock;
        self.entries.get_mut(url).map(|e| {
            e.last_used = clock;
            e.clone()
        })
    }

    /// Stores a response if its headers allow it. Returns whether it was stored.
    pub fn store(&mut self, url: &str, status: u16, headers: &HeaderMap, body: &Bytes) -> bool {
        if status != 200 {
            return false;
        }
        let cc = headers
            .get_all(http::header::CACHE_CONTROL)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .fold(CacheControl::default(), |acc, v| {
                let c = CacheControl::parse(v);
                CacheControl {
                    no_store: acc.no_store || c.no_store,
                    no_cache: acc.no_cache || c.no_cache,
                    max_age: acc.max_age.or(c.max_age),
                }
            });
        if cc.no_store || body.len() > self.budget / 4 {
            return false;
        }
        let header = |h: http::header::HeaderName| headers.get(h).and_then(|v| v.to_str().ok()).map(str::to_string);
        let etag = header(http::header::ETAG);
        let last_modified = header(http::header::LAST_MODIFIED);
        if cc.max_age.is_none() && etag.is_none() && last_modified.is_none() {
            return false;
        }
        self.clock += 1;
        let entry = CacheEntry {
            status,
            headers: headers.clone(),
            body: body.clone(),
            stored_at: Instant::now(),
            max_age: cc.max_age.map(Duration::from_secs),
            no_cache: cc.no_cache,
            etag,
            last_modified,
            last_used: self.clock,
        };
        if let Some(old) = self.entries.insert(url.to_string(), entry) {
            self.bytes -= old.body.len();
        }
        self.bytes += body.len();
        self.evict();
        true
    }

    /// A 304 refreshes the stored entry's age (and any updated freshness headers).
    pub fn refresh(&mut self, url: &str, headers: &HeaderMap) {
        if let Some(e) = self.entries.get_mut(url) {
            e.stored_at = Instant::now();
            if let Some(cc) = headers.get(http::header::CACHE_CONTROL).and_then(|v| v.to_str().ok()) {
                let cc = CacheControl::parse(cc);
                e.max_age = cc.max_age.map(Duration::from_secs).or(e.max_age);
            }
        }
    }

    fn evict(&mut self) {
        while self.bytes > self.budget {
            let Some(oldest) = self.entries.iter().min_by_key(|(_, e)| e.last_used).map(|(k, _)| k.clone()) else {
                break;
            };
            if let Some(e) = self.entries.remove(&oldest) {
                self.bytes -= e.body.len();
            }
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use http::HeaderValue;

    fn headers(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.append(*k, HeaderValue::from_static(v));
        }
        h
    }

    #[test]
    fn parses_cache_control() {
        let cc = CacheControl::parse("public, max-age=600, no-cache");
        assert_eq!(cc, CacheControl { no_store: false, no_cache: true, max_age: Some(600) });
    }

    #[test]
    fn fresh_entries_are_served_and_no_store_is_not_stored() {
        let mut c = HttpCache::new(1 << 20);
        let body = Bytes::from_static(b"hello");
        assert!(c.store("https://a/", 200, &headers(&[("cache-control", "max-age=60")]), &body));
        assert!(c.get("https://a/").unwrap().is_fresh(Instant::now()));
        assert!(!c.store("https://b/", 200, &headers(&[("cache-control", "no-store")]), &body));
        let stale = headers(&[("etag", "\"x\""), ("cache-control", "no-cache")]);
        assert!(c.store("https://c/", 200, &stale, &body));
        let e = c.get("https://c/").unwrap();
        assert!(!e.is_fresh(Instant::now()) && e.has_validators());
    }

    #[test]
    fn evicts_least_recently_used() {
        let mut c = HttpCache::new(10);
        let h = headers(&[("cache-control", "max-age=60")]);
        c.store("a", 200, &h, &Bytes::from_static(b"12"));
        c.store("b", 200, &h, &Bytes::from_static(b"12"));
        c.get("a");
        c.store("c", 200, &h, &Bytes::from(vec![0u8; 2]));
        c.store("d", 200, &h, &Bytes::from(vec![0u8; 2]));
        c.store("e", 200, &h, &Bytes::from(vec![0u8; 2]));
        c.store("f", 200, &h, &Bytes::from(vec![0u8; 2]));
        assert!(c.get("a").is_some());
        assert!(c.get("b").is_none());
    }
}
