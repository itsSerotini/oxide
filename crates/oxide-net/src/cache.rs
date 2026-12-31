//! In-memory HTTP cache (a pragmatic subset of RFC 9111).
//!
//! Stores successful GET responses unless `no-store`; serves them while fresh per
//! `max-age`; revalidates stale or `no-cache` entries with `If-None-Match` /
//! `If-Modified-Since`. Evicts least-recently-used entries past a byte budget.
//! Honours `Vary`: an entry remembers the request headers it names and only answers a
//! request that matches them (`Vary: *` is never stored).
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
    // v2: `Vary` support. Responses stored before it ignored `Vary`, so any of them that
    // vary may belong to another request: drop those.
    Migration::Sql(
        "ALTER TABLE entries ADD COLUMN vary TEXT;
         DELETE FROM entries WHERE (char(10) || headers) LIKE '%' || char(10) || 'vary: %';",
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
    /// The request headers the response's `Vary` names, as they were when it was stored
    /// (`None` for a header the request didn't have). Empty: the response doesn't vary.
    pub vary: Vary,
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

/// A body from this size on is only kept on disk, where there is one: reading it takes a
/// millisecond or two, and it would double what an open page needs.
const LARGE: usize = 128 << 10;

pub struct HttpCache {
    entries: HashMap<String, CacheEntry>,
    bytes: usize,
    budget: usize,
    clock: u64,
    cleared: u64,
    /// Second tier on disk: entries survive restarts. Memory misses fall through to it.
    disk: Option<DiskCache>,
}

impl HttpCache {
    pub fn new(budget: usize) -> Self {
        Self { entries: HashMap::new(), bytes: 0, budget, clock: 0, cleared: 0, disk: None }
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

    /// [`HttpCache::get_for`] a request with no headers.
    pub fn get(&mut self, url: &str) -> Option<CacheEntry> {
        self.get_for(url, &HeaderMap::new())
    }

    /// The stored response for `url` whose `Vary` headers match `request`'s.
    pub fn get_for(&mut self, url: &str, request: &HeaderMap) -> Option<CacheEntry> {
        self.find(url, request).map(|(_, e)| e)
    }

    /// The same, with its key. The newest answer of an address is under the address itself, and
    /// says what it varies by; those to other requests are under keys of their own.
    fn find(&mut self, url: &str, request: &HeaderMap) -> Option<(String, CacheEntry)> {
        let newest = self.entry(url)?;
        if vary_matches(&newest.vary, request) {
            return Some((url.to_string(), newest));
        }
        let vary: Vary = newest.vary.into_iter().map(|(n, _)| (n.clone(), request_value(request, &n))).collect();
        let key = variant_key(url, &vary);
        let e = self.entry(&key)?;
        (e.vary == vary).then_some((key, e))
    }

    fn entry(&mut self, url: &str) -> Option<CacheEntry> {
        self.clock += 1;
        let clock = self.clock;
        if let Some(e) = self.entries.get_mut(url) {
            e.last_used = clock;
            return Some(e.clone());
        }
        let mut e = self.disk.as_ref()?.get(url)?;
        e.last_used = clock;
        if e.body.len() >= LARGE {
            return Some(e);
        }
        // Promote to memory (without writing back to disk).
        self.bytes += e.body.len();
        self.entries.insert(url.to_string(), e.clone());
        self.evict();
        Some(e)
    }

    /// Stores a response if its headers allow it. Returns whether it was stored.
    pub fn store(&mut self, url: &str, status: u16, headers: &HeaderMap, body: &Bytes) -> bool {
        self.store_for(url, status, headers, body, &HeaderMap::new())
    }

    /// Stores the response to `request` if its headers allow it, recording the request
    /// headers its `Vary` names. `Vary: *` is never stored.
    pub fn store_for(&mut self, url: &str, status: u16, headers: &HeaderMap, body: &Bytes, request: &HeaderMap) -> bool {
        let Some((vary, cc)) = may_keep(status, headers, request) else { return false };
        if body.len() > self.budget / 4 {
            return false;
        }
        let header = |h: http::header::HeaderName| headers.get(h).and_then(|v| v.to_str().ok()).map(str::to_string);
        let etag = header(http::header::ETAG);
        let last_modified = header(http::header::LAST_MODIFIED);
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
            vary,
            last_used: self.clock,
        };
        // What answered another request makes room, and stays.
        if !entry.vary.is_empty()
            && let Some(old) = self.vary_of(url)
            && old != entry.vary
            && old.iter().map(|v| &v.0).eq(entry.vary.iter().map(|v| &v.0))
        {
            self.rename(url, &variant_key(url, &old));
            self.remove(&variant_key(url, &entry.vary));
        }
        let on_disk = self.disk.as_ref().is_some_and(|d| d.put(url, &entry));
        if let Some(old) = self.entries.remove(url) {
            self.bytes -= old.body.len();
        }
        if on_disk && body.len() >= LARGE {
            return true;
        }
        self.entries.insert(url.to_string(), entry);
        self.bytes += body.len();
        self.evict();
        true
    }

    fn vary_of(&self, key: &str) -> Option<Vary> {
        self.entries.get(key).map(|e| e.vary.clone()).or_else(|| self.disk.as_ref()?.vary(key))
    }

    fn rename(&mut self, from: &str, to: &str) {
        if let Some(d) = &self.disk {
            let _ = d.conn.execute("UPDATE OR REPLACE entries SET key = ?2 WHERE key = ?1", [from, to]);
        }
        if let Some(e) = self.entries.remove(from)
            && let Some(old) = self.entries.insert(to.to_string(), e)
        {
            self.bytes -= old.body.len();
        }
    }

    fn remove(&mut self, key: &str) {
        if let Some(d) = &self.disk {
            let _ = d.conn.execute("DELETE FROM entries WHERE key = ?1", [key]);
        }
        if let Some(e) = self.entries.remove(key) {
            self.bytes -= e.body.len();
        }
    }

    /// A 304 to `request` refreshes the age of the entry it is about (and any updated freshness
    /// headers).
    pub fn refresh_for(&mut self, url: &str, headers: &HeaderMap, request: &HeaderMap) {
        if let Some((key, _)) = self.find(url, request) {
            self.refresh(&key, headers);
        }
    }

    fn refresh(&mut self, url: &str, headers: &HeaderMap) {
        if let Some(e) = self.entries.get_mut(url) {
            e.stored_at = Instant::now();
            if let Some(cc) = headers.get(http::header::CACHE_CONTROL).and_then(|v| v.to_str().ok()) {
                let cc = CacheControl::parse(cc);
                e.max_age = cc.max_age.map(Duration::from_secs).or(e.max_age);
            }
            if let Some(d) = &self.disk {
                d.refresh(url, e.max_age);
            }
        } else if let Some(d) = &self.disk {
            let cc = headers.get(http::header::CACHE_CONTROL).and_then(|v| v.to_str().ok()).map(CacheControl::parse);
            d.refresh(url, cc.and_then(|cc| cc.max_age).map(Duration::from_secs));
        }
    }

    /// Whether what is put here outlasts the browser.
    pub fn lasts(&self) -> bool {
        self.disk.is_some()
    }

    /// What was made of a script and kept under `name` ([`HttpCache::keep_code`]).
    pub fn code(&self, name: &str) -> Option<Vec<u8>> {
        self.disk.as_ref()?.code(name)
    }

    /// The names there is code under.
    pub fn codes(&self) -> Vec<String> {
        self.disk.as_ref().map(DiskCache::codes).unwrap_or_default()
    }

    pub fn has_code(&self, name: &str) -> bool {
        self.disk.as_ref().is_some_and(|d| d.has(&code_key(name)))
    }

    /// Keeps code made of a script, on disk only and among the responses: it has their limit
    /// (and a smaller one of its own), and goes when they do. Not if the cache was cleared
    /// since [`HttpCache::cleared`] was `then`: the script may be among what had to go.
    pub fn keep_code(&self, name: &str, code: &[u8], then: u64) {
        if let Some(d) = self.disk.as_ref().filter(|_| self.cleared == then) {
            d.put_code(name, code);
        }
    }

    /// How often the cache was cleared, all of it or a part.
    pub fn cleared(&self) -> u64 {
        self.cleared
    }

    /// Drops every entry, in memory and on disk.
    pub fn clear(&mut self) {
        self.cleared += 1;
        self.entries.clear();
        self.bytes = 0;
        if let Some(d) = &self.disk {
            d.clear();
        }
    }

    /// Forgets what there is in memory.
    pub fn forget(&mut self) {
        self.cleared += 1;
        self.entries.clear();
        self.bytes = 0;
    }

    /// Drops entries stored (or revalidated) at or after `since`, in memory and on disk.
    pub fn clear_since(&mut self, since: SystemTime) {
        self.cleared += 1;
        let age = SystemTime::now().duration_since(since).unwrap_or_default();
        let cutoff = Instant::now().checked_sub(age);
        self.entries.retain(|_, e| cutoff.is_some_and(|c| e.stored_at < c));
        self.bytes = self.entries.values().map(|e| e.body.len()).sum();
        if let Some(d) = &self.disk {
            // What goes here leaves the file too (what makes room for others may stay in it).
            let _ = d.conn.execute_batch("PRAGMA secure_delete = ON;");
            let _ = d.conn.execute("DELETE FROM entries WHERE stored_at >= ?1", [unix_ms(since)]);
            let _ = d.conn.execute_batch("PRAGMA secure_delete = OFF;");
            schema::settle(&d.conn);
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

/// Where the answer to the request with these headers is kept while another has the address.
/// (No address has a line break in it, so none is written like it, and an Oxide from before
/// there were such only ever throws it out.)
fn variant_key(url: &str, vary: &[(String, Option<String>)]) -> String {
    let fnv = |h: u64, b: u8| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3);
    format!("{url}\n{:016x}", encode_vary(vary).bytes().fold(0xcbf2_9ce4_8422_2325, fnv))
}

/// The request headers a response depends on, and what they were.
type Vary = Vec<(String, Option<String>)>;

/// Whether a response may be kept at all, and what decides how long.
pub(crate) fn may_keep(status: u16, headers: &HeaderMap, request: &HeaderMap) -> Option<(Vary, CacheControl)> {
    if status != 200 {
        return None;
    }
    let vary = vary_snapshot(headers, request)?;
    let all = headers.get_all(http::header::CACHE_CONTROL).iter().filter_map(|v| v.to_str().ok());
    let cc = all.map(CacheControl::parse).fold(CacheControl::default(), |acc, c| CacheControl {
        no_store: acc.no_store || c.no_store,
        no_cache: acc.no_cache || c.no_cache,
        max_age: acc.max_age.or(c.max_age),
    });
    let dated = headers.contains_key(http::header::ETAG) || headers.contains_key(http::header::LAST_MODIFIED);
    (!cc.no_store && (cc.max_age.is_some() || dated)).then_some((vary, cc))
}

/// The request headers a response's `Vary` names, with their values in `request`.
/// `None` for `Vary: *` (never reusable, so never stored). Names are lower-case and
/// sorted so equal sets compare equal.
fn vary_snapshot(response: &HeaderMap, request: &HeaderMap) -> Option<Vary> {
    let mut names: Vec<String> = response
        .get_all(http::header::VARY)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(|n| n.trim().to_ascii_lowercase())
        .filter(|n| !n.is_empty())
        .collect();
    if names.iter().any(|n| n == "*") {
        return None;
    }
    names.sort();
    names.dedup();
    Some(names.into_iter().map(|n| (n.clone(), request_value(request, &n))).collect())
}

/// A request header's value as one string (repeated headers joined by `, `).
fn request_value(request: &HeaderMap, name: &str) -> Option<String> {
    let values: Vec<&str> = request.get_all(name).iter().filter_map(|v| v.to_str().ok()).collect();
    (!values.is_empty()).then(|| values.join(", "))
}

/// Whether a stored response may answer `request` (RFC 9111 §4.1). Values are compared
/// exactly; that only ever costs a miss.
fn vary_matches(vary: &[(String, Option<String>)], request: &HeaderMap) -> bool {
    vary.iter().all(|(name, value)| request_value(request, name) == *value)
}

/// One line per header: `name` alone when the request lacked it, else `name\x1fvalue`.
/// Header values can contain neither `\n` nor `\x1f`.
fn encode_vary(vary: &[(String, Option<String>)]) -> String {
    vary.iter()
        .map(|(n, v)| match v {
            Some(v) => format!("{n}\x1f{v}"),
            None => n.clone(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn decode_vary(s: &str) -> Vary {
    s.lines()
        .filter(|l| !l.is_empty())
        .map(|l| match l.split_once('\x1f') {
            Some((n, v)) => (n.to_string(), Some(v.to_string())),
            None => (l.to_string(), None),
        })
        .collect()
}

/// Most that is kept of what was made of scripts, of the disk tier's bytes.
const CODE_BUDGET: u64 = 96 << 20;

/// Its key among the responses. No address is written like it, so no request finds it, and an
/// Oxide from before there was such code only ever throws it out.
fn code_key(name: &str) -> String {
    format!("oxide-code:{name}")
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
                "SELECT status, headers, body, stored_at, max_age, no_cache, etag, last_modified, vary FROM entries WHERE key = ?1",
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
                        r.get::<_, Option<String>>(8)?,
                    ))
                },
            )
            .ok()?;
        let (status, headers, body, stored, max_age, no_cache, etag, last_modified, vary) = row;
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
        let age = Duration::from_millis(unix_ms(now).saturating_sub(stored).max(0) as u64);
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
            vary: vary.as_deref().map(decode_vary).unwrap_or_default(),
            last_used: 0,
        })
    }

    /// Whether it is there now.
    pub fn put(&self, key: &str, e: &CacheEntry) -> bool {
        let headers: String = e.headers.iter().filter_map(|(k, v)| Some(format!("{k}: {}\n", v.to_str().ok()?))).collect();
        let now = unix_ms(SystemTime::now());
        let r = self.conn.execute(
            "INSERT OR REPLACE INTO entries (key, status, headers, body, stored_at, max_age, no_cache, etag, last_modified, last_used, vary)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?5, ?10)",
            rusqlite::params![
                key,
                e.status as i64,
                headers,
                &e.body[..],
                now,
                e.max_age.map(|d| d.as_secs() as i64),
                e.no_cache,
                e.etag,
                e.last_modified,
                (!e.vary.is_empty()).then(|| encode_vary(&e.vary))
            ],
        );
        if let Err(err) = r {
            tracing::debug!(error = %err, "disk cache write failed");
            return false;
        }
        self.evict();
        e.body.len() as u64 <= self.budget
    }

    fn vary(&self, key: &str) -> Option<Vary> {
        let vary = self.conn.query_row("SELECT vary FROM entries WHERE key = ?1", [key], |r| r.get::<_, Option<String>>(0)).ok()?;
        Some(vary.as_deref().map(decode_vary).unwrap_or_default())
    }

    fn codes(&self) -> Vec<String> {
        let all = self.conn.prepare("SELECT substr(key, 12) FROM entries WHERE key > 'oxide-code:' AND key < 'oxide-code;'");
        all.and_then(|mut q| q.query_map([], |r| r.get(0))?.collect()).unwrap_or_default()
    }

    fn has(&self, key: &str) -> bool {
        self.conn.query_row("SELECT 1 FROM entries WHERE key = ?1", [key], |_| Ok(())).is_ok()
    }

    fn code(&self, name: &str) -> Option<Vec<u8>> {
        let key = code_key(name);
        let code = self.conn.query_row("SELECT body FROM entries WHERE key = ?1", [&key], |r| r.get(0)).ok()?;
        let _ = self.conn.execute("UPDATE entries SET last_used = ?1 WHERE key = ?2", rusqlite::params![unix_ms(SystemTime::now()), key]);
        Some(code)
    }

    fn put_code(&self, name: &str, code: &[u8]) {
        if code.len() as u64 > CODE_BUDGET / 4 {
            return;
        }
        // (As a response it would be one that is never fresh.)
        let put = self.conn.execute(
            "INSERT OR REPLACE INTO entries (key, status, headers, body, stored_at, max_age, no_cache, last_used)
             VALUES (?1, 0, '', ?2, ?3, 0, 1, ?3)",
            rusqlite::params![code_key(name), code, unix_ms(SystemTime::now())],
        );
        if let Err(e) = put {
            tracing::debug!(error = %e, "disk cache write failed");
            return;
        }
        self.evict_where("key > 'oxide-code:' AND key < 'oxide-code;'", CODE_BUDGET.min(self.budget));
        self.evict();
    }

    /// (Without a new age the old one counts.)
    pub fn refresh(&self, key: &str, max_age: Option<Duration>) {
        let now = unix_ms(SystemTime::now());
        let _ = self.conn.execute(
            "UPDATE entries SET stored_at = ?1, last_used = ?1, max_age = COALESCE(?2, max_age) WHERE key = ?3",
            rusqlite::params![now, max_age.map(|d| d.as_secs() as i64), key],
        );
    }

    pub fn clear(&self) {
        // (The file is made anew: it had more than its table.)
        let _ = self.conn.execute("DELETE FROM entries", []);
        let _ = self.conn.execute_batch("VACUUM;");
        schema::settle(&self.conn);
    }

    pub fn total_bytes(&self) -> u64 {
        self.conn.query_row("SELECT COALESCE(SUM(LENGTH(body)), 0) FROM entries", [], |r| r.get::<_, i64>(0)).unwrap_or(0) as u64
    }

    fn evict(&self) {
        self.evict_where("1", self.budget);
    }

    /// Takes out of these rows the ones not used for longest, until the rest is at most `most`
    /// bytes.
    fn evict_where(&self, rows: &str, most: u64) {
        let all = format!("SELECT COALESCE(SUM(LENGTH(body)), 0) FROM entries WHERE {rows}");
        let mut total = self.conn.query_row(&all, [], |r| r.get::<_, i64>(0)).unwrap_or(0) as u64;
        let last = format!("SELECT key, LENGTH(body) FROM entries WHERE {rows} ORDER BY last_used ASC LIMIT 1");
        while total > most {
            let oldest: Option<(String, i64)> = self.conn.query_row(&last, [], |r| Ok((r.get(0)?, r.get(1)?))).ok();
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

    #[test]
    fn code_is_kept_with_the_responses() {
        let dir = temp_dir("code");
        let path = dir.join("http.db");
        let mut c = HttpCache::with_disk(1 << 20, &path, 1 << 20);
        assert!(c.lasts());
        c.keep_code("a", b"one", c.cleared());
        assert!(c.has_code("a") && !c.has_code("b"));
        assert_eq!(c.codes(), ["a"]);
        assert_eq!(HttpCache::with_disk(1 << 20, &path, 1 << 20).code("a").as_deref(), Some(&b"one"[..]));
        // No address finds it.
        assert!(c.get("oxide-code:a").is_none_or(|e| !e.is_fresh(Instant::now()) && !e.has_validators() && e.status == 0));
        // It goes when the user clears the cache, and what was begun before that isn't kept.
        let before = c.cleared();
        c.clear_since(SystemTime::now() - Duration::from_secs(60));
        assert!(!c.has_code("a"));
        c.keep_code("a", b"one", before);
        assert!(!c.has_code("a"));
        c.keep_code("a", b"one", c.cleared());
        c.clear();
        assert!(!c.has_code("a"));
        // A cache in memory (a private window's) keeps none.
        let c = HttpCache::new(1 << 20);
        c.keep_code("a", b"one", 0);
        assert!(!c.lasts() && c.code("a").is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_disk_tier_has_room_for_so_much() {
        let dir = temp_dir("code-room");
        let c = HttpCache::with_disk(1 << 20, &dir.join("http.db"), 1000);
        for name in ["a", "b", "c"] {
            c.keep_code(name, &[0; 400], 0);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!c.has_code("a") && c.has_code("b") && c.has_code("c"));
        let _ = std::fs::remove_dir_all(dir);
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
        std::fs::create_dir_all(&dir).unwrap();
        {
            // A pre-versioning database: the v1 table, user_version 0, two entries, one of
            // which varies (and so may belong to another request).
            let conn = rusqlite::Connection::open(&db).unwrap();
            MIGRATIONS[0].apply(&conn).unwrap();
            let now = unix_ms(SystemTime::now());
            let row = "INSERT INTO entries VALUES (?1, 200, ?2, X'707B7D', ?3, 3600, 0, NULL, NULL, ?3)";
            conn.execute(row, rusqlite::params!["https://a.test/old.css", "content-type: text/css\n", now]).unwrap();
            conn.execute(row, rusqlite::params!["https://a.test/v.css", "content-type: text/css\nvary: accept\n", now]).unwrap();
            assert_eq!(schema::version(&conn).unwrap(), 0);
        }
        let disk = DiskCache::open(&db, 10_000).unwrap();
        assert_eq!(schema::version(&disk.conn).unwrap() as usize, MIGRATIONS.len());
        assert_eq!(&disk.get("https://a.test/old.css").expect("entry kept").body[..], b"p{}");
        assert!(disk.get("https://a.test/v.css").is_none(), "a varying entry from before Vary support is dropped");
        drop(disk);
        rusqlite::Connection::open(&db).unwrap().execute_batch("PRAGMA user_version = 999").unwrap();
        assert!(matches!(DiskCache::open(&db, 10_000), Err(SchemaError::TooNew { found: 999, .. })));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn req(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        headers(pairs)
    }

    #[test]
    fn vary_selects_the_matching_request() {
        let mut c = HttpCache::new(1 << 20);
        let h = headers(&[("cache-control", "max-age=60"), ("vary", "Accept, Cookie")]);
        let (img, doc) = (req(&[("accept", "image/*")]), req(&[("accept", "text/html")]));
        assert!(c.store_for("https://a/x", 200, &h, &Bytes::from_static(b"png"), &img));
        assert_eq!(&c.get_for("https://a/x", &img).unwrap().body[..], b"png");
        assert!(c.get_for("https://a/x", &doc).is_none(), "another Accept is a miss");
        let logged_in = req(&[("accept", "image/*"), ("cookie", "id=1")]);
        assert!(c.get_for("https://a/x", &logged_in).is_none(), "a Cookie the response didn't see is a miss");
        // The newer variant replaces the old one.
        assert!(c.store_for("https://a/x", 200, &h, &Bytes::from_static(b"<p>"), &doc));
        assert_eq!(&c.get_for("https://a/x", &doc).unwrap().body[..], b"<p>");
        assert_eq!(&c.get_for("https://a/x", &img).unwrap().body[..], b"png", "the first is still there");
        // Responses that don't vary match any request.
        assert!(c.store_for("https://a/y", 200, &headers(&[("cache-control", "max-age=60")]), &Bytes::from_static(b"y"), &img));
        assert!(c.get_for("https://a/y", &doc).is_some());
    }

    #[test]
    fn vary_star_is_never_stored() {
        let mut c = HttpCache::new(1 << 20);
        let h = headers(&[("cache-control", "max-age=60"), ("vary", "*")]);
        assert!(!c.store_for("https://a/x", 200, &h, &Bytes::from_static(b"x"), &HeaderMap::new()));
        assert!(c.get("https://a/x").is_none());
    }

    #[test]
    fn vary_survives_a_restart() {
        let dir = temp_dir("cache-vary");
        let db = dir.join("http.db");
        let h = headers(&[("cache-control", "max-age=3600"), ("vary", "accept-encoding, Origin")]);
        let gzip = req(&[("accept-encoding", "gzip"), ("origin", "https://site.test")]);
        {
            let mut c = HttpCache::with_disk(1 << 20, &db, 100_000);
            assert!(c.store_for("https://a.test/v", 200, &h, &Bytes::from_static(b"v"), &gzip));
        }
        let mut c = HttpCache::with_disk(1 << 20, &db, 100_000);
        assert!(c.get_for("https://a.test/v", &req(&[("accept-encoding", "gzip")])).is_none(), "missing Origin");
        assert_eq!(&c.get_for("https://a.test/v", &gzip).expect("restored with its Vary").body[..], b"v");
        drop(c);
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
    fn an_address_has_an_answer_for_each_kind_of_request() {
        let dir = temp_dir("variants");
        let db = dir.join("http.db");
        let url = "https://a.test/v";
        let h = headers(&[("cache-control", "max-age=60"), ("vary", "Origin")]);
        let of = |o: &'static str| headers(&[("origin", o)]);
        let body = |c: &mut HttpCache, o| c.get_for(url, &of(o)).map(|e| String::from_utf8(e.body.to_vec()).unwrap());
        for c in [&mut HttpCache::new(1 << 20), &mut HttpCache::with_disk(1 << 20, &db, 1 << 20)] {
            for o in ["one", "two", "three"] {
                assert!(c.store_for(url, 200, &h, &Bytes::from(o), &of(o)));
            }
            for o in ["one", "two", "three"] {
                assert_eq!(body(c, o).as_deref(), Some(o));
            }
            assert!(body(c, "four").is_none() && c.get(url).is_none());
            // A new answer takes the place of its own kind alone.
            assert!(c.store_for(url, 200, &h, &Bytes::from("new"), &of("one")));
            assert_eq!(["one", "two", "three"].map(|o| body(c, o).unwrap()), ["new", "two", "three"]);
            assert_eq!((c.len(), c.bytes), (3, 11));
            // A 304 is about one of them.
            c.refresh_for(url, &headers(&[("cache-control", "max-age=999")]), &of("two"));
            assert_eq!(["one", "two"].map(|o| c.get_for(url, &of(o)).unwrap().max_age.unwrap().as_secs()), [60, 999]);
        }
        let mut c = HttpCache::with_disk(1 << 20, &db, 1 << 20);
        assert_eq!(["one", "two", "three"].map(|o| body(&mut c, o).unwrap()), ["new", "two", "three"], "after a restart");
        // One that varies by something else, or by nothing, answers for itself.
        assert!(c.store_for(url, 200, &headers(&[("cache-control", "max-age=60")]), &Bytes::from("all"), &of("one")));
        assert_eq!(body(&mut c, "two").as_deref(), Some("all"));
        drop(c);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_large_body_is_on_disk_only() {
        let dir = temp_dir("large");
        let h = headers(&[("cache-control", "max-age=60"), ("etag", "\"v1\"")]);
        let (large, url) = (Bytes::from(vec![b'x'; LARGE]), "https://a.test/large.js");
        let mut c = HttpCache::with_disk(8 << 20, &dir.join("http.db"), 8 << 20);
        // One that was small before.
        assert!(c.store(url, 200, &h, &Bytes::from_static(b"small")));
        assert_eq!(c.len(), 1);
        assert!(c.store(url, 200, &h, &large));
        assert_eq!((c.len(), c.bytes), (0, 0));
        assert_eq!(c.get(url).unwrap().body, large);
        assert_eq!(c.len(), 0, "reading it doesn't bring it back");
        // A 304 makes it fresh for as long as that says, or else as long as before.
        c.refresh(url, &headers(&[("cache-control", "max-age=120")]));
        assert_eq!(c.get(url).unwrap().max_age, Some(Duration::from_secs(120)));
        c.refresh(url, &HeaderMap::new());
        assert_eq!(c.get(url).unwrap().max_age, Some(Duration::from_secs(120)));
        // Without a disk, or where it can't be there, memory has it.
        for mut c in [HttpCache::new(8 << 20), HttpCache::with_disk(8 << 20, &dir.join("small.db"), 1000)] {
            assert!(c.store(url, 200, &h, &large));
            assert_eq!(c.len(), 1);
            assert_eq!(c.get(url).unwrap().body, large);
        }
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
