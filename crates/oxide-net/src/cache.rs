//! In-memory HTTP cache (a pragmatic subset of RFC 9111).
//!
//! Stores successful GET responses unless `no-store`; serves them while fresh per
//! `max-age`; revalidates stale or `no-cache` entries with `If-None-Match` /
//! `If-Modified-Since`. Evicts least-recently-used entries past a byte budget.
//! A disk tier ([`DiskCache`], SQLite) keyed the same way keeps entries across restarts.

use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use http::HeaderMap;

use crate::schema::{self, Migration, SchemaError};

/// `Cache/http.db` schema history; see [`crate::schema`]. Append only.
const MIGRATIONS: &[Migration] = &[
    // v1: the schema before versioning.
    Migration::Sql(
        "CREATE TABLE IF NOT EXISTS entries (
         key TEXT PRIMARY KEY,
         status INTEGER NOT NULL,
         headers TEXT NOT NULL,
         body BLOB NOT NULL,
         stored_at INTEGER NOT NULL,
         max_age INTEGER,
         no_cache INTEGER NOT NULL,
         etag TEXT,
         last_modified TEXT,
         last_used INTEGER NOT NULL
     );
     CREATE INDEX IF NOT EXISTS entries_lru ON entries(last_used);",
    ),
];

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
    /// Second tier on disk: entries survive restarts. Memory misses fall through to it.
    disk: Option<DiskCache>,
}

impl HttpCache {
    pub fn new(budget: usize) -> Self {
        Self { entries: HashMap::new(), bytes: 0, budget, clock: 0, disk: None }
    }

    /// A cache with a disk tier at `path` (an SQLite database), capped at `disk_budget`
    /// bytes of bodies. Falls back to memory only if the database can't be opened.
    pub fn with_disk(budget: usize, path: &Path, disk_budget: u64) -> Self {
        let disk = match DiskCache::open(path, disk_budget) {
            Ok(d) => Some(d),
            Err(e) => {
                tracing::warn!(path = %path.display(), error = %e, "disk cache unavailable");
                None
            }
        };
        Self { disk, ..Self::new(budget) }
    }

    pub fn get(&mut self, url: &str) -> Option<CacheEntry> {
        self.clock += 1;
        let clock = self.clock;
        if let Some(e) = self.entries.get_mut(url) {
            e.last_used = clock;
            return Some(e.clone());
        }
        let mut e = self.disk.as_ref()?.get(url)?;
        e.last_used = clock;
        // Promote to memory (without writing back to disk).
        self.bytes += e.body.len();
        self.entries.insert(url.to_string(), e.clone());
        self.evict();
        Some(e)
    }

    /// Stores a response if its headers allow it. Returns whether it was stored.
    pub fn store(&mut self, url: &str, status: u16, headers: &HeaderMap, body: &Bytes) -> bool {
        if status != 200 {
            return false;
        }
        let cc =
            headers.get_all(http::header::CACHE_CONTROL).iter().filter_map(|v| v.to_str().ok()).fold(CacheControl::default(), |acc, v| {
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
        if let Some(d) = &self.disk {
            d.put(url, &entry);
        }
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
            if let Some(d) = &self.disk {
                d.refresh(url, e.max_age);
            }
        }
    }

    /// Drops every entry, in memory and on disk.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.bytes = 0;
        if let Some(d) = &self.disk {
            d.clear();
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

/// Milliseconds since the Unix epoch (wall clock, for persisted timestamps).
pub(crate) fn unix_ms(t: SystemTime) -> i64 {
    t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

/// The on-disk cache tier: one SQLite table of responses. Bodies are BLOBs; the total
/// is kept under a byte budget by evicting least-recently-used rows.
pub struct DiskCache {
    conn: rusqlite::Connection,
    budget: u64,
}

impl DiskCache {
    pub fn open(path: &Path, budget: u64) -> Result<Self, SchemaError> {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let mut conn = rusqlite::Connection::open(path)?;
        conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;")?;
        schema::migrate(&mut conn, "Cache/http.db", MIGRATIONS)?;
        Ok(Self { conn, budget })
    }

    pub fn get(&self, key: &str) -> Option<CacheEntry> {
        let now = SystemTime::now();
        let row = self
            .conn
            .query_row(
                "SELECT status, headers, body, stored_at, max_age, no_cache, etag, last_modified FROM entries WHERE key = ?1",
                [key],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Vec<u8>>(2)?,
                        r.get::<_, i64>(3)?,
                        r.get::<_, Option<i64>>(4)?,
                        r.get::<_, bool>(5)?,
                        r.get::<_, Option<String>>(6)?,
                        r.get::<_, Option<String>>(7)?,
                    ))
                },
            )
            .ok()?;
        let (status, headers, body, stored, max_age, no_cache, etag, last_modified) = row;
        let _ = self.conn.execute("UPDATE entries SET last_used = ?1 WHERE key = ?2", rusqlite::params![unix_ms(now), key]);
        let mut map = HeaderMap::new();
        for line in headers.lines() {
            if let Some((k, v)) = line.split_once(": ")
                && let (Ok(k), Ok(v)) = (http::header::HeaderName::from_bytes(k.as_bytes()), http::HeaderValue::from_str(v))
            {
                map.append(k, v);
            }
        }
        // Rebase the wall-clock age onto `Instant`. If the entry is older than this
        // process's clock can express, it's stale: it must be revalidated.
        let age = Duration::from_millis((unix_ms(now) - stored).max(0) as u64);
        let (stored_at, max_age) = match Instant::now().checked_sub(age) {
            Some(t) => (t, max_age.map(|s| Duration::from_secs(s.max(0) as u64))),
            None => (Instant::now(), Some(Duration::ZERO)),
        };
        Some(CacheEntry {
            status: status as u16,
            headers: map,
            body: Bytes::from(body),
            stored_at,
            max_age,
            no_cache,
            etag,
            last_modified,
            last_used: 0,
        })
    }

    pub fn put(&self, key: &str, e: &CacheEntry) {
        let headers: String = e.headers.iter().filter_map(|(k, v)| Some(format!("{k}: {}\n", v.to_str().ok()?))).collect();
        let now = unix_ms(SystemTime::now());
        let r = self.conn.execute(
            "INSERT OR REPLACE INTO entries (key, status, headers, body, stored_at, max_age, no_cache, etag, last_modified, last_used)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?5)",
            rusqlite::params![
                key,
                e.status as i64,
                headers,
                &e.body[..],
                now,
                e.max_age.map(|d| d.as_secs() as i64),
                e.no_cache,
                e.etag,
                e.last_modified
            ],
        );
        if let Err(err) = r {
            tracing::debug!(error = %err, "disk cache write failed");
            return;
        }
        self.evict();
    }

    pub fn refresh(&self, key: &str, max_age: Option<Duration>) {
        let now = unix_ms(SystemTime::now());
        let _ = self.conn.execute(
            "UPDATE entries SET stored_at = ?1, last_used = ?1, max_age = ?2 WHERE key = ?3",
            rusqlite::params![now, max_age.map(|d| d.as_secs() as i64), key],
        );
    }

    pub fn clear(&self) {
        let _ = self.conn.execute("DELETE FROM entries", []);
    }

    pub fn total_bytes(&self) -> u64 {
        self.conn.query_row("SELECT COALESCE(SUM(LENGTH(body)), 0) FROM entries", [], |r| r.get::<_, i64>(0)).unwrap_or(0) as u64
    }

    fn evict(&self) {
        let mut total = self.total_bytes();
        while total > self.budget {
            let oldest: Option<(String, i64)> = self
                .conn
                .query_row("SELECT key, LENGTH(body) FROM entries ORDER BY last_used ASC LIMIT 1", [], |r| Ok((r.get(0)?, r.get(1)?)))
                .ok();
            let Some((key, len)) = oldest else { break };
            let _ = self.conn.execute("DELETE FROM entries WHERE key = ?1", [&key]);
            total = total.saturating_sub(len as u64);
        }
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

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("oxide-test-{tag}-{}-{:?}", std::process::id(), std::thread::current().id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn unversioned_disk_cache_is_migrated_with_its_entries() {
        let dir = temp_dir("cache-v0");
        let db = dir.join("http.db");
        let h = headers(&[("cache-control", "max-age=3600"), ("content-type", "text/css")]);
        {
            let mut c = HttpCache::with_disk(1 << 20, &db, 10_000);
            assert!(c.store("https://a.test/old.css", 200, &h, &Bytes::from_static(b"p{}")));
        }
        // Make it look like a pre-versioning database.
        rusqlite::Connection::open(&db).unwrap().execute_batch("PRAGMA user_version = 0").unwrap();
        let disk = DiskCache::open(&db, 10_000).unwrap();
        assert_eq!(schema::version(&disk.conn).unwrap() as usize, MIGRATIONS.len());
        assert_eq!(&disk.get("https://a.test/old.css").expect("entry kept").body[..], b"p{}");
        drop(disk);
        rusqlite::Connection::open(&db).unwrap().execute_batch("PRAGMA user_version = 999").unwrap();
        assert!(matches!(DiskCache::open(&db, 10_000), Err(SchemaError::TooNew { found: 999, .. })));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn disk_tier_survives_a_restart_and_evicts() {
        let dir = temp_dir("cache");
        let db = dir.join("http.db");
        let h = headers(&[("cache-control", "max-age=3600"), ("etag", "\"v1\""), ("content-type", "text/css")]);
        {
            let mut c = HttpCache::with_disk(1 << 20, &db, 10_000);
            assert!(c.store("https://a.test/x.css", 200, &h, &Bytes::from_static(b"body{}")));
        }
        let mut c = HttpCache::with_disk(1 << 20, &db, 10_000);
        let e = c.get("https://a.test/x.css").expect("restored from disk");
        assert_eq!(&e.body[..], b"body{}");
        assert_eq!(e.etag.as_deref(), Some("\"v1\""));
        assert_eq!(e.headers.get("content-type").unwrap(), "text/css");
        assert!(e.is_fresh(Instant::now()), "freshness carries over");
        // The byte budget evicts least-recently-used rows.
        let big = Bytes::from(vec![b'x'; 6000]);
        c.store("https://a.test/1", 200, &h, &big);
        c.store("https://a.test/2", 200, &h, &big);
        let disk = c.disk.as_ref().unwrap();
        assert!(disk.total_bytes() <= 10_000);
        assert!(disk.get("https://a.test/2").is_some());
        drop(c);
        let _ = std::fs::remove_dir_all(&dir);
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
